//! SSH 连接、认证与主机密钥管理。
//!
//! 使用 `russh` 实现客户端：
//! * 认证方式：公钥（可选口令）、密码；
//! * 主机密钥：**TOFU**（首次连接记录指纹，之后不一致则拒绝并告警）；
//! * 连接核心与终端状态解耦：本模块只返回传输层对象 [`SshSession`]，
//!   远端输出通过结构化 [`SshEvent`] 送到 UI 线程，由会话记录持有的终端解析；
//! * 握手阶段的底层流包在 [`GuardedStream`] 中，可被超时/取消唤醒并关闭。

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use anyhow::Result;
use russh::client::Msg;
use russh::client::{self, DisconnectReason, Handle};
use russh::keys::{load_secret_key, HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use russh::Channel;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot, Mutex};
use zeroize::Zeroizing;

use crate::config::{AuthKind, HostConfig};
use crate::forward::ForwardRegistry;
use crate::proxy::{self, ProxyAuth, ProxyError};
use crate::session::SessionId;

/// 连接跳/角色。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// 目标主机。
    Target,
    /// 跳板机（R1）。
    Jump,
    /// 代理认证（R14）。
    Proxy,
}

impl std::fmt::Display for Role {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Role::Target => "目标主机",
            Role::Jump => "跳板机",
            Role::Proxy => "代理",
        })
    }
}

/// 主机密钥被接受的方式（用于 [`SshEvent::HostKeyAccepted`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostKeyAcceptVerdict {
    /// 首次连接，TOFU 接受。
    Accepted,
    /// 与已记录指纹一致。
    Matched,
}

/// SSH 失败原因（Display 为中文且不包含任何秘密）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SshFailure {
    /// 某阶段超时。
    Timeout { phase: String },
    /// TCP 连接失败。
    Connect(String),
    /// 代理握手失败（R14）。
    Proxy(String),
    /// 主机密钥与已知记录不一致。
    HostKeyMismatch {
        role: Role,
        host: String,
        port: u16,
        expected: String,
        actual: String,
        /// 跳板机的展示名称（跳板 mismatch 提示用）。
        name: Option<String>,
    },
    /// 认证失败。
    Auth(String),
    /// 保活超时。
    KeepaliveTimeout,
    /// 空闲超时。
    InactivityTimeout,
    /// 连接被对端或本地关闭。
    ConnectionClosed,
    /// 连接被取消。
    Cancelled,
    /// 其它错误。
    Other(String),
}

/// 去掉控制字符并限制长度，避免错误文本污染界面或泄露超长敏感内容。
fn sanitize_detail(text: &str) -> String {
    let mut out = String::new();
    let mut last_space = false;
    for c in text.chars() {
        if c.is_control() || c == '\u{1b}' {
            if !last_space && !out.is_empty() {
                out.push(' ');
                last_space = true;
            }
            continue;
        }
        out.push(c);
        last_space = c == ' ';
        if out.chars().count() >= 200 {
            out.push('…');
            break;
        }
    }
    out.trim().to_string()
}

impl std::fmt::Display for SshFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SshFailure::Timeout { phase } if phase.trim().is_empty() => f.write_str("连接超时"),
            SshFailure::Timeout { phase } => write!(f, "连接超时（{}）", sanitize_detail(phase)),
            SshFailure::Connect(msg) => write!(f, "连接失败：{}", sanitize_detail(msg)),
            SshFailure::Proxy(msg) => write!(f, "代理错误：{}", sanitize_detail(msg)),
            SshFailure::HostKeyMismatch { role, host, port, expected, actual, name } => {
                let label = match name.as_deref().filter(|n| !n.trim().is_empty()) {
                    Some(n) => format!("{role} {n}（{host}:{port}）"),
                    None => format!("{role} {host}:{port}"),
                };
                write!(f, "主机密钥校验失败：{label} 指纹不一致（期望 {expected}，实际 {actual}）")
            }
            SshFailure::Auth(msg) => write!(f, "认证失败：{}", sanitize_detail(msg)),
            SshFailure::KeepaliveTimeout => f.write_str("保活超时"),
            SshFailure::InactivityTimeout => f.write_str("空闲超时"),
            SshFailure::ConnectionClosed => f.write_str("连接已关闭"),
            SshFailure::Cancelled => f.write_str("已取消"),
            SshFailure::Other(msg) => write!(f, "{}", sanitize_detail(msg)),
        }
    }
}

impl SshFailure {
    /// 是否属于可自动重连的失败：认证 / 主机密钥 / 代理（配置或认证）/ 取消 / 配置类错误不重试。
    pub fn is_auto_reconnectable(&self) -> bool {
        match self {
            SshFailure::Auth(_)
            | SshFailure::HostKeyMismatch { .. }
            | SshFailure::Proxy(_)
            | SshFailure::Cancelled => false,
            SshFailure::Other(msg) if msg.contains("配置") || msg.contains("跳板机") => false,
            _ => true,
        }
    }
}

impl std::error::Error for SshFailure {}

/// SSH 事件（从后台任务发回 UI 线程）。所有事件都携带 `session_id` + `attempt`。
#[derive(Debug)]
pub enum SshEvent {
    /// 每一跳认证成功、进入就绪阶段时产生。
    HostKeyAccepted {
        session_id: SessionId,
        attempt: u32,
        role: Role,
        host: String,
        port: u16,
        fingerprint: String,
        verdict: HostKeyAcceptVerdict,
    },
    /// 连接任务完成，返回已建立的传输层会话。
    Ready { session_id: SessionId, attempt: u32, session: Box<SshSession> },
    /// 远端输出。
    Output { session_id: SessionId, attempt: u32, data: Vec<u8> },
    /// 连接流程请求凭据（等待期间不设硬超时，由取消中止）。
    CredentialRequest {
        request_id: u64,
        session_id: SessionId,
        attempt: u32,
        role: Role,
        host_label: String,
        kind: CredentialKind,
        username_hint: Option<String>,
        reply: oneshot::Sender<Option<CredentialAnswer>>,
    },
    /// 每次尝试恰好一次的终态事件。
    Disconnected { session_id: SessionId, attempt: u32, reason: SshFailure },
}

/// 认证拒绝分类（用于失败恢复；不包含任何秘密）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthRejectKind {
    Password,
    KeyPassphrase,
    PublicKey,
}

impl AuthRejectKind {
    pub fn label(self) -> &'static str {
        match self {
            AuthRejectKind::Password => "密码",
            AuthRejectKind::KeyPassphrase => "私钥口令",
            AuthRejectKind::PublicKey => "公钥",
        }
    }

    /// 公钥被拒时不提供“纯重输口令”，只能更换凭证或检查私钥路径。
    pub fn can_reenter_secret(self) -> bool {
        !matches!(self, AuthRejectKind::PublicKey)
    }

    pub fn prefix(self) -> &'static str {
        match self {
            AuthRejectKind::Password => "密码被拒",
            AuthRejectKind::KeyPassphrase => "私钥口令被拒",
            AuthRejectKind::PublicKey => "公钥被拒",
        }
    }
}

impl SshFailure {
    /// 把认证拒绝消息归类为密码/口令/公钥被拒（非认证失败返回 None）。
    pub fn auth_reject_kind(&self) -> Option<AuthRejectKind> {
        let SshFailure::Auth(msg) = self else { return None };
        if msg.contains("私钥口令被拒") || msg.contains("口令被拒") || msg.contains("passphrase") {
            Some(AuthRejectKind::KeyPassphrase)
        } else if msg.contains("公钥被拒") || msg.contains("密钥被") || msg.contains("私钥认证失败")
        {
            Some(AuthRejectKind::PublicKey)
        } else if msg.contains("密码被拒") || msg.contains("密码被") {
            Some(AuthRejectKind::Password)
        } else {
            None
        }
    }

    /// 从认证拒绝消息识别是目标主机还是跳板机（消息由连接核心按角色生成）。
    pub fn auth_reject_role(&self) -> Option<Role> {
        let SshFailure::Auth(msg) = self else { return None };
        if msg.starts_with("跳板机") {
            Some(Role::Jump)
        } else if msg.starts_with("目标主机") {
            Some(Role::Target)
        } else {
            None
        }
    }
}

/// 凭据请求类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialKind {
    /// 登录密码。
    Password,
    /// 私钥口令。
    KeyPassphrase,
    /// 代理密码（R14）。
    ProxyPassword,
}

impl CredentialKind {
    /// 中文提示名。
    pub fn label(self) -> &'static str {
        match self {
            CredentialKind::Password => "密码",
            CredentialKind::KeyPassphrase => "私钥口令",
            CredentialKind::ProxyPassword => "代理密码",
        }
    }
}

/// 用户在凭据选择弹窗里的答复。
#[derive(Clone, Default, PartialEq, Eq)]
pub struct CredentialAnswer {
    /// 命名凭证/代理提供的用户名（可选）。
    pub username: Option<String>,
    /// 密码或私钥口令（`Zeroizing`，Debug 不输出明文）。
    pub secret: Zeroizing<String>,
}

impl std::fmt::Debug for CredentialAnswer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CredentialAnswer").field("username", &self.username).field("secret", &"***").finish()
    }
}

/// 凭据请求队列中的条目（App 侧持有）。
pub struct CredentialRequest {
    pub request_id: u64,
    pub session_id: SessionId,
    pub attempt: u32,
    pub role: Role,
    pub host_label: String,
    pub kind: CredentialKind,
    pub username_hint: Option<String>,
    pub reply: oneshot::Sender<Option<CredentialAnswer>>,
}

impl std::fmt::Debug for CredentialRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CredentialRequest")
            .field("request_id", &self.request_id)
            .field("session_id", &self.session_id)
            .field("attempt", &self.attempt)
            .field("role", &self.role)
            .field("host_label", &self.host_label)
            .field("kind", &self.kind)
            .field("username_hint", &self.username_hint)
            .finish()
    }
}

impl CredentialRequest {
    /// 把答复（`Option<CredentialAnswer>`）送回连接任务。
    pub fn answer(self, answer: Option<CredentialAnswer>) {
        let _ = self.reply.send(answer);
    }
}

static NEXT_REQUEST_ID: AtomicU64 = AtomicU64::new(1);

/// 生成单调递增的凭据请求 id。
pub fn next_credential_request_id() -> u64 {
    NEXT_REQUEST_ID.fetch_add(1, Ordering::Relaxed)
}

/// SSH 错误（非连接类操作的简化别名，保持内部调用点清晰）。
pub type SshError = SshFailure;

/// 主机密钥校验结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostKeyVerdict {
    /// 首次连接，已记录指纹。
    Accepted { fingerprint: String },
    /// 与已知指纹一致。
    Matched { fingerprint: String },
    /// 与已知指纹不一致。
    Mismatch { expected: String, actual: String },
}

/// 主机密钥共享状态。
#[derive(Debug, Default)]
pub struct HostKeyState {
    /// 已知指纹（首次连接时为 `None`）。
    pub expected: Option<String>,
    /// 服务端出示的指纹。
    pub presented: Option<String>,
    /// 校验结论。
    pub verdict: Option<HostKeyVerdict>,
}

impl HostKeyState {
    /// 服务端出示的指纹（若已收到）。
    pub fn presented_fingerprint(&self) -> Option<&str> {
        self.presented.as_deref()
    }
}

/// 计算主机密钥指纹（SHA256）。
pub fn fingerprint(key: &PublicKeyOrCertificate) -> String {
    match key {
        PublicKeyOrCertificate::PublicKey { key, .. } => key.fingerprint(HashAlg::Sha256).to_string(),
        PublicKeyOrCertificate::Certificate(cert) => {
            cert.public_key().fingerprint(HashAlg::Sha256).to_string()
        }
    }
}

/// 每次尝试的终态去重器：保证每个 attempt 恰好发送一次 `Disconnected`。
#[derive(Clone)]
pub struct AttemptTerminator {
    session_id: SessionId,
    attempt: u32,
    events: mpsc::UnboundedSender<SshEvent>,
    fired: Arc<AtomicBool>,
}

impl std::fmt::Debug for AttemptTerminator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AttemptTerminator")
            .field("session_id", &self.session_id)
            .field("attempt", &self.attempt)
            .field("fired", &self.is_fired())
            .finish()
    }
}

impl AttemptTerminator {
    pub fn new(session_id: SessionId, attempt: u32, events: mpsc::UnboundedSender<SshEvent>) -> Self {
        Self { session_id, attempt, events, fired: Arc::new(AtomicBool::new(false)) }
    }

    pub fn is_fired(&self) -> bool {
        self.fired.load(Ordering::SeqCst)
    }

    /// 发送终态事件；若已经发送过则返回 false。
    pub fn fire(&self, reason: SshFailure) -> bool {
        if self.fired.swap(true, Ordering::SeqCst) {
            return false;
        }
        let _ = self.events.send(SshEvent::Disconnected {
            session_id: self.session_id,
            attempt: self.attempt,
            reason,
        });
        true
    }
}

/// SSH 客户端事件处理器。
#[allow(dead_code)] // session_id/attempt 供后续转发注册表（R4/R1）使用
pub struct ClientHandler {
    shared: Arc<StdMutex<HostKeyState>>,
    /// 远程端口转发注册表（目标连接共享主注册表；跳板/独立连接使用空注册表）。
    forward_registry: Arc<StdMutex<ForwardRegistry>>,
    session_id: SessionId,
    attempt: u32,
    role: Role,
    host: String,
    port: u16,
    terminator: AttemptTerminator,
    /// 仅在 SSH 握手完成（kex 成功）后才允许通过 `disconnected` 发送终态事件，
    /// 这样握手失败时由连接核心统一分类（尤其是 HostKeyMismatch / Timeout）。
    armed: Arc<AtomicBool>,
}

impl ClientHandler {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        shared: Arc<StdMutex<HostKeyState>>,
        forward_registry: Arc<StdMutex<ForwardRegistry>>,
        session_id: SessionId,
        attempt: u32,
        role: Role,
        host: String,
        port: u16,
        terminator: AttemptTerminator,
        armed: Arc<AtomicBool>,
    ) -> Self {
        Self { shared, forward_registry, session_id, attempt, role, host, port, terminator, armed }
    }

    fn classify_disconnect(&self, reason: &DisconnectReason<russh::Error>) -> SshFailure {
        {
            let state = self.shared.lock().unwrap();
            if let Some(HostKeyVerdict::Mismatch { expected, actual }) = state.verdict.as_ref() {
                return SshFailure::HostKeyMismatch {
                    role: self.role,
                    host: self.host.clone(),
                    port: self.port,
                    expected: expected.clone(),
                    actual: actual.clone(),
                    name: if self.role == Role::Jump { Some(self.host.clone()) } else { None },
                };
            }
        }
        match reason {
            DisconnectReason::ReceivedDisconnect(_) => SshFailure::ConnectionClosed,
            DisconnectReason::Error(e) => map_russh_error(e),
        }
    }
}

fn mismatch_name(role: Role, host: &HostConfig) -> Option<String> {
    if role == Role::Jump {
        Some(host.display_name())
    } else {
        None
    }
}

fn map_russh_error(e: &russh::Error) -> SshFailure {
    match e {
        russh::Error::KeepaliveTimeout => SshFailure::KeepaliveTimeout,
        russh::Error::InactivityTimeout => SshFailure::InactivityTimeout,
        russh::Error::ConnectionTimeout => SshFailure::Timeout { phase: "SSH 连接".into() },
        russh::Error::Disconnect | russh::Error::HUP => SshFailure::ConnectionClosed,
        russh::Error::IO(io) => match io.kind() {
            std::io::ErrorKind::UnexpectedEof
            | std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::ConnectionAborted
            | std::io::ErrorKind::BrokenPipe
            | std::io::ErrorKind::NotConnected => SshFailure::ConnectionClosed,
            std::io::ErrorKind::TimedOut => SshFailure::Timeout { phase: "SSH 连接".into() },
            _ => SshFailure::Other(format!("连接错误：{}", sanitize_detail(&io.to_string()))),
        },
        other => SshFailure::Other(sanitize_detail(&other.to_string())),
    }
}

impl client::Handler for ClientHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let fp = fingerprint(server_public_key);
        let mut state = self.shared.lock().unwrap();
        state.presented = Some(fp.clone());
        let verdict = match state.expected.as_ref() {
            Some(expected) if *expected == fp => HostKeyVerdict::Matched { fingerprint: fp },
            Some(expected) => HostKeyVerdict::Mismatch { expected: expected.clone(), actual: fp },
            None => HostKeyVerdict::Accepted { fingerprint: fp },
        };
        let accept = !matches!(verdict, HostKeyVerdict::Mismatch { .. });
        state.verdict = Some(verdict);
        Ok(accept)
    }

    async fn disconnected(&mut self, reason: DisconnectReason<Self::Error>) -> Result<(), Self::Error> {
        let failure = self.classify_disconnect(&reason);
        if self.armed.load(Ordering::SeqCst) {
            self.terminator.fire(failure);
        }
        match reason {
            DisconnectReason::ReceivedDisconnect(_) => Ok(()),
            DisconnectReason::Error(e) => Err(e),
        }
    }

    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: Channel<Msg>,
        connected_address: &str,
        connected_port: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: client::ChannelOpenHandle,
        _session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        // 锁内只做 clone 查找，立即释放锁（不跨 await 持锁）。
        let target = {
            let reg = self.forward_registry.lock().unwrap();
            reg.lookup(self.session_id, connected_address, connected_port)
        };
        match target {
            Some(target) => {
                reply.accept().await;
                let stream = channel.into_stream();
                tokio::spawn(async move {
                    let mut stream = stream;
                    match TcpStream::connect((target.host.as_str(), target.port)).await {
                        Ok(mut tcp) => {
                            if let Err(e) = tokio::io::copy_bidirectional(&mut tcp, &mut stream).await {
                                if let Some(stats) = &target.stats {
                                    stats.record_error(format!(
                                        "转发到 {}:{} 失败：{e}",
                                        target.host, target.port
                                    ));
                                }
                            }
                        }
                        Err(e) => {
                            if let Some(stats) = &target.stats {
                                stats.record_error(format!(
                                    "连接转发目标 {}:{} 失败：{e}",
                                    target.host, target.port
                                ));
                            }
                        }
                    }
                });
            }
            None => {
                reply.reject(russh::ChannelOpenFailure::AdministrativelyProhibited).await;
            }
        }
        Ok(())
    }
}

/// 展开 `~` 前缀。
pub fn expand_tilde(path: &str) -> std::path::PathBuf {
    if let Some(rest) = path.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    }
    if path == "~" {
        if let Some(home) = dirs::home_dir() {
            return home;
        }
    }
    std::path::PathBuf::from(path)
}

// ---- 可取消底层流 ----------------------------------------------------------

struct CancelState {
    cancelled: AtomicBool,
    deadline: StdMutex<Option<Instant>>,
    wakers: StdMutex<Vec<Waker>>,
    tx: tokio::sync::watch::Sender<bool>,
    rx: tokio::sync::watch::Receiver<bool>,
}

/// 连接取消 / 截止时间句柄（可克隆，句柄跨任务共享）。
#[derive(Clone)]
pub struct CancelHandle {
    state: Arc<CancelState>,
}

impl Default for CancelHandle {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for CancelHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CancelHandle")
            .field("cancelled", &self.is_cancelled())
            .field("deadline", &self.deadline())
            .finish()
    }
}

impl CancelHandle {
    pub fn new() -> Self {
        let (tx, rx) = tokio::sync::watch::channel(false);
        Self {
            state: Arc::new(CancelState {
                cancelled: AtomicBool::new(false),
                deadline: StdMutex::new(None),
                wakers: StdMutex::new(Vec::new()),
                tx,
                rx,
            }),
        }
    }

    /// 触发取消：标记并唤醒所有等待中的 stream 任务与异步等待者。
    pub fn cancel(&self) {
        self.state.cancelled.store(true, Ordering::SeqCst);
        let _ = self.state.tx.send_replace(true);
        self.wake_all();
    }

    pub fn is_cancelled(&self) -> bool {
        self.state.cancelled.load(Ordering::SeqCst)
    }

    /// 设置（或用 `None` 清除）底层流的截止时间。
    pub fn set_deadline(&self, deadline: Option<Instant>) {
        *self.state.deadline.lock().unwrap() = deadline;
        self.wake_all();
    }

    pub fn deadline(&self) -> Option<Instant> {
        *self.state.deadline.lock().unwrap()
    }

    /// 等待取消触发。
    pub async fn cancelled(&self) {
        if self.is_cancelled() {
            return;
        }
        let mut rx = self.state.rx.clone();
        while !*rx.borrow_and_update() {
            if rx.changed().await.is_err() {
                break;
            }
        }
    }

    fn register_waker(&self, waker: &Waker) {
        let mut wakers = self.state.wakers.lock().unwrap();
        if !wakers.iter().any(|w| w.will_wake(waker)) {
            wakers.push(waker.clone());
        }
    }

    fn wake_all(&self) {
        let wakers: Vec<Waker> = {
            let mut guard = self.state.wakers.lock().unwrap();
            std::mem::take(&mut *guard)
        };
        for w in wakers {
            w.wake();
        }
    }

    fn snapshot(&self) -> (bool, Option<Instant>) {
        (self.state.cancelled.load(Ordering::SeqCst), *self.state.deadline.lock().unwrap())
    }
}

/// 包装底层流的可取消 / 可超时适配器。
///
/// `poll_read` / `poll_write` 同时轮询取消通知与截止时间定时器：即使底层流一直
/// 返回 `Pending`，超时或取消也能唤醒 russh 内部任务并关闭底层 socket。
pub struct GuardedStream<S> {
    inner: S,
    cancel: CancelHandle,
    sleep: Option<Pin<Box<tokio::time::Sleep>>>,
    failed: Option<std::io::ErrorKind>,
}

impl<S> GuardedStream<S> {
    pub fn new(inner: S, cancel: CancelHandle) -> Self {
        Self { inner, cancel, sleep: None, failed: None }
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> GuardedStream<S> {
    fn check_state(&mut self, cx: &mut Context<'_>) -> Result<(), std::io::Error> {
        if let Some(kind) = self.failed {
            return Err(std::io::Error::new(kind, "连接已取消或超时"));
        }
        let (cancelled, deadline) = self.cancel.snapshot();
        if cancelled {
            return Err(self.trigger(cx, std::io::ErrorKind::ConnectionAborted));
        }
        match deadline {
            Some(deadline) => {
                if Instant::now() >= deadline {
                    return Err(self.trigger(cx, std::io::ErrorKind::TimedOut));
                }
                let boxed_deadline = tokio::time::Instant::from_std(deadline);
                let need_new = self.sleep.as_ref().is_none_or(|s| s.deadline() != boxed_deadline);
                if need_new {
                    self.sleep = Some(Box::pin(tokio::time::sleep_until(boxed_deadline)));
                }
                if let Some(sleep) = self.sleep.as_mut() {
                    if sleep.as_mut().poll(cx).is_ready() {
                        return Err(self.trigger(cx, std::io::ErrorKind::TimedOut));
                    }
                }
            }
            None => {
                self.sleep = None;
            }
        }
        self.cancel.register_waker(cx.waker());
        Ok(())
    }

    fn trigger(&mut self, cx: &mut Context<'_>, kind: std::io::ErrorKind) -> std::io::Error {
        self.failed = Some(kind);
        self.sleep = None;
        // 触发时立即对底层流发起 shutdown，让 russh 内部任务收到错误并退出。
        let _ = Pin::new(&mut self.inner).poll_shutdown(cx);
        std::io::Error::new(kind, "连接已取消或超时")
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncRead for GuardedStream<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        if let Err(e) = self.check_state(cx) {
            return Poll::Ready(Err(e));
        }
        let this = self.get_mut();
        match Pin::new(&mut this.inner).poll_read(cx, buf) {
            Poll::Pending => {
                this.cancel.register_waker(cx.waker());
                Poll::Pending
            }
            Poll::Ready(Ok(())) => {
                // 如果读取完成的同时截止时间已到，仍按超时处理。
                let (cancelled, deadline) = this.cancel.snapshot();
                if cancelled {
                    return Poll::Ready(Err(this.trigger(cx, std::io::ErrorKind::ConnectionAborted)));
                }
                if deadline.is_some_and(|d| Instant::now() >= d) {
                    return Poll::Ready(Err(this.trigger(cx, std::io::ErrorKind::TimedOut)));
                }
                Poll::Ready(Ok(()))
            }
            Poll::Ready(Err(e)) => {
                if this.cancel.is_cancelled() {
                    Poll::Ready(Err(this.trigger(cx, std::io::ErrorKind::ConnectionAborted)))
                } else if this.cancel.deadline().is_some_and(|d| Instant::now() >= d) {
                    Poll::Ready(Err(this.trigger(cx, std::io::ErrorKind::TimedOut)))
                } else {
                    Poll::Ready(Err(e))
                }
            }
        }
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncWrite for GuardedStream<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        if let Err(e) = self.check_state(cx) {
            return Poll::Ready(Err(e));
        }
        let this = self.get_mut();
        match Pin::new(&mut this.inner).poll_write(cx, buf) {
            Poll::Pending => {
                this.cancel.register_waker(cx.waker());
                Poll::Pending
            }
            Poll::Ready(Ok(n)) => Poll::Ready(Ok(n)),
            Poll::Ready(Err(e)) => {
                if this.cancel.is_cancelled() {
                    Poll::Ready(Err(this.trigger(cx, std::io::ErrorKind::ConnectionAborted)))
                } else {
                    Poll::Ready(Err(e))
                }
            }
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        if let Err(e) = self.check_state(cx) {
            return Poll::Ready(Err(e));
        }
        let this = self.get_mut();
        match Pin::new(&mut this.inner).poll_flush(cx) {
            Poll::Pending => {
                this.cancel.register_waker(cx.waker());
                Poll::Pending
            }
            other => other,
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        let this = self.get_mut();
        Pin::new(&mut this.inner).poll_shutdown(cx)
    }
}

// ---- 连接请求与会话 --------------------------------------------------------

/// 某一跳的代理连接计划（App 侧已按 host proxy_url > general.ssh_proxy 选好 URL 并解析凭证引用）。
#[derive(Clone)]
pub struct ProxyConnect {
    /// 代理 URL（`http://` / `socks5://` / `socks5h://`；含 userinfo 时连接阶段报配置错误）。
    pub url: String,
    /// 是否配置了 `proxy_auth_ref`（配置后只使用命名凭证，不再交互提示）。
    pub auth_ref_configured: bool,
    /// 从 `proxy_auth_ref` 解析出的凭据。
    pub vault_auth: Option<ProxyAuth>,
    /// 本次会话（SessionCreds）中已有的交互代理凭据。
    pub session_auth: Option<ProxyAuth>,
    /// `proxy_auth_ref` 校验失败时的中文错误（不含秘密）。
    pub auth_error: Option<String>,
}

impl std::fmt::Debug for ProxyConnect {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProxyConnect")
            .field("url", &"<redacted>")
            .field("auth_ref_configured", &self.auth_ref_configured)
            .field("vault_auth", &self.vault_auth)
            .field("session_auth", &self.session_auth)
            .field("auth_error", &self.auth_error)
            .finish()
    }
}

/// 跳板机连接参数（阶段 1：单跳）。
#[derive(Clone)]
pub struct JumpConnect {
    pub host: HostConfig,
    pub password: Option<Zeroizing<String>>,
    pub key_passphrase: Option<Zeroizing<String>>,
    pub known_fingerprint: Option<String>,
    /// 跳板机这一跳使用的代理（R14）。
    pub proxy: Option<ProxyConnect>,
}

impl std::fmt::Debug for JumpConnect {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JumpConnect")
            .field("host", &self.host.id)
            .field("password", &self.password.as_ref().map(|_| "***"))
            .field("key_passphrase", &self.key_passphrase.as_ref().map(|_| "***"))
            .field("known_fingerprint", &self.known_fingerprint)
            .field("proxy", &self.proxy)
            .finish()
    }
}

/// 连接请求。
#[derive(Clone)]
pub struct ConnectRequest {
    pub host: HostConfig,
    /// 已知密码（用户已从凭据库选择）。
    pub password: Option<Zeroizing<String>>,
    /// 私钥口令。
    pub key_passphrase: Option<Zeroizing<String>>,
    /// 跳板机（可选）。
    pub jump: Option<JumpConnect>,
    /// 直连目标这一跳使用的代理（有跳板机时忽略为 None）。
    pub proxy: Option<ProxyConnect>,
    /// 初始终端尺寸。
    pub cols: u16,
    pub rows: u16,
}

impl std::fmt::Debug for ConnectRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectRequest")
            .field("host", &self.host.id)
            .field("password", &self.password.as_ref().map(|_| "***"))
            .field("key_passphrase", &self.key_passphrase.as_ref().map(|_| "***"))
            .field("jump", &self.jump)
            .field("proxy", &self.proxy)
            .field("cols", &self.cols)
            .field("rows", &self.rows)
            .finish()
    }
}

/// 根据通用配置构造 russh 客户端配置（保活 / 空闲超时映射）。
///
/// * `keepalive_interval_secs > 0`：`keepalive_interval = Some(secs)`、
///   `keepalive_max = keepalive_max_misses.max(1)`、`inactivity_timeout = None`；
///   russh 判定 `alive_timeouts > keepalive_max`，即设置 N 时第 N+1 次未响应超时。
/// * `keepalive_interval_secs == 0`：关闭保活，保留 `inactivity_timeout = Some(600s)`。
pub fn build_client_config(keepalive_interval_secs: u64, keepalive_max_misses: usize) -> client::Config {
    let mut config = client::Config { keepalive_max: keepalive_max_misses.max(1), ..Default::default() };
    if keepalive_interval_secs == 0 {
        config.keepalive_interval = None;
        config.inactivity_timeout = Some(Duration::from_secs(600));
    } else {
        config.keepalive_interval = Some(Duration::from_secs(keepalive_interval_secs));
        config.inactivity_timeout = None;
    }
    config
}

/// 连接选项（会话 id / attempt / 角色 / 超时 / 保活 / 事件发送端）。
pub struct ConnectOptions {
    pub session_id: SessionId,
    pub attempt: u32,
    pub role: Role,
    pub known_fingerprint: Option<String>,
    pub connect_timeout: Duration,
    pub keepalive_interval_secs: u64,
    pub keepalive_max_misses: usize,
    pub events: mpsc::UnboundedSender<SshEvent>,
    /// 可选的取消句柄；未提供时内部创建（外部不可取消）。
    pub cancel: Option<CancelHandle>,
}

impl std::fmt::Debug for ConnectOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectOptions")
            .field("session_id", &self.session_id)
            .field("attempt", &self.attempt)
            .field("role", &self.role)
            .field("known_fingerprint", &self.known_fingerprint)
            .field("connect_timeout", &self.connect_timeout)
            .field("keepalive_interval_secs", &self.keepalive_interval_secs)
            .field("keepalive_max_misses", &self.keepalive_max_misses)
            .finish()
    }
}

/// 跳板机连接的传输句柄：持有跳板 SSH 客户端句柄与底层流取消句柄，
/// 目标会话关闭 / 失败 / 重连时随 `SshSession` 一起清理。
pub struct JumpHandle {
    pub handle: Arc<Mutex<Handle<ClientHandler>>>,
    pub cancel: CancelHandle,
}

impl std::fmt::Debug for JumpHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("JumpHandle")
    }
}

impl Drop for JumpHandle {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl std::fmt::Debug for SshSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SshSession").field("id", &self.id).field("host", &self.host.name).finish()
    }
}

/// 一个已建立的 SSH 会话（仅传输层；终端状态由 `SessionRecord.term` 持有）。
pub struct SshSession {
    /// 会话 id（在 App 内唯一）。
    pub id: SessionId,
    /// 主机配置。
    pub host: HostConfig,
    /// 写半边。
    writer: russh::ChannelWriteHalf<Msg>,
    /// SSH 客户端句柄（用于在同一连接上开 SFTP 通道）。
    pub handle: Arc<Mutex<Handle<ClientHandler>>>,
    /// 底层流取消句柄。
    cancel: CancelHandle,
    /// 读取远端输出的后台任务句柄。
    reader_task: Option<tokio::task::AbortHandle>,
    /// 跳板机句柄（若通过跳板连接）。
    jump: Option<JumpHandle>,
}

impl SshSession {
    /// 发送输入。
    pub async fn send(&self, bytes: &[u8]) -> Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        self.writer
            .data_bytes(bytes.to_vec())
            .await
            .map_err(|e| SshFailure::Other(format!("发送数据失败: {e}")))?;
        Ok(())
    }

    /// 通知远端窗口尺寸变化。
    pub async fn resize(&self, cols: u16, rows: u16) -> Result<()> {
        self.writer
            .window_change(cols as u32, rows as u32, 0, 0)
            .await
            .map_err(|e| SshFailure::Other(format!("发送窗口大小失败: {e}")))?;
        Ok(())
    }

    /// 关闭会话（发送 EOF / CLOSE）。
    pub async fn close(&self) {
        let _ = self.writer.eof().await;
        let _ = self.writer.close().await;
    }

    /// 取消底层流并唤醒 russh 内部任务（强制关闭 socket）。
    pub fn cancel_transport(&self) {
        self.cancel.cancel();
        if let Some(task) = &self.reader_task {
            task.abort();
        }
    }

    /// 访问底层取消句柄。
    pub fn cancel_handle(&self) -> CancelHandle {
        self.cancel.clone()
    }

    /// 取出跳板机句柄（交给 `SessionRecord.conn::Live.jump` 保存）。
    pub fn take_jump(&mut self) -> Option<JumpHandle> {
        self.jump.take()
    }
}

impl Drop for SshSession {
    fn drop(&mut self) {
        self.cancel.cancel();
        if let Some(task) = &self.reader_task {
            task.abort();
        }
    }
}

/// 直连 TCP（带连接超时与取消）。
pub async fn connect_direct(
    host: &HostConfig,
    timeout: Duration,
    cancel: &CancelHandle,
) -> Result<TcpStream, SshFailure> {
    let fut = TcpStream::connect((host.host.as_str(), host.port));
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(SshFailure::Cancelled),
        res = tokio::time::timeout(timeout, fut) => match res {
            Ok(Ok(stream)) => Ok(stream),
            Ok(Err(e)) => Err(SshFailure::Connect(format!("无法连接到 {}: {}", host.target(), e))),
            Err(_) => Err(SshFailure::Timeout { phase: "TCP 连接".into() }),
        }
    }
}

/// `connect_over_stream` 的上下文参数（凭据、终端尺寸、事件与取消句柄等）。
#[derive(Clone)]
pub struct StreamConnectCtx {
    pub session_id: SessionId,
    pub attempt: u32,
    pub role: Role,
    pub cols: u16,
    pub rows: u16,
    pub events: mpsc::UnboundedSender<SshEvent>,
    pub terminator: AttemptTerminator,
    pub cancel: CancelHandle,
    pub shared: Arc<StdMutex<HostKeyState>>,
    pub password: Option<Zeroizing<String>>,
    pub key_passphrase: Option<Zeroizing<String>>,
    pub connect_timeout: Duration,
}

impl std::fmt::Debug for StreamConnectCtx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamConnectCtx")
            .field("session_id", &self.session_id)
            .field("attempt", &self.attempt)
            .field("role", &self.role)
            .field("cols", &self.cols)
            .field("rows", &self.rows)
            .field("connect_timeout", &self.connect_timeout)
            .finish()
    }
}

fn classify_connect_error(
    shared: &StdMutex<HostKeyState>,
    role: Role,
    host: &HostConfig,
    err: &russh::Error,
) -> SshFailure {
    let verdict = shared.lock().unwrap().verdict.clone();
    if let Some(HostKeyVerdict::Mismatch { expected, actual }) = verdict {
        return SshFailure::HostKeyMismatch {
            role,
            host: host.host.clone(),
            port: host.port,
            expected,
            actual,
            name: mismatch_name(role, host),
        };
    }
    match err {
        russh::Error::ConnectionTimeout => SshFailure::Timeout { phase: "SSH 握手".into() },
        russh::Error::KeepaliveTimeout => SshFailure::KeepaliveTimeout,
        russh::Error::InactivityTimeout => SshFailure::InactivityTimeout,
        _ => SshFailure::Connect(format!("SSH 握手失败：{}", sanitize_detail(&err.to_string()))),
    }
}

fn credential_host_label(role: Role, host: &HostConfig) -> String {
    match role {
        Role::Jump => format!("跳板机 {}", host.display_name()),
        Role::Target | Role::Proxy => {
            if host.name.trim().is_empty() {
                host.target()
            } else {
                host.name.clone()
            }
        }
    }
}

async fn request_credential_raw(
    ctx: &StreamConnectCtx,
    role: Role,
    host_label: String,
    kind: CredentialKind,
    username_hint: Option<String>,
) -> Result<Option<CredentialAnswer>, SshFailure> {
    let (tx, rx) = oneshot::channel();
    let ev = SshEvent::CredentialRequest {
        request_id: next_credential_request_id(),
        session_id: ctx.session_id,
        attempt: ctx.attempt,
        role,
        host_label,
        kind,
        username_hint,
        reply: tx,
    };
    if ctx.events.send(ev).is_err() {
        return Err(SshFailure::Cancelled);
    }
    tokio::select! {
        biased;
        _ = ctx.cancel.cancelled() => Err(SshFailure::Cancelled),
        res = rx => match res {
            Ok(answer) => Ok(answer),
            Err(_) => Err(SshFailure::Cancelled),
        }
    }
}

async fn request_credential(
    ctx: &StreamConnectCtx,
    host: &HostConfig,
    kind: CredentialKind,
    username_hint: Option<String>,
) -> Result<Option<CredentialAnswer>, SshFailure> {
    request_credential_raw(ctx, ctx.role, credential_host_label(ctx.role, host), kind, username_hint).await
}

/// 建立某一跳的 TCP 流：直连，或经 HTTP / SOCKS5 代理握手（含最多 1 次交互代理认证重试）。
async fn dial_tcp_hop(
    ctx: &StreamConnectCtx,
    host: &HostConfig,
    proxy: Option<&ProxyConnect>,
) -> Result<TcpStream, SshFailure> {
    let Some(proxy) = proxy else {
        return connect_direct(host, ctx.connect_timeout, &ctx.cancel).await;
    };
    let parsed = proxy::parse_proxy_url(&proxy.url).map_err(|e| SshFailure::Proxy(e.to_string()))?;
    if proxy.auth_ref_configured {
        if let Some(err) = proxy.auth_error.as_ref() {
            return Err(SshFailure::Proxy(err.clone()));
        }
        if proxy.vault_auth.is_none() {
            return Err(SshFailure::Proxy("代理凭证无效或不含密码".to_string()));
        }
    }
    let mut auth =
        if proxy.auth_ref_configured { proxy.vault_auth.clone() } else { proxy.session_auth.clone() };
    let mut retried = false;
    loop {
        let result = tokio::select! {
            biased;
            _ = ctx.cancel.cancelled() => return Err(SshFailure::Cancelled),
            res = tokio::time::timeout(
                ctx.connect_timeout,
                proxy::connect_via_proxy(&parsed, &host.host, host.port, auth.as_ref()),
            ) => res,
        };
        match result {
            Ok(Ok(stream)) => return Ok(stream),
            Ok(Err(ProxyError::AuthRequired(msg))) => {
                if proxy.auth_ref_configured || retried {
                    return Err(SshFailure::Proxy(msg));
                }
                let hint = auth
                    .as_ref()
                    .map(|a| a.username.clone())
                    .or_else(|| (!host.username.trim().is_empty()).then(|| host.username.clone()));
                let label = format!("代理 {}", parsed.display_addr());
                let answer =
                    request_credential_raw(ctx, Role::Proxy, label, CredentialKind::ProxyPassword, hint)
                        .await?;
                let Some(answer) = answer else {
                    return Err(SshFailure::Proxy("代理认证已取消".to_string()));
                };
                if answer.secret.is_empty() {
                    return Err(SshFailure::Proxy("代理认证未提供密码".to_string()));
                }
                let username = answer
                    .username
                    .filter(|u| !u.trim().is_empty())
                    .or_else(|| auth.as_ref().map(|a| a.username.clone()))
                    .unwrap_or_default();
                auth = Some(ProxyAuth { username, password: answer.secret });
                retried = true;
            }
            Ok(Err(ProxyError::Config(msg) | ProxyError::Failed(msg))) => return Err(SshFailure::Proxy(msg)),
            Err(_) => return Err(SshFailure::Timeout { phase: "代理连接/握手".into() }),
        }
    }
}

/// 在已建立的流上完成 SSH 握手与认证，返回客户端句柄（不打开 shell）。
///
/// 直连 TCP、代理流、跳板 `ChannelStream` 与跳板本身都复用本函数。
async fn establish_handle<S>(
    stream: S,
    host: &HostConfig,
    handler: ClientHandler,
    config: Arc<client::Config>,
    ctx: &StreamConnectCtx,
) -> Result<Handle<ClientHandler>, SshFailure>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    // 任何提前返回都取消并关闭底层流，避免泄露 russh 内部任务。
    struct CancelOnDrop(Option<CancelHandle>);
    impl Drop for CancelOnDrop {
        fn drop(&mut self) {
            if let Some(cancel) = self.0.take() {
                cancel.cancel();
            }
        }
    }
    let mut cancel_guard = CancelOnDrop(None);

    // 1) SSH 握手（banner + kex），带截止时间与取消；GuardedStream 负责唤醒内部 russh 任务。
    ctx.cancel.set_deadline(Some(Instant::now() + ctx.connect_timeout));
    let guarded = GuardedStream::new(stream, ctx.cancel.clone());
    let handshake = tokio::select! {
        biased;
        _ = ctx.cancel.cancelled() => Err(SshFailure::Cancelled),
        res = tokio::time::timeout(
            ctx.connect_timeout,
            client::connect_stream(config.clone(), guarded, handler),
        ) => match res {
            Ok(Ok(handle)) => Ok(handle),
            Ok(Err(e)) => {
                if ctx.cancel.is_cancelled() {
                    Err(SshFailure::Cancelled)
                } else if ctx.cancel.deadline().is_some_and(|d| Instant::now() >= d) {
                    Err(classify_connect_timeout(&ctx.shared, ctx.role, host))
                } else {
                    Err(classify_connect_error(&ctx.shared, ctx.role, host, &e))
                }
            }
            Err(_) => Err(classify_connect_timeout(&ctx.shared, ctx.role, host)),
        },
    };
    ctx.cancel.set_deadline(None);

    let mut handle: Handle<ClientHandler> = match handshake {
        Ok(handle) => handle,
        Err(failure) => {
            ctx.cancel.cancel();
            return Err(failure);
        }
    };
    cancel_guard.0 = Some(ctx.cancel.clone());

    // 2) 认证：先尝试公钥，再尝试密码；凭据通过事件队列请求，不设硬超时。
    let mut password = ctx.password.clone();
    let mut key_passphrase = ctx.key_passphrase.clone();
    let mut auth_username = host.username.clone();
    let mut authenticated = false;
    let mut auth_error: Option<SshFailure> = None;

    if host.auth != AuthKind::Password {
        if let Some(key_path) = host.private_key_path.as_ref() {
            let path = expand_tilde(key_path);
            let mut key_result = load_secret_key(&path, key_passphrase.as_ref().map(|s| s.as_str()));
            if key_result.is_err() && key_passphrase.is_none() && host.auth != AuthKind::Password {
                let answer =
                    request_credential(ctx, host, CredentialKind::KeyPassphrase, Some(host.username.clone()))
                        .await?;
                match answer {
                    Some(answer) if !answer.secret.is_empty() => {
                        if let Some(user) = answer.username.filter(|u| !u.trim().is_empty()) {
                            auth_username = user;
                        }
                        key_passphrase = Some(answer.secret);
                        key_result = load_secret_key(&path, key_passphrase.as_ref().map(|s| s.as_str()));
                    }
                    _ => {}
                }
            }
            match key_result {
                Ok(key) => {
                    let hash = handle.best_supported_rsa_hash().await.ok().flatten().flatten();
                    match handle
                        .authenticate_publickey(
                            auth_username.clone(),
                            PrivateKeyWithHashAlg::new(Arc::new(key), hash),
                        )
                        .await
                    {
                        Ok(auth) => authenticated = auth.success(),
                        Err(e) => {
                            auth_error = Some(SshFailure::Auth(format!("{}公钥被拒: {e}", ctx.role)));
                        }
                    }
                }
                Err(e) => {
                    if host.auth == AuthKind::Key {
                        let msg = if key_passphrase.is_some() {
                            format!("{}私钥口令被拒：无法用该口令读取私钥 {}: {e}", ctx.role, path.display())
                        } else {
                            format!("{}公钥被拒：无法读取私钥 {}: {e}", ctx.role, path.display())
                        };
                        if auth_error.is_none() {
                            auth_error = Some(SshFailure::Auth(msg));
                        }
                    }
                    // KeyOrPassword：私钥读不了就退回密码。
                }
            }
        } else if host.auth == AuthKind::Key {
            return Err(SshFailure::Auth("该主机配置为私钥认证，但没有设置私钥路径".into()));
        }
    }

    if !authenticated {
        if host.auth == AuthKind::Key && password.is_none() {
            return Err(match auth_error {
                Some(err) => err,
                None => SshFailure::Auth(format!(
                    "{}公钥被拒：{}@{} 拒绝了该密钥",
                    ctx.role, host.username, host.host
                )),
            });
        }
        if password.is_none() {
            let answer =
                request_credential(ctx, host, CredentialKind::Password, Some(auth_username.clone())).await?;
            let Some(answer) = answer else {
                return Err(SshFailure::Cancelled);
            };
            if let Some(user) = answer.username.filter(|u| !u.trim().is_empty()) {
                auth_username = user;
            }
            if answer.secret.is_empty() {
                return Err(SshFailure::Cancelled);
            }
            password = Some(answer.secret);
        }
        let pw = password.as_ref().map(|s| s.as_str().to_string()).unwrap_or_default();
        let auth = handle
            .authenticate_password(auth_username.clone(), pw)
            .await
            .map_err(|e| SshFailure::Auth(format!("{}密码被拒: {e}", ctx.role)))?;
        if !auth.success() {
            return Err(SshFailure::Auth(format!(
                "{}密码被拒：用户 {} 的密码被 {} 拒绝",
                ctx.role, auth_username, host.host
            )));
        }
    }

    // 3) 认证成功：发出主机密钥接受事件（带本跳的 host/port 与 presented fingerprint）。
    let (fingerprint, verdict) = {
        let state = ctx.shared.lock().unwrap();
        match state.verdict.as_ref() {
            Some(HostKeyVerdict::Accepted { fingerprint }) => {
                (fingerprint.clone(), HostKeyAcceptVerdict::Accepted)
            }
            Some(HostKeyVerdict::Matched { fingerprint }) => {
                (fingerprint.clone(), HostKeyAcceptVerdict::Matched)
            }
            _ => {
                let fp = state.presented_fingerprint().unwrap_or("").to_string();
                (fp, HostKeyAcceptVerdict::Accepted)
            }
        }
    };
    let _ = ctx.events.send(SshEvent::HostKeyAccepted {
        session_id: ctx.session_id,
        attempt: ctx.attempt,
        role: ctx.role,
        host: host.host.clone(),
        port: host.port,
        fingerprint,
        verdict,
    });

    cancel_guard.0 = None;
    Ok(handle)
}

async fn open_shell_session(
    handle: Handle<ClientHandler>,
    host: &HostConfig,
    ctx: &StreamConnectCtx,
) -> Result<SshSession, SshFailure> {
    // 打开会话通道，申请 PTY 并启动 shell。任何错误都取消并关闭底层流。
    let channel: Channel<Msg> = match handle.channel_open_session().await {
        Ok(ch) => ch,
        Err(e) => {
            ctx.cancel.cancel();
            return Err(SshFailure::Connect(format!("无法打开会话通道: {e}")));
        }
    };
    let (term, colorterm) = host.pty_env();
    if let Err(e) = channel.request_pty(true, &term, ctx.cols as u32, ctx.rows as u32, 0, 0, &[]).await {
        ctx.cancel.cancel();
        return Err(SshFailure::Connect(format!("申请 PTY 失败: {e}")));
    }
    if let Some(value) = colorterm {
        // 服务器可能禁用 env 请求；失败不阻塞登录。
        let _ = channel.set_env(false, "COLORTERM", value).await;
    }
    if let Err(e) = channel.request_shell(true).await {
        ctx.cancel.cancel();
        return Err(SshFailure::Connect(format!("启动 shell 失败: {e}")));
    }
    let (mut read_half, writer) = channel.split();

    // 后台读取远端输出；EOF / 取消与 handler.disconnected 共用 terminator 去重。
    let reader_events = ctx.events.clone();
    let reader_terminator = ctx.terminator.clone();
    let reader_cancel = ctx.cancel.clone();
    let session_id = ctx.session_id;
    let attempt = ctx.attempt;
    let reader_task = tokio::spawn(async move {
        let mut reader = read_half.make_reader();
        let mut buf = vec![0u8; 8192];
        loop {
            let n = tokio::select! {
                biased;
                _ = reader_cancel.cancelled() => {
                    reader_terminator.fire(SshFailure::Cancelled);
                    break;
                }
                res = reader.read(&mut buf) => match res {
                    Ok(0) => {
                        reader_terminator.fire(SshFailure::ConnectionClosed);
                        break;
                    }
                    Ok(n) => n,
                    Err(e) => {
                        let reason = match e.kind() {
                            std::io::ErrorKind::UnexpectedEof
                            | std::io::ErrorKind::ConnectionReset
                            | std::io::ErrorKind::BrokenPipe => SshFailure::ConnectionClosed,
                            _ => SshFailure::Other(format!(
                                "读取远端数据失败: {}",
                                sanitize_detail(&e.to_string())
                            )),
                        };
                        reader_terminator.fire(reason);
                        break;
                    }
                }
            };
            if reader_events.send(SshEvent::Output { session_id, attempt, data: buf[..n].to_vec() }).is_err()
            {
                break;
            }
        }
    });
    let reader_abort = reader_task.abort_handle();

    Ok(SshSession {
        id: ctx.session_id,
        host: host.clone(),
        writer,
        handle: Arc::new(Mutex::new(handle)),
        cancel: ctx.cancel.clone(),
        reader_task: Some(reader_abort),
        jump: None,
    })
}

/// 在任意已建立的流上完成 SSH 握手、认证并打开 PTY + shell。
///
/// 直连 TCP、代理流与跳板 `ChannelStream` 都复用本函数。
#[allow(clippy::too_many_arguments)]
pub async fn connect_over_stream<S>(
    stream: S,
    host: &HostConfig,
    handler: ClientHandler,
    config: Arc<client::Config>,
    ctx: StreamConnectCtx,
) -> Result<SshSession, SshFailure>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let handle = establish_handle(stream, host, handler, config, &ctx).await?;
    open_shell_session(handle, host, &ctx).await
}

/// CLI 无头连接结果：完成 SSH 握手与认证，返回传输句柄（不打开 shell / PTY）。
///
/// 调用方可在 `handle` 上打开 exec 通道、SFTP 子系统或本地/远程端口转发。
/// Drop 时取消底层传输流并关闭跳板机连接。
pub struct HeadlessConnection {
    pub handle: Arc<Mutex<Handle<ClientHandler>>>,
    pub host: HostConfig,
    pub cancel: CancelHandle,
    /// 跳板机句柄（随连接存活；Drop 时取消整条链路）。
    jump: Option<JumpHandle>,
}

impl std::fmt::Debug for HeadlessConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HeadlessConnection")
            .field("host", &self.host.name)
            .field("has_jump", &self.jump.is_some())
            .finish()
    }
}

impl HeadlessConnection {
    /// 是否经由跳板机连接。
    pub fn has_jump(&self) -> bool {
        self.jump.is_some()
    }
}

impl Drop for HeadlessConnection {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.jump.take();
    }
}

/// 内部连接结果：打开 shell 的 TUI 会话，或无头传输句柄（CLI）。
#[allow(clippy::large_enum_variant)]
enum Connected {
    Session(SshSession),
    Headless { handle: Arc<Mutex<Handle<ClientHandler>>>, jump: Option<JumpHandle> },
}

async fn open_jump_channel(
    jump_handle: &Arc<Mutex<Handle<ClientHandler>>>,
    target: &HostConfig,
    timeout: Duration,
    cancel: &CancelHandle,
) -> Result<Channel<Msg>, SshFailure> {
    let guard = jump_handle.lock().await;
    let fut = guard.channel_open_direct_tcpip(target.host.clone(), target.port as u32, "127.0.0.1", 0);
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(SshFailure::Cancelled),
        res = tokio::time::timeout(timeout, fut) => match res {
            Ok(Ok(channel)) => Ok(channel),
            Ok(Err(e)) => Err(SshFailure::Connect(format!(
                "无法通过跳板机打开到 {}:{} 的通道：{}",
                target.host,
                target.port,
                sanitize_detail(&e.to_string())
            ))),
            Err(_) => Err(SshFailure::Timeout { phase: "跳板通道".into() }),
        },
    }
}

fn classify_connect_timeout(shared: &StdMutex<HostKeyState>, role: Role, host: &HostConfig) -> SshFailure {
    let verdict = shared.lock().unwrap().verdict.clone();
    if let Some(HostKeyVerdict::Mismatch { expected, actual }) = verdict {
        return SshFailure::HostKeyMismatch {
            role,
            host: host.host.clone(),
            port: host.port,
            expected,
            actual,
            name: mismatch_name(role, host),
        };
    }
    SshFailure::Timeout { phase: "SSH 握手".into() }
}

/// 按显式选项连接远端并返回传输层会话；失败时保证发送一次 `Disconnected`。
///
/// 使用独立的空转发注册表（测试/CLI 简化入口）。
pub async fn connect_with_options(
    req: ConnectRequest,
    opts: ConnectOptions,
) -> Result<SshSession, SshFailure> {
    connect_with_options_in_registry(req, opts, None).await
}

/// 与 [`connect_with_options`] 相同，但由调用方注入目标连接的远程转发注册表。
///
/// 跳板机连接始终注入独立空注册表；`None` 时使用新的空注册表（CLI/独立连接）。
pub async fn connect_with_options_in_registry(
    req: ConnectRequest,
    opts: ConnectOptions,
    target_registry: Option<Arc<StdMutex<ForwardRegistry>>>,
) -> Result<SshSession, SshFailure> {
    match connect_internal(req, opts, target_registry, true).await? {
        Connected::Session(session) => Ok(session),
        Connected::Headless { .. } => Err(SshFailure::Other("内部错误：shell 连接未返回会话".to_string())),
    }
}

/// 无头连接（CLI 使用）：完成 SSH 握手与认证，但不打开 shell / PTY。
///
/// 返回的 [`HeadlessConnection`] 持有目标主机与跳板机的传输句柄，
/// 可在其上打开 exec 通道、SFTP 子系统或端口转发；Drop 时取消传输。
pub async fn establish_headless(
    req: ConnectRequest,
    mut opts: ConnectOptions,
    target_registry: Option<Arc<StdMutex<ForwardRegistry>>>,
) -> Result<HeadlessConnection, SshFailure> {
    let host = req.host.clone();
    let cancel = opts.cancel.clone().unwrap_or_default();
    opts.cancel = Some(cancel.clone());
    match connect_internal(req, opts, target_registry, false).await? {
        Connected::Headless { handle, jump } => Ok(HeadlessConnection { handle, host, cancel, jump }),
        Connected::Session(_) => Err(SshFailure::Other("内部错误：无头连接不应打开 shell".to_string())),
    }
}

async fn connect_internal(
    req: ConnectRequest,
    opts: ConnectOptions,
    target_registry: Option<Arc<StdMutex<ForwardRegistry>>>,
    open_shell: bool,
) -> Result<Connected, SshFailure> {
    let target_registry = target_registry.unwrap_or_else(|| Arc::new(StdMutex::new(ForwardRegistry::new())));
    let jump_registry = Arc::new(StdMutex::new(ForwardRegistry::new()));
    let host = req.host.clone();
    let shared = Arc::new(StdMutex::new(HostKeyState {
        expected: opts.known_fingerprint.clone(),
        presented: None,
        verdict: None,
    }));
    let terminator = AttemptTerminator::new(opts.session_id, opts.attempt, opts.events.clone());
    let cancel = opts.cancel.clone().unwrap_or_default();
    let armed = Arc::new(AtomicBool::new(false));
    let armed_jump = Arc::new(AtomicBool::new(false));

    let result = async {
        let config = Arc::new(build_client_config(opts.keepalive_interval_secs, opts.keepalive_max_misses));

        let make_target_ctx = |shared: Arc<StdMutex<HostKeyState>>| StreamConnectCtx {
            session_id: opts.session_id,
            attempt: opts.attempt,
            role: Role::Target,
            cols: req.cols,
            rows: req.rows,
            events: opts.events.clone(),
            terminator: terminator.clone(),
            cancel: cancel.clone(),
            shared,
            password: req.password.clone(),
            key_passphrase: req.key_passphrase.clone(),
            connect_timeout: opts.connect_timeout,
        };

        // 建立目标这一跳的传输握手（跳板机存在时先连跳板机并打开 direct-tcpip 通道）。
        let (target_handle, jump_handle) = if let Some(jump) = req.jump.as_ref() {
            if jump.host.id == host.id {
                return Err(SshFailure::Other("跳板机不能引用自身（循环）".into()));
            }
            if jump.host.proxy_jump.as_deref().is_some_and(|p| !p.trim().is_empty()) {
                return Err(SshFailure::Other("跳板机自身不能再配置跳板机（不支持多跳）".into()));
            }
            // 先连接跳板机（同一连接核心，认证提示 role=Jump；支持 R14 代理）。
            let jump_shared = Arc::new(StdMutex::new(HostKeyState {
                expected: jump.known_fingerprint.clone(),
                presented: None,
                verdict: None,
            }));
            let jump_handler = ClientHandler::new(
                jump_shared.clone(),
                jump_registry.clone(),
                opts.session_id,
                opts.attempt,
                Role::Jump,
                jump.host.host.clone(),
                jump.host.port,
                terminator.clone(),
                armed_jump.clone(),
            );
            let jump_ctx = StreamConnectCtx {
                session_id: opts.session_id,
                attempt: opts.attempt,
                role: Role::Jump,
                cols: req.cols,
                rows: req.rows,
                events: opts.events.clone(),
                terminator: terminator.clone(),
                cancel: cancel.clone(),
                shared: jump_shared,
                password: jump.password.clone(),
                key_passphrase: jump.key_passphrase.clone(),
                connect_timeout: opts.connect_timeout,
            };
            let jump_stream = dial_tcp_hop(&jump_ctx, &jump.host, jump.proxy.as_ref()).await?;
            let jump_inner =
                establish_handle(jump_stream, &jump.host, jump_handler, config.clone(), &jump_ctx).await?;
            let jump_handle = Arc::new(Mutex::new(jump_inner));
            let channel = open_jump_channel(&jump_handle, &host, opts.connect_timeout, &cancel).await?;
            let target_stream = channel.into_stream();

            let handler = ClientHandler::new(
                shared.clone(),
                target_registry.clone(),
                opts.session_id,
                opts.attempt,
                Role::Target,
                host.host.clone(),
                host.port,
                terminator.clone(),
                armed.clone(),
            );
            let ctx = make_target_ctx(shared.clone());
            let target = establish_handle(target_stream, &host, handler, config, &ctx).await?;
            if open_shell {
                let mut session = open_shell_session(target, &host, &ctx).await?;
                session.jump = Some(JumpHandle { handle: jump_handle.clone(), cancel: cancel.clone() });
                (EitherHandle::Session(session), None)
            } else {
                (EitherHandle::Raw(Arc::new(Mutex::new(target))), Some(jump_handle))
            }
        } else {
            // TCP 直连或经代理（带连接超时与取消；有跳板机时忽略目标代理设置）。
            let ctx = make_target_ctx(shared.clone());
            let tcp = dial_tcp_hop(&ctx, &host, req.proxy.as_ref()).await?;
            let handler = ClientHandler::new(
                shared.clone(),
                target_registry.clone(),
                opts.session_id,
                opts.attempt,
                Role::Target,
                host.host.clone(),
                host.port,
                terminator.clone(),
                armed.clone(),
            );
            let target = establish_handle(tcp, &host, handler, config, &ctx).await?;
            if open_shell {
                let session = open_shell_session(target, &host, &ctx).await?;
                (EitherHandle::Session(session), None)
            } else {
                (EitherHandle::Raw(Arc::new(Mutex::new(target))), None)
            }
        };

        armed_jump.store(true, Ordering::SeqCst);
        armed.store(true, Ordering::SeqCst);
        match target_handle {
            EitherHandle::Session(session) => Ok(Connected::Session(session)),
            EitherHandle::Raw(handle) => {
                let jump = jump_handle.map(|h| JumpHandle { handle: h, cancel: cancel.clone() });
                Ok(Connected::Headless { handle, jump })
            }
        }
    }
    .await;

    if let Err(failure) = &result {
        cancel.cancel();
        terminator.fire(failure.clone());
    }
    result
}

#[allow(clippy::large_enum_variant)]
enum EitherHandle {
    Session(SshSession),
    Raw(Arc<Mutex<Handle<ClientHandler>>>),
}

/// 连接到远端并打开一个带 PTY 的 shell（兼容测试/调用方的简化入口）。
///
/// `attempt` 固定为 1、角色为目标主机、连接超时 15 秒。
pub async fn connect(
    req: ConnectRequest,
    known_fingerprint: Option<String>,
    events: mpsc::UnboundedSender<SshEvent>,
    session_id: SessionId,
) -> Result<SshSession, SshFailure> {
    let opts = ConnectOptions {
        session_id,
        attempt: 1,
        role: Role::Target,
        known_fingerprint,
        connect_timeout: Duration::from_secs(15),
        keepalive_interval_secs: 30,
        keepalive_max_misses: 3,
        events,
        cancel: None,
    };
    connect_with_options(req, opts).await
}

/// 在已有连接上打开 SFTP 子系统（复用同一条 SSH 连接）。
pub async fn open_sftp(
    handle: &Arc<Mutex<Handle<ClientHandler>>>,
) -> Result<russh_sftp::client::SftpSession, SshError> {
    let channel: Channel<Msg> = {
        let guard = handle.lock().await;
        guard
            .channel_open_session()
            .await
            .map_err(|e| SshFailure::Other(format!("无法打开 SFTP 通道: {e}")))?
    };
    channel
        .request_subsystem(true, "sftp")
        .await
        .map_err(|e| SshFailure::Other(format!("无法启动 sftp 子系统: {e}")))?;
    let stream = channel.into_stream();
    russh_sftp::client::SftpSession::new(stream)
        .await
        .map_err(|e| SshFailure::Other(format!("SFTP 握手失败: {e}")))
}

/// 把主机密钥校验结论转换成人类可读文本。
pub fn describe_verdict(verdict: &HostKeyVerdict) -> String {
    match verdict {
        HostKeyVerdict::Accepted { fingerprint } => {
            format!("首次连接，已记录主机密钥指纹 {fingerprint}")
        }
        HostKeyVerdict::Matched { fingerprint } => {
            format!("主机密钥校验通过（{fingerprint}）")
        }
        HostKeyVerdict::Mismatch { expected, actual } => {
            format!("主机密钥不一致：期望 {expected}，实际 {actual}，已拒绝连接")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn expand_tilde_keeps_absolute_paths() {
        assert_eq!(expand_tilde("/etc/hosts"), std::path::PathBuf::from("/etc/hosts"));
        if dirs::home_dir().is_some() {
            assert!(expand_tilde("~/.ssh/id_ed25519").to_string_lossy().contains(".ssh"));
        }
    }

    #[test]
    fn verdict_descriptions_are_readable() {
        let v = HostKeyVerdict::Mismatch { expected: "SHA256:a".into(), actual: "SHA256:b".into() };
        let s = describe_verdict(&v);
        assert!(s.contains("主机密钥不一致"));
        assert!(!s.contains("secret"));
    }

    #[test]
    fn failure_display_is_chinese_and_sanitized() {
        let f = SshFailure::HostKeyMismatch {
            role: Role::Target,
            host: "10.0.0.1".into(),
            port: 22,
            expected: "SHA256:a".into(),
            actual: "SHA256:b".into(),
            name: None,
        };
        let s = f.to_string();
        assert!(s.contains("主机密钥校验失败"), "{s}");
        assert!(s.contains("10.0.0.1:22"));
        assert_eq!(SshFailure::KeepaliveTimeout.to_string(), "保活超时");
        assert_eq!(SshFailure::InactivityTimeout.to_string(), "空闲超时");
        assert_eq!(SshFailure::ConnectionClosed.to_string(), "连接已关闭");
        assert_eq!(SshFailure::Cancelled.to_string(), "已取消");
        let other = SshFailure::Other("bad\n\x1b[31mthing".into());
        let shown = other.to_string();
        assert!(!shown.contains('\n') && !shown.contains('\x1b'), "{shown:?}");
        assert!(SshFailure::Auth("denied".into()).to_string().contains("认证失败"));
        assert!(SshFailure::Timeout { phase: "SSH 握手".into() }.to_string().contains("超时"));
        assert!(SshFailure::Proxy("refused".into()).to_string().contains("代理"));
    }

    #[test]
    fn credential_answer_debug_masks_secret() {
        let a = CredentialAnswer { username: Some("u".into()), secret: Zeroizing::new("topsecret".into()) };
        let dbg = format!("{a:?}");
        assert!(!dbg.contains("topsecret"), "{dbg}");
        assert!(dbg.contains("***"));
    }

    #[tokio::test]
    async fn attempt_terminator_fires_only_once() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let t = AttemptTerminator::new(3, 1, tx);
        assert!(t.fire(SshFailure::ConnectionClosed));
        assert!(!t.fire(SshFailure::Cancelled));
        assert!(matches!(
            rx.recv().await,
            Some(SshEvent::Disconnected { session_id: 3, attempt: 1, reason: SshFailure::ConnectionClosed })
        ));
        assert!(rx.try_recv().is_err());
    }

    fn test_host(port: u16) -> HostConfig {
        let mut h = HostConfig::new("h", "test", "127.0.0.1");
        h.port = port;
        h.username = "root".into();
        h.auth = AuthKind::Key;
        h
    }

    fn test_req(port: u16) -> ConnectRequest {
        ConnectRequest {
            host: test_host(port),
            password: None,
            key_passphrase: None,
            jump: None,
            proxy: None,
            cols: 80,
            rows: 24,
        }
    }

    fn test_opts(
        tx: mpsc::UnboundedSender<SshEvent>,
        timeout: Duration,
        cancel: Option<CancelHandle>,
    ) -> ConnectOptions {
        ConnectOptions {
            session_id: 1,
            attempt: 1,
            role: Role::Target,
            known_fingerprint: None,
            connect_timeout: timeout,
            keepalive_interval_secs: 30,
            keepalive_max_misses: 3,
            events: tx,
            cancel,
        }
    }

    /// 服务器 accept 后发 banner 并卡住 kex；返回 server 端观察者任务。
    async fn stalled_kex_server() -> (u16, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            // 读取客户端 banner（可读到），然后发送服务器 banner 并停住不回 kex。
            let mut buf = [0u8; 128];
            let _ = sock.read(&mut buf).await;
            let _ = sock.write_all(b"SSH-2.0-wtui-test-server\r\n").await;
            // 持续读到 EOF / 错误，证明客户端关闭了连接（含内部 russh 任务退出）。
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            loop {
                let mut b = [0u8; 256];
                match tokio::time::timeout_at(deadline, sock.read(&mut b)).await {
                    Ok(Ok(0)) | Ok(Err(_)) => break,
                    Ok(Ok(_)) => continue,
                    Err(_) => {
                        // 超时视为失败：用返回的连接仍开放来让测试断言失败。
                        // 通过写入一个标记到控制台不可靠，这里直接返回；测试另外检查服务器任务完成。
                        return;
                    }
                }
            }
        });
        (port, handle)
    }

    #[tokio::test]
    async fn tcp_accept_without_banner_times_out_and_closes_socket() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (accepted_tx, accepted_rx) = oneshot::channel::<()>();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let _ = accepted_tx.send(());
            let mut buf = [0u8; 512];
            // 先读掉客户端 banner。
            let _ = sock.read(&mut buf).await;
            // 不再发送任何数据，应观察到客户端在超时后关闭连接。
            loop {
                match tokio::time::timeout(Duration::from_secs(5), sock.read(&mut buf)).await {
                    Ok(Ok(0)) | Ok(Err(_)) => break,
                    Ok(Ok(_)) => continue,
                    Err(_) => break, // 也可能是内部任务被测试超时前释放；由下面断言区分
                }
            }
        });
        let (tx, mut rx) = mpsc::unbounded_channel();
        let start = Instant::now();
        let err = connect_with_options(test_req(port), test_opts(tx, Duration::from_millis(250), None))
            .await
            .expect_err("无 banner 应超时");
        assert!(matches!(err, SshFailure::Timeout { .. }), "实际错误：{err:?}");
        assert!(start.elapsed() < Duration::from_secs(3), "超时过久：{:?}", start.elapsed());
        let _ = tokio::time::timeout(Duration::from_secs(3), accepted_rx).await;
        tokio::time::timeout(Duration::from_secs(3), server).await.expect("服务端应观察到连接关闭").unwrap();
        // 终态事件恰好一次。
        let mut disc = 0;
        while let Ok(ev) = rx.try_recv() {
            if matches!(ev, SshEvent::Disconnected { .. }) {
                disc += 1;
            }
        }
        assert_eq!(disc, 1);
    }

    #[tokio::test]
    async fn stalled_kex_after_banner_times_out_and_closes_socket() {
        let (port, server) = stalled_kex_server().await;
        let (tx, mut rx) = mpsc::unbounded_channel();
        let err = connect_with_options(test_req(port), test_opts(tx, Duration::from_millis(300), None))
            .await
            .expect_err("卡住 kex 应超时");
        assert!(matches!(err, SshFailure::Timeout { .. }), "实际错误：{err:?}");
        tokio::time::timeout(Duration::from_secs(3), server)
            .await
            .expect("russh 内部任务应在超时后退出并关闭 socket")
            .unwrap();
        let mut disc = 0;
        while let Ok(ev) = rx.try_recv() {
            if matches!(ev, SshEvent::Disconnected { .. }) {
                disc += 1;
            }
        }
        assert_eq!(disc, 1);
    }

    #[tokio::test]
    async fn stalled_kex_cancellation_closes_socket_and_exits_internal_task() {
        let (port, server) = stalled_kex_server().await;
        let (tx, mut rx) = mpsc::unbounded_channel();
        let cancel = CancelHandle::new();
        let cancel_task = cancel.clone();
        let connector = tokio::spawn(async move {
            let opts = test_opts(tx, Duration::from_secs(10), Some(cancel_task));
            connect_with_options(test_req(port), opts).await
        });
        // 等服务器已收到 banner（稍等片刻），再触发取消。
        tokio::time::sleep(Duration::from_millis(150)).await;
        cancel.cancel();
        let err = tokio::time::timeout(Duration::from_secs(3), connector)
            .await
            .expect("取消应尽快结束连接 future")
            .unwrap()
            .expect_err("取消应失败");
        assert_eq!(err, SshFailure::Cancelled);
        tokio::time::timeout(Duration::from_secs(3), server)
            .await
            .expect("russh 内部任务应在取消后退出并关闭 socket")
            .unwrap();
        let mut disc = 0;
        while let Ok(ev) = rx.try_recv() {
            if matches!(ev, SshEvent::Disconnected { .. }) {
                disc += 1;
            }
        }
        assert_eq!(disc, 1);
    }

    #[tokio::test]
    async fn credential_request_has_no_hard_timeout_and_cancels_on_drop() {
        // 直接验证 request_credential 在收到答复前一直等待，取消后返回 Cancelled。
        let (tx, _rx) = mpsc::unbounded_channel();
        let terminator = AttemptTerminator::new(1, 1, tx.clone());
        let ctx = StreamConnectCtx {
            session_id: 1,
            attempt: 1,
            role: Role::Target,
            cols: 80,
            rows: 24,
            events: tx,
            terminator,
            cancel: CancelHandle::new(),
            shared: Arc::new(StdMutex::new(HostKeyState::default())),
            password: None,
            key_passphrase: None,
            connect_timeout: Duration::from_secs(1),
        };
        // 收到事件后取消，应立刻返回 Cancelled（不等待 300 秒）。
        let cancel = ctx.cancel.clone();
        let host = test_host(22);
        let requester =
            tokio::spawn(
                async move { request_credential(&ctx, &host, CredentialKind::Password, None).await },
            );
        tokio::time::sleep(Duration::from_millis(50)).await;
        cancel.cancel();
        let res = tokio::time::timeout(Duration::from_secs(1), requester).await.expect("应快速取消").unwrap();
        assert_eq!(res.unwrap_err(), SshFailure::Cancelled);
    }

    #[test]
    fn keepalive_client_config_mapping() {
        let on = build_client_config(5, 0);
        assert_eq!(on.keepalive_interval, Some(Duration::from_secs(5)));
        assert_eq!(on.keepalive_max, 1, "max_misses 下限为 1");
        assert_eq!(on.inactivity_timeout, None, "开启保活时关闭空闲超时");
        let on2 = build_client_config(30, 4);
        assert_eq!(on2.keepalive_interval, Some(Duration::from_secs(30)));
        assert_eq!(on2.keepalive_max, 4);
        let off = build_client_config(0, 3);
        assert_eq!(off.keepalive_interval, None, "interval=0 关闭保活");
        assert_eq!(off.inactivity_timeout, Some(Duration::from_secs(600)));
        assert_eq!(off.keepalive_max, 3);
    }

    #[test]
    fn failure_auto_reconnectable_classification() {
        assert!(SshFailure::ConnectionClosed.is_auto_reconnectable());
        assert!(SshFailure::KeepaliveTimeout.is_auto_reconnectable());
        assert!(SshFailure::Timeout { phase: "TCP".into() }.is_auto_reconnectable());
        assert!(SshFailure::Connect("refused".into()).is_auto_reconnectable());
        assert!(!SshFailure::Auth("bad".into()).is_auto_reconnectable());
        assert!(!SshFailure::Proxy("407".into()).is_auto_reconnectable());
        assert!(!SshFailure::Cancelled.is_auto_reconnectable());
        assert!(!SshFailure::HostKeyMismatch {
            role: Role::Target,
            host: "h".into(),
            port: 22,
            expected: "a".into(),
            actual: "b".into(),
            name: None,
        }
        .is_auto_reconnectable());
        assert!(!SshFailure::Other("跳板机配置错误".into()).is_auto_reconnectable());
    }

    #[tokio::test]
    async fn handler_disconnect_maps_keepalive_and_inactivity_timeouts() {
        for (err, expected) in [
            (russh::Error::KeepaliveTimeout, SshFailure::KeepaliveTimeout),
            (russh::Error::InactivityTimeout, SshFailure::InactivityTimeout),
        ] {
            let (tx, mut rx) = mpsc::unbounded_channel();
            let shared = Arc::new(StdMutex::new(HostKeyState::default()));
            let terminator = AttemptTerminator::new(7, 2, tx);
            let armed = Arc::new(AtomicBool::new(true));
            let registry = Arc::new(StdMutex::new(ForwardRegistry::new()));
            let mut handler =
                ClientHandler::new(shared, registry, 7, 2, Role::Target, "h".into(), 22, terminator, armed);
            let res = client::Handler::disconnected(&mut handler, DisconnectReason::Error(err)).await;
            assert!(res.is_err());
            match rx.try_recv() {
                Ok(SshEvent::Disconnected { session_id, attempt, reason }) => {
                    assert_eq!((session_id, attempt), (7, 2));
                    assert_eq!(reason, expected);
                }
                other => panic!("应发送映射后的 Disconnected：{other:?}"),
            }
        }
    }

    #[test]
    fn auth_rejection_classification_covers_target_jump_password_passphrase_key() {
        let pw = SshFailure::Auth("目标主机密码被拒：用户 root 被 host 拒绝".into());
        assert_eq!(pw.auth_reject_kind(), Some(AuthRejectKind::Password));
        assert_eq!(pw.auth_reject_role(), Some(Role::Target));
        assert!(pw.auth_reject_kind().unwrap().can_reenter_secret());

        let kp = SshFailure::Auth("跳板机私钥口令被拒：无法用该口令读取私钥".into());
        assert_eq!(kp.auth_reject_kind(), Some(AuthRejectKind::KeyPassphrase));
        assert_eq!(kp.auth_reject_role(), Some(Role::Jump));
        assert!(kp.auth_reject_kind().unwrap().can_reenter_secret());

        let key = SshFailure::Auth("目标主机公钥被拒：root@host 拒绝了该密钥".into());
        assert_eq!(key.auth_reject_kind(), Some(AuthRejectKind::PublicKey));
        assert!(!key.auth_reject_kind().unwrap().can_reenter_secret());
        assert!(key.to_string().contains("认证失败"));

        assert_eq!(SshFailure::ConnectionClosed.auth_reject_kind(), None);
        assert_eq!(SshFailure::Proxy("407".into()).auth_reject_kind(), None);
    }
}
