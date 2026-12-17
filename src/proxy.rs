//! HTTP / SOCKS5 代理 URL 解析与握手。
//!
//! * 仅允许 `http://host[:port]`（默认 80）、`socks5://host[:port]` / `socks5h://host[:port]`
//!   （默认 1080，两者均把域名交给代理远端解析）；IPv6 使用 `[::1]` 形式。
//! * **任何包含 userinfo（`@`）的 URL 一律拒绝**，错误信息不回显原始 URL。
//! * HTTP CONNECT 响应头上限 16 KiB；407 / SOCKS5 认证需求以结构化
//!   [`ProxyError::AuthRequired`] 返回，由连接核心决定是否交互重试一次。
//! * 代理认证信息仅保存在内存 [`ProxyAuth`]（`Zeroizing<String>`），不进入日志 / 错误正文。

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use zeroize::Zeroizing;

/// 代理协议类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyKind {
    Http,
    Socks5,
}

/// HTTP CONNECT 响应头最大字节数。
pub const MAX_HTTP_CONNECT_HEADER: usize = 16 * 1024;

/// 解析后的代理配置（不含任何认证信息）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyConfig {
    pub kind: ProxyKind,
    pub host: String,
    pub port: u16,
}

impl ProxyConfig {
    /// 用于展示 / 错误信息的 `host:port`（IPv6 加方括号）。
    pub fn display_addr(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }
}

/// 内存代理认证凭据（Debug 脱敏）。
#[derive(Clone)]
pub struct ProxyAuth {
    pub username: String,
    pub password: Zeroizing<String>,
}

impl std::fmt::Debug for ProxyAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProxyAuth").field("username", &self.username).field("password", &"***").finish()
    }
}

/// 代理解析 / 握手错误（中文；不包含 URL userinfo / 密码/认证头）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProxyError {
    /// 代理要求认证（HTTP 407 / SOCKS5 需要用户名密码 / 认证被拒）。
    AuthRequired(String),
    /// 连接或握手失败。
    Failed(String),
    /// 代理 URL 配置错误（不回显敏感原文）。
    Config(String),
}

impl std::fmt::Display for ProxyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProxyError::AuthRequired(msg) | ProxyError::Failed(msg) | ProxyError::Config(msg) => {
                f.write_str(msg)
            }
        }
    }
}

impl std::error::Error for ProxyError {}

/// 解析代理 URL：只允许 scheme + host[:port]，禁止 userinfo / 路径 / 查询串。
pub fn parse_proxy_url(input: &str) -> Result<ProxyConfig, ProxyError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(ProxyError::Config("代理 URL 不能为空".to_string()));
    }
    if trimmed.contains('@') {
        return Err(ProxyError::Config(
            "代理 URL 不能包含用户名或密码（不支持 userinfo；请改用 proxy_auth_ref 引用命名凭证）"
                .to_string(),
        ));
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(ProxyError::Config("代理 URL 不能包含空白或控制字符".to_string()));
    }
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return Err(ProxyError::Config(
            "代理 URL 格式错误：需要 http:// 或 socks5:// / socks5h:// 前缀".to_string(),
        ));
    };
    let (kind, default_port) = match scheme.to_ascii_lowercase().as_str() {
        "http" => (ProxyKind::Http, 80u16),
        "socks5" | "socks5h" => (ProxyKind::Socks5, 1080u16),
        _ => {
            return Err(ProxyError::Config(
                "不支持的代理协议（仅支持 http://、socks5://、socks5h://）".to_string(),
            ))
        }
    };
    if rest.is_empty() {
        return Err(ProxyError::Config("代理 URL 缺少主机名".to_string()));
    }
    if rest.contains('/') || rest.contains('?') || rest.contains('#') {
        return Err(ProxyError::Config(
            "代理 URL 只支持 scheme://host[:port]，不能包含路径/参数/片段".to_string(),
        ));
    }
    let (host, port) = if let Some(after) = rest.strip_prefix('[') {
        let Some(end) = after.find(']') else {
            return Err(ProxyError::Config("代理 URL 的 IPv6 地址缺少右方括号".to_string()));
        };
        let host = &after[..end];
        if host.is_empty() || host.parse::<std::net::Ipv6Addr>().is_err() {
            return Err(ProxyError::Config("代理 URL 的 IPv6 地址无效".to_string()));
        }
        let tail = &after[end + 1..];
        let port = if tail.is_empty() {
            default_port
        } else {
            let Some(p) = tail.strip_prefix(':') else {
                return Err(ProxyError::Config("代理 URL 格式错误".to_string()));
            };
            parse_port(p)?
        };
        (host.to_string(), port)
    } else {
        if rest.matches(':').count() > 1 {
            return Err(ProxyError::Config("代理 URL 的 IPv6 地址需使用 [::1] 形式".to_string()));
        }
        match rest.rsplit_once(':') {
            Some((host, p)) => {
                if host.is_empty() {
                    return Err(ProxyError::Config("代理 URL 缺少主机名".to_string()));
                }
                (host.to_string(), parse_port(p)?)
            }
            None => (rest.to_string(), default_port),
        }
    };
    if host.contains('@') {
        return Err(ProxyError::Config("代理 URL 不能包含用户名或密码".to_string()));
    }
    Ok(ProxyConfig { kind, host, port })
}

fn parse_port(raw: &str) -> Result<u16, ProxyError> {
    match raw.parse::<u16>() {
        Ok(p) if p >= 1 => Ok(p),
        _ => Err(ProxyError::Config("代理端口必须是 1-65535 之间的整数".to_string())),
    }
}

/// 通过代理连接目标主机并完成握手，返回已握手的 `TcpStream`。
///
/// 超时与取消由调用方包裹（`connect_timeout` 仅覆盖网络/握手阶段）。
pub async fn connect_via_proxy(
    proxy: &ProxyConfig,
    target_host: &str,
    target_port: u16,
    auth: Option<&ProxyAuth>,
) -> Result<TcpStream, ProxyError> {
    let stream = TcpStream::connect((proxy.host.as_str(), proxy.port))
        .await
        .map_err(|e| ProxyError::Failed(format!("无法连接代理 {}：{}", proxy.display_addr(), e)))?;
    match proxy.kind {
        ProxyKind::Http => http_connect_handshake(stream, target_host, target_port, auth).await,
        ProxyKind::Socks5 => socks5_handshake(stream, target_host, target_port, auth).await,
    }
}

fn authority(target_host: &str, target_port: u16) -> String {
    if target_host.contains(':') && !target_host.starts_with('[') {
        format!("[{target_host}]:{target_port}")
    } else {
        format!("{target_host}:{target_port}")
    }
}

/// 在已连接的 TCP 流上完成 HTTP CONNECT 握手。
pub async fn http_connect_handshake(
    mut stream: TcpStream,
    target_host: &str,
    target_port: u16,
    auth: Option<&ProxyAuth>,
) -> Result<TcpStream, ProxyError> {
    use base64::Engine;
    let addr = authority(target_host, target_port);
    let mut req = format!("CONNECT {addr} HTTP/1.1\r\nHost: {addr}\r\nProxy-Connection: Keep-Alive\r\n");
    if let Some(auth) = auth {
        let token = base64::engine::general_purpose::STANDARD.encode(format!(
            "{}:{}",
            auth.username,
            auth.password.as_str()
        ));
        req.push_str(&format!("Proxy-Authorization: Basic {token}\r\n"));
    }
    req.push_str("\r\n");
    stream
        .write_all(req.as_bytes())
        .await
        .map_err(|e| ProxyError::Failed(format!("发送 HTTP CONNECT 请求失败：{e}")))?;
    stream.flush().await.map_err(|e| ProxyError::Failed(format!("发送 HTTP CONNECT 请求失败：{e}")))?;

    let mut buf: Vec<u8> = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        if let Some(pos) = find_header_end(&buf) {
            if pos > MAX_HTTP_CONNECT_HEADER {
                return Err(ProxyError::Failed("HTTP 代理 CONNECT 响应头超过 16 KiB".to_string()));
            }
            break pos;
        }
        if buf.len() > MAX_HTTP_CONNECT_HEADER {
            return Err(ProxyError::Failed("HTTP 代理 CONNECT 响应头超过 16 KiB".to_string()));
        }
        let n = stream
            .read(&mut tmp)
            .await
            .map_err(|e| ProxyError::Failed(format!("读取 HTTP CONNECT 响应失败：{e}")))?;
        if n == 0 {
            return Err(ProxyError::Failed("HTTP 代理在响应头完成前关闭连接".to_string()));
        }
        buf.extend_from_slice(&tmp[..n]);
    };
    if header_end > MAX_HTTP_CONNECT_HEADER {
        return Err(ProxyError::Failed("HTTP 代理 CONNECT 响应头超过 16 KiB".to_string()));
    }
    let header_text = String::from_utf8_lossy(&buf[..header_end]);
    let status_line = header_text.lines().next().unwrap_or("");
    let mut parts = status_line.split_whitespace();
    let version = parts.next().unwrap_or("");
    let code = parts.next().unwrap_or("");
    if !version.starts_with("HTTP/") {
        return Err(ProxyError::Failed("HTTP 代理返回了无效的响应".to_string()));
    }
    let code: u16 = match code.parse() {
        Ok(c) => c,
        Err(_) => return Err(ProxyError::Failed("HTTP 代理返回了无效的状态码".to_string())),
    };
    match code {
        200 => Ok(stream),
        407 => Err(ProxyError::AuthRequired("HTTP 代理要求认证（407）".to_string())),
        other => Err(ProxyError::Failed(format!("HTTP 代理 CONNECT 失败（状态码 {other}）"))),
    }
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

/// 在已连接的 TCP 流上完成 SOCKS5（无认证或用户名/密码子协商）握手并发送 CONNECT。
pub async fn socks5_handshake(
    mut stream: TcpStream,
    target_host: &str,
    target_port: u16,
    auth: Option<&ProxyAuth>,
) -> Result<TcpStream, ProxyError> {
    // 1) 方法协商。
    let methods: &[u8] = if auth.is_some() { &[0x00, 0x02] } else { &[0x00] };
    let mut greeting = vec![0x05u8, methods.len() as u8];
    greeting.extend_from_slice(methods);
    stream
        .write_all(&greeting)
        .await
        .map_err(|e| ProxyError::Failed(format!("发送 SOCKS5 握手失败：{e}")))?;
    let mut resp = [0u8; 2];
    read_exact_proxy(&mut stream, &mut resp, "读取 SOCKS5 方法协商响应失败").await?;
    if resp[0] != 0x05 {
        return Err(ProxyError::Failed("SOCKS5 代理响应版本无效".to_string()));
    }
    match resp[1] {
        0x00 => {}
        0x02 => {
            let Some(auth) = auth else {
                return Err(ProxyError::AuthRequired("SOCKS5 代理需要用户名/密码认证".to_string()));
            };
            if auth.username.len() > 255 || auth.password.len() > 255 {
                return Err(ProxyError::Failed("SOCKS5 代理用户名或密码过长".to_string()));
            }
            let mut msg = vec![0x01u8, auth.username.len() as u8];
            msg.extend_from_slice(auth.username.as_bytes());
            msg.push(auth.password.len() as u8);
            msg.extend_from_slice(auth.password.as_bytes());
            stream
                .write_all(&msg)
                .await
                .map_err(|e| ProxyError::Failed(format!("发送 SOCKS5 认证失败：{e}")))?;
            let mut auth_resp = [0u8; 2];
            read_exact_proxy(&mut stream, &mut auth_resp, "读取 SOCKS5 认证响应失败").await?;
            if auth_resp[0] != 0x01 {
                return Err(ProxyError::Failed("SOCKS5 认证响应版本无效".to_string()));
            }
            if auth_resp[1] != 0x00 {
                return Err(ProxyError::AuthRequired(format!(
                    "SOCKS5 代理认证失败（状态 0x{:02x}）",
                    auth_resp[1]
                )));
            }
        }
        0xff => {
            if auth.is_none() {
                return Err(ProxyError::AuthRequired("SOCKS5 代理需要认证".to_string()));
            }
            return Err(ProxyError::AuthRequired("SOCKS5 代理不接受提供的认证方式".to_string()));
        }
        other => return Err(ProxyError::Failed(format!("SOCKS5 代理选择了不支持的认证方式 0x{other:02x}"))),
    }

    // 2) CONNECT 请求（域名远端解析；IP 直接按 IPv4/IPv6 发送）。
    let mut req = vec![0x05u8, 0x01, 0x00];
    if let Ok(ip) = target_host.parse::<std::net::Ipv4Addr>() {
        req.push(0x01);
        req.extend_from_slice(&ip.octets());
    } else if let Ok(ip) = target_host.parse::<std::net::Ipv6Addr>() {
        req.push(0x04);
        req.extend_from_slice(&ip.octets());
    } else {
        if target_host.is_empty() || target_host.len() > 255 {
            return Err(ProxyError::Failed("SOCKS5 目标主机名长度无效".to_string()));
        }
        req.push(0x03);
        req.push(target_host.len() as u8);
        req.extend_from_slice(target_host.as_bytes());
    }
    req.extend_from_slice(&target_port.to_be_bytes());
    stream
        .write_all(&req)
        .await
        .map_err(|e| ProxyError::Failed(format!("发送 SOCKS5 CONNECT 请求失败：{e}")))?;

    // 3) 应答：VER REP RSV ATYP BND.ADDR BND.PORT。
    let mut head = [0u8; 4];
    read_exact_proxy(&mut stream, &mut head, "读取 SOCKS5 CONNECT 响应失败").await?;
    if head[0] != 0x05 {
        return Err(ProxyError::Failed("SOCKS5 CONNECT 响应版本无效".to_string()));
    }
    if head[1] != 0x00 {
        return Err(ProxyError::Failed(format!("SOCKS5 CONNECT 失败：{}", socks5_reply_message(head[1]))));
    }
    match head[3] {
        0x01 => {
            let mut rest = [0u8; 6];
            read_exact_proxy(&mut stream, &mut rest, "读取 SOCKS5 绑定地址失败").await?;
        }
        0x04 => {
            let mut rest = [0u8; 18];
            read_exact_proxy(&mut stream, &mut rest, "读取 SOCKS5 绑定地址失败").await?;
        }
        0x03 => {
            let mut len = [0u8; 1];
            read_exact_proxy(&mut stream, &mut len, "读取 SOCKS5 绑定域名长度失败").await?;
            let mut rest = vec![0u8; len[0] as usize + 2];
            read_exact_proxy(&mut stream, &mut rest, "读取 SOCKS5 绑定域名失败").await?;
        }
        other => return Err(ProxyError::Failed(format!("SOCKS5 响应地址类型无效（0x{other:02x}）"))),
    }
    Ok(stream)
}

async fn read_exact_proxy(stream: &mut TcpStream, buf: &mut [u8], context: &str) -> Result<(), ProxyError> {
    match stream.read_exact(buf).await {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
            Err(ProxyError::Failed(format!("{context}：连接提前关闭")))
        }
        Err(e) => Err(ProxyError::Failed(format!("{context}：{e}"))),
    }
}

fn socks5_reply_message(code: u8) -> &'static str {
    match code {
        0x01 => "通用 SOCKS 服务器故障",
        0x02 => "连接不被规则允许",
        0x03 => "网络不可达",
        0x04 => "主机不可达",
        0x05 => "连接被拒绝",
        0x06 => "TTL 过期",
        0x07 => "不支持的命令",
        0x08 => "不支持的地址类型",
        _ => "未知错误",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_http_socks_and_default_ports() {
        let p = parse_proxy_url("http://127.0.0.1").unwrap();
        assert_eq!(p, ProxyConfig { kind: ProxyKind::Http, host: "127.0.0.1".into(), port: 80 });
        let p = parse_proxy_url("http://proxy.local:8080").unwrap();
        assert_eq!(p.port, 8080);
        let p = parse_proxy_url("socks5://127.0.0.1").unwrap();
        assert_eq!(p, ProxyConfig { kind: ProxyKind::Socks5, host: "127.0.0.1".into(), port: 1080 });
        let p = parse_proxy_url("socks5h://proxy.local:1081").unwrap();
        assert_eq!(p.kind, ProxyKind::Socks5);
        assert_eq!(p.port, 1081);
        let p = parse_proxy_url("http://[::1]:3128").unwrap();
        assert_eq!(p.host, "::1");
        assert_eq!(p.port, 3128);
        assert_eq!(p.display_addr(), "[::1]:3128");
    }

    #[test]
    fn parse_rejects_userinfo_without_echoing_secret() {
        let secret = "http://user:SUPERSECRET@proxy.local:8080";
        let err = parse_proxy_url(secret).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("userinfo") || msg.contains("用户名"), "{msg}");
        assert!(!msg.contains("SUPERSECRET"), "错误信息不得回显敏感原文：{msg}");
        assert!(!msg.contains("user:") && !msg.contains("user@"), "不应回显 userinfo：{msg}");
        // 仅一个 @ 也拒绝。
        let err = parse_proxy_url("http://user@proxy.local").unwrap_err();
        assert!(!err.to_string().contains("proxy.local"));
        let err = parse_proxy_url("socks5://u:p@[::1]:1080").unwrap_err();
        assert!(!err.to_string().contains("u:p"));
    }

    #[test]
    fn parse_rejects_bad_schemes_ports_paths_and_bare_ipv6() {
        for bad in [
            "ftp://host",
            "proxy.local:8080",
            "http://",
            "http://host:0",
            "http://host:70000",
            "http://host:abc",
            "http://host/path",
            "http://host?x=1",
            "http://::1",
            "http://[::1",
            "http://[]",
            "",
        ] {
            let err = parse_proxy_url(bad).unwrap_err();
            assert!(matches!(err, ProxyError::Config(_)), "{bad:?} -> {err:?}");
        }
    }

    #[test]
    fn proxy_auth_debug_masks_password() {
        let auth = ProxyAuth { username: "u".into(), password: Zeroizing::new("PW-SECRET".into()) };
        let dbg = format!("{auth:?}");
        assert!(!dbg.contains("PW-SECRET"), "{dbg}");
        assert!(dbg.contains("***"));
    }
}
