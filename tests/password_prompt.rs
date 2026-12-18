//! 密码认证与“远端 shell 密码提示”弹窗的集成测试。

mod common;

use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use windterm_tui::app::{App, CredentialSource, CredentialTarget, Modal};
use windterm_tui::config::{AppConfig, AuthKind, HostConfig};
use windterm_tui::session::SessionRecord;
use windterm_tui::ssh::{
    self, ConnectRequest, CredentialAnswer, CredentialKind, CredentialRequest, Role, SshEvent,
};
use windterm_tui::vault::{Credential, Vault};
use zeroize::Zeroizing;

use common::{TestSshd, TestUser};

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
    let user = TestUser::create("pw").expect("创建临时用户失败");
    let sshd = TestSshd::start(true, Some(&user.name)).expect("启动临时 sshd");
    let (tx, _rx) = mpsc::unbounded_channel::<SshEvent>();

    let mut host = host_for(&sshd);
    host.username = user.name.clone();
    host.auth = AuthKind::Password;
    host.private_key_path = None;

    let req = ConnectRequest {
        host,
        password: Some(Zeroizing::new(user.password.clone())),
        key_passphrase: None,
        jump: None,
        proxy: None,
        cols: 80,
        rows: 24,
    };
    let session = ssh::connect(req, None, tx, 1).await.expect("密码认证应当成功");
    assert_eq!(session.host.username, user.name);
    session.close().await;
}

#[tokio::test]
async fn password_authentication_fails_with_wrong_password() {
    let user = TestUser::create("pw").expect("创建临时用户失败");
    let sshd = TestSshd::start(true, Some(&user.name)).expect("启动临时 sshd");
    let (tx, _rx) = mpsc::unbounded_channel::<SshEvent>();

    let mut host = host_for(&sshd);
    host.username = user.name.clone();
    host.auth = AuthKind::Password;
    host.private_key_path = None;

    let req = ConnectRequest {
        host,
        password: Some(Zeroizing::new("definitely-wrong".to_string())),
        key_passphrase: None,
        jump: None,
        proxy: None,
        cols: 80,
        rows: 24,
    };
    let err = ssh::connect(req, None, tx, 1).await.expect_err("错误密码必须失败");
    let msg = err.to_string();
    assert!(msg.contains("认证失败"), "错误信息不清晰：{msg}");
}

/// 远端 shell 里提示密码 → 弹出已保存凭据列表 → 选中后发送正确密码 → 只弹一次。
#[tokio::test]
async fn shell_password_prompt_pops_up_once_and_sends_correct_password() {
    let sshd = TestSshd::start_pubkey().expect("启动临时 sshd");
    let (tx, mut rx) = mpsc::unbounded_channel::<SshEvent>();

    let mut session_host = host_for(&sshd);
    session_host.credential_refs = vec!["cred-z".into()];
    let record_host = session_host.clone();
    let req = ConnectRequest {
        host: session_host,
        password: None,
        key_passphrase: None,
        jump: None,
        proxy: None,
        cols: 80,
        rows: 24,
    };
    let session = ssh::connect(req, None, tx, 1).await.expect("连接失败");

    // 准备一个带凭据的保险库。
    let dir = tempfile::tempdir().unwrap();
    let vpath = dir.path().join("vault.bin");
    let mut vault = Vault::create(&vpath, "master-password").unwrap();
    // 故意让绑定凭证的 id 排在后面，验证弹窗会把它置顶并默认选中。
    vault.set("cred-a", Credential::with_password("其他", "other", "other-pw"));
    vault.set("cred-z", Credential::with_password("root@test", "root", "shell-test-pw"));
    vault.save().unwrap();
    let vault = Vault::open(&vpath, "master-password").unwrap();

    let mut cfg = AppConfig::default();
    cfg.hosts.push(record_host.clone());
    let mut app = App::new(cfg, Some(vault));

    let session_id = session.id;
    let mut record = SessionRecord::new(session_id, record_host, 80, 24);
    record.attach_live(Box::new(session), None);
    app.sessions.push(record);
    app.active = Some(0);

    // 让远端打印 "Password: " 并读一行。
    app.sessions[0].live().unwrap().send(b"printf 'Password: '; read -r x; echo GOT:$x\n").await.unwrap();

    // 等待并检测密码提示。
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut detected = false;
    while Instant::now() < deadline {
        while let Ok(ev) = rx.try_recv() {
            if let SshEvent::Output { session_id: sid, attempt, data } = ev {
                app.on_ssh_output(sid, attempt, &data);
            }
        }
        if app.detect_password_prompt() {
            detected = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert!(detected, "未能检测到远端的密码提示");

    // 打开已保存凭据列表。
    app.open_credential_picker(CredentialTarget::ShellPrompt { session: session_id }, "选择密码（远端提示）");
    match &app.modal {
        Some(Modal::Credentials(c)) => {
            assert!(!c.items.is_empty(), "凭据列表为空");
            assert_eq!(c.items[0].label, "root@test（root）", "配对凭证应置顶并显示 名称（用户名）");
            assert_eq!(c.selected, 0, "配对凭证应默认选中（仍需用户确认）");
            assert!(!c.items.iter().any(|i| i.label == "其他（other）"), "shell 提示只过滤配对凭证");
            assert_eq!(c.items.last().unwrap().label, "手动输入密码…");
        }
        other => panic!("期望凭据选择弹窗，实际：{other:?}"),
    }

    // 同一个提示不应重复弹窗。
    app.dirty = true;
    assert!(!app.detect_password_prompt(), "同一个密码提示不应重复弹出");

    // 选中凭据 → 发送密码。
    let password = app.vault.as_ref().and_then(|v| v.password("cred-z")).map(|s| s.to_string());
    assert_eq!(password.as_deref(), Some("shell-test-pw"));
    let answer = CredentialAnswer { username: None, secret: Zeroizing::new(password.unwrap()) };
    app.apply_credential(CredentialTarget::ShellPrompt { session: session_id }, Some(answer)).await;

    // 远端应收到正确的密码。
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut got = false;
    while Instant::now() < deadline && !got {
        while let Ok(ev) = rx.try_recv() {
            if let SshEvent::Output { session_id: sid, attempt, data } = ev {
                app.on_ssh_output(sid, attempt, &data);
            }
        }
        let text = app.sessions[0].term.visible_lines().join("\n");
        if text.contains("GOT:shell-test-pw") {
            got = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert!(got, "远端没有收到正确的密码");

    app.sessions[0].live().unwrap().close().await;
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
    h.credential_refs = vec![cred_id.to_string()];
    h
}

/// 绑定命名凭证的主机：用凭证用户名 + 密码认证；协议层仍弹窗，用户显式选择后才发送。
#[tokio::test]
async fn bound_named_credential_authenticates_with_credential_username_and_password() {
    let user = TestUser::create("cred").expect("创建临时用户失败");
    let sshd = TestSshd::start(true, Some(&user.name)).expect("启动临时 sshd");
    let dir = tempfile::tempdir().unwrap();
    let vpath = dir.path().join("vault.bin");
    let mut vault = Vault::create(&vpath, "master-password").unwrap();
    let cred_id = vault.add_credential(Credential::with_password("生产机", &user.name, &user.password));
    vault.save().unwrap();
    let vault = Vault::open(&vpath, "master-password").unwrap();

    let host = bound_credential_host(&sshd, "h-cred", "wrong-host-user", &cred_id);
    let mut cfg = AppConfig::default();
    cfg.hosts.push(host.clone());
    let mut app = App::new(cfg, Some(vault));

    // 与 main.rs do_connect 一致：凭证用户名非空时优先于 host.username；不自动带密码。
    let prepared = app.prepare_host_for_connect(&host);
    assert_eq!(prepared.username, user.name, "应使用凭证里的 username");
    let record_host = prepared.clone();
    app.sessions.push(SessionRecord::new(1, record_host, 80, 24));
    app.active = Some(0);
    let req = ConnectRequest {
        host: prepared,
        password: None,
        key_passphrase: None,
        jump: None,
        proxy: None,
        cols: 80,
        rows: 24,
    };
    let (tx, mut rx) = mpsc::unbounded_channel::<SshEvent>();
    let connect_task = tokio::spawn(ssh::connect(req, None, tx, 1));

    // 协议层需要密码 → CredentialRequest 事件。
    let request = loop {
        match tokio::time::timeout(Duration::from_secs(10), rx.recv()).await {
            Ok(Some(ev @ SshEvent::CredentialRequest { .. })) => break ev,
            Ok(Some(_)) => continue,
            Ok(None) => panic!("SSH 任务提前结束"),
            Err(_) => panic!("等待 CredentialRequest 超时"),
        }
    };
    let (session_id, attempt, role, host_label, kind, username_hint, reply) = match request {
        SshEvent::CredentialRequest {
            session_id,
            attempt,
            role,
            host_label,
            kind,
            username_hint,
            reply,
            ..
        } => (session_id, attempt, role, host_label, kind, username_hint, reply),
        _ => unreachable!(),
    };
    assert_eq!(session_id, 1);
    assert_eq!(attempt, 1);
    assert_eq!(role, Role::Target);
    assert_eq!(kind, CredentialKind::Password);
    assert_eq!(host_label, "credhost");
    assert_eq!(username_hint.as_deref(), Some(user.name.as_str()));
    let target = CredentialTarget::ProtocolAuth {
        request: CredentialRequest {
            request_id: 1,
            session_id,
            attempt,
            role,
            host_label,
            kind,
            username_hint,
            reply,
        },
    };
    app.open_credential_picker(target, "选择密码（SSH 认证）");
    let (item, pick_target) = match app.modal.take() {
        Some(Modal::Credentials(c)) => {
            assert_eq!(c.selected, 0, "绑定凭证默认选中");
            assert_eq!(c.items[0].label, format!("生产机（{}）", user.name));
            assert_eq!(c.items.last().unwrap().label, "手动输入密码…");
            (c.items[0].clone(), c.target)
        }
        other => panic!("期望凭据选择弹窗：{other:?}"),
    };
    // 弹窗打开时仍未发送凭据：连接任务还在等待用户显式选择。
    assert!(!connect_task.is_finished(), "打开弹窗时绝不能自动完成认证");
    assert!(matches!(item.source, CredentialSource::Vault(ref id) if id == &cred_id));
    let cred = app.vault.as_ref().unwrap().get(&cred_id).unwrap().clone();
    let answer = CredentialAnswer {
        username: Some(cred.username.trim().to_string()),
        secret: Zeroizing::new(cred.password.clone().unwrap_or_default()),
    };
    app.apply_credential(pick_target, Some(answer)).await;
    let session = tokio::time::timeout(Duration::from_secs(15), connect_task)
        .await
        .expect("连接超时")
        .unwrap()
        .expect("凭证用户名 + 密码认证应成功");
    assert_eq!(session.host.username, user.name);
    session.close().await;
}

/// 旧 host_id 凭据兼容：凭证条目没有 username（空），回退到 host.username；仍能被密码弹窗选中。
#[tokio::test]
async fn legacy_host_id_credential_still_authenticates_with_host_username() {
    let user = TestUser::create("leg").expect("创建临时用户失败");
    let sshd = TestSshd::start(true, Some(&user.name)).expect("启动临时 sshd");
    let dir = tempfile::tempdir().unwrap();
    let vpath = dir.path().join("vault.bin");
    let mut vault = Vault::create(&vpath, "master-password").unwrap();
    let mut legacy = Credential::new("legacy@oldhost");
    legacy.password = Some(user.password.clone());
    vault.set("legacy-host", legacy);
    vault.save().unwrap();
    let vault = Vault::open(&vpath, "master-password").unwrap();

    let host = bound_credential_host(&sshd, "legacy-host", &user.name, "legacy-host");
    let mut cfg = AppConfig::default();
    cfg.hosts.push(host.clone());
    let mut app = App::new(cfg, Some(vault));
    let prepared = app.prepare_host_for_connect(&host);
    assert_eq!(prepared.username, user.name, "旧条目空 username 应回退到 host.username");
    let record_host = prepared.clone();
    app.sessions.push(SessionRecord::new(1, record_host, 80, 24));
    app.active = Some(0);
    let req = ConnectRequest {
        host: prepared,
        password: None,
        key_passphrase: None,
        jump: None,
        proxy: None,
        cols: 80,
        rows: 24,
    };
    let (tx, mut rx) = mpsc::unbounded_channel::<SshEvent>();
    let connect_task = tokio::spawn(ssh::connect(req, None, tx, 1));
    let request = loop {
        match tokio::time::timeout(Duration::from_secs(10), rx.recv()).await {
            Ok(Some(ev @ SshEvent::CredentialRequest { .. })) => break ev,
            Ok(Some(_)) => continue,
            Ok(None) => panic!("SSH 任务提前结束"),
            Err(_) => panic!("等待 CredentialRequest 超时"),
        }
    };
    let (session_id, attempt, role, host_label, kind, username_hint, reply) = match request {
        SshEvent::CredentialRequest {
            session_id,
            attempt,
            role,
            host_label,
            kind,
            username_hint,
            reply,
            ..
        } => (session_id, attempt, role, host_label, kind, username_hint, reply),
        _ => unreachable!(),
    };
    let target = CredentialTarget::ProtocolAuth {
        request: CredentialRequest {
            request_id: 1,
            session_id,
            attempt,
            role,
            host_label,
            kind,
            username_hint,
            reply,
        },
    };
    app.open_credential_picker(target, "选择密码（SSH 认证）");
    let (item, pick_target) = match app.modal.take() {
        Some(Modal::Credentials(c)) => {
            assert_eq!(c.selected, 0);
            assert_eq!(
                c.items[0].label, "legacy@oldhost（未设用户名）",
                "旧条目无用户名应统一显示未设用户名"
            );
            (c.items[0].clone(), c.target)
        }
        other => panic!("{other:?}"),
    };
    assert!(matches!(item.source, CredentialSource::Vault(ref id) if id == "legacy-host"));
    let cred = app.vault.as_ref().unwrap().get("legacy-host").unwrap().clone();
    let username = if cred.username.trim().is_empty() { None } else { Some(cred.username.clone()) };
    let answer =
        CredentialAnswer { username, secret: Zeroizing::new(cred.password.clone().unwrap_or_default()) };
    app.apply_credential(pick_target, Some(answer)).await;
    let session = tokio::time::timeout(Duration::from_secs(15), connect_task)
        .await
        .expect("连接超时")
        .unwrap()
        .expect("旧 host_id 凭据应兼容可用");
    assert_eq!(session.host.username, user.name);
    session.close().await;
}
