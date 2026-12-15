//! 密码认证与“远端 shell 密码提示”弹窗的集成测试。

mod common;

use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use windterm_tui::app::{App, CredentialTarget, Modal};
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

    let req = ConnectRequest {
        host: host_for(&sshd),
        password: None,
        key_passphrase: None,
        cols: 80,
        rows: 24,
    };
    let session = ssh::connect(req, None, tx, 1).await.expect("连接失败");

    // 准备一个带凭据的保险库。
    let dir = tempfile::tempdir().unwrap();
    let vpath = dir.path().join("vault.bin");
    let mut vault = Vault::create(&vpath, "master-password").unwrap();
    vault.set(
        "cred-1",
        Credential {
            label: "root@test".into(),
            password: Some(TEST_PASSWORD.to_string()),
            key_passphrase: None,
        },
    );
    vault.save().unwrap();
    let vault = Vault::open(&vpath, "master-password").unwrap();

    let mut cfg = AppConfig::default();
    cfg.hosts.push(host_for(&sshd));
    let mut app = App::new(cfg, Some(vault));

    let session_id = session.id;
    app.sessions.push(session);
    app.active = Some(0);

    // 让远端打印 "Password: " 并读一行。
    app.sessions[0]
        .send(b"printf 'Password: '; read -r x; echo GOT:$x\n")
        .await
        .unwrap();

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
    app.open_credential_picker(
        CredentialTarget::ShellPrompt { session: 0 },
        "选择密码（远端提示）",
    );
    match &app.modal {
        Some(Modal::Credentials(c)) => {
            assert!(!c.items.is_empty(), "凭据列表为空");
            assert!(
                c.items.iter().any(|i| i.label == "root@test"),
                "凭据列表里没有已保存的凭据：{:?}",
                c.items
            );
        }
        other => panic!("期望凭据选择弹窗，实际：{other:?}"),
    }

    // 同一个提示不应重复弹窗。
    app.dirty = true;
    assert!(
        !app.detect_password_prompt(),
        "同一个密码提示不应重复弹出"
    );

    // 选中凭据 → 发送密码。
    let password = app
        .vault
        .as_ref()
        .and_then(|v| v.password("cred-1"))
        .map(|s| s.to_string());
    assert_eq!(password.as_deref(), Some(TEST_PASSWORD));
    app.apply_credential(CredentialTarget::ShellPrompt { session: 0 }, password)
        .await;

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
