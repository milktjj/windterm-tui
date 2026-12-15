//! windterm-tui 入口。
//!
//! 负责：命令行参数 → 配置/凭据加载 → 终端初始化 → 事件循环 → 动作执行。

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{bail, Result};
use clap::Parser;
use crossterm::event::{DisableMouseCapture, EnableMouseCapture};
use crossterm::execute;
use crossterm::terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::Rect;
use ratatui::Terminal;
use tokio::sync::mpsc;

use windterm_tui::app::{
    Action, App, AppEvent, ConfirmAction, CredentialSource, CredentialTarget, HostDraft,
    HostEditorModal, Modal, SftpEvent, SftpPanel, StatusKind, TextInputModal, TextTarget,
};
use windterm_tui::config::{AppConfig, AuthKind};
use windterm_tui::sftp::SftpClient;
use windterm_tui::ssh::{self, ConnectRequest, SshEvent};
use windterm_tui::ui;
use windterm_tui::vault::{Credential, Vault};
use windterm_tui::{config_path, prompt, vault_path};

/// 类 WindTerm 的 TUI SSH 客户端。
#[derive(Parser, Debug)]
#[command(name = "wtui", version, about, long_about = None)]
struct Cli {
    /// 使用指定的配置文件（默认 ~/.config/windterm-tui/config.toml）。
    #[arg(long, value_name = "PATH")]
    config: Option<PathBuf>,

    /// 使用指定的凭据库文件（默认 ~/.config/windterm-tui/vault.bin）。
    #[arg(long, value_name = "PATH")]
    vault: Option<PathBuf>,

    /// 不使用凭据库，也不提示主密码。
    #[arg(long)]
    no_vault: bool,

    /// 打开调试日志（写到 stderr）。
    #[arg(long)]
    verbose: bool,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    if cli.verbose {
        env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    }

    let cfg_path = cli.config.unwrap_or_else(config_path);
    let vault_file = cli.vault.unwrap_or_else(vault_path);

    let config = AppConfig::load(&cfg_path)?;
    let vault = unlock_vault(&vault_file, cli.no_vault)?;

    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    runtime.block_on(run(config, vault, cfg_path))
}

/// 解锁（或创建）凭据库。
fn unlock_vault(path: &std::path::Path, no_vault: bool) -> Result<Option<Vault>> {
    if no_vault {
        return Ok(None);
    }
    if Vault::exists(path) {
        for _ in 0..3 {
            match prompt::read_secret("主密码: ")? {
                Some(pw) => match Vault::open(path, &pw) {
                    Ok(v) => return Ok(Some(v)),
                    Err(e) => eprintln!("{e}"),
                },
                None => {
                    eprintln!("已跳过凭据库：本次不会使用已保存的密码。");
                    return Ok(None);
                }
            }
        }
        bail!("主密码错误次数过多，退出。");
    }
    match prompt::read_secret("设置主密码（直接回车表示不使用凭据库）: ")? {
        Some(pw) => Ok(Some(Vault::create(path, &pw)?)),
        None => {
            eprintln!("未启用凭据库：只能使用私钥认证或手动输入密码。");
            Ok(None)
        }
    }
}

/// 主循环。
async fn run(config: AppConfig, vault: Option<Vault>, cfg_path: PathBuf) -> Result<()> {
    let mut app = App::new(config, vault);

    let (app_tx, mut app_rx) = mpsc::unbounded_channel::<AppEvent>();
    let (ssh_tx, mut ssh_rx) = mpsc::unbounded_channel::<SshEvent>();

    // 转发 SSH 事件。
    {
        let tx = app_tx.clone();
        tokio::spawn(async move {
            while let Some(ev) = ssh_rx.recv().await {
                if tx.send(AppEvent::Ssh(ev)).is_err() {
                    break;
                }
            }
        });
    }

    // 读取终端输入的独立线程。
    {
        let tx = app_tx.clone();
        std::thread::spawn(move || loop {
            match crossterm::event::read() {
                Ok(ev) => {
                    if tx.send(AppEvent::Input(ev)).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        });
    }

    // 初始化终端。
    let mut stdout = std::io::stdout();
    enable_raw_mode()?;
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;
    terminal.hide_cursor()?;
    // 用真实终端尺寸初始化，避免第一帧尺寸不同步。
    if let Ok((w, h)) = crossterm::terminal::size() {
        app.term_size = (w, h);
    }

    let result = event_loop(&mut terminal, &mut app, &mut app_rx, &ssh_tx, &app_tx, &cfg_path).await;

    // 恢复终端。
    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen, DisableMouseCapture)?;
    terminal.show_cursor()?;
    result
}

/// 事件循环。
async fn event_loop(
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    app: &mut App,
    app_rx: &mut mpsc::UnboundedReceiver<AppEvent>,
    ssh_tx: &mpsc::UnboundedSender<SshEvent>,
    app_tx: &mpsc::UnboundedSender<AppEvent>,
    cfg_path: &std::path::Path,
) -> Result<()> {
    loop {
        // 1. 等待事件（最多 60ms 一轮，保证界面刷新）。
        tokio::select! {
            ev = app_rx.recv() => {
                let Some(ev) = ev else { break };
                let actions = match ev {
                    AppEvent::Input(e) => app.handle_event(e),
                    AppEvent::Ssh(e) => handle_ssh_event(app, e),
                    AppEvent::Sftp(e) => handle_sftp_event(app, e),
                };
                for action in actions {
                    exec_action(app, action, ssh_tx, app_tx, cfg_path).await;
                }
            }
            _ = tokio::time::sleep(Duration::from_millis(60)) => {}
        }

        // 2. 检测远端 shell 里的密码提示。
        if app.modal.is_none() && app.detect_password_prompt() {
            let session = app.active.unwrap_or(0);
            app.open_credential_picker(
                CredentialTarget::ShellPrompt { session },
                "选择密码（远端提示）",
            );
        }

        // 3. 同步终端尺寸。
        sync_terminal_size(app).await;

        // 4. 绘制。
        terminal.draw(|f| ui::draw(f, app))?;

        if app.quit {
            break;
        }
    }
    Ok(())
}

/// 处理 SSH 后台事件。
fn handle_ssh_event(app: &mut App, ev: SshEvent) -> Vec<Action> {
    match ev {
        SshEvent::Ready { session } => {
            let name = session.host.name.clone();
            let target = session.host.target();
            app.sessions.push(*session);
            app.active = Some(app.sessions.len() - 1);
            app.force_redraw = true;
            app.set_status(format!("已连接到 {name} ({target})"), StatusKind::Success);
            Vec::new()
        }
        SshEvent::ConnectFailed { message, .. } => {
            app.set_status(format!("连接失败：{message}"), StatusKind::Error);
            Vec::new()
        }
        SshEvent::Connected { .. } => Vec::new(),
        SshEvent::Closed { session } => {
            if let Some(s) = app.sessions.iter_mut().find(|s| s.id == session) {
                s.alive = false;
            }
            app.set_status("会话已关闭", StatusKind::Info);
            Vec::new()
        }
        SshEvent::Error { message, .. } => {
            app.set_status(format!("错误：{message}"), StatusKind::Error);
            Vec::new()
        }
        SshEvent::Output { session, data } => {
            app.on_ssh_output(session, &data);
            Vec::new()
        }
        SshEvent::NeedCredential { host_id, reply } => {
            app.open_credential_picker(
                CredentialTarget::ProtocolAuth { host_id, reply: Some(reply) },
                "选择密码（SSH 认证）",
            );
            Vec::new()
        }
    }
}

/// 处理 SFTP 后台事件。
fn handle_sftp_event(app: &mut App, ev: SftpEvent) -> Vec<Action> {
    match ev {
        SftpEvent::Home { session, path } => {
            if let Some(p) = app.sftp.as_mut() {
                if p.session == session {
                    p.cwd = path;
                }
            }
            Vec::new()
        }
        SftpEvent::Listed { session, entries } => {
            if let Some(p) = app.sftp.as_mut() {
                if p.session == session {
                    p.entries = entries;
                    p.selected = 0;
                    p.busy = false;
                    p.message = None;
                }
            }
            Vec::new()
        }
        SftpEvent::Progress { session, done, total } => {
            if let Some(p) = app.sftp.as_mut() {
                if p.session == session {
                    let pct = if total > 0 { done * 100 / total } else { 0 };
                    p.message = Some(format!("进度 {done}/{total} 字节（{pct}%）"));
                }
            }
            Vec::new()
        }
        SftpEvent::Done { session, message } => {
            if let Some(p) = app.sftp.as_mut() {
                if p.session == session {
                    p.message = Some(message.clone());
                    p.busy = false;
                }
            }
            app.set_status(message, StatusKind::Success);
            Vec::new()
        }
        SftpEvent::Failed { session, message } => {
            if let Some(p) = app.sftp.as_mut() {
                if p.session == session {
                    p.message = Some(message.clone());
                    p.busy = false;
                }
            }
            app.set_status(message, StatusKind::Error);
            Vec::new()
        }
    }
}

/// 同步终端尺寸并通知远端。
async fn sync_terminal_size(app: &mut App) {
    // 以真实终端尺寸为准（PTY / 终端窗口变化都会反映在这里）。
    if let Ok((w, h)) = crossterm::terminal::size() {
        app.term_size = (w, h);
    }
    let (w, h) = app.term_size;
    if w == 0 || h == 0 {
        return;
    }
    let layout = ui::compute_layout(Rect::new(0, 0, w, h), app);
    let cols = layout.terminal.width;
    let rows = layout.terminal.height;
    if cols == 0 || rows == 0 {
        return;
    }
    let mut changed: Vec<(usize, u16, u16)> = Vec::new();
    for s in &mut app.sessions {
        if s.term.size() != (cols, rows) {
            s.term.resize(cols, rows);
            changed.push((s.id, cols, rows));
        }
    }
    for (id, c, r) in changed {
        if let Some(s) = app.sessions.iter().find(|s| s.id == id) {
            let _ = s.resize(c, r).await;
        }
    }
}

/// 执行动作。
async fn exec_action(
    app: &mut App,
    action: Action,
    ssh_tx: &mpsc::UnboundedSender<SshEvent>,
    app_tx: &mpsc::UnboundedSender<AppEvent>,
    cfg_path: &std::path::Path,
) {
    match action {
        Action::None | Action::ResizeAll { .. } => {}
        Action::SendInput { session, bytes } => {
            if let Some(s) = app.sessions.iter().find(|s| s.id == session) {
                let _ = s.send(&bytes).await;
            }
        }
        Action::Connect { host_id, password } => {
            do_connect(app, &host_id, password, ssh_tx);
        }
        Action::Disconnect => {
            if let Some(idx) = app.active {
                let id = app.sessions[idx].id;
                if let Some(s) = app.sessions.iter().find(|s| s.id == id) {
                    s.close().await;
                }
                app.sessions.remove(idx);
                app.active = if app.sessions.is_empty() {
                    None
                } else {
                    Some(idx.min(app.sessions.len() - 1))
                };
                app.force_redraw = true;
                app.set_status("已断开连接", StatusKind::Info);
            }
        }
        Action::Reconnect => {
            if let Some(idx) = app.active {
                let host_id = app.sessions[idx].host.id.clone();
                app.sessions.remove(idx);
                app.active = if app.sessions.is_empty() {
                    None
                } else {
                    Some(idx.min(app.sessions.len() - 1))
                };
                app.force_redraw = true;
                do_connect(app, &host_id, None, ssh_tx);
            }
        }
        Action::NextSession => {
            if !app.sessions.is_empty() {
                let cur = app.active.unwrap_or(0);
                app.active = Some((cur + 1) % app.sessions.len());
                app.force_redraw = true;
            }
        }
        Action::PrevSession => {
            if !app.sessions.is_empty() {
                let cur = app.active.unwrap_or(0);
                app.active = Some((cur + app.sessions.len() - 1) % app.sessions.len());
                app.force_redraw = true;
            }
        }
        Action::ToggleSftp => {
            toggle_sftp(app).await;
        }
        Action::NewHost => {
            let draft = HostDraft {
                id: String::new(),
                name: String::new(),
                host: String::new(),
                port: "22".into(),
                username: whoami(),
                auth: AuthKind::Password,
                private_key_path: String::new(),
                note: String::new(),
            };
            app.modal = Some(Modal::HostEditor(HostEditorModal {
                draft,
                field: 0,
                editing: true,
                is_new: true,
                error: None,
            }));
        }
        Action::EditHost => {
            if let Some(h) = app.hosts.get(app.selected_host).cloned() {
                app.modal = Some(Modal::HostEditor(HostEditorModal {
                    draft: HostDraft::from_host(&h),
                    field: 0,
                    editing: false,
                    is_new: false,
                    error: None,
                }));
            }
        }
        Action::DeleteHost => {
            if let Some(h) = app.hosts.get(app.selected_host).cloned() {
                app.modal = Some(Modal::Confirm(windterm_tui::app::ConfirmModal {
                    message: format!("确定要删除主机 “{}” 吗？", h.name),
                    action: ConfirmAction::DeleteHost(h.id),
                }));
            }
        }
        Action::SaveHost { draft, is_new } => {
            let mut host = draft.to_host();
            if host.name.trim().is_empty() {
                host.name = host.host.clone();
            }
            if is_new {
                host.id = format!("host-{}", unique_id());
                app.hosts.push(host);
            } else if let Some(existing) = app.hosts.iter_mut().find(|h| h.id == draft.id) {
                *existing = host;
            }
            match app.save_config(cfg_path) {
                Ok(()) => app.set_status("主机已保存", StatusKind::Success),
                Err(e) => app.set_status(e, StatusKind::Error),
            }
        }
        Action::ImportSshConfig => {
            import_ssh_config(app);
        }
        Action::SetHostPassword => {
            if let Some(h) = app.hosts.get(app.selected_host).cloned() {
                app.modal = Some(Modal::TextInput(TextInputModal {
                    title: "设置登录密码".into(),
                    hint: "输入该主机的 SSH 登录密码（加密保存到凭据库）".into(),
                    input: String::new(),
                    target: TextTarget::SetHostPassword { host_id: h.id },
                    error: None,
                }));
            }
        }
        Action::SetHostKeyPassphrase => {
            if let Some(h) = app.hosts.get(app.selected_host).cloned() {
                app.modal = Some(Modal::TextInput(TextInputModal {
                    title: "设置私钥口令".into(),
                    hint: "输入该主机私钥的口令（加密保存到凭据库）".into(),
                    input: String::new(),
                    target: TextTarget::SetHostKeyPassphrase { host_id: h.id },
                    error: None,
                }));
            }
        }
        Action::SubmitMasterPassword { .. } => {
            app.set_status("主密码只能在启动时输入", StatusKind::Error);
        }
        Action::PickCredential { item, target } => {
            match item.source {
                CredentialSource::Manual => {
                    app.modal = Some(Modal::TextInput(TextInputModal {
                        title: "手动输入密码".into(),
                        hint: "输入密码后回车".into(),
                        input: String::new(),
                        target: TextTarget::ManualPassword { target: Box::new(target) },
                        error: None,
                    }));
                }
                CredentialSource::Vault(id) => {
                    let password =
                        app.vault.as_ref().and_then(|v| v.password(&id)).map(|s| s.to_string());
                    app.apply_credential(target, password).await;
                }
            }
        }
        Action::CancelCredential { target } => {
            if let CredentialTarget::ProtocolAuth { reply, .. } = target {
                if let Some(tx) = reply {
                    let _ = tx.send(None);
                }
            }
            app.set_status("已取消凭据选择", StatusKind::Info);
        }
        Action::SubmitTextInput { input, target } => {
            submit_text_input(app, input, target, app_tx, cfg_path).await;
        }
        Action::ConfirmAction(action) => {
            confirm_action(app, action, app_tx);
        }
        Action::SftpEnterDir { session, path } => {
            let dir = if path == ".." {
                windterm_tui::sftp::remote_parent(&current_dir(app, session))
            } else {
                path
            };
            sftp_list(app, app_tx, session, dir);
        }
        Action::SftpRefresh { session } => {
            let dir = current_dir(app, session);
            sftp_list(app, app_tx, session, dir);
        }
        Action::SftpUpload { session } => {
            app.modal = Some(Modal::TextInput(TextInputModal {
                title: "上传文件".into(),
                hint: "输入本地文件路径（支持 ~）".into(),
                input: String::new(),
                target: TextTarget::SftpUploadPath { session },
                error: None,
            }));
        }
        Action::SftpDownload { session, remote } => {
            let remote = if remote.is_empty() {
                match app.sftp.as_ref().and_then(|p| p.entries.get(p.selected)) {
                    Some(e) => e.path.clone(),
                    None => return,
                }
            } else {
                remote
            };
            let dir = app.config.general.download_dir.clone();
            let name = windterm_tui::sftp::remote_file_name(&remote).to_string();
            let local = windterm_tui::sftp::join_remote(&dir, &name);
            sftp_download(app, app_tx, session, remote, local);
        }
        Action::SftpMkdir { session } => {
            app.modal = Some(Modal::TextInput(TextInputModal {
                title: "新建目录".into(),
                hint: "输入新目录名".into(),
                input: String::new(),
                target: TextTarget::SftpMkdir { session },
                error: None,
            }));
        }
        Action::SftpRename { session } => {
            let path = match app.sftp.as_ref().and_then(|p| p.entries.get(p.selected)) {
                Some(e) => e.path.clone(),
                None => return,
            };
            app.modal = Some(Modal::TextInput(TextInputModal {
                title: "重命名".into(),
                hint: "输入新的名称".into(),
                input: windterm_tui::sftp::remote_file_name(&path).to_string(),
                target: TextTarget::SftpRename { session, path },
                error: None,
            }));
        }
        Action::SftpRemove { session } => {
            let path = match app.sftp.as_ref().and_then(|p| p.entries.get(p.selected)) {
                Some(e) => e.path.clone(),
                None => return,
            };
            app.modal = Some(Modal::Confirm(windterm_tui::app::ConfirmModal {
                message: format!("确定要删除 {path} 吗？"),
                action: ConfirmAction::DeleteRemote { session, path },
            }));
        }
        Action::CopySelection => {
            app.set_status("暂不支持从远端复制，请使用终端自身的复制功能", StatusKind::Info);
        }
        Action::PasteFromClipboard => {
            app.set_status("请使用 Ctrl+Shift+V 或终端的粘贴功能", StatusKind::Info);
        }
    }
}

/// 当前 SFTP 目录。
fn current_dir(app: &App, session: usize) -> String {
    app.sftp
        .as_ref()
        .filter(|p| p.session == session)
        .map(|p| p.cwd.clone())
        .unwrap_or_else(|| ".".to_string())
}

/// 提交文本输入。
async fn submit_text_input(
    app: &mut App,
    input: String,
    target: TextTarget,
    app_tx: &mpsc::UnboundedSender<AppEvent>,
    cfg_path: &std::path::Path,
) {
    match target {
        TextTarget::ManualPassword { target } => {
            app.apply_credential(*target, if input.is_empty() { None } else { Some(input) }).await;
        }
        TextTarget::SetHostPassword { host_id } => {
            let label = app
                .hosts
                .iter()
                .find(|h| h.id == host_id)
                .map(|h| h.target())
                .unwrap_or_else(|| host_id.clone());
            let Some(vault) = app.vault.as_mut() else {
                app.set_status("未启用凭据库，无法保存密码", StatusKind::Error);
                return;
            };
            let mut cred = vault.get(&host_id).cloned().unwrap_or_else(|| Credential::new(label.clone()));
            cred.label = label;
            cred.password = Some(input);
            vault.set(&host_id, cred);
            match vault.save() {
                Ok(()) => {
                    if let Some(h) = app.hosts.iter_mut().find(|h| h.id == host_id) {
                        h.credential_ref = Some(host_id.clone());
                    }
                    let _ = app.save_config(cfg_path);
                    app.set_status("密码已保存到凭据库", StatusKind::Success);
                }
                Err(e) => app.set_status(format!("保存凭据失败: {e}"), StatusKind::Error),
            }
        }
        TextTarget::SetHostKeyPassphrase { host_id } => {
            let label = app
                .hosts
                .iter()
                .find(|h| h.id == host_id)
                .map(|h| format!("{} 私钥口令", h.target()))
                .unwrap_or_else(|| host_id.clone());
            let Some(vault) = app.vault.as_mut() else {
                app.set_status("未启用凭据库，无法保存私钥口令", StatusKind::Error);
                return;
            };
            let mut cred = vault.get(&host_id).cloned().unwrap_or_else(|| Credential::new(label.clone()));
            cred.label = label;
            cred.key_passphrase = Some(input);
            vault.set(&host_id, cred);
            match vault.save() {
                Ok(()) => {
                    if let Some(h) = app.hosts.iter_mut().find(|h| h.id == host_id) {
                        h.key_passphrase_ref = Some(host_id.clone());
                    }
                    let _ = app.save_config(cfg_path);
                    app.set_status("私钥口令已保存到凭据库", StatusKind::Success);
                }
                Err(e) => app.set_status(format!("保存凭据失败: {e}"), StatusKind::Error),
            }
        }
        TextTarget::SftpMkdir { session } => {
            let dir = current_dir(app, session);
            let path = windterm_tui::sftp::join_remote(&dir, &input);
            sftp_mkdir(app, app_tx, session, path);
        }
        TextTarget::SftpRename { session, path } => {
            let dir = windterm_tui::sftp::remote_parent(&path);
            let new_path = windterm_tui::sftp::join_remote(&dir, &input);
            sftp_rename(app, app_tx, session, path, new_path);
        }
        TextTarget::SftpDownloadPath { session, remote } => {
            sftp_download(app, app_tx, session, remote, input);
        }
        TextTarget::SftpUploadPath { session } => {
            let dir = current_dir(app, session);
            let name = std::path::Path::new(&input)
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "upload.bin".to_string());
            let remote = windterm_tui::sftp::join_remote(&dir, &name);
            sftp_upload(app, app_tx, session, input, remote);
        }
    }
}

/// 执行确认动作。
fn confirm_action(
    app: &mut App,
    action: ConfirmAction,
    app_tx: &mpsc::UnboundedSender<AppEvent>,
) {
    match action {
        ConfirmAction::DeleteHost(id) => {
            app.hosts.retain(|h| h.id != id);
            if app.selected_host >= app.hosts.len() {
                app.selected_host = app.hosts.len().saturating_sub(1);
            }
            app.set_status("主机已删除", StatusKind::Success);
        }
        ConfirmAction::DeleteRemote { session, path } => {
            sftp_remove(app, app_tx, session, path);
        }
        ConfirmAction::DisconnectSession(id) => {
            app.sessions.retain(|s| s.id != id);
        }
    }
}

/// 发起连接。
fn do_connect(
    app: &mut App,
    host_id: &str,
    password: Option<String>,
    ssh_tx: &mpsc::UnboundedSender<SshEvent>,
) {
    let Some(host) = app.config.host(host_id).cloned() else {
        app.set_status("找不到该主机", StatusKind::Error);
        return;
    };
    let key_passphrase = host
        .key_passphrase_ref
        .as_ref()
        .and_then(|r| app.vault.as_ref().and_then(|v| v.password(r)))
        .map(|s| s.to_string());
    let known = app.config.known_hosts.get(&host.known_hosts_key()).cloned();
    let (cols, rows) = app.term_size;
    let req = ConnectRequest {
        host,
        password,
        key_passphrase,
        cols: cols.max(20),
        rows: rows.max(5),
    };
    let session_id = app.next_session_id;
    app.next_session_id += 1;
    app.set_status(format!("正在连接 {} ...", req.host.target()), StatusKind::Info);

    let tx = ssh_tx.clone();
    tokio::spawn(async move {
        match ssh::connect(req, known, tx.clone(), session_id).await {
            Ok(session) => {
                let _ = tx.send(SshEvent::Ready { session: Box::new(session) });
            }
            Err(e) => {
                let _ = tx.send(SshEvent::ConnectFailed {
                    session: session_id,
                    message: e.to_string(),
                });
            }
        }
    });
}

/// 打开 / 关闭 SFTP 面板。
async fn toggle_sftp(app: &mut App) {
    if app.sftp_visible {
        app.sftp_visible = false;
        app.sftp = None;
        app.sftp_client = None;
        app.force_redraw = true;
        return;
    }
    let Some(idx) = app.active else {
        app.set_status("请先连接到一个主机", StatusKind::Info);
        return;
    };
    let handle = app.sessions[idx].handle.clone();
    match ssh::open_sftp(&handle).await {
        Ok(session) => {
            let client = SftpClient::start(session);
            app.sftp_client = Some(client);
            app.sftp_visible = true;
            app.sftp = Some(SftpPanel {
                session: app.sessions[idx].id,
                cwd: String::new(),
                entries: Vec::new(),
                selected: 0,
                show_hidden: app.config.general.show_hidden_files,
                busy: true,
                message: Some("正在连接 SFTP…".into()),
            });
            app.force_redraw = true;
        }
        Err(e) => {
            app.set_status(format!("打开 SFTP 失败: {e}"), StatusKind::Error);
        }
    }
}

/// 列出远程目录。
fn sftp_list(
    app: &mut App,
    app_tx: &mpsc::UnboundedSender<AppEvent>,
    session: usize,
    path: String,
) {
    let Some(client) = app.sftp_client.clone() else { return };
    let show_hidden = app.sftp.as_ref().map(|p| p.show_hidden).unwrap_or(false);
    let tx = app_tx.clone();
    tokio::spawn(async move {
        let res = client.list(&path, show_hidden).await;
        let _ = tx.send(AppEvent::Sftp(match res {
            Ok(entries) => SftpEvent::Listed { session, entries },
            Err(e) => SftpEvent::Failed { session, message: e },
        }));
    });
}

/// 上传。
fn sftp_upload(
    app: &mut App,
    app_tx: &mpsc::UnboundedSender<AppEvent>,
    session: usize,
    local: String,
    remote: String,
) {
    let Some(client) = app.sftp_client.clone() else { return };
    let local_path = windterm_tui::ssh::expand_tilde(&local);
    let tx = app_tx.clone();
    let (ptx, mut prx) = mpsc::unbounded_channel::<(u64, u64)>();
    let ptx2 = tx.clone();
    tokio::spawn(async move {
        while let Some((done, total)) = prx.recv().await {
            let _ = ptx2.send(AppEvent::Sftp(SftpEvent::Progress { session, done, total }));
        }
    });
    tokio::spawn(async move {
        let res = client.upload(&local_path, &remote, Some(ptx)).await;
        let _ = tx.send(AppEvent::Sftp(match res {
            Ok(msg) => SftpEvent::Done { session, message: msg },
            Err(e) => SftpEvent::Failed { session, message: e },
        }));
    });
}

/// 下载。
fn sftp_download(
    app: &mut App,
    app_tx: &mpsc::UnboundedSender<AppEvent>,
    session: usize,
    remote: String,
    local: String,
) {
    let Some(client) = app.sftp_client.clone() else { return };
    let local_path = windterm_tui::ssh::expand_tilde(&local);
    let tx = app_tx.clone();
    let (ptx, mut prx) = mpsc::unbounded_channel::<(u64, u64)>();
    let ptx2 = tx.clone();
    tokio::spawn(async move {
        while let Some((done, total)) = prx.recv().await {
            let _ = ptx2.send(AppEvent::Sftp(SftpEvent::Progress { session, done, total }));
        }
    });
    tokio::spawn(async move {
        let res = client.download(&remote, &local_path, Some(ptx)).await;
        let _ = tx.send(AppEvent::Sftp(match res {
            Ok(msg) => SftpEvent::Done { session, message: msg },
            Err(e) => SftpEvent::Failed { session, message: e },
        }));
    });
}

/// 新建目录。
fn sftp_mkdir(
    app: &mut App,
    app_tx: &mpsc::UnboundedSender<AppEvent>,
    session: usize,
    path: String,
) {
    let Some(client) = app.sftp_client.clone() else { return };
    let tx = app_tx.clone();
    tokio::spawn(async move {
        let res = client.mkdir(&path).await;
        let _ = tx.send(AppEvent::Sftp(match res {
            Ok(msg) => SftpEvent::Done { session, message: msg },
            Err(e) => SftpEvent::Failed { session, message: e },
        }));
    });
}

/// 重命名。
fn sftp_rename(
    app: &mut App,
    app_tx: &mpsc::UnboundedSender<AppEvent>,
    session: usize,
    old: String,
    new: String,
) {
    let Some(client) = app.sftp_client.clone() else { return };
    let tx = app_tx.clone();
    tokio::spawn(async move {
        let res = client.rename(&old, &new).await;
        let _ = tx.send(AppEvent::Sftp(match res {
            Ok(msg) => SftpEvent::Done { session, message: msg },
            Err(e) => SftpEvent::Failed { session, message: e },
        }));
    });
}

/// 删除。
fn sftp_remove(
    app: &mut App,
    app_tx: &mpsc::UnboundedSender<AppEvent>,
    session: usize,
    path: String,
) {
    let Some(client) = app.sftp_client.clone() else { return };
    let tx = app_tx.clone();
    tokio::spawn(async move {
        let res = client.remove(&path).await;
        let _ = tx.send(AppEvent::Sftp(match res {
            Ok(msg) => SftpEvent::Done { session, message: msg },
            Err(e) => SftpEvent::Failed { session, message: e },
        }));
    });
}

/// 导入 `~/.ssh/config`。
fn import_ssh_config(app: &mut App) {
    let Some(path) = windterm_tui::ssh_config::default_path() else {
        app.set_status("找不到 ~/.ssh/config", StatusKind::Error);
        return;
    };
    match windterm_tui::ssh_config::parse_file(&path) {
        Ok(entries) => {
            let hosts = windterm_tui::ssh_config::to_host_configs(&entries);
            if hosts.is_empty() {
                app.set_status("~/.ssh/config 里没有可导入的主机", StatusKind::Info);
                return;
            }
            let mut added = 0;
            for h in hosts {
                if app
                    .hosts
                    .iter()
                    .any(|e| e.host == h.host && e.port == h.port && e.username == h.username)
                {
                    continue;
                }
                app.hosts.push(h);
                added += 1;
            }
            app.set_status(format!("已从 ~/.ssh/config 导入 {added} 个主机"), StatusKind::Success);
        }
        Err(e) => app.set_status(format!("读取 ~/.ssh/config 失败: {e}"), StatusKind::Error),
    }
}

/// 当前用户名。
fn whoami() -> String {
    std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .unwrap_or_else(|_| "root".to_string())
}

/// 生成一个简单唯一 id。
fn unique_id() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}
