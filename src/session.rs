//! 会话记录、状态机与凭据模型。
//!
//! `SshSession` 只持有传输层对象（SSH 通道写半边、客户端句柄等）；终端状态
//! [`TerminalState`] 统一由 [`SessionRecord`] 持有，这样断开/失败后仍能保留历史内容
//! 并以只读方式显示。

use zeroize::Zeroizing;

use crate::config::HostConfig;
use crate::ssh::{CancelHandle, JumpHandle, SshFailure, SshSession};
use crate::term::TerminalState;

/// 会话唯一 id（单调递增，永不复用）。
pub type SessionId = u64;

/// 会话生命周期状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    /// 已创建记录，等待连接任务开始。
    Pending,
    /// 已开始认证或等待用户提供凭据。
    Authenticating,
    /// 已就绪，可交互。
    Connected,
    /// 等待自动重连（R2 实现；阶段 0 仅保留状态）。
    Reconnecting,
    /// 用户主动断开，保留记录与终端内容（只读）。
    Disconnected,
    /// 非主动断开或连接失败，保留记录与错误原因。
    Failed,
}

impl SessionState {
    /// 中文状态名。
    pub fn label(self) -> &'static str {
        match self {
            SessionState::Pending => "连接中",
            SessionState::Authenticating => "等待认证",
            SessionState::Connected => "已连接",
            SessionState::Reconnecting => "重连中",
            SessionState::Disconnected => "已断开",
            SessionState::Failed => "连接失败",
        }
    }

    /// 是否是需要计入退出确认的活动状态（连接中 / 待认证 / 已连接 / 重连中）。
    pub fn is_active_for_quit(self) -> bool {
        matches!(
            self,
            SessionState::Pending
                | SessionState::Authenticating
                | SessionState::Connected
                | SessionState::Reconnecting
        )
    }
}

/// 本次会话已获得/选择的凭据（仅内存保存，字段为 `Zeroizing`）。
#[derive(Default, Clone)]
pub struct SessionCreds {
    pub password: Option<Zeroizing<String>>,
    pub key_passphrase: Option<Zeroizing<String>>,
    pub jump_password: Option<Zeroizing<String>>,
    pub jump_key_passphrase: Option<Zeroizing<String>>,
    pub proxy_user: Option<String>,
    pub proxy_password: Option<Zeroizing<String>>,
}

impl std::fmt::Debug for SessionCreds {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionCreds")
            .field("password", &self.password.as_ref().map(|_| "***"))
            .field("key_passphrase", &self.key_passphrase.as_ref().map(|_| "***"))
            .field("jump_password", &self.jump_password.as_ref().map(|_| "***"))
            .field("jump_key_passphrase", &self.jump_key_passphrase.as_ref().map(|_| "***"))
            .field("proxy_user", &self.proxy_user)
            .field("proxy_password", &self.proxy_password.as_ref().map(|_| "***"))
            .finish()
    }
}

/// 会话传输连接。只有 [`SessionConn::Live`] 持有活动的 SSH 传输对象。
pub enum SessionConn {
    Pending,
    Authenticating,
    Reconnecting,
    Live { session: Box<SshSession>, jump: Option<JumpHandle> },
    Disconnected,
    Failed,
}

impl std::fmt::Debug for SessionConn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SessionConn::Pending => f.write_str("Pending"),
            SessionConn::Authenticating => f.write_str("Authenticating"),
            SessionConn::Reconnecting => f.write_str("Reconnecting"),
            SessionConn::Live { session, jump } => {
                f.debug_struct("Live").field("session", session).field("has_jump", &jump.is_some()).finish()
            }
            SessionConn::Disconnected => f.write_str("Disconnected"),
            SessionConn::Failed => f.write_str("Failed"),
        }
    }
}

/// 一个会话的完整记录。
pub struct SessionRecord {
    pub id: SessionId,
    pub host_id: String,
    pub host_label: String,
    /// 连接时使用的主机配置快照（含凭据用户名解析结果）。
    pub host: HostConfig,
    /// 连接时使用的跳板机配置快照（阶段 1：单跳；重连时复用同一快照）。
    pub jump_host: Option<HostConfig>,
    pub state: SessionState,
    /// 第几次连接尝试：首次为 1，每次重连 +1。
    pub attempt: u32,
    pub conn: SessionConn,
    /// 终端状态（创建记录即初始化；断开/失败后保留）。
    pub term: TerminalState,
    /// 本会话凭据（仅内存，Zeroizing）。
    pub creds: SessionCreds,
    pub last_error: Option<SshFailure>,
    /// 用户主动关闭（X / 退出），用于忽略主动关闭产生的错误状态。
    pub user_closed: bool,
    /// 当前连接/重连/会话任务的取消句柄（AbortHandle）。
    pub cancel: Option<tokio::task::AbortHandle>,
    /// 底层 GuardedStream 的取消句柄（取消时唤醒并关闭 socket）。
    pub connect_cancel: Option<CancelHandle>,
    /// 本轮连续自动重连已使用次数（手动 R 成功/发起时重置为 0）。
    pub auto_reconnect_attempts: u32,
    /// 自动重连成功后是否需要重新打开 SFTP（断开前 SFTP 面板属于该会话）。
    pub reload_sftp_after_reconnect: bool,
    /// R7：该 SessionId 是否已因“信任主机密钥更新”重连过一次（再次 mismatch 不再弹框）。
    pub host_key_trust_reconnected: bool,
    /// R7：自动锁定清空会话凭据后置位（重连需要重新提示凭据）。
    pub creds_cleared_by_lock: bool,
}

impl std::fmt::Debug for SessionRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionRecord")
            .field("id", &self.id)
            .field("host_id", &self.host_id)
            .field("host_label", &self.host_label)
            .field("state", &self.state)
            .field("attempt", &self.attempt)
            .field("conn", &self.conn)
            .field("term", &self.term)
            .field("creds", &self.creds)
            .field("last_error", &self.last_error)
            .field("user_closed", &self.user_closed)
            .field("auto_reconnect_attempts", &self.auto_reconnect_attempts)
            .finish()
    }
}

impl SessionRecord {
    /// 创建处于 Pending 状态的会话记录（同时建立一个空终端）。
    pub fn new(id: SessionId, host: HostConfig, cols: u16, rows: u16) -> Self {
        let host_id = host.id.clone();
        let host_label = if host.name.trim().is_empty() { host.host.clone() } else { host.name.clone() };
        Self {
            id,
            host_id,
            host_label,
            host,
            jump_host: None,
            state: SessionState::Pending,
            attempt: 1,
            conn: SessionConn::Pending,
            term: TerminalState::new(cols.max(2), rows.max(1)),
            creds: SessionCreds::default(),
            last_error: None,
            user_closed: false,
            cancel: None,
            connect_cancel: None,
            auto_reconnect_attempts: 0,
            reload_sftp_after_reconnect: false,
            host_key_trust_reconnected: false,
            creds_cleared_by_lock: false,
        }
    }

    /// 当前活动的 SSH 传输（仅在 Live 时存在）。
    pub fn live(&self) -> Option<&SshSession> {
        match &self.conn {
            SessionConn::Live { session, .. } => Some(session),
            _ => None,
        }
    }

    /// 当前活动的 SSH 传输（可变）。
    pub fn live_mut(&mut self) -> Option<&mut SshSession> {
        match &mut self.conn {
            SessionConn::Live { session, .. } => Some(session),
            _ => None,
        }
    }

    /// 是否处于 Live 且可交互状态。
    pub fn is_connected(&self) -> bool {
        self.state == SessionState::Connected && self.live().is_some()
    }

    /// 标记开始认证（从 Pending/Reconnecting 进入 Authenticating）。
    pub fn mark_authenticating(&mut self) {
        if matches!(self.state, SessionState::Pending | SessionState::Reconnecting) {
            self.state = SessionState::Authenticating;
            self.conn = SessionConn::Authenticating;
        }
    }

    /// 连接任务成功返回后挂上 Live 传输并进入 Connected。
    ///
    /// 重连时新 attempt 的终端已在 [`Self::start_new_attempt`] 中清空并重建；
    /// 这里不再二次清空，避免丢弃 Ready 之前已经到达的首屏输出。
    pub fn attach_live(&mut self, session: Box<SshSession>, jump: Option<JumpHandle>) {
        self.state = SessionState::Connected;
        self.conn = SessionConn::Live { session, jump };
        self.last_error = None;
        self.user_closed = false;
        self.cancel = None;
        self.connect_cancel = None;
    }

    /// 进入重连状态。
    pub fn mark_reconnecting(&mut self) {
        self.state = SessionState::Reconnecting;
        self.conn = SessionConn::Reconnecting;
        self.last_error = None;
        self.cancel = None;
        self.connect_cancel = None;
    }

    /// 自动重连：attempt+1、清空终端并同步窗口尺寸、进入 Reconnecting 等待延迟重试。
    pub fn begin_auto_reconnect(&mut self, cols: u16, rows: u16) {
        self.attempt = self.attempt.saturating_add(1);
        self.state = SessionState::Reconnecting;
        self.conn = SessionConn::Reconnecting;
        self.last_error = None;
        self.user_closed = false;
        self.cancel = None;
        self.connect_cancel = None;
        self.reset_term(cols, rows);
    }

    /// 延迟结束后真正开始新的连接尝试（Reconnecting → Pending）。
    pub fn begin_auto_reconnect_connect(&mut self) {
        if self.state == SessionState::Reconnecting {
            self.state = SessionState::Pending;
            self.conn = SessionConn::Pending;
        }
    }

    /// 主动断开：保留终端内容，丢弃传输对象。
    pub fn mark_disconnected(&mut self, reason: Option<SshFailure>) {
        self.state = SessionState::Disconnected;
        self.conn = SessionConn::Disconnected;
        self.last_error = reason;
        self.cancel = None;
        self.connect_cancel = None;
    }

    /// 非主动断开 / 连接失败：保留终端内容与错误原因。
    pub fn mark_failed(&mut self, reason: SshFailure) {
        self.state = SessionState::Failed;
        self.conn = SessionConn::Failed;
        self.last_error = Some(reason);
        self.cancel = None;
        self.connect_cancel = None;
    }

    /// 清空终端内容并同步尺寸（手动重连新 attempt 使用）。
    pub fn reset_term(&mut self, cols: u16, rows: u16) {
        self.term = TerminalState::new(cols.max(2), rows.max(1));
    }

    /// 开始新的重连 attempt（attempt+1、清空终端、回到 Pending；手动 R 重置自动计数）。
    pub fn start_new_attempt(&mut self, cols: u16, rows: u16) {
        self.attempt = self.attempt.saturating_add(1);
        self.state = SessionState::Pending;
        self.conn = SessionConn::Pending;
        self.last_error = None;
        self.user_closed = false;
        self.cancel = None;
        self.connect_cancel = None;
        self.auto_reconnect_attempts = 0;
        self.reload_sftp_after_reconnect = false;
        self.reset_term(cols, rows);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host() -> HostConfig {
        let mut h = HostConfig::new("h1", "alpha", "10.0.0.1");
        h.username = "root".into();
        h
    }

    #[test]
    fn record_starts_pending_with_term_and_defaults() {
        let r = SessionRecord::new(7, host(), 80, 24);
        assert_eq!(r.id, 7);
        assert_eq!(r.host_id, "h1");
        assert_eq!(r.host_label, "alpha");
        assert_eq!(r.state, SessionState::Pending);
        assert_eq!(r.attempt, 1);
        assert!(matches!(r.conn, SessionConn::Pending));
        assert!(r.term.is_empty());
        assert_eq!(r.term.size(), (80, 24));
        assert!(!r.user_closed);
        assert!(r.last_error.is_none());
        assert!(r.live().is_none());
    }

    #[test]
    fn creds_debug_never_prints_secrets() {
        let creds = SessionCreds {
            password: Some(Zeroizing::new("pw-secret".into())),
            key_passphrase: Some(Zeroizing::new("kp-secret".into())),
            jump_password: Some(Zeroizing::new("jpw-secret".into())),
            jump_key_passphrase: Some(Zeroizing::new("jkp-secret".into())),
            proxy_user: Some("proxyuser".into()),
            proxy_password: Some(Zeroizing::new("proxy-secret".into())),
        };
        let dbg = format!("{creds:?}");
        assert!(!dbg.contains("pw-secret"));
        assert!(!dbg.contains("kp-secret"));
        assert!(!dbg.contains("jpw-secret"));
        assert!(!dbg.contains("jkp-secret"));
        assert!(!dbg.contains("proxy-secret"));
        assert!(dbg.contains("***"));
    }

    #[test]
    fn active_states_match_quit_confirmation_rule() {
        assert!(SessionState::Pending.is_active_for_quit());
        assert!(SessionState::Authenticating.is_active_for_quit());
        assert!(SessionState::Connected.is_active_for_quit());
        assert!(SessionState::Reconnecting.is_active_for_quit());
        assert!(!SessionState::Disconnected.is_active_for_quit());
        assert!(!SessionState::Failed.is_active_for_quit());

        let mut r = SessionRecord::new(1, host(), 80, 24);
        r.mark_authenticating();
        assert_eq!(r.state, SessionState::Authenticating);
        r.mark_failed(SshFailure::ConnectionClosed);
        assert_eq!(r.state, SessionState::Failed);
        assert!(r.last_error.is_some());
        r.mark_disconnected(Some(SshFailure::Cancelled));
        assert_eq!(r.state, SessionState::Disconnected);
    }
}
