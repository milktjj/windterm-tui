//! SSH 集成测试：连本机临时 sshd，验证认证、渲染、resize、主机密钥与事件模型。

mod common;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use windterm_tui::app::App;
use windterm_tui::config::{AppConfig, AuthKind, HostConfig};
use windterm_tui::session::SessionState;
use windterm_tui::ssh::{
    self, CancelHandle, ConnectOptions, ConnectRequest, HostKeyAcceptVerdict, HostKeyVerdict, Role, SshEvent,
    SshFailure,
};
use windterm_tui::term::TerminalState;
use zeroize::Zeroizing;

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

fn req_for(host: HostConfig) -> ConnectRequest {
    ConnectRequest { host, password: None, key_passphrase: None, jump: None, proxy: None, cols: 80, rows: 24 }
}

/// 把事件里的远端输出喂给终端，等待出现一整行等于 `needle` 的内容。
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
async fn public_key_auth_and_output_rendering() {
    let sshd = TestSshd::start_pubkey().expect("启动临时 sshd");
    let (tx, mut rx) = mpsc::unbounded_channel::<SshEvent>();

    let session = ssh::connect(req_for(host_for(&sshd, AuthKind::Key)), None, tx, 1).await.expect("连接失败");
    let mut term = TerminalState::new(80, 24);

    session.send(b"echo WTUI_MARKER_1\n").await.unwrap();
    let text = wait_for_line(&mut term, &mut rx, "WTUI_MARKER_1", Duration::from_secs(10)).await;
    assert!(text.contains("WTUI_MARKER_1"), "未看到回显，实际输出：\n{text}");

    // 颜色 + 粗体（用八进制转义，回显里不会出现 "RED" 三个字母）
    session.send(b"printf '\\033[31m\\033[1mRED\\033[0m\\n'\n").await.unwrap();
    let text = wait_for_line(&mut term, &mut rx, "RED", Duration::from_secs(10)).await;
    assert!(text.contains("RED"), "颜色输出失败：\n{text}");

    // 中文（宽字符）
    session.send(b"printf '\\344\\270\\255\\346\\226\\207\\n'\n").await.unwrap();
    let text = wait_for_line(&mut term, &mut rx, "中文", Duration::from_secs(10)).await;
    assert!(text.contains("中文"), "中文渲染失败，输出：\n{text}");

    // 检查单元格的样式（红色 + 粗体）
    let mut buf = ratatui::buffer::Buffer::empty(ratatui::layout::Rect::new(0, 0, 80, 24));
    let area = ratatui::layout::Rect::new(0, 0, 80, 24);
    term.render(&mut buf, area, None);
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
    let text = wait_for_line(&mut term, &mut rx, "中文X", Duration::from_secs(10)).await;
    assert!(text.contains("中文X"), "宽字符后跟 ASCII 失败：\n{text}");
    let mut buf = ratatui::buffer::Buffer::empty(ratatui::layout::Rect::new(0, 0, 80, 24));
    term.render(&mut buf, area, None);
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

    let session = ssh::connect(req_for(host_for(&sshd, AuthKind::Key)), None, tx, 1).await.expect("连接失败");
    let mut term = TerminalState::new(80, 24);

    session.send(b"stty size\n").await.unwrap();
    let text = wait_for_line(&mut term, &mut rx, "24 80", Duration::from_secs(10)).await;
    assert!(text.contains("24 80"), "初始尺寸不正确：\n{text}");

    // 调整本地终端尺寸并通知远端
    term.resize(120, 40);
    session.resize(120, 40).await.unwrap();
    session.send(b"stty size\n").await.unwrap();
    let text = wait_for_line(&mut term, &mut rx, "40 120", Duration::from_secs(10)).await;
    assert!(text.contains("40 120"), "远端未收到新的窗口大小：\n{text}");

    session.close().await;
}

#[tokio::test]
async fn host_key_tofu_records_then_rejects_mismatch() {
    let sshd = TestSshd::start_pubkey().expect("启动临时 sshd");
    let (tx, mut rx) = mpsc::unbounded_channel::<SshEvent>();

    // 第一次连接：TOFU，应当成功且发出 HostKeyAccepted(Accepted + 指纹)。
    let session = ssh::connect(req_for(host_for(&sshd, AuthKind::Key)), None, tx.clone(), 1)
        .await
        .expect("首次连接应成功");
    let mut fp = None;
    while let Ok(event) = rx.try_recv() {
        if let SshEvent::HostKeyAccepted { session_id, attempt, role, host, port, fingerprint, verdict } =
            event
        {
            assert_eq!((session_id, attempt), (1, 1));
            assert_eq!(role, ssh::Role::Target);
            assert_eq!(host, "127.0.0.1");
            assert_eq!(port, sshd.port);
            assert_eq!(verdict, HostKeyAcceptVerdict::Accepted);
            assert!(fingerprint.starts_with("SHA256:"), "{fingerprint}");
            fp = Some(fingerprint);
        }
    }
    let real_fp = fp.expect("首次连接应发出 HostKeyAccepted 事件");
    drop(session);

    // 用同一指纹再连：Matched。
    let session2 =
        ssh::connect(req_for(host_for(&sshd, AuthKind::Key)), Some(real_fp.clone()), tx.clone(), 2)
            .await
            .expect("指纹一致应成功");
    let mut matched = false;
    while let Ok(event) = rx.try_recv() {
        if let SshEvent::HostKeyAccepted { session_id, attempt, verdict, .. } = event {
            assert_eq!((session_id, attempt), (2, 1));
            if verdict == HostKeyAcceptVerdict::Matched {
                matched = true;
            }
        }
    }
    assert!(matched, "已知指纹一致时应发出 Matched 事件");
    drop(session2);

    // 用一个明显不同的指纹再连一次 → 必须被拒绝并分类为 HostKeyMismatch。
    let err = ssh::connect(
        req_for(host_for(&sshd, AuthKind::Key)),
        Some("SHA256:definitely-not-the-real-key".into()),
        tx,
        3,
    )
    .await
    .expect_err("指纹不一致时必须拒绝连接");
    assert!(matches!(err, SshFailure::HostKeyMismatch { .. }), "实际错误：{err:?}");
    let msg = err.to_string();
    assert!(msg.contains("主机密钥校验失败"), "错误信息不清晰：{msg}");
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
        password: Some(Zeroizing::new("unused".into())),
        key_passphrase: None,
        jump: None,
        proxy: None,
        cols: 80,
        rows: 24,
    };
    let err = ssh::connect(req, None, tx, 1).await.expect_err("错误的密钥必须失败");
    assert!(matches!(err, SshFailure::Auth(_)), "实际错误：{err:?}");
    let msg = err.to_string();
    assert!(msg.contains("认证失败"), "错误信息不清晰：{msg}");
}

#[test]
fn echo_server_helper_roundtrips_and_shuts_down() {
    let server = common::start_echo_server().expect("启动回显服务");
    let addr = server.addr;
    let mut stream = TcpStream::connect(addr).expect("连接回显服务");
    stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    stream.write_all(b"wtui-echo-ok").unwrap();
    let mut buf = [0u8; 12];
    stream.read_exact(&mut buf).unwrap();
    assert_eq!(&buf, b"wtui-echo-ok");
    drop(stream);
    drop(server);
    // Drop 后端口应不再接受连接（监听线程已退出）。
    assert!(TcpStream::connect_timeout(&addr, Duration::from_millis(100)).is_err());
}

#[tokio::test]
async fn event_model_persists_host_key_and_marks_remote_close_failed() {
    let sshd = TestSshd::start_pubkey().expect("启动临时 sshd");
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");
    let host = host_for(&sshd, AuthKind::Key);
    let mut cfg = AppConfig::default();
    cfg.hosts.push(host.clone());
    let mut app = App::new(cfg, None);
    app.set_config_path(&cfg_path);
    let session_id = app.create_session_record(host.clone());

    let (tx, mut rx) = mpsc::unbounded_channel::<SshEvent>();
    let cancel = CancelHandle::new();
    let opts = ConnectOptions {
        session_id,
        attempt: 1,
        role: Role::Target,
        known_fingerprint: None,
        connect_timeout: Duration::from_secs(5),
        keepalive_interval_secs: 30,
        keepalive_max_misses: 3,
        events: tx.clone(),
        cancel: Some(cancel.clone()),
    };
    let req = ConnectRequest {
        host,
        password: None,
        key_passphrase: None,
        jump: None,
        proxy: None,
        cols: 80,
        rows: 24,
    };
    let connect_task = tokio::spawn(async move {
        if let Ok(session) = ssh::connect_with_options(req, opts).await {
            let _ = tx.send(SshEvent::Ready { session_id, attempt: 1, session: Box::new(session) });
        }
    });

    // 依次处理连接阶段产生的 HostKeyAccepted / Ready 事件。
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut got_ready = false;
    let mut got_host_key = false;
    while Instant::now() < deadline && !got_ready {
        let ev = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("等待连接事件超时")
            .expect("事件通道关闭");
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
                    .expect("当前 attempt 应接受 HostKeyAccepted");
                assert!(res.is_ok(), "保存配置失败：{res:?}");
                got_host_key = true;
                // 立即落盘 known_hosts + last_connected_at。
                let saved = AppConfig::load(&cfg_path).unwrap();
                assert_eq!(
                    saved.known_hosts.get(&format!("{host}:{port}")).map(String::as_str),
                    Some(fingerprint.as_str())
                );
                assert!(saved.hosts[0].last_connected_at > 0);
            }
            SshEvent::Ready { session_id: sid, attempt, session } => {
                assert!(app.on_ssh_ready(sid, attempt, session));
                got_ready = true;
            }
            _ => {}
        }
    }
    assert!(got_host_key && got_ready, "未收到 HostKeyAccepted / Ready：{got_host_key} {got_ready}");
    connect_task.await.unwrap();
    assert_eq!(app.record_by_id(session_id).unwrap().state, SessionState::Connected);
    assert!(app.record_by_id(session_id).unwrap().is_connected());

    // 远端输出通过 Output { session_id, attempt } 写入记录终端。
    app.record_by_id(session_id).unwrap().live().unwrap().send(b"echo EVENT_MODEL_OK\n").await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut seen = false;
    while Instant::now() < deadline && !seen {
        while let Ok(ev) = rx.try_recv() {
            if let SshEvent::Output { session_id: sid, attempt, data } = ev {
                app.on_ssh_output(sid, attempt, &data);
            }
        }
        seen = app
            .record_by_id(session_id)
            .unwrap()
            .term
            .visible_lines()
            .iter()
            .any(|l| l.contains("EVENT_MODEL_OK"));
        if !seen {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    assert!(seen, "Output 事件未写入会话记录终端");

    // 非主动断开（远端 shell 退出 / 通道 EOF）→ Failed 保留终端内容与 last_error。
    app.record_by_id(session_id).unwrap().live().unwrap().send(b"exit\n").await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut disconnected = 0;
    while Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
            Ok(Some(SshEvent::Disconnected { session_id: sid, attempt, reason })) => {
                assert_eq!((sid, attempt), (session_id, 1));
                disconnected += 1;
                let _ = app.on_ssh_disconnected(sid, attempt, reason);
                break;
            }
            Ok(Some(_)) => continue,
            Ok(None) => break,
            Err(_) => break,
        }
    }
    assert_eq!(disconnected, 1, "每个 attempt 应恰好一次 Disconnected");
    let rec = app.record_by_id(session_id).unwrap();
    assert_eq!(rec.state, SessionState::Failed);
    assert!(rec.last_error.is_some());
    assert!(rec.term.visible_lines().iter().any(|l| l.contains("EVENT_MODEL_OK")));
    // 终态后不应再有重复的 Disconnected。
    tokio::time::sleep(Duration::from_millis(200)).await;
    while let Ok(ev) = rx.try_recv() {
        assert!(!matches!(ev, SshEvent::Disconnected { .. }), "不应重复发送 Disconnected");
    }
}

#[tokio::test]
async fn connect_failure_emits_single_structured_disconnected() {
    // 找一个未监听端口：先 bind 再关闭。
    let port = {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        listener.local_addr().unwrap().port()
    };
    let host = test_host_unused(port);
    let (tx, mut rx) = mpsc::unbounded_channel::<SshEvent>();
    let opts = ConnectOptions {
        session_id: 9,
        attempt: 1,
        role: Role::Target,
        known_fingerprint: None,
        connect_timeout: Duration::from_secs(1),
        keepalive_interval_secs: 30,
        keepalive_max_misses: 3,
        events: tx,
        cancel: None,
    };
    let req = ConnectRequest {
        host,
        password: None,
        key_passphrase: None,
        jump: None,
        proxy: None,
        cols: 80,
        rows: 24,
    };
    let err = ssh::connect_with_options(req, opts).await.expect_err("未监听端口应连接失败");
    assert!(matches!(err, SshFailure::Connect(_)), "{err:?}");
    let mut events = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        events.push(ev);
    }
    let disc: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            SshEvent::Disconnected { session_id, attempt, reason } => {
                Some((*session_id, *attempt, reason.clone()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(disc.len(), 1, "连接失败应恰好一个 Disconnected：{disc:?}");
    assert_eq!(disc[0].0, 9);
    assert_eq!(disc[0].1, 1);
    assert_eq!(disc[0].2, err);
}

fn test_host_unused(port: u16) -> HostConfig {
    let mut h = HostConfig::new("unused", "unused", "127.0.0.1");
    h.port = port;
    h.username = "root".into();
    h.auth = AuthKind::Key;
    h
}
