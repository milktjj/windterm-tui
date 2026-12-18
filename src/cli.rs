//! CLI 非交互模式（R9）：hosts list / exec / cp / forward / import windterm。
//!
//! * 无子命令时由 `main.rs` 运行现有 TUI 行为；
//! * 凭据库延迟解锁：只有真正需要主机绑定凭据（`credential_ref` / `key_passphrase_ref` /
//!   代理 `proxy_auth_ref`）的命令才读取主密码；
//! * 主密码来源优先级：`WTUI_MASTER_PASSWORD` 环境变量 → `--password-stdin`（stdin 第一行）
//!   → TTY 关闭回显提示；均不可用返回退出码 125。绝不接受 argv 明文密码；
//! * 代理认证来源：`WTUI_PROXY_USER` / `WTUI_PROXY_PASSWORD` 环境变量 → TTY 同时提示用户名+密码；
//!   缺失返回 125。`--proxy` URL 含 userinfo（`@`）直接报错 125 且不回显原文；
//! * 退出码契约：远端退出码 0..=255 原样透传；本地错误 125；本地超时 124；
//!   远端信号 128+signal（未知/无退出状态 255）；stderr 本地错误统一以 `wtui: ` 开头。

use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use clap::{Args, Parser, Subcommand};
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use russh::ChannelMsg;
use tokio::sync::{mpsc, watch};
use zeroize::Zeroizing;

use crate::config::{AppConfig, AuthKind, HostConfig};
use crate::forward::{ForwardKind, ForwardRegistry, PortForwardRule};
use crate::proxy::{self, ProxyAuth};
use crate::ssh::{
    self, CancelHandle, CredentialAnswer, CredentialKind, JumpConnect, ProxyConnect, SshEvent, SshFailure,
};
use crate::transfer::{
    execute_plan, plan_download, plan_upload, scan_conflicts, FilePair, FilePlan, ProgressCallback,
    TempTracker, TransferDirection, TransferOptions, TransferOutcome, TransferProgressInfo,
};
use crate::vault::Vault;

/// 远端命令成功。
pub const EXIT_OK: u8 = 0;
/// 本地执行超时。
pub const EXIT_TIMEOUT: u8 = 124;
/// 本地用法 / 配置 / 认证 / 连接前错误。
pub const EXIT_LOCAL_ERROR: u8 = 125;
/// 远端未提供退出状态或信号名未知。
pub const EXIT_NO_STATUS: u8 = 255;

/// 命令行参数（无子命令 = TUI）。
#[derive(Parser, Debug)]
#[command(name = "wtui", version, about = "类 WindTerm 的 TUI SSH 客户端（支持非交互 CLI 子命令）")]
pub struct Cli {
    /// 使用指定的配置文件（默认 ~/.config/windterm-tui/config.toml）。
    #[arg(long, global = true, value_name = "PATH")]
    pub config: Option<PathBuf>,

    /// 使用指定的凭据库文件（默认 ~/.config/windterm-tui/vault.bin）。
    #[arg(long, global = true, value_name = "PATH")]
    pub vault: Option<PathBuf>,

    /// 不使用凭据库，也不提示主密码。
    #[arg(long, global = true)]
    pub no_vault: bool,

    /// 打开调试日志（写到 stderr）。
    #[arg(long, global = true)]
    pub verbose: bool,

    /// 从标准输入第一行读取主密码（仅用于解锁凭据库；不接受 argv 明文密码）。
    #[arg(long, global = true)]
    pub password_stdin: bool,

    /// 直接拨号那一跳使用的代理 URL（http:// / socks5:// / socks5h://，禁止 userinfo）。
    #[arg(long, global = true, value_name = "URL")]
    pub proxy: Option<String>,

    #[command(subcommand)]
    pub command: Option<Commands>,
}

/// 全局选项的拥有型视图。
#[derive(Debug, Clone, Default)]
pub struct GlobalOpts {
    pub config: Option<PathBuf>,
    pub vault: Option<PathBuf>,
    pub no_vault: bool,
    pub verbose: bool,
    pub password_stdin: bool,
    pub proxy: Option<String>,
}

impl Cli {
    pub fn globals(&self) -> GlobalOpts {
        GlobalOpts {
            config: self.config.clone(),
            vault: self.vault.clone(),
            no_vault: self.no_vault,
            verbose: self.verbose,
            password_stdin: self.password_stdin,
            proxy: self.proxy.clone(),
        }
    }
}

/// 顶层子命令。
#[derive(Subcommand, Debug)]
pub enum Commands {
    /// 管理主机列表（不解锁凭据库）。
    Hosts {
        #[command(subcommand)]
        command: HostsCommand,
    },
    /// 在远端主机上非交互执行一条命令。
    Exec(ExecArgs),
    /// 通过 SFTP 上传或下载文件/目录。
    Cp(CpArgs),
    /// 前台运行端口转发（Local / Dynamic SOCKS5 / Remote）。
    Forward(ForwardArgs),
    /// 从其他客户端导入配置。
    Import {
        #[command(subcommand)]
        command: ImportCommand,
    },
}

/// `wtui hosts` 子命令。
#[derive(Subcommand, Debug)]
pub enum HostsCommand {
    /// 列出主机 id、name、host:port、user、认证方式（不输出任何秘密、不解锁凭据库）。
    List,
}

/// `wtui import` 子命令。
#[derive(Subcommand, Debug)]
pub enum ImportCommand {
    /// 从 WindTerm 会话目录或文件导入主机（不导入/解密密码口令）。
    Windterm {
        /// WindTerm 目录（含 profiles/*/terminal/user.sessions）或直接文件路径。
        path: PathBuf,
        /// 只打印摘要，不写入配置文件。
        #[arg(long)]
        dry_run: bool,
    },
}

/// `wtui exec` 参数。
#[derive(Args, Debug)]
pub struct ExecArgs {
    /// 目标主机：主机 id、唯一名称或 host 地址。
    pub host: String,
    /// 总执行超时（秒）；超时退出码 124。
    #[arg(long, value_name = "SECS")]
    pub timeout: Option<u64>,
    /// 申请 PTY（合并输出到 stdout）。
    #[arg(long)]
    pub request_pty: bool,
    /// 覆盖私钥路径并优先使用私钥认证。
    #[arg(long, value_name = "PATH")]
    pub identity: Option<PathBuf>,
    /// 远端命令及参数（各参数以单个空格拼接；引号请自行用 `bash -lc '...'` 单参数传递）。
    #[arg(trailing_var_arg = true, required = true, allow_hyphen_values = true)]
    pub command: Vec<String>,
}

/// `wtui cp` 参数。
#[derive(Args, Debug)]
pub struct CpArgs {
    /// 覆盖已存在的目标（默认目标已存在时报错退出码 125）。
    #[arg(long)]
    pub force: bool,
    /// 源：`<host>:<remote>` 或 `<local>`。
    pub src: String,
    /// 目标：`<local>` 或 `<host>:<remote>`。
    pub dst: String,
}

/// `wtui forward` 参数。
#[derive(Args, Debug)]
pub struct ForwardArgs {
    /// 目标主机：主机 id、唯一名称或 host 地址。
    pub host: String,
    /// 本地转发：`[bind:]port:target_host:target_port`。
    #[arg(short = 'L', value_name = "SPEC", conflicts_with_all = ["dynamic", "remote"])]
    pub local: Option<String>,
    /// 动态 SOCKS5 转发（仅无认证）：`[bind:]port`。
    #[arg(short = 'D', value_name = "SPEC", conflicts_with_all = ["local", "remote"])]
    pub dynamic: Option<String>,
    /// 远端转发：`[bind:]port:target_host:target_port`。
    #[arg(short = 'R', value_name = "SPEC", conflicts_with_all = ["local", "dynamic"])]
    pub remote: Option<String>,
}

/// CLI 错误（带退出码；`execute` 统一以 `wtui: ` 前缀写入 stderr）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliError {
    pub message: String,
    pub code: u8,
}

impl CliError {
    pub fn local(message: impl Into<String>) -> Self {
        Self { message: message.into(), code: EXIT_LOCAL_ERROR }
    }

    pub fn timeout(message: impl Into<String>) -> Self {
        Self { message: message.into(), code: EXIT_TIMEOUT }
    }
}

impl std::fmt::Display for CliError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CliError {}

pub type CliResult<T> = Result<T, CliError>;

/// 执行子命令并返回进程退出码。
pub fn execute(cli: &Cli, command: Commands) -> u8 {
    let globals = cli.globals();
    let result = match command {
        Commands::Hosts { command: HostsCommand::List } => cmd_hosts_list(&globals),
        Commands::Import { command } => cmd_import(&globals, command),
        Commands::Exec(args) => {
            let fut = cmd_exec(&globals, args);
            with_runtime(fut)
        }
        Commands::Cp(args) => {
            let fut = cmd_cp(&globals, args);
            with_runtime(fut)
        }
        Commands::Forward(args) => {
            let fut = cmd_forward(&globals, args);
            with_runtime(fut)
        }
    };
    match result {
        Ok(code) => code,
        Err(err) => {
            eprintln!("wtui: {}", err.message);
            err.code
        }
    }
}

fn with_runtime<F: std::future::Future<Output = CliResult<u8>>>(fut: F) -> CliResult<u8> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| CliError::local(format!("无法启动异步运行时：{e}")))?;
    runtime.block_on(fut)
}

// ---- 配置 / 凭据解锁 --------------------------------------------------------

fn load_config(globals: &GlobalOpts) -> CliResult<(crate::AppPaths, AppConfig)> {
    let paths = crate::resolve_paths(globals.config.as_deref(), globals.vault.as_deref())
        .map_err(|e| CliError::local(format!("配置路径错误：{e:#}")))?;
    let config = AppConfig::load(&paths.config).map_err(|e| CliError::local(format!("{e:#}")))?;
    config.general.validate().map_err(|e| CliError::local(format!("配置错误：{e}")))?;
    Ok((paths, config))
}

/// 读取主密码：环境变量 → `--password-stdin` → TTY 关闭回显提示。
fn master_password_from_sources(globals: &GlobalOpts) -> CliResult<Zeroizing<String>> {
    if let Ok(pw) = std::env::var("WTUI_MASTER_PASSWORD") {
        return Ok(Zeroizing::new(pw));
    }
    if globals.password_stdin {
        let mut line = String::new();
        let n = std::io::stdin()
            .lock()
            .read_line(&mut line)
            .map_err(|e| CliError::local(format!("读取标准输入失败：{e}")))?;
        if n == 0 {
            return Err(CliError::local("未能从标准输入读取主密码（--password-stdin）"));
        }
        let pw = line.trim_end_matches(['\r', '\n']).to_string();
        if pw.is_empty() {
            return Err(CliError::local("主密码不能为空（--password-stdin）"));
        }
        return Ok(Zeroizing::new(pw));
    }
    if std::io::stdin().is_terminal() {
        return match read_secret_tty("主密码: ") {
            Ok(Some(pw)) if !pw.is_empty() => Ok(Zeroizing::new(pw)),
            Ok(_) => Err(CliError::local("未输入主密码")),
            Err(e) => Err(CliError::local(format!("读取主密码失败：{e}"))),
        };
    }
    Err(CliError::local(
        "无法获取主密码：请设置 WTUI_MASTER_PASSWORD 环境变量、使用 --password-stdin，或在终端中交互输入（无 TTY 时拒绝挂起）",
    ))
}

fn open_vault(paths: &crate::AppPaths, globals: &GlobalOpts, needed: bool) -> CliResult<Option<Vault>> {
    if !needed {
        return Ok(None);
    }
    if globals.no_vault {
        return Err(CliError::local("该操作需要凭据库中的凭据，但指定了 --no-vault"));
    }
    if !Vault::exists(&paths.vault) {
        return Err(CliError::local(format!(
            "凭据库不存在：{}（请先在 wtui 中创建，或检查 --vault 路径）",
            paths.vault.display()
        )));
    }
    let pw = master_password_from_sources(globals)?;
    let vault =
        Vault::open(&paths.vault, &pw).map_err(|e| CliError::local(format!("解锁凭据库失败：{e:#}")))?;
    Ok(Some(vault))
}

/// 在 TTY 上关闭回显读取秘密（提示写到 stderr，避免污染 exec 的 stdout）。
fn read_secret_tty(prompt: &str) -> std::io::Result<Option<String>> {
    if !std::io::stdin().is_terminal() {
        return Err(std::io::Error::other("标准输入不是终端"));
    }
    let mut stderr = std::io::stderr();
    write!(stderr, "{prompt}")?;
    stderr.flush()?;
    crossterm::terminal::enable_raw_mode()?;
    let mut buf = String::new();
    let result = loop {
        match crossterm::event::read() {
            Ok(Event::Key(k)) if k.kind != KeyEventKind::Release => match k.code {
                KeyCode::Enter => break Ok(()),
                KeyCode::Esc => {
                    buf.clear();
                    break Ok(());
                }
                KeyCode::Backspace => {
                    buf.pop();
                }
                KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                    buf.clear();
                    break Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "输入已取消"));
                }
                KeyCode::Char(c) => buf.push(c),
                _ => {}
            },
            Ok(_) => {}
            Err(e) => break Err(e),
        }
    };
    let _ = crossterm::terminal::disable_raw_mode();
    eprintln!();
    result?;
    Ok(if buf.is_empty() { None } else { Some(buf) })
}

/// 在 TTY 上回显读取一行（代理用户名等）。
fn read_line_tty(prompt: &str) -> std::io::Result<Option<String>> {
    if !std::io::stdin().is_terminal() {
        return Err(std::io::Error::other("标准输入不是终端"));
    }
    let mut stderr = std::io::stderr();
    write!(stderr, "{prompt}")?;
    stderr.flush()?;
    let mut line = String::new();
    let n = std::io::stdin().lock().read_line(&mut line)?;
    if n == 0 {
        return Ok(None);
    }
    Ok(Some(line.trim_end_matches(['\r', '\n']).to_string()))
}

// ---- hosts list -------------------------------------------------------------

fn format_host_port(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

fn cmd_hosts_list(globals: &GlobalOpts) -> CliResult<u8> {
    let (_paths, config) = load_config(globals)?;
    for h in &config.hosts {
        let group = if h.group.trim().is_empty() { "-" } else { h.group.trim() };
        let color = h.color.as_deref().unwrap_or("-");
        println!(
            "{}\t{}\t{}\t{}\t{}\tgroup={}\tcolor={}\tpaired={}",
            h.id,
            h.name,
            format_host_port(&h.host, h.port),
            h.username,
            h.auth.label(),
            group,
            color,
            h.normalized_credential_refs().len()
        );
    }
    Ok(EXIT_OK)
}

// ---- import windterm --------------------------------------------------------

fn discover_windterm_files(path: &Path) -> CliResult<Vec<PathBuf>> {
    if path.is_file() {
        return Ok(vec![path.to_path_buf()]);
    }
    if !path.exists() {
        return Err(CliError::local(format!("路径不存在：{}", path.display())));
    }
    if !path.is_dir() {
        return Err(CliError::local(format!("不是目录或文件：{}", path.display())));
    }
    let mut files = Vec::new();
    let profiles = path.join("profiles");
    if profiles.is_dir() {
        let mut dirs: Vec<PathBuf> = std::fs::read_dir(&profiles)
            .map_err(|e| CliError::local(format!("读取目录 {} 失败：{e}", profiles.display())))?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_dir())
            .collect();
        dirs.sort();
        for dir in dirs {
            let candidate = dir.join("terminal").join("user.sessions");
            if candidate.is_file() {
                files.push(candidate);
            }
        }
    }
    if files.is_empty() {
        let direct = path.join("user.sessions");
        if direct.is_file() {
            files.push(direct);
        }
    }
    if files.is_empty() {
        return Err(CliError::local(format!(
            "在 {} 下找不到 WindTerm 会话文件（profiles/*/terminal/user.sessions）",
            path.display()
        )));
    }
    Ok(files)
}

fn cmd_import(globals: &GlobalOpts, command: ImportCommand) -> CliResult<u8> {
    let ImportCommand::Windterm { path, dry_run } = command;
    let (paths, mut config) = load_config(globals)?;
    let files = discover_windterm_files(&path)?;
    let mut candidates = Vec::new();
    let mut skipped_protocol = 0usize;
    let mut skipped_duplicates = 0usize;
    for file in &files {
        let report = crate::windterm::parse_windterm_file_report(file);
        for w in report.warnings {
            eprintln!("wtui: 警告：{w}");
        }
        skipped_protocol += report.skipped_protocol;
        skipped_duplicates += report.skipped_duplicates;
        candidates.extend(report.candidates);
    }
    let mut summary = crate::windterm::import_into_config(&mut config, &candidates);
    summary.skipped_protocol += skipped_protocol;
    summary.skipped_duplicates += skipped_duplicates;
    if !dry_run && summary.added > 0 {
        config.save(&paths.config).map_err(|e| CliError::local(format!("保存配置失败：{e:#}")))?;
    }
    let line = summary.summary_line();
    println!("{line}");
    if !line.contains("请绑定 wtui 凭证") {
        println!("提示：导入仅包含主机信息，请绑定 wtui 凭证。");
    }
    if dry_run {
        println!("dry-run：未写入配置文件。");
    }
    Ok(EXIT_OK)
}

// ---- 主机匹配与连接准备 -----------------------------------------------------

fn resolve_host<'a>(config: &'a AppConfig, query: &str) -> CliResult<&'a HostConfig> {
    let q = query.trim();
    if q.is_empty() {
        return Err(CliError::local("主机标识不能为空"));
    }
    let matches: Vec<&HostConfig> =
        config.hosts.iter().filter(|h| h.id == q || h.name == q || h.host.eq_ignore_ascii_case(q)).collect();
    match matches.len() {
        0 => Err(CliError::local(format!("找不到主机 “{q}”（按 id、名称或 host 地址匹配）"))),
        1 => Ok(matches[0]),
        n => Err(CliError::local(format!("主机 “{q}” 匹配到 {n} 个配置，请改用唯一的主机 id 指定"))),
    }
}

struct PreparedHop {
    host: HostConfig,
    password: Option<Zeroizing<String>>,
    key_passphrase: Option<Zeroizing<String>>,
}

impl std::fmt::Debug for PreparedHop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedHop")
            .field("host", &self.host.id)
            .field("password", &self.password.as_ref().map(|_| "***"))
            .field("key_passphrase", &self.key_passphrase.as_ref().map(|_| "***"))
            .finish()
    }
}

fn require_vault<'a>(vault: Option<&'a Vault>, what: &str) -> CliResult<&'a Vault> {
    vault.ok_or_else(|| CliError::local(format!("{what} 需要凭据库，但凭据库未启用或不可用")))
}

/// 按 CLI 凭据契约准备某一跳的认证信息：
/// * 只使用主机绑定的 `credential_ref` / `key_passphrase_ref` 或私钥（`--identity` 覆盖路径并优先 key）；
/// * `KeyOrPassword` 先尝试密钥，失败再尝试绑定密码（若有）；
/// * 密码认证缺少绑定凭证、私钥带口令但没有口令来源时返回 125 中文错误，不挂起、不提示。
fn prepare_hop(orig: &HostConfig, vault: Option<&Vault>, identity: Option<&Path>) -> CliResult<PreparedHop> {
    let mut host = orig.clone();
    let mut bound_password: Option<Zeroizing<String>> = None;
    let mut bound_key_passphrase: Option<Zeroizing<String>> = None;

    let refs = orig.normalized_credential_refs();
    if !refs.is_empty() {
        let v = require_vault(vault, "主机绑定的登录凭证")?;
        // 解析有效配对（不静默删除失效引用）；CLI 绝不随机挑选多个候选。
        let mut valid: Vec<(&String, &crate::vault::Credential)> = Vec::new();
        let mut missing = Vec::new();
        for rid in &refs {
            match v.get(rid) {
                Some(cred) => valid.push((rid, cred)),
                None => missing.push(rid.clone()),
            }
        }
        if valid.is_empty() {
            return Err(CliError::local(format!(
                "找不到主机配对的登录凭证（{}；请检查 credential_refs / credential_ref）",
                missing.join("、")
            )));
        }
        let selected = if valid.len() == 1 {
            valid[0].1
        } else {
            let need_secret = match host.auth {
                AuthKind::Password => 0usize,
                AuthKind::Key => 1usize,
                AuthKind::KeyOrPassword => 2usize,
            };
            let secret_matches = |cred: &&crate::vault::Credential| {
                let has_pw = cred.password.as_deref().is_some_and(|p| !p.is_empty());
                let has_kp = cred.key_passphrase.as_deref().is_some_and(|p| !p.is_empty());
                match need_secret {
                    0 => has_pw,
                    1 => has_kp,
                    // KeyOrPassword：口令或密码任一唯一确定即可，但若两者各有多个仍拒绝。
                    _ => has_pw || has_kp,
                }
            };
            let candidates: Vec<_> = valid.iter().filter(|(_, c)| secret_matches(c)).collect();
            if candidates.len() != 1 {
                return Err(CliError::local(format!(
                    "主机 “{}” 有多个有效配对凭证，无法唯一确定登录所需密码/口令；请先在 wtui 主机配置中配对/唯一化，或使用交互方式（credential_refs）",
                    orig.display_name()
                )));
            }
            candidates[0].1
        };
        let user = selected.username.trim();
        if !user.is_empty() {
            host.username = user.to_string();
        }
        if let Some(pw) = selected.password.as_deref().filter(|p| !p.is_empty()) {
            bound_password = Some(Zeroizing::new(pw.to_string()));
        }
        if let Some(kp) = selected.key_passphrase.as_deref().filter(|p| !p.is_empty()) {
            bound_key_passphrase = Some(Zeroizing::new(kp.to_string()));
        }
    }
    if let Some(kpid) = orig.key_passphrase_ref.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let v = require_vault(vault, "私钥口令")?;
        let cred =
            v.get(kpid).ok_or_else(|| CliError::local(format!("找不到主机绑定的私钥口令凭证 “{kpid}”")))?;
        match cred.key_passphrase.as_deref().filter(|p| !p.is_empty()) {
            Some(kp) => bound_key_passphrase = Some(Zeroizing::new(kp.to_string())),
            None if bound_key_passphrase.is_none() => {
                return Err(CliError::local(format!(
                    "凭证 “{}” 中没有私钥口令（key_passphrase_ref）",
                    cred.name
                )));
            }
            None => {}
        }
    }

    if let Some(idpath) = identity {
        host.private_key_path = Some(idpath.to_string_lossy().to_string());
        if host.auth == AuthKind::Password {
            host.auth = AuthKind::KeyOrPassword;
        }
    }

    let mut key_ok = false;
    let mut key_passphrase = bound_key_passphrase;
    if host.auth != AuthKind::Password {
        match host.private_key_path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(key_path) => {
                let path = crate::ssh::expand_tilde(key_path);
                match russh::keys::load_secret_key(&path, key_passphrase.as_deref().map(|s| s.as_str())) {
                    Ok(_) => key_ok = true,
                    Err(e) => {
                        if key_passphrase.is_some() {
                            return Err(CliError::local(format!("无法读取私钥 {}：{e}", path.display())));
                        }
                        if host.auth == AuthKind::Key {
                            return Err(CliError::local(format!(
                                "无法读取私钥 {}（如私钥带口令，请在 wtui 中为主机绑定 key_passphrase_ref 口令凭证，或使用 --identity 指定可读私钥）：{e}",
                                path.display()
                            )));
                        }
                        // KeyOrPassword：密钥不可用时若绑定了密码则回退密码。
                    }
                }
            }
            None => {
                if host.auth == AuthKind::Key {
                    return Err(CliError::local(
                        "主机配置为私钥认证，但没有设置私钥路径（可使用 --identity <path> 指定）",
                    ));
                }
            }
        }
    }

    let password =
        if matches!(host.auth, AuthKind::Password | AuthKind::KeyOrPassword) { bound_password } else { None };

    match host.auth {
        AuthKind::Password => {
            if password.is_none() {
                return Err(CliError::local(format!(
                    "主机 “{}” 使用密码认证但未绑定含密码的凭证（credential_refs / credential_ref）；请先在 wtui 中为主机配对凭证（CLI 不支持 --ask-pass）",
                    orig.display_name()
                )));
            }
        }
        AuthKind::Key => {}
        AuthKind::KeyOrPassword => {
            if key_ok {
                // 保留 KeyOrPassword：establish_handle 先试密钥，服务端拒绝时回退绑定密码（若有）。
            } else if password.is_some() {
                host.auth = AuthKind::Password;
            } else {
                return Err(CliError::local(format!(
                    "主机 “{}” 的私钥不可用且未绑定密码凭证；请在 wtui 中为主机绑定凭证或使用 --identity <path> 指定私钥",
                    orig.display_name()
                )));
            }
        }
    }

    Ok(PreparedHop { host, password, key_passphrase: if key_ok { key_passphrase.take() } else { None } })
}

fn hop_proxy_url(hop: &HostConfig, cli_proxy: Option<&str>, config: &AppConfig) -> Option<String> {
    if let Some(url) = cli_proxy {
        return Some(url.trim().to_string());
    }
    if !hop.proxy_url.trim().is_empty() {
        return Some(hop.proxy_url.trim().to_string());
    }
    if !config.general.ssh_proxy.trim().is_empty() {
        return Some(config.general.ssh_proxy.trim().to_string());
    }
    None
}

fn has_proxy_auth_ref(hop: &HostConfig, config: &AppConfig) -> bool {
    hop.proxy_auth_ref.as_deref().is_some_and(|s| !s.trim().is_empty())
        || config.general.ssh_proxy_auth_ref.as_deref().is_some_and(|s| !s.trim().is_empty())
}

fn host_needs_vault(host: &HostConfig) -> bool {
    !host.normalized_credential_refs().is_empty()
        || host.key_passphrase_ref.as_deref().is_some_and(|s| !s.trim().is_empty())
}

fn build_proxy(
    hop: &HostConfig,
    cli_proxy: Option<&str>,
    config: &AppConfig,
    vault: Option<&Vault>,
) -> CliResult<Option<ProxyConnect>> {
    let Some(url) = hop_proxy_url(hop, cli_proxy, config) else {
        return Ok(None);
    };
    proxy::parse_proxy_url(&url).map_err(|e| CliError::local(format!("代理配置错误：{e}")))?;
    let auth_ref =
        hop.proxy_auth_ref.as_deref().map(str::trim).filter(|s| !s.is_empty()).or_else(|| {
            config.general.ssh_proxy_auth_ref.as_deref().map(str::trim).filter(|s| !s.is_empty())
        });
    let mut auth_ref_configured = false;
    let mut vault_auth = None;
    let mut auth_error = None;
    if let Some(rid) = auth_ref {
        auth_ref_configured = true;
        match vault {
            None => auth_error = Some("未启用凭据库，无法读取代理认证凭证".to_string()),
            Some(v) => match v.get(rid) {
                None => auth_error = Some(format!("代理认证凭证 “{rid}” 不存在")),
                Some(cred) => match cred.password.as_deref().filter(|p| !p.is_empty()) {
                    None => auth_error = Some(format!("代理认证凭证 “{}” 没有密码", cred.name)),
                    Some(pw) => {
                        vault_auth = Some(ProxyAuth {
                            username: cred.username.trim().to_string(),
                            password: Zeroizing::new(pw.to_string()),
                        });
                    }
                },
            },
        }
    }
    let session_auth = std::env::var("WTUI_PROXY_PASSWORD").ok().filter(|p| !p.is_empty()).map(|pw| {
        let username = std::env::var("WTUI_PROXY_USER").unwrap_or_default().trim().to_string();
        ProxyAuth { username, password: Zeroizing::new(pw) }
    });
    Ok(Some(ProxyConnect { url, auth_ref_configured, vault_auth, session_auth, auth_error }))
}

struct CliConnectSetup {
    host: HostConfig,
    password: Option<Zeroizing<String>>,
    key_passphrase: Option<Zeroizing<String>>,
    jump: Option<JumpConnect>,
    proxy: Option<ProxyConnect>,
    known_fingerprint: Option<String>,
}

fn prepare_connect(
    globals: &GlobalOpts,
    paths: &crate::AppPaths,
    config: &AppConfig,
    host_cfg: &HostConfig,
    identity: Option<&Path>,
) -> CliResult<CliConnectSetup> {
    if let Some(url) = globals.proxy.as_deref() {
        proxy::parse_proxy_url(url).map_err(|e| CliError::local(format!("代理配置错误：{e}")))?;
    }
    let jump_cfg = crate::config::resolve_proxy_jump(&config.hosts, host_cfg)
        .map_err(|msg| CliError::local(format!("跳板机配置错误：{msg}")))?;

    // 有 ProxyJump 时目标 proxy_url 不使用，--proxy 仅覆盖直接拨号的跳板机这一跳。
    let target_proxy_url =
        if jump_cfg.is_some() { None } else { hop_proxy_url(host_cfg, globals.proxy.as_deref(), config) };
    let jump_proxy_url = jump_cfg.as_ref().and_then(|j| hop_proxy_url(j, globals.proxy.as_deref(), config));

    let mut vault_needed = host_needs_vault(host_cfg);
    if target_proxy_url.is_some() && has_proxy_auth_ref(host_cfg, config) {
        vault_needed = true;
    }
    if let Some(j) = jump_cfg.as_ref() {
        if host_needs_vault(j) {
            vault_needed = true;
        }
        if jump_proxy_url.is_some() && has_proxy_auth_ref(j, config) {
            vault_needed = true;
        }
    }
    let vault = open_vault(paths, globals, vault_needed)?;

    let mut prepared_target = prepare_hop(host_cfg, vault.as_ref(), identity)?;
    prepared_target.host.pty_term = Some(config.general.term.clone());
    prepared_target.host.pty_color_mode = Some(config.general.color_mode.clone());
    let prepared_jump = match jump_cfg.as_ref() {
        Some(j) => Some(prepare_hop(j, vault.as_ref(), None)?),
        None => None,
    };
    let target_proxy = if jump_cfg.is_some() {
        None
    } else {
        build_proxy(host_cfg, globals.proxy.as_deref(), config, vault.as_ref())?
    };
    let jump_proxy = match jump_cfg.as_ref() {
        Some(j) => build_proxy(j, globals.proxy.as_deref(), config, vault.as_ref())?,
        None => None,
    };
    let jump = match (jump_cfg, prepared_jump) {
        (Some(jcfg), Some(pj)) => Some(JumpConnect {
            known_fingerprint: config.known_hosts.get(&jcfg.known_hosts_key()).cloned(),
            host: pj.host,
            password: pj.password,
            key_passphrase: pj.key_passphrase,
            proxy: jump_proxy,
        }),
        _ => None,
    };
    Ok(CliConnectSetup {
        host: prepared_target.host,
        password: prepared_target.password,
        key_passphrase: prepared_target.key_passphrase,
        jump,
        proxy: target_proxy,
        known_fingerprint: config.known_hosts.get(&host_cfg.known_hosts_key()).cloned(),
    })
}

// ---- 事件响应与连接 ---------------------------------------------------------

struct ResponderGuard {
    abort: tokio::task::AbortHandle,
}

impl Drop for ResponderGuard {
    fn drop(&mut self) {
        self.abort.abort();
    }
}

fn proxy_credential_from_env_or_tty(username_hint: Option<String>) -> Option<CredentialAnswer> {
    if let Ok(pw) = std::env::var("WTUI_PROXY_PASSWORD") {
        if !pw.is_empty() {
            let username =
                std::env::var("WTUI_PROXY_USER").ok().filter(|u| !u.trim().is_empty()).or(username_hint);
            return Some(CredentialAnswer { username, secret: Zeroizing::new(pw) });
        }
    }
    if !std::io::stdin().is_terminal() {
        return None;
    }
    let username = read_line_tty("代理用户名: ")
        .ok()
        .flatten()
        .map(|u| u.trim().to_string())
        .filter(|u| !u.is_empty())
        .or(username_hint);
    let password = read_secret_tty("代理密码: ").ok().flatten().filter(|p| !p.is_empty())?;
    Some(CredentialAnswer { username, secret: Zeroizing::new(password) })
}

fn spawn_event_responder(
    mut rx: mpsc::UnboundedReceiver<SshEvent>,
) -> (ResponderGuard, Arc<AtomicBool>, Arc<AtomicBool>) {
    let missing_proxy = Arc::new(AtomicBool::new(false));
    let missing_cred = Arc::new(AtomicBool::new(false));
    let mp = missing_proxy.clone();
    let mc = missing_cred.clone();
    let task = tokio::spawn(async move {
        while let Some(ev) = rx.recv().await {
            if let SshEvent::CredentialRequest { kind, username_hint, reply, .. } = ev {
                match kind {
                    CredentialKind::ProxyPassword => {
                        let answer = tokio::task::spawn_blocking(move || {
                            proxy_credential_from_env_or_tty(username_hint)
                        })
                        .await
                        .ok()
                        .flatten();
                        if answer.is_none() {
                            mp.store(true, Ordering::SeqCst);
                        }
                        let _ = reply.send(answer);
                    }
                    _ => {
                        // CLI 不交互提示 SSH 密码/私钥口令：拒绝并记录，由调用方转为 125 中文错误。
                        mc.store(true, Ordering::SeqCst);
                        let _ = reply.send(None);
                    }
                }
            }
        }
    });
    (ResponderGuard { abort: task.abort_handle() }, missing_proxy, missing_cred)
}

struct CancelGuard(Option<CancelHandle>);

impl Drop for CancelGuard {
    fn drop(&mut self) {
        if let Some(cancel) = self.0.take() {
            cancel.cancel();
        }
    }
}

struct CliConn {
    conn: ssh::HeadlessConnection,
    _responder: ResponderGuard,
    registry: Arc<StdMutex<ForwardRegistry>>,
    pty_term: String,
    pty_colorterm: Option<&'static str>,
}

fn map_connect_error(err: SshFailure, missing_proxy: &AtomicBool, missing_cred: &AtomicBool) -> CliError {
    if missing_proxy.load(Ordering::SeqCst) {
        return CliError::local(
            "代理需要认证，但未提供代理凭据：请设置 WTUI_PROXY_USER / WTUI_PROXY_PASSWORD，或在终端中交互输入",
        );
    }
    if missing_cred.load(Ordering::SeqCst) {
        return CliError::local(format!(
            "认证失败：主机缺少可用凭证，请在 wtui 中为主机绑定凭证或使用 --identity <path>（{err}）"
        ));
    }
    if matches!(err, SshFailure::Cancelled) {
        return CliError::local("连接已取消");
    }
    CliError::local(err.to_string())
}

async fn connect_with_setup(config: &AppConfig, setup: CliConnectSetup) -> CliResult<CliConn> {
    let (pty_term, pty_colorterm) = setup.host.pty_env();
    let (ev_tx, ev_rx) = mpsc::unbounded_channel::<SshEvent>();
    let (responder, missing_proxy, missing_cred) = spawn_event_responder(ev_rx);
    let cancel = CancelHandle::new();
    let mut cancel_guard = CancelGuard(Some(cancel.clone()));
    let registry = Arc::new(StdMutex::new(ForwardRegistry::new()));
    let req = ssh::ConnectRequest {
        host: setup.host,
        password: setup.password,
        key_passphrase: setup.key_passphrase,
        jump: setup.jump,
        proxy: setup.proxy,
        cols: 80,
        rows: 24,
    };
    let opts = ssh::ConnectOptions {
        session_id: 1,
        attempt: 1,
        role: ssh::Role::Target,
        known_fingerprint: setup.known_fingerprint,
        connect_timeout: Duration::from_secs(config.general.connect_timeout_secs.max(1)),
        keepalive_interval_secs: config.general.keepalive_interval_secs,
        keepalive_max_misses: config.general.keepalive_max_misses,
        events: ev_tx,
        cancel: Some(cancel),
    };
    match ssh::establish_headless(req, opts, Some(registry.clone())).await {
        Ok(conn) => {
            cancel_guard.0 = None;
            Ok(CliConn { conn, _responder: responder, registry, pty_term, pty_colorterm })
        }
        Err(err) => Err(map_connect_error(err, &missing_proxy, &missing_cred)),
    }
}

async fn connect_for_command(
    globals: &GlobalOpts,
    paths: &crate::AppPaths,
    config: &AppConfig,
    host_cfg: &HostConfig,
    identity: Option<&Path>,
) -> CliResult<CliConn> {
    let setup = prepare_connect(globals, paths, config, host_cfg, identity)?;
    connect_with_setup(config, setup).await
}

// ---- exec ------------------------------------------------------------------

pub fn signal_exit_code(signal: &russh::Sig) -> u8 {
    let num = match signal {
        russh::Sig::ABRT => 6,
        russh::Sig::ALRM => 14,
        russh::Sig::FPE => 8,
        russh::Sig::HUP => 1,
        russh::Sig::ILL => 4,
        russh::Sig::INT => 2,
        russh::Sig::KILL => 9,
        russh::Sig::PIPE => 13,
        russh::Sig::QUIT => 3,
        russh::Sig::SEGV => 11,
        russh::Sig::TERM => 15,
        russh::Sig::USR1 => 10,
        russh::Sig::Custom(name) => match name.to_ascii_uppercase().as_str() {
            "TRAP" => 5,
            "BUS" => 7,
            "USR2" => 12,
            "CHLD" | "CLD" => 17,
            "CONT" => 18,
            "STOP" => 19,
            "TSTP" => 20,
            "TTIN" => 21,
            "TTOU" => 22,
            "URG" => 23,
            "XCPU" => 24,
            "XFSZ" => 25,
            "VTALRM" => 26,
            "PROF" => 27,
            "WINCH" => 28,
            "IO" | "POLL" => 29,
            "PWR" => 30,
            "SYS" => 31,
            _ => return EXIT_NO_STATUS,
        },
    };
    128u8.wrapping_add(num)
}

async fn exec_over_connection(conn: &CliConn, command: &str, request_pty: bool) -> CliResult<u8> {
    let channel = {
        let guard = conn.conn.handle.lock().await;
        guard
            .channel_open_session()
            .await
            .map_err(|e| CliError::local(format!("无法打开远端会话通道：{e}")))?
    };
    if request_pty {
        channel
            .request_pty(true, &conn.pty_term, 80, 24, 0, 0, &[])
            .await
            .map_err(|e| CliError::local(format!("申请 PTY 失败：{e}")))?;
        if let Some(value) = conn.pty_colorterm {
            let _ = channel.set_env(false, "COLORTERM", value).await;
        }
    }
    // 默认无 PTY 使用 exec(false, ...)（want_reply=false），不等待远端 exec 请求应答。
    channel
        .exec(false, command.as_bytes().to_vec())
        .await
        .map_err(|e| CliError::local(format!("发送远端执行请求失败：{e}")))?;
    let mut channel = channel;
    let mut exit_status: Option<u32> = None;
    let mut signal_code: Option<u8> = None;
    loop {
        match channel.wait().await {
            Some(ChannelMsg::Data { data }) => {
                let mut out = std::io::stdout();
                out.write_all(&data).map_err(|e| CliError::local(format!("写入标准输出失败：{e}")))?;
                let _ = out.flush();
            }
            Some(ChannelMsg::ExtendedData { data, .. }) => {
                if request_pty {
                    // PTY 模式合并输出到 stdout。
                    let mut out = std::io::stdout();
                    out.write_all(&data).map_err(|e| CliError::local(format!("写入标准输出失败：{e}")))?;
                    let _ = out.flush();
                } else {
                    // ext=1 为标准 stderr；其它扩展通道也写入 stderr（README 说明）。
                    let mut err = std::io::stderr();
                    err.write_all(&data).map_err(|e| CliError::local(format!("写入标准错误失败：{e}")))?;
                    let _ = err.flush();
                }
            }
            Some(ChannelMsg::ExitStatus { exit_status: code }) => {
                exit_status = Some(code);
            }
            Some(ChannelMsg::ExitSignal { signal_name, .. }) => {
                signal_code = Some(signal_exit_code(&signal_name));
            }
            Some(ChannelMsg::Failure) => {
                return Err(CliError::local("远端拒绝了执行请求"));
            }
            Some(ChannelMsg::Close) | None => break,
            Some(_) => {}
        }
    }
    let code = match exit_status {
        Some(code) => (code & 0xff) as u8,
        None => signal_code.unwrap_or(EXIT_NO_STATUS),
    };
    Ok(code)
}

async fn cmd_exec(globals: &GlobalOpts, args: ExecArgs) -> CliResult<u8> {
    if args.command.is_empty() {
        return Err(CliError::local("exec 需要一条远端命令"));
    }
    if let Some(secs) = args.timeout {
        if secs == 0 {
            return Err(CliError::local("--timeout 必须大于 0 秒"));
        }
    }
    let (paths, config) = load_config(globals)?;
    let host_cfg = resolve_host(&config, &args.host)?;
    // 凭据解锁/交互提示在超时计时开始前完成；总执行超时覆盖连接 + 远端命令。
    let setup = prepare_connect(globals, &paths, &config, host_cfg, args.identity.as_deref())?;
    let command = args.command.join(" ");
    let request_pty = args.request_pty;
    let fut = async {
        let conn = connect_with_setup(&config, setup).await?;
        exec_over_connection(&conn, &command, request_pty).await
    };
    match args.timeout {
        Some(secs) => match tokio::time::timeout(Duration::from_secs(secs), fut).await {
            Ok(res) => res,
            Err(_) => Err(CliError::timeout(format!("执行超时（超过 {secs} 秒）"))),
        },
        None => fut.await,
    }
}

// ---- cp --------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CpDirection {
    Upload,
    Download,
}

fn split_remote_arg(arg: &str) -> Option<(&str, &str)> {
    let (host, remote) = arg.split_once(':')?;
    let host = host.trim();
    if host.is_empty() || host.contains('/') || remote.is_empty() {
        return None;
    }
    Some((host, remote))
}

fn parse_cp_args<'a>(src: &'a str, dst: &'a str) -> CliResult<(String, &'a str, &'a str, CpDirection)> {
    let left = split_remote_arg(src);
    let right = split_remote_arg(dst);
    match (left, right) {
        // `<host>:<remote> <local>`：下载。
        (Some((host, remote)), None) => Ok((host.to_string(), remote, dst, CpDirection::Download)),
        // `<local> <host>:<remote>`：上传。
        (None, Some((host, remote))) => Ok((host.to_string(), remote, src, CpDirection::Upload)),
        (Some(_), Some(_)) => {
            Err(CliError::local("源和目标不能同时是远端路径（必须一侧为 <host>:<remote>，另一侧为本地路径）"))
        }
        (None, None) => Err(CliError::local("必须有一侧使用 <host>:<remote> 形式")),
    }
}

fn strip_prefix_component(path: &str, prefix: &str) -> Option<String> {
    if path == prefix {
        return Some(String::new());
    }
    let rest = path.strip_prefix(prefix)?;
    rest.strip_prefix('/').map(|s| s.to_string())
}

fn remap_remote_prefix(plan: &mut FilePlan, from: &str, to: &str) {
    for dir in &mut plan.dirs_remote {
        if let Some(rest) = strip_prefix_component(dir, from) {
            *dir = if rest.is_empty() { to.to_string() } else { crate::sftp::join_remote(to, &rest) };
        }
    }
    for file in &mut plan.files {
        if let Some(rest) = strip_prefix_component(&file.remote, from) {
            if !rest.is_empty() {
                file.remote = crate::sftp::join_remote(to, &rest);
            }
        }
    }
}

fn strip_path_prefix(path: &Path, prefix: &Path) -> Option<PathBuf> {
    if path == prefix {
        return Some(PathBuf::new());
    }
    path.strip_prefix(prefix).ok().map(Path::to_path_buf)
}

fn remap_local_prefix(plan: &mut FilePlan, from: &Path, to: &Path) {
    for dir in &mut plan.dirs_local {
        if let Some(rest) = strip_path_prefix(dir, from) {
            *dir = if rest.as_os_str().is_empty() { to.to_path_buf() } else { to.join(rest) };
        }
    }
    for file in &mut plan.files {
        if let Some(rest) = strip_path_prefix(&file.local, from) {
            if !rest.as_os_str().is_empty() {
                file.local = to.join(rest);
            }
        }
    }
}

async fn resolve_remote_arg(sftp: &crate::sftp::SftpSession, raw: &str) -> CliResult<(String, bool)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CliError::local("远端路径不能为空"));
    }
    let trailing_slash = trimmed.ends_with('/');
    let absolute = if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        let home = sftp.home().await.map_err(CliError::local)?;
        crate::sftp::join_remote(&home, trimmed)
    };
    Ok((crate::sftp::normalize_remote(&absolute), trailing_slash))
}

async fn remote_is_dir(sftp: &crate::sftp::SftpSession, remote: &str) -> CliResult<bool> {
    match sftp.inner().symlink_metadata(remote).await {
        Ok(meta) => Ok(meta.file_type().is_dir()),
        Err(_) => Ok(false),
    }
}

async fn build_upload_plan(
    sftp: &crate::sftp::SftpSession,
    local_arg: &str,
    remote_raw: &str,
) -> CliResult<FilePlan> {
    let local = crate::ssh::expand_tilde(local_arg);
    let meta = std::fs::symlink_metadata(&local)
        .map_err(|e| CliError::local(format!("无法读取本地路径 {}：{e}", local.display())))?;
    if meta.file_type().is_symlink() {
        return Err(CliError::local(format!("不跟随符号链接：{}", local.display())));
    }
    let (remote, trailing_slash) = resolve_remote_arg(sftp, remote_raw).await?;
    let local_name = local
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CliError::local(format!("本地路径没有文件名：{}", local.display())))?;
    if meta.is_file() {
        let target_is_dir = trailing_slash || remote_is_dir(sftp, &remote).await?;
        let remote_target =
            if target_is_dir { crate::sftp::join_remote(&remote, &local_name) } else { remote };
        let mut plan = FilePlan::default();
        plan.set_direction(TransferDirection::Upload);
        plan.files.push(FilePair { local, remote: remote_target, size: meta.len() });
        Ok(plan)
    } else if meta.is_dir() {
        let existing_dir = trailing_slash || remote_is_dir(sftp, &remote).await?;
        if existing_dir {
            plan_upload(&local, &remote).map_err(CliError::local)
        } else {
            let parent = crate::sftp::remote_parent(&remote);
            let mut plan = plan_upload(&local, &parent).map_err(CliError::local)?;
            let old_root = crate::sftp::join_remote(&parent, &local_name);
            remap_remote_prefix(&mut plan, &old_root, &remote);
            Ok(plan)
        }
    } else {
        Err(CliError::local(format!("不支持的本地文件类型：{}", local.display())))
    }
}

fn local_parent_or_dot(path: &Path) -> PathBuf {
    path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new(".")).to_path_buf()
}

async fn build_download_plan(
    sftp: &crate::sftp::SftpSession,
    local_arg: &str,
    remote_raw: &str,
) -> CliResult<FilePlan> {
    let local_raw = local_arg.trim();
    if local_raw.is_empty() {
        return Err(CliError::local("本地路径不能为空"));
    }
    let trailing_slash = local_raw.ends_with('/');
    let local_target = crate::ssh::expand_tilde(local_raw);
    let local_existing_dir =
        trailing_slash || std::fs::metadata(&local_target).map(|m| m.is_dir()).unwrap_or(false);
    let (remote, _) = resolve_remote_arg(sftp, remote_raw).await?;
    let meta = sftp
        .inner()
        .symlink_metadata(&remote)
        .await
        .map_err(|e| CliError::local(format!("无法读取远端路径 {remote}：{e}")))?;
    let ft = meta.file_type();
    if ft.is_symlink() {
        return Err(CliError::local(format!("不跟随符号链接：{remote}")));
    }
    let base_name = crate::sftp::remote_file_name(&remote).to_string();
    if base_name.is_empty() {
        return Err(CliError::local(format!("远端路径没有文件名：{remote}")));
    }
    if ft.is_file() {
        if local_existing_dir {
            plan_download(sftp, &remote, &local_target).await.map_err(CliError::local)
        } else {
            let parent = local_parent_or_dot(&local_target);
            let mut plan = plan_download(sftp, &remote, &parent).await.map_err(CliError::local)?;
            if plan.files.len() == 1 {
                plan.files[0].local = local_target;
            }
            Ok(plan)
        }
    } else if ft.is_dir() {
        if local_existing_dir {
            plan_download(sftp, &remote, &local_target).await.map_err(CliError::local)
        } else {
            let parent = local_parent_or_dot(&local_target);
            let mut plan = plan_download(sftp, &remote, &parent).await.map_err(CliError::local)?;
            let old_root = parent.join(&base_name);
            remap_local_prefix(&mut plan, &old_root, &local_target);
            Ok(plan)
        }
    } else {
        Err(CliError::local(format!("不支持的远端文件类型：{remote}")))
    }
}

fn make_progress_callback() -> ProgressCallback {
    let last: Arc<StdMutex<(usize, u64)>> = Arc::new(StdMutex::new((usize::MAX, u64::MAX)));
    Arc::new(move |info: TransferProgressInfo| {
        let pct = info.done.saturating_mul(100).checked_div(info.total).unwrap_or(100);
        let mut guard = last.lock().unwrap();
        if guard.0 == info.file_index && guard.1 == pct {
            return;
        }
        *guard = (info.file_index, pct);
        eprintln!(
            "wtui: {} {} ({}/{}，{} 字节，{}%)",
            info.direction.label(),
            info.file_name,
            info.file_index + 1,
            info.file_count,
            info.done,
            pct
        );
    })
}

async fn cmd_cp(globals: &GlobalOpts, args: CpArgs) -> CliResult<u8> {
    let (paths, config) = load_config(globals)?;
    let (host_query, remote_arg, local_arg, direction) = parse_cp_args(&args.src, &args.dst)?;
    let host_cfg = resolve_host(&config, &host_query)?;
    let conn = connect_for_command(globals, &paths, &config, host_cfg, None).await?;
    let raw_sftp = ssh::open_sftp(&conn.conn.handle)
        .await
        .map_err(|e| CliError::local(format!("打开 SFTP 子系统失败：{e}")))?;
    let sftp = crate::sftp::SftpSession::from_inner(raw_sftp);
    let plan = match direction {
        CpDirection::Upload => build_upload_plan(&sftp, local_arg, remote_arg).await?,
        CpDirection::Download => build_download_plan(&sftp, local_arg, remote_arg).await?,
    };
    let conflicts = scan_conflicts(&sftp, &plan).await.map_err(CliError::local)?;
    if !args.force && !conflicts.is_empty() {
        let preview = conflicts.iter().take(3).cloned().collect::<Vec<_>>().join("、");
        return Err(CliError::local(format!(
            "目标已存在（{} 个文件，例如 {preview}）；如要覆盖请加 --force",
            conflicts.len()
        )));
    }
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let temps = Arc::new(TempTracker::default());
    let progress = make_progress_callback();
    let outcome =
        execute_plan(&sftp, &plan, TransferOptions::default(), cancel_rx, Some(progress), temps).await;
    match outcome {
        TransferOutcome::Done { message, .. } => {
            eprintln!("wtui: {message}");
            Ok(EXIT_OK)
        }
        TransferOutcome::Cancelled { message, .. } => Err(CliError::local(message)),
        TransferOutcome::Failed { message, .. } => Err(CliError::local(message)),
    }
}

// ---- forward ---------------------------------------------------------------

fn parse_port_value(raw: &str, label: &str, allow_zero: bool) -> CliResult<u16> {
    let port: u16 = raw.trim().parse().map_err(|_| CliError::local(format!("{label}不是有效端口：{raw}")))?;
    if port == 0 && !allow_zero {
        return Err(CliError::local(format!("{label}必须在 1-65535 之间")));
    }
    Ok(port)
}

fn parse_lr_spec(spec: &str, allow_zero_bind_port: bool) -> CliResult<(String, u16, String, u16)> {
    let parts: Vec<&str> = spec.split(':').collect();
    let (bind, port_s, target_host, target_port_s) = match parts.as_slice() {
        [port, target_host, target_port] => ("127.0.0.1", *port, *target_host, *target_port),
        [bind, port, target_host, target_port] => (*bind, *port, *target_host, *target_port),
        _ => {
            return Err(CliError::local(format!(
                "转发规格格式错误：{spec}（应为 [bind:]port:target_host:target_port）"
            )))
        }
    };
    if bind.trim().is_empty() {
        return Err(CliError::local("绑定地址不能为空"));
    }
    if target_host.trim().is_empty() {
        return Err(CliError::local("目标地址不能为空"));
    }
    let port = parse_port_value(port_s, "绑定端口", allow_zero_bind_port)?;
    let target_port = parse_port_value(target_port_s, "目标端口", false)?;
    Ok((bind.trim().to_string(), port, target_host.trim().to_string(), target_port))
}

fn parse_d_spec(spec: &str) -> CliResult<(String, u16)> {
    let parts: Vec<&str> = spec.split(':').collect();
    let (bind, port_s) = match parts.as_slice() {
        [port] => ("127.0.0.1", *port),
        [bind, port] => (*bind, *port),
        _ => return Err(CliError::local(format!("动态转发规格格式错误：{spec}（应为 [bind:]port）"))),
    };
    if bind.trim().is_empty() {
        return Err(CliError::local("绑定地址不能为空"));
    }
    let port = parse_port_value(port_s, "绑定端口", false)?;
    Ok((bind.trim().to_string(), port))
}

fn parse_forward_rule(args: &ForwardArgs, host_id: &str) -> CliResult<PortForwardRule> {
    let count = usize::from(args.local.is_some())
        + usize::from(args.dynamic.is_some())
        + usize::from(args.remote.is_some());
    if count == 0 {
        return Err(CliError::local("必须指定 -L、-D 或 -R 之一"));
    }
    if count > 1 {
        return Err(CliError::local("只能指定 -L、-D、-R 中的一个"));
    }
    let mut rule = PortForwardRule {
        id: "cli-forward".to_string(),
        name: "cli-forward".to_string(),
        host_id: host_id.to_string(),
        ..Default::default()
    };
    if let Some(spec) = args.local.as_deref() {
        let (bind, port, target_host, target_port) = parse_lr_spec(spec, false)?;
        rule.kind = ForwardKind::Local;
        rule.bind_addr = bind;
        rule.bind_port = port;
        rule.target_host = target_host;
        rule.target_port = target_port;
    } else if let Some(spec) = args.remote.as_deref() {
        // Remote 允许 port=0 表示由远端分配。
        let (bind, port, target_host, target_port) = parse_lr_spec(spec, true)?;
        rule.kind = ForwardKind::Remote;
        rule.bind_addr = bind;
        rule.bind_port = port;
        rule.target_host = target_host;
        rule.target_port = target_port;
    } else if let Some(spec) = args.dynamic.as_deref() {
        let (bind, port) = parse_d_spec(spec)?;
        rule.kind = ForwardKind::Dynamic;
        rule.bind_addr = bind;
        rule.bind_port = port;
    }
    Ok(rule)
}

async fn cmd_forward(globals: &GlobalOpts, args: ForwardArgs) -> CliResult<u8> {
    let (paths, config) = load_config(globals)?;
    let host_cfg = resolve_host(&config, &args.host)?;
    let rule = parse_forward_rule(&args, &host_cfg.id)?;
    // 先注册 SIGINT 处理器（首次 poll 时安装），避免打印“已监听”后立刻收到信号时被默认处理杀掉。
    let mut signal_fut = Box::pin(tokio::signal::ctrl_c());
    let mut early_signal: Option<std::io::Result<()>> = None;
    tokio::select! {
        biased;
        res = &mut signal_fut => { early_signal = Some(res); }
        _ = tokio::task::yield_now() => {}
    }
    let setup = prepare_connect(globals, &paths, &config, host_cfg, None)?;
    let conn = connect_with_setup(&config, setup).await?;
    let registry = conn.registry.clone();
    let handle: crate::forward::SshHandle = conn.conn.handle.clone();
    let running =
        crate::forward::start_forward(&rule, 1, handle, &registry).await.map_err(CliError::local)?;
    match rule.kind {
        ForwardKind::Local => eprintln!(
            "wtui: 本地转发已监听 {} -> {}:{}",
            format_host_port(&running.bind_addr, running.actual_port),
            rule.target_host,
            rule.target_port
        ),
        ForwardKind::Dynamic => eprintln!(
            "wtui: 动态 SOCKS5 转发已监听 {}（仅无认证）",
            format_host_port(&running.bind_addr, running.actual_port)
        ),
        ForwardKind::Remote => eprintln!(
            "wtui: 远端转发已监听 {} -> {}:{}",
            format_host_port(&running.bind_addr, running.actual_port),
            rule.target_host,
            rule.target_port
        ),
    }
    let signal = match early_signal {
        Some(res) => res,
        None => signal_fut.await,
    };
    eprintln!("wtui: 收到中断信号，正在停止转发…");
    let _ = tokio::time::timeout(Duration::from_secs(3), running.stop()).await;
    drop(conn);
    signal.map_err(|e| CliError::local(format!("等待 Ctrl+C 信号失败：{e}")))?;
    Ok(EXIT_OK)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_code_constants() {
        assert_eq!((EXIT_OK, EXIT_TIMEOUT, EXIT_LOCAL_ERROR, EXIT_NO_STATUS), (0, 124, 125, 255));
    }

    #[test]
    fn parse_cp_remote_side_detection() {
        assert_eq!(
            parse_cp_args("host:/a/b", "/tmp/x").unwrap(),
            ("host".into(), "/a/b", "/tmp/x", CpDirection::Download)
        );
        assert_eq!(
            parse_cp_args("/tmp/x", "host:/a/b").unwrap(),
            ("host".into(), "/a/b", "/tmp/x", CpDirection::Upload)
        );
        let err = parse_cp_args("host:/a", "host2:/b").unwrap_err();
        assert_eq!(err.code, EXIT_LOCAL_ERROR);
        assert!(err.message.contains("不能同时"), "{}", err.message);
        let err = parse_cp_args("/a", "/b").unwrap_err();
        assert!(err.message.contains("<host>:<remote>"), "{}", err.message);
        // 本地路径中的冒号在含 / 时不会误判为远端。
        let (host, remote, local, dir) = parse_cp_args("./a:b", "host:/x").unwrap();
        assert_eq!((host.as_str(), remote, local, dir), ("host", "/x", "./a:b", CpDirection::Upload));
    }

    #[test]
    fn parse_forward_specs_local_dynamic_remote() {
        let l = ForwardArgs {
            host: "h".into(),
            local: Some("8080:10.0.0.1:80".into()),
            dynamic: None,
            remote: None,
        };
        let r = parse_forward_rule(&l, "hid").unwrap();
        assert_eq!(r.kind, ForwardKind::Local);
        assert_eq!(
            (r.bind_addr.as_str(), r.bind_port, r.target_host.as_str(), r.target_port),
            ("127.0.0.1", 8080, "10.0.0.1", 80)
        );

        let l2 = ForwardArgs {
            host: "h".into(),
            local: Some("127.0.0.2:9000:10.0.0.2:81".into()),
            dynamic: None,
            remote: None,
        };
        let r2 = parse_forward_rule(&l2, "hid").unwrap();
        assert_eq!(
            (r2.bind_addr.as_str(), r2.bind_port, r2.target_host.as_str(), r2.target_port),
            ("127.0.0.2", 9000, "10.0.0.2", 81)
        );

        let d = ForwardArgs { host: "h".into(), local: None, dynamic: Some("1080".into()), remote: None };
        let rd = parse_forward_rule(&d, "hid").unwrap();
        assert_eq!(rd.kind, ForwardKind::Dynamic);
        assert_eq!((rd.bind_addr.as_str(), rd.bind_port), ("127.0.0.1", 1080));

        let d2 =
            ForwardArgs { host: "h".into(), local: None, dynamic: Some("0.0.0.0:1081".into()), remote: None };
        let rd2 = parse_forward_rule(&d2, "hid").unwrap();
        assert_eq!((rd2.bind_addr.as_str(), rd2.bind_port), ("0.0.0.0", 1081));

        let rarg = ForwardArgs {
            host: "h".into(),
            local: None,
            dynamic: None,
            remote: Some("2222:127.0.0.1:22".into()),
        };
        let rr = parse_forward_rule(&rarg, "hid").unwrap();
        assert_eq!(rr.kind, ForwardKind::Remote);
        assert_eq!(
            (rr.bind_addr.as_str(), rr.bind_port, rr.target_host.as_str(), rr.target_port),
            ("127.0.0.1", 2222, "127.0.0.1", 22)
        );
        // Remote 允许 0（远端分配）。
        let r0 = ForwardArgs {
            host: "h".into(),
            local: None,
            dynamic: None,
            remote: Some("0:127.0.0.1:22".into()),
        };
        assert_eq!(parse_forward_rule(&r0, "hid").unwrap().bind_port, 0);

        // 缺省/非法。
        let none = ForwardArgs { host: "h".into(), local: None, dynamic: None, remote: None };
        assert!(parse_forward_rule(&none, "hid").unwrap_err().message.contains("-L"));
        let bad =
            ForwardArgs { host: "h".into(), local: Some("abc:host:22".into()), dynamic: None, remote: None };
        assert!(parse_forward_rule(&bad, "hid").unwrap_err().message.contains("绑定端口"));
        let bad2 =
            ForwardArgs { host: "h".into(), local: Some("80:host".into()), dynamic: None, remote: None };
        assert!(parse_forward_rule(&bad2, "hid").unwrap_err().message.contains("格式错误"));
        let zero_l =
            ForwardArgs { host: "h".into(), local: Some("0:host:22".into()), dynamic: None, remote: None };
        assert!(parse_forward_rule(&zero_l, "hid").is_err());
    }

    #[test]
    fn signal_exit_code_maps_known_and_unknown() {
        assert_eq!(signal_exit_code(&russh::Sig::TERM), 143);
        assert_eq!(signal_exit_code(&russh::Sig::INT), 130);
        assert_eq!(signal_exit_code(&russh::Sig::KILL), 137);
        assert_eq!(signal_exit_code(&russh::Sig::HUP), 129);
        assert_eq!(signal_exit_code(&russh::Sig::USR1), 138);
        assert_eq!(signal_exit_code(&russh::Sig::Custom("USR2".into())), 140);
        assert_eq!(signal_exit_code(&russh::Sig::Custom("WEIRD".into())), EXIT_NO_STATUS);
    }

    #[test]
    fn resolve_host_matches_id_unique_name_or_address() {
        let mut cfg = AppConfig::default();
        let mut a = HostConfig::new("id-1", "alpha", "10.0.0.1");
        a.port = 2222;
        let mut b = HostConfig::new("id-2", "beta", "10.0.0.2");
        b.name = "alpha".into();
        cfg.hosts.push(a);
        cfg.hosts.push(b);
        assert_eq!(resolve_host(&cfg, "id-1").unwrap().id, "id-1");
        assert_eq!(resolve_host(&cfg, "10.0.0.2").unwrap().id, "id-2");
        // 两个同名 alpha → 匹配不唯一。
        assert!(resolve_host(&cfg, "alpha").unwrap_err().message.contains("匹配到 2 个"));
        assert!(resolve_host(&cfg, "missing").is_err());
        // 同名唯一时可按名称匹配。
        cfg.hosts[1].name = "beta".into();
        assert_eq!(resolve_host(&cfg, "alpha").unwrap().id, "id-1");
    }

    #[test]
    fn remap_prefix_helpers_rewrite_remote_and_local_paths() {
        let mut plan = FilePlan::default();
        plan.set_direction(TransferDirection::Upload);
        plan.dirs_remote = vec!["/tmp/src".into(), "/tmp/src/sub".into()];
        plan.files = vec![FilePair { local: PathBuf::from("/l/a"), remote: "/tmp/src/a".into(), size: 1 }];
        remap_remote_prefix(&mut plan, "/tmp/src", "/dest/root");
        assert_eq!(plan.dirs_remote, vec!["/dest/root".to_string(), "/dest/root/sub".to_string()]);
        assert_eq!(plan.files[0].remote, "/dest/root/a");

        let mut dplan = FilePlan::default();
        dplan.set_direction(TransferDirection::Download);
        dplan.dirs_local = vec![PathBuf::from("/out/src"), PathBuf::from("/out/src/sub")];
        dplan.files = vec![FilePair { local: PathBuf::from("/out/src/a"), remote: "/r/a".into(), size: 1 }];
        remap_local_prefix(&mut dplan, Path::new("/out/src"), Path::new("/dest/root"));
        assert_eq!(dplan.dirs_local, vec![PathBuf::from("/dest/root"), PathBuf::from("/dest/root/sub")]);
        assert_eq!(dplan.files[0].local, PathBuf::from("/dest/root/a"));
        // 不应误改同前缀但非子路径的条目。
        let mut p2 = FilePlan { dirs_remote: vec!["/tmp/src2".into()], ..Default::default() };
        remap_remote_prefix(&mut p2, "/tmp/src", "/x");
        assert_eq!(p2.dirs_remote, vec!["/tmp/src2".to_string()]);
    }

    #[test]
    fn discover_windterm_finds_profiles_and_direct_file() {
        let dir = tempfile::tempdir().unwrap();
        let missing = discover_windterm_files(dir.path()).unwrap_err();
        assert!(missing.message.contains("找不到 WindTerm 会话文件"), "{}", missing.message);

        let session_dir = dir.path().join("profiles/default/terminal");
        std::fs::create_dir_all(&session_dir).unwrap();
        let file = session_dir.join("user.sessions");
        std::fs::write(&file, "[]").unwrap();
        assert_eq!(discover_windterm_files(dir.path()).unwrap(), vec![file.clone()]);
        assert_eq!(discover_windterm_files(&file).unwrap(), vec![file]);
        // 目录下直接放 user.sessions 也支持。
        let dir2 = tempfile::tempdir().unwrap();
        let direct = dir2.path().join("user.sessions");
        std::fs::write(&direct, "[]").unwrap();
        assert_eq!(discover_windterm_files(dir2.path()).unwrap(), vec![direct]);
    }

    #[test]
    fn prepare_hop_password_without_credential_ref_is_error() {
        let mut h = HostConfig::new("h", "alpha", "127.0.0.1");
        h.username = "root".into();
        h.auth = AuthKind::Password;
        let err = prepare_hop(&h, None, None).unwrap_err();
        assert_eq!(err.code, EXIT_LOCAL_ERROR);
        assert!(err.message.contains("绑定") && err.message.contains("credential_ref"), "{}", err.message);
    }

    #[test]
    fn prepare_hop_key_missing_path_and_encrypted_without_passphrase_error() {
        let mut h = HostConfig::new("h", "alpha", "127.0.0.1");
        h.username = "root".into();
        h.auth = AuthKind::Key;
        let err = prepare_hop(&h, None, None).unwrap_err();
        assert!(err.message.contains("--identity"), "{}", err.message);

        // 生成一个带口令的临时私钥用于验证：缺 key_passphrase_ref 时报 125 中文错误。
        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join("enc_key");
        let status = std::process::Command::new("/usr/bin/ssh-keygen")
            .args(["-t", "ed25519", "-N", "secret-pass", "-q", "-f"])
            .arg(&key)
            .status()
            .unwrap();
        assert!(status.success());
        h.private_key_path = Some(key.display().to_string());
        let err = prepare_hop(&h, None, None).unwrap_err();
        assert_eq!(err.code, EXIT_LOCAL_ERROR);
        assert!(
            err.message.contains("key_passphrase_ref") || err.message.contains("私钥"),
            "{}",
            err.message
        );
    }

    #[test]
    fn prepare_hop_identity_overrides_key_path_and_prefers_key() {
        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join("id_ed25519");
        let status = std::process::Command::new("/usr/bin/ssh-keygen")
            .args(["-t", "ed25519", "-N", "", "-q", "-f"])
            .arg(&key)
            .status()
            .unwrap();
        assert!(status.success());
        let mut h = HostConfig::new("h", "alpha", "127.0.0.1");
        h.username = "root".into();
        h.auth = AuthKind::Password;
        let prep = prepare_hop(&h, None, Some(&key)).unwrap();
        assert_eq!(prep.host.auth, AuthKind::KeyOrPassword, "identity 应优先尝试密钥并保留密码回退语义");
        assert_eq!(prep.host.private_key_path.as_deref(), Some(key.to_string_lossy().as_ref()));
    }

    #[test]
    fn build_proxy_rejects_userinfo_without_echoing() {
        let mut cfg = AppConfig::default();
        let hop = HostConfig::new("h", "alpha", "127.0.0.1");
        let err =
            build_proxy(&hop, Some("http://user:SUPERSECRET@proxy.local:8080"), &cfg, None).unwrap_err();
        assert_eq!(err.code, EXIT_LOCAL_ERROR);
        assert!(!err.message.contains("SUPERSECRET") && !err.message.contains("user:"), "{}", err.message);
        assert!(err.message.contains("userinfo") || err.message.contains("用户名"), "{}", err.message);
        // 协议/优先级：--proxy 覆盖 host.proxy_url 与 general.ssh_proxy。
        cfg.general.ssh_proxy = "socks5://127.0.0.1:1080".into();
        let mut h2 = hop.clone();
        h2.proxy_url = "http://127.0.0.1:3128".into();
        let p = build_proxy(&h2, Some("http://127.0.0.1:8888"), &cfg, None).unwrap().unwrap();
        assert_eq!(p.url, "http://127.0.0.1:8888");
        let p = build_proxy(&h2, None, &cfg, None).unwrap().unwrap();
        assert_eq!(p.url, "http://127.0.0.1:3128");
        let h3 = hop;
        let p = build_proxy(&h3, None, &cfg, None).unwrap().unwrap();
        assert_eq!(p.url, "socks5://127.0.0.1:1080");
    }

    #[test]
    fn proxy_credential_prefers_env() {
        std::env::set_var("WTUI_PROXY_USER", "proxyu");
        std::env::set_var("WTUI_PROXY_PASSWORD", "proxyp");
        let ans = proxy_credential_from_env_or_tty(Some("hint".into())).unwrap();
        assert_eq!(ans.username.as_deref(), Some("proxyu"));
        assert_eq!(ans.secret.as_str(), "proxyp");
        assert!(!format!("{ans:?}").contains("proxyp"));
        std::env::remove_var("WTUI_PROXY_USER");
        std::env::remove_var("WTUI_PROXY_PASSWORD");
    }

    #[test]
    fn prepare_hop_multi_pair_never_picks_random_and_accepts_unique_secret() {
        let dir = tempfile::tempdir().unwrap();
        let vpath = dir.path().join("vault.bin");
        let mut vault = Vault::create(&vpath, "master").unwrap();
        vault.set("c1", crate::vault::Credential::with_password("一", "u1", "p1"));
        vault.set("c2", crate::vault::Credential::with_password("二", "u2", "p2"));
        vault.set("c3", crate::vault::Credential::named("无密", "u3"));
        vault.save().unwrap();
        let vault = Vault::open(&vpath, "master").unwrap();

        let mut h = HostConfig::new("h", "alpha", "127.0.0.1");
        h.username = "fallback".into();
        h.auth = AuthKind::Password;
        h.credential_refs = vec!["c1".into(), "c2".into()];
        let err = prepare_hop(&h, Some(&vault), None).unwrap_err();
        assert_eq!(err.code, EXIT_LOCAL_ERROR);
        assert!(err.message.contains("多个有效配对凭证"), "{}", err.message);
        assert!(!err.message.contains("p1") && !err.message.contains("p2"));

        // 仅一个配对凭证含所需密码时可唯一确定并使用它。
        h.credential_refs = vec!["c3".into(), "c1".into()];
        let prepared = prepare_hop(&h, Some(&vault), None).unwrap();
        assert_eq!(prepared.host.username, "u1");
        assert_eq!(prepared.password.as_ref().map(|p| p.as_str()), Some("p1"));
    }
}
