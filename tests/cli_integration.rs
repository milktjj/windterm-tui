//! R9 CLI 非交互模式集成测试：通过 `std::process::Command` 运行真实 `wtui` 二进制，
//! 配合临时 sshd 夹具验证 exec / cp / forward / hosts / import 与退出码契约。

mod common;

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windterm_tui::config::{AppConfig, AuthKind, HostConfig};
use windterm_tui::vault::{Credential, Vault};

use common::{free_port, start_echo_server, TestSshd, TestUser};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_wtui")
}

struct RunResult {
    code: Option<i32>,
    stdout: String,
    stderr: String,
    timed_out: bool,
}

impl RunResult {
    fn combined(&self) -> String {
        format!("{}{}", self.stdout, self.stderr)
    }
}

fn build_command(dir: &Path, args: &[&str], envs: &[(&str, &str)], stdin_data: Option<&str>) -> Command {
    let mut cmd = Command::new(bin());
    cmd.args(args);
    cmd.env("HOME", dir);
    cmd.env("XDG_CONFIG_HOME", dir.join("xdg"));
    cmd.env_remove("WTUI_MASTER_PASSWORD");
    cmd.env_remove("WTUI_PROXY_USER");
    cmd.env_remove("WTUI_PROXY_PASSWORD");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    if stdin_data.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    cmd
}

fn run_cli(dir: &Path, args: &[&str], envs: &[(&str, &str)], stdin_data: Option<&str>) -> RunResult {
    run_cli_timeout(dir, args, envs, stdin_data, Duration::from_secs(25))
}

fn run_cli_timeout(
    dir: &Path,
    args: &[&str],
    envs: &[(&str, &str)],
    stdin_data: Option<&str>,
    timeout: Duration,
) -> RunResult {
    let mut cmd = build_command(dir, args, envs, stdin_data);
    let mut child = cmd.spawn().expect("启动 wtui 失败");
    if let Some(data) = stdin_data {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(data.as_bytes());
        }
    }
    let mut stdout_pipe = child.stdout.take().expect("stdout pipe");
    let mut stderr_pipe = child.stderr.take().expect("stderr pipe");
    let out_thread = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout_pipe.read_to_end(&mut buf);
        buf
    });
    let err_thread = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stderr_pipe.read_to_end(&mut buf);
        buf
    });
    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    let status = loop {
        match child.try_wait().expect("等待 wtui 失败") {
            Some(s) => break Some(s),
            None => {
                if Instant::now() >= deadline {
                    timed_out = true;
                    let _ = child.kill();
                    break child.wait().ok();
                }
                thread::sleep(Duration::from_millis(10));
            }
        }
    };
    let stdout = String::from_utf8_lossy(&out_thread.join().unwrap()).to_string();
    let stderr = String::from_utf8_lossy(&err_thread.join().unwrap()).to_string();
    RunResult { code: status.and_then(|s| s.code()), stdout, stderr, timed_out }
}

fn save_config(path: &Path, hosts: Vec<HostConfig>) -> PathBuf {
    let cfg = AppConfig { hosts, ..Default::default() };
    cfg.save(path).expect("保存测试配置失败");
    path.to_path_buf()
}

fn key_host(sshd: &TestSshd, id: &str, name: &str) -> HostConfig {
    let mut h = HostConfig::new(id, name, sshd.host());
    h.port = sshd.port;
    h.username = sshd.user.clone();
    h.auth = AuthKind::Key;
    h.private_key_path = Some(sshd.client_key.display().to_string());
    h
}

fn gen_key(path: &Path, passphrase: &str) {
    let status = Command::new("/usr/bin/ssh-keygen")
        .args(["-t", "ed25519", "-N", passphrase, "-q", "-f"])
        .arg(path)
        .status()
        .expect("运行 ssh-keygen 失败");
    assert!(status.success(), "ssh-keygen 失败");
}

fn assert_local_error(result: &RunResult, needle: &str) {
    assert_eq!(result.code, Some(125), "期望退出码 125，实际 {:?}，stderr={}", result.code, result.stderr);
    assert!(!result.timed_out, "命令不应挂起");
    assert!(result.stderr.starts_with("wtui: "), "stderr 应以 wtui: 开头：{:?}", result.stderr);
    assert!(result.stderr.contains(needle), "stderr 缺少 {needle:?}：{}", result.stderr);
}

// ---- 参数解析 / help / hosts list / import ---------------------------------

#[test]
fn cli_help_parsing_hosts_list_and_config_errors() {
    let dir = tempfile::tempdir().unwrap();
    let help = run_cli(dir.path(), &["--help"], &[], None);
    assert_eq!(help.code, Some(0), "stderr={}", help.stderr);
    for needle in ["hosts", "exec", "cp", "forward", "import", "--password-stdin", "--proxy"] {
        assert!(help.stdout.contains(needle), "--help 缺少 {needle}：{}", help.stdout);
    }
    let exec_help = run_cli(dir.path(), &["exec", "--help"], &[], None);
    assert_eq!(exec_help.code, Some(0));
    for needle in ["--timeout", "--request-pty", "--identity", "COMMAND", "wtui exec"] {
        assert!(exec_help.stdout.contains(needle), "exec --help 缺少 {needle}：{}", exec_help.stdout);
    }
    let version = run_cli(dir.path(), &["-V"], &[], None);
    assert_eq!(version.code, Some(0));
    assert!(version.stdout.contains("wtui"), "{}", version.stdout);
    let bad_flag = run_cli(dir.path(), &["--definitely-unknown"], &[], None);
    assert_eq!(bad_flag.code, Some(125));
    assert!(bad_flag.stderr.starts_with("wtui: "), "{}", bad_flag.stderr);
    let missing_cmd = run_cli(dir.path(), &["exec", "somehost"], &[], None);
    assert_eq!(missing_cmd.code, Some(125));
    assert!(missing_cmd.stderr.starts_with("wtui: "), "{}", missing_cmd.stderr);

    // hosts list：全局选项可置于子命令前后；不解锁 vault（错误主密码仍成功）。
    let cfg_path = dir.path().join("cfg").join("config.toml");
    let mut h = HostConfig::new("h-1", "alpha", "10.0.0.1");
    h.port = 2222;
    h.username = "ops".into();
    h.auth = AuthKind::Password;
    h.credential_refs = vec!["cred-1".into()];
    save_config(&cfg_path, vec![h]);
    let vault_path = cfg_path.parent().unwrap().join("vault.bin");
    let mut vault = Vault::create(&vault_path, "real-master").unwrap();
    vault.set("cred-1", Credential::with_password("vault-cred", "ops", "HOST-VAULT-SECRET"));
    vault.save().unwrap();
    let cfg_s = cfg_path.to_string_lossy().to_string();
    for args in
        [vec!["--config", cfg_s.as_str(), "hosts", "list"], vec!["hosts", "list", "--config", cfg_s.as_str()]]
    {
        let r = run_cli(dir.path(), &args, &[("WTUI_MASTER_PASSWORD", "wrong-master")], None);
        assert_eq!(r.code, Some(0), "hosts list 不应解锁 vault：{:?} {}", r.code, r.stderr);
        assert!(r.stdout.contains("h-1\talpha\t10.0.0.1:2222\tops\t"), "{}", r.stdout);
        assert!(!r.combined().contains("HOST-VAULT-SECRET"));
        assert!(!r.combined().contains("real-master"));
    }
    let no_vault = run_cli(dir.path(), &["--no-vault", "--config", &cfg_s, "hosts", "list"], &[], None);
    assert_eq!(no_vault.code, Some(0));

    // 配置语法错误 / 校验错误 → 125，stderr 前缀 wtui:。
    let bad_cfg = dir.path().join("bad.toml");
    std::fs::write(&bad_cfg, "this is not = toml [[[").unwrap();
    let bad_s = bad_cfg.to_string_lossy().to_string();
    let r = run_cli(dir.path(), &["--config", &bad_s, "hosts", "list"], &[], None);
    assert_eq!(r.code, Some(125));
    assert!(r.stderr.starts_with("wtui: "), "{}", r.stderr);

    let invalid_cfg = dir.path().join("invalid.toml");
    std::fs::write(&invalid_cfg, "[general]\nwheel_scroll_lines = 0\n").unwrap();
    let invalid_s = invalid_cfg.to_string_lossy().to_string();
    let r = run_cli(dir.path(), &["--config", &invalid_s, "hosts", "list"], &[], None);
    assert_eq!(r.code, Some(125));
    assert!(r.stderr.contains("wheel_scroll_lines"), "{}", r.stderr);
}

#[test]
fn cli_import_windterm_prefixed_array_dry_run_45_of_52() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("user.sessions");
    let mut sessions = Vec::new();
    for i in 0..45 {
        sessions.push(serde_json::json!({
            "session.uuid": format!("u-ssh-{i}"),
            "session.label": format!("ssh-{i}"),
            "session.target": format!("10.119.10.{}", i + 1),
            "session.port": 22,
            "session.protocol": "SSH",
            "session.description": "desc",
            "session.group": "default",
            "ssh.verifyServerFingerprint": false
        }));
    }
    for i in 0..7 {
        sessions.push(serde_json::json!({
            "session.uuid": format!("u-shell-{i}"),
            "session.label": format!("shell-{i}"),
            "session.target": format!("local-{i}"),
            "session.port": 22,
            "session.protocol": "Shell",
            "session.description": "desc",
            "session.group": "local",
            "ssh.verifyServerFingerprint": false
        }));
    }
    std::fs::write(&file, serde_json::to_string(&sessions).unwrap()).unwrap();
    let cfg_path = dir.path().join("cfg").join("config.toml");
    let cfg_s = cfg_path.to_string_lossy().to_string();
    let file_s = file.to_string_lossy().to_string();

    let dry =
        run_cli(dir.path(), &["--config", &cfg_s, "import", "windterm", &file_s, "--dry-run"], &[], None);
    assert_eq!(dry.code, Some(0), "stderr={}", dry.stderr);
    assert!(dry.stdout.contains("新增 45 台主机"), "{}", dry.stdout);
    assert!(dry.stdout.contains("跳过已存在/重复 0 台"), "{}", dry.stdout);
    assert!(dry.stdout.contains("跳过非 SSH 协议 7 台"), "{}", dry.stdout);
    assert!(dry.stdout.contains("dry-run"), "{}", dry.stdout);
    assert!(!dry.stderr.contains("shell-"), "Shell 会话不应产生警告：{}", dry.stderr);
    assert!(!dry.stderr.contains("未知字段"), "前缀字段不应报未知：{}", dry.stderr);
    assert!(!cfg_path.exists(), "dry-run 不应创建配置文件");
}

#[test]
fn cli_import_windterm_prefixed_array_with_duplicate_hosts_dry_run_39_of_52() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("user.sessions");
    let mut sessions = Vec::new();
    let dup_groups: &[(&str, usize)] = &[
        ("10.119.2.37", 2),
        ("10.119.2.140", 3),
        ("10.119.2.163", 2),
        ("10.119.6.186", 2),
        ("10.119.15.165", 2),
    ];
    let mut seq = 0usize;
    for (host, count) in dup_groups {
        for i in 0..*count {
            sessions.push(serde_json::json!({
                "session.uuid": format!("u-dup-{seq}"),
                "session.label": format!("{host}-label-{i}"),
                "session.target": host,
                "session.port": 22,
                "session.protocol": "SSH",
                "session.description": "desc",
                "session.group": "default",
                "ssh.verifyServerFingerprint": false
            }));
            seq += 1;
        }
    }
    for i in 0..34 {
        sessions.push(serde_json::json!({
            "session.uuid": format!("u-single-{i}"),
            "session.label": format!("single-{i}"),
            "session.target": format!("10.119.10.{}", i + 1),
            "session.port": 22,
            "session.protocol": "SSH",
            "session.description": "desc",
            "session.group": "default",
            "ssh.verifyServerFingerprint": false
        }));
    }
    for i in 0..7 {
        sessions.push(serde_json::json!({
            "session.uuid": format!("u-shell-{i}"),
            "session.label": format!("shell-{i}"),
            "session.target": format!("local-{i}"),
            "session.port": 22,
            "session.protocol": if i % 2 == 0 { "Shell" } else { "shell" },
            "session.description": "desc",
            "session.group": "local",
            "ssh.verifyServerFingerprint": false
        }));
    }
    assert_eq!(sessions.len(), 52);
    std::fs::write(&file, serde_json::to_string(&sessions).unwrap()).unwrap();
    let cfg_path = dir.path().join("cfg").join("config.toml");
    let cfg_s = cfg_path.to_string_lossy().to_string();
    let file_s = file.to_string_lossy().to_string();

    let dry =
        run_cli(dir.path(), &["--config", &cfg_s, "import", "windterm", &file_s, "--dry-run"], &[], None);
    assert_eq!(dry.code, Some(0), "stderr={}", dry.stderr);
    assert!(dry.stdout.contains("新增 39 台主机"), "{}", dry.stdout);
    assert!(dry.stdout.contains("跳过已存在/重复 6 台"), "{}", dry.stdout);
    assert!(dry.stdout.contains("跳过非 SSH 协议 7 台"), "{}", dry.stdout);
    assert!(dry.stdout.contains("dry-run"), "{}", dry.stdout);
    assert_eq!(dry.stderr.matches("跳过重复会话").count(), 6, "应保留 6 条重复会话警告：{}", dry.stderr);
    assert!(!dry.stderr.contains("shell-"), "Shell 会话不应产生警告：{}", dry.stderr);
    assert!(!dry.stderr.contains("未知字段"), "前缀字段不应报未知：{}", dry.stderr);
    assert!(!cfg_path.exists(), "dry-run 不应创建配置文件");
}

#[test]
fn cli_import_windterm_dry_run_dedupe_and_no_secrets() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("windterm");
    let p1 = project.join("profiles/default/terminal");
    let p2 = project.join("profiles/work/terminal");
    std::fs::create_dir_all(&p1).unwrap();
    std::fs::create_dir_all(&p2).unwrap();
    let file1 = p1.join("user.sessions");
    let file2 = p2.join("user.sessions");
    std::fs::write(
        &file1,
        r#"{"sessions":[
            {"name":"web","host":"10.0.0.1","port":2222,"userName":"root","authentication":"password","password":"TOP-SECRET-PW"},
            {"name":"db","host":"10.0.0.2","port":22,"userName":"deploy","authentication":"publickey","privateKey":"/keys/id_ed25519"}
        ]}"#,
    )
    .unwrap();
    std::fs::write(
        &file2,
        r#"[{"name":"cache","host":"10.0.0.3","port":22,"user":"ops","authentication":"key_or_password","keyPassphrase":"SECRET-PASSPHRASE"}]"#,
    )
    .unwrap();

    let cfg_path = dir.path().join("cfg").join("config.toml");
    let cfg_s = cfg_path.to_string_lossy().to_string();
    let project_s = project.to_string_lossy().to_string();

    // dry-run：只打印摘要，不写盘。
    let dry =
        run_cli(dir.path(), &["--config", &cfg_s, "import", "windterm", &project_s, "--dry-run"], &[], None);
    assert_eq!(dry.code, Some(0), "stderr={}", dry.stderr);
    assert!(dry.stdout.contains("新增 3"), "{}", dry.stdout);
    assert!(dry.stdout.contains("请绑定 wtui 凭证"), "{}", dry.stdout);
    assert!(dry.stdout.contains("dry-run"), "{}", dry.stdout);
    assert!(!dry.combined().contains("TOP-SECRET-PW"), "{}", dry.combined());
    assert!(!dry.combined().contains("SECRET-PASSPHRASE"), "{}", dry.combined());
    assert!(!cfg_path.exists(), "dry-run 不应创建配置文件");

    // 实际导入：仅写主机，敏感字段不落盘，摘要含跳过提示。
    let real = run_cli(dir.path(), &["--config", &cfg_s, "import", "windterm", &project_s], &[], None);
    assert_eq!(real.code, Some(0), "stderr={}", real.stderr);
    assert!(real.stdout.contains("新增 3"), "{}", real.stdout);
    assert!(real.stdout.contains("请绑定 wtui 凭证"), "{}", real.stdout);
    assert!(!real.combined().contains("TOP-SECRET-PW"));
    assert!(!real.combined().contains("SECRET-PASSPHRASE"));
    let text = std::fs::read_to_string(&cfg_path).unwrap();
    for secret in ["TOP-SECRET-PW", "SECRET-PASSPHRASE"] {
        assert!(!text.contains(secret), "配置泄露敏感原文：{text}");
    }
    let saved = AppConfig::load(&cfg_path).unwrap();
    assert_eq!(saved.hosts.len(), 3);
    let web = saved.hosts.iter().find(|h| h.name == "web").unwrap();
    assert_eq!((web.host.as_str(), web.port, web.username.as_str()), ("10.0.0.1", 2222, "root"));
    assert_eq!(web.auth, AuthKind::Password);
    let db = saved.hosts.iter().find(|h| h.name == "db").unwrap();
    assert_eq!(db.auth, AuthKind::Key);
    assert_eq!(db.private_key_path.as_deref(), Some("/keys/id_ed25519"));
    let cache = saved.hosts.iter().find(|h| h.name == "cache").unwrap();
    assert_eq!(cache.auth, AuthKind::KeyOrPassword);
    let ids_before: Vec<String> = saved.hosts.iter().map(|h| h.id.clone()).collect();

    // 再次导入：按 host+port+user 去重，不覆盖已有主机。
    let again = run_cli(dir.path(), &["--config", &cfg_s, "import", "windterm", &project_s], &[], None);
    assert_eq!(again.code, Some(0), "stderr={}", again.stderr);
    assert!(again.stdout.contains("新增 0"), "{}", again.stdout);
    assert!(again.stdout.contains("跳过"), "{}", again.stdout);
    let saved2 = AppConfig::load(&cfg_path).unwrap();
    assert_eq!(saved2.hosts.len(), 3);
    let ids_after: Vec<String> = saved2.hosts.iter().map(|h| h.id.clone()).collect();
    assert_eq!(ids_before, ids_after, "已有主机 id 不应被覆盖");

    // 直接文件路径导入。
    let cfg2 = dir.path().join("cfg2").join("config.toml");
    let cfg2_s = cfg2.to_string_lossy().to_string();
    let file1_s = file1.to_string_lossy().to_string();
    let direct = run_cli(dir.path(), &["--config", &cfg2_s, "import", "windterm", &file1_s], &[], None);
    assert_eq!(direct.code, Some(0), "stderr={}", direct.stderr);
    assert_eq!(AppConfig::load(&cfg2).unwrap().hosts.len(), 2);

    // 不存在的目录 → 125。
    let missing = run_cli(
        dir.path(),
        &["--config", &cfg_s, "import", "windterm", "/nonexistent/windterm-dir"],
        &[],
        None,
    );
    assert_local_error(&missing, "路径不存在");
}

// ---- exec ------------------------------------------------------------------

#[test]
fn cli_exec_key_auth_outputs_pty_timeout_signal_and_errors() {
    let sshd = TestSshd::start_pubkey().expect("启动临时 sshd");
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");
    let mut hosts = vec![key_host(&sshd, "h-key", "alpha")];
    let mut bad_key = key_host(&sshd, "bad-key", "badkey");
    bad_key.private_key_path = Some("/nonexistent/wtui/test_key".into());
    hosts.push(bad_key);
    let mut nocred = HostConfig::new("pass-host", "passhost", sshd.host());
    nocred.port = sshd.port;
    nocred.username = sshd.user.clone();
    nocred.auth = AuthKind::Password;
    hosts.push(nocred);
    let mut unreachable = key_host(&sshd, "unreach", "unreach");
    unreachable.port = 1;
    hosts.push(unreachable);
    save_config(&cfg_path, hosts);
    let cfg_s = cfg_path.to_string_lossy().to_string();

    // 多参数按单个空格拼接，按 id 匹配；全局选项可位于子命令后。
    let r = run_cli(
        dir.path(),
        &["exec", "--config", &cfg_s, "h-key", "--", "echo", "hello", "world"],
        &[],
        None,
    );
    assert_eq!(r.code, Some(0), "stderr={}", r.stderr);
    assert_eq!(r.stdout, "hello world\n");
    assert!(r.stderr.is_empty(), "stderr={}", r.stderr);

    // 按唯一名称、按 host 地址匹配。
    let r = run_cli(dir.path(), &["--config", &cfg_s, "exec", "alpha", "--", "echo", "BY_NAME"], &[], None);
    assert_eq!(r.code, Some(0), "stderr={}", r.stderr);
    assert_eq!(r.stdout, "BY_NAME\n");
    // 多台同地址主机按 host 地址匹配会报不唯一（125）；单台时可按地址匹配。
    let dup =
        run_cli(dir.path(), &["--config", &cfg_s, "exec", "127.0.0.1", "--", "echo", "BY_ADDR"], &[], None);
    assert_local_error(&dup, "匹配到");
    let cfg_addr = dir.path().join("addr.toml");
    save_config(&cfg_addr, vec![key_host(&sshd, "h-addr", "addronly")]);
    let cfg_addr_s = cfg_addr.to_string_lossy().to_string();
    let r = run_cli(
        dir.path(),
        &["--config", &cfg_addr_s, "exec", "127.0.0.1", "--", "echo", "BY_ADDR"],
        &[],
        None,
    );
    assert_eq!(r.code, Some(0), "stderr={}", r.stderr);
    assert_eq!(r.stdout, "BY_ADDR\n");

    // stdout / stderr 分流 + 远端非零退出码原样透传。
    let script = "printf 'OUT_LINE\\n'; printf 'ERR_LINE\\n' >&2; exit 7";
    let r = run_cli(dir.path(), &["--config", &cfg_s, "exec", "h-key", "--", script], &[], None);
    assert_eq!(r.code, Some(7), "stderr={}", r.stderr);
    assert_eq!(r.stdout, "OUT_LINE\n");
    assert_eq!(r.stderr, "ERR_LINE\n");

    // 远端恰好返回 124/125 时原样透传（不额外打印 wtui: 本地错误）。
    for code in [124, 125] {
        let script = format!("exit {code}");
        let r = run_cli(dir.path(), &["--config", &cfg_s, "exec", "h-key", "--", &script], &[], None);
        assert_eq!(r.code, Some(code), "stderr={}", r.stderr);
        assert!(!r.stderr.contains("wtui:"), "{}", r.stderr);
    }

    // --timeout 本地超时 → 124，stderr 以 wtui: 区分。
    let start = Instant::now();
    let r = run_cli(
        dir.path(),
        &["--config", &cfg_s, "exec", "--timeout", "1", "h-key", "--", "sleep 10"],
        &[],
        None,
    );
    assert_eq!(r.code, Some(124), "stderr={}", r.stderr);
    assert!(!r.timed_out, "测试进程自身不应超时");
    assert!(start.elapsed() < Duration::from_secs(8), "超时过久：{:?}", start.elapsed());
    assert!(r.stderr.starts_with("wtui: "), "{}", r.stderr);
    assert!(r.stderr.contains("超时"), "{}", r.stderr);

    // --request-pty：远端 stdin/stdout 为 TTY，输出合并。
    let pty_check = "if [ -t 0 ] && [ -t 1 ]; then echo PTY_YES; else echo PTY_NO; fi";
    let r = run_cli(
        dir.path(),
        &["--config", &cfg_s, "exec", "--request-pty", "h-key", "--", pty_check],
        &[],
        None,
    );
    assert_eq!(r.code, Some(0), "stderr={}", r.stderr);
    assert!(r.stdout.contains("PTY_YES"), "stdout={} stderr={}", r.stdout, r.stderr);
    let r = run_cli(dir.path(), &["--config", &cfg_s, "exec", "h-key", "--", pty_check], &[], None);
    assert_eq!(r.code, Some(0), "stderr={}", r.stderr);
    assert!(r.stdout.contains("PTY_NO"), "stdout={} stderr={}", r.stdout, r.stderr);

    // 远端被信号终止 → 128+signal（TERM=15 → 143）。
    let r = run_cli(dir.path(), &["--config", &cfg_s, "exec", "h-key", "--", "kill -TERM $$"], &[], None);
    assert_eq!(r.code, Some(143), "stderr={}", r.stderr);

    // 密码认证无 credential_ref → 125 提示绑定凭证，不挂起。
    let r = run_cli(dir.path(), &["--config", &cfg_s, "exec", "pass-host", "--", "echo", "x"], &[], None);
    assert_local_error(&r, "绑定");
    assert!(r.stderr.contains("credential_ref"), "{}", r.stderr);

    // --identity 覆盖私钥路径并优先 key。
    let r = run_cli(
        dir.path(),
        &[
            "--config",
            &cfg_s,
            "exec",
            "--identity",
            &sshd.client_key.display().to_string(),
            "bad-key",
            "--",
            "echo",
            "IDENTITY_OK",
        ],
        &[],
        None,
    );
    assert_eq!(r.code, Some(0), "stderr={}", r.stderr);
    assert_eq!(r.stdout, "IDENTITY_OK\n");

    // --proxy 含 userinfo → 125 且不回显秘密。
    let r = run_cli(
        dir.path(),
        &[
            "--config",
            &cfg_s,
            "--proxy",
            "http://user:SUPERSECRET@127.0.0.1:8080",
            "exec",
            "h-key",
            "--",
            "echo",
            "never",
        ],
        &[],
        None,
    );
    assert_local_error(&r, "userinfo");
    assert!(!r.combined().contains("SUPERSECRET"), "{}", r.combined());

    // 代理连接失败 → 125。
    let closed = free_port().unwrap();
    let proxy_url = format!("http://127.0.0.1:{closed}");
    let r = run_cli(
        dir.path(),
        &["--config", &cfg_s, "--proxy", &proxy_url, "exec", "h-key", "--", "echo", "never"],
        &[],
        None,
    );
    assert_eq!(r.code, Some(125), "stderr={}", r.stderr);
    assert!(r.stderr.starts_with("wtui: "), "{}", r.stderr);

    // 连接失败 → 125。
    let r = run_cli(dir.path(), &["--config", &cfg_s, "exec", "unreach", "--", "echo", "x"], &[], None);
    assert_local_error(&r, "连接失败");
}

#[test]
fn cli_exec_password_vault_keypassphrase_and_key_or_password_fallback() {
    let user = TestUser::create("cli").expect("创建临时用户失败");
    let sshd = TestSshd::start(true, Some(&user.name)).expect("启动临时 sshd");
    let dir = tempfile::tempdir().unwrap();

    // 加密私钥并加入 authorized_keys。
    let enc_key = dir.path().join("enc_key");
    gen_key(&enc_key, "key-pass-123");
    let enc_pub = std::fs::read_to_string(dir.path().join("enc_key.pub")).unwrap();
    let auth_keys = sshd.dir.path().join("authorized_keys");
    let mut existing = std::fs::read_to_string(&auth_keys).unwrap();
    if !existing.ends_with('\n') {
        existing.push('\n');
    }
    existing.push_str(&enc_pub);
    std::fs::write(&auth_keys, existing).unwrap();
    // sshd 以目标用户身份读取 authorized_keys，需保证临时目录可穿越、文件可读。
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(sshd.dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&auth_keys, std::fs::Permissions::from_mode(0o644)).unwrap();
    }

    // 未授权的普通私钥，用于 KeyOrPassword 回退。
    let other_key = dir.path().join("other_key");
    gen_key(&other_key, "");

    let master = "cli-master-pw";
    let vault_path = dir.path().join("vault.bin");
    let mut vault = Vault::create(&vault_path, master).unwrap();
    vault.set("cred-pw", Credential::with_password("user cred", &user.name, &user.password));
    vault.set("cred-wrong", Credential::with_password("wrong", &user.name, "definitely-wrong-pw"));
    vault.set(
        "cred-kp",
        Credential {
            name: "key pass".into(),
            username: user.name.clone(),
            password: None,
            key_passphrase: Some("key-pass-123".into()),
        },
    );
    vault.save().unwrap();

    let mk = |id: &str, auth: AuthKind| {
        let mut h = HostConfig::new(id, id, sshd.host());
        h.port = sshd.port;
        h.username = user.name.clone();
        h.auth = auth;
        h
    };
    let mut pw = mk("pw-host", AuthKind::Password);
    pw.credential_refs = vec!["cred-pw".into()];
    let mut wrong_pw = mk("wrong-pw", AuthKind::Password);
    wrong_pw.credential_refs = vec!["cred-wrong".into()];
    let nocred = mk("nocred", AuthKind::Password);
    let mut enc = mk("enc-host", AuthKind::Key);
    enc.private_key_path = Some(enc_key.display().to_string());
    enc.key_passphrase_ref = Some("cred-kp".into());
    let mut enc_missing = mk("enc-missing", AuthKind::Key);
    enc_missing.private_key_path = Some(enc_key.display().to_string());
    let mut fallback = mk("fallback", AuthKind::KeyOrPassword);
    fallback.private_key_path = Some(other_key.display().to_string());
    fallback.credential_refs = vec!["cred-pw".into()];
    let mut fallback_nopw = mk("fallback-nopw", AuthKind::KeyOrPassword);
    fallback_nopw.private_key_path = Some(other_key.display().to_string());

    let cfg_path = dir.path().join("config.toml");
    save_config(&cfg_path, vec![pw, wrong_pw, nocred, enc, enc_missing, fallback, fallback_nopw]);
    let cfg_s = cfg_path.to_string_lossy().to_string();

    // 环境变量主密码 + 密码认证。
    let r = run_cli(
        dir.path(),
        &["--config", &cfg_s, "exec", "pw-host", "--", "echo", "PW_OK"],
        &[("WTUI_MASTER_PASSWORD", master)],
        None,
    );
    assert_eq!(r.code, Some(0), "stderr={}", r.stderr);
    assert_eq!(r.stdout, "PW_OK\n");
    for secret in [user.password.as_str(), master] {
        assert!(!r.combined().contains(secret), "输出泄露秘密：{}", r.combined());
    }

    // --password-stdin（stdin 第一行，仅主密码；环境变量未设置）。
    let r = run_cli(
        dir.path(),
        &["--config", &cfg_s, "exec", "--password-stdin", "pw-host", "--", "echo", "STDIN_OK"],
        &[],
        Some(&format!("{master}\nignored-second-line\n")),
    );
    assert_eq!(r.code, Some(0), "stderr={}", r.stderr);
    assert_eq!(r.stdout, "STDIN_OK\n");

    // 错误主密码 / 无主密码来源（无 TTY 不挂起）/ --no-vault → 125。
    let r = run_cli(
        dir.path(),
        &["--config", &cfg_s, "exec", "pw-host", "--", "echo", "x"],
        &[("WTUI_MASTER_PASSWORD", "wrong-master")],
        None,
    );
    assert_eq!(r.code, Some(125), "stderr={}", r.stderr);
    assert!(r.stderr.starts_with("wtui: "), "{}", r.stderr);
    assert!(r.stderr.contains("解锁凭据库失败") || r.stderr.contains("主密码错误"), "{}", r.stderr);

    let r = run_cli(dir.path(), &["--config", &cfg_s, "exec", "pw-host", "--", "echo", "x"], &[], None);
    assert_local_error(&r, "主密码");

    let r = run_cli(
        dir.path(),
        &["--no-vault", "--config", &cfg_s, "exec", "pw-host", "--", "echo", "x"],
        &[],
        None,
    );
    assert_local_error(&r, "--no-vault");

    // 错误密码 → 认证失败 125，不泄露密码。
    let r = run_cli(
        dir.path(),
        &["--config", &cfg_s, "exec", "wrong-pw", "--", "echo", "x"],
        &[("WTUI_MASTER_PASSWORD", master)],
        None,
    );
    assert_local_error(&r, "认证失败");
    assert!(!r.combined().contains("definitely-wrong-pw"));

    // 无绑定凭证 → 125 提示绑定。
    let r = run_cli(
        dir.path(),
        &["--config", &cfg_s, "exec", "nocred", "--", "echo", "x"],
        &[("WTUI_MASTER_PASSWORD", master)],
        None,
    );
    assert_local_error(&r, "绑定");

    // 带口令私钥 + key_passphrase_ref 成功；缺少口令来源时 125 且不挂起。
    let r = run_cli(
        dir.path(),
        &["--config", &cfg_s, "exec", "enc-host", "--", "echo", "ENC_OK"],
        &[("WTUI_MASTER_PASSWORD", master)],
        None,
    );
    assert_eq!(r.code, Some(0), "stderr={}", r.stderr);
    assert_eq!(r.stdout, "ENC_OK\n");
    assert!(!r.combined().contains("key-pass-123"));

    let start = Instant::now();
    let r = run_cli(
        dir.path(),
        &["--config", &cfg_s, "exec", "enc-missing", "--", "echo", "x"],
        &[("WTUI_MASTER_PASSWORD", master)],
        None,
    );
    assert_eq!(r.code, Some(125), "stderr={}", r.stderr);
    assert!(!r.timed_out && start.elapsed() < Duration::from_secs(10), "不应挂起");
    assert!(r.stderr.starts_with("wtui: "), "{}", r.stderr);
    assert!(r.stderr.contains("key_passphrase_ref") || r.stderr.contains("私钥"), "{}", r.stderr);
    assert!(!r.combined().contains("key-pass-123"));

    // KeyOrPassword：密钥被拒后回退绑定密码；没有密码绑定时 125 提示绑定凭证。
    let r = run_cli(
        dir.path(),
        &["--config", &cfg_s, "exec", "fallback", "--", "echo", "FALLBACK_OK"],
        &[("WTUI_MASTER_PASSWORD", master)],
        None,
    );
    assert_eq!(r.code, Some(0), "stderr={}", r.stderr);
    assert_eq!(r.stdout, "FALLBACK_OK\n");

    let r = run_cli(
        dir.path(),
        &["--config", &cfg_s, "exec", "fallback-nopw", "--", "echo", "x"],
        &[("WTUI_MASTER_PASSWORD", master)],
        None,
    );
    assert_eq!(r.code, Some(125), "stderr={}", r.stderr);
    assert!(r.stderr.starts_with("wtui: "), "{}", r.stderr);
    assert!(r.stderr.contains("绑定") || r.stderr.contains("--identity"), "{}", r.stderr);
}

// ---- cp --------------------------------------------------------------------

fn remote_temp_path(host_id: &str, path: &Path) -> String {
    format!("{host_id}:{}", path.display())
}

fn list_names(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .map(|rd| rd.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().to_string()).collect())
        .unwrap_or_default()
}

#[test]
fn cli_cp_upload_download_directory_force_and_auth_error() {
    let sshd = TestSshd::start_pubkey().expect("启动临时 sshd");
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");
    let mut hosts = vec![key_host(&sshd, "h-cp", "cp-host")];
    let mut nocred = HostConfig::new("cp-nocred", "cpnocred", sshd.host());
    nocred.port = sshd.port;
    nocred.username = sshd.user.clone();
    nocred.auth = AuthKind::Password;
    hosts.push(nocred);
    save_config(&cfg_path, hosts);
    let cfg_s = cfg_path.to_string_lossy().to_string();

    let local = dir.path().join("local");
    std::fs::create_dir_all(&local).unwrap();
    let remote = tempfile::tempdir().unwrap();
    let local_file = local.join("a.txt");
    std::fs::write(&local_file, "hello-upload\n").unwrap();
    let local_s = local_file.to_string_lossy().to_string();
    let remote_file = remote.path().join("a_remote.txt");
    let remote_arg = remote_temp_path("h-cp", &remote_file);

    // 上传单文件。
    let r = run_cli(dir.path(), &["--config", &cfg_s, "cp", &local_s, &remote_arg], &[], None);
    assert_eq!(r.code, Some(0), "stderr={}", r.stderr);
    assert_eq!(std::fs::read_to_string(&remote_file).unwrap(), "hello-upload\n");
    assert!(r.stderr.contains("上传"), "{}", r.stderr);
    assert!(
        list_names(remote.path()).iter().all(|n| !n.contains(".wtui-")),
        "不应残留临时/备份文件：{:?}",
        list_names(remote.path())
    );

    // 下载单文件。
    let local_out = local.join("downloaded.txt");
    let local_out_s = local_out.to_string_lossy().to_string();
    let r = run_cli(
        dir.path(),
        &["--config", &cfg_s, "cp", &remote_temp_path("h-cp", &remote_file), &local_out_s],
        &[],
        None,
    );
    assert_eq!(r.code, Some(0), "stderr={}", r.stderr);
    assert_eq!(std::fs::read_to_string(&local_out).unwrap(), "hello-upload\n");
    assert!(r.stderr.contains("下载"), "{}", r.stderr);
    assert!(
        list_names(&local).iter().all(|n| !n.contains(".wtui-")),
        "本地不应残留临时文件：{:?}",
        list_names(&local)
    );

    // 目标已存在且无 --force → 125，且不覆盖。
    let local_new = local.join("b.txt");
    std::fs::write(&local_new, "v1").unwrap();
    let target_remote = remote.path().join("b_remote.txt");
    let target_arg = remote_temp_path("h-cp", &target_remote);
    let r = run_cli(
        dir.path(),
        &["--config", &cfg_s, "cp", &local_new.to_string_lossy(), &target_arg],
        &[],
        None,
    );
    assert_eq!(r.code, Some(0), "stderr={}", r.stderr);
    std::fs::write(&local_new, "v2-updated").unwrap();
    let r = run_cli(
        dir.path(),
        &["--config", &cfg_s, "cp", &local_new.to_string_lossy(), &target_arg],
        &[],
        None,
    );
    assert_local_error(&r, "--force");
    assert_eq!(std::fs::read_to_string(&target_remote).unwrap(), "v1");
    let r = run_cli(
        dir.path(),
        &["--config", &cfg_s, "cp", "--force", &local_new.to_string_lossy(), &target_arg],
        &[],
        None,
    );
    assert_eq!(r.code, Some(0), "stderr={}", r.stderr);
    assert_eq!(std::fs::read_to_string(&target_remote).unwrap(), "v2-updated");
    assert!(list_names(remote.path()).iter().all(|n| !n.contains(".wtui-")));

    // 下载覆盖已有本地目标：无 --force → 125，有 --force → 替换。
    std::fs::write(&local_out, "local-existing").unwrap();
    let r = run_cli(
        dir.path(),
        &["--config", &cfg_s, "cp", &remote_temp_path("h-cp", &remote_file), &local_out_s],
        &[],
        None,
    );
    assert_local_error(&r, "--force");
    assert_eq!(std::fs::read_to_string(&local_out).unwrap(), "local-existing");
    let r = run_cli(
        dir.path(),
        &["--config", &cfg_s, "cp", "--force", &remote_temp_path("h-cp", &remote_file), &local_out_s],
        &[],
        None,
    );
    assert_eq!(r.code, Some(0), "stderr={}", r.stderr);
    assert_eq!(std::fs::read_to_string(&local_out).unwrap(), "hello-upload\n");

    // 目录递归上传：跳过符号链接。
    let src_dir = local.join("src_tree");
    std::fs::create_dir_all(src_dir.join("sub")).unwrap();
    std::fs::write(src_dir.join("root.txt"), "root-file").unwrap();
    std::fs::write(src_dir.join("sub/leaf.txt"), "leaf-file").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(src_dir.join("root.txt"), src_dir.join("link.txt")).unwrap();
    let remote_dir_target = remote.path().join("uploaded_tree");
    let r = run_cli(
        dir.path(),
        &[
            "--config",
            &cfg_s,
            "cp",
            &src_dir.to_string_lossy(),
            &remote_temp_path("h-cp", &remote_dir_target),
        ],
        &[],
        None,
    );
    assert_eq!(r.code, Some(0), "stderr={}", r.stderr);
    assert_eq!(std::fs::read_to_string(remote_dir_target.join("root.txt")).unwrap(), "root-file");
    assert_eq!(std::fs::read_to_string(remote_dir_target.join("sub/leaf.txt")).unwrap(), "leaf-file");
    assert!(!remote_dir_target.join("link.txt").exists(), "不应跟随/复制符号链接");

    // 目录递归下载：跳过符号链接，目标目录名与远端不同也能正确映射。
    let remote_src_dir = remote.path().join("remote_tree");
    std::fs::create_dir_all(remote_src_dir.join("sub")).unwrap();
    std::fs::write(remote_src_dir.join("r.txt"), "r-remote").unwrap();
    std::fs::write(remote_src_dir.join("sub/s.txt"), "s-remote").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(remote_src_dir.join("r.txt"), remote_src_dir.join("lnk.txt")).unwrap();
    let local_target_dir = local.join("downloaded_tree");
    let r = run_cli(
        dir.path(),
        &[
            "--config",
            &cfg_s,
            "cp",
            &remote_temp_path("h-cp", &remote_src_dir),
            &local_target_dir.to_string_lossy(),
        ],
        &[],
        None,
    );
    assert_eq!(r.code, Some(0), "stderr={}", r.stderr);
    assert_eq!(std::fs::read_to_string(local_target_dir.join("r.txt")).unwrap(), "r-remote");
    assert_eq!(std::fs::read_to_string(local_target_dir.join("sub/s.txt")).unwrap(), "s-remote");
    assert!(!local_target_dir.join("lnk.txt").exists(), "不应下载符号链接");

    // 认证错误 → 125。
    let r = run_cli(
        dir.path(),
        &["--config", &cfg_s, "cp", &local_s, &remote_temp_path("cp-nocred", &remote_file)],
        &[],
        None,
    );
    assert_local_error(&r, "绑定");
}

// ---- forward ---------------------------------------------------------------

struct ForwardProc {
    child: Option<Child>,
    pid: u32,
    stderr: Arc<Mutex<String>>,
    reader: Option<JoinHandle<()>>,
}

impl ForwardProc {
    fn spawn(dir: &Path, args: &[&str]) -> Self {
        let mut cmd = build_command(dir, args, &[], None);
        cmd.stdout(Stdio::null()).stderr(Stdio::piped());
        let mut child = cmd.spawn().expect("启动 wtui forward 失败");
        let pid = child.id();
        let mut pipe = child.stderr.take().expect("stderr pipe");
        let stderr = Arc::new(Mutex::new(String::new()));
        let sink = stderr.clone();
        let reader = thread::spawn(move || {
            let mut buf = [0u8; 512];
            loop {
                match pipe.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => sink.lock().unwrap().push_str(&String::from_utf8_lossy(&buf[..n])),
                }
            }
        });
        Self { child: Some(child), pid, stderr, reader: Some(reader) }
    }

    fn stderr_text(&self) -> String {
        self.stderr.lock().unwrap().clone()
    }

    fn wait_listening(&mut self, needle: &str, timeout: Duration) -> String {
        let deadline = Instant::now() + timeout;
        loop {
            let text = self.stderr_text();
            if text.contains(needle) {
                return text;
            }
            if let Some(child) = self.child.as_mut() {
                if let Ok(Some(status)) = child.try_wait() {
                    thread::sleep(Duration::from_millis(50));
                    panic!("转发进程提前退出（{status}）：{}", self.stderr_text());
                }
            }
            if Instant::now() >= deadline {
                let text = self.stderr_text();
                self.kill();
                panic!("等待 {needle:?} 超时，stderr={text}");
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn send_sigint(&self) {
        let status =
            Command::new("kill").arg("-INT").arg(self.pid.to_string()).status().expect("发送 SIGINT 失败");
        assert!(status.success(), "kill -INT 失败");
    }

    fn wait_exit(&mut self, timeout: Duration) -> (Option<i32>, String) {
        let deadline = Instant::now() + timeout;
        let status = loop {
            match self.child.as_mut().expect("child 已取走").try_wait() {
                Ok(Some(s)) => break Some(s),
                Ok(None) => {}
                Err(_) => break None,
            }
            if Instant::now() >= deadline {
                if let Some(c) = self.child.as_mut() {
                    let _ = c.kill();
                }
                break None;
            }
            thread::sleep(Duration::from_millis(20));
        };
        if let Some(mut child) = self.child.take() {
            if status.is_none() {
                let _ = child.kill();
            }
            let _ = child.wait();
        }
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        (status.and_then(|s| s.code()), self.stderr_text())
    }

    fn kill(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

impl Drop for ForwardProc {
    fn drop(&mut self) {
        self.kill();
    }
}

fn connect_with_retry(port: u16, timeout: Duration) -> TcpStream {
    let deadline = Instant::now() + timeout;
    loop {
        match TcpStream::connect(("127.0.0.1", port)) {
            Ok(stream) => return stream,
            Err(e) => {
                if Instant::now() >= deadline {
                    panic!("连接 127.0.0.1:{port} 失败：{e}");
                }
                thread::sleep(Duration::from_millis(30));
            }
        }
    }
}

#[test]
fn cli_forward_local_dynamic_remote_ctrl_c_and_bind_failure() {
    let sshd = TestSshd::start_pubkey().expect("启动临时 sshd");
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");
    save_config(&cfg_path, vec![key_host(&sshd, "h-fwd", "fwd-host")]);
    let cfg_s = cfg_path.to_string_lossy().to_string();
    let echo = start_echo_server().expect("启动回显服务");
    let echo_port = echo.addr.port();

    // -L 本地转发：回声 + Ctrl+C 清理。
    let local_port = free_port().unwrap();
    let spec = format!("127.0.0.1:{local_port}:127.0.0.1:{echo_port}");
    let mut proc = ForwardProc::spawn(dir.path(), &["--config", &cfg_s, "forward", "h-fwd", "-L", &spec]);
    let stderr = proc.wait_listening("本地转发已监听", Duration::from_secs(10));
    assert!(stderr.contains("wtui: "), "{stderr}");
    {
        let mut stream = connect_with_retry(local_port, Duration::from_secs(3));
        stream.write_all(b"ping-local").unwrap();
        stream.flush().unwrap();
        let mut buf = [0u8; 10];
        stream.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"ping-local");
    }
    proc.send_sigint();
    let (code, stderr) = proc.wait_exit(Duration::from_secs(6));
    assert_eq!(code, Some(0), "Ctrl+C 应退出 0：{stderr}");
    assert!(stderr.contains("停止"), "{stderr}");
    // 监听端口应已关闭。
    let deadline = Instant::now() + Duration::from_secs(3);
    while TcpStream::connect(("127.0.0.1", local_port)).is_ok() {
        assert!(Instant::now() < deadline, "Ctrl+C 后端口 {local_port} 仍在监听");
        thread::sleep(Duration::from_millis(30));
    }

    // -D 动态 SOCKS5（仅无认证）：CONNECT + 回声。
    let socks_port = free_port().unwrap();
    let spec = format!("127.0.0.1:{socks_port}");
    let mut proc = ForwardProc::spawn(dir.path(), &["--config", &cfg_s, "forward", "h-fwd", "-D", &spec]);
    let stderr = proc.wait_listening("动态 SOCKS5 转发已监听", Duration::from_secs(10));
    assert!(stderr.contains("仅无认证"), "{stderr}");
    {
        let mut stream = connect_with_retry(socks_port, Duration::from_secs(3));
        stream.write_all(&[0x05, 0x01, 0x00]).unwrap();
        let mut resp = [0u8; 2];
        stream.read_exact(&mut resp).unwrap();
        assert_eq!(resp, [0x05, 0x00]);
        let mut req = vec![0x05, 0x01, 0x00, 0x01, 127, 0, 0, 1];
        req.extend_from_slice(&echo_port.to_be_bytes());
        stream.write_all(&req).unwrap();
        let mut head = [0u8; 10];
        stream.read_exact(&mut head).unwrap();
        assert_eq!(&head[..2], &[0x05, 0x00]);
        stream.write_all(b"ping-dyn").unwrap();
        stream.flush().unwrap();
        let mut buf = [0u8; 8];
        stream.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"ping-dyn");
    }
    proc.send_sigint();
    let (code, stderr) = proc.wait_exit(Duration::from_secs(6));
    assert_eq!(code, Some(0), "Ctrl+C 应退出 0：{stderr}");

    // -R 远端转发：sshd 监听端口 → 本地回显服务。
    let remote_port = free_port().unwrap();
    let spec = format!("127.0.0.1:{remote_port}:127.0.0.1:{echo_port}");
    let mut proc = ForwardProc::spawn(dir.path(), &["--config", &cfg_s, "forward", "h-fwd", "-R", &spec]);
    let stderr = proc.wait_listening("远端转发已监听", Duration::from_secs(10));
    assert!(stderr.contains(&format!("{remote_port}")), "{stderr}");
    {
        let mut stream = connect_with_retry(remote_port, Duration::from_secs(5));
        stream.write_all(b"ping-rem").unwrap();
        stream.flush().unwrap();
        let mut buf = [0u8; 8];
        stream.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"ping-rem");
    }
    proc.send_sigint();
    let (code, stderr) = proc.wait_exit(Duration::from_secs(8));
    assert_eq!(code, Some(0), "Ctrl+C 应退出 0：{stderr}");
    assert!(stderr.contains("停止"), "{stderr}");

    // 绑定失败 → 125。
    let occupied = TcpListener::bind("127.0.0.1:0").unwrap();
    let busy_port = occupied.local_addr().unwrap().port();
    let spec = format!("127.0.0.1:{busy_port}:127.0.0.1:{echo_port}");
    let r = run_cli(dir.path(), &["--config", &cfg_s, "forward", "h-fwd", "-L", &spec], &[], None);
    assert_local_error(&r, "占用");
}
