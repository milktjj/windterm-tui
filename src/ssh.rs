//! SSH 连接、认证与主机密钥管理。
//!
//! 使用 `russh` 实现客户端：
//! * 认证方式：公钥（可选口令）、密码；
//! * 主机密钥：**TOFU**（首次连接记录指纹，之后不一致则拒绝并告警）；
//! * 远端输出通过 `mpsc` 通道送到 UI 线程，由 [`crate::term::TerminalState`] 解析。

use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use anyhow::Result;
use russh::client::Msg;
use russh::client::{self, Handle};
use russh::keys::{load_secret_key, HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use russh::Channel;
use tokio::io::AsyncReadExt;
use tokio::sync::{mpsc, oneshot, Mutex};

use crate::config::{AuthKind, HostConfig};
use crate::term::TerminalState;

/// SSH 事件（从后台任务发回 UI 线程）。
#[derive(Debug)]
pub enum SshEvent {
    /// 连接成功，会话已建立。
    Ready { session: Box<SshSession> },
    /// 连接失败。
    ConnectFailed { session: usize, message: String },
    /// 远端输出。
    Output { session: usize, data: Vec<u8> },
    /// 连接成功。
    Connected { session: usize },
    /// 会话结束。
    Closed { session: usize },
    /// 出错。
    Error { session: usize, message: String },
    /// 协议层需要密码：请用户从已保存凭据中选择。
    NeedCredential { host_id: String, reply: oneshot::Sender<Option<CredentialReply>> },
}

/// 用户在凭据选择弹窗里选定（或手动输入）的认证答复。
///
/// `username` 非空时优先于主机配置的用户名（命名凭证自带用户名）；
/// `password` 为实际密码。`Debug` 实现绝不输出密码明文。
#[derive(Clone, Default, PartialEq, Eq)]
pub struct CredentialReply {
    pub username: Option<String>,
    pub password: Option<String>,
}

impl std::fmt::Debug for CredentialReply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CredentialReply")
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "***"))
            .finish()
    }
}

/// SSH 错误。
#[derive(Debug, thiserror::Error)]
pub enum SshError {
    #[error("网络错误: {0}")]
    Network(String),
    #[error("认证失败: {0}")]
    AuthFailed(String),
    #[error("主机密钥校验失败（期望 {expected}，实际 {actual}），已拒绝连接")]
    HostKeyMismatch { expected: String, actual: String },
    #[error("连接被取消")]
    Cancelled,
    #[error("{0}")]
    Other(String),
}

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

/// 计算主机密钥指纹（SHA256）。
pub fn fingerprint(key: &PublicKeyOrCertificate) -> String {
    match key {
        PublicKeyOrCertificate::PublicKey { key, .. } => key.fingerprint(HashAlg::Sha256).to_string(),
        PublicKeyOrCertificate::Certificate(cert) => {
            cert.public_key().fingerprint(HashAlg::Sha256).to_string()
        }
    }
}

/// SSH 客户端事件处理器。
pub struct ClientHandler {
    shared: Arc<StdMutex<HostKeyState>>,
}

impl ClientHandler {
    pub fn new(shared: Arc<StdMutex<HostKeyState>>) -> Self {
        Self { shared }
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

impl std::fmt::Debug for SshSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SshSession")
            .field("id", &self.id)
            .field("host", &self.host.name)
            .field("alive", &self.alive)
            .finish()
    }
}

/// 连接请求。
#[derive(Clone)]
pub struct ConnectRequest {
    pub host: HostConfig,
    /// 已知密码（用户已从凭据库选择）。
    pub password: Option<String>,
    /// 私钥口令。
    pub key_passphrase: Option<String>,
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
            .field("cols", &self.cols)
            .field("rows", &self.rows)
            .finish()
    }
}

/// 一个已建立的 SSH 会话。
pub struct SshSession {
    /// 会话 id（在 App 内唯一）。
    pub id: usize,
    /// 主机配置。
    pub host: HostConfig,
    /// 终端状态。
    pub term: TerminalState,
    /// 写半边。
    writer: russh::ChannelWriteHalf<Msg>,
    /// SSH 客户端句柄（用于在同一连接上开 SFTP 通道）。
    pub handle: Arc<Mutex<Handle<ClientHandler>>>,
    /// 连接是否仍然可用。
    pub alive: bool,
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
            .map_err(|e| SshError::Other(format!("发送数据失败: {e}")))?;
        Ok(())
    }

    /// 通知远端窗口尺寸变化。
    pub async fn resize(&self, cols: u16, rows: u16) -> Result<()> {
        self.writer
            .window_change(cols as u32, rows as u32, 0, 0)
            .await
            .map_err(|e| SshError::Other(format!("发送窗口大小失败: {e}")))?;
        Ok(())
    }

    /// 关闭会话。
    pub async fn close(&self) {
        let _ = self.writer.eof().await;
        let _ = self.writer.close().await;
    }
}

/// 连接到远端并打开一个带 PTY 的 shell。
///
/// 当既没有可用私钥、也没有预先提供密码时，会通过 `events` 发出
/// [`SshEvent::NeedCredential`]，等待用户从已保存凭据中选择。
pub async fn connect(
    req: ConnectRequest,
    known_fingerprint: Option<String>,
    events: mpsc::UnboundedSender<SshEvent>,
    session_id: usize,
) -> Result<SshSession, SshError> {
    let host = req.host.clone();
    let shared =
        Arc::new(StdMutex::new(HostKeyState { expected: known_fingerprint, presented: None, verdict: None }));

    let config =
        Arc::new(client::Config { inactivity_timeout: Some(Duration::from_secs(600)), ..Default::default() });

    let handler = ClientHandler::new(shared.clone());
    let addr = (host.host.clone(), host.port);
    let connect_result = client::connect(config, addr, handler).await;

    // 主机密钥校验：无论连接成功与否都要检查结论。
    {
        let state = shared.lock().unwrap();
        if let Some(HostKeyVerdict::Mismatch { expected, actual }) = state.verdict.clone() {
            return Err(SshError::HostKeyMismatch { expected, actual });
        }
    }

    let mut handle: Handle<ClientHandler> =
        connect_result.map_err(|e| SshError::Network(format!("无法连接到 {}: {}", host.target(), e)))?;

    // 认证：先尝试公钥，再尝试密码。
    let mut password = req.password.clone();
    let mut authenticated = false;

    if host.auth != AuthKind::Password {
        if let Some(key_path) = host.private_key_path.as_ref() {
            let path = expand_tilde(key_path);
            match load_secret_key(&path, req.key_passphrase.as_deref()) {
                Ok(key) => {
                    let hash = handle.best_supported_rsa_hash().await.ok().flatten().flatten();
                    let auth = handle
                        .authenticate_publickey(
                            host.username.clone(),
                            PrivateKeyWithHashAlg::new(Arc::new(key), hash),
                        )
                        .await
                        .map_err(|e| SshError::Network(format!("公钥认证失败: {e}")))?;
                    authenticated = auth.success();
                }
                Err(e) => {
                    if host.auth == AuthKind::Key {
                        return Err(SshError::Other(format!("无法读取私钥 {}: {}", path.display(), e)));
                    }
                    // KeyOrPassword：私钥读不了就退回密码。
                }
            }
        } else if host.auth == AuthKind::Key {
            return Err(SshError::Other("该主机配置为私钥认证，但没有设置私钥路径".into()));
        }
    }

    let mut auth_username = host.username.clone();
    if !authenticated {
        // 只配置了私钥的主机：公钥失败就直接报错，不再索要密码。
        if host.auth == AuthKind::Key && password.is_none() {
            return Err(SshError::AuthFailed(format!(
                "私钥认证失败：{}@{} 拒绝了该密钥",
                host.username, host.host
            )));
        }
        if password.is_none() {
            // 协议层需要密码：让用户从已保存凭据中选择。
            let (tx, rx) = oneshot::channel();
            if events.send(SshEvent::NeedCredential { host_id: host.id.clone(), reply: tx }).is_err() {
                return Err(SshError::Cancelled);
            }
            // 最多等待 5 分钟，避免任务永久挂起。
            password = match tokio::time::timeout(Duration::from_secs(300), rx).await {
                Ok(Ok(Some(reply))) => {
                    // 命名凭证的用户名（非空时）优先于主机配置的用户名。
                    if let Some(user) = reply.username.filter(|u| !u.trim().is_empty()) {
                        auth_username = user;
                    }
                    reply.password
                }
                Ok(Ok(None)) => None,
                _ => None,
            };
            if password.is_none() {
                return Err(SshError::Cancelled);
            }
        }
        let auth = handle
            .authenticate_password(auth_username.clone(), password.clone().unwrap_or_default())
            .await
            .map_err(|e| SshError::Network(format!("密码认证失败: {e}")))?;
        if !auth.success() {
            return Err(SshError::AuthFailed(format!("用户 {} 的密码被 {} 拒绝", auth_username, host.host)));
        }
    }

    // 打开会话通道，申请 PTY 并启动 shell。
    let channel: Channel<Msg> = handle
        .channel_open_session()
        .await
        .map_err(|e| SshError::Network(format!("无法打开会话通道: {e}")))?;

    channel
        .request_pty(true, "xterm-256color", req.cols as u32, req.rows as u32, 0, 0, &[])
        .await
        .map_err(|e| SshError::Network(format!("申请 PTY 失败: {e}")))?;

    channel.request_shell(true).await.map_err(|e| SshError::Network(format!("启动 shell 失败: {e}")))?;

    let (mut read_half, writer) = channel.split();

    // 后台读取远端输出。
    let reader_events = events.clone();
    tokio::spawn(async move {
        let mut reader = read_half.make_reader();
        let mut buf = vec![0u8; 8192];
        loop {
            let n = match reader.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) => {
                    let _ = reader_events.send(SshEvent::Error {
                        session: session_id,
                        message: format!("读取远端数据失败: {e}"),
                    });
                    break;
                }
            };
            if reader_events.send(SshEvent::Output { session: session_id, data: buf[..n].to_vec() }).is_err()
            {
                break;
            }
        }
        let _ = reader_events.send(SshEvent::Closed { session: session_id });
    });

    let _ = events.send(SshEvent::Connected { session: session_id });

    Ok(SshSession {
        id: session_id,
        host,
        term: TerminalState::new(req.cols, req.rows),
        writer,
        handle: Arc::new(Mutex::new(handle)),
        alive: true,
    })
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
            .map_err(|e| SshError::Network(format!("无法打开 SFTP 通道: {e}")))?
    };
    channel
        .request_subsystem(true, "sftp")
        .await
        .map_err(|e| SshError::Network(format!("无法启动 sftp 子系统: {e}")))?;
    let stream = channel.into_stream();
    russh_sftp::client::SftpSession::new(stream)
        .await
        .map_err(|e| SshError::Other(format!("SFTP 握手失败: {e}")))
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
}
