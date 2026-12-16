//! 密码认证与“远端 shell 密码提示”弹窗的集成测试。

mod common;

use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use windterm_tui::app::{App, CredentialSource, CredentialTarget, Modal};
use windterm_tui::config::{AppConfig, AuthKind, HostConfig};
use windterm_tui::ssh::{self, ConnectRequest, SshEvent};
use windterm_tui::vault::{Credential, Vault};

use common::{TestSshd, TEST_PASSWORD};

fn host_for(sshd: &TestSshd) -> HostConfig {
    let mut h = HostConfig::new("test-host", "test", sshd.host());
    h.port = sshd.port;
    h.username = sshd.user.clone();
    h.auth = AuthKind::Key;
    h.private_key_path = Some(sshd.client_key.display().to_string());
    h
}

#[tokio::test]
async fn password_authentication_succeeds_with_correct_password() {
    let user = "wtuipwtest";
    common::create_test_user(user).expect("创建临时用户失败");
    let sshd = TestSshd::start(true, Some(user)).expect("启动临时 sshd");
    let (tx, _rx) = mpsc::unbounded_channel::<SshEvent>();

    let mut host = host_for(&sshd);
    host.username = user.to_string();
    host.auth = AuthKind::Password;
    host.private_key_path = None;

    let req = ConnectRequest {
        host,
        password: Some(TEST_PASSWORD.to_string()),
        key_passphrase: None,
        cols: 80,
        rows: 24,
    };
    let session = ssh::connect(req, None, tx, 1).await.expect("密码认证应当成功");
    assert_eq!(session.host.username, user);
    session.close().await;

    common::remove_test_user(user);
}

#[tokio::test]
async fn password_authentication_fails_with_wrong_password() {
    let user = "wtuipwtest2";
    common::create_test_user(user).expect("创建临时用户失败");
    let sshd = TestSshd::start(true, Some(user)).expect("启动临时 sshd");
    let (tx, _rx) = mpsc::unbounded_channel::<SshEvent>();

    let mut host = host_for(&sshd);
    host.username = user.to_string();
    host.auth = AuthKind::Password;
    host.private_key_path = None;

    let req = ConnectRequest {
        host,
        password: Some("definitely-wrong".to_string()),
        key_passphrase: None,
        cols: 80,
        rows: 24,
    };
    let err = ssh::connect(req, None, tx, 1).await.expect_err("错误密码必须失败");
    let msg = err.to_string();
    assert!(msg.contains("认证失败"), "错误信息不清晰：{msg}");

    common::remove_test_user(user);
}

/// 远端 shell 里提示密码 → 弹出已保存凭据列表 → 选中后发送正确密码 → 只弹一次。
#[tokio::test]
async fn shell_password_prompt_pops_up_once_and_sends_correct_password() {
    let sshd = TestSshd::start_pubkey().expect("启动临时 sshd");
    let (tx, mut rx) = mpsc::unbounded_channel::<SshEvent>();

    let mut session_host = host_for(&sshd);
    session_host.credential_ref = Some("cred-z".into());
    let req = ConnectRequest { host: session_host, password: None, key_passphrase: None, cols: 80, rows: 24 };
    let session = ssh::connect(req, None, tx, 1).await.expect("连接失败");

    // 准备一个带凭据的保险库。
    let dir = tempfile::tempdir().unwrap();
    let vpath = dir.path().join("vault.bin");
    let mut vault = Vault::create(&vpath, "master-password").unwrap();
    // 故意让绑定凭证的 id 排在后面，验证弹窗会把它置顶并默认选中。
    vault.set("cred-a", Credential::with_password("其他", "other", TEST_PASSWORD));
    vault.set("cred-z", Credential::with_password("root@test", "root", TEST_PASSWORD));
    vault.save().unwrap();
    let vault = Vault::open(&vpath, "master-password").unwrap();

    let mut cfg = AppConfig::default();
    let mut host = host_for(&sshd);
    host.credential_ref = Some("cred-z".into());
    cfg.hosts.push(host);
    let mut app = App::new(cfg, Some(vault));

    let session_id = session.id;
    app.sessions.push(session);
    app.active = Some(0);

    // 让远端打印 "Password: " 并读一行。
    app.sessions[0].send(b"printf 'Password: '; read -r x; echo GOT:$x\n").await.unwrap();

    // 等待并检测密码提示。
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut detected = false;
    while Instant::now() < deadline {
        while let Ok(SshEvent::Output { data, .. }) = rx.try_recv() {
            app.on_ssh_output(session_id, &data);
        }
        if app.detect_password_prompt() {
            detected = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert!(detected, "未能检测到远端的密码提示");

    // 打开已保存凭据列表。
    app.open_credential_picker(CredentialTarget::ShellPrompt { session: 0 }, "选择密码（远端提示）");
    match &app.modal {
        Some(Modal::Credentials(c)) => {
            assert!(!c.items.is_empty(), "凭据列表为空");
            assert_eq!(c.items[0].label, "root@test（root）", "绑定凭证应置顶并显示 名称（用户名）");
            assert_eq!(c.selected, 0, "绑定凭证应默认选中");
            assert_eq!(c.items[1].label, "其他（other）");
            assert_eq!(c.items.last().unwrap().label, "手动输入密码…");
        }
        other => panic!("期望凭据选择弹窗，实际：{other:?}"),
    }

    // 同一个提示不应重复弹窗。
    app.dirty = true;
    assert!(!app.detect_password_prompt(), "同一个密码提示不应重复弹出");

    // 选中凭据 → 发送密码。
    let password = app.vault.as_ref().and_then(|v| v.password("cred-z")).map(|s| s.to_string());
    assert_eq!(password.as_deref(), Some(TEST_PASSWORD));
    app.apply_credential(CredentialTarget::ShellPrompt { session: 0 }, password, None).await;

    // 远端应收到正确的密码。
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut got = false;
    while Instant::now() < deadline && !got {
        while let Ok(SshEvent::Output { data, .. }) = rx.try_recv() {
            app.on_ssh_output(session_id, &data);
        }
        let text = app.sessions[0].term.visible_lines().join("\n");
        if text.contains(&format!("GOT:{TEST_PASSWORD}")) {
            got = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert!(got, "远端没有收到正确的密码");

    app.sessions[0].close().await;
}

/// 正则本身的行为（可在没有 sshd 的环境下快速验证）。
#[test]
fn prompt_regex_matches_expected_lines() {
    let re = regex::Regex::new(&AppConfig::default().general.password_prompt_pattern).unwrap();
    assert!(re.is_match("Password:"));
    assert!(re.is_match("user@host's password: "));
    assert!(re.is_match("请输入密码："));
    assert!(re.is_match("[sudo] password for root:"));
    assert!(!re.is_match("regular output line"));
    assert!(!re.is_match("password is not asked here"));
}

fn bound_credential_host(sshd: &TestSshd, host_id: &str, username: &str, cred_id: &str) -> HostConfig {
    let mut h = HostConfig::new(host_id, "credhost", sshd.host());
    h.port = sshd.port;
    h.username = username.to_string();
    h.auth = AuthKind::Password;
    h.credential_ref = Some(cred_id.to_string());
    h
}

/// 绑定命名凭证的主机：用凭证用户名 + 密码认证；协议层仍弹窗，用户显式选择后才发送。
#[tokio::test]
async fn bound_named_credential_authenticates_with_credential_username_and_password() {
    let user = "wtuicredtest1";
    common::create_test_user(user).expect("创建临时用户失败");
    let sshd = TestSshd::start(true, Some(user)).expect("启动临时 sshd");
    let dir = tempfile::tempdir().unwrap();
    let vpath = dir.path().join("vault.bin");
    let mut vault = Vault::create(&vpath, "master-password").unwrap();
    let cred_id = vault.add_credential(Credential::with_password("生产机", user, TEST_PASSWORD));
    vault.save().unwrap();
    let vault = Vault::open(&vpath, "master-password").unwrap();

    let host = bound_credential_host(&sshd, "h-cred", "wrong-host-user", &cred_id);
    let mut cfg = AppConfig::default();
    cfg.hosts.push(host.clone());
    let mut app = App::new(cfg, Some(vault));

    // 与 main.rs do_connect 一致：凭证用户名非空时优先于 host.username；不自动带密码。
    let prepared = app.prepare_host_for_connect(&host);
    assert_eq!(prepared.username, user, "应使用凭证里的 username");
    let req = ConnectRequest { host: prepared, password: None, key_passphrase: None, cols: 80, rows: 24 };
    let (tx, mut rx) = mpsc::unbounded_channel::<SshEvent>();
    let connect_task = tokio::spawn(ssh::connect(req, None, tx, 1));

    // 协议层需要密码 → NeedCredential 事件。
    let (host_id, reply) = loop {
        match tokio::time::timeout(Duration::from_secs(10), rx.recv()).await {
            Ok(Some(SshEvent::NeedCredential { host_id, reply })) => break (host_id, reply),
            Ok(Some(_)) => continue,
            Ok(None) => panic!("SSH 任务提前结束"),
            Err(_) => panic!("等待 NeedCredential 超时"),
        }
    };
    let target = CredentialTarget::ProtocolAuth { host_id, reply: Some(reply) };
    app.open_credential_picker(target, "选择密码（SSH 认证）");
    let (item, pick_target) = match app.modal.take() {
        Some(Modal::Credentials(c)) => {
            assert_eq!(c.selected, 0, "绑定凭证默认选中");
            assert_eq!(c.items[0].label, format!("生产机（{user}）"));
            assert_eq!(c.items.last().unwrap().label, "手动输入密码…");
            (c.items[0].clone(), c.target)
        }
        other => panic!("期望凭据选择弹窗：{other:?}"),
    };
    // 弹窗打开时仍未发送凭据：连接任务还在等待用户显式选择。
    assert!(!connect_task.is_finished(), "打开弹窗时绝不能自动完成认证");
    assert!(matches!(item.source, CredentialSource::Vault(ref id) if id == &cred_id));
    let cred = app.vault.as_ref().unwrap().get(&cred_id).unwrap().clone();
    app.apply_credential(pick_target, cred.password.clone(), Some(cred.username.trim().to_string())).await;
    let session = tokio::time::timeout(Duration::from_secs(15), connect_task)
        .await
        .expect("连接超时")
        .unwrap()
        .expect("凭证用户名 + 密码认证应成功");
    assert_eq!(session.host.username, user);
    session.close().await;
    common::remove_test_user(user);
}

/// 旧 host_id 凭据兼容：凭证条目没有 username（空），回退到 host.username；仍能被密码弹窗选中。
#[tokio::test]
async fn legacy_host_id_credential_still_authenticates_with_host_username() {
    let user = "wtuilegacytest1";
    common::create_test_user(user).expect("创建临时用户失败");
    let sshd = TestSshd::start(true, Some(user)).expect("启动临时 sshd");
    let dir = tempfile::tempdir().unwrap();
    let vpath = dir.path().join("vault.bin");
    let mut vault = Vault::create(&vpath, "master-password").unwrap();
    let mut legacy = Credential::new("legacy@oldhost");
    legacy.password = Some(TEST_PASSWORD.to_string());
    vault.set("legacy-host", legacy);
    vault.save().unwrap();
    let vault = Vault::open(&vpath, "master-password").unwrap();

    let host = bound_credential_host(&sshd, "legacy-host", user, "legacy-host");
    let mut cfg = AppConfig::default();
    cfg.hosts.push(host.clone());
    let mut app = App::new(cfg, Some(vault));
    let prepared = app.prepare_host_for_connect(&host);
    assert_eq!(prepared.username, user, "旧条目空 username 应回退到 host.username");
    let req = ConnectRequest { host: prepared, password: None, key_passphrase: None, cols: 80, rows: 24 };
    let (tx, mut rx) = mpsc::unbounded_channel::<SshEvent>();
    let connect_task = tokio::spawn(ssh::connect(req, None, tx, 1));
    let (host_id, reply) = loop {
        match tokio::time::timeout(Duration::from_secs(10), rx.recv()).await {
            Ok(Some(SshEvent::NeedCredential { host_id, reply })) => break (host_id, reply),
            Ok(Some(_)) => continue,
            Ok(None) => panic!("SSH 任务提前结束"),
            Err(_) => panic!("等待 NeedCredential 超时"),
        }
    };
    let target = CredentialTarget::ProtocolAuth { host_id, reply: Some(reply) };
    app.open_credential_picker(target, "选择密码（SSH 认证）");
    let (item, pick_target) = match app.modal.take() {
        Some(Modal::Credentials(c)) => {
            assert_eq!(c.selected, 0);
            assert_eq!(c.items[0].label, "legacy@oldhost", "旧条目没有 username 时只显示名称");
            (c.items[0].clone(), c.target)
        }
        other => panic!("{other:?}"),
    };
    assert!(matches!(item.source, CredentialSource::Vault(ref id) if id == "legacy-host"));
    let cred = app.vault.as_ref().unwrap().get("legacy-host").unwrap().clone();
    let username = if cred.username.trim().is_empty() { None } else { Some(cred.username.clone()) };
    app.apply_credential(pick_target, cred.password.clone(), username).await;
    let session = tokio::time::timeout(Duration::from_secs(15), connect_task)
        .await
        .expect("连接超时")
        .unwrap()
        .expect("旧 host_id 凭据应兼容可用");
    assert_eq!(session.host.username, user);
    session.close().await;
    common::remove_test_user(user);
}
