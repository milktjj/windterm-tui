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
use ratatui::layout::{Position, Rect};
use regex::Regex;

use crate::clipboard::{ClipboardBackend, SystemClipboard};
use crate::config::{AppConfig, AuthKind, HostConfig, DEFAULT_LEADER};
use crate::keybind::{parse_leader, parse_specs, KeySpec};
use crate::keys::encode_key;
use crate::menu::{menu_items, MenuCommand, MenuKind, BAR_MENUS};
use crate::sftp::{SftpClient, SftpEntry, SftpResult};
use crate::ssh::SshSession;
use crate::vault::{Credential, Vault};

/// 弹窗里可点击按钮的类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModalButton {
    /// 确定 / 保存 / 提交。
    Confirm,
    /// 取消。
    Cancel,
    /// 关闭（帮助 / 消息弹窗）。
    Close,
}

/// 模态框的命中测试矩形（每帧绘制时更新）。
#[derive(Debug, Clone, Default)]
pub struct ModalLayout {
    /// 模态框整体区域。
    pub rect: Rect,
    /// 可点击按钮及其矩形。
    pub buttons: Vec<(Rect, ModalButton)>,
    /// 可点击的行及其下标（凭据列表项 / 主机编辑字段）。
    pub rows: Vec<(Rect, usize)>,
}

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
    /// 顶部菜单条区域。
    pub menu_bar: Rect,
    /// 顶部菜单条每一项的矩形。
    pub menu_bar_items: Vec<(Rect, MenuKind)>,
    /// 当前展开的下拉菜单 / 上下文菜单区域。
    pub menu_popup: Option<Rect>,
    /// 下拉菜单每一项的矩形（第二项为菜单内下标）。
    pub menu_items: Vec<(Rect, usize)>,
    /// 模态框命中测试区域（没有模态框时为 `None`）。
    pub modal: Option<ModalLayout>,
    /// 主机列表每一项的矩形（与 `hosts` 下标对应）。
    pub host_rows: Vec<(Rect, usize)>,
    /// SFTP 列表每一项的矩形。
    pub sftp_rows: Vec<(Rect, usize)>,
}

/// 当前展开的菜单。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenMenu {
    /// 菜单种类。
    pub kind: MenuKind,
    /// 键盘高亮 / 当前选中的菜单项下标。
    pub selected: usize,
    /// 右键上下文菜单的弹出坐标；顶部菜单条的下拉菜单为 `None`。
    pub anchor: Option<(u16, u16)>,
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
    /// 当前展开的菜单（顶部菜单条下拉或右键上下文菜单）。
    pub menu: Option<OpenMenu>,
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
    /// leader 键（可配置，默认 `Ctrl+O`）。
    pub leader: KeySpec,
    /// leader 配置出错时的提示（已回退到默认键）。
    pub leader_error: Option<String>,
    /// 本地回滚键组（默认 PgUp / PgDn / Home）。
    pub scrollback_keys: Vec<KeySpec>,
    /// 行滚动键组（默认 Alt+Up / Alt+Down）。
    pub scroll_line_keys: Vec<KeySpec>,
    /// 本地回滚键是否也发送给远端。
    pub send_scrollback_to_remote: bool,
    /// 剪贴板后端（可替换，测试里注入假的实现）。
    pub clipboard: Box<dyn ClipboardBackend>,
    /// 鼠标按下时的位置（终端区域内的单元格坐标），用于拖选。
    pub mouse_anchor: Option<(u16, u16)>,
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

        // leader：配置非法时回退到默认键，并给出清晰的错误提示。
        let (leader, leader_error) = match parse_leader(&config.general.leader) {
            Ok(spec) => (spec, None),
            Err(e) => {
                let fallback = parse_leader(DEFAULT_LEADER).expect("默认 leader 键一定是合法的");
                (fallback, Some(e.to_string()))
            }
        };

        // 回滚键组：解析失败的条目被跳过，错误信息汇总到状态栏。
        let (scrollback_keys, sb_errors) = parse_specs(&config.general.scrollback_keys);
        let (scroll_line_keys, sl_errors) = parse_specs(&config.general.scroll_line_keys);
        let send_scrollback_to_remote = config.general.send_scrollback_to_remote;

        let mut app = Self {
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
            menu: None,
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
            leader,
            leader_error,
            scrollback_keys,
            scroll_line_keys,
            send_scrollback_to_remote,
            clipboard: Box::new(SystemClipboard::new()),
            mouse_anchor: None,
            dirty: false,
        };

        // 配置错误在启动时就提示给用户。
        let mut errors = Vec::new();
        if let Some(e) = &app.leader_error {
            errors.push(e.clone());
        }
        errors.extend(sb_errors);
        errors.extend(sl_errors);
        if !errors.is_empty() {
            app.set_status(errors.join("；"), StatusKind::Error);
        }
        app
    }

    /// leader 键的可读描述（用于界面提示与帮助）。
    pub fn leader_label(&self) -> String {
        self.leader.label()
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

    /// 命中测试：鼠标位置落在顶部菜单条的哪个菜单上。
    pub fn hit_test_menu_bar(&self, col: u16, row: u16) -> Option<MenuKind> {
        for (rect, kind) in &self.layout.menu_bar_items {
            if rect.contains(Position::new(col, row)) {
                return Some(*kind);
            }
        }
        None
    }

    /// 打开顶部菜单条的下拉菜单。
    pub fn open_bar_menu(&mut self, kind: MenuKind) {
        self.menu = Some(OpenMenu { kind, selected: 0, anchor: None });
        self.layout.menu_popup = None;
        self.layout.menu_items.clear();
        self.force_redraw = true;
    }

    /// 在指定坐标打开右键上下文菜单。
    pub fn open_context_menu(&mut self, kind: MenuKind, col: u16, row: u16) {
        self.menu = Some(OpenMenu { kind, selected: 0, anchor: Some((col, row)) });
        self.layout.menu_popup = None;
        self.layout.menu_items.clear();
        self.force_redraw = true;
    }

    /// 关闭当前菜单并清空菜单命中区域。
    pub fn close_menu(&mut self) {
        self.menu = None;
        self.layout.menu_popup = None;
        self.layout.menu_items.clear();
        self.force_redraw = true;
    }

    /// 循环切换焦点：终端 → 侧栏 → SFTP → 终端。
    pub fn cycle_focus(&mut self) {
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

    /// 执行菜单项对应的命令，返回需要主循环执行的动作。
    pub fn activate_menu_item(&mut self, kind: MenuKind, idx: usize) -> Vec<Action> {
        let Some(def) = menu_items(kind).get(idx).copied() else {
            return Vec::new();
        };
        let mut actions = Vec::new();
        match def.command {
            MenuCommand::Reconnect => actions.push(Action::Reconnect),
            MenuCommand::Disconnect => actions.push(Action::Disconnect),
            MenuCommand::Quit => self.quit = true,
            MenuCommand::NewHost => actions.push(Action::NewHost),
            MenuCommand::EditHost => actions.push(Action::EditHost),
            MenuCommand::DeleteHost => actions.push(Action::DeleteHost),
            MenuCommand::ImportSshConfig => actions.push(Action::ImportSshConfig),
            MenuCommand::SetHostPassword => actions.push(Action::SetHostPassword),
            MenuCommand::SetHostKeyPassphrase => actions.push(Action::SetHostKeyPassphrase),
            MenuCommand::ConnectHost => {
                if let Some(h) = self.hosts.get(self.selected_host) {
                    let host_id = h.id.clone();
                    self.focus = Focus::Terminal;
                    actions.push(Action::Connect { host_id, password: None });
                }
            }
            MenuCommand::CopyHostAddress => self.copy_host_address(),
            MenuCommand::ToggleSidebar => {
                self.sidebar_visible = !self.sidebar_visible;
                self.force_redraw = true;
            }
            MenuCommand::ToggleSftp => actions.push(Action::ToggleSftp),
            MenuCommand::CycleFocus => self.cycle_focus(),
            MenuCommand::ShowHelp => self.modal = Some(Modal::Help),
            MenuCommand::ShowAbout => {
                self.modal = Some(Modal::Message {
                    title: "关于".to_string(),
                    body: format!(
                        "windterm-tui {} —— 类 WindTerm 的 TUI SSH/SFTP 客户端。",
                        env!("CARGO_PKG_VERSION")
                    ),
                });
            }
            MenuCommand::SftpDownload => {
                if let Some(panel) = self.sftp.as_ref() {
                    if let Some(e) = panel.entries.get(panel.selected) {
                        actions.push(Action::SftpDownload { session: panel.session, remote: e.path.clone() });
                    }
                }
            }
            MenuCommand::SftpUpload => {
                if let Some(panel) = self.sftp.as_ref() {
                    actions.push(Action::SftpUpload { session: panel.session });
                }
            }
            MenuCommand::SftpRename => {
                if let Some(panel) = self.sftp.as_ref() {
                    actions.push(Action::SftpRename { session: panel.session });
                }
            }
            MenuCommand::SftpRemove => {
                if let Some(panel) = self.sftp.as_ref() {
                    actions.push(Action::SftpRemove { session: panel.session });
                }
            }
            MenuCommand::SftpMkdir => {
                if let Some(panel) = self.sftp.as_ref() {
                    actions.push(Action::SftpMkdir { session: panel.session });
                }
            }
            MenuCommand::SftpRefresh => {
                if let Some(panel) = self.sftp.as_ref() {
                    actions.push(Action::SftpRefresh { session: panel.session });
                }
            }
            MenuCommand::SftpToggleHidden => {
                let session = if let Some(panel) = self.sftp.as_mut() {
                    panel.show_hidden = !panel.show_hidden;
                    panel.session
                } else {
                    return actions;
                };
                actions.push(Action::SftpRefresh { session });
            }
        }
        actions
    }

    /// 把当前主机地址（`user@host:port`）复制到剪贴板。
    fn copy_host_address(&mut self) {
        let Some(host) = self.hosts.get(self.selected_host) else {
            self.set_status("没有选中的主机", StatusKind::Error);
            return;
        };
        let addr = host.target();
        match self.clipboard.copy(&addr) {
            Ok(()) => self.set_status(format!("已复制地址 {addr}"), StatusKind::Success),
            Err(e) => self.set_status(format!("复制地址失败：{e}"), StatusKind::Error),
        }
    }

    /// 右键或 Ctrl+单击主机行：选中该主机并打开上下文菜单。
    fn open_host_context_menu(&mut self, idx: usize, col: u16, row: u16) {
        self.selected_host = idx;
        self.focus = Focus::Sidebar;
        self.last_click = None;
        self.mouse_anchor = None;
        self.open_context_menu(MenuKind::HostContext, col, row);
    }

    /// 右键或 Ctrl+单击 SFTP 行：选中该行并打开上下文菜单。
    fn open_sftp_context_menu(&mut self, idx: usize, col: u16, row: u16) {
        if let Some(panel) = self.sftp.as_mut() {
            panel.selected = idx;
        }
        self.focus = Focus::Sftp;
        self.mouse_anchor = None;
        self.open_context_menu(MenuKind::SftpContext, col, row);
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
                    let mode = self.sessions[idx].term.mode();
                    let bytes = crate::keys::encode_paste_for_mode(&text, &mode);
                    actions.push(Action::SendInput { session: self.sessions[idx].id, bytes });
                }
                actions
            }
            _ => Vec::new(),
        }
    }

    /// 处理鼠标事件。
    pub fn handle_mouse(&mut self, m: MouseEvent) -> Vec<Action> {
        // 模态框打开时，鼠标只作用于模态框（不穿透到底层界面）。
        if self.modal.is_some() {
            return self.handle_modal_mouse(m);
        }
        // 菜单打开时，鼠标按下先路由给菜单（点击外部关闭、点击菜单项执行）。
        if self.menu.is_some() && matches!(m.kind, MouseEventKind::Down(_)) {
            return self.handle_menu_mouse(m);
        }

        let mut actions = Vec::new();
        match m.kind {
            MouseEventKind::Down(MouseButton::Right) => {
                if let Some(idx) = self.hit_test_host(m.column, m.row) {
                    self.open_host_context_menu(idx, m.column, m.row);
                } else if let Some(idx) = self.hit_test_sftp(m.column, m.row) {
                    self.open_sftp_context_menu(idx, m.column, m.row);
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                // 终端区域：点击定位、拖动选择文本。
                self.mouse_anchor = None;
                if let Some(kind) = self.hit_test_menu_bar(m.column, m.row) {
                    // 点击顶部菜单条：打开下拉菜单。
                    self.open_bar_menu(kind);
                    return actions;
                }
                // Ctrl+左键等价于右键（外层终端截走右键时的替代入口）。
                if m.modifiers.contains(KeyModifiers::CONTROL) {
                    if let Some(idx) = self.hit_test_host(m.column, m.row) {
                        self.open_host_context_menu(idx, m.column, m.row);
                        return actions;
                    }
                    if let Some(idx) = self.hit_test_sftp(m.column, m.row) {
                        self.open_sftp_context_menu(idx, m.column, m.row);
                        return actions;
                    }
                }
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
                } else if self.layout.terminal.contains(Position::new(m.column, m.row)) {
                    self.focus = Focus::Terminal;
                    // 单击清空旧选区，拖动时再建立新选区。
                    self.mouse_anchor = self.terminal_cell(&m);
                    if let Some(s) = self.active_session_mut() {
                        s.term.clear_selection();
                    }
                    self.force_redraw = true;
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                // 拖动选择：从按下位置拖到当前位置。
                let Some((col, row)) = self.terminal_cell(&m) else {
                    return actions;
                };
                let anchor = self.mouse_anchor.unwrap_or((col, row));
                if let Some(s) = self.active_session_mut() {
                    s.term.start_selection(anchor.0, anchor.1);
                    s.term.update_selection(col, row);
                }
                self.force_redraw = true;
            }
            MouseEventKind::Up(MouseButton::Left) => {
                self.mouse_anchor = None;
                if let Some(s) = self.active_session_mut() {
                    s.term.end_selection();
                }
                self.force_redraw = true;
            }
            MouseEventKind::ScrollUp => {
                if self.layout.terminal.contains(Position::new(m.column, m.row)) {
                    if let Some(s) = self.active_session_mut() {
                        s.term.scroll_display(3);
                    }
                    actions.push(Action::None);
                }
            }
            MouseEventKind::ScrollDown => {
                if self.layout.terminal.contains(Position::new(m.column, m.row)) {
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

    /// 菜单打开时的鼠标处理。
    fn handle_menu_mouse(&mut self, m: MouseEvent) -> Vec<Action> {
        let MouseEventKind::Down(button) = m.kind else {
            return Vec::new();
        };
        if !matches!(button, MouseButton::Left | MouseButton::Right) {
            return Vec::new();
        }
        let pos = Position::new(m.column, m.row);

        // 1) 点击菜单项：执行对应命令并关闭菜单。
        if let Some((_, idx)) = self.layout.menu_items.iter().find(|(r, _)| r.contains(pos)) {
            let idx = *idx;
            let Some(menu) = self.menu.take() else {
                return Vec::new();
            };
            self.layout.menu_popup = None;
            self.layout.menu_items.clear();
            self.force_redraw = true;
            return self.activate_menu_item(menu.kind, idx);
        }

        // 2) 点击菜单条上的菜单名：切换 / 关闭下拉菜单。
        if button == MouseButton::Left {
            if let Some(kind) = self.hit_test_menu_bar(m.column, m.row) {
                let same_bar_open =
                    matches!(&self.menu, Some(open) if open.kind == kind && open.anchor.is_none());
                if same_bar_open {
                    self.close_menu();
                } else {
                    self.open_bar_menu(kind);
                }
                return Vec::new();
            }
        }

        // 3) 点击菜单弹层内部（边框等非菜单项位置）：保持打开。
        if self.layout.menu_popup.map(|r| r.contains(pos)).unwrap_or(false) {
            return Vec::new();
        }

        // 4) 点击菜单外任意处：关闭菜单，且不触发底层控件。
        self.close_menu();
        Vec::new()
    }

    /// 模态框打开时的鼠标处理（只响应左键按下）。
    fn handle_modal_mouse(&mut self, m: MouseEvent) -> Vec<Action> {
        let mut actions = Vec::new();
        if !matches!(m.kind, MouseEventKind::Down(MouseButton::Left)) {
            return actions;
        }
        let pos = Position::new(m.column, m.row);
        let Some(ml) = self.layout.modal.clone() else {
            return actions;
        };
        let button = ml.buttons.iter().find(|(r, _)| r.contains(pos)).map(|(_, b)| *b);
        let row = ml.rows.iter().find(|(r, _)| r.contains(pos)).map(|(_, i)| *i);
        if button.is_none() && row.is_none() {
            // 点击模态框外或空白处：不穿透到底层界面。
            return actions;
        }
        let Some(modal) = self.modal.take() else {
            return actions;
        };
        match modal {
            Modal::MasterPassword(m) => {
                self.modal = Some(Modal::MasterPassword(m));
            }
            Modal::Confirm(c) => match button {
                Some(ModalButton::Confirm) => actions.push(Action::ConfirmAction(c.action)),
                Some(ModalButton::Cancel | ModalButton::Close) => {}
                None => {
                    self.modal = Some(Modal::Confirm(c));
                }
            },
            Modal::Credentials(mut c) => {
                if let Some(b) = button {
                    match b {
                        ModalButton::Confirm => {
                            if let Some(item) = c.items.get(c.selected).cloned() {
                                actions.push(Action::PickCredential { item, target: c.target });
                            } else {
                                self.modal = Some(Modal::Credentials(c));
                            }
                        }
                        ModalButton::Cancel | ModalButton::Close => {
                            actions.push(Action::CancelCredential { target: c.target });
                        }
                    }
                } else if let Some(idx) = row {
                    if idx < c.items.len() {
                        // 单击某行：选中并立即确认（等价于键盘选中后按 Enter）。
                        c.selected = idx;
                        let item = c.items[idx].clone();
                        let target = c.target;
                        actions.push(Action::PickCredential { item, target });
                    } else {
                        self.modal = Some(Modal::Credentials(c));
                    }
                } else {
                    self.modal = Some(Modal::Credentials(c));
                }
            }
            Modal::HostEditor(mut h) => {
                if let Some(b) = button {
                    match b {
                        ModalButton::Confirm => {
                            actions.push(Action::SaveHost { draft: h.draft.clone(), is_new: h.is_new });
                        }
                        ModalButton::Cancel | ModalButton::Close => {}
                    }
                } else if let Some(idx) = row {
                    if idx < HOST_FIELDS.len() {
                        // 单击字段行：切换选中字段并结束文本编辑（按 Enter 再进入编辑）。
                        h.field = idx;
                        h.editing = false;
                        self.modal = Some(Modal::HostEditor(h));
                    } else {
                        self.modal = Some(Modal::HostEditor(h));
                    }
                } else {
                    self.modal = Some(Modal::HostEditor(h));
                }
            }
            Modal::TextInput(t) => match button {
                Some(ModalButton::Confirm) => {
                    actions.push(Action::SubmitTextInput { input: t.input.clone(), target: t.target });
                }
                Some(ModalButton::Cancel | ModalButton::Close) => {}
                None => {
                    self.modal = Some(Modal::TextInput(t));
                }
            },
            Modal::Help => {
                if button.is_none() {
                    self.modal = Some(Modal::Help);
                }
            }
            Modal::Message { title, body } => {
                if button.is_none() {
                    self.modal = Some(Modal::Message { title, body });
                }
            }
        }
        actions
    }

    /// 鼠标坐标 → 终端区域内的单元格坐标。
    fn terminal_cell(&self, m: &MouseEvent) -> Option<(u16, u16)> {
        let area = self.layout.terminal;
        if area.width == 0 || area.height == 0 {
            return None;
        }
        if m.column < area.x || m.row < area.y {
            return None;
        }
        let col = m.column - area.x;
        let row = m.row - area.y;
        if col >= area.width || row >= area.height {
            return None;
        }
        Some((col, row))
    }

    /// 处理按键。
    pub fn handle_key(&mut self, key: KeyEvent) -> Vec<Action> {
        if self.modal.is_some() {
            return self.handle_modal_key(key);
        }
        if self.menu.is_some() {
            return self.handle_menu_key(key);
        }

        // leader 键（可配置，默认 Ctrl+O；旧默认 Ctrl+Space 仍可通过配置启用）。
        if self.leader.matches(&key) {
            self.leader_pending = true;
            return Vec::new();
        }

        if self.leader_pending {
            self.leader_pending = false;
            return self.handle_leader_key(key);
        }

        // 复制 / 粘贴：Ctrl+Shift+C/V 与 macOS 的 Command+C/V 都可以。
        if let Some(action) = clipboard_action(&key) {
            return vec![action];
        }

        match self.focus {
            Focus::Sidebar => self.handle_sidebar_key(key),
            Focus::Sftp => self.handle_sftp_key(key),
            Focus::Terminal => self.handle_terminal_key(key),
        }
    }

    /// 菜单打开时的键盘处理：方向键选择、Enter 执行、Esc 关闭。
    fn handle_menu_key(&mut self, key: KeyEvent) -> Vec<Action> {
        let Some(menu) = self.menu.clone() else {
            return Vec::new();
        };
        let item_count = menu_items(menu.kind).len();
        match key.code {
            KeyCode::Esc => {
                self.close_menu();
                Vec::new()
            }
            KeyCode::Up => {
                if let Some(m) = self.menu.as_mut() {
                    m.selected = m.selected.saturating_sub(1);
                }
                self.force_redraw = true;
                Vec::new()
            }
            KeyCode::Down => {
                if let Some(m) = self.menu.as_mut() {
                    if m.selected + 1 < item_count {
                        m.selected += 1;
                    }
                }
                self.force_redraw = true;
                Vec::new()
            }
            KeyCode::Left | KeyCode::Right => {
                // 顶部菜单条：左右方向键在相邻菜单间切换。
                if menu.anchor.is_none() {
                    if let Some(pos) = BAR_MENUS.iter().position(|k| *k == menu.kind) {
                        let next = if key.code == KeyCode::Right {
                            (pos + 1) % BAR_MENUS.len()
                        } else {
                            (pos + BAR_MENUS.len() - 1) % BAR_MENUS.len()
                        };
                        self.open_bar_menu(BAR_MENUS[next]);
                    }
                }
                Vec::new()
            }
            KeyCode::Enter => {
                let Some(open) = self.menu.take() else {
                    return Vec::new();
                };
                self.layout.menu_popup = None;
                self.layout.menu_items.clear();
                self.force_redraw = true;
                self.activate_menu_item(open.kind, open.selected)
            }
            _ => Vec::new(),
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
        // 本地回滚键组（默认 PgUp / PgDn / Home，可在 config.toml 里改）。
        if let Some(action) = scroll_action(&key, &self.scrollback_keys, &self.scroll_line_keys) {
            match action {
                ScrollAction::Page(code) => {
                    self.scroll_page(code);
                }
                ScrollAction::Line(code) => {
                    self.scroll_line(code);
                }
            }
            if !self.send_scrollback_to_remote {
                // 默认：这些键只在本地回滚，不发给远端。
                return actions;
            }
            // 配置要求同时发给远端（例如让 less / vim 也能用 PgUp），继续往下走。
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

    /// 按页回滚（`PgUp` / `PgDn` / `Home` / `End`）。
    ///
    /// 返回 `false` 表示这个键不属于页级回滚。
    fn scroll_page(&mut self, code: KeyCode) -> bool {
        let Some(s) = self.active_session_mut() else {
            return false;
        };
        match code {
            KeyCode::PageUp | KeyCode::Up => {
                s.term.scroll_display(10);
                true
            }
            KeyCode::PageDown | KeyCode::Down => {
                s.term.scroll_display(-10);
                true
            }
            KeyCode::Home => {
                s.term.scroll_display(100000);
                true
            }
            KeyCode::End => {
                s.term.scroll_to_bottom();
                true
            }
            _ => false,
        }
    }

    /// 按行回滚（`Up` / `Down`）。
    ///
    /// 返回 `false` 表示这个键不属于行级回滚。
    fn scroll_line(&mut self, code: KeyCode) -> bool {
        let Some(s) = self.active_session_mut() else {
            return false;
        };
        match code {
            KeyCode::Up | KeyCode::PageUp => {
                s.term.scroll_display(1);
                true
            }
            KeyCode::Down | KeyCode::PageDown => {
                s.term.scroll_display(-1);
                true
            }
            _ => false,
        }
    }

    /// 复制当前会话的选区文本到剪贴板。
    ///
    /// 返回复制出去的文本；没有选区或剪贴板不可用时返回错误信息。
    pub fn copy_selection(&mut self) -> Result<String, String> {
        let text = self.active_session().and_then(|s| s.term.selection_text()).unwrap_or_default();
        if text.is_empty() {
            return Err("没有选中的内容（请先用鼠标拖选文本）".to_string());
        }
        self.clipboard.copy(&text).map_err(|e| e.to_string())?;
        Ok(text)
    }

    /// 读取剪贴板并生成要发给远端的字节。
    ///
    /// 远端开了 bracketed paste（`TermMode::BRACKETED_PASTE`）时用标记包裹，
    /// 否则发送原始文本。返回 `None` 表示没有活动会话。
    pub fn paste_from_clipboard(&mut self) -> Result<Option<(usize, Vec<u8>)>, String> {
        let text = self.clipboard.paste().map_err(|e| e.to_string())?;
        if text.is_empty() {
            return Err("剪贴板是空的".to_string());
        }
        let Some(idx) = self.active else {
            return Err("没有活动的会话".to_string());
        };
        let mode = self.sessions[idx].term.mode();
        let bytes = crate::keys::encode_paste_for_mode(&text, &mode);
        Ok(Some((self.sessions[idx].id, bytes)))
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
        self.menu = None;
        self.layout.menu_popup = None;
        self.layout.menu_items.clear();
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

/// 按键对应的本地回滚动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollAction {
    /// 页级回滚（`PgUp` / `PgDn` / `Home` / `End`）。
    Page(KeyCode),
    /// 行级回滚（`Up` / `Down`）。
    Line(KeyCode),
}

/// 判断一个按键对应哪种本地回滚动作。
///
/// * `scrollback` 是页级回滚键组（默认 PgUp / PgDn / Home）；
/// * `line` 是行级回滚键组（默认 Alt+Up / Alt+Down，MacBook 没有 PgUp/PgDn 时用）。
///
/// 页级优先于行级：同一个键同时出现在两组里时按页级处理。
pub fn scroll_action(key: &KeyEvent, scrollback: &[KeySpec], line: &[KeySpec]) -> Option<ScrollAction> {
    if scrollback.iter().any(|s| s.matches(key)) {
        return Some(ScrollAction::Page(key.code));
    }
    if line.iter().any(|s| s.matches(key)) {
        return Some(ScrollAction::Line(key.code));
    }
    None
}

/// 判断按键是否是复制 / 粘贴快捷键。
///
/// * `Ctrl+Shift+C` / `Ctrl+Shift+V`；
/// * macOS 的 `Command+C` / `Command+V`（crossterm 报告为 `SUPER` 修饰键）。
fn clipboard_action(key: &KeyEvent) -> Option<Action> {
    let ctrl_shift =
        key.modifiers.contains(KeyModifiers::CONTROL) && key.modifiers.contains(KeyModifiers::SHIFT);
    let super_key = key.modifiers.contains(KeyModifiers::SUPER);
    if !ctrl_shift && !super_key {
        return None;
    }
    match key.code {
        KeyCode::Char(c) if c.eq_ignore_ascii_case(&'c') => Some(Action::CopySelection),
        KeyCode::Char(c) if c.eq_ignore_ascii_case(&'v') => Some(Action::PasteFromClipboard),
        _ => None,
    }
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
    use crate::clipboard::MemoryClipboard;
    use ratatui::layout::Rect;

    fn app() -> App {
        let mut cfg = AppConfig::default();
        cfg.hosts.push(HostConfig::new("h1", "alpha", "1.1.1.1"));
        cfg.hosts.push(HostConfig::new("h2", "beta", "2.2.2.2"));
        App::new(cfg, None)
    }

    fn app_with(cfg: AppConfig) -> App {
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

    fn mouse_event(kind: MouseEventKind, col: u16, row: u16) -> MouseEvent {
        MouseEvent { kind, column: col, row, modifiers: KeyModifiers::NONE }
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
    fn leader_default_is_ctrl_o() {
        let a = app();
        assert_eq!(a.leader.code, KeyCode::Char('o'));
        assert_eq!(a.leader.modifiers, KeyModifiers::CONTROL);
        assert!(a.leader_error.is_none());
        assert_eq!(a.leader_label(), "Ctrl+O");
    }

    #[test]
    fn leader_toggles_sidebar() {
        let mut a = app();
        a.handle_key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL));
        assert!(a.leader_pending);
        a.handle_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE));
        assert!(!a.sidebar_visible);
    }

    #[test]
    fn leader_q_quits() {
        let mut a = app();
        a.handle_key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL));
        a.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));
        assert!(a.quit);
    }

    #[test]
    fn old_default_leader_is_still_configurable() {
        let mut cfg = AppConfig::default();
        cfg.general.leader = "ctrl+space".to_string();
        let mut a = app_with(cfg);
        assert_eq!(a.leader.code, KeyCode::Char(' '));
        // 旧默认（Ctrl+空格）依然能触发 leader。
        a.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL));
        assert!(a.leader_pending);
        a.handle_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE));
        assert!(!a.sidebar_visible);
        // 换成新默认之后，Ctrl+空格不再是 leader。
        let mut a = app();
        a.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL));
        assert!(!a.leader_pending);
    }

    #[test]
    fn invalid_leader_falls_back_to_default_with_error() {
        let mut cfg = AppConfig::default();
        cfg.general.leader = "alt+o".to_string();
        let a = app_with(cfg);
        // 回退到默认键。
        assert_eq!(a.leader.code, KeyCode::Char('o'));
        assert_eq!(a.leader.modifiers, KeyModifiers::CONTROL);
        // 并给出清晰的错误提示。
        let err = a.leader_error.clone().expect("应该有错误提示");
        assert!(err.contains("无效的按键配置"), "{err}");
        assert!(err.contains("必须带 Ctrl"), "{err}");
    }

    #[test]
    fn invalid_scrollback_key_is_reported() {
        let mut cfg = AppConfig::default();
        cfg.general.scrollback_keys = vec!["pgup".to_string(), "ctrl+".to_string()];
        let a = app_with(cfg);
        // 非法条目被跳过，合法的还在。
        assert_eq!(a.scrollback_keys.len(), 1);
        let status = a.status.clone().expect("应该有状态提示");
        assert!(status.text.contains("无效的按键配置"), "{}", status.text);
    }

    // ---- 复制 / 粘贴 ---------------------------------------------------

    #[test]
    fn ctrl_shift_c_triggers_copy() {
        let mut a = app();
        let actions =
            a.handle_key(KeyEvent::new(KeyCode::Char('C'), KeyModifiers::CONTROL | KeyModifiers::SHIFT));
        assert!(matches!(actions[0], Action::CopySelection));
    }

    #[test]
    fn ctrl_shift_v_triggers_paste() {
        let mut a = app();
        let actions =
            a.handle_key(KeyEvent::new(KeyCode::Char('V'), KeyModifiers::CONTROL | KeyModifiers::SHIFT));
        assert!(matches!(actions[0], Action::PasteFromClipboard));
    }

    #[test]
    fn command_c_and_v_trigger_copy_and_paste() {
        let mut a = app();
        // macOS 的 Command 键在 crossterm 里是 SUPER。
        let actions = a.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::SUPER));
        assert!(matches!(actions[0], Action::CopySelection));
        let actions = a.handle_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::SUPER));
        assert!(matches!(actions[0], Action::PasteFromClipboard));
    }

    #[test]
    fn plain_ctrl_c_is_not_treated_as_copy() {
        let mut a = app();
        // Ctrl+C 必须原样发给远端（SIGINT），不能被当成复制。
        let actions = a.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert!(actions.is_empty() || !matches!(actions[0], Action::CopySelection));
    }

    #[test]
    fn copy_without_selection_reports_error() {
        let mut a = app();
        a.clipboard = Box::new(MemoryClipboard::new());
        let err = a.copy_selection().unwrap_err();
        assert!(err.contains("没有选中的内容"), "{err}");
    }

    #[test]
    fn paste_without_session_reports_error() {
        let mut a = app();
        a.clipboard = Box::new(MemoryClipboard::with_paste("hello"));
        // 有剪贴板内容但没有会话。
        let err = a.paste_from_clipboard().unwrap_err();
        assert!(err.contains("没有活动的会话"), "{err}");
    }

    #[test]
    fn paste_of_empty_clipboard_reports_error() {
        let mut a = app();
        a.clipboard = Box::new(MemoryClipboard::new());
        let err = a.paste_from_clipboard().unwrap_err();
        assert!(err.contains("剪贴板是空的"), "{err}");
    }

    // ---- 回滚键 -------------------------------------------------------

    #[test]
    fn default_scrollback_keys_are_local() {
        let a = app();
        let key = KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE);
        assert_eq!(
            scroll_action(&key, &a.scrollback_keys, &a.scroll_line_keys),
            Some(ScrollAction::Page(KeyCode::PageUp))
        );
        let key = KeyEvent::new(KeyCode::Home, KeyModifiers::NONE);
        assert_eq!(
            scroll_action(&key, &a.scrollback_keys, &a.scroll_line_keys),
            Some(ScrollAction::Page(KeyCode::Home))
        );
    }

    #[test]
    fn alt_arrows_scroll_by_line() {
        let a = app();
        let key = KeyEvent::new(KeyCode::Up, KeyModifiers::ALT);
        assert_eq!(
            scroll_action(&key, &a.scrollback_keys, &a.scroll_line_keys),
            Some(ScrollAction::Line(KeyCode::Up))
        );
        let key = KeyEvent::new(KeyCode::Down, KeyModifiers::ALT);
        assert_eq!(
            scroll_action(&key, &a.scrollback_keys, &a.scroll_line_keys),
            Some(ScrollAction::Line(KeyCode::Down))
        );
        // 普通方向键不在任何回滚键组里 → 交给远端。
        let key = KeyEvent::new(KeyCode::Up, KeyModifiers::NONE);
        assert_eq!(scroll_action(&key, &a.scrollback_keys, &a.scroll_line_keys), None);
    }

    #[test]
    fn scrollback_keys_are_configurable() {
        let mut cfg = AppConfig::default();
        cfg.general.scrollback_keys = vec!["ctrl+u".to_string()];
        cfg.general.scroll_line_keys = vec!["shift+up".to_string()];
        let a = app_with(cfg);
        let key = KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL);
        assert_eq!(
            scroll_action(&key, &a.scrollback_keys, &a.scroll_line_keys),
            Some(ScrollAction::Page(KeyCode::Char('u')))
        );
        let key = KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT);
        assert_eq!(
            scroll_action(&key, &a.scrollback_keys, &a.scroll_line_keys),
            Some(ScrollAction::Line(KeyCode::Up))
        );
    }

    #[test]
    fn scrollback_key_is_consumed_locally_by_default() {
        let mut a = app();
        // 没有会话时不产生任何动作（键被本地消费了）。
        let actions = a.handle_key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE));
        assert!(actions.is_empty());
    }

    #[test]
    fn mouse_drag_selects_terminal_text() {
        let mut a = app();
        a.layout.terminal = Rect::new(0, 0, 20, 5);
        // 按下 → 拖动 → 抬起。
        a.handle_mouse(mouse_event(MouseEventKind::Down(MouseButton::Left), 2, 1));
        a.handle_mouse(mouse_event(MouseEventKind::Drag(MouseButton::Left), 6, 1));
        a.handle_mouse(mouse_event(MouseEventKind::Up(MouseButton::Left), 6, 1));
        // 没有会话时不会有选区，但流程不能 panic。
        assert!(a.mouse_anchor.is_none());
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
