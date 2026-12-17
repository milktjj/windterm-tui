//! R1 跳板机（ProxyJump）集成测试：双临时 sshd 经 A 连 B、密码提示 role=Jump、
//! 双主机 TOFU 持久化与跳板 mismatch 分类。

mod common;

use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use windterm_tui::app::App;
use windterm_tui::config::{AppConfig, AuthKind, HostConfig};
use windterm_tui::session::SessionConn;
use windterm_tui::ssh::{
    self, CancelHandle, ConnectOptions, ConnectRequest, CredentialAnswer, CredentialKind, JumpConnect, Role,
    SshEvent, SshFailure,
};
use windterm_tui::term::TerminalState;
use zeroize::Zeroizing;

use common::{TestSshd, TestUser};

fn jump_host_for(sshd: &TestSshd, id: &str, name: &str) -> HostConfig {
    let mut h = HostConfig::new(id, name, sshd.host());
    h.port = sshd.port;
    h.username = sshd.user.clone();
    h.auth = AuthKind::Key;
    h.private_key_path = Some(sshd.client_key.display().to_string());
    h
}

fn target_host_for(sshd: &TestSshd, jump_id: &str) -> HostConfig {
    let mut h = HostConfig::new("target", "target", sshd.host());
    h.port = sshd.port;
    h.username = sshd.user.clone();
    h.auth = AuthKind::Key;
    h.private_key_path = Some(sshd.client_key.display().to_string());
    h.proxy_jump = Some(jump_id.to_string());
    h
}

fn req_via_jump(target: HostConfig, jump: HostConfig, known_jump: Option<String>) -> ConnectRequest {
    ConnectRequest {
        host: target,
        password: None,
        key_passphrase: None,
        jump: Some(JumpConnect {
            host: jump,
            password: None,
            key_passphrase: None,
            known_fingerprint: known_jump,
            proxy: None,
        }),
        proxy: None,
        cols: 80,
        rows: 24,
    }
}

async fn wait_for_line(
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
            Ok(None) => break,
            Err(_) => break,
        }
        let lines = term.visible_lines();
        if lines.iter().any(|l| l.trim() == needle) {
            return lines.join("\n");
        }
    }
    term.visible_lines().join("\n")
}

#[tokio::test]
async fn connect_via_jump_runs_command_and_persists_both_host_keys() {
    let jump_sshd = TestSshd::start_pubkey().expect("启动跳板 sshd");
    let target_sshd = TestSshd::start_pubkey().expect("启动目标 sshd");
    let jump_host = jump_host_for(&jump_sshd, "jump1", "jumphost");
    let target_host = target_host_for(&target_sshd, "jump1");

    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");
    let mut cfg = AppConfig::default();
    cfg.hosts.push(target_host.clone());
    cfg.hosts.push(jump_host.clone());
    let mut app = App::new(cfg, None);
    app.set_config_path(&cfg_path);
    let session_id = app.create_session_record(target_host.clone());

    let (tx, mut rx) = mpsc::unbounded_channel::<SshEvent>();
    let cancel = CancelHandle::new();
    let opts = ConnectOptions {
        session_id,
        attempt: 1,
        role: Role::Target,
        known_fingerprint: None,
        connect_timeout: Duration::from_secs(10),
        keepalive_interval_secs: 30,
        keepalive_max_misses: 3,
        events: tx.clone(),
        cancel: Some(cancel.clone()),
    };
    let req = req_via_jump(target_host, jump_host.clone(), None);
    let ready_tx = tx.clone();
    let task = tokio::spawn(async move {
        match ssh::connect_with_options(req, opts).await {
            Ok(session) => {
                let _ = ready_tx.send(SshEvent::Ready { session_id, attempt: 1, session: Box::new(session) });
                Ok::<(), SshFailure>(())
            }
            Err(e) => Err(e),
        }
    });

    // 处理事件：两跳 HostKeyAccepted 均持久化到各自 host:port；Ready 挂到记录。
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut got_jump_key = false;
    let mut got_target_key = false;
    let mut got_ready = false;
    while Instant::now() < deadline && !got_ready {
        let ev = match tokio::time::timeout(Duration::from_secs(5), rx.recv()).await {
            Ok(Some(ev)) => ev,
            Ok(None) => panic!("事件通道关闭，task_finished={}", task.is_finished()),
            Err(_) => panic!("等待跳板连接事件超时，task_finished={}", task.is_finished()),
        };
        match ev {
            SshEvent::HostKeyAccepted {
                session_id: sid,
                attempt,
                role,
                host,
                port,
                fingerprint,
                verdict,
            } => {
                let res = app
                    .on_host_key_accepted(sid, attempt, role, &host, port, &fingerprint, verdict)
                    .expect("当前 attempt 应接受主机密钥事件");
                assert!(res.is_ok(), "保存配置失败：{res:?}");
                if role == Role::Jump {
                    assert_eq!(port, jump_sshd.port);
                    got_jump_key = true;
                } else if role == Role::Target {
                    assert_eq!(port, target_sshd.port);
                    got_target_key = true;
                }
            }
            SshEvent::Ready { session_id: sid, attempt, session: sess } => {
                got_ready = app.on_ssh_ready(sid, attempt, sess);
            }
            _ => {}
        }
    }
    assert!(
        got_jump_key && got_target_key && got_ready,
        "事件不完整：{got_jump_key}/{got_target_key}/{got_ready}"
    );
    task.await.unwrap().expect("经跳板连接应成功");

    // Live 记录保存跳板句柄。
    let rec = app.record_by_id(session_id).unwrap();
    match &rec.conn {
        SessionConn::Live { jump: Some(_), .. } => {}
        other => panic!("Live 应保存跳板 Handle：{other:?}"),
    }

    // 经跳板在目标 sshd 上执行命令。
    rec.live().unwrap().send(b"echo JUMP_TARGET_OK\n").await.unwrap();
    let mut term = TerminalState::new(80, 24);
    let text = wait_for_line(&mut term, &mut rx, "JUMP_TARGET_OK", Duration::from_secs(10)).await;
    assert!(text.contains("JUMP_TARGET_OK"), "目标输出未返回：\n{text}");

    // 双主机 TOFU 持久化到各自 host:port。
    let jump_key = format!("{}:{}", jump_sshd.host(), jump_sshd.port);
    let target_key = format!("{}:{}", target_sshd.host(), target_sshd.port);
    assert!(app.config.known_hosts.contains_key(&jump_key), "跳板主机密钥应持久化");
    assert!(app.config.known_hosts.contains_key(&target_key), "目标主机密钥应持久化");
    let saved = AppConfig::load(&cfg_path).unwrap();
    assert!(saved.known_hosts.contains_key(&jump_key));
    assert!(saved.known_hosts.contains_key(&target_key));

    rec.live().unwrap().close().await;
}

#[tokio::test]
async fn jump_password_requests_credential_with_jump_role_and_succeeds() {
    let user = TestUser::create("jump").expect("创建临时用户失败");
    let jump_sshd = TestSshd::start(true, Some(&user.name)).expect("启动跳板 sshd");
    let target_sshd = TestSshd::start_pubkey().expect("启动目标 sshd");

    let mut jump_host = HostConfig::new("jump1", "jumppw", jump_sshd.host());
    jump_host.port = jump_sshd.port;
    jump_host.username = user.name.clone();
    jump_host.auth = AuthKind::Password;
    let target_host = target_host_for(&target_sshd, "jump1");

    let (tx, mut rx) = mpsc::unbounded_channel::<SshEvent>();
    let opts = ConnectOptions {
        session_id: 77,
        attempt: 1,
        role: Role::Target,
        known_fingerprint: None,
        connect_timeout: Duration::from_secs(10),
        keepalive_interval_secs: 30,
        keepalive_max_misses: 3,
        events: tx,
        cancel: None,
    };
    let req = req_via_jump(target_host, jump_host, None);
    let task = tokio::spawn(async move { ssh::connect_with_options(req, opts).await });

    let password = user.password.clone();
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut prompted = false;
    let mut got_target_key = false;
    while Instant::now() < deadline && !got_target_key {
        match tokio::time::timeout(Duration::from_secs(5), rx.recv()).await {
            Ok(Some(SshEvent::CredentialRequest { role, host_label, kind, reply, .. })) => {
                assert_eq!(role, Role::Jump, "跳板认证提示必须标记 role=Jump");
                assert_eq!(kind, CredentialKind::Password);
                assert!(host_label.contains("跳板机"), "跳板提示应标明跳板机：{host_label}");
                assert!(host_label.contains("jumppw"), "{host_label}");
                prompted = true;
                let _ = reply.send(Some(CredentialAnswer {
                    username: None,
                    secret: Zeroizing::new(password.clone()),
                }));
            }
            Ok(Some(SshEvent::HostKeyAccepted { role, port, .. })) => {
                if role == Role::Target {
                    assert_eq!(port, target_sshd.port);
                    got_target_key = true;
                }
            }
            Ok(Some(SshEvent::Disconnected { reason, .. })) => {
                panic!("连接失败：{reason:?}");
            }
            Ok(Some(_)) => {}
            Ok(None) => panic!("事件通道关闭（prompted={prompted}，task_finished={}）", task.is_finished()),
            Err(_) => panic!("等待事件超时（prompted={prompted}，task_finished={}）", task.is_finished()),
        }
    }
    assert!(prompted, "跳板密码认证应发出 CredentialRequest(role=Jump)");
    assert!(got_target_key, "回答跳板密码后应完成连接");
    let session = task.await.unwrap().expect("经密码跳板连接应成功");
    assert_eq!(session.host.port, target_sshd.port);
    session.close().await;
}

#[tokio::test]
async fn jump_mismatch_is_classified_as_jump_role_with_name() {
    let jump_sshd = TestSshd::start_pubkey().expect("启动跳板 sshd");
    let target_sshd = TestSshd::start_pubkey().expect("启动目标 sshd");
    let jump_host = jump_host_for(&jump_sshd, "jump1", "跳板-生产");
    let target_host = target_host_for(&target_sshd, "jump1");

    let (tx, _rx) = mpsc::unbounded_channel::<SshEvent>();
    let opts = ConnectOptions {
        session_id: 5,
        attempt: 1,
        role: Role::Target,
        known_fingerprint: None,
        connect_timeout: Duration::from_secs(5),
        keepalive_interval_secs: 30,
        keepalive_max_misses: 3,
        events: tx,
        cancel: None,
    };
    let req = req_via_jump(target_host, jump_host, Some("SHA256:definitely-wrong-jump-key".into()));
    let err = ssh::connect_with_options(req, opts).await.expect_err("跳板指纹不符必须拒绝");
    match &err {
        SshFailure::HostKeyMismatch { role, host, port, name, .. } => {
            assert_eq!(*role, Role::Jump);
            assert_eq!(host, "127.0.0.1");
            assert_eq!(*port, jump_sshd.port);
            assert_eq!(name.as_deref(), Some("跳板-生产"));
        }
        other => panic!("应分类为跳板 HostKeyMismatch：{other:?}"),
    }
    let msg = err.to_string();
    assert!(msg.contains("跳板机") && msg.contains("跳板-生产"), "mismatch 提示应含 role/name：{msg}");
}
