//! 端口转发（R4）：规则配置、russh 转发引擎、Dynamic SOCKS5 无认证服务端与 Remote 注册表。
//!
//! 本模块不依赖任何 UI 类型，可被后续 CLI（R9）复用：
//! * [`ForwardsFile`]：`forwards.toml` 的读写与校验（0600 原子保存）；
//! * [`ForwardRegistry`]：`session_id + bind_addr/bind_port → target` 注册表，
//!   供 `ClientHandler::server_channel_open_forwarded_tcpip` 查找；
//! * [`start_forward`] / [`RunningForward::stop`]：Local / Dynamic / Remote 三种转发；
//! * 纯函数 [`SocksState`]：SOCKS5 无认证握手编解码状态机。

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

use crate::session::SessionId;
use crate::ssh::ClientHandler;

/// 会话的 russh 客户端句柄（转发引擎输入）。
pub type SshHandle = Arc<tokio::sync::Mutex<russh::client::Handle<ClientHandler>>>;

/// 转发类型。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForwardKind {
    /// 本地端口转发 `-L`。
    #[default]
    Local,
    /// 远程端口转发 `-R`。
    Remote,
    /// 动态 SOCKS5 端口转发 `-D`（仅无认证）。
    Dynamic,
}

impl ForwardKind {
    /// 中文显示名。
    pub fn label(self) -> &'static str {
        match self {
            ForwardKind::Local => "本地",
            ForwardKind::Remote => "远端",
            ForwardKind::Dynamic => "动态 SOCKS5",
        }
    }

    /// 配置中的值。
    pub fn as_str(self) -> &'static str {
        match self {
            ForwardKind::Local => "local",
            ForwardKind::Remote => "remote",
            ForwardKind::Dynamic => "dynamic",
        }
    }

    /// 循环切换到下一个类型（编辑表单使用）。
    pub fn next(self) -> Self {
        match self {
            ForwardKind::Local => ForwardKind::Remote,
            ForwardKind::Remote => ForwardKind::Dynamic,
            ForwardKind::Dynamic => ForwardKind::Local,
        }
    }
}

/// 单条端口转发规则（对应 `forwards.toml` 的 `[[rules]]`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PortForwardRule {
    pub id: String,
    pub name: String,
    pub host_id: String,
    pub kind: ForwardKind,
    pub bind_addr: String,
    pub bind_port: u16,
    pub target_host: String,
    pub target_port: u16,
    pub auto_start: bool,
}

impl Default for PortForwardRule {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            host_id: String::new(),
            kind: ForwardKind::Local,
            bind_addr: "127.0.0.1".to_string(),
            bind_port: 0,
            target_host: String::new(),
            target_port: 0,
            auto_start: false,
        }
    }
}

impl PortForwardRule {
    /// 用于列表展示的名称（名称为空时退回 id）。
    pub fn display_name(&self) -> String {
        if self.name.trim().is_empty() {
            self.id.clone()
        } else {
            self.name.clone()
        }
    }

    /// 绑定地址显示：`bind_addr:bind_port`。
    pub fn bind_display(&self) -> String {
        if self.bind_addr.contains(':') && !self.bind_addr.starts_with('[') {
            format!("[{}]:{}", self.bind_addr, self.bind_port)
        } else {
            format!("{}:{}", self.bind_addr, self.bind_port)
        }
    }

    /// 目标地址显示。
    pub fn target_display(&self) -> String {
        match self.kind {
            ForwardKind::Dynamic => "SOCKS5".to_string(),
            _ => format!("{}:{}", self.target_host, self.target_port),
        }
    }
}

/// `forwards.toml` 的顶层结构。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ForwardsFile {
    pub rules: Vec<PortForwardRule>,
}

impl ForwardsFile {
    /// 从文件读取；文件不存在时返回空规则。
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let text =
            std::fs::read_to_string(path).with_context(|| format!("读取转发规则失败: {}", path.display()))?;
        let file: ForwardsFile =
            toml::from_str(&text).with_context(|| format!("解析转发规则失败: {}", path.display()))?;
        Ok(file)
    }

    /// 原子写入 TOML 文件（权限 0600）。
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("创建配置目录失败: {}", parent.display()))?;
        }
        let text = toml::to_string_pretty(self).context("序列化转发规则失败")?;
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, text).with_context(|| format!("写入临时转发规则失败: {}", tmp.display()))?;
        crate::config::set_secure_permissions(&tmp)?;
        std::fs::rename(&tmp, path).with_context(|| format!("保存转发规则失败: {}", path.display()))?;
        Ok(())
    }

    /// 校验单条规则（不含唯一性）。
    pub fn validate_rule(rule: &PortForwardRule, host_ids: &[String]) -> Result<(), String> {
        if rule.id.trim().is_empty() {
            return Err("规则 id 不能为空".to_string());
        }
        if rule.host_id.trim().is_empty() {
            return Err("请选择主机".to_string());
        }
        if !host_ids.iter().any(|h| h == &rule.host_id) {
            return Err(format!("主机不存在：{}", rule.host_id));
        }
        if rule.bind_addr.trim().is_empty() {
            return Err("绑定地址不能为空".to_string());
        }
        if rule.bind_port == 0 {
            return Err("绑定端口必须在 1-65535 之间".to_string());
        }
        if rule.kind != ForwardKind::Dynamic {
            if rule.target_host.trim().is_empty() {
                return Err("目标地址不能为空".to_string());
            }
            if rule.target_port == 0 {
                return Err("目标端口必须在 1-65535 之间".to_string());
            }
        }
        Ok(())
    }

    /// 校验全部规则（id 唯一 + 单条校验）。
    pub fn validate_all(&self, host_ids: &[String]) -> Result<(), String> {
        let mut seen = std::collections::HashSet::new();
        for rule in &self.rules {
            if !rule.id.trim().is_empty() && !seen.insert(rule.id.clone()) {
                return Err(format!("规则 id 重复：{}", rule.id));
            }
            Self::validate_rule(rule, host_ids)?;
        }
        Ok(())
    }

    /// 按 id 查找规则。
    pub fn rule(&self, id: &str) -> Option<&PortForwardRule> {
        self.rules.iter().find(|r| r.id == id)
    }

    /// 按 id 查找规则（可变）。
    pub fn rule_mut(&mut self, id: &str) -> Option<&mut PortForwardRule> {
        self.rules.iter_mut().find(|r| r.id == id)
    }

    /// 生成唯一的规则 id（`f-N`）。
    pub fn generate_id(&self) -> String {
        let mut n = 1u64;
        loop {
            let candidate = format!("f-{n}");
            if !self.rules.iter().any(|r| r.id == candidate) {
                return candidate;
            }
            n += 1;
        }
    }
}

// ---- Remote 转发注册表 -----------------------------------------------------

/// 远程转发目标。
#[derive(Debug, Clone)]
pub struct ForwardTarget {
    pub host: String,
    pub port: u16,
    pub stats: Option<Arc<ForwardStats>>,
}

/// 连接转发回调与运行时共享的错误统计（限流记录日志，避免刷屏）。
#[derive(Debug, Default)]
pub struct ForwardStats {
    errors: AtomicU64,
    last_error: StdMutex<Option<String>>,
    last_logged: StdMutex<Option<Instant>>,
    connections: AtomicU64,
}

impl ForwardStats {
    pub fn record_error(&self, message: impl Into<String>) {
        self.errors.fetch_add(1, Ordering::SeqCst);
        let message = message.into();
        *self.last_error.lock().unwrap() = Some(message.clone());
        let mut last = self.last_logged.lock().unwrap();
        let now = Instant::now();
        let should_log = last.is_none_or(|t| now.duration_since(t) >= Duration::from_secs(1));
        if should_log {
            *last = Some(now);
            log::warn!("端口转发错误：{message}");
        }
    }

    pub fn record_connection(&self) {
        self.connections.fetch_add(1, Ordering::SeqCst);
    }

    pub fn error_count(&self) -> u64 {
        self.errors.load(Ordering::SeqCst)
    }

    pub fn connection_count(&self) -> u64 {
        self.connections.load(Ordering::SeqCst)
    }

    pub fn last_error(&self) -> Option<String> {
        self.last_error.lock().unwrap().clone()
    }
}

struct RegistryEntry {
    rule_id: String,
    session_id: SessionId,
    bind_addr: String,
    bind_port: u16,
    target: ForwardTarget,
}

/// 远程转发注册表：按 `session_id + 监听地址/端口` 查找转发目标。
#[derive(Default)]
pub struct ForwardRegistry {
    entries: Vec<RegistryEntry>,
}

impl std::fmt::Debug for ForwardRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ForwardRegistry").field("entries", &self.entries.len()).finish()
    }
}

impl ForwardRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// 注册一条远程转发目标；同 rule_id 会替换旧项。
    #[allow(clippy::too_many_arguments)]
    pub fn register(
        &mut self,
        rule_id: &str,
        session_id: SessionId,
        bind_addr: &str,
        bind_port: u16,
        target_host: &str,
        target_port: u16,
        stats: Option<Arc<ForwardStats>>,
    ) {
        self.entries.retain(|e| e.rule_id != rule_id);
        self.entries.push(RegistryEntry {
            rule_id: rule_id.to_string(),
            session_id,
            bind_addr: bind_addr.to_string(),
            bind_port,
            target: ForwardTarget { host: target_host.to_string(), port: target_port, stats },
        });
    }

    /// 移除某规则注册项。
    pub fn unregister_rule(&mut self, rule_id: &str) {
        self.entries.retain(|e| e.rule_id != rule_id);
    }

    /// 移除某会话的全部注册项。
    pub fn unregister_session(&mut self, session_id: SessionId) {
        self.entries.retain(|e| e.session_id != session_id);
    }

    /// 查找匹配目标（返回 clone，调用方应立即释放锁）。
    pub fn lookup(
        &self,
        session_id: SessionId,
        connected_address: &str,
        connected_port: u32,
    ) -> Option<ForwardTarget> {
        self.entries
            .iter()
            .find(|e| {
                e.session_id == session_id
                    && u32::from(e.bind_port) == connected_port
                    && addr_matches(&e.bind_addr, connected_address)
            })
            .map(|e| e.target.clone())
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

fn is_wildcard_addr(addr: &str) -> bool {
    let a = addr.trim();
    a.is_empty() || a == "0.0.0.0" || a == "::" || a == "[::]"
}

/// 地址匹配：空串 / `0.0.0.0` / `::` 视为通配，其余精确字符串比较（`127.0.0.1` 与 `localhost` 不互认）。
pub fn addr_matches(bind_addr: &str, connected_address: &str) -> bool {
    if is_wildcard_addr(bind_addr) || is_wildcard_addr(connected_address) {
        return true;
    }
    bind_addr.trim() == connected_address.trim()
}

// ---- SOCKS5 无认证服务端（纯编解码 / 状态机） -----------------------------

/// SOCKS5 版本号。
pub const SOCKS5_VERSION: u8 = 0x05;
/// 无认证方法。
pub const SOCKS5_METHOD_NO_AUTH: u8 = 0x00;
/// 无可接受方法。
pub const SOCKS5_METHOD_NO_ACCEPTABLE: u8 = 0xFF;

/// SOCKS5 应答码。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SocksReply {
    Succeeded,
    GeneralFailure,
    NotAllowed,
    NetworkUnreachable,
    HostUnreachable,
    ConnectionRefused,
    TtlExpired,
    CommandNotSupported,
    AddressTypeNotSupported,
}

impl SocksReply {
    pub fn code(self) -> u8 {
        match self {
            SocksReply::Succeeded => 0x00,
            SocksReply::GeneralFailure => 0x01,
            SocksReply::NotAllowed => 0x02,
            SocksReply::NetworkUnreachable => 0x03,
            SocksReply::HostUnreachable => 0x04,
            SocksReply::ConnectionRefused => 0x05,
            SocksReply::TtlExpired => 0x06,
            SocksReply::CommandNotSupported => 0x07,
            SocksReply::AddressTypeNotSupported => 0x08,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            SocksReply::Succeeded => "成功",
            SocksReply::GeneralFailure => "一般失败",
            SocksReply::NotAllowed => "规则禁止",
            SocksReply::NetworkUnreachable => "网络不可达",
            SocksReply::HostUnreachable => "主机不可达",
            SocksReply::ConnectionRefused => "连接被拒绝",
            SocksReply::TtlExpired => "TTL 过期",
            SocksReply::CommandNotSupported => "不支持的命令",
            SocksReply::AddressTypeNotSupported => "不支持的地址类型",
        }
    }
}

/// 编码 SOCKS5 请求响应（成功/失败）。
pub fn encode_socks_reply(reply: SocksReply) -> Vec<u8> {
    vec![SOCKS5_VERSION, reply.code(), 0x00, 0x01, 0, 0, 0, 0, 0, 0]
}

/// 编码方法选择响应。
pub fn encode_method_selection(method: u8) -> [u8; 2] {
    [SOCKS5_VERSION, method]
}

/// SOCKS5 请求命令。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SocksCommand {
    Connect,
    Bind,
    UdpAssociate,
    Unknown(u8),
}

impl SocksCommand {
    pub fn from_u8(v: u8) -> Self {
        match v {
            0x01 => SocksCommand::Connect,
            0x02 => SocksCommand::Bind,
            0x03 => SocksCommand::UdpAssociate,
            other => SocksCommand::Unknown(other),
        }
    }
}

/// 解析后的 SOCKS5 CONNECT 请求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SocksRequest {
    pub command: SocksCommand,
    pub host: String,
    pub port: u16,
    /// 地址类型（0x01 IPv4 / 0x03 域名 / 0x04 IPv6）。
    pub atyp: u8,
}

/// 解析 greeting（版本 + 方法列表）。
pub fn parse_greeting(data: &[u8]) -> Result<Option<(u8, Vec<u8>)>, SocksError> {
    if data.is_empty() {
        return Ok(None);
    }
    if data[0] != SOCKS5_VERSION {
        return Err(SocksError::UnsupportedVersion(data[0]));
    }
    if data.len() < 2 {
        return Ok(None);
    }
    let n = data[1] as usize;
    if data.len() < 2 + n {
        return Ok(None);
    }
    Ok(Some((SOCKS5_VERSION, data[2..2 + n].to_vec())))
}

/// 从 greeting 方法列表中选择无认证方法；不包含 0x00 返回 `None`。
pub fn select_socks_method(methods: &[u8]) -> Option<u8> {
    methods.contains(&SOCKS5_METHOD_NO_AUTH).then_some(SOCKS5_METHOD_NO_AUTH)
}

/// 解析 SOCKS5 请求；返回 `(request, consumed_bytes)`，数据不足返回 `Ok(None)`。
pub fn parse_socks_request(data: &[u8]) -> Result<Option<(SocksRequest, usize)>, SocksError> {
    if data.is_empty() {
        return Ok(None);
    }
    if data[0] != SOCKS5_VERSION {
        return Err(SocksError::UnsupportedVersion(data[0]));
    }
    if data.len() < 4 {
        return Ok(None);
    }
    let command = SocksCommand::from_u8(data[1]);
    let atyp = data[3];
    let (host, addr_end) = match atyp {
        0x01 => {
            if data.len() < 4 + 4 {
                return Ok(None);
            }
            let ip = std::net::Ipv4Addr::new(data[4], data[5], data[6], data[7]);
            (ip.to_string(), 8)
        }
        0x03 => {
            if data.len() < 5 {
                return Ok(None);
            }
            let len = data[4] as usize;
            let end = 5 + len;
            if data.len() < end + 2 {
                return Ok(None);
            }
            let host = std::str::from_utf8(&data[5..end]).map_err(|_| SocksError::InvalidDomain)?.to_string();
            if host.is_empty() {
                return Err(SocksError::InvalidDomain);
            }
            (host, end)
        }
        0x04 => {
            if data.len() < 4 + 16 {
                return Ok(None);
            }
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&data[4..20]);
            (std::net::Ipv6Addr::from(octets).to_string(), 20)
        }
        other => return Err(SocksError::UnsupportedAddressType(other)),
    };
    if data.len() < addr_end + 2 {
        return Ok(None);
    }
    let port = u16::from_be_bytes([data[addr_end], data[addr_end + 1]]);
    Ok(Some((SocksRequest { command, host, port, atyp }, addr_end + 2)))
}

/// SOCKS5 编解码错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SocksError {
    UnsupportedVersion(u8),
    InvalidDomain,
    UnsupportedAddressType(u8),
}

impl std::fmt::Display for SocksError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SocksError::UnsupportedVersion(v) => write!(f, "不支持的 SOCKS 版本：{v}"),
            SocksError::InvalidDomain => f.write_str("无效的 SOCKS 域名"),
            SocksError::UnsupportedAddressType(t) => write!(f, "不支持的 SOCKS 地址类型：0x{t:02x}"),
        }
    }
}

impl std::error::Error for SocksError {}

/// 状态机 feed 的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SocksEvent {
    /// 数据不足，等待更多字节。
    None,
    /// 需要向客户端发送这些字节；`close_after` 为 true 表示发送后关闭连接。
    Reply { bytes: Vec<u8>, close_after: bool },
    /// 收到 CONNECT 请求，转发到 `host:port`。
    Connect { host: String, port: u16 },
    /// 状态机已终止（连接应关闭）。
    Closed,
}

/// SOCKS5 服务端握手状态机（仅无认证）。
#[derive(Debug, Default)]
pub struct SocksState {
    buf: Vec<u8>,
    stage: Stage,
    closed: bool,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Stage {
    #[default]
    Greeting,
    Request,
    Done,
}

impl SocksState {
    pub fn new() -> Self {
        Self::default()
    }

    /// 输入新数据并推进状态机；一次最多返回一个事件，剩余数据会留在缓冲区。
    pub fn feed(&mut self, data: &[u8]) -> SocksEvent {
        if self.closed {
            return SocksEvent::Closed;
        }
        self.buf.extend_from_slice(data);
        self.poll()
    }

    /// 继续处理缓冲区中的剩余数据（发送应答后调用）。
    pub fn poll(&mut self) -> SocksEvent {
        if self.closed {
            return SocksEvent::Closed;
        }
        match self.stage {
            Stage::Greeting => match parse_greeting(&self.buf) {
                Ok(None) => SocksEvent::None,
                Ok(Some((_ver, methods))) => {
                    let consumed = 2 + methods.len();
                    self.buf.drain(..consumed);
                    match select_socks_method(&methods) {
                        Some(method) => {
                            self.stage = Stage::Request;
                            SocksEvent::Reply {
                                bytes: encode_method_selection(method).to_vec(),
                                close_after: false,
                            }
                        }
                        None => {
                            self.closed = true;
                            SocksEvent::Reply {
                                bytes: encode_method_selection(SOCKS5_METHOD_NO_ACCEPTABLE).to_vec(),
                                close_after: true,
                            }
                        }
                    }
                }
                Err(_) => {
                    self.closed = true;
                    SocksEvent::Closed
                }
            },
            Stage::Request => match parse_socks_request(&self.buf) {
                Ok(None) => SocksEvent::None,
                Ok(Some((req, consumed))) => {
                    self.buf.drain(..consumed);
                    self.stage = Stage::Done;
                    match req.command {
                        SocksCommand::Connect => {
                            if req.port == 0 {
                                self.closed = true;
                                SocksEvent::Reply {
                                    bytes: encode_socks_reply(SocksReply::GeneralFailure),
                                    close_after: true,
                                }
                            } else {
                                SocksEvent::Connect { host: req.host, port: req.port }
                            }
                        }
                        SocksCommand::Bind | SocksCommand::UdpAssociate | SocksCommand::Unknown(_) => {
                            self.closed = true;
                            SocksEvent::Reply {
                                bytes: encode_socks_reply(SocksReply::CommandNotSupported),
                                close_after: true,
                            }
                        }
                    }
                }
                Err(SocksError::UnsupportedAddressType(_)) => {
                    self.closed = true;
                    SocksEvent::Reply {
                        bytes: encode_socks_reply(SocksReply::AddressTypeNotSupported),
                        close_after: true,
                    }
                }
                Err(_) => {
                    self.closed = true;
                    SocksEvent::Reply {
                        bytes: encode_socks_reply(SocksReply::GeneralFailure),
                        close_after: true,
                    }
                }
            },
            Stage::Done => SocksEvent::Closed,
        }
    }

    /// 是否已经终结（不应继续读取）。
    pub fn is_closed(&self) -> bool {
        self.closed
    }
}

/// 把 direct-tcpip 打开失败映射为 SOCKS5 应答码。
pub fn socks_reply_for_error(err: &russh::Error) -> SocksReply {
    match err {
        russh::Error::ChannelOpenFailure(failure) => match failure {
            russh::ChannelOpenFailure::AdministrativelyProhibited => SocksReply::NotAllowed,
            russh::ChannelOpenFailure::ConnectFailed => SocksReply::ConnectionRefused,
            russh::ChannelOpenFailure::UnknownChannelType => SocksReply::CommandNotSupported,
            russh::ChannelOpenFailure::ResourceShortage => SocksReply::GeneralFailure,
            russh::ChannelOpenFailure::Other { .. } => SocksReply::GeneralFailure,
        },
        russh::Error::IO(io) => match io.kind() {
            std::io::ErrorKind::ConnectionRefused => SocksReply::ConnectionRefused,
            std::io::ErrorKind::TimedOut => SocksReply::HostUnreachable,
            std::io::ErrorKind::NetworkUnreachable => SocksReply::NetworkUnreachable,
            _ => SocksReply::GeneralFailure,
        },
        _ => SocksReply::GeneralFailure,
    }
}

// ---- 转发引擎 --------------------------------------------------------------

/// 运行中的一条端口转发。
pub struct RunningForward {
    pub rule_id: String,
    pub session_id: SessionId,
    pub kind: ForwardKind,
    pub bind_addr: String,
    pub actual_port: u16,
    pub stats: Arc<ForwardStats>,
    handle: SshHandle,
    registry: Arc<StdMutex<ForwardRegistry>>,
    cancel: watch::Sender<bool>,
    accept_task: tokio::task::JoinHandle<()>,
}

impl std::fmt::Debug for RunningForward {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunningForward")
            .field("rule_id", &self.rule_id)
            .field("session_id", &self.session_id)
            .field("kind", &self.kind)
            .field("bind_addr", &self.bind_addr)
            .field("actual_port", &self.actual_port)
            .finish()
    }
}

impl RunningForward {
    /// 停止转发：本地监听取消并 abort accept 任务；远端移除注册表并 best-effort 取消远端监听。
    pub async fn stop(self) {
        let _ = self.cancel.send(true);
        self.accept_task.abort();
        let _ = self.accept_task.await;
        match self.kind {
            ForwardKind::Remote => {
                {
                    let mut reg = self.registry.lock().unwrap();
                    reg.unregister_rule(&self.rule_id);
                }
                let port = u32::from(self.actual_port);
                let guard = self.handle.lock().await;
                if let Err(e) = guard.cancel_tcpip_forward(self.bind_addr.clone(), port).await {
                    log::debug!("取消远端端口转发失败（best-effort）：{e}");
                }
            }
            ForwardKind::Local | ForwardKind::Dynamic => {}
        }
    }
}

/// 启动一条端口转发（Local / Dynamic / Remote）。
pub async fn start_forward(
    rule: &PortForwardRule,
    session_id: SessionId,
    handle: SshHandle,
    registry: &Arc<StdMutex<ForwardRegistry>>,
) -> Result<RunningForward, String> {
    if rule.bind_port == 0 && rule.kind != ForwardKind::Remote {
        return Err("绑定端口必须在 1-65535 之间".to_string());
    }
    match rule.kind {
        ForwardKind::Local => start_local(rule, session_id, handle, registry.clone()).await,
        ForwardKind::Dynamic => start_dynamic(rule, session_id, handle, registry.clone()).await,
        ForwardKind::Remote => start_remote(rule, session_id, handle, registry.clone()).await,
    }
}

async fn start_local(
    rule: &PortForwardRule,
    session_id: SessionId,
    handle: SshHandle,
    registry: Arc<StdMutex<ForwardRegistry>>,
) -> Result<RunningForward, String> {
    let listener = bind_listener(&rule.bind_addr, rule.bind_port).await?;
    let stats = Arc::new(ForwardStats::default());
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let target_host = rule.target_host.clone();
    let target_port = rule.target_port;
    let st = stats.clone();
    let task_handle = handle.clone();
    let task = tokio::spawn(async move {
        accept_local_loop(listener, task_handle, target_host, target_port, cancel_rx, st).await;
    });
    Ok(RunningForward {
        rule_id: rule.id.clone(),
        session_id,
        kind: rule.kind,
        bind_addr: rule.bind_addr.clone(),
        actual_port: rule.bind_port,
        stats,
        handle,
        registry,
        cancel: cancel_tx,
        accept_task: task,
    })
}

async fn start_dynamic(
    rule: &PortForwardRule,
    session_id: SessionId,
    handle: SshHandle,
    registry: Arc<StdMutex<ForwardRegistry>>,
) -> Result<RunningForward, String> {
    let listener = bind_listener(&rule.bind_addr, rule.bind_port).await?;
    let stats = Arc::new(ForwardStats::default());
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let st = stats.clone();
    let task_handle = handle.clone();
    let task = tokio::spawn(async move {
        accept_dynamic_loop(listener, task_handle, cancel_rx, st).await;
    });
    Ok(RunningForward {
        rule_id: rule.id.clone(),
        session_id,
        kind: rule.kind,
        bind_addr: rule.bind_addr.clone(),
        actual_port: rule.bind_port,
        stats,
        handle,
        registry,
        cancel: cancel_tx,
        accept_task: task,
    })
}

async fn start_remote(
    rule: &PortForwardRule,
    session_id: SessionId,
    handle: SshHandle,
    registry: Arc<StdMutex<ForwardRegistry>>,
) -> Result<RunningForward, String> {
    let requested = u32::from(rule.bind_port);
    let returned = {
        let guard = handle.lock().await;
        guard.tcpip_forward(rule.bind_addr.clone(), requested).await
    }
    .map_err(|e| remote_forward_error(&rule.bind_addr, rule.bind_port, &e))?;
    let actual_port = if rule.bind_port == 0 {
        if returned == 0 {
            return Err("远端未返回分配的转发端口".to_string());
        }
        u16::try_from(returned).map_err(|_| format!("远端返回的端口无效：{returned}"))?
    } else {
        rule.bind_port
    };
    let stats = Arc::new(ForwardStats::default());
    {
        let mut reg = registry.lock().unwrap();
        reg.register(
            &rule.id,
            session_id,
            &rule.bind_addr,
            actual_port,
            &rule.target_host,
            rule.target_port,
            Some(stats.clone()),
        );
    }
    let (cancel_tx, cancel_rx) = watch::channel(false);
    // Remote 不需要 accept 任务；保留一个等待取消的空任务，保证 stop 语义统一。
    let task = tokio::spawn(async move {
        let mut rx = cancel_rx;
        let _ = rx.changed().await;
    });
    Ok(RunningForward {
        rule_id: rule.id.clone(),
        session_id,
        kind: rule.kind,
        bind_addr: rule.bind_addr.clone(),
        actual_port,
        stats,
        handle,
        registry,
        cancel: cancel_tx,
        accept_task: task,
    })
}

fn remote_forward_error(addr: &str, port: u16, err: &russh::Error) -> String {
    match err {
        russh::Error::RequestDenied => format!("远端拒绝端口转发 {addr}:{port}"),
        russh::Error::ChannelOpenFailure(_) => format!("远端拒绝端口转发 {addr}:{port}：{err}"),
        other => format!("启动远端端口转发失败：{other}"),
    }
}

async fn bind_listener(addr: &str, port: u16) -> Result<TcpListener, String> {
    match TcpListener::bind((addr, port)).await {
        Ok(listener) => Ok(listener),
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            Err(format!("端口 {port} 已被占用（{addr}:{port}）"))
        }
        Err(e) => Err(format!("绑定 {addr}:{port} 失败：{e}")),
    }
}

async fn accept_local_loop(
    listener: TcpListener,
    handle: SshHandle,
    target_host: String,
    target_port: u16,
    mut cancel: watch::Receiver<bool>,
    stats: Arc<ForwardStats>,
) {
    loop {
        tokio::select! {
            biased;
            _ = cancel.changed() => break,
            res = listener.accept() => match res {
                Ok((tcp, _peer)) => {
                    stats.record_connection();
                    let handle = handle.clone();
                    let stats = stats.clone();
                    let target_host = target_host.clone();
                    let mut conn_cancel = cancel.clone();
                    tokio::spawn(async move {
                        tokio::select! {
                            biased;
                            _ = conn_cancel.changed() => {}
                            res = bridge_local_connection(tcp, handle, target_host, target_port, &stats) => {
                                if let Err(e) = res {
                                    stats.record_error(e);
                                }
                            }
                        }
                    });
                }
                Err(e) => {
                    stats.record_error(format!("接受本地连接失败：{e}"));
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        }
    }
}

async fn bridge_local_connection(
    mut tcp: TcpStream,
    handle: SshHandle,
    target_host: String,
    target_port: u16,
    stats: &Arc<ForwardStats>,
) -> Result<(), String> {
    let channel = {
        let guard = handle.lock().await;
        guard.channel_open_direct_tcpip(target_host.clone(), u32::from(target_port), "127.0.0.1", 0).await
    }
    .map_err(|e| {
        let msg = format!("打开到 {target_host}:{target_port} 的转发通道失败：{e}");
        stats.record_error(msg.clone());
        msg
    })?;
    let mut stream = channel.into_stream();
    tokio::io::copy_bidirectional(&mut tcp, &mut stream).await.map_err(|e| format!("转发数据失败：{e}"))?;
    Ok(())
}

async fn accept_dynamic_loop(
    listener: TcpListener,
    handle: SshHandle,
    mut cancel: watch::Receiver<bool>,
    stats: Arc<ForwardStats>,
) {
    loop {
        tokio::select! {
            biased;
            _ = cancel.changed() => break,
            res = listener.accept() => match res {
                Ok((tcp, _peer)) => {
                    stats.record_connection();
                    let handle = handle.clone();
                    let stats = stats.clone();
                    let mut conn_cancel = cancel.clone();
                    tokio::spawn(async move {
                        tokio::select! {
                            biased;
                            _ = conn_cancel.changed() => {}
                            res = handle_socks_connection(tcp, handle, &stats) => {
                                if let Err(e) = res {
                                    stats.record_error(format!("SOCKS5 连接失败：{e}"));
                                }
                            }
                        }
                    });
                }
                Err(e) => {
                    stats.record_error(format!("接受动态转发连接失败：{e}"));
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        }
    }
}

async fn handle_socks_connection(
    mut tcp: TcpStream,
    handle: SshHandle,
    stats: &Arc<ForwardStats>,
) -> Result<(), String> {
    let mut state = SocksState::new();
    let mut buf = [0u8; 512];
    let mut event = state.poll();
    let (host, port) = loop {
        match event {
            SocksEvent::None => {}
            SocksEvent::Reply { bytes, close_after } => {
                tcp.write_all(&bytes).await.map_err(|e| format!("发送 SOCKS 应答失败：{e}"))?;
                let _ = tcp.flush().await;
                if close_after {
                    return Ok(());
                }
                event = state.poll();
                continue;
            }
            SocksEvent::Connect { host, port } => break (host, port),
            SocksEvent::Closed => return Ok(()),
        }
        let n = tcp.read(&mut buf).await.map_err(|e| format!("读取 SOCKS 请求失败：{e}"))?;
        if n == 0 {
            return Ok(());
        }
        event = state.feed(&buf[..n]);
    };

    let channel = {
        let guard = handle.lock().await;
        guard.channel_open_direct_tcpip(host.clone(), u32::from(port), "127.0.0.1", 0).await
    };
    match channel {
        Ok(channel) => {
            tcp.write_all(&encode_socks_reply(SocksReply::Succeeded))
                .await
                .map_err(|e| format!("发送 SOCKS 应答失败：{e}"))?;
            let mut stream = channel.into_stream();
            tokio::io::copy_bidirectional(&mut tcp, &mut stream)
                .await
                .map_err(|e| format!("SOCKS 转发数据失败：{e}"))?;
            Ok(())
        }
        Err(e) => {
            let reply = socks_reply_for_error(&e);
            stats.record_error(format!("SOCKS5 连接 {host}:{port} 失败（{}）：{e}", reply.label()));
            let _ = tcp.write_all(&encode_socks_reply(reply)).await;
            let _ = tcp.flush().await;
            Ok(())
        }
    }
}

/// 从注册表移除某会话的全部远程转发项（会话关闭/重连时由协调者调用）。
pub fn unregister_session(registry: &Arc<StdMutex<ForwardRegistry>>, session_id: SessionId) {
    registry.lock().unwrap().unregister_session(session_id);
}

/// 列出注册表快照（测试/调试用）。
pub fn registry_snapshot(
    registry: &Arc<StdMutex<ForwardRegistry>>,
) -> Vec<(SessionId, String, u16, String, u16)> {
    let reg = registry.lock().unwrap();
    reg.entries
        .iter()
        .map(|e| (e.session_id, e.bind_addr.clone(), e.bind_port, e.target.host.clone(), e.target.port))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(id: &str, kind: ForwardKind) -> PortForwardRule {
        PortForwardRule {
            id: id.into(),
            name: "test".into(),
            host_id: "h1".into(),
            kind,
            bind_addr: "127.0.0.1".into(),
            bind_port: 8080,
            target_host: "10.0.0.5".into(),
            target_port: 80,
            auto_start: false,
        }
    }

    #[test]
    fn forwards_file_roundtrip_and_0600() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("forwards.toml");
        // 缺文件 → 空规则
        assert!(ForwardsFile::load(&path).unwrap().rules.is_empty());
        let file = ForwardsFile {
            rules: vec![
                rule("f-1", ForwardKind::Local),
                PortForwardRule {
                    id: "f-2".into(),
                    kind: ForwardKind::Dynamic,
                    target_host: String::new(),
                    ..rule("f-2", ForwardKind::Dynamic)
                },
            ],
        };
        file.save(&path).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let loaded = ForwardsFile::load(&path).unwrap();
        assert_eq!(loaded.rules.len(), 2);
        assert_eq!(loaded.rules[0].kind, ForwardKind::Local);
        assert_eq!(loaded.rules[1].kind, ForwardKind::Dynamic);
        // 无临时文件残留
        assert!(!path.with_extension("toml.tmp").exists());
    }

    #[test]
    fn rule_validation_rejects_bad_fields() {
        let hosts = vec!["h1".to_string()];
        let mut r = rule("f-1", ForwardKind::Local);
        assert!(ForwardsFile::validate_rule(&r, &hosts).is_ok());
        r.id = String::new();
        assert!(ForwardsFile::validate_rule(&r, &hosts).unwrap_err().contains("id"));
        let mut r = rule("f-1", ForwardKind::Local);
        r.host_id = "missing".into();
        assert!(ForwardsFile::validate_rule(&r, &hosts).unwrap_err().contains("主机不存在"));
        let mut r = rule("f-1", ForwardKind::Local);
        r.bind_port = 0;
        assert!(ForwardsFile::validate_rule(&r, &hosts).unwrap_err().contains("绑定端口"));
        let mut r = rule("f-1", ForwardKind::Remote);
        r.bind_addr = " ".into();
        assert!(ForwardsFile::validate_rule(&r, &hosts).unwrap_err().contains("绑定地址"));
        let mut r = rule("f-1", ForwardKind::Local);
        r.target_host = String::new();
        assert!(ForwardsFile::validate_rule(&r, &hosts).unwrap_err().contains("目标地址"));
        let mut r = rule("f-1", ForwardKind::Local);
        r.target_port = 0;
        assert!(ForwardsFile::validate_rule(&r, &hosts).unwrap_err().contains("目标端口"));
        // Dynamic 不需要 target
        let mut r = rule("f-1", ForwardKind::Dynamic);
        r.target_host = String::new();
        r.target_port = 0;
        assert!(ForwardsFile::validate_rule(&r, &hosts).is_ok());
        // id 唯一
        let file =
            ForwardsFile { rules: vec![rule("dup", ForwardKind::Local), rule("dup", ForwardKind::Remote)] };
        assert!(file.validate_all(&hosts).unwrap_err().contains("重复"));
    }

    #[test]
    fn rule_display_and_id_generation() {
        let mut file = ForwardsFile { rules: vec![rule("f-1", ForwardKind::Local)] };
        assert_eq!(file.generate_id(), "f-2");
        file.rules[0].name.clear();
        assert_eq!(file.rules[0].display_name(), "f-1");
        assert_eq!(file.rules[0].bind_display(), "127.0.0.1:8080");
        assert_eq!(file.rules[0].target_display(), "10.0.0.5:80");
        let dyn_rule = rule("f-3", ForwardKind::Dynamic);
        assert_eq!(dyn_rule.target_display(), "SOCKS5");
    }

    #[test]
    fn registry_matches_session_port_and_address() {
        let mut reg = ForwardRegistry::new();
        reg.register("f-1", 1, "127.0.0.1", 8080, "target.local", 80, None);
        reg.register("f-2", 2, "127.0.0.1", 8081, "other", 81, None);
        reg.register("f-3", 1, "0.0.0.0", 9000, "wild", 90, None);
        let t = reg.lookup(1, "127.0.0.1", 8080).unwrap();
        assert_eq!((t.host.as_str(), t.port), ("target.local", 80));
        assert!(reg.lookup(2, "127.0.0.1", 8080).is_none(), "session 必须匹配");
        assert!(reg.lookup(1, "127.0.0.1", 8081).is_none(), "端口必须匹配");
        assert!(reg.lookup(1, "localhost", 8080).is_none(), "127.0.0.1 与 localhost 不互认");
        assert!(reg.lookup(1, "127.0.0.1", 9000).is_some(), "通配绑定地址匹配任意地址");
        reg.register("f-4", 1, "127.0.0.1", 8082, "x", 2, None);
        assert!(reg.lookup(1, "", 8082).is_some(), "通配 connected_address 匹配");
        assert!(reg.lookup(1, "0.0.0.0", 8082).is_some());
        assert!(reg.lookup(1, "::", 8082).is_some());
        assert!(addr_matches("127.0.0.1", "127.0.0.1"));
        assert!(!addr_matches("127.0.0.1", "localhost"));
        reg.unregister_rule("f-1");
        assert!(reg.lookup(1, "127.0.0.1", 8080).is_none());
        reg.unregister_session(1);
        assert!(reg.lookup(1, "", 8082).is_none());
        assert!(reg.lookup(2, "127.0.0.1", 8081).is_some());
    }

    #[test]
    fn socks5_greeting_accepts_no_auth_and_rejects_others() {
        // 分段输入：先版本，再方法数和方法
        let mut st = SocksState::new();
        assert_eq!(st.feed(&[0x05]), SocksEvent::None);
        assert_eq!(st.feed(&[0x02, 0x02]), SocksEvent::None);
        assert_eq!(st.feed(&[0x00]), SocksEvent::Reply { bytes: vec![0x05, 0x00], close_after: false });
        assert!(!st.is_closed());
        // 不含 0x00 → 0xFF 并关闭
        let mut st = SocksState::new();
        let ev = st.feed(&[0x05, 0x01, 0x02]);
        assert_eq!(ev, SocksEvent::Reply { bytes: vec![0x05, 0xFF], close_after: true });
        assert!(st.is_closed());
        assert_eq!(st.feed(&[1, 2, 3]), SocksEvent::Closed);
        // 错误版本关闭
        let mut st = SocksState::new();
        assert_eq!(st.feed(&[0x04, 0x01, 0x00]), SocksEvent::Closed);
        assert!(st.is_closed());
    }

    fn connect_request(atyp: u8, addr: &[u8], port: u16) -> Vec<u8> {
        let mut out = vec![0x05, 0x01, 0x00, atyp];
        out.extend_from_slice(addr);
        out.extend_from_slice(&port.to_be_bytes());
        out
    }

    fn socks_connect_state() -> SocksState {
        let mut st = SocksState::new();
        assert_eq!(
            st.feed(&[0x05, 0x01, 0x00]),
            SocksEvent::Reply { bytes: vec![0x05, 0x00], close_after: false }
        );
        st
    }

    #[test]
    fn socks5_connect_ipv4_domain_ipv6() {
        let mut st = socks_connect_state();
        assert_eq!(
            st.feed(&connect_request(0x01, &[127, 0, 0, 1], 8080)),
            SocksEvent::Connect { host: "127.0.0.1".into(), port: 8080 }
        );

        let mut st = socks_connect_state();
        let mut domain = vec![11u8];
        domain.extend_from_slice(b"example.com");
        assert_eq!(
            st.feed(&connect_request(0x03, &domain, 443)),
            SocksEvent::Connect { host: "example.com".into(), port: 443 }
        );

        let mut st = socks_connect_state();
        let mut ipv6 = vec![0u8; 16];
        ipv6[15] = 1;
        let ev = st.feed(&connect_request(0x04, &ipv6, 22));
        assert_eq!(ev, SocksEvent::Connect { host: "::1".into(), port: 22 });

        // 请求分片到达
        let req = connect_request(0x01, &[10, 1, 2, 3], 80);
        let mut st = socks_connect_state();
        assert_eq!(st.feed(&req[..3]), SocksEvent::None);
        assert_eq!(st.feed(&req[3..6]), SocksEvent::None);
        assert_eq!(st.feed(&req[6..]), SocksEvent::Connect { host: "10.1.2.3".into(), port: 80 });
    }

    #[test]
    fn socks5_rejects_bind_udp_and_unknown_atyp() {
        for cmd in [0x02u8, 0x03, 0x09] {
            let req = [0x05, cmd, 0x00, 0x01, 127, 0, 0, 1, 0, 80];
            let mut st = socks_connect_state();
            let ev = st.feed(&req);
            match ev {
                SocksEvent::Reply { bytes, close_after } => {
                    assert_eq!(bytes, encode_socks_reply(SocksReply::CommandNotSupported), "cmd={cmd}");
                    assert_eq!(bytes[1], 0x07);
                    assert!(close_after);
                }
                other => panic!("期望 0x07 应答：{other:?}"),
            }
            assert!(st.is_closed());
        }
        // 不支持的 atyp 0x05
        let req = [0x05, 0x01, 0x00, 0x05, 1, 2, 3, 4, 0, 80];
        let mut st = socks_connect_state();
        match st.feed(&req) {
            SocksEvent::Reply { bytes, close_after } => {
                assert_eq!(bytes, encode_socks_reply(SocksReply::AddressTypeNotSupported));
                assert_eq!(bytes[1], 0x08);
                assert!(close_after);
            }
            other => panic!("期望 0x08 应答：{other:?}"),
        }
    }

    #[test]
    fn socks5_reply_codes_and_errors() {
        assert_eq!(encode_socks_reply(SocksReply::Succeeded)[..2], [0x05, 0x00]);
        assert_eq!(encode_socks_reply(SocksReply::ConnectionRefused)[1], 0x05);
        assert_eq!(encode_socks_reply(SocksReply::GeneralFailure)[1], 0x01);
        assert_eq!(SocksReply::NotAllowed.code(), 0x02);
        assert_eq!(SocksReply::NetworkUnreachable.code(), 0x03);
        assert_eq!(SocksReply::HostUnreachable.code(), 0x04);
        assert_eq!(SocksReply::TtlExpired.code(), 0x06);
        assert_eq!(
            socks_reply_for_error(&russh::Error::ChannelOpenFailure(
                russh::ChannelOpenFailure::ConnectFailed
            )),
            SocksReply::ConnectionRefused
        );
        assert_eq!(
            socks_reply_for_error(&russh::Error::ChannelOpenFailure(
                russh::ChannelOpenFailure::AdministrativelyProhibited
            )),
            SocksReply::NotAllowed
        );
        assert_eq!(socks_reply_for_error(&russh::Error::RequestDenied), SocksReply::GeneralFailure);
        // 纯函数边界
        assert_eq!(parse_greeting(&[0x05, 0x01, 0x00]).unwrap(), Some((5, vec![0x00])));
        assert_eq!(parse_greeting(&[0x05, 0x02, 0x00]).unwrap(), None);
        assert_eq!(select_socks_method(&[0x02, 0x00]), Some(0));
        assert_eq!(select_socks_method(&[0x01, 0x02]), None);
        assert!(parse_socks_request(&[0x05, 0x01, 0x00, 0x03, 2, b'a']).unwrap().is_none());
        assert_eq!(
            parse_socks_request(&[0x05, 0x01, 0x00, 0x03, 1, b'a', 0, 22]).unwrap().unwrap().0.port,
            22
        );
    }

    #[test]
    fn stats_record_errors_and_rate_limit_last_error() {
        let stats = ForwardStats::default();
        stats.record_connection();
        stats.record_error("boom");
        stats.record_error("boom2");
        assert_eq!(stats.error_count(), 2);
        assert_eq!(stats.connection_count(), 1);
        assert_eq!(stats.last_error().as_deref(), Some("boom2"));
    }
}
