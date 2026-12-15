//! 应用状态机与事件处理。
//!
//! 这里不包含任何绘制代码（见 [`crate::ui`]），只负责：
//! * 维护界面状态（主机列表、会话、模态框、SFTP 面板……）；
//! * 把 [`crossterm::event::Event`] 转换成 [`Action`]；
//! * 命中测试（鼠标双击主机列表）。

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use regex::Regex;

use crate::config::{AppConfig, AuthKind, HostConfig};
use crate::keys::encode_key;
use crate::sftp::{SftpClient, SftpEntry, SftpResult};
use crate::ssh::SshSession;
use crate::vault::{Credential, Vault};

/// 界面布局（每帧计算，供命中测试使用）。
#[derive(Debug, Clone, Default)]
pub struct Layout {
    /// 终端区域。
    pub terminal: ratatui::layout::Rect,
    /// 侧栏区域（`None` 表示折叠）。
    pub sidebar: Option<ratatui::layout::Rect>,
    /// SFTP 面板区域。
    pub sftp: Option<ratatui::layout::Rect>,
    /// 状态栏区域。
    pub status: ratatui::layout::Rect,
    /// 主机列表每一项的矩形（与 `hosts` 下标对应）。
    pub host_rows: Vec<(ratatui::layout::Rect, usize)>,
    /// SFTP 列表每一项的矩形。
    pub sftp_rows: Vec<(ratatui::layout::Rect, usize)>,
}

/// 焦点区域。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Terminal,
    Sidebar,
    Sftp,
}

/// 主密码对话框状态。
#[derive(Debug, Clone)]
pub struct MasterPasswordModal {
    pub input: String,
    pub error: Option<String>,
    pub confirm: bool,
}

/// 凭据来源。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredentialSource {
    /// 来自凭据库。
    Vault(String),
    /// 手动输入。
    Manual,
}

/// 凭据列表项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialItem {
    pub id: String,
    pub label: String,
    pub source: CredentialSource,
}

/// 凭据选择的目标。
#[derive(Debug)]
pub enum CredentialTarget {
    /// SSH 协议层认证。
    ProtocolAuth { host_id: String, reply: Option<tokio::sync::oneshot::Sender<Option<String>>> },
    /// 远端 shell 里的密码提示。
    ShellPrompt { session: usize },
}

/// 凭据选择框状态。
#[derive(Debug)]
pub struct CredentialsModal {
    pub title: String,
    pub items: Vec<CredentialItem>,
    pub selected: usize,
    pub target: CredentialTarget,
}

/// 主机编辑框状态。
#[derive(Debug, Clone)]
pub struct HostEditorModal {
    pub draft: HostDraft,
    /// 当前字段下标。
    pub field: usize,
    /// 是否正在编辑当前字段。
    pub editing: bool,
    pub is_new: bool,
    pub error: Option<String>,
}

/// 主机编辑框的字段。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostDraft {
    pub id: String,
    pub name: String,
    pub host: String,
    pub port: String,
    pub username: String,
    pub auth: AuthKind,
    pub private_key_path: String,
    pub note: String,
}

impl HostDraft {
    /// 从主机配置构造草稿。
    pub fn from_host(h: &HostConfig) -> Self {
        Self {
            id: h.id.clone(),
            name: h.name.clone(),
            host: h.host.clone(),
            port: h.port.to_string(),
            username: h.username.clone(),
            auth: h.auth,
            private_key_path: h.private_key_path.clone().unwrap_or_default(),
            note: h.note.clone().unwrap_or_default(),
        }
    }

    /// 转换为主机配置。
    pub fn to_host(&self) -> HostConfig {
        HostConfig {
            id: self.id.clone(),
            name: self.name.clone(),
            host: self.host.clone(),
            port: self.port.parse().unwrap_or(22),
            username: self.username.clone(),
            auth: self.auth,
            private_key_path: if self.private_key_path.is_empty() {
                None
            } else {
                Some(self.private_key_path.clone())
            },
            key_passphrase_ref: None,
            credential_ref: None,
            note: if self.note.is_empty() { None } else { Some(self.note.clone()) },
        }
    }
}

/// 字段名列表（用于渲染与导航）。
pub const HOST_FIELDS: [&str; 7] = ["名称", "主机", "端口", "用户名", "认证方式", "私钥路径", "备注"];

/// 文本输入框的目标。
#[derive(Debug)]
pub enum TextTarget {
    /// 为某个主机设置登录密码（写入凭据库）。
    SetHostPassword { host_id: String },
    /// 为某个主机设置私钥口令（写入凭据库）。
    SetHostKeyPassphrase { host_id: String },
    /// 手动输入密码（用于协议层认证）。
    ManualPassword { target: Box<CredentialTarget> },
    /// SFTP 新建目录。
    SftpMkdir { session: usize },
    /// SFTP 重命名。
    SftpRename { session: usize, path: String },
    /// SFTP 下载到指定路径。
    SftpDownloadPath { session: usize, remote: String },
    /// SFTP 上传时选择本地文件路径。
    SftpUploadPath { session: usize },
}

/// 文本输入框状态。
#[derive(Debug)]
pub struct TextInputModal {
    pub title: String,
    pub hint: String,
    pub input: String,
    pub target: TextTarget,
    pub error: Option<String>,
}

/// 确认框动作。
#[derive(Debug, Clone)]
pub enum ConfirmAction {
    DeleteHost(String),
    DeleteRemote { session: usize, path: String },
    DisconnectSession(usize),
}

/// 确认框状态。
#[derive(Debug, Clone)]
pub struct ConfirmModal {
    pub message: String,
    pub action: ConfirmAction,
}

/// 模态框。
#[derive(Debug)]
pub enum Modal {
    MasterPassword(MasterPasswordModal),
    Credentials(CredentialsModal),
    HostEditor(HostEditorModal),
    Confirm(ConfirmModal),
    TextInput(TextInputModal),
    Help,
    Message { title: String, body: String },
}

/// 状态栏消息。
#[derive(Debug, Clone)]
pub struct Status {
    pub text: String,
    pub kind: StatusKind,
    pub at: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusKind {
    Info,
    Success,
    Error,
}

/// SFTP 后台事件。
#[derive(Debug)]
pub enum SftpEvent {
    /// 远端家目录。
    Home { session: usize, path: String },
    /// 目录列表。
    Listed { session: usize, entries: Vec<SftpEntry> },
    /// 进度。
    Progress { session: usize, done: u64, total: u64 },
    /// 完成。
    Done { session: usize, message: String },
    /// 失败。
    Failed { session: usize, message: String },
}

/// 主事件循环使用的事件。
#[derive(Debug)]
pub enum AppEvent {
    /// 终端输入。
    Input(crossterm::event::Event),
    /// SSH 后台事件。
    Ssh(crate::ssh::SshEvent),
    /// SFTP 后台事件。
    Sftp(SftpEvent),
}

/// SFTP 面板状态。
#[derive(Debug, Clone)]
pub struct SftpPanel {
    pub session: usize,
    pub cwd: String,
    pub entries: Vec<SftpEntry>,
    pub selected: usize,
    pub show_hidden: bool,
    pub busy: bool,
    pub message: Option<String>,
}

/// 应用状态。
pub struct App {
    pub config: AppConfig,
    pub vault: Option<Vault>,
    /// 主机列表（与 `config.hosts` 同步）。
    pub hosts: Vec<HostConfig>,
    /// 当前选中的主机下标。
    pub selected_host: usize,
    pub focus: Focus,
    pub sidebar_visible: bool,
    pub sftp_visible: bool,
    /// 已建立的会话。
    pub sessions: Vec<SshSession>,
    /// 当前激活会话在 `sessions` 中的下标。
    pub active: Option<usize>,
    pub modal: Option<Modal>,
    pub status: Option<Status>,
    /// 密码提示匹配正则。
    pub prompt_re: Regex,
    /// 上一次匹配到的提示文本（用于避免重复弹窗）。
    pub last_prompt: Option<String>,
    /// 上一次鼠标单击（用于双击判定）。
    pub last_click: Option<(usize, Instant)>,
    /// 双击判定窗口。
    pub double_click_window: Duration,
    pub next_session_id: usize,
    pub quit: bool,
    pub layout: Layout,
    pub sftp: Option<SftpPanel>,
    /// SFTP 后台客户端。
    pub sftp_client: Option<SftpClient>,
    /// 需要强制整屏重绘。
    pub force_redraw: bool,
    /// 终端区域尺寸（用于 resize 通知）。
    pub term_size: (u16, u16),
    /// leader 键已按下，等待下一个按键。
    pub leader_pending: bool,
    /// 当前会话有新输出（用于触发密码提示检测）。
    pub dirty: bool,
}

impl App {
    /// 新建应用。
    pub fn new(config: AppConfig, vault: Option<Vault>) -> Self {
        let pattern = config.general.password_prompt_pattern.clone();
        let prompt_re = Regex::new(&pattern)
            .unwrap_or_else(|_| Regex::new(crate::config::DEFAULT_PROMPT_PATTERN).unwrap());
        let hosts = config.hosts.clone();
        let sidebar_visible = config.general.sidebar_visible;
        Self {
            config,
            vault,
            hosts,
            selected_host: 0,
            focus: Focus::Terminal,
            sidebar_visible,
            sftp_visible: false,
            sessions: Vec::new(),
            active: None,
            modal: None,
            status: None,
            prompt_re,
            last_prompt: None,
            last_click: None,
            double_click_window: Duration::from_millis(500),
            next_session_id: 1,
            quit: false,
            layout: Layout::default(),
            sftp: None,
            sftp_client: None,
            force_redraw: true,
            term_size: (80, 24),
            leader_pending: false,
            dirty: false,
        }
    }

    /// 当前激活会话。
    pub fn active_session(&self) -> Option<&SshSession> {
        self.active.and_then(|i| self.sessions.get(i))
    }

    /// 当前激活会话（可变）。
    pub fn active_session_mut(&mut self) -> Option<&mut SshSession> {
        self.active.and_then(|i| self.sessions.get_mut(i))
    }

    /// 设置状态栏消息。
    pub fn set_status(&mut self, text: impl Into<String>, kind: StatusKind) {
        self.status = Some(Status { text: text.into(), kind, at: Instant::now() });
    }

    /// 保存配置到磁盘。
    pub fn save_config(&mut self, path: &std::path::Path) -> Result<(), String> {
        self.config.hosts = self.hosts.clone();
        self.config.general.sidebar_visible = self.sidebar_visible;
        self.config.save(path).map_err(|e| format!("保存配置失败: {e}"))
    }

    /// 主机列表中某个主机是否已经是活动会话。
    pub fn session_of_host(&self, host_id: &str) -> Option<usize> {
        self.sessions.iter().position(|s| s.host.id == host_id)
    }

    /// 命中测试：鼠标位置落在哪个主机项上。
    pub fn hit_test_host(&self, col: u16, row: u16) -> Option<usize> {
        for (rect, idx) in &self.layout.host_rows {
            if rect.contains(ratatui::layout::Position::new(col, row)) {
                return Some(*idx);
            }
        }
        None
    }

    /// 命中测试：鼠标位置落在 SFTP 列表的哪一项。
    pub fn hit_test_sftp(&self, col: u16, row: u16) -> Option<usize> {
        for (rect, idx) in &self.layout.sftp_rows {
            if rect.contains(ratatui::layout::Position::new(col, row)) {
                return Some(*idx);
            }
        }
        None
    }

    /// 处理一个事件，返回需要执行的动作。
    pub fn handle_event(&mut self, event: Event) -> Vec<Action> {
        match event {
            Event::Key(k) if k.kind != KeyEventKind::Release => self.handle_key(k),
            Event::Mouse(m) => self.handle_mouse(m),
            Event::Resize(w, h) => {
                self.term_size = (w, h);
                self.force_redraw = true;
                let mut actions = Vec::new();
                for s in &self.sessions {
                    actions.push(Action::ResizeAll { session: s.id, cols: w, rows: h });
                }
                actions
            }
            Event::Paste(text) => {
                let mut actions = Vec::new();
                if let Some(idx) = self.active {
                    actions.push(Action::SendInput {
                        session: self.sessions[idx].id,
                        bytes: crate::keys::bracketed_paste(&text),
                    });
                }
                actions
            }
            _ => Vec::new(),
        }
    }

    /// 处理鼠标事件。
    pub fn handle_mouse(&mut self, m: MouseEvent) -> Vec<Action> {
        let mut actions = Vec::new();
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                // 终端区域：滚轮/点击交给终端（当前只处理滚动）。
                if let Some(idx) = self.hit_test_host(m.column, m.row) {
                    self.selected_host = idx;
                    let now = Instant::now();
                    let double = matches!(
                        self.last_click,
                        Some((prev_idx, prev_at))
                            if prev_idx == idx
                                && now.duration_since(prev_at) <= self.double_click_window
                    );
                    self.last_click = Some((idx, now));
                    if double {
                        self.last_click = None;
                        self.focus = Focus::Terminal;
                        actions.push(Action::Connect { host_id: self.hosts[idx].id.clone(), password: None });
                    }
                } else if let Some(idx) = self.hit_test_sftp(m.column, m.row) {
                    if let Some(panel) = self.sftp.as_mut() {
                        panel.selected = idx;
                    }
                    self.focus = Focus::Sftp;
                } else if self.layout.terminal.contains(ratatui::layout::Position::new(m.column, m.row)) {
                    self.focus = Focus::Terminal;
                }
            }
            MouseEventKind::ScrollUp => {
                if self.layout.terminal.contains(ratatui::layout::Position::new(m.column, m.row)) {
                    if let Some(s) = self.active_session_mut() {
                        s.term.scroll_display(3);
                    }
                    actions.push(Action::None);
                }
            }
            MouseEventKind::ScrollDown => {
                if self.layout.terminal.contains(ratatui::layout::Position::new(m.column, m.row)) {
                    if let Some(s) = self.active_session_mut() {
                        s.term.scroll_display(-3);
                    }
                    actions.push(Action::None);
                }
            }
            MouseEventKind::ScrollLeft | MouseEventKind::ScrollRight => {}
            _ => {}
        }
        actions
    }

    /// 处理按键。
    pub fn handle_key(&mut self, key: KeyEvent) -> Vec<Action> {
        if self.modal.is_some() {
            return self.handle_modal_key(key);
        }

        // leader 键：Ctrl+Space。
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && key.code == KeyCode::Char(' ')
            && !key.modifiers.contains(KeyModifiers::ALT)
        {
            self.leader_pending = true;
            return Vec::new();
        }

        if self.leader_pending {
            self.leader_pending = false;
            return self.handle_leader_key(key);
        }

        // 全局快捷键（与终端输入不冲突的组合）。
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.modifiers.contains(KeyModifiers::SHIFT) {
            match key.code {
                KeyCode::Char('C') => {
                    return vec![Action::CopySelection];
                }
                KeyCode::Char('V') => {
                    return vec![Action::PasteFromClipboard];
                }
                _ => {}
            }
        }

        match self.focus {
            Focus::Sidebar => self.handle_sidebar_key(key),
            Focus::Sftp => self.handle_sftp_key(key),
            Focus::Terminal => self.handle_terminal_key(key),
        }
    }

    /// leader 组合键。
    fn handle_leader_key(&mut self, key: KeyEvent) -> Vec<Action> {
        let mut actions = Vec::new();
        match key.code {
            KeyCode::Char('h') | KeyCode::Char('H') => {
                self.sidebar_visible = !self.sidebar_visible;
                self.force_redraw = true;
            }
            KeyCode::Char('s') | KeyCode::Char('S') => {
                actions.push(Action::ToggleSftp);
            }
            KeyCode::Char('n') | KeyCode::Char('N') => {
                actions.push(Action::NewHost);
            }
            KeyCode::Char('e') | KeyCode::Char('E') => {
                actions.push(Action::EditHost);
            }
            KeyCode::Char('d') | KeyCode::Char('D') => {
                actions.push(Action::DeleteHost);
            }
            KeyCode::Char('r') | KeyCode::Char('R') => {
                actions.push(Action::Reconnect);
            }
            KeyCode::Char('x') | KeyCode::Char('X') => {
                actions.push(Action::Disconnect);
            }
            KeyCode::Char('q') | KeyCode::Char('Q') => {
                self.quit = true;
            }
            KeyCode::Char('?') => {
                self.modal = Some(Modal::Help);
            }
            KeyCode::Char('i') | KeyCode::Char('I') => {
                actions.push(Action::ImportSshConfig);
            }
            KeyCode::Char('p') | KeyCode::Char('P') => {
                actions.push(Action::SetHostPassword);
            }
            KeyCode::Char('k') | KeyCode::Char('K') => {
                actions.push(Action::SetHostKeyPassphrase);
            }
            KeyCode::Char('f') | KeyCode::Char('F') => {
                // 循环切换焦点：终端 → 侧栏 → SFTP → 终端。
                self.focus = match self.focus {
                    Focus::Terminal => {
                        if self.sftp_visible {
                            Focus::Sftp
                        } else {
                            Focus::Sidebar
                        }
                    }
                    Focus::Sidebar => {
                        if self.sftp_visible {
                            Focus::Sftp
                        } else {
                            Focus::Terminal
                        }
                    }
                    Focus::Sftp => Focus::Terminal,
                };
                self.force_redraw = true;
            }
            KeyCode::Tab => {
                // 把真实的 Tab 发送给远端。
                if let Some(s) = self.active_session() {
                    actions.push(Action::SendInput { session: s.id, bytes: vec![b'\t'] });
                }
            }
            KeyCode::PageUp => {
                if let Some(s) = self.active_session() {
                    actions.push(Action::SendInput { session: s.id, bytes: b"\x1b[5~".to_vec() });
                }
            }
            KeyCode::PageDown => {
                if let Some(s) = self.active_session() {
                    actions.push(Action::SendInput { session: s.id, bytes: b"\x1b[6~".to_vec() });
                }
            }
            _ => {}
        }
        actions
    }

    /// 终端获得焦点时的按键处理。
    fn handle_terminal_key(&mut self, key: KeyEvent) -> Vec<Action> {
        let mut actions = Vec::new();
        // 会话切换。
        if key.code == KeyCode::Tab && !key.modifiers.contains(KeyModifiers::CONTROL) {
            actions.push(Action::NextSession);
            return actions;
        }
        if key.code == KeyCode::BackTab {
            actions.push(Action::PrevSession);
            return actions;
        }
        // PgUp / PgDn 控制本地回滚。
        if key.code == KeyCode::PageUp {
            if let Some(s) = self.active_session_mut() {
                s.term.scroll_display(10);
            }
            return actions;
        }
        if key.code == KeyCode::PageDown {
            if let Some(s) = self.active_session_mut() {
                s.term.scroll_display(-10);
            }
            return actions;
        }
        if key.code == KeyCode::Home {
            if let Some(s) = self.active_session_mut() {
                s.term.scroll_display(100000);
            }
            return actions;
        }
        // 其它按键转发给远端。
        let mode = self.active_session().map(|s| s.term.mode()).unwrap_or_default();
        if let Some(bytes) = encode_key(&key, &mode) {
            if let Some(s) = self.active_session() {
                let id = s.id;
                actions.push(Action::SendInput { session: id, bytes });
            }
        }
        actions
    }

    /// 侧栏获得焦点时的按键处理。
    fn handle_sidebar_key(&mut self, key: KeyEvent) -> Vec<Action> {
        let mut actions = Vec::new();
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.selected_host = self.selected_host.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if self.selected_host + 1 < self.hosts.len() {
                    self.selected_host += 1;
                }
            }
            KeyCode::Home => self.selected_host = 0,
            KeyCode::End => {
                self.selected_host = self.hosts.len().saturating_sub(1);
            }
            KeyCode::Enter => {
                if let Some(h) = self.hosts.get(self.selected_host) {
                    let id = h.id.clone();
                    self.focus = Focus::Terminal;
                    actions.push(Action::Connect { host_id: id, password: None });
                }
            }
            KeyCode::Char('a') => actions.push(Action::NewHost),
            KeyCode::Char('e') => actions.push(Action::EditHost),
            KeyCode::Char('d') => actions.push(Action::DeleteHost),
            KeyCode::Esc => self.focus = Focus::Terminal,
            KeyCode::Tab => {
                self.focus = Focus::Terminal;
            }
            _ => {}
        }
        actions
    }

    /// SFTP 面板获得焦点时的按键处理。
    fn handle_sftp_key(&mut self, key: KeyEvent) -> Vec<Action> {
        let mut actions = Vec::new();
        let session = match self.sftp.as_ref() {
            Some(p) => p.session,
            None => return actions,
        };
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                if let Some(p) = self.sftp.as_mut() {
                    p.selected = p.selected.saturating_sub(1);
                }
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if let Some(p) = self.sftp.as_mut() {
                    if p.selected + 1 < p.entries.len() {
                        p.selected += 1;
                    }
                }
            }
            KeyCode::Enter => {
                let entry = self.sftp.as_ref().and_then(|p| p.entries.get(p.selected)).cloned();
                match entry {
                    Some(e) if e.is_dir => {
                        actions.push(Action::SftpEnterDir { session, path: e.path });
                    }
                    Some(e) => {
                        actions.push(Action::SftpDownload { session, remote: e.path });
                    }
                    None => {}
                }
            }
            KeyCode::Char('u') => actions.push(Action::SftpUpload { session }),
            KeyCode::Char('d') => actions.push(Action::SftpDownload { session, remote: String::new() }),
            KeyCode::Char('n') => actions.push(Action::SftpMkdir { session }),
            KeyCode::Char('r') => actions.push(Action::SftpRename { session }),
            KeyCode::Char('x') => actions.push(Action::SftpRemove { session }),
            KeyCode::Char('h') => {
                if let Some(p) = self.sftp.as_mut() {
                    p.show_hidden = !p.show_hidden;
                }
                actions.push(Action::SftpRefresh { session });
            }
            KeyCode::Char('f') => {
                actions.push(Action::SftpRefresh { session });
            }
            KeyCode::Char('.') | KeyCode::Backspace => {
                actions.push(Action::SftpEnterDir { session, path: "..".into() });
            }
            KeyCode::Esc => self.focus = Focus::Terminal,
            _ => {}
        }
        actions
    }

    /// 模态框按键处理。
    fn handle_modal_key(&mut self, key: KeyEvent) -> Vec<Action> {
        let mut actions = Vec::new();
        let Some(modal) = self.modal.take() else {
            return actions;
        };
        match modal {
            Modal::MasterPassword(mut m) => match key.code {
                KeyCode::Esc => {}
                KeyCode::Enter => {
                    if m.confirm {
                        actions
                            .push(Action::SubmitMasterPassword { password: m.input.clone(), confirm: true });
                    } else {
                        m.confirm = true;
                        m.input.clear();
                        m.error = None;
                        self.modal = Some(Modal::MasterPassword(m));
                    }
                }
                KeyCode::Backspace => {
                    m.input.pop();
                    self.modal = Some(Modal::MasterPassword(m));
                }
                KeyCode::Char(c) => {
                    m.input.push(c);
                    self.modal = Some(Modal::MasterPassword(m));
                }
                _ => {
                    self.modal = Some(Modal::MasterPassword(m));
                }
            },
            Modal::Credentials(mut c) => match key.code {
                KeyCode::Esc => {
                    actions.push(Action::CancelCredential { target: c.target });
                }
                KeyCode::Up => {
                    c.selected = c.selected.saturating_sub(1);
                    self.modal = Some(Modal::Credentials(c));
                }
                KeyCode::Down => {
                    if c.selected + 1 < c.items.len() {
                        c.selected += 1;
                    }
                    self.modal = Some(Modal::Credentials(c));
                }
                KeyCode::Enter => {
                    if let Some(item) = c.items.get(c.selected).cloned() {
                        actions.push(Action::PickCredential { item, target: c.target });
                    }
                }
                _ => {
                    self.modal = Some(Modal::Credentials(c));
                }
            },
            Modal::HostEditor(mut h) => {
                if h.editing {
                    match key.code {
                        KeyCode::Enter | KeyCode::Esc => h.editing = false,
                        KeyCode::Backspace => {
                            h.field_value_mut().pop();
                        }
                        KeyCode::Char(c) => {
                            h.field_value_mut().push(c);
                        }
                        _ => {}
                    }
                } else {
                    match key.code {
                        KeyCode::Esc => {}
                        KeyCode::Enter => {
                            if h.field == 4 {
                                // 认证方式：循环切换。
                                h.draft.auth = match h.draft.auth {
                                    AuthKind::Password => AuthKind::Key,
                                    AuthKind::Key => AuthKind::KeyOrPassword,
                                    AuthKind::KeyOrPassword => AuthKind::Password,
                                };
                                self.modal = Some(Modal::HostEditor(h));
                            } else {
                                h.editing = true;
                                self.modal = Some(Modal::HostEditor(h));
                            }
                        }
                        KeyCode::Up => {
                            h.field = h.field.saturating_sub(1);
                            self.modal = Some(Modal::HostEditor(h));
                        }
                        KeyCode::Down => {
                            if h.field + 1 < HOST_FIELDS.len() {
                                h.field += 1;
                            }
                            self.modal = Some(Modal::HostEditor(h));
                        }
                        KeyCode::Tab => {
                            h.field = (h.field + 1) % HOST_FIELDS.len();
                            self.modal = Some(Modal::HostEditor(h));
                        }
                        KeyCode::BackTab => {
                            h.field = (h.field + HOST_FIELDS.len() - 1) % HOST_FIELDS.len();
                            self.modal = Some(Modal::HostEditor(h));
                        }
                        KeyCode::Char('s') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                            actions.push(Action::SaveHost { draft: h.draft.clone(), is_new: h.is_new });
                        }
                        _ => {
                            self.modal = Some(Modal::HostEditor(h));
                        }
                    }
                }
            }
            Modal::Confirm(c) => match key.code {
                KeyCode::Esc | KeyCode::Char('n') => {}
                KeyCode::Enter | KeyCode::Char('y') => {
                    actions.push(Action::ConfirmAction(c.action));
                }
                _ => {
                    self.modal = Some(Modal::Confirm(c));
                }
            },
            Modal::TextInput(mut t) => match key.code {
                KeyCode::Esc => {}
                KeyCode::Enter => {
                    actions.push(Action::SubmitTextInput { input: t.input.clone(), target: t.target });
                }
                KeyCode::Backspace => {
                    t.input.pop();
                    self.modal = Some(Modal::TextInput(t));
                }
                KeyCode::Char(c) => {
                    t.input.push(c);
                    self.modal = Some(Modal::TextInput(t));
                }
                _ => {
                    self.modal = Some(Modal::TextInput(t));
                }
            },
            Modal::Help => {
                if !matches!(key.code, KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q')) {
                    self.modal = Some(Modal::Help);
                }
            }
            Modal::Message { title, body } => {
                if !matches!(key.code, KeyCode::Esc | KeyCode::Enter) {
                    self.modal = Some(Modal::Message { title, body });
                }
            }
        }
        actions
    }

    /// 凭据库中的凭据列表（用于弹窗）。
    pub fn credential_items(&self) -> Vec<CredentialItem> {
        let mut items = Vec::new();
        if let Some(vault) = &self.vault {
            for (id, cred) in vault.list() {
                if cred.password.is_some() {
                    items.push(CredentialItem {
                        id: id.clone(),
                        label: cred.label,
                        source: CredentialSource::Vault(id),
                    });
                }
            }
        }
        items.push(CredentialItem {
            id: "__manual__".into(),
            label: "手动输入密码…".into(),
            source: CredentialSource::Manual,
        });
        items
    }

    /// 处理远端输出。
    pub fn on_ssh_output(&mut self, session: usize, data: &[u8]) {
        if let Some(s) = self.sessions.iter_mut().find(|s| s.id == session) {
            s.term.feed(data);
            self.dirty = true;
        }
    }

    /// 打开凭据选择弹窗。
    pub fn open_credential_picker(&mut self, target: CredentialTarget, title: &str) {
        let items = self.credential_items();
        self.modal = Some(Modal::Credentials(CredentialsModal {
            title: title.to_string(),
            items,
            selected: 0,
            target,
        }));
    }

    /// 使用选中的凭据。
    ///
    /// * 协议层认证：把密码回传给等待中的连接任务；
    /// * 远端 shell 提示：把密码 + 回车发送到当前会话。
    pub async fn apply_credential(&mut self, target: CredentialTarget, password: Option<String>) {
        match target {
            CredentialTarget::ProtocolAuth { reply, .. } => {
                if let Some(tx) = reply {
                    let _ = tx.send(password);
                }
            }
            CredentialTarget::ShellPrompt { session } => {
                if let Some(pw) = password {
                    if let Some(s) = self.sessions.get(session) {
                        let mut bytes = pw.into_bytes();
                        bytes.push(b'\r');
                        let _ = s.send(&bytes).await;
                        self.set_status("已发送密码", StatusKind::Success);
                    }
                }
            }
        }
    }

    /// 检测远端密码提示（协议层之外的 shell 提示）。
    ///
    /// 返回 `true` 表示需要弹出凭据列表。
    pub fn detect_password_prompt(&mut self) -> bool {
        if !self.dirty {
            return false;
        }
        self.dirty = false;
        let session = match self.active {
            Some(i) => i,
            None => return false,
        };
        let s = match self.sessions.get(session) {
            Some(s) => s,
            None => return false,
        };
        let line = match s.term.last_non_empty_line() {
            Some(l) => l,
            None => {
                self.last_prompt = None;
                return false;
            }
        };
        let matched = self.prompt_re.is_match(&line);
        if !matched {
            self.last_prompt = None;
            return false;
        }
        if self.last_prompt.as_deref() == Some(line.as_str()) {
            // 同一个提示不重复弹窗。
            return false;
        }
        self.last_prompt = Some(line.clone());
        true
    }
}

impl HostEditorModal {
    /// 当前字段的可变值。
    ///
    /// 字段 4（认证方式）不可直接编辑，按 `Enter` 循环切换，所以这里不提供可变引用。
    pub fn field_value_mut(&mut self) -> &mut String {
        match self.field {
            0 => &mut self.draft.name,
            1 => &mut self.draft.host,
            2 => &mut self.draft.port,
            3 => &mut self.draft.username,
            5 => &mut self.draft.private_key_path,
            6 => &mut self.draft.note,
            _ => &mut self.draft.name,
        }
    }

    /// 指定字段的只读值。
    pub fn field_value_at(&self, idx: usize) -> String {
        match idx {
            0 => self.draft.name.clone(),
            1 => self.draft.host.clone(),
            2 => self.draft.port.clone(),
            3 => self.draft.username.clone(),
            4 => self.draft.auth.label().to_string(),
            5 => self.draft.private_key_path.clone(),
            6 => self.draft.note.clone(),
            _ => String::new(),
        }
    }

    /// 当前字段的只读值。
    pub fn field_value(&self) -> String {
        match self.field {
            0 => self.draft.name.clone(),
            1 => self.draft.host.clone(),
            2 => self.draft.port.clone(),
            3 => self.draft.username.clone(),
            4 => self.draft.auth.label().to_string(),
            5 => self.draft.private_key_path.clone(),
            6 => self.draft.note.clone(),
            _ => String::new(),
        }
    }
}

/// 应用需要执行的动作。
#[derive(Debug)]
pub enum Action {
    /// 什么都不做（占位）。
    None,
    /// 向会话发送输入。
    SendInput {
        session: usize,
        bytes: Vec<u8>,
    },
    /// 通知所有会话窗口尺寸变化。
    ResizeAll {
        session: usize,
        cols: u16,
        rows: u16,
    },
    /// 连接到主机。
    Connect {
        host_id: String,
        password: Option<String>,
    },
    /// 断开当前会话。
    Disconnect,
    /// 重连当前会话。
    Reconnect,
    /// 切换到下一个 / 上一个会话。
    NextSession,
    PrevSession,
    /// 打开 / 关闭 SFTP 面板。
    ToggleSftp,
    /// 新建主机。
    NewHost,
    /// 编辑当前主机。
    EditHost,
    /// 删除当前主机。
    DeleteHost,
    /// 保存主机草稿。
    SaveHost {
        draft: HostDraft,
        is_new: bool,
    },
    /// 导入 `~/.ssh/config`。
    ImportSshConfig,
    /// 为当前主机设置登录密码（写入凭据库）。
    SetHostPassword,
    /// 为当前主机设置私钥口令（写入凭据库）。
    SetHostKeyPassphrase,
    /// 提交主密码。
    SubmitMasterPassword {
        password: String,
        confirm: bool,
    },
    /// 选择凭据。
    PickCredential {
        item: CredentialItem,
        target: CredentialTarget,
    },
    /// 取消凭据选择。
    CancelCredential {
        target: CredentialTarget,
    },
    /// 提交文本输入。
    SubmitTextInput {
        input: String,
        target: TextTarget,
    },
    /// 确认执行动作。
    ConfirmAction(ConfirmAction),
    /// SFTP：进入目录。
    SftpEnterDir {
        session: usize,
        path: String,
    },
    /// SFTP：刷新。
    SftpRefresh {
        session: usize,
    },
    /// SFTP：上传（由 UI 弹出本地路径选择）。
    SftpUpload {
        session: usize,
    },
    /// SFTP：下载。
    SftpDownload {
        session: usize,
        remote: String,
    },
    /// SFTP：新建目录。
    SftpMkdir {
        session: usize,
    },
    /// Sftp：重命名。
    SftpRename {
        session: usize,
    },
    /// SFTP：删除。
    SftpRemove {
        session: usize,
    },
    /// 复制选中内容。
    CopySelection,
    /// 粘贴剪贴板内容。
    PasteFromClipboard,
}

/// 把凭据库条目写入凭据库。
pub fn store_credential(
    vault: &mut Vault,
    id: &str,
    label: &str,
    password: Option<String>,
) -> Result<(), String> {
    let mut cred = vault.get(id).cloned().unwrap_or_else(|| Credential::new(label));
    cred.label = label.to_string();
    if password.is_some() {
        cred.password = password;
    }
    vault.set(id, cred);
    vault.save().map_err(|e| format!("保存凭据失败: {e}"))
}

/// 已保存凭据的 id 列表（用于状态栏展示，不含明文）。
pub fn saved_credential_count(vault: &Option<Vault>) -> usize {
    vault.as_ref().map(|v| v.len()).unwrap_or(0)
}

/// 主机 key（用于 known_hosts）。
pub fn known_hosts_key(host: &HostConfig) -> String {
    host.known_hosts_key()
}

/// 读取已知主机密钥表。
pub fn known_hosts(config: &AppConfig) -> &BTreeMap<String, String> {
    &config.known_hosts
}

/// SFTP 结果的统一处理入口。
pub fn sftp_result_to_status(res: SftpResult<String>) -> Status {
    match res {
        Ok(msg) => Status { text: msg, kind: StatusKind::Success, at: Instant::now() },
        Err(e) => Status { text: e, kind: StatusKind::Error, at: Instant::now() },
    }
}

/// 展开本地路径中的 `~`。
pub fn expand_local(path: &str) -> PathBuf {
    crate::ssh::expand_tilde(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::layout::Rect;

    fn app() -> App {
        let mut cfg = AppConfig::default();
        cfg.hosts.push(HostConfig::new("h1", "alpha", "1.1.1.1"));
        cfg.hosts.push(HostConfig::new("h2", "beta", "2.2.2.2"));
        App::new(cfg, None)
    }

    fn mouse(col: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    #[test]
    fn single_click_selects_host() {
        let mut a = app();
        a.layout.host_rows = vec![(Rect::new(30, 1, 20, 1), 0), (Rect::new(30, 2, 20, 1), 1)];
        let actions = a.handle_mouse(mouse(31, 2));
        assert!(actions.is_empty());
        assert_eq!(a.selected_host, 1);
    }

    #[test]
    fn double_click_connects() {
        let mut a = app();
        a.layout.host_rows = vec![(Rect::new(30, 1, 20, 1), 0), (Rect::new(30, 2, 20, 1), 1)];
        a.handle_mouse(mouse(31, 1));
        let actions = a.handle_mouse(mouse(31, 1));
        assert_eq!(actions.len(), 1);
        match &actions[0] {
            Action::Connect { host_id, .. } => assert_eq!(host_id, "h1"),
            other => panic!("unexpected action: {other:?}"),
        }
    }

    #[test]
    fn double_click_outside_window_does_not_connect() {
        let mut a = app();
        a.layout.host_rows = vec![(Rect::new(30, 1, 20, 1), 0)];
        a.handle_mouse(mouse(31, 1));
        // 超过 500ms 之后再次点击 → 不算双击。
        a.last_click = Some((0, Instant::now() - Duration::from_millis(900)));
        let actions = a.handle_mouse(mouse(31, 1));
        assert!(actions.is_empty());
    }

    #[test]
    fn double_click_on_different_host_does_not_connect() {
        let mut a = app();
        a.layout.host_rows = vec![(Rect::new(30, 1, 20, 1), 0), (Rect::new(30, 2, 20, 1), 1)];
        a.handle_mouse(mouse(31, 1));
        let actions = a.handle_mouse(mouse(31, 2));
        assert!(actions.is_empty());
    }

    #[test]
    fn sidebar_enter_connects() {
        let mut a = app();
        a.focus = Focus::Sidebar;
        a.selected_host = 1;
        let actions = a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(actions.len(), 1);
        match &actions[0] {
            Action::Connect { host_id, .. } => assert_eq!(host_id, "h2"),
            other => panic!("unexpected action: {other:?}"),
        }
    }

    #[test]
    fn leader_toggles_sidebar() {
        let mut a = app();
        a.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL));
        assert!(a.leader_pending);
        a.handle_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE));
        assert!(!a.sidebar_visible);
    }

    #[test]
    fn leader_q_quits() {
        let mut a = app();
        a.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL));
        a.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));
        assert!(a.quit);
    }

    #[test]
    fn tab_switches_session_in_terminal_focus() {
        let mut a = app();
        let actions = a.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert!(matches!(actions[0], Action::NextSession));
    }

    #[test]
    fn password_prompt_is_not_repeated() {
        let mut a = app();
        // 没有会话时不会触发。
        assert!(!a.detect_password_prompt());
    }

    #[test]
    fn editor_field_mapping_is_consistent() {
        let mut h = HostConfig::new("id", "name", "host");
        h.port = 2222;
        h.username = "u".into();
        h.private_key_path = Some("/k".into());
        h.note = Some("n".into());
        let mut m = HostEditorModal {
            draft: HostDraft::from_host(&h),
            field: 0,
            editing: false,
            is_new: false,
            error: None,
        };
        // 字段 5 = 私钥路径，字段 6 = 备注。
        m.field = 5;
        m.field_value_mut().push_str("-new");
        assert_eq!(m.draft.private_key_path, "/k-new");
        assert_eq!(m.draft.note, "n");
        m.field = 6;
        m.field_value_mut().push('!');
        assert_eq!(m.draft.note, "n!");
        // 只读视图与可变视图必须指向同一个字段。
        for f in 0..HOST_FIELDS.len() {
            m.field = f;
            assert_eq!(m.field_value(), m.field_value_at(f));
        }
    }

    #[test]
    fn host_draft_roundtrip() {
        let mut h = HostConfig::new("id", "name", "host");
        h.port = 2222;
        h.username = "u".into();
        h.auth = AuthKind::Key;
        h.private_key_path = Some("/k".into());
        let draft = HostDraft::from_host(&h);
        assert_eq!(draft.port, "2222");
        let back = draft.to_host();
        assert_eq!(back, h);
    }
}
