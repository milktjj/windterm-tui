//! R14 代理集成测试：本地 mock HTTP CONNECT / SOCKS5 服务器 + 测试 sshd。

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use windterm_tui::config::{AuthKind, HostConfig};
use windterm_tui::proxy::{self, ProxyKind};
use windterm_tui::ssh::{
    self, ConnectOptions, ConnectRequest, CredentialAnswer, CredentialKind, JumpConnect, ProxyConnect, Role,
    SshEvent, SshFailure,
};
use windterm_tui::term::TerminalState;
use zeroize::Zeroizing;

use common::TestSshd;

#[derive(Default)]
struct HttpStats {
    connections: AtomicUsize,
    auth_headers: Mutex<Vec<String>>,
    authorities: Mutex<Vec<String>>,
}

#[derive(Clone, Default)]
struct HttpConfig {
    require_auth: Option<(String, String)>,
    reject_status: Option<u16>,
    huge_header: bool,
    stall: bool,
}

async fn spawn_http_proxy(cfg: HttpConfig) -> (u16, Arc<HttpStats>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let stats = Arc::new(HttpStats::default());
    let stats2 = stats.clone();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else { break };
            let cfg = cfg.clone();
            let stats = stats2.clone();
            tokio::spawn(async move {
                let _ = handle_http(stream, cfg, stats).await;
            });
        }
    });
    (port, stats)
}

async fn handle_http(mut stream: TcpStream, cfg: HttpConfig, stats: Arc<HttpStats>) -> std::io::Result<()> {
    stats.connections.fetch_add(1, Ordering::SeqCst);
    if cfg.stall {
        tokio::time::sleep(Duration::from_secs(30)).await;
        return Ok(());
    }
    let mut buf = Vec::new();
    let mut tmp = [0u8; 1024];
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&tmp[..n]);
        if buf.len() > 64 * 1024 {
            return Ok(());
        }
    };
    let text = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let first_line = text.lines().next().unwrap_or("").to_string();
    let mut auth_header = None;
    for line in text.lines().skip(1) {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("proxy-authorization") {
                auth_header = Some(v.trim().to_string());
            }
        }
    }
    if let Some(h) = &auth_header {
        stats.auth_headers.lock().unwrap().push(h.clone());
    }
    if cfg.huge_header {
        let mut resp = String::from("HTTP/1.1 200 Connection Established\r\n");
        resp.push_str("X-Pad: ");
        resp.push_str(&"a".repeat(17 * 1024));
        resp.push_str("\r\n\r\n");
        stream.write_all(resp.as_bytes()).await?;
        return Ok(());
    }
    if let Some(status) = cfg.reject_status {
        let body = format!("HTTP/1.1 {status} Rejected\r\nContent-Length: 0\r\n\r\n");
        stream.write_all(body.as_bytes()).await?;
        return Ok(());
    }
    if let Some((user, pass)) = &cfg.require_auth {
        let expected =
            format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}")));
        if auth_header.as_deref() != Some(expected.as_str()) {
            stream
                .write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic\r\n\r\n")
                .await?;
            return Ok(());
        }
    }
    // CONNECT host:port HTTP/1.1
    let mut parts = first_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let authority = parts.next().unwrap_or("").to_string();
    if method != "CONNECT" {
        stream.write_all(b"HTTP/1.1 405 Method Not Allowed\r\n\r\n").await?;
        return Ok(());
    }
    stats.authorities.lock().unwrap().push(authority.clone());
    let (host, port) = split_authority(&authority);
    let Ok(mut upstream) = TcpStream::connect((host.as_str(), port)).await else {
        stream.write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n").await?;
        return Ok(());
    };
    stream.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").await?;
    let _ = tokio::io::copy_bidirectional(&mut stream, &mut upstream).await;
    Ok(())
}

fn split_authority(authority: &str) -> (String, u16) {
    if let Some(rest) = authority.strip_prefix('[') {
        if let Some((host, port)) = rest.split_once("]:") {
            return (host.to_string(), port.parse().unwrap_or(1));
        }
    }
    match authority.rsplit_once(':') {
        Some((h, p)) => (h.to_string(), p.parse().unwrap_or(1)),
        None => (authority.to_string(), 80),
    }
}

#[derive(Default)]
struct SocksStats {
    connections: AtomicUsize,
    methods_offered: Mutex<Vec<Vec<u8>>>,
    targets: Mutex<Vec<(u8, String, u16)>>,
    auth_seen: AtomicUsize,
}

#[derive(Clone, Default)]
struct SocksConfig {
    auth: Option<(String, String)>,
    reject_code: Option<u8>,
}

async fn spawn_socks_proxy(cfg: SocksConfig) -> (u16, Arc<SocksStats>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let stats = Arc::new(SocksStats::default());
    let stats2 = stats.clone();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else { break };
            let cfg = cfg.clone();
            let stats = stats2.clone();
            tokio::spawn(async move {
                let _ = handle_socks(stream, cfg, stats).await;
            });
        }
    });
    (port, stats)
}

async fn handle_socks(
    mut stream: TcpStream,
    cfg: SocksConfig,
    stats: Arc<SocksStats>,
) -> std::io::Result<()> {
    stats.connections.fetch_add(1, Ordering::SeqCst);
    let mut head = [0u8; 2];
    stream.read_exact(&mut head).await?;
    let mut methods = vec![0u8; head[1] as usize];
    stream.read_exact(&mut methods).await?;
    stats.methods_offered.lock().unwrap().push(methods.clone());
    let choice = if cfg.auth.is_some() {
        if methods.contains(&0x02) {
            0x02
        } else {
            0xff
        }
    } else if methods.contains(&0x00) {
        0x00
    } else {
        0xff
    };
    stream.write_all(&[0x05, choice]).await?;
    if choice == 0xff {
        return Ok(());
    }
    if choice == 0x02 {
        let mut ver = [0u8; 2];
        stream.read_exact(&mut ver).await?;
        if ver[0] != 0x01 {
            return Ok(());
        }
        let mut user = vec![0u8; ver[1] as usize];
        stream.read_exact(&mut user).await?;
        let mut plen = [0u8; 1];
        stream.read_exact(&mut plen).await?;
        let mut pass = vec![0u8; plen[0] as usize];
        stream.read_exact(&mut pass).await?;
        stats.auth_seen.fetch_add(1, Ordering::SeqCst);
        let (eu, ep) = cfg.auth.as_ref().unwrap();
        let ok = user == eu.as_bytes() && pass == ep.as_bytes();
        stream.write_all(&[0x01, if ok { 0x00 } else { 0x01 }]).await?;
        if !ok {
            return Ok(());
        }
    }
    let mut req = [0u8; 4];
    stream.read_exact(&mut req).await?;
    if req[0] != 0x05 || req[1] != 0x01 {
        return Ok(());
    }
    let (target_host, target_port) = match req[3] {
        0x01 => {
            let mut addr = [0u8; 4];
            stream.read_exact(&mut addr).await?;
            let mut p = [0u8; 2];
            stream.read_exact(&mut p).await?;
            (std::net::Ipv4Addr::from(addr).to_string(), u16::from_be_bytes(p))
        }
        0x04 => {
            let mut addr = [0u8; 16];
            stream.read_exact(&mut addr).await?;
            let mut p = [0u8; 2];
            stream.read_exact(&mut p).await?;
            (std::net::Ipv6Addr::from(addr).to_string(), u16::from_be_bytes(p))
        }
        0x03 => {
            let mut len = [0u8; 1];
            stream.read_exact(&mut len).await?;
            let mut host = vec![0u8; len[0] as usize];
            stream.read_exact(&mut host).await?;
            let mut p = [0u8; 2];
            stream.read_exact(&mut p).await?;
            (String::from_utf8_lossy(&host).to_string(), u16::from_be_bytes(p))
        }
        _ => return Ok(()),
    };
    stats.targets.lock().unwrap().push((req[3], target_host.clone(), target_port));
    if let Some(rep) = cfg.reject_code {
        stream.write_all(&[0x05, rep, 0x00, 0x01, 127, 0, 0, 1, 0, 0]).await?;
        return Ok(());
    }
    let Ok(mut upstream) = TcpStream::connect((target_host.as_str(), target_port)).await else {
        stream.write_all(&[0x05, 0x05, 0x00, 0x01, 127, 0, 0, 1, 0, 0]).await?;
        return Ok(());
    };
    stream.write_all(&[0x05, 0x00, 0x00, 0x01, 127, 0, 0, 1, 0, 0]).await?;
    let _ = tokio::io::copy_bidirectional(&mut stream, &mut upstream).await;
    Ok(())
}

fn host_for(sshd: &TestSshd) -> HostConfig {
    let mut h = HostConfig::new("test-host", "test", sshd.host());
    h.port = sshd.port;
    h.username = sshd.user.clone();
    h.auth = AuthKind::Key;
    h.private_key_path = Some(sshd.client_key.display().to_string());
    h
}

fn proxy_plan(url: String, session_auth: Option<proxy::ProxyAuth>) -> ProxyConnect {
    ProxyConnect { url, auth_ref_configured: false, vault_auth: None, session_auth, auth_error: None }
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
async fn http_proxy_tunnel_connects_sshd_and_runs_command() {
    let sshd = TestSshd::start_pubkey().expect("启动 sshd");
    let (port, stats) = spawn_http_proxy(HttpConfig::default()).await;
    let (tx, mut rx) = mpsc::unbounded_channel::<SshEvent>();
    let opts = ConnectOptions {
        session_id: 1,
        attempt: 1,
        role: Role::Target,
        known_fingerprint: None,
        connect_timeout: Duration::from_secs(5),
        keepalive_interval_secs: 30,
        keepalive_max_misses: 3,
        events: tx,
        cancel: None,
    };
    let req = ConnectRequest {
        host: host_for(&sshd),
        password: None,
        key_passphrase: None,
        jump: None,
        proxy: Some(proxy_plan(format!("http://127.0.0.1:{port}"), None)),
        cols: 80,
        rows: 24,
    };
    let session = ssh::connect_with_options(req, opts).await.expect("HTTP 代理隧道应连接成功");
    assert_eq!(stats.connections.load(Ordering::SeqCst), 1);
    assert_eq!(
        stats.authorities.lock().unwrap().first().map(String::as_str),
        Some(format!("127.0.0.1:{}", sshd.port).as_str())
    );
    session.send(b"echo HTTP_PROXY_OK\n").await.unwrap();
    let mut term = TerminalState::new(80, 24);
    let text = wait_for_output(&mut term, &mut rx, "HTTP_PROXY_OK", Duration::from_secs(10)).await;
    assert!(text.contains("HTTP_PROXY_OK"), "经代理远端输出异常：\n{text}");
    session.close().await;
}

#[tokio::test]
async fn http_proxy_basic_auth_and_407_retry_rules() {
    let sshd = TestSshd::start_pubkey().expect("启动 sshd");
    let (port, stats) = spawn_http_proxy(HttpConfig {
        require_auth: Some(("proxyuser".into(), "proxypass".into())),
        ..Default::default()
    })
    .await;
    let url = format!("http://127.0.0.1:{port}");

    // 1) SessionCreds 里已有正确用户名/密码：自动完成 Basic，不弹窗。
    let auth =
        proxy::ProxyAuth { username: "proxyuser".into(), password: Zeroizing::new("proxypass".into()) };
    let (tx, _rx) = mpsc::unbounded_channel::<SshEvent>();
    let opts = ConnectOptions {
        session_id: 1,
        attempt: 1,
        role: Role::Target,
        known_fingerprint: None,
        connect_timeout: Duration::from_secs(5),
        keepalive_interval_secs: 30,
        keepalive_max_misses: 3,
        events: tx,
        cancel: None,
    };
    let req = ConnectRequest {
        host: host_for(&sshd),
        password: None,
        key_passphrase: None,
        jump: None,
        proxy: Some(proxy_plan(url.clone(), Some(auth))),
        cols: 80,
        rows: 24,
    };
    let session = ssh::connect_with_options(req, opts).await.expect("Basic 认证应成功");
    session.close().await;
    assert!(
        stats.auth_headers.lock().unwrap().iter().any(|h| h.starts_with("Basic ")),
        "应发送 Proxy-Authorization Basic 头"
    );

    // 2) 无凭据 → 407 → 一次 CredentialRequest(role=Proxy) → 正确回答 → 重试成功。
    let (tx, mut rx) = mpsc::unbounded_channel::<SshEvent>();
    let opts = ConnectOptions {
        session_id: 2,
        attempt: 1,
        role: Role::Target,
        known_fingerprint: None,
        connect_timeout: Duration::from_secs(5),
        keepalive_interval_secs: 30,
        keepalive_max_misses: 3,
        events: tx,
        cancel: None,
    };
    let req = ConnectRequest {
        host: host_for(&sshd),
        password: None,
        key_passphrase: None,
        jump: None,
        proxy: Some(proxy_plan(url.clone(), None)),
        cols: 80,
        rows: 24,
    };
    let task = tokio::spawn(async move { ssh::connect_with_options(req, opts).await });
    let mut prompts = 0;
    let session = loop {
        match tokio::time::timeout(Duration::from_secs(10), rx.recv()).await.expect("事件超时") {
            Some(SshEvent::CredentialRequest { role, host_label, kind, reply, .. }) => {
                assert_eq!(role, Role::Proxy);
                assert_eq!(kind, CredentialKind::ProxyPassword);
                assert!(host_label.contains("代理"), "{host_label}");
                prompts += 1;
                let _ = reply.send(Some(CredentialAnswer {
                    username: Some("proxyuser".into()),
                    secret: Zeroizing::new("proxypass".into()),
                }));
            }
            Some(_) => {
                if task.is_finished() {
                    break task.await.unwrap().expect("交互重试后应成功");
                }
            }
            None => break task.await.unwrap().expect("交互重试后应成功"),
        }
    };
    assert_eq!(prompts, 1, "407 应只弹一次交互提示");
    session.close().await;

    // 3) 交互回答错误 → 不再循环弹窗，最终报 SshFailure::Proxy。
    let (tx, mut rx) = mpsc::unbounded_channel::<SshEvent>();
    let opts = ConnectOptions {
        session_id: 3,
        attempt: 1,
        role: Role::Target,
        known_fingerprint: None,
        connect_timeout: Duration::from_secs(5),
        keepalive_interval_secs: 30,
        keepalive_max_misses: 3,
        events: tx,
        cancel: None,
    };
    let req = ConnectRequest {
        host: host_for(&sshd),
        password: None,
        key_passphrase: None,
        jump: None,
        proxy: Some(proxy_plan(url.clone(), None)),
        cols: 80,
        rows: 24,
    };
    let task = tokio::spawn(async move { ssh::connect_with_options(req, opts).await });
    let mut prompts = 0;
    let err = loop {
        match tokio::time::timeout(Duration::from_secs(10), rx.recv()).await.expect("事件超时") {
            Some(SshEvent::CredentialRequest { reply, .. }) => {
                prompts += 1;
                assert_eq!(prompts, 1, "每个 attempt 最多交互重试 1 次");
                let _ = reply.send(Some(CredentialAnswer {
                    username: Some("proxyuser".into()),
                    secret: Zeroizing::new("wrong-pass".into()),
                }));
            }
            Some(_) => {
                if task.is_finished() {
                    break task.await.unwrap().expect_err("错误代理密码应失败");
                }
            }
            None => break task.await.unwrap().expect_err("错误代理密码应失败"),
        }
    };
    assert_eq!(prompts, 1);
    assert!(matches!(err, SshFailure::Proxy(_)), "{err:?}");
    assert!(!err.to_string().contains("wrong-pass"), "错误信息不得包含代理密码");

    // 4) 取消代理认证 → SshFailure::Proxy（不进入无限等待）。
    let (tx, mut rx) = mpsc::unbounded_channel::<SshEvent>();
    let opts = ConnectOptions {
        session_id: 4,
        attempt: 1,
        role: Role::Target,
        known_fingerprint: None,
        connect_timeout: Duration::from_secs(5),
        keepalive_interval_secs: 30,
        keepalive_max_misses: 3,
        events: tx,
        cancel: None,
    };
    let req = ConnectRequest {
        host: host_for(&sshd),
        password: None,
        key_passphrase: None,
        jump: None,
        proxy: Some(proxy_plan(url, None)),
        cols: 80,
        rows: 24,
    };
    let task = tokio::spawn(async move { ssh::connect_with_options(req, opts).await });
    let err = loop {
        match tokio::time::timeout(Duration::from_secs(10), rx.recv()).await.expect("事件超时") {
            Some(SshEvent::CredentialRequest { reply, .. }) => {
                let _ = reply.send(None);
            }
            Some(_) => {
                if task.is_finished() {
                    break task.await.unwrap().expect_err("取消应失败");
                }
            }
            None => break task.await.unwrap().expect_err("取消应失败"),
        }
    };
    assert!(matches!(err, SshFailure::Proxy(_)), "{err:?}");
}

#[tokio::test]
async fn http_proxy_non_200_huge_header_and_timeout() {
    let sshd = TestSshd::start_pubkey().expect("启动 sshd");
    let host = host_for(&sshd);
    let make_req = |port: u16| ConnectRequest {
        host: host.clone(),
        password: None,
        key_passphrase: None,
        jump: None,
        proxy: Some(proxy_plan(format!("http://127.0.0.1:{port}"), None)),
        cols: 80,
        rows: 24,
    };
    let opts = |secs: u64| ConnectOptions {
        session_id: 9,
        attempt: 1,
        role: Role::Target,
        known_fingerprint: None,
        connect_timeout: Duration::from_secs(secs),
        keepalive_interval_secs: 30,
        keepalive_max_misses: 3,
        events: mpsc::unbounded_channel().0,
        cancel: None,
    };

    // 非 200（403）。
    let (port, _) = spawn_http_proxy(HttpConfig { reject_status: Some(403), ..Default::default() }).await;
    let err = ssh::connect_with_options(make_req(port), opts(5)).await.expect_err("403 应失败");
    assert!(matches!(err, SshFailure::Proxy(_)), "{err:?}");
    assert!(err.to_string().contains("403"), "{err}");

    // 超大响应头（>16 KiB）。
    let (port, _) = spawn_http_proxy(HttpConfig { huge_header: true, ..Default::default() }).await;
    let err = ssh::connect_with_options(make_req(port), opts(5)).await.expect_err("超大响应头应失败");
    assert!(matches!(err, SshFailure::Proxy(_)), "{err:?}");
    assert!(err.to_string().contains("16 KiB"), "{err}");

    // 超时：代理接受连接但不回复。
    let (port, _) = spawn_http_proxy(HttpConfig { stall: true, ..Default::default() }).await;
    let start = Instant::now();
    let err = ssh::connect_with_options(make_req(port), opts(1)).await.expect_err("应超时");
    assert!(matches!(err, SshFailure::Timeout { .. }), "{err:?}");
    assert!(start.elapsed() < Duration::from_secs(4), "超时过久：{:?}", start.elapsed());
}

#[tokio::test]
async fn socks5_no_auth_userpass_and_error_codes() {
    let sshd = TestSshd::start_pubkey().expect("启动 sshd");
    let mut host = host_for(&sshd);
    // 1) 无认证：socks5:// 连接 sshd。
    let (port, stats) = spawn_socks_proxy(SocksConfig::default()).await;
    let (tx, mut rx) = mpsc::unbounded_channel::<SshEvent>();
    let opts = ConnectOptions {
        session_id: 1,
        attempt: 1,
        role: Role::Target,
        known_fingerprint: None,
        connect_timeout: Duration::from_secs(5),
        keepalive_interval_secs: 30,
        keepalive_max_misses: 3,
        events: tx,
        cancel: None,
    };
    let req = ConnectRequest {
        host: host.clone(),
        password: None,
        key_passphrase: None,
        jump: None,
        proxy: Some(proxy_plan(format!("socks5://127.0.0.1:{port}"), None)),
        cols: 80,
        rows: 24,
    };
    let session = ssh::connect_with_options(req, opts).await.expect("SOCKS5 无认证应成功");
    assert_eq!(stats.methods_offered.lock().unwrap()[0], vec![0x00]);
    session.send(b"echo SOCKS5_OK\n").await.unwrap();
    let mut term = TerminalState::new(80, 24);
    let text = wait_for_output(&mut term, &mut rx, "SOCKS5_OK", Duration::from_secs(10)).await;
    assert!(text.contains("SOCKS5_OK"), "{text}");
    session.close().await;

    // 2) 用户名/密码认证（socks5h:// 等价）通过 SessionCreds 传入。
    let (port, stats) =
        spawn_socks_proxy(SocksConfig { auth: Some(("su".into(), "sp".into())), reject_code: None }).await;
    let (tx, _rx) = mpsc::unbounded_channel::<SshEvent>();
    let opts = ConnectOptions {
        session_id: 2,
        attempt: 1,
        role: Role::Target,
        known_fingerprint: None,
        connect_timeout: Duration::from_secs(5),
        keepalive_interval_secs: 30,
        keepalive_max_misses: 3,
        events: tx,
        cancel: None,
    };
    let auth = proxy::ProxyAuth { username: "su".into(), password: Zeroizing::new("sp".into()) };
    let req = ConnectRequest {
        host: host.clone(),
        password: None,
        key_passphrase: None,
        jump: None,
        proxy: Some(proxy_plan(format!("socks5h://127.0.0.1:{port}"), Some(auth))),
        cols: 80,
        rows: 24,
    };
    let session = ssh::connect_with_options(req, opts).await.expect("SOCKS5 用户名密码应成功");
    assert!(stats.auth_seen.load(Ordering::SeqCst) >= 1);
    assert_eq!(stats.methods_offered.lock().unwrap()[0], vec![0x00, 0x02]);
    session.close().await;

    // 3) 用户名密码错误且无交互重试空间（auth_ref_configured 模拟命名凭证）→ Proxy 错误。
    let (port, _) =
        spawn_socks_proxy(SocksConfig { auth: Some(("su".into(), "sp".into())), reject_code: None }).await;
    let mut plan = proxy_plan(
        format!("socks5://127.0.0.1:{port}"),
        Some(proxy::ProxyAuth { username: "su".into(), password: Zeroizing::new("bad".into()) }),
    );
    plan.auth_ref_configured = true;
    plan.vault_auth = plan.session_auth.take();
    let opts = ConnectOptions {
        session_id: 3,
        attempt: 1,
        role: Role::Target,
        known_fingerprint: None,
        connect_timeout: Duration::from_secs(5),
        keepalive_interval_secs: 30,
        keepalive_max_misses: 3,
        events: mpsc::unbounded_channel().0,
        cancel: None,
    };
    let req = ConnectRequest {
        host: host.clone(),
        password: None,
        key_passphrase: None,
        jump: None,
        proxy: Some(plan),
        cols: 80,
        rows: 24,
    };
    let err = ssh::connect_with_options(req, opts).await.expect_err("错误 SOCKS5 认证应失败");
    assert!(matches!(err, SshFailure::Proxy(_)), "{err:?}");
    assert!(!err.to_string().contains("bad"), "错误信息不得泄露代理密码");

    // 4) SOCKS5 拒绝码中文错误 + 域名远端解析（ATYP=3）。
    let (port, stats) =
        spawn_socks_proxy(SocksConfig { reject_code: Some(0x05), ..Default::default() }).await;
    host.host = "remote.example".into();
    host.port = 22;
    let opts = ConnectOptions {
        session_id: 4,
        attempt: 1,
        role: Role::Target,
        known_fingerprint: None,
        connect_timeout: Duration::from_secs(5),
        keepalive_interval_secs: 30,
        keepalive_max_misses: 3,
        events: mpsc::unbounded_channel().0,
        cancel: None,
    };
    let req = ConnectRequest {
        host: host.clone(),
        password: None,
        key_passphrase: None,
        jump: None,
        proxy: Some(proxy_plan(format!("socks5://127.0.0.1:{port}"), None)),
        cols: 80,
        rows: 24,
    };
    let err = ssh::connect_with_options(req, opts).await.expect_err("拒绝码应失败");
    assert!(matches!(err, SshFailure::Proxy(_)), "{err:?}");
    assert!(err.to_string().contains("连接被拒绝"), "{err}");
    let targets = stats.targets.lock().unwrap();
    assert_eq!(targets.last().map(|t| (t.0, t.1.as_str(), t.2)), Some((0x03, "remote.example", 22)));
}

#[tokio::test]
async fn proxy_jump_uses_proxy_for_jump_and_ignores_target_proxy() {
    let jump_sshd = TestSshd::start_pubkey().expect("启动跳板 sshd");
    let target_sshd = TestSshd::start_pubkey().expect("启动目标 sshd");
    let (port, stats) = spawn_http_proxy(HttpConfig::default()).await;

    let mut jump_host = host_for(&jump_sshd);
    jump_host.id = "jump".into();
    jump_host.name = "jump".into();
    let mut target_host = host_for(&target_sshd);
    target_host.proxy_jump = Some("jump".into());

    let opts = ConnectOptions {
        session_id: 10,
        attempt: 1,
        role: Role::Target,
        known_fingerprint: None,
        connect_timeout: Duration::from_secs(8),
        keepalive_interval_secs: 30,
        keepalive_max_misses: 3,
        events: mpsc::unbounded_channel().0,
        cancel: None,
    };
    let req = ConnectRequest {
        host: target_host,
        password: None,
        key_passphrase: None,
        jump: Some(JumpConnect {
            host: jump_host,
            password: None,
            key_passphrase: None,
            known_fingerprint: None,
            proxy: Some(proxy_plan(format!("http://127.0.0.1:{port}"), None)),
        }),
        // 目标 proxy 设置在有跳板机时必须被忽略（这里故意给非法 URL）。
        proxy: Some(proxy_plan("http://user:TOPSECRET@bad".into(), None)),
        cols: 80,
        rows: 24,
    };
    let session = tokio::time::timeout(Duration::from_secs(10), ssh::connect_with_options(req, opts))
        .await
        .expect("跳板+代理连接超时")
        .expect("跳板+代理应成功");
    let jump_authority = format!("127.0.0.1:{}", jump_sshd.port);
    assert!(
        stats.authorities.lock().unwrap().iter().any(|a| a == &jump_authority),
        "代理应只用于跳板机地址 {jump_authority}，实际：{:?}",
        stats.authorities.lock().unwrap()
    );
    assert!(
        !stats.authorities.lock().unwrap().iter().any(|a| a.contains(&target_sshd.port.to_string())),
        "目标 proxy 设置应被忽略"
    );
    // 连接仍然可用（send/resize 不报错），然后正常关闭。
    session.send(b"true\n").await.unwrap();
    session.resize(100, 30).await.unwrap();
    session.close().await;
}

#[tokio::test]
async fn proxy_url_userinfo_is_rejected_without_echo_and_app_plan_priority() {
    // 核心层：userinfo URL 报配置错误且不回显敏感原文、不访问网络。
    let sshd = TestSshd::start_pubkey().expect("启动 sshd");
    let opts = ConnectOptions {
        session_id: 1,
        attempt: 1,
        role: Role::Target,
        known_fingerprint: None,
        connect_timeout: Duration::from_secs(2),
        keepalive_interval_secs: 30,
        keepalive_max_misses: 3,
        events: mpsc::unbounded_channel().0,
        cancel: None,
    };
    let req = ConnectRequest {
        host: host_for(&sshd),
        password: None,
        key_passphrase: None,
        jump: None,
        proxy: Some(proxy_plan("http://alice:TOPSECRET@127.0.0.1:9999".into(), None)),
        cols: 80,
        rows: 24,
    };
    let err = ssh::connect_with_options(req, opts).await.expect_err("userinfo 必须被拒绝");
    assert!(matches!(err, SshFailure::Proxy(_)), "{err:?}");
    let msg = err.to_string();
    assert!(!msg.contains("TOPSECRET") && !msg.contains("alice:"), "错误信息不得回显 userinfo：{msg}");
    let plan = proxy_plan("http://alice:TOPSECRET@127.0.0.1:9999".into(), None);
    assert!(!format!("{plan:?}").contains("TOPSECRET"), "Debug 不得泄露代理 URL");

    // proxy 模块解析结果。
    assert!(matches!(proxy::parse_proxy_url("http://u:p@h"), Err(proxy::ProxyError::Config(_))));
    assert_eq!(proxy::parse_proxy_url("socks5://host").unwrap().kind, ProxyKind::Socks5);
}
