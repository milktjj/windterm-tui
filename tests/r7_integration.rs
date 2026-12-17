//! R7 集成测试：真实 sshd 主机密钥 mismatch → 确认信任 → 更新 known_hosts 并重连成功；
//! 自动锁定期间活 SSH 会话保持连接。

mod common;

use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use windterm_tui::app::{App, Clock, Modal};
use windterm_tui::config::{AppConfig, AuthKind, HostConfig};
use windterm_tui::session::SessionCreds;
use windterm_tui::ssh::{self, ConnectRequest, Role, SshEvent, SshFailure};
use windterm_tui::vault::Vault;
use zeroize::Zeroizing;

use common::TestSshd;

fn host_for(sshd: &TestSshd) -> HostConfig {
    let mut h = HostConfig::new("h1", "test-host", sshd.host());
    h.port = sshd.port;
    h.username = "root".into();
    h.auth = AuthKind::Key;
    h.private_key_path = Some(sshd.client_key.display().to_string());
    h
}

fn req_for(host: &HostConfig) -> ConnectRequest {
    ConnectRequest {
        host: host.clone(),
        password: None,
        key_passphrase: None,
        jump: None,
        proxy: None,
        cols: 80,
        rows: 24,
    }
}

async fn first_fingerprint(rx: &mut mpsc::UnboundedReceiver<SshEvent>) -> String {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if let Ok(Some(SshEvent::HostKeyAccepted { fingerprint, .. })) =
            tokio::time::timeout(Duration::from_millis(200), rx.recv()).await
        {
            return fingerprint;
        }
    }
    panic!("未收到 HostKeyAccepted 指纹");
}

struct TestClock(std::sync::Arc<std::sync::Mutex<Instant>>);
impl Clock for TestClock {
    fn now(&self) -> Instant {
        *self.0.lock().unwrap()
    }
}

#[tokio::test]
async fn r7_host_key_mismatch_trust_updates_known_hosts_and_reconnects_successfully() {
    let sshd = TestSshd::start_pubkey().expect("启动临时 sshd");
    let host = host_for(&sshd);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let session = ssh::connect(req_for(&host), None, tx.clone(), 100).await.expect("首次连接应成功");
    let real_fp = first_fingerprint(&mut rx).await;
    session.close().await;

    // 临时 known_hosts 写入错误指纹。
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");
    let mut cfg = AppConfig::default();
    cfg.hosts.push(host.clone());
    cfg.known_hosts.insert(host.known_hosts_key(), "SHA256:wrong-fingerprint".into());
    let mut app = App::new(cfg, None);
    app.set_config_path(&cfg_path);
    let id = app.create_session_record(host.clone());

    let (tx_err, _rx_err) = mpsc::unbounded_channel();
    let err = ssh::connect(req_for(&host), Some("SHA256:wrong-fingerprint".into()), tx_err, id)
        .await
        .expect_err("错指纹应失败");
    match &err {
        SshFailure::HostKeyMismatch { role, host: h, port, expected, actual, .. } => {
            assert_eq!(*role, Role::Target);
            assert_eq!(h, &host.host);
            assert_eq!(*port, host.port);
            assert_eq!(expected, "SHA256:wrong-fingerprint");
            assert_eq!(actual, &real_fp);
        }
        other => panic!("应分类为 HostKeyMismatch：{other:?}"),
    }
    // 触发 App 确认框。
    app.on_ssh_disconnected(id, 1, err);
    match app.modal.as_ref() {
        Some(Modal::HostKeyConfirm(m)) => {
            assert_eq!(m.role, Role::Target);
            assert_eq!(m.label, "test-host");
            assert_eq!(m.expected, "SHA256:wrong-fingerprint");
            assert_eq!(m.actual, real_fp);
        }
        other => panic!("应弹出主机密钥确认框：{other:?}"),
    }
    // 信任：更新 known_hosts 并保存配置，返回重连动作。
    let actions = app.handle_key(crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Char('y'),
        crossterm::event::KeyModifiers::NONE,
    ));
    assert!(matches!(
        actions.as_slice(),
        [windterm_tui::app::Action::ReconnectTrusted { session }] if *session == id
    ));
    assert_eq!(
        app.config.known_hosts.get(&host.known_hosts_key()).map(String::as_str),
        Some(real_fp.as_str())
    );
    let saved = AppConfig::load(&cfg_path).unwrap();
    assert_eq!(saved.known_hosts.get(&host.known_hosts_key()).map(String::as_str), Some(real_fp.as_str()));
    assert_eq!(app.record_by_id(id).unwrap().attempt, 2);

    // 使用更新后的 known_hosts 指纹重连成功。
    let (tx_ok, mut rx_ok) = mpsc::unbounded_channel();
    let trusted = app.config.known_hosts.get(&host.known_hosts_key()).cloned();
    let session = ssh::connect(req_for(&host), trusted, tx_ok, id).await.expect("信任更新后重连应成功");
    // 收到 Matched 事件。
    let mut matched = false;
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && !matched {
        if let Ok(Some(SshEvent::HostKeyAccepted { verdict, .. })) =
            tokio::time::timeout(Duration::from_millis(200), rx_ok.recv()).await
        {
            matched = verdict == windterm_tui::ssh::HostKeyAcceptVerdict::Matched;
            break;
        }
    }
    assert!(matched, "更新后的指纹应 Matched");
    assert!(app.on_ssh_ready(id, 2, Box::new(session)));
    assert!(app.record_by_id(id).unwrap().is_connected());
    if let Some(live) = app.record_by_id(id).and_then(|r| r.live()) {
        let _ = live.close().await;
    }
}

#[tokio::test]
async fn r7_auto_lock_keeps_live_ssh_session_connected() {
    let sshd = TestSshd::start_pubkey().expect("启动临时 sshd");
    let host = host_for(&sshd);
    let dir = tempfile::tempdir().unwrap();
    let vpath = dir.path().join("vault.bin");
    let vault = Vault::create(&vpath, "master-pw").unwrap();

    let mut cfg = AppConfig::default();
    cfg.general.vault_auto_lock_secs = 10;
    cfg.hosts.push(host.clone());
    let mut app = App::new(cfg, Some(vault));
    // 注入假时钟并重置活动时间。
    let base = std::sync::Arc::new(std::sync::Mutex::new(Instant::now()));
    app.set_clock(Box::new(TestClock(base.clone())));
    let id = app.create_session_record(host.clone());
    let (tx, _rx) = mpsc::unbounded_channel();
    let session = ssh::connect(req_for(&host), None, tx, id).await.expect("连接应成功");
    assert!(app.on_ssh_ready(id, 1, Box::new(session)));
    app.record_by_id_mut(id).unwrap().creds =
        SessionCreds { password: Some(Zeroizing::new("secret".into())), ..Default::default() };
    assert!(app.record_by_id(id).unwrap().is_connected());

    // 到时锁定。
    *base.lock().unwrap() += Duration::from_secs(10);
    assert!(app.check_auto_lock());
    assert!(app.is_vault_locked());
    assert!(app.vault.is_none());
    let rec = app.record_by_id(id).unwrap();
    assert!(rec.is_connected(), "活 SSH 会话不应断开");
    assert!(rec.live().is_some());
    assert!(rec.creds.password.is_none(), "SessionCreds 应清零");
    assert!(rec.creds_cleared_by_lock);
    // 活会话仍可发送数据（不 panic / 连接仍在）。
    if let Some(live) = rec.live() {
        assert!(live.send(b"echo LOCK_STILL_CONNECTED\n").await.is_ok());
    }
    // 解锁后记录仍 Connected。
    app.submit_vault_unlock("master-pw").unwrap();
    assert!(!app.is_vault_locked());
    assert!(app.record_by_id(id).unwrap().is_connected());
    if let Some(live) = app.record_by_id(id).and_then(|r| r.live()) {
        let _ = live.close().await;
    }
}
