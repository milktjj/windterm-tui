//! R2 集成测试：真实 sshd 短保活不误断、连接超时不误杀凭据等待、
//! 加密私钥口令提示与自动重连状态成功流转。

mod common;

use std::process::Command;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use windterm_tui::app::App;
use windterm_tui::config::{AppConfig, AuthKind, HostConfig};
use windterm_tui::session::SessionState;
use windterm_tui::ssh::{
    self, ConnectOptions, ConnectRequest, CredentialAnswer, CredentialKind, Role, SshEvent, SshFailure,
};
use windterm_tui::term::TerminalState;
use zeroize::Zeroizing;

use common::{TestSshd, TestUser};

fn host_for(sshd: &TestSshd, auth: AuthKind) -> HostConfig {
    let mut h = HostConfig::new("h1", "alpha", sshd.host());
    h.port = sshd.port;
    h.username = sshd.user.clone();
    h.auth = auth;
    h.private_key_path = Some(sshd.client_key.display().to_string());
    h
}

fn req_for(host: HostConfig) -> ConnectRequest {
    ConnectRequest { host, password: None, key_passphrase: None, jump: None, proxy: None, cols: 80, rows: 24 }
}

fn opts_for(
    session_id: u64,
    events: mpsc::UnboundedSender<SshEvent>,
    timeout_secs: u64,
    keepalive_secs: u64,
    keepalive_max: usize,
) -> ConnectOptions {
    ConnectOptions {
        session_id,
        attempt: 1,
        role: Role::Target,
        known_fingerprint: None,
        connect_timeout: Duration::from_secs(timeout_secs),
        keepalive_interval_secs: keepalive_secs,
        keepalive_max_misses: keepalive_max,
        events,
        cancel: None,
    }
}

async fn wait_for_output(
    term: &mut TerminalState,
    rx: &mut mpsc::UnboundedReceiver<SshEvent>,
    needle: &str,
    timeout: Duration,
) -> String {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(remaining.max(Duration::from_millis(20)), rx.recv()).await {
            Ok(Some(SshEvent::Output { data, .. })) => term.feed(&data),
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => break,
        }
        let lines = term.visible_lines();
        if lines.iter().any(|l| l.contains(needle)) {
            return lines.join("\n");
        }
    }
    term.visible_lines().join("\n")
}

#[tokio::test]
async fn short_keepalive_against_real_sshd_does_not_false_disconnect() {
    let sshd = TestSshd::start_pubkey().expect("启动 sshd");
    let (tx, mut rx) = mpsc::unbounded_channel::<SshEvent>();
    let opts = opts_for(1, tx, 5, 1, 2);
    let session =
        ssh::connect_with_options(req_for(host_for(&sshd, AuthKind::Key)), opts).await.expect("连接应成功");
    // 超过 2 个保活间隔（2 秒）保持空闲，不应触发 KeepaliveTimeout。
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let mut disconnected = false;
    while let Ok(ev) = rx.try_recv() {
        if matches!(ev, SshEvent::Disconnected { .. }) {
            disconnected = true;
        }
    }
    assert!(!disconnected, "短保活间隔下真实 sshd 不应误断");
    session.send(b"echo KEEPALIVE_ALIVE\n").await.unwrap();
    let mut term = TerminalState::new(80, 24);
    let text = wait_for_output(&mut term, &mut rx, "KEEPALIVE_ALIVE", Duration::from_secs(10)).await;
    assert!(text.contains("KEEPALIVE_ALIVE"), "保活后会话仍应可用：\n{text}");
    session.close().await;
}

#[tokio::test]
async fn connect_timeout_does_not_kill_password_credential_wait() {
    let user = TestUser::create("kpw").expect("创建临时用户失败");
    let sshd = TestSshd::start(true, Some(&user.name)).expect("启动 sshd");
    let mut host = host_for(&sshd, AuthKind::Password);
    host.username = user.name.clone();
    host.private_key_path = None;
    let (tx, mut rx) = mpsc::unbounded_channel::<SshEvent>();
    // 连接超时 500ms；凭据等待应不受该超时限制。
    let opts = opts_for(2, tx, 0, 30, 3);
    let mut opts = opts;
    opts.connect_timeout = Duration::from_millis(500);
    let req = req_for(host);
    let task = tokio::spawn(async move { ssh::connect_with_options(req, opts).await });
    let password = user.password.clone();
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut prompted = false;
    while Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(500), rx.recv()).await {
            Ok(Some(SshEvent::CredentialRequest { kind, reply, role, .. })) => {
                assert_eq!(kind, CredentialKind::Password);
                assert_eq!(role, Role::Target);
                prompted = true;
                // 等待时间明显超过 connect_timeout，连接任务不能被超时误杀。
                tokio::time::sleep(Duration::from_millis(900)).await;
                assert!(!task.is_finished(), "等待凭据期间不应因连接超时被中止");
                let _ = reply.send(Some(CredentialAnswer {
                    username: None,
                    secret: Zeroizing::new(password.clone()),
                }));
                break;
            }
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(_) => continue,
        }
    }
    assert!(prompted, "应出现密码凭据请求");
    let session = tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .expect("回答后应完成连接")
        .unwrap()
        .expect("密码认证应成功");
    session.close().await;
}

#[tokio::test]
async fn encrypted_key_passphrase_prompt_uses_credential_request() {
    let sshd = TestSshd::start_pubkey().expect("启动 sshd");
    let dir = tempfile::tempdir().unwrap();
    let enc_key = dir.path().join("encrypted_key");
    std::fs::copy(&sshd.client_key, &enc_key).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&enc_key, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let status = Command::new("/usr/bin/ssh-keygen")
        .args(["-p", "-q", "-P", "", "-N", "KEYPASS-R2", "-f"])
        .arg(&enc_key)
        .status()
        .expect("运行 ssh-keygen -p");
    assert!(status.success(), "加密私钥失败");
    let mut host = host_for(&sshd, AuthKind::Key);
    host.private_key_path = Some(enc_key.display().to_string());
    let (tx, mut rx) = mpsc::unbounded_channel::<SshEvent>();
    let mut opts = opts_for(3, tx, 0, 30, 3);
    opts.connect_timeout = Duration::from_millis(500);
    let req = req_for(host);
    let task = tokio::spawn(async move { ssh::connect_with_options(req, opts).await });
    let mut prompted = false;
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(500), rx.recv()).await {
            Ok(Some(SshEvent::CredentialRequest { kind, reply, .. })) => {
                assert_eq!(kind, CredentialKind::KeyPassphrase);
                prompted = true;
                tokio::time::sleep(Duration::from_millis(700)).await;
                assert!(!task.is_finished(), "等待私钥口令期间不应被连接超时中止");
                let _ = reply.send(Some(CredentialAnswer {
                    username: None,
                    secret: Zeroizing::new("KEYPASS-R2".into()),
                }));
                break;
            }
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(_) => continue,
        }
    }
    assert!(prompted, "加密私钥应发出 KeyPassphrase 凭据请求");
    let session = tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .expect("回答口令后应完成连接")
        .unwrap()
        .expect("私钥口令认证应成功");
    session.close().await;
}

#[tokio::test]
async fn auto_reconnect_state_flows_to_connected_on_next_attempt() {
    let sshd = TestSshd::start_pubkey().expect("启动 sshd");
    let mut cfg = AppConfig::default();
    cfg.general.auto_reconnect = true;
    cfg.general.auto_reconnect_max_attempts = 1;
    let host = host_for(&sshd, AuthKind::Key);
    let mut app = App::new(cfg, None);
    let id = app.create_session_record(host.clone());
    let (tx, mut rx) = mpsc::unbounded_channel::<SshEvent>();
    let session = ssh::connect(req_for(host.clone()), None, tx, id).await.expect("首次连接应成功");
    assert!(app.on_ssh_ready(id, 1, Box::new(session)));
    assert_eq!(app.record_by_id(id).unwrap().state, SessionState::Connected);
    app.record_by_id_mut(id).unwrap().term.feed(b"old-history\r\n");

    // 远端主动退出 → Disconnected 事件 → App 进入 Reconnecting 并返回延迟计划。
    app.record_by_id(id).unwrap().live().unwrap().send(b"exit\n").await.unwrap();
    let reason = loop {
        match tokio::time::timeout(Duration::from_secs(10), rx.recv()).await.expect("等待断开超时") {
            Some(SshEvent::Disconnected { session_id, attempt, reason }) => {
                assert_eq!((session_id, attempt), (id, 1));
                break reason;
            }
            Some(_) => continue,
            None => panic!("事件通道关闭"),
        }
    };
    let plan = app.on_ssh_disconnected(id, 1, reason).expect("应计划自动重连");
    assert_eq!(plan.attempt, 2);
    {
        let rec = app.record_by_id(id).unwrap();
        assert_eq!(rec.state, SessionState::Reconnecting);
        assert_eq!(rec.attempt, 2);
        assert!(rec.term.is_empty(), "自动重连应清空旧终端");
        assert_eq!(rec.auto_reconnect_attempts, 1);
    }

    // 模拟延迟到期：开始新 attempt 并复用 SessionCreds 连接同一主机。
    app.record_by_id_mut(id).unwrap().begin_auto_reconnect_connect();
    let creds = app.record_by_id(id).unwrap().creds.clone();
    let (tx2, mut rx2) = mpsc::unbounded_channel::<SshEvent>();
    let mut opts = opts_for(id, tx2, 5, 30, 3);
    opts.attempt = 2;
    let req = ConnectRequest {
        host: host.clone(),
        password: creds.password.clone(),
        key_passphrase: creds.key_passphrase.clone(),
        jump: None,
        proxy: None,
        cols: 80,
        rows: 24,
    };
    let session2 = ssh::connect_with_options(req, opts).await.expect("自动重连尝试应成功");
    assert!(app.on_ssh_ready(id, 2, Box::new(session2)));
    let rec = app.record_by_id(id).unwrap();
    assert_eq!(rec.state, SessionState::Connected);
    assert_eq!(rec.attempt, 2);
    assert_eq!(rec.auto_reconnect_attempts, 0, "重连成功应清零连续自动计数");
    // 新会话可正常交互。
    rec.live().unwrap().send(b"echo AUTO_RECONNECT_OK\n").await.unwrap();
    let mut term = TerminalState::new(80, 24);
    let text = wait_for_output(&mut term, &mut rx2, "AUTO_RECONNECT_OK", Duration::from_secs(10)).await;
    assert!(text.contains("AUTO_RECONNECT_OK"), "{text}");
    rec.live().unwrap().close().await;
    let _ = SshFailure::ConnectionClosed;
}
