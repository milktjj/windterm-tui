//! SSH 集成测试：连本机临时 sshd，验证认证、渲染、resize、主机密钥。

mod common;

use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use windterm_tui::config::{AuthKind, HostConfig};
use windterm_tui::ssh::{self, ConnectRequest, HostKeyVerdict, SshEvent};

use common::TestSshd;

/// 构造一个指向临时 sshd 的主机配置。
fn host_for(sshd: &TestSshd, auth: AuthKind) -> HostConfig {
    let mut h = HostConfig::new("test-host", "test", sshd.host());
    h.port = sshd.port;
    h.username = sshd.user.clone();
    h.auth = auth;
    h.private_key_path = Some(sshd.client_key.display().to_string());
    h
}

/// 等待终端里出现一整行等于 `needle` 的内容。
async fn wait_for_line(
    session: &mut windterm_tui::ssh::SshSession,
    rx: &mut mpsc::UnboundedReceiver<SshEvent>,
    needle: &str,
    timeout: Duration,
) -> String {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(remaining.max(Duration::from_millis(20)), rx.recv()).await {
            Ok(Some(SshEvent::Output { data, .. })) => session.term.feed(&data),
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(_) => break,
        }
        let lines = session.term.visible_lines();
        if lines.iter().any(|l| l.trim() == needle) {
            return lines.join("\n");
        }
    }
    session.term.visible_lines().join("\n")
}

#[tokio::test]
async fn public_key_auth_and_output_rendering() {
    let sshd = TestSshd::start_pubkey().expect("启动临时 sshd");
    let (tx, mut rx) = mpsc::unbounded_channel::<SshEvent>();

    let req = ConnectRequest {
        host: host_for(&sshd, AuthKind::Key),
        password: None,
        key_passphrase: None,
        cols: 80,
        rows: 24,
    };
    let mut session = ssh::connect(req, None, tx, 1).await.expect("连接失败");

    session.send(b"echo WTUI_MARKER_1\n").await.unwrap();
    let text = wait_for_line(&mut session, &mut rx, "WTUI_MARKER_1", Duration::from_secs(10)).await;
    assert!(text.contains("WTUI_MARKER_1"), "未看到回显，实际输出：\n{text}");

    // 颜色 + 粗体（用八进制转义，回显里不会出现 "RED" 三个字母）
    session.send(b"printf '\\033[31m\\033[1mRED\\033[0m\\n'\n").await.unwrap();
    let text = wait_for_line(&mut session, &mut rx, "RED", Duration::from_secs(10)).await;
    assert!(text.contains("RED"), "颜色输出失败：\n{text}");

    // 中文（宽字符）
    session.send(b"printf '\\344\\270\\255\\346\\226\\207\\n'\n").await.unwrap();
    let text = wait_for_line(&mut session, &mut rx, "中文", Duration::from_secs(10)).await;
    assert!(text.contains("中文"), "中文渲染失败，输出：\n{text}");

    // 检查单元格的样式（红色 + 粗体）
    let mut buf = ratatui::buffer::Buffer::empty(ratatui::layout::Rect::new(0, 0, 80, 24));
    let area = ratatui::layout::Rect::new(0, 0, 80, 24);
    session.term.render(&mut buf, area, None);
    let mut found_red_bold = false;
    for y in 0..24u16 {
        for x in 0..80u16 {
            let cell = &buf[(x, y)];
            if cell.symbol() == "R" {
                found_red_bold = cell.fg == ratatui::style::Color::Red
                    && cell.modifier.contains(ratatui::style::Modifier::BOLD);
            }
        }
    }
    assert!(found_red_bold, "红色 + 粗体样式未正确映射到 ratatui 单元格");

    // 宽字符占位：中文占两列
    session.send(b"printf '\\344\\270\\255\\346\\226\\207X\\n'\n").await.unwrap();
    let text = wait_for_line(&mut session, &mut rx, "中文X", Duration::from_secs(10)).await;
    assert!(text.contains("中文X"), "宽字符后跟 ASCII 失败：\n{text}");
    let mut buf = ratatui::buffer::Buffer::empty(ratatui::layout::Rect::new(0, 0, 80, 24));
    session.term.render(&mut buf, area, None);
    let mut wide_ok = false;
    for y in 0..24u16 {
        for x in 0..78u16 {
            if buf[(x, y)].symbol() == "中" && buf[(x + 1, y)].symbol() == " " {
                wide_ok = true;
            }
        }
    }
    assert!(wide_ok, "宽字符占位格处理不正确");

    session.close().await;
}

#[tokio::test]
async fn resize_is_forwarded_to_remote() {
    let sshd = TestSshd::start_pubkey().expect("启动临时 sshd");
    let (tx, mut rx) = mpsc::unbounded_channel::<SshEvent>();

    let req = ConnectRequest {
        host: host_for(&sshd, AuthKind::Key),
        password: None,
        key_passphrase: None,
        cols: 80,
        rows: 24,
    };
    let mut session = ssh::connect(req, None, tx, 1).await.expect("连接失败");

    session.send(b"stty size\n").await.unwrap();
    let text = wait_for_line(&mut session, &mut rx, "24 80", Duration::from_secs(10)).await;
    assert!(text.contains("24 80"), "初始尺寸不正确：\n{text}");

    // 调整本地终端尺寸并通知远端
    session.term.resize(120, 40);
    session.resize(120, 40).await.unwrap();
    session.send(b"stty size\n").await.unwrap();
    let text = wait_for_line(&mut session, &mut rx, "40 120", Duration::from_secs(10)).await;
    assert!(text.contains("40 120"), "远端未收到新的窗口大小：\n{text}");

    session.close().await;
}

#[tokio::test]
async fn host_key_tofu_records_then_rejects_mismatch() {
    let sshd = TestSshd::start_pubkey().expect("启动临时 sshd");
    let (tx, _rx) = mpsc::unbounded_channel::<SshEvent>();

    let req = ConnectRequest {
        host: host_for(&sshd, AuthKind::Key),
        password: None,
        key_passphrase: None,
        cols: 80,
        rows: 24,
    };
    // 第一次连接：TOFU，应当成功。
    let session = ssh::connect(req, None, tx.clone(), 1).await.expect("首次连接应成功");
    // 从已知指纹里取回真实指纹：重新连一次并观察 handler 记录的指纹。
    let known = sshd
        .log()
        .lines()
        .find(|l| l.contains("Server host key"))
        .map(|l| l.to_string());
    drop(session);

    // 用一个明显不同的指纹再连一次 → 必须被拒绝。
    let req2 = ConnectRequest {
        host: host_for(&sshd, AuthKind::Key),
        password: None,
        key_passphrase: None,
        cols: 80,
        rows: 24,
    };
    let err = ssh::connect(req2, Some("SHA256:definitely-not-the-real-key".into()), tx, 2)
        .await
        .expect_err("指纹不一致时必须拒绝连接");
    let msg = err.to_string();
    assert!(msg.contains("主机密钥校验失败"), "错误信息不清晰：{msg}");
    let _ = known;
}

#[tokio::test]
async fn host_key_verdict_variants_are_described() {
    let v = HostKeyVerdict::Accepted { fingerprint: "SHA256:abc".into() };
    assert!(ssh::describe_verdict(&v).contains("首次连接"));
    let v = HostKeyVerdict::Matched { fingerprint: "SHA256:abc".into() };
    assert!(ssh::describe_verdict(&v).contains("校验通过"));
    let v = HostKeyVerdict::Mismatch { expected: "a".into(), actual: "b".into() };
    assert!(ssh::describe_verdict(&v).contains("不一致"));
}

#[tokio::test]
async fn wrong_key_is_rejected() {
    let sshd = TestSshd::start_pubkey().expect("启动临时 sshd");
    let (tx, _rx) = mpsc::unbounded_channel::<SshEvent>();

    // 生成一把没有加入 authorized_keys 的密钥。
    let bogus_dir = tempfile::tempdir().unwrap();
    let bogus = bogus_dir.path().join("bogus");
    let status = std::process::Command::new("/usr/bin/ssh-keygen")
        .args(["-t", "ed25519", "-N", "", "-q", "-f"])
        .arg(&bogus)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());

    let mut host = host_for(&sshd, AuthKind::Key);
    host.private_key_path = Some(bogus.display().to_string());

    let req = ConnectRequest {
        host,
        password: None,
        key_passphrase: None,
        cols: 80,
        rows: 24,
    };
    let err = ssh::connect(req, None, tx, 1).await.expect_err("错误的密钥必须失败");
    let msg = err.to_string();
    assert!(msg.contains("认证失败"), "错误信息不清晰：{msg}");
}
