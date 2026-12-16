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
use crate::config::{AppConfig, AuthKind, HostConfig};
use crate::keybind::{parse_specs, KeySpec};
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

/// 键盘模式（Vim 风格）。
///
/// * [`Mode::Command`]：默认启动模式，按键只操作本地界面，不发给远端；
/// * [`Mode::Terminal`]：终端输入模式，按键编码后发给远端（`Esc` 例外）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    /// 命令 / 导航模式（默认）。
    #[default]
    Command,
    /// 终端输入（编辑）模式。
    Terminal,
}

impl Mode {
    /// 状态栏显示用的中文名。
    pub fn label(&self) -> &'static str {
        match self {
            Mode::Command => "命令",
            Mode::Terminal => "终端",
        }
    }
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

impl HostEditorModal {
    /// 构造“新建主机”弹窗（默认用户名取当前系统用户，端口 22，处于编辑名称状态）。
    pub fn for_new_host(username: impl Into<String>) -> Self {
        Self {
            draft: HostDraft {
                id: String::new(),
                name: String::new(),
                host: String::new(),
                port: "22".into(),
                username: username.into(),
                auth: AuthKind::Password,
                private_key_path: String::new(),
                note: String::new(),
                key_passphrase_ref: None,
                credential_ref: None,
            },
            field: 0,
            editing: true,
            is_new: true,
            error: None,
        }
    }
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
    /// 私钥口令在凭据库中的条目 id（编辑已有主机时必须保留）。
    pub key_passphrase_ref: Option<String>,
    /// 登录密码在凭据库中的条目 id（编辑已有主机时必须保留）。
    pub credential_ref: Option<String>,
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
            key_passphrase_ref: h.key_passphrase_ref.clone(),
            credential_ref: h.credential_ref.clone(),
        }
    }

    /// 校验草稿是否可以保存。
    ///
    /// 返回中文错误信息；校验失败时不应保存或静默回退到默认端口。
    pub fn validate(&self) -> Result<(), String> {
        if self.host.trim().is_empty() {
            return Err("主机地址不能为空".to_string());
        }
        match self.port.trim().parse::<u16>() {
            Ok(p) if (1..=65535).contains(&p) => {}
            _ => return Err("端口必须是 1-65535 之间的整数".to_string()),
        }
        if self.username.trim().is_empty() {
            return Err("用户名不能为空".to_string());
        }
        Ok(())
    }

    /// 转换为主机配置（保留凭据引用）。
    ///
    /// 调用方应先用 [`HostDraft::validate`] 校验端口等字段；这里保持非失败签名
    /// 以兼容既有调用，端口解析失败时仍回退为 22，但正常保存路径不会用到该回退。
    pub fn to_host(&self) -> HostConfig {
        HostConfig {
            id: self.id.clone(),
            name: self.name.clone(),
            host: self.host.trim().to_string(),
            port: self.port.trim().parse().unwrap_or(22),
            username: self.username.trim().to_string(),
            auth: self.auth,
            private_key_path: if self.private_key_path.trim().is_empty() {
                None
            } else {
                Some(self.private_key_path.clone())
            },
            key_passphrase_ref: self.key_passphrase_ref.clone(),
            credential_ref: self.credential_ref.clone(),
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

/// 普通状态消息（Info / Success）的显示时长。
pub const STATUS_TTL: Duration = Duration::from_secs(4);
/// 错误状态消息的显示时长（稍长，便于看清）。
pub const STATUS_ERROR_TTL: Duration = Duration::from_secs(8);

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

impl StatusKind {
    /// 该类型状态消息的存活时长。
    pub fn ttl(self) -> Duration {
        match self {
            StatusKind::Info | StatusKind::Success => STATUS_TTL,
            StatusKind::Error => STATUS_ERROR_TTL,
        }
    }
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
    /// 当前键盘模式（默认 [`Mode::Command`]）。
    pub mode: Mode,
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
            mode: Mode::Command,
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
            scrollback_keys,
            scroll_line_keys,
            send_scrollback_to_remote,
            clipboard: Box::new(SystemClipboard::new()),
            mouse_anchor: None,
            dirty: false,
        };

        // 配置错误在启动时就提示给用户。
        let mut errors = Vec::new();
        errors.extend(sb_errors);
        errors.extend(sl_errors);
        if !errors.is_empty() {
            app.set_status(errors.join("；"), StatusKind::Error);
        }
        app
    }

    /// 当前激活会话。
    pub fn active_session(&self) -> Option<&SshSession> {
        self.active.and_then(|i| self.sessions.get(i))
    }

    /// 当前激活会话（可变）。
    pub fn active_session_mut(&mut self) -> Option<&mut SshSession> {
        self.active.and_then(|i| self.sessions.get_mut(i))
    }

    /// 设置状态栏消息（重新计时，刷新过期时间）。
    pub fn set_status(&mut self, text: impl Into<String>, kind: StatusKind) {
        self.status = Some(Status { text: text.into(), kind, at: Instant::now() });
    }

    /// 未连接主机时尝试打开 SFTP 的提示（临时消息，到时会自动过期）。
    pub fn set_sftp_needs_connection(&mut self) {
        self.set_status("请先连接到一个主机", StatusKind::Info);
    }

    /// 若状态栏消息已超过其存活时长则清空并请求重绘；返回是否发生清空。
    pub fn expire_status(&mut self, now: Instant) -> bool {
        let expired =
            self.status.as_ref().is_some_and(|s| now.saturating_duration_since(s.at) >= s.kind.ttl());
        if expired {
            self.status = None;
            self.force_redraw = true;
        }
        expired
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

    /// 当前可见的面板顺序：终端 → 侧栏（可见时）→ SFTP（可见时）。
    ///
    /// 隐藏的面板（`sidebar_visible == false` / `sftp_visible == false`）不会进入循环。
    pub fn visible_panels(&self) -> Vec<Focus> {
        let mut panels = vec![Focus::Terminal];
        if self.sidebar_visible {
            panels.push(Focus::Sidebar);
        }
        if self.sftp_visible {
            panels.push(Focus::Sftp);
        }
        panels
    }

    /// 在可见面板间移动焦点：`delta = 1` 向前（下一个），`-1` 向后（上一个）。
    pub fn move_focus(&mut self, delta: isize) {
        let panels = self.visible_panels();
        if panels.is_empty() {
            return;
        }
        let len = panels.len() as isize;
        let next = match panels.iter().position(|p| *p == self.focus) {
            Some(idx) => {
                let n = (idx as isize + delta).rem_euclid(len);
                panels[n as usize]
            }
            None => {
                // 当前焦点落在被隐藏的面板上：前进回到终端，后退到最后一个可见面板。
                if delta >= 0 {
                    panels[0]
                } else {
                    panels[panels.len() - 1]
                }
            }
        };
        if self.focus != next {
            self.focus = next;
            self.force_redraw = true;
        }
    }

    /// 循环切换焦点：所有可见面板按 终端 → 侧栏 → SFTP → 终端 循环。
    pub fn cycle_focus(&mut self) {
        self.move_focus(1);
    }

    /// 反向循环切换焦点（Shift+Tab / h / ←）。
    pub fn cycle_focus_back(&mut self) {
        self.move_focus(-1);
    }

    /// 如果焦点所在面板已隐藏，把焦点收回终端。
    pub fn ensure_focus_visible(&mut self) {
        let hidden = match self.focus {
            Focus::Terminal => false,
            Focus::Sidebar => !self.sidebar_visible,
            Focus::Sftp => !self.sftp_visible,
        };
        if hidden {
            self.focus = Focus::Terminal;
            self.force_redraw = true;
        }
    }

    /// 校验并保存主机草稿（主循环执行 `Action::SaveHost` 时调用）。
    ///
    /// 新建主机时生成唯一 id，编辑已有主机时保留原 id 与凭据引用；
    /// 保存成功后把 `selected_host` 指向该主机并写入状态栏提示。
    /// 返回保存后的主机在 `hosts` 中的下标。
    pub fn save_host(
        &mut self,
        draft: HostDraft,
        is_new: bool,
        cfg_path: &std::path::Path,
    ) -> Result<usize, String> {
        draft.validate()?;
        let draft_id = draft.id.clone();
        let mut host = draft.to_host();
        if host.name.trim().is_empty() {
            host.name = host.host.clone();
        }
        let idx = if is_new {
            host.id = generate_host_id(&self.hosts);
            self.hosts.push(host);
            self.hosts.len() - 1
        } else {
            let idx = self
                .hosts
                .iter()
                .position(|h| h.id == draft_id)
                .ok_or_else(|| "找不到要编辑的主机".to_string())?;
            self.hosts[idx] = host;
            idx
        };
        self.selected_host = idx;
        self.force_redraw = true;
        match self.save_config(cfg_path) {
            Ok(()) => {
                self.set_status("主机已保存", StatusKind::Success);
                Ok(idx)
            }
            Err(e) => {
                self.set_status(e.clone(), StatusKind::Error);
                Err(e)
            }
        }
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
                    self.mode = Mode::Terminal;
                    actions.push(Action::Connect { host_id, password: None });
                }
            }
            MenuCommand::CopyHostAddress => self.copy_host_address(),
            MenuCommand::ToggleSidebar => {
                self.sidebar_visible = !self.sidebar_visible;
                self.ensure_focus_visible();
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
                        self.mode = Mode::Terminal;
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
                        ModalButton::Confirm => match h.draft.validate() {
                            Ok(()) => {
                                actions.push(Action::SaveHost { draft: h.draft.clone(), is_new: h.is_new });
                            }
                            Err(msg) => {
                                h.error = Some(msg);
                                h.editing = false;
                                self.modal = Some(Modal::HostEditor(h));
                            }
                        },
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

        // 复制 / 粘贴：Ctrl+Shift+C/V 与 macOS 的 Command+C/V 都可以（两种模式下都可用）。
        if let Some(action) = clipboard_action(&key) {
            return vec![action];
        }

        match self.mode {
            Mode::Command => self.handle_command_key(key),
            Mode::Terminal => self.handle_terminal_mode_key(key),
        }
    }

    /// 进入终端（编辑）模式。
    fn enter_terminal_mode(&mut self) {
        self.mode = Mode::Terminal;
        self.focus = Focus::Terminal;
        self.force_redraw = true;
    }

    /// 命令模式（Vim 风格 Normal 模式）按键处理：只做本地界面操作，不发给远端。
    ///
    /// 原来的 leader 前缀已移除，全部全局功能改为这里的单键命令；
    /// 命令模式下带 Ctrl / Alt / Cmd 的按键会被忽略（复制/粘贴已在外层处理，
    /// Ctrl+O 不再被拦截，但也不在命令模式下产生动作）。
    fn handle_command_key(&mut self, key: KeyEvent) -> Vec<Action> {
        if key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER) {
            return Vec::new();
        }
        let mut actions = Vec::new();
        // 全局单键命令：任意焦点都可用。
        match key.code {
            KeyCode::Char('?') => {
                self.modal = Some(Modal::Help);
                return actions;
            }
            KeyCode::Char('q') => {
                self.quit = true;
                return actions;
            }
            KeyCode::Char('s') => {
                actions.push(Action::ToggleSftp);
                return actions;
            }
            KeyCode::Char('b') => {
                self.sidebar_visible = !self.sidebar_visible;
                self.ensure_focus_visible();
                self.force_redraw = true;
                return actions;
            }
            KeyCode::Char('R') => {
                actions.push(Action::Reconnect);
                return actions;
            }
            KeyCode::Char('X') => {
                actions.push(Action::Disconnect);
                return actions;
            }
            KeyCode::Char('I') => {
                actions.push(Action::ImportSshConfig);
                return actions;
            }
            _ => {}
        }
        match key.code {
            KeyCode::Tab => {
                self.cycle_focus();
                return actions;
            }
            KeyCode::BackTab => {
                self.cycle_focus_back();
                return actions;
            }
            KeyCode::Esc => {
                // 命令模式 Esc：把原始 ESC 字节发给当前活动会话（用于退出远端 vim 的 insert 等）。
                if let Some(s) = self.active_session() {
                    actions.push(Action::SendInput { session: s.id, bytes: vec![0x1b] });
                }
                return actions;
            }
            KeyCode::Char('[') => {
                actions.push(Action::PrevSession);
                return actions;
            }
            KeyCode::Char(']') => {
                actions.push(Action::NextSession);
                return actions;
            }
            KeyCode::Char('i') => {
                self.enter_terminal_mode();
                return actions;
            }
            KeyCode::Left => {
                self.cycle_focus_back();
                return actions;
            }
            KeyCode::Right => {
                self.cycle_focus();
                return actions;
            }
            KeyCode::Char('h') => {
                if self.focus == Focus::Sftp {
                    // SFTP 焦点下保留现有 h（隐藏文件开关）快捷操作。
                    return self.handle_sftp_command_key(key);
                }
                self.cycle_focus_back();
                return actions;
            }
            KeyCode::Char('l') => {
                self.cycle_focus();
                return actions;
            }
            _ => {}
        }
        match self.focus {
            Focus::Sidebar => self.handle_sidebar_command_key(key),
            Focus::Sftp => self.handle_sftp_command_key(key),
            Focus::Terminal => self.handle_terminal_command_key(key),
        }
    }

    /// 终端输入（编辑）模式按键处理：按键编码后发给远端。
    ///
    /// 例外：`Esc` 退出回命令模式（不发给远端）；复制/粘贴已在外层处理。
    fn handle_terminal_mode_key(&mut self, key: KeyEvent) -> Vec<Action> {
        let mut actions = Vec::new();
        if key.code == KeyCode::Esc {
            self.mode = Mode::Command;
            self.force_redraw = true;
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
        let term_mode = self.active_session().map(|s| s.term.mode()).unwrap_or_default();
        if let Some(bytes) = encode_key(&key, &term_mode) {
            if let Some(s) = self.active_session() {
                let id = s.id;
                actions.push(Action::SendInput { session: id, bytes });
            }
        }
        actions
    }

    /// 命令模式、焦点在终端：h/l/i/Tab/Esc 等已在外层处理，这里处理回滚、
    /// 进入终端模式，以及把 PgUp/PgDn 作为真实按键发给远端。
    fn handle_terminal_command_key(&mut self, key: KeyEvent) -> Vec<Action> {
        let mut actions = Vec::new();
        match key.code {
            KeyCode::Enter => {
                self.enter_terminal_mode();
            }
            KeyCode::Char('j') | KeyCode::Down => {
                self.scroll_line(KeyCode::Down);
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.scroll_line(KeyCode::Up);
            }
            KeyCode::Char('g') | KeyCode::Home => {
                self.scroll_page(KeyCode::Home);
            }
            KeyCode::Char('G') | KeyCode::End => {
                self.scroll_page(KeyCode::End);
            }
            KeyCode::PageUp | KeyCode::PageDown => {
                // 命令模式终端焦点下 PgUp/PgDn 直接作为真实按键发给远端
                // （终端模式下它们默认是本地回滚键，见 README 4.2 / 4.6）。
                let term_mode = self.active_session().map(|s| s.term.mode()).unwrap_or_default();
                if let Some(bytes) = encode_key(&key, &term_mode) {
                    if let Some(s) = self.active_session() {
                        let id = s.id;
                        actions.push(Action::SendInput { session: id, bytes });
                    }
                }
            }
            _ => {}
        }
        actions
    }

    /// 命令模式、焦点在侧栏。
    fn handle_sidebar_command_key(&mut self, key: KeyEvent) -> Vec<Action> {
        let mut actions = Vec::new();
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.selected_host = self.selected_host.saturating_sub(1);
                self.force_redraw = true;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if self.selected_host + 1 < self.hosts.len() {
                    self.selected_host += 1;
                }
                self.force_redraw = true;
            }
            KeyCode::Home | KeyCode::Char('g') => {
                self.selected_host = 0;
                self.force_redraw = true;
            }
            KeyCode::End | KeyCode::Char('G') => {
                self.selected_host = self.hosts.len().saturating_sub(1);
                self.force_redraw = true;
            }
            KeyCode::Enter => {
                if let Some(h) = self.hosts.get(self.selected_host) {
                    let id = h.id.clone();
                    self.focus = Focus::Terminal;
                    self.mode = Mode::Terminal;
                    self.force_redraw = true;
                    actions.push(Action::Connect { host_id: id, password: None });
                }
            }
            KeyCode::Char('a') => actions.push(Action::NewHost),
            KeyCode::Char('e') => actions.push(Action::EditHost),
            KeyCode::Char('d') => actions.push(Action::DeleteHost),
            KeyCode::Char('p') => actions.push(Action::SetHostPassword),
            KeyCode::Char('P') => actions.push(Action::SetHostKeyPassphrase),
            _ => {}
        }
        actions
    }

    /// 命令模式、焦点在 SFTP：保留现有快捷操作键与列表导航。
    fn handle_sftp_command_key(&mut self, key: KeyEvent) -> Vec<Action> {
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
                self.force_redraw = true;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if let Some(p) = self.sftp.as_mut() {
                    if p.selected + 1 < p.entries.len() {
                        p.selected += 1;
                    }
                }
                self.force_redraw = true;
            }
            KeyCode::Home | KeyCode::Char('g') => {
                if let Some(p) = self.sftp.as_mut() {
                    p.selected = 0;
                }
                self.force_redraw = true;
            }
            KeyCode::End | KeyCode::Char('G') => {
                if let Some(p) = self.sftp.as_mut() {
                    p.selected = p.entries.len().saturating_sub(1);
                }
                self.force_redraw = true;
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
            _ => {}
        }
        actions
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
                let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
                let blocked = key.modifiers.intersects(KeyModifiers::ALT | KeyModifiers::SUPER);

                // Ctrl+S 在编辑和非编辑状态下都保存（不得把 's' 插入字段）。
                if ctrl && matches!(key.code, KeyCode::Char('s') | KeyCode::Char('S')) {
                    match h.draft.validate() {
                        Ok(()) => {
                            actions.push(Action::SaveHost { draft: h.draft.clone(), is_new: h.is_new });
                            // 保存成功：模态框关闭（self.modal 不再放回）。
                        }
                        Err(msg) => {
                            h.error = Some(msg);
                            h.editing = false;
                            self.modal = Some(Modal::HostEditor(h));
                        }
                    }
                    return actions;
                }

                if h.editing {
                    // 编辑状态：Esc 结束本次字段编辑（保留已输入内容），不关闭模态框。
                    match key.code {
                        KeyCode::Enter | KeyCode::Esc => {
                            h.editing = false;
                            self.modal = Some(Modal::HostEditor(h));
                        }
                        KeyCode::Backspace => {
                            h.field_value_mut().pop();
                            self.modal = Some(Modal::HostEditor(h));
                        }
                        KeyCode::Char(c) if !ctrl && !blocked => {
                            // 只插入字符：其它 Ctrl / Alt / Cmd 组合键不插入字面字符。
                            h.field_value_mut().push(c);
                            self.modal = Some(Modal::HostEditor(h));
                        }
                        _ => {
                            self.modal = Some(Modal::HostEditor(h));
                        }
                    }
                } else {
                    // 非编辑状态：Esc 取消并关闭模态框。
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
                            } else {
                                h.editing = true;
                                h.error = None;
                            }
                            self.modal = Some(Modal::HostEditor(h));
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

/// 生成不与现有主机冲突的唯一 id。
pub fn generate_host_id(existing: &[HostConfig]) -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0);
    let base = format!("host-{nanos}");
    let mut candidate = base.clone();
    let mut n = 2u64;
    while existing.iter().any(|h| h.id == candidate) {
        candidate = format!("{base}-{n}");
        n += 1;
    }
    candidate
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
        assert_eq!(a.mode, Mode::Terminal, "双击连接后应进入终端模式");
        assert_eq!(a.focus, Focus::Terminal);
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
        assert_eq!(a.mode, Mode::Terminal, "侧栏 Enter 连接后应进入终端模式");
        assert_eq!(a.focus, Focus::Terminal);
    }

    #[test]
    fn command_mode_global_single_keys_work_from_any_focus() {
        for focus in [Focus::Terminal, Focus::Sidebar, Focus::Sftp] {
            let mut a = app_with_sftp();
            a.focus = focus;

            let actions = a.handle_key(ch('s'));
            assert!(
                matches!(actions.as_slice(), [Action::ToggleSftp]),
                "焦点 {focus:?} 下 s 应开关 SFTP：{actions:?}"
            );
            let actions = a.handle_key(ch('R'));
            assert!(
                matches!(actions.as_slice(), [Action::Reconnect]),
                "焦点 {focus:?} 下 R 应重连：{actions:?}"
            );
            let actions = a.handle_key(ch('X'));
            assert!(
                matches!(actions.as_slice(), [Action::Disconnect]),
                "焦点 {focus:?} 下 X 应断开：{actions:?}"
            );
            let actions = a.handle_key(ch('I'));
            assert!(
                matches!(actions.as_slice(), [Action::ImportSshConfig]),
                "焦点 {focus:?} 下 I 应导入 ssh config：{actions:?}"
            );

            let actions = a.handle_key(ch('?'));
            assert!(actions.is_empty());
            assert!(matches!(a.modal, Some(Modal::Help)), "焦点 {focus:?} 下 ? 应打开帮助");
            a.modal = None;

            assert!(a.sidebar_visible);
            let actions = a.handle_key(ch('b'));
            assert!(actions.is_empty());
            assert!(!a.sidebar_visible, "焦点 {focus:?} 下 b 应隐藏侧栏");
            a.sidebar_visible = true;
            a.focus = focus;

            let actions = a.handle_key(ch('q'));
            assert!(actions.is_empty());
            assert!(a.quit, "焦点 {focus:?} 下 q 应退出");
        }
    }

    #[test]
    fn sidebar_single_keys_for_host_management() {
        let mut a = app();
        a.focus = Focus::Sidebar;
        let actions = a.handle_key(ch('a'));
        assert!(matches!(actions.as_slice(), [Action::NewHost]), "{actions:?}");
        let actions = a.handle_key(ch('e'));
        assert!(matches!(actions.as_slice(), [Action::EditHost]), "{actions:?}");
        let actions = a.handle_key(ch('d'));
        assert!(matches!(actions.as_slice(), [Action::DeleteHost]), "{actions:?}");
        let actions = a.handle_key(ch('p'));
        assert!(matches!(actions.as_slice(), [Action::SetHostPassword]), "{actions:?}");
        let actions = a.handle_key(ch('P'));
        assert!(matches!(actions.as_slice(), [Action::SetHostKeyPassphrase]), "{actions:?}");
        // j/k 仍是列表选择，不与新单键冲突。
        assert_eq!(a.selected_host, 0);
        a.handle_key(ch('j'));
        assert_eq!(a.selected_host, 1);
        a.handle_key(ch('k'));
        assert_eq!(a.selected_host, 0);
    }

    #[test]
    fn host_management_keys_do_not_hijack_other_focuses_or_sftp_keys() {
        // 终端焦点下 a/e/d/p/P 不触发主机管理动作。
        let mut a = app();
        a.focus = Focus::Terminal;
        for c in ['a', 'e', 'd', 'p', 'P'] {
            let actions = a.handle_key(ch(c));
            assert!(actions.is_empty(), "终端焦点下 {c} 不应产生动作：{actions:?}");
        }

        // SFTP 焦点下同名键保持 SFTP 原有语义。
        let mut s = app_with_sftp();
        s.focus = Focus::Sftp;
        let actions = s.handle_key(ch('d'));
        assert!(matches!(actions.as_slice(), [Action::SftpDownload { session: 7, .. }]), "{actions:?}");
        let actions = s.handle_key(ch('x'));
        assert!(matches!(actions.as_slice(), [Action::SftpRemove { session: 7 }]), "{actions:?}");
        let actions = s.handle_key(ch('r'));
        assert!(matches!(actions.as_slice(), [Action::SftpRename { session: 7 }]), "{actions:?}");
        let actions = s.handle_key(ch('h'));
        assert!(matches!(actions.as_slice(), [Action::SftpRefresh { session: 7 }]), "{actions:?}");
        assert!(s.sftp.as_ref().unwrap().show_hidden);
        assert_eq!(s.focus, Focus::Sftp, "SFTP 焦点下 h 仍切换隐藏文件而不是移动焦点");
        let actions = s.handle_key(ch('p'));
        assert!(actions.is_empty(), "SFTP 焦点下 p 不应触发 SetHostPassword：{actions:?}");
        let actions = s.handle_key(ch('P'));
        assert!(actions.is_empty(), "SFTP 焦点下 P 不应触发 SetHostKeyPassphrase：{actions:?}");
        // 大写全局键在 SFTP 下可用，小写 r/x 仍保留 SFTP 语义。
        let actions = s.handle_key(ch('R'));
        assert!(matches!(actions.as_slice(), [Action::Reconnect]), "{actions:?}");
        let actions = s.handle_key(ch('X'));
        assert!(matches!(actions.as_slice(), [Action::Disconnect]), "{actions:?}");
        let actions = s.handle_key(ch('I'));
        assert!(matches!(actions.as_slice(), [Action::ImportSshConfig]), "{actions:?}");
    }

    #[test]
    fn ctrl_o_is_no_longer_leader_in_command_mode() {
        let mut a = app();
        let actions = a.handle_key(ctrl('o'));
        assert!(actions.is_empty(), "命令模式 Ctrl+O 应被忽略：{actions:?}");
        assert!(a.sidebar_visible);
        assert_eq!(a.focus, Focus::Terminal);
        assert_eq!(a.mode, Mode::Command);
        // 没有 pending 状态残留：b 直接切换侧栏。
        let actions = a.handle_key(ch('b'));
        assert!(actions.is_empty());
        assert!(!a.sidebar_visible, "b 应直接切换侧栏");
    }

    #[test]
    fn old_leader_sequences_no_longer_apply() {
        let mut a = app();
        // 旧 Ctrl+O → n 不再打开新建主机；q 是命令模式全局单键退出。
        let actions = a.handle_key(ctrl('o'));
        assert!(actions.is_empty());
        let actions = a.handle_key(ch('n'));
        assert!(actions.is_empty(), "旧 leader n 不应再触发 NewHost：{actions:?}");
        assert!(!a.quit);
        a.handle_key(ch('q'));
        assert!(a.quit);
    }

    #[test]
    fn app_loads_config_with_legacy_leader_without_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[general]\nleader = \"ctrl+o\"\nsidebar_visible = true\n").unwrap();
        let cfg = AppConfig::load(&path).unwrap();
        let mut a = app_with(cfg);
        assert!(a.status.is_none(), "旧 leader 配置不应产生启动错误提示：{:?}", a.status);
        a.handle_key(ch('b'));
        assert!(!a.sidebar_visible);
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
        a.mode = Mode::Terminal;
        // 终端模式下 PgUp 属于本地回滚键，不产生转发给远端的动作。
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
    fn new_session_switch_keys_replace_terminal_tab() {
        let mut a = app();
        // 默认启动在命令模式：] / [ 切换下一个 / 上一个会话。
        assert_eq!(a.mode, Mode::Command);
        let actions = a.handle_key(KeyEvent::new(KeyCode::Char(']'), KeyModifiers::NONE));
        assert!(matches!(actions.as_slice(), [Action::NextSession]), "{actions:?}");
        let actions = a.handle_key(KeyEvent::new(KeyCode::Char('['), KeyModifiers::NONE));
        assert!(matches!(actions.as_slice(), [Action::PrevSession]), "{actions:?}");
        // 旧的 Tab 切换会话行为已迁移为循环切换可见面板焦点。
        let actions = a.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert!(actions.is_empty(), "Tab 不应再产生 NextSession：{actions:?}");
        assert_eq!(a.focus, Focus::Sidebar, "Tab 应把焦点从终端切到侧栏");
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
        h.credential_ref = Some("cred-id".into());
        h.key_passphrase_ref = Some("pass-id".into());
        let draft = HostDraft::from_host(&h);
        assert_eq!(draft.port, "2222");
        assert_eq!(draft.credential_ref.as_deref(), Some("cred-id"));
        assert_eq!(draft.key_passphrase_ref.as_deref(), Some("pass-id"));
        let back = draft.to_host();
        assert_eq!(back, h);
    }

    // ---- A. 主机编辑 / 新建修复 ---------------------------------------

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ch(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
    }

    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    fn editor_modal(host: &str, port: &str, username: &str, editing: bool) -> HostEditorModal {
        let mut m = HostEditorModal::for_new_host(username);
        m.draft.host = host.into();
        m.draft.port = port.into();
        m.editing = editing;
        m
    }

    #[test]
    fn new_host_full_flow_saves_persists_and_selects() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let mut a = app();
        a.modal = Some(Modal::HostEditor(HostEditorModal::for_new_host("root")));

        // 初始在字段 0（名称）编辑状态：逐个输入字符，模态框必须保持打开。
        for c in "prod".chars() {
            let actions = a.handle_key(ch(c));
            assert!(actions.is_empty());
            assert!(matches!(a.modal, Some(Modal::HostEditor(_))), "输入时模态框不应消失");
        }
        // Enter 结束名称编辑；↓ 到主机字段；Enter 进入编辑；输入主机地址。
        a.handle_key(key(KeyCode::Enter));
        a.handle_key(key(KeyCode::Down));
        a.handle_key(key(KeyCode::Enter));
        for c in "10.9.8.7".chars() {
            a.handle_key(ch(c));
        }
        a.handle_key(key(KeyCode::Enter));
        // 移到端口字段，清空默认的 22，输入 2222。
        a.handle_key(key(KeyCode::Down));
        a.handle_key(key(KeyCode::Enter));
        a.handle_key(key(KeyCode::Backspace));
        a.handle_key(key(KeyCode::Backspace));
        for c in "2222".chars() {
            a.handle_key(ch(c));
        }
        // 仍在编辑端口时直接按 Ctrl+S：应保存且不会把 's' 插进字段。
        let actions = a.handle_key(ctrl('s'));
        assert!(a.modal.is_none(), "保存成功后模态框应关闭");
        let (draft, is_new) = match actions.as_slice() {
            [Action::SaveHost { draft, is_new }] => (draft.clone(), *is_new),
            other => panic!("期望 SaveHost，实际：{other:?}"),
        };
        assert!(is_new);
        assert_eq!(draft.name, "prod");
        assert_eq!(draft.host, "10.9.8.7");
        assert_eq!(draft.port, "2222", "Ctrl+S 不应把 's' 插入端口");
        assert_eq!(draft.username, "root");

        // 模拟 main：保存到临时 config 文件并重新加载校验。
        let idx = a.save_host(draft, is_new, &path).expect("保存应成功");
        assert_eq!(idx, 2, "新主机应追加到 hosts 末尾");
        assert_eq!(a.selected_host, 2, "保存后侧栏应选中新主机");
        assert_eq!(a.hosts.len(), 3);
        assert!(!a.hosts[2].id.is_empty());
        let mut ids: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for h in &a.hosts {
            assert!(ids.insert(h.id.as_str()), "主机 id 不应重复：{}", h.id);
        }
        let status = a.status.as_ref().expect("应有状态栏提示");
        assert_eq!(status.kind, StatusKind::Success);
        assert!(status.text.contains("主机已保存"), "{}", status.text);

        let loaded = AppConfig::load(&path).unwrap();
        assert_eq!(loaded.hosts.len(), 3);
        let saved = loaded.hosts.iter().find(|h| h.name == "prod").expect("重新加载后应有新主机");
        assert_eq!(saved.host, "10.9.8.7");
        assert_eq!(saved.port, 2222);
        assert_eq!(saved.username, "root");
        assert!(saved.credential_ref.is_none());
        assert_ne!(saved.id, "h1");
        assert_ne!(saved.id, "h2");
    }

    #[test]
    fn ctrl_s_while_editing_does_not_insert_s_and_other_ctrl_alt_combo_ignored() {
        let mut a = app();
        let mut m = HostEditorModal::for_new_host("root");
        m.draft.host = "example.com".into();
        m.field = 1;
        m.editing = true;
        a.modal = Some(Modal::HostEditor(m));

        // Ctrl+A / Alt+X 不应插入字面字符。
        a.handle_key(ctrl('a'));
        a.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::ALT));
        match a.modal.as_ref() {
            Some(Modal::HostEditor(h)) => assert_eq!(h.draft.host, "example.com"),
            other => panic!("模态框应保持打开：{other:?}"),
        }
        // Ctrl+S 在编辑状态保存，且不把 's' 写入主机字段。
        let actions = a.handle_key(ctrl('s'));
        assert!(a.modal.is_none());
        match actions.as_slice() {
            [Action::SaveHost { draft, .. }] => assert_eq!(draft.host, "example.com"),
            other => panic!("期望 SaveHost，实际：{other:?}"),
        }
    }

    #[test]
    fn host_editor_validation_keeps_modal_and_sets_error() {
        // 空 host
        let mut a = app();
        a.modal = Some(Modal::HostEditor(editor_modal("", "22", "root", true)));
        let actions = a.handle_key(ctrl('s'));
        assert!(actions.is_empty(), "校验失败不应产生 SaveHost：{actions:?}");
        match a.modal.as_ref() {
            Some(Modal::HostEditor(h)) => {
                assert!(h.error.as_deref().unwrap_or("").contains("主机"), "{:?}", h.error);
            }
            other => panic!("校验失败应保留模态框：{other:?}"),
        }

        // 非法端口：0 / 超界 / 非数字
        for bad in ["0", "65536", "abc", ""] {
            let mut a = app();
            a.modal = Some(Modal::HostEditor(editor_modal("10.0.0.1", bad, "root", false)));
            let actions = a.handle_key(ctrl('s'));
            assert!(actions.is_empty(), "非法端口 {bad:?} 不应产生 SaveHost");
            match a.modal.as_ref() {
                Some(Modal::HostEditor(h)) => {
                    let err = h.error.as_deref().unwrap_or("");
                    assert!(err.contains("端口"), "{bad:?} -> {err}");
                }
                other => panic!("校验失败应保留模态框：{other:?}"),
            }
        }

        // 空用户名
        let mut a = app();
        a.modal = Some(Modal::HostEditor(editor_modal("10.0.0.1", "22", "  ", false)));
        let actions = a.handle_key(ctrl('s'));
        assert!(actions.is_empty());
        match a.modal.as_ref() {
            Some(Modal::HostEditor(h)) => {
                assert!(h.error.as_deref().unwrap_or("").contains("用户名"), "{:?}", h.error);
            }
            other => panic!("校验失败应保留模态框：{other:?}"),
        }
    }

    #[test]
    fn host_editor_esc_first_ends_editing_then_cancels() {
        let mut a = app();
        a.modal = Some(Modal::HostEditor(HostEditorModal::for_new_host("root")));
        for c in "abc".chars() {
            a.handle_key(ch(c));
        }
        // 第一次 Esc：退出字段编辑，保留已输入内容，模态框不关闭。
        let actions = a.handle_key(key(KeyCode::Esc));
        assert!(actions.is_empty());
        match a.modal.as_ref() {
            Some(Modal::HostEditor(h)) => {
                assert!(!h.editing);
                assert_eq!(h.draft.name, "abc", "结束编辑不应丢失内容");
            }
            other => panic!("第一次 Esc 不应关闭模态框：{other:?}"),
        }
        // 第二次 Esc：取消并关闭。
        let actions = a.handle_key(key(KeyCode::Esc));
        assert!(actions.is_empty());
        assert!(a.modal.is_none());
    }

    #[test]
    fn editing_host_preserves_credential_refs_in_config() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let mut a = app();
        a.hosts[0].username = "root".into();
        a.hosts[0].credential_ref = Some("h1".into());
        a.hosts[0].key_passphrase_ref = Some("h1-key".into());
        let mut draft = HostDraft::from_host(&a.hosts[0]);
        assert_eq!(draft.credential_ref.as_deref(), Some("h1"));
        assert_eq!(draft.key_passphrase_ref.as_deref(), Some("h1-key"));
        draft.name = "alpha-edited".into();
        let idx = a.save_host(draft, false, &path).unwrap();
        assert_eq!(idx, 0);
        assert_eq!(a.hosts[0].name, "alpha-edited");
        assert_eq!(a.hosts[0].credential_ref.as_deref(), Some("h1"));
        assert_eq!(a.hosts[0].key_passphrase_ref.as_deref(), Some("h1-key"));

        let loaded = AppConfig::load(&path).unwrap();
        assert_eq!(loaded.hosts[0].credential_ref.as_deref(), Some("h1"));
        assert_eq!(loaded.hosts[0].key_passphrase_ref.as_deref(), Some("h1-key"));
    }

    // ---- B. 焦点切换 + Vim 模式 ----------------------------------------

    fn app_with_sftp() -> App {
        use crate::sftp::SftpEntry;
        let mut a = app();
        a.sftp_visible = true;
        a.sftp = Some(SftpPanel {
            session: 7,
            cwd: "/home/user".into(),
            entries: vec![
                SftpEntry {
                    name: "a.txt".into(),
                    path: "/home/user/a.txt".into(),
                    is_dir: false,
                    size: 12,
                    permissions: None,
                },
                SftpEntry {
                    name: "docs".into(),
                    path: "/home/user/docs".into(),
                    is_dir: true,
                    size: 0,
                    permissions: None,
                },
            ],
            selected: 0,
            show_hidden: false,
            busy: false,
            message: None,
        });
        a
    }

    #[test]
    fn default_mode_is_command_and_i_enters_terminal_esc_returns() {
        let mut a = app();
        assert_eq!(a.mode, Mode::Command);
        let actions = a.handle_key(ch('i'));
        assert!(actions.is_empty(), "i 只是切换模式，不发给远端：{actions:?}");
        assert_eq!(a.mode, Mode::Terminal);
        assert_eq!(a.focus, Focus::Terminal);
        let actions = a.handle_key(key(KeyCode::Esc));
        assert!(actions.is_empty(), "终端模式 Esc 不发给远端：{actions:?}");
        assert_eq!(a.mode, Mode::Command);
        // 焦点在终端时 Enter 也可进入终端模式。
        let actions = a.handle_key(key(KeyCode::Enter));
        assert!(actions.is_empty());
        assert_eq!(a.mode, Mode::Terminal);
        a.handle_key(key(KeyCode::Esc));
        assert_eq!(a.mode, Mode::Command);
    }

    #[test]
    fn command_mode_esc_without_session_is_noop() {
        let mut a = app();
        assert_eq!(a.mode, Mode::Command);
        let actions = a.handle_key(key(KeyCode::Esc));
        assert!(actions.is_empty());
        assert_eq!(a.mode, Mode::Command);
    }

    #[test]
    fn command_mode_h_l_arrow_move_focus_between_visible_panels() {
        let mut a = app();
        assert_eq!(a.focus, Focus::Terminal);
        a.handle_key(ch('l'));
        assert_eq!(a.focus, Focus::Sidebar);
        a.handle_key(ch('h'));
        assert_eq!(a.focus, Focus::Terminal);
        a.handle_key(key(KeyCode::Right));
        assert_eq!(a.focus, Focus::Sidebar);
        a.handle_key(key(KeyCode::Left));
        assert_eq!(a.focus, Focus::Terminal);

        // 有 SFTP 时 h/l 也参与循环。
        a.sftp_visible = true;
        a.focus = Focus::Terminal;
        a.handle_key(ch('l'));
        assert_eq!(a.focus, Focus::Sidebar);
        a.handle_key(ch('l'));
        assert_eq!(a.focus, Focus::Sftp);
        a.handle_key(ch('l'));
        assert_eq!(a.focus, Focus::Terminal);
        a.handle_key(ch('h'));
        assert_eq!(a.focus, Focus::Sftp);
    }

    #[test]
    fn current_focus_cycle_tab_shift_tab_include_sidebar() {
        // sidebar + terminal（SFTP 隐藏）
        let mut a = app();
        a.handle_key(key(KeyCode::Tab));
        assert_eq!(a.focus, Focus::Sidebar);
        a.handle_key(key(KeyCode::Tab));
        assert_eq!(a.focus, Focus::Terminal);
        a.handle_key(key(KeyCode::BackTab));
        assert_eq!(a.focus, Focus::Sidebar);
        a.handle_key(key(KeyCode::BackTab));
        assert_eq!(a.focus, Focus::Terminal);

        // sidebar + terminal + SFTP：修复了以前 Terminal → SFTP → Terminal 跳过侧栏的 bug
        a.sftp_visible = true;
        a.focus = Focus::Terminal;
        a.handle_key(key(KeyCode::Tab));
        assert_eq!(a.focus, Focus::Sidebar);
        a.handle_key(key(KeyCode::Tab));
        assert_eq!(a.focus, Focus::Sftp);
        a.handle_key(key(KeyCode::Tab));
        assert_eq!(a.focus, Focus::Terminal);
        a.handle_key(key(KeyCode::BackTab));
        assert_eq!(a.focus, Focus::Sftp);
        a.handle_key(key(KeyCode::BackTab));
        assert_eq!(a.focus, Focus::Sidebar);
        a.handle_key(key(KeyCode::BackTab));
        assert_eq!(a.focus, Focus::Terminal);
    }

    #[test]
    fn hidden_panels_are_skipped_in_focus_cycles() {
        let mut a = app();
        a.sidebar_visible = false;
        a.sftp_visible = true;
        a.focus = Focus::Terminal;
        a.handle_key(key(KeyCode::Tab));
        assert_eq!(a.focus, Focus::Sftp);
        a.handle_key(key(KeyCode::Tab));
        assert_eq!(a.focus, Focus::Terminal);
        a.handle_key(key(KeyCode::BackTab));
        assert_eq!(a.focus, Focus::Sftp);
        a.handle_key(key(KeyCode::BackTab));
        assert_eq!(a.focus, Focus::Terminal);

        a.sftp_visible = false;
        a.handle_key(key(KeyCode::Tab));
        assert_eq!(a.focus, Focus::Terminal, "只剩终端时焦点保持不变");
        a.handle_key(key(KeyCode::BackTab));
        assert_eq!(a.focus, Focus::Terminal);
    }

    #[test]
    fn command_mode_sidebar_j_k_g_g_enter() {
        let mut a = app();
        a.focus = Focus::Sidebar;
        assert_eq!(a.selected_host, 0);
        a.handle_key(ch('j'));
        assert_eq!(a.selected_host, 1);
        a.handle_key(ch('k'));
        assert_eq!(a.selected_host, 0);
        a.handle_key(ch('G'));
        assert_eq!(a.selected_host, 1);
        a.handle_key(ch('g'));
        assert_eq!(a.selected_host, 0);
        let actions = a.handle_key(key(KeyCode::Enter));
        assert!(matches!(actions.as_slice(), [Action::Connect { host_id, .. }] if host_id == "h1"));
        assert_eq!(a.focus, Focus::Terminal);
        assert_eq!(a.mode, Mode::Terminal);
    }

    #[test]
    fn command_mode_sftp_navigation_and_shortcuts_preserved() {
        let mut a = app_with_sftp();
        a.focus = Focus::Sftp;
        a.handle_key(ch('j'));
        assert_eq!(a.sftp.as_ref().unwrap().selected, 1);
        a.handle_key(ch('k'));
        assert_eq!(a.sftp.as_ref().unwrap().selected, 0);
        a.handle_key(ch('G'));
        assert_eq!(a.sftp.as_ref().unwrap().selected, 1);
        a.handle_key(ch('g'));
        assert_eq!(a.sftp.as_ref().unwrap().selected, 0);

        // 保留现有快捷操作键：h 切换隐藏文件（而不是移动焦点）。
        let actions = a.handle_key(ch('h'));
        assert!(a.sftp.as_ref().unwrap().show_hidden);
        assert!(matches!(actions.as_slice(), [Action::SftpRefresh { session: 7 }]));
        assert_eq!(a.focus, Focus::Sftp);

        let actions = a.handle_key(ch('u'));
        assert!(matches!(actions.as_slice(), [Action::SftpUpload { session: 7 }]));
        let actions = a.handle_key(ch('d'));
        assert!(matches!(actions.as_slice(), [Action::SftpDownload { session: 7, .. }]));
        let actions = a.handle_key(ch('n'));
        assert!(matches!(actions.as_slice(), [Action::SftpMkdir { session: 7 }]));
        let actions = a.handle_key(ch('r'));
        assert!(matches!(actions.as_slice(), [Action::SftpRename { session: 7 }]));
        let actions = a.handle_key(ch('x'));
        assert!(matches!(actions.as_slice(), [Action::SftpRemove { session: 7 }]));
        let actions = a.handle_key(ch('f'));
        assert!(matches!(actions.as_slice(), [Action::SftpRefresh { session: 7 }]));
        let actions = a.handle_key(ch('.'));
        assert!(matches!(actions.as_slice(), [Action::SftpEnterDir { session: 7, path }] if path == ".."));

        // l / → 从 SFTP 继续移动焦点；← 反向。
        a.handle_key(ch('l'));
        assert_eq!(a.focus, Focus::Terminal);
        a.handle_key(key(KeyCode::Left));
        assert_eq!(a.focus, Focus::Sftp);

        // Enter 在目录项上进入目录。
        a.handle_key(ch('j'));
        let actions = a.handle_key(key(KeyCode::Enter));
        assert!(matches!(
            actions.as_slice(),
            [Action::SftpEnterDir { session: 7, path }] if path == "/home/user/docs"
        ));
    }

    #[test]
    fn terminal_mode_ctrl_o_and_clipboard_work() {
        let mut a = app();
        a.mode = Mode::Terminal;
        // 终端模式下 Ctrl+O 不再被拦截为 leader，也不改动界面状态；没有会话时不产生动作。
        let actions = a.handle_key(ctrl('o'));
        assert!(actions.is_empty());
        assert!(a.sidebar_visible);
        assert_eq!(a.mode, Mode::Terminal);
        // 终端模式单键字母不应触发命令模式全局命令。
        let actions = a.handle_key(ch('q'));
        assert!(actions.is_empty());
        assert!(!a.quit);
        let actions = a.handle_key(ch('b'));
        assert!(actions.is_empty());
        assert!(a.sidebar_visible);
        // 复制 / 粘贴在终端模式下仍可用。
        let actions =
            a.handle_key(KeyEvent::new(KeyCode::Char('C'), KeyModifiers::CONTROL | KeyModifiers::SHIFT));
        assert!(matches!(actions.as_slice(), [Action::CopySelection]));
    }

    #[test]
    fn status_is_kept_within_ttl_and_cleared_after_it() {
        let mut a = app();
        a.set_status("正在连接", StatusKind::Info);
        a.force_redraw = false;
        let at = a.status.as_ref().unwrap().at;

        // 存活期内保留，不触发重绘。
        assert!(!a.expire_status(at + STATUS_TTL - Duration::from_millis(1)));
        assert!(a.status.is_some());
        assert!(!a.force_redraw);

        // 到点后清空并强制重绘。
        assert!(a.expire_status(at + STATUS_TTL));
        assert!(a.status.is_none());
        assert!(a.force_redraw);
    }

    #[test]
    fn error_status_lasts_longer_than_info_and_success() {
        assert_eq!(StatusKind::Info.ttl(), STATUS_TTL);
        assert_eq!(StatusKind::Success.ttl(), STATUS_TTL);
        assert_eq!(StatusKind::Error.ttl(), STATUS_ERROR_TTL);
        assert!(STATUS_ERROR_TTL > STATUS_TTL);

        let mut a = app();
        a.set_status("出错了", StatusKind::Error);
        let at = a.status.as_ref().unwrap().at;
        // Info 的存活时长已过，但 Error 仍保留。
        assert!(!a.expire_status(at + STATUS_TTL));
        assert!(a.status.is_some());
        assert!(a.expire_status(at + STATUS_ERROR_TTL));
        assert!(a.status.is_none());
    }

    #[test]
    fn expire_status_without_status_does_nothing() {
        let mut a = app();
        a.force_redraw = false;
        assert!(!a.expire_status(Instant::now()));
        assert!(a.status.is_none());
        assert!(!a.force_redraw);
    }

    #[test]
    fn repeated_sftp_hint_refreshes_timer() {
        let mut a = app();
        a.set_sftp_needs_connection();
        let old_at = a.status.as_ref().unwrap().at;
        // 把时间回拨到临近过期，再按一次 s 对应的提示，应重新计时。
        a.status.as_mut().unwrap().at = old_at - (STATUS_TTL - Duration::from_millis(100));
        a.set_sftp_needs_connection();
        let refreshed = a.status.as_ref().unwrap().at;
        assert!(refreshed > old_at - (STATUS_TTL - Duration::from_millis(100)));
        assert!(!a.expire_status(Instant::now()));
        assert!(a.status.is_some());
    }

    #[test]
    fn unconnected_s_key_emits_toggle_sftp_and_does_not_open_panel() {
        let mut a = app();
        a.active = None;
        let actions = a.handle_key(ch('s'));
        assert!(matches!(actions.as_slice(), [Action::ToggleSftp]));
        assert!(!a.sftp_visible);
        assert!(a.sftp.is_none());
    }
}
