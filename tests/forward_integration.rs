//! R4 端口转发集成测试：Local / Dynamic SOCKS5 / Remote（真实临时 sshd）。

mod common;

use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use windterm_tui::app::{App, ForwardStatus};
use windterm_tui::config::{AppConfig, AuthKind, HostConfig};
use windterm_tui::forward::{self, ForwardKind, ForwardRegistry, ForwardsFile, PortForwardRule};
use windterm_tui::ssh::{self, ConnectOptions, ConnectRequest, SshEvent};

use common::{free_port, start_echo_server, TestSshd};

fn host_for(sshd: &TestSshd) -> HostConfig {
    let mut h = HostConfig::new("test-host", "test", sshd.host());
    h.port = sshd.port;
    h.username = sshd.user.clone();
    h.auth = AuthKind::Key;
    h.private_key_path = Some(sshd.client_key.display().to_string());
    h
}

async fn connect_sshd(
    sshd: &TestSshd,
    registry: Option<Arc<StdMutex<ForwardRegistry>>>,
) -> windterm_tui::ssh::SshSession {
    let (tx, _rx) = mpsc::unbounded_channel::<SshEvent>();
    let host = host_for(sshd);
    let req = ConnectRequest {
        host,
        password: None,
        key_passphrase: None,
        jump: None,
        proxy: None,
        cols: 80,
        rows: 24,
    };
    let opts = ConnectOptions {
        session_id: 1,
        attempt: 1,
        role: windterm_tui::ssh::Role::Target,
        known_fingerprint: None,
        connect_timeout: Duration::from_secs(10),
        keepalive_interval_secs: 30,
        keepalive_max_misses: 3,
        events: tx,
        cancel: None,
    };
    ssh::connect_with_options_in_registry(req, opts, registry).await.expect("连接测试 sshd 失败")
}

fn local_rule(id: &str, bind_port: u16, target_port: u16) -> PortForwardRule {
    PortForwardRule {
        id: id.into(),
        name: "echo".into(),
        host_id: "test-host".into(),
        kind: ForwardKind::Local,
        bind_addr: "127.0.0.1".into(),
        bind_port,
        target_host: "127.0.0.1".into(),
        target_port,
        auto_start: false,
    }
}

async fn wait_port_listening(port: u16) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if TcpStream::connect(("127.0.0.1", port)).await.is_ok() {
            return;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("端口 {port} 未在限时内监听");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn echo_roundtrip(port: u16, payload: &[u8]) -> Vec<u8> {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.expect("连接转发端口失败");
    stream.write_all(payload).await.expect("写入转发数据失败");
    let mut buf = vec![0u8; payload.len()];
    tokio::time::timeout(Duration::from_secs(5), stream.read_exact(&mut buf))
        .await
        .expect("读取回声超时")
        .expect("读取回声失败");
    buf
}

#[tokio::test]
async fn local_forward_forwards_concurrent_connections_and_stops() {
    let sshd = TestSshd::start_pubkey().expect("启动 sshd");
    let echo = start_echo_server().expect("启动 echo");
    let session = connect_sshd(&sshd, None).await;
    let registry = Arc::new(StdMutex::new(ForwardRegistry::new()));
    let bind_port = free_port().unwrap();
    let rule = local_rule("f-local", bind_port, echo.addr.port());
    let running = forward::start_forward(&rule, 1, session.handle.clone(), &registry)
        .await
        .expect("启动 Local 转发失败");

    // 每连接独立 task：并发 5 个连接都收到各自回声。
    let mut tasks = Vec::new();
    for i in 0..5u8 {
        tasks.push(tokio::spawn(async move {
            let payload = vec![b'a' + i; 128];
            let got = echo_roundtrip(bind_port, &payload).await;
            assert_eq!(got, payload);
        }));
    }
    for t in tasks {
        t.await.unwrap();
    }
    assert!(running.stats.connection_count() >= 5);

    running.stop().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(TcpStream::connect(("127.0.0.1", bind_port)).await.is_err(), "停止后监听应关闭");
    session.close().await;
}

#[tokio::test]
async fn dynamic_forward_socks5_no_auth_and_error_replies() {
    let sshd = TestSshd::start_pubkey().expect("启动 sshd");
    let echo = start_echo_server().expect("启动 echo");
    let session = connect_sshd(&sshd, None).await;
    let registry = Arc::new(StdMutex::new(ForwardRegistry::new()));
    let bind_port = free_port().unwrap();
    let rule = PortForwardRule {
        id: "f-socks".into(),
        name: "socks".into(),
        host_id: "test-host".into(),
        kind: ForwardKind::Dynamic,
        bind_addr: "127.0.0.1".into(),
        bind_port,
        target_host: String::new(),
        target_port: 0,
        auto_start: false,
    };
    let running =
        forward::start_forward(&rule, 1, session.handle.clone(), &registry).await.expect("启动动态转发失败");

    // 1) 无认证握手 + IPv4 CONNECT 到 echo。
    let mut tcp = TcpStream::connect(("127.0.0.1", bind_port)).await.unwrap();
    tcp.write_all(&[0x05, 0x01, 0x00]).await.unwrap();
    let mut method = [0u8; 2];
    tcp.read_exact(&mut method).await.unwrap();
    assert_eq!(method, [0x05, 0x00]);
    let mut req = vec![0x05, 0x01, 0x00, 0x01, 127, 0, 0, 1];
    req.extend_from_slice(&echo.addr.port().to_be_bytes());
    tcp.write_all(&req).await.unwrap();
    let mut reply = [0u8; 10];
    tcp.read_exact(&mut reply).await.unwrap();
    assert_eq!(reply[0], 0x05);
    assert_eq!(reply[1], 0x00, "CONNECT 应返回成功 0x00");
    // 成功握手后双向数据。
    tcp.write_all(b"socks-echo").await.unwrap();
    let mut data = [0u8; 10];
    tcp.read_exact(&mut data).await.unwrap();
    assert_eq!(&data, b"socks-echo");

    // 2) 域名 CONNECT（localhost）。
    let mut tcp = TcpStream::connect(("127.0.0.1", bind_port)).await.unwrap();
    tcp.write_all(&[0x05, 0x01, 0x00]).await.unwrap();
    tcp.read_exact(&mut method).await.unwrap();
    let mut domain_req = vec![0x05, 0x01, 0x00, 0x03, 9];
    domain_req.extend_from_slice(b"localhost");
    domain_req.extend_from_slice(&echo.addr.port().to_be_bytes());
    tcp.write_all(&domain_req).await.unwrap();
    tcp.read_exact(&mut reply).await.unwrap();
    assert_eq!(reply[1], 0x00);
    tcp.write_all(b"domain").await.unwrap();
    let mut b2 = [0u8; 6];
    tcp.read_exact(&mut b2).await.unwrap();
    assert_eq!(&b2, b"domain");

    // 3) 不支持的方法 → 0xFF 并关闭。
    let mut tcp = TcpStream::connect(("127.0.0.1", bind_port)).await.unwrap();
    tcp.write_all(&[0x05, 0x01, 0x02]).await.unwrap();
    let mut m = [0u8; 2];
    tcp.read_exact(&mut m).await.unwrap();
    assert_eq!(m, [0x05, 0xFF]);
    let mut end = [0u8; 1];
    let n = tokio::time::timeout(Duration::from_secs(2), tcp.read(&mut end)).await.unwrap();
    assert!(matches!(n, Ok(0) | Err(_)), "拒绝后应关闭连接");

    // 4) BIND → 0x07。
    let mut tcp = TcpStream::connect(("127.0.0.1", bind_port)).await.unwrap();
    tcp.write_all(&[0x05, 0x01, 0x00]).await.unwrap();
    tcp.read_exact(&mut method).await.unwrap();
    tcp.write_all(&[0x05, 0x02, 0x00, 0x01, 127, 0, 0, 1, 0, 80]).await.unwrap();
    let mut rep = [0u8; 10];
    tcp.read_exact(&mut rep).await.unwrap();
    assert_eq!(rep[1], 0x07, "BIND 应返回 0x07");

    // 5) CONNECT 到未监听端口 → 失败应答码（连通性失败映射）。
    let dead_port = free_port().unwrap();
    let mut tcp = TcpStream::connect(("127.0.0.1", bind_port)).await.unwrap();
    tcp.write_all(&[0x05, 0x01, 0x00]).await.unwrap();
    tcp.read_exact(&mut method).await.unwrap();
    let mut req = vec![0x05, 0x01, 0x00, 0x01, 127, 0, 0, 1];
    req.extend_from_slice(&dead_port.to_be_bytes());
    tcp.write_all(&req).await.unwrap();
    let mut rep = [0u8; 10];
    let read = tokio::time::timeout(Duration::from_secs(3), tcp.read_exact(&mut rep)).await;
    assert!(read.is_ok(), "应返回失败应答");
    assert_ne!(rep[1], 0x00, "连接不可达目标不应返回成功码");

    running.stop().await;
    session.close().await;
}

#[tokio::test]
async fn remote_forward_allocates_port_and_rejects_unmatched_channel() {
    let sshd = TestSshd::start_pubkey().expect("启动 sshd");
    let echo = start_echo_server().expect("启动 echo");
    let registry = Arc::new(StdMutex::new(ForwardRegistry::new()));
    let session = connect_sshd(&sshd, Some(registry.clone())).await;

    // bind_port=0：请求远端分配端口。
    let rule = PortForwardRule {
        id: "f-remote".into(),
        name: "remote-echo".into(),
        host_id: "test-host".into(),
        kind: ForwardKind::Remote,
        bind_addr: "127.0.0.1".into(),
        bind_port: 0,
        target_host: "127.0.0.1".into(),
        target_port: echo.addr.port(),
        auto_start: false,
    };
    let running = forward::start_forward(&rule, 1, session.handle.clone(), &registry)
        .await
        .expect("启动 Remote 转发失败");
    let remote_port = running.actual_port;
    assert_ne!(remote_port, 0, "应记录远端分配的端口");

    // 经 sshd 的远端端口 → forwarded-tcpip → 客户端 handler → 本地 echo。
    wait_port_listening(remote_port).await;
    let got = echo_roundtrip(remote_port, b"remote-echo-data").await;
    assert_eq!(&got, b"remote-echo-data");

    // 未注册的远端端口：sshd 侧请求转发，客户端 handler 必须拒绝。
    let unmatched_port = {
        let guard = session.handle.lock().await;
        guard.tcpip_forward("127.0.0.1", 0).await.expect("申请未注册远端转发失败")
    };
    assert_ne!(unmatched_port, 0);
    let unmatched_port = u16::try_from(unmatched_port).unwrap();
    wait_port_listening(unmatched_port).await;
    let mut tcp = TcpStream::connect(("127.0.0.1", unmatched_port)).await.unwrap();
    let _ = tcp.write_all(b"should-not-echo").await;
    let mut buf = [0u8; 32];
    let n = tokio::time::timeout(Duration::from_secs(3), tcp.read(&mut buf)).await;
    match n {
        Ok(Ok(0)) => {}
        Ok(Err(_)) => {}
        Ok(Ok(n)) => panic!("未匹配通道不应转发数据，收到 {n} 字节"),
        Err(_) => panic!("未匹配通道拒绝后连接应立即关闭（读取超时）"),
    }
    // 清理手动申请的远端监听（避免 linger）。
    {
        let guard = session.handle.lock().await;
        let _ = guard.cancel_tcpip_forward("127.0.0.1", u32::from(unmatched_port)).await;
    }

    // 停止 remote：取消远端监听并移除注册项。
    running.stop().await;
    assert!(forward::registry_snapshot(&registry).is_empty());
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(TcpStream::connect(("127.0.0.1", remote_port)).await.is_err(), "停止后远端监听应取消");
    session.close().await;
}

#[tokio::test]
async fn local_forward_reports_port_in_use_in_chinese() {
    let sshd = TestSshd::start_pubkey().expect("启动 sshd");
    let session = connect_sshd(&sshd, None).await;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("绑定占用端口");
    let port = listener.local_addr().unwrap().port();
    let registry = Arc::new(StdMutex::new(ForwardRegistry::new()));
    let rule = local_rule("f-busy", port, 9);
    let err = forward::start_forward(&rule, 1, session.handle.clone(), &registry)
        .await
        .expect_err("端口占用应启动失败");
    assert!(err.contains("已被占用") || err.contains("已占用"), "错误应为中文端口占用：{err}");
    drop(listener);
    session.close().await;
}

fn app_rule(id: &str, bind_port: u16, target_port: u16, auto_start: bool) -> PortForwardRule {
    PortForwardRule { auto_start, ..local_rule(id, bind_port, target_port) }
}

fn app_with_rule(rule: PortForwardRule) -> (App, tempfile::TempDir) {
    let mut cfg = AppConfig::default();
    let host = HostConfig::new("test-host", "test", "127.0.0.1");
    cfg.hosts.push(host);
    let mut app = App::new(cfg, None);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("forwards.toml");
    let file = ForwardsFile { rules: vec![rule] };
    file.save(&path).unwrap();
    app.set_forwards(file, Some(path));
    (app, dir)
}

async fn attach_real_session(app: &mut App, sshd: &TestSshd, attempt: u32) -> u64 {
    let session = connect_sshd(sshd, Some(app.forward_registry.clone())).await;
    let host = host_for(sshd);
    let id = app.sessions.iter().find(|r| r.host_id == host.id).map(|r| r.id);
    let id = match id {
        Some(id) => id,
        None => app.create_session_record(host.clone()),
    };
    if attempt > 1 {
        let (w, h) = app.term_size;
        app.record_by_id_mut(id).unwrap().start_new_attempt(w.max(20), h.max(5));
        app.record_by_id_mut(id).unwrap().attempt = attempt;
    }
    assert!(app.on_ssh_ready(id, attempt, Box::new(session)));
    id
}

#[tokio::test]
async fn app_forward_auto_start_close_and_reconnect_restores_rules() {
    let sshd = TestSshd::start_pubkey().expect("启动 sshd");
    let echo = start_echo_server().expect("启动 echo");
    let bind_port = free_port().unwrap();
    let rule = app_rule("f-app", bind_port, echo.addr.port(), true);
    let (mut app, _dir) = app_with_rule(rule);
    let id = attach_real_session(&mut app, &sshd, 1).await;

    // 首次 Connected：自动启动 auto_start 规则。
    app.restart_forwards_after_connect(id).await;
    assert!(app.forward_running.contains_key("f-app"), "auto_start 规则应自动启动");
    assert_eq!(app.forward_runtime_status("f-app"), ForwardStatus::Running);
    assert_eq!(echo_roundtrip(bind_port, b"auto").await, b"auto");

    // 会话关闭/断开：停止关联规则并移除监听。
    app.stop_forwards_for_session(id, true).await;
    assert!(!app.forward_running.contains_key("f-app"));
    assert_eq!(app.forward_runtime_status("f-app"), ForwardStatus::Stopped);
    assert!(app.forward_pending_restart.contains("f-app"));
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(TcpStream::connect(("127.0.0.1", bind_port)).await.is_err());

    // 重连后新会话 Connected：重启规则并绑定到新会话。
    let id2 = attach_real_session(&mut app, &sshd, 2).await;
    assert_eq!(id, id2);
    app.restart_forwards_after_connect(id2).await;
    assert!(app.forward_running.contains_key("f-app"), "重连后应重启之前运行的规则");
    assert_eq!(echo_roundtrip(bind_port, b"reconnected").await, b"reconnected");

    // 模拟端口被占用时的重连重启失败：置错误态并给出中文提示。
    app.stop_forwards_for_session(id, true).await;
    let blocker = std::net::TcpListener::bind(("127.0.0.1", bind_port)).unwrap();
    let id3 = attach_real_session(&mut app, &sshd, 3).await;
    app.restart_forwards_after_connect(id3).await;
    assert!(!app.forward_running.contains_key("f-app"));
    match app.forward_runtime_status("f-app") {
        ForwardStatus::Error(msg) => assert!(msg.contains("占用"), "错误原因：{msg}"),
        other => panic!("应为错误态：{other:?}"),
    }
    let status = app.status.as_ref().map(|s| s.text.clone()).unwrap_or_default();
    assert!(status.contains("端口转发启动失败") && status.contains("占用"), "状态栏：{status}");
    drop(blocker);

    app.stop_all_forwards().await;
    // 清理会话任务/连接。
    app.remove_session_record(id);
}

#[tokio::test]
async fn app_forward_start_requires_connected_host() {
    let (mut app, _dir) = app_with_rule(app_rule("f-none", free_port().unwrap(), 9, false));
    let started = app.start_forward_rule("f-none", None).await;
    assert!(!started);
    assert_eq!(app.forward_runtime_status("f-none"), ForwardStatus::Stopped);
    let status = app.status.as_ref().map(|s| s.text.clone()).unwrap_or_default();
    assert!(status.contains("请先连接主机"), "状态栏：{status}");
}
