//! 应用状态机与事件处理。
//!
//! 这里不包含任何绘制代码（见 [`crate::ui`]），只负责：
//! * 维护界面状态（主机列表、会话、模态框、SFTP 面板……）；
//! * 把 [`crossterm::event::Event`] 转换成 [`Action`]；
//! * 命中测试（鼠标双击主机列表）。

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Position, Rect};
use regex::Regex;
use tokio::sync::mpsc;

use crate::clipboard::{ClipboardBackend, SystemClipboard};
use crate::config::{validate_host_sort, validate_proxy_jump, AppConfig, AuthKind, HostConfig};
use crate::export::{ExportPayload, MergePlan, MergeSummary};
use crate::forward::{
    ForwardKind, ForwardRegistry, ForwardStats, ForwardsFile, PortForwardRule, RunningForward,
};
use crate::input::{WheelBatch, WheelDirection, WheelReducer};
use crate::keybind::{parse_specs, KeySpec};
use crate::keymap::{self, Context, Intent, KeyOverrides};
use crate::keys::encode_key;
use crate::menu::{menu_items, MenuCommand, MenuKind, BAR_MENUS};
use crate::platform::{Platform, TerminalEnv};
use crate::proxy::ProxyAuth;
use crate::search::{scroll_delta_to_reveal, search_terminal, SearchState};
use crate::session::{SessionId, SessionRecord, SessionState};
use crate::sftp::{SftpEntry, SftpResult, SftpSession};
use crate::snippet::Snippet;
use crate::ssh::{
    AuthRejectKind, CredentialAnswer, CredentialKind, CredentialRequest, HostKeyAcceptVerdict, ProxyConnect,
    Role, SshFailure,
};
use crate::transfer::{
    BatchOverwrite, FilePlan, ProgressCallback, TempLocation, TempTracker, TransferDirection, TransferJob,
    TransferJobKind, TransferOptions, TransferOutcome, TransferProgressInfo,
};
use crate::vault::{Credential, Vault};
use crate::workspace::{
    Container, ContainerId, Direction, FocusTarget, LayoutKind, Orient, PaneId, PanePlacement, PaneRecord,
    WorkspaceSet,
};
use zeroize::Zeroizing;

/// 拖选到达终端上下边缘时每个 tick 自动滚动的行数。
pub const DRAG_AUTOSCROLL_LINES: i32 = 2;
/// 鼠标 Up 丢失兜底：超过该时长没有新的拖动事件时自动收尾。
pub const MOUSE_DRAG_FALLBACK_TIMEOUT: Duration = Duration::from_secs(2);

/// 弹窗里可点击按钮的类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModalButton {
    /// 确定 / 保存 / 提交。
    Confirm,
    /// 取消。
    Cancel,
    /// 关闭（帮助 / 消息弹窗）。
    Close,
    /// 清空/取消全部（多选配对弹窗）。
    Clear,
    /// 凭证管理：新建。
    New,
    /// 凭证管理：编辑。
    Edit,
    /// 凭证管理：删除。
    Delete,
    /// 转发管理：启停 / 其他开关类按钮。
    Toggle,
    /// 本地浏览器：上级目录 / 其它返回类按钮。
    Parent,
    /// 本地浏览器：隐藏文件开关。
    ToggleHidden,
    /// 覆盖确认：全部覆盖。
    OverwriteAll,
    /// 覆盖确认：跳过。
    Skip,
    /// 覆盖确认：全部跳过。
    SkipAll,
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

/// 会话栏中一枚 chip 的命中矩形。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionChipHit {
    /// 对应会话记录 id。
    pub session_id: SessionId,
    /// 在 `App::sessions` 中的下标。
    pub index: usize,
    /// chip 整体区域（点击主体切换会话）。
    pub rect: Rect,
    /// 关闭 `✕` 命中区域（位于 chip 最右 1 列）。
    pub close_rect: Rect,
}

/// 认证失败占位页上的可点击动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaceholderAction {
    /// 等价于按 `p`：打开认证恢复弹窗。
    AuthRecovery,
    /// 等价于按 `R`：重试连接。
    Reconnect,
}

/// 认证失败占位页动作命中矩形（每帧计算）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaceholderActionHit {
    pub rect: Rect,
    pub action: PlaceholderAction,
    pub session_id: SessionId,
}

/// 界面布局（每帧计算，供命中测试使用）。
#[derive(Debug, Clone, Default)]
pub struct Layout {
    /// 终端区域。
    pub terminal: ratatui::layout::Rect,
    /// 工作区栏区域（隐藏时为 `None`）。
    pub workspace_bar: Option<ratatui::layout::Rect>,
    /// 工作区 chip 命中矩形（工作区编号 1..=9）。
    pub workspace_chips: Vec<(ratatui::layout::Rect, u8)>,
    /// 会话/Tab 栏区域（隐藏时为 `None`）。
    pub session_bar: Option<ratatui::layout::Rect>,
    /// 会话栏中可见 chip 的命中矩形（渲染顺序，resize 后重算）。
    pub session_chips: Vec<SessionChipHit>,
    /// 侧栏区域（`None` 表示折叠）。
    pub sidebar: Option<ratatui::layout::Rect>,
    /// SFTP 面板区域。
    pub sftp: Option<ratatui::layout::Rect>,
    /// 状态栏区域。
    pub status: ratatui::layout::Rect,
    /// 底部动态快捷键提示栏区域（位于状态栏上方）。
    pub key_bar: ratatui::layout::Rect,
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
    /// 当前可见 Pane 的矩形（用于点击、双击与方向性焦点）。
    pub pane_rects: Vec<(PaneId, Rect)>,
    /// 当前可见分割线命中矩形与对应容器/方向。
    pub split_handles: Vec<(Rect, ContainerId, Orient)>,
    /// 每个可见 Split 容器整体区域（拖动分割线计算比例用）。
    pub split_areas: Vec<(ContainerId, Rect)>,
    /// Stacked 容器的标题条（区域、子标题列表、active 下标）。
    pub stack_titles: Vec<(Rect, Vec<String>, usize)>,
    /// 与 `stack_titles` 一一对应的容器 id（用于容器焦点高亮）。
    pub stack_title_containers: Vec<ContainerId>,
    /// 当前布局中可见的容器 id（Split / Tabbed / Stacked；最大化时仅含可见子树）。
    pub visible_containers: Vec<ContainerId>,
    /// Stacked 与嵌套 Tabbed 标题条中每个子项的可点击矩形：`(rect, 容器 id, 子项下标)`。
    pub stack_title_items: Vec<(Rect, ContainerId, usize)>,
    /// 认证失败占位页上 `p` / `R` 行的可点击矩形。
    pub placeholder_actions: Vec<PlaceholderActionHit>,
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
    /// 上下文菜单针对的会话 id（会话 chip 右键菜单使用）。
    pub session_target: Option<SessionId>,
}

/// 焦点区域。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Terminal,
    Sidebar,
    Sftp,
}

/// 当前滚轮手势作用的区域（R12）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WheelTarget {
    Terminal,
    Modal,
    Sidebar,
    Sftp,
    Ignore,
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

/// 可注入时钟抽象（空闲自动锁定单测使用）。
pub trait Clock: Send {
    fn now(&self) -> Instant;
}

/// 系统时钟（默认）。
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// 锁定模态框状态（R7：自动锁定后要求输入主密码解锁）。
#[derive(Debug)]
pub struct LockedModal {
    pub input: String,
    pub error: Option<String>,
    /// 锁定前打开的无关模态框（解锁后恢复；凭据/密码类模态框在锁定时关闭并重新排队凭据请求）。
    pub resume: Option<Box<Modal>>,
}

/// 主密码对话框状态。
#[derive(Debug, Clone)]
pub struct MasterPasswordModal {
    pub input: String,
    /// 输入光标（按 Unicode 字符边界计，0..=字符数）。
    pub cursor: usize,
    pub error: Option<String>,
    pub confirm: bool,
}

/// 导出配置对话框状态（R7：路径 + 导出密码 + 确认，密码掩码）。
#[derive(Debug, Clone)]
pub struct ExportConfigModal {
    pub path: String,
    pub password: Zeroizing<String>,
    pub confirm: Zeroizing<String>,
    /// 当前字段：0 路径、1 导出密码、2 确认密码。
    pub field: usize,
    pub notice: Option<String>,
    pub error: Option<String>,
}

impl ExportConfigModal {
    pub fn new(path: String, notice: Option<String>) -> Self {
        Self {
            path,
            password: Zeroizing::new(String::new()),
            confirm: Zeroizing::new(String::new()),
            field: 0,
            notice,
            error: None,
        }
    }

    pub fn field_value_at(&self, idx: usize) -> String {
        match idx {
            0 => self.path.clone(),
            1 => mask_secret(&self.password),
            2 => mask_secret(&self.confirm),
            _ => String::new(),
        }
    }

    pub fn field_value(&self) -> String {
        self.field_value_at(self.field)
    }

    pub fn field_value_mut(&mut self) -> Option<&mut String> {
        match self.field {
            0 => Some(&mut self.path),
            1 => Some(&mut *self.password),
            2 => Some(&mut *self.confirm),
            _ => None,
        }
    }
}

fn mask_secret(secret: &str) -> String {
    if secret.is_empty() {
        "（空）".to_string()
    } else {
        "*".repeat(secret.chars().count())
    }
}

/// 文本输入弹窗的可见光标标记。
///
/// 该标记只用于 UI 显示，不改变输入字符串本身；掩码模式下永远只显示 `*`，
/// 不会把密码/口令的明文写入渲染缓冲。
pub const INPUT_CURSOR_MARKER: &str = "▏";

/// 文本输入的 Unicode 字符数（光标位置上限）。
pub fn input_char_len(input: &str) -> usize {
    input.chars().count()
}

/// 把光标钳制到输入字符串的字符边界内。
pub fn clamp_input_cursor(input: &str, cursor: &mut usize) {
    *cursor = (*cursor).min(input_char_len(input));
}

fn input_char_byte(input: &str, cursor: usize) -> usize {
    input.char_indices().nth(cursor).map(|(i, _)| i).unwrap_or(input.len())
}

/// 在光标处插入一个字符并把光标后移。
pub fn insert_input_char(input: &mut String, cursor: &mut usize, c: char) {
    clamp_input_cursor(input, cursor);
    let byte = input_char_byte(input, *cursor);
    input.insert(byte, c);
    *cursor += 1;
}

/// 删除光标前的一个字符并把光标前移（正确处理 UTF-8 多字节字符）。
pub fn backspace_input(input: &mut String, cursor: &mut usize) {
    clamp_input_cursor(input, cursor);
    if *cursor == 0 {
        return;
    }
    let prev = *cursor - 1;
    let start = input.char_indices().nth(prev).map(|(i, _)| i).unwrap_or(0);
    let end = input_char_byte(input, *cursor);
    input.replace_range(start..end, "");
    *cursor = prev;
}

/// 鼠标点击列 → 输入字符边界。
///
/// `masked=true` 时每个字符固定显示 1 列 `*`；普通文本时按 `unicode-width`
/// 计算宽字符/组合字符的显示列，并把点击位置映射到最近的字符边界。
pub fn input_cursor_for_column(input: &str, column: usize, masked: bool) -> usize {
    let len = input_char_len(input);
    if masked {
        return column.min(len);
    }
    let mut used = 0usize;
    for (idx, ch) in input.chars().enumerate() {
        let width = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if width == 0 {
            continue;
        }
        let boundary = used + width.div_ceil(2);
        if column < boundary {
            return idx;
        }
        used += width;
    }
    len
}

/// 渲染带可见光标的输入文本。
///
/// 掩码模式下每个输入字符都只显示为 `*`，光标标记插入在对应字符边界；
/// 空输入也显示光标，便于确认焦点。
pub fn render_input_with_cursor(input: &str, cursor: usize, masked: bool) -> String {
    let len = input_char_len(input);
    let cursor = cursor.min(len);
    let mut out = String::new();
    for (idx, ch) in input.chars().enumerate() {
        if idx == cursor {
            out.push_str(INPUT_CURSOR_MARKER);
        }
        if masked {
            out.push('*');
        } else {
            out.push(ch);
        }
    }
    if cursor == len {
        out.push_str(INPUT_CURSOR_MARKER);
    }
    out
}

/// 导入配置对话框状态（R7：路径 + 导入密码，密码掩码）。
#[derive(Debug, Clone)]
pub struct ImportConfigModal {
    pub path: String,
    pub password: Zeroizing<String>,
    /// 当前字段：0 路径、1 导入密码。
    pub field: usize,
    pub error: Option<String>,
}

impl ImportConfigModal {
    pub fn new() -> Self {
        Self { path: String::new(), password: Zeroizing::new(String::new()), field: 0, error: None }
    }

    pub fn field_value_at(&self, idx: usize) -> String {
        match idx {
            0 => self.path.clone(),
            1 => mask_secret(&self.password),
            _ => String::new(),
        }
    }

    pub fn field_value(&self) -> String {
        self.field_value_at(self.field)
    }

    pub fn field_value_mut(&mut self) -> Option<&mut String> {
        match self.field {
            0 => Some(&mut self.path),
            1 => Some(&mut *self.password),
            _ => None,
        }
    }
}

impl Default for ImportConfigModal {
    fn default() -> Self {
        Self::new()
    }
}

/// 等待覆盖确认的导出任务（密码 Zeroizing；不写日志/Debug）。
pub struct PendingExport {
    pub path: PathBuf,
    pub password: Zeroizing<String>,
    pub payload: ExportPayload,
}

impl std::fmt::Debug for PendingExport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingExport")
            .field("path", &self.path)
            .field("password", &"***")
            .field("credentials", &self.payload.credentials.len())
            .finish()
    }
}

/// 等待确认的导入合并计划。
pub struct PendingImport {
    pub plan: MergePlan,
    pub summary: MergeSummary,
}

impl std::fmt::Debug for PendingImport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // 不输出合并后凭据明文。
        f.debug_struct("PendingImport").field("summary", &self.summary).finish()
    }
}

/// 修改主密码对话框状态（R7：旧密码 + 新密码 + 确认，均掩码显示）。
#[derive(Debug, Clone, Default)]
pub struct ChangeMasterPasswordModal {
    pub old: String,
    pub new: String,
    pub confirm: String,
    /// 当前字段：0 旧密码、1 新密码、2 确认新密码。
    pub field: usize,
    pub error: Option<String>,
}

impl ChangeMasterPasswordModal {
    pub fn field_value_at(&self, idx: usize) -> String {
        let raw = match idx {
            0 => &self.old,
            1 => &self.new,
            2 => &self.confirm,
            _ => return String::new(),
        };
        if raw.is_empty() {
            "（空）".to_string()
        } else {
            "*".repeat(raw.chars().count())
        }
    }

    pub fn field_value_mut(&mut self) -> &mut String {
        match self.field {
            0 => &mut self.old,
            1 => &mut self.new,
            _ => &mut self.confirm,
        }
    }
}

/// 凭据来源。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredentialSource {
    /// 来自凭据库。
    Vault(String),
    /// 手动输入。
    Manual,
}

/// 连接流程目标：新会话或认证失败后的同会话重试。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionOrigin {
    New {
        host_id: String,
        placement: PanePlacement,
    },
    RetrySession {
        session_id: SessionId,
    },
    /// 认证失败后的“更换凭证/手动输入”，只作用于指定槽位。
    Recovery {
        session_id: SessionId,
        slot: crate::session::CredentialSlot,
    },
}

impl ConnectionOrigin {
    pub fn host_id<'a>(&'a self, sessions: &'a [SessionRecord]) -> Option<&'a str> {
        match self {
            ConnectionOrigin::New { host_id, .. } => Some(host_id),
            ConnectionOrigin::RetrySession { session_id } => {
                sessions.iter().find(|r| r.id == *session_id).map(|r| r.host_id.as_str())
            }
            ConnectionOrigin::Recovery { session_id: _, slot } => {
                let _ = sessions;
                Some(slot.host_id.as_str())
            }
        }
    }
}

/// 侧栏显示行（grouped 模式的组标题不参与主机选择/命中）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SidebarRow {
    GroupHeader { name: String, color: Option<String>, count: usize },
    Host { index: usize },
}

/// 一个工作区 Tab 的视图信息（根 Tabbed 的一个子节点或旧会话回退）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabEntry {
    pub tab_index: usize,
    pub pane: PaneId,
    pub session_id: Option<SessionId>,
    pub title: String,
    pub state: Option<SessionState>,
    pub host_id: Option<String>,
}

/// 主机选择器弹窗（新 Tab / 分屏共用；取消不创建空 Pane）。
#[derive(Debug, Clone)]
pub struct HostPickerModal {
    pub placement: PanePlacement,
    pub selected: usize,
    pub filter: FilterState,
    pub error: Option<String>,
}

/// 正在拖动的分割线状态。
#[derive(Debug, Clone, Copy)]
pub struct SplitDragState {
    pub container: ContainerId,
    pub orient: Orient,
    pub area: Rect,
    pub origin: u16,
    pub original_ratio: f32,
}

/// 登录凭据选择弹窗条目（非秘密元数据 + 可用性标记）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginCredentialItem {
    /// `None` 表示手动输入。
    pub credential_id: Option<String>,
    pub label: String,
    pub has_password: bool,
    pub has_key_passphrase: bool,
    pub current: bool,
}

/// 连接前/更换凭证弹窗（只列配对凭证；未配对时列全部 + 手动）。
#[derive(Debug, Clone)]
pub struct LoginCredentialChooserModal {
    pub origin: ConnectionOrigin,
    pub host_id: String,
    pub host_label: String,
    pub title: String,
    pub items: Vec<LoginCredentialItem>,
    pub selected: usize,
    pub include_manual: bool,
}

/// 凭据列表项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialItem {
    pub id: String,
    pub label: String,
    pub source: CredentialSource,
}

/// 凭据选择的目标。
pub enum CredentialTarget {
    /// SSH 协议层认证/口令/代理凭据请求。
    ProtocolAuth { request: CredentialRequest },
    /// 远端 shell 里的密码提示。
    ShellPrompt { session: SessionId },
}

impl std::fmt::Debug for CredentialTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CredentialTarget::ProtocolAuth { request } => {
                f.debug_struct("ProtocolAuth").field("request", request).finish()
            }
            CredentialTarget::ShellPrompt { session } => {
                f.debug_struct("ShellPrompt").field("session", session).finish()
            }
        }
    }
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
    /// 当前绑定凭证的显示摘要（仅用于编辑器展示，不影响保存）。
    pub credential_name: Option<String>,
    /// 当前选择的跳板机显示名（仅用于展示，不影响保存）。
    pub jump_name: Option<String>,
    /// 当前选择的代理凭证显示名（仅用于展示，不影响保存）。
    pub proxy_credential_name: Option<String>,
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
                credential_refs: Vec::new(),
                proxy_jump: None,
                proxy_url: String::new(),
                proxy_auth_ref: None,
                group: String::new(),
                color: None,
                tags: String::new(),
                favorite: false,
                last_connected_at: 0,
            },
            field: 0,
            editing: true,
            is_new: true,
            error: None,
            credential_name: None,
            jump_name: None,
            proxy_credential_name: None,
        }
    }

    /// 构造“编辑已有主机”弹窗，`credential_name` 为已配对凭证的显示摘要。
    pub fn for_existing(host: &HostConfig, credential_name: Option<String>) -> Self {
        Self {
            draft: HostDraft::from_host(host),
            field: 0,
            editing: false,
            is_new: false,
            error: None,
            credential_name,
            jump_name: None,
            proxy_credential_name: None,
        }
    }

    /// 凭证字段的展示值：多选配对摘要；未配对显示「（未配对）」。
    pub fn credential_display(&self) -> String {
        if self.draft.credential_refs.is_empty() {
            "（未配对）".to_string()
        } else if let Some(summary) = self.credential_name.as_deref().filter(|s| !s.trim().is_empty()) {
            summary.to_string()
        } else if self.draft.credential_refs.len() == 1 {
            format!("{}（已配对）", self.draft.credential_refs[0])
        } else {
            format!("{} 个已配对凭证", self.draft.credential_refs.len())
        }
    }

    /// 颜色字段展示：三态。
    pub fn color_display(&self) -> String {
        match self.draft.color.as_deref() {
            None => match self.draft.group.trim() {
                "" => "跟随分组".to_string(),
                g => format!("跟随分组（{g}）"),
            },
            Some(c) if c.eq_ignore_ascii_case("none") => "无颜色".to_string(),
            Some(c) => format!("■ {c}"),
        }
    }

    /// 跳板机字段的展示值：未设置显示「（无）」，否则显示跳板机名称或 id。
    pub fn jump_display(&self) -> String {
        match self.draft.proxy_jump.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            None => "（无）".to_string(),
            Some(id) => self.jump_name.clone().unwrap_or_else(|| id.to_string()),
        }
    }

    /// 代理凭证字段的展示值：未设置显示「（无 / 需要时交互输入）」。
    pub fn proxy_credential_display(&self) -> String {
        match self.draft.proxy_auth_ref.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            None => "（无 / 需要时交互输入）".to_string(),
            Some(id) => self.proxy_credential_name.clone().unwrap_or_else(|| id.to_string()),
        }
    }
}

/// 组管理列表行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupRow {
    pub name: String,
    pub color: Option<String>,
    pub host_count: usize,
}

/// 分组管理模态框。
#[derive(Debug, Clone)]
pub struct GroupManagerModal {
    pub selected: usize,
    pub error: Option<String>,
    /// 从主机编辑器分组选择器进入时保留现场，关闭后返回。
    pub return_host_editor: Option<Box<HostEditorModal>>,
}

/// 新建 / 重命名组弹窗（可选颜色）。
#[derive(Debug, Clone)]
pub struct GroupNameEditorModal {
    pub original: Option<String>,
    pub input: String,
    pub color: Option<String>,
    pub field: usize,
    pub error: Option<String>,
    /// 从主机编辑器“新建分组…”进入时，保存后写回 host draft.group。
    pub return_host_editor: Option<Box<HostEditorModal>>,
}

/// 主机编辑器分组选择项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GroupChoice {
    None,
    Existing(String),
    New,
    Manage,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupChooserItem {
    pub label: String,
    pub color: Option<String>,
    pub choice: GroupChoice,
}

/// 主机编辑器分组选择器模态框。
#[derive(Debug, Clone)]
pub struct GroupChooserModal {
    pub host_editor: Box<HostEditorModal>,
    pub items: Vec<GroupChooserItem>,
    pub selected: usize,
}

/// 组管理“分配主机”多选弹窗。
#[derive(Debug, Clone)]
pub struct GroupAssignModal {
    pub group: String,
    pub selected: usize,
    pub checked: Vec<bool>,
    pub error: Option<String>,
}

/// 颜色选择器目标。
#[derive(Debug, Clone)]
pub enum ColorPickerTarget {
    Host(Box<HostEditorModal>),
    Group(String),
    /// 新建/重命名组弹窗内的颜色字段：选择后返回组名编辑器。
    GroupDraft(Box<GroupNameEditorModal>),
}

/// 颜色选择器项值。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ColorPickerValue {
    Follow,
    None,
    Color(String),
    Custom,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColorPickerItem {
    pub label: String,
    pub swatch: Option<String>,
    pub value: ColorPickerValue,
}

/// 主机/组颜色选择弹窗（调色板 + 自定义 #RRGGBB）。
#[derive(Debug, Clone)]
pub struct ColorPickerModal {
    pub target: ColorPickerTarget,
    pub items: Vec<ColorPickerItem>,
    pub selected: usize,
    pub custom_active: bool,
    pub custom_input: String,
    pub error: Option<String>,
}

/// 设置分类。
pub const SETTING_CATEGORIES: [&str; 4] = ["外观/主题", "终端/显示", "工作区/连接", "行为"];

/// 设置项控件类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingKind {
    Bool,
    Choice(&'static [&'static str]),
    Text,
    Integer,
}

/// 一条设置项的静态元数据（生效时机必须显示给用户）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettingDef {
    pub key: &'static str,
    pub label: &'static str,
    /// 中文生效时机，如“即时生效”“新会话生效”“下次启动生效”。
    pub timing: &'static str,
    pub kind: SettingKind,
}

/// 返回某分类的设置项列表。
pub fn setting_defs(category: usize) -> Vec<SettingDef> {
    let bool_kind = SettingKind::Bool;
    match category {
        0 => vec![
            SettingDef {
                key: "theme",
                label: "主题",
                timing: "即时生效",
                kind: SettingKind::Choice(&crate::config::THEMES),
            },
            SettingDef {
                key: "key_bar", label: "快捷键提示栏", timing: "即时生效", kind: bool_kind
            },
            SettingDef {
                key: "workspace_bar", label: "工作区栏", timing: "即时生效", kind: bool_kind
            },
            SettingDef {
                key: "session_bar", label: "会话/Tab 栏", timing: "即时生效", kind: bool_kind
            },
            SettingDef {
                key: "sidebar_group_mode",
                label: "侧栏分组显示",
                timing: "即时生效",
                kind: SettingKind::Choice(&["grouped", "flat"]),
            },
            SettingDef {
                key: "sidebar_visible", label: "显示侧栏", timing: "即时生效", kind: bool_kind
            },
            SettingDef {
                key: "sidebar_width",
                label: "侧栏宽度",
                timing: "即时生效",
                kind: SettingKind::Integer,
            },
            SettingDef {
                key: "sftp_visible", label: "SFTP 默认显示", timing: "即时生效", kind: bool_kind
            },
        ],
        1 => vec![
            SettingDef {
                key: "term", label: "远端 TERM", timing: "新会话生效", kind: SettingKind::Text
            },
            SettingDef {
                key: "color_mode",
                label: "远端色彩模式",
                timing: "新会话生效",
                kind: SettingKind::Choice(&crate::config::COLOR_MODES),
            },
            SettingDef {
                key: "wheel_scroll_lines",
                label: "滚轮行数",
                timing: "即时生效",
                kind: SettingKind::Integer,
            },
            SettingDef {
                key: "bell_enabled", label: "响铃提示", timing: "即时生效", kind: bool_kind
            },
            SettingDef {
                key: "persist_scrollback_lines",
                label: "保存回滚行数",
                timing: "保存/下次启动生效",
                kind: SettingKind::Integer,
            },
        ],
        2 => vec![
            SettingDef {
                key: "restore_workspace",
                label: "恢复工作区",
                timing: "下次启动生效",
                kind: SettingKind::Choice(&["layout", "off"]),
            },
            SettingDef {
                key: "restore_auto_connect",
                label: "恢复后自动连接",
                timing: "下次启动生效",
                kind: bool_kind,
            },
            SettingDef {
                key: "window_mod_key",
                label: "窗口 Mod 键",
                timing: "即时生效",
                kind: SettingKind::Choice(&crate::config::WINDOW_MOD_KEYS),
            },
            SettingDef {
                key: "window_mod_in_terminal",
                label: "终端模式拦截窗口键",
                timing: "即时生效",
                kind: bool_kind,
            },
            SettingDef {
                key: "auto_reconnect",
                label: "自动重连",
                timing: "即时/下次连接生效",
                kind: bool_kind,
            },
            SettingDef {
                key: "auto_reconnect_max_attempts",
                label: "自动重连次数",
                timing: "即时/下次连接生效",
                kind: SettingKind::Integer,
            },
            SettingDef {
                key: "keepalive_interval_secs",
                label: "保活间隔（秒）",
                timing: "即时/下次连接生效",
                kind: SettingKind::Integer,
            },
            SettingDef {
                key: "keepalive_max_misses",
                label: "保活最大未响应",
                timing: "即时/下次连接生效",
                kind: SettingKind::Integer,
            },
            SettingDef {
                key: "connect_timeout_secs",
                label: "连接超时（秒）",
                timing: "即时/下次连接生效",
                kind: SettingKind::Integer,
            },
        ],
        3 => vec![
            SettingDef {
                key: "host_sort",
                label: "主机排序",
                timing: "即时生效",
                kind: SettingKind::Choice(&["manual", "name", "recent"]),
            },
            SettingDef {
                key: "download_dir",
                label: "下载目录",
                timing: "即时生效",
                kind: SettingKind::Text,
            },
            SettingDef {
                key: "show_hidden_files",
                label: "SFTP 显示隐藏文件",
                timing: "即时生效",
                kind: bool_kind,
            },
            SettingDef {
                key: "modal_click_outside_closes",
                label: "点击弹窗外关闭",
                timing: "即时生效",
                kind: bool_kind,
            },
        ],
        _ => Vec::new(),
    }
}

/// 设置面板模态框状态。
#[derive(Debug, Clone)]
pub struct SettingsModal {
    pub category: usize,
    pub selected: usize,
    pub editing: bool,
    pub input: String,
    pub error: Option<String>,
}

/// 凭证管理列表里的一行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialRow {
    pub id: String,
    pub name: String,
    pub username: String,
    pub has_password: bool,
    pub has_key_passphrase: bool,
    /// 引用该凭证的主机数量（credential_refs / key_passphrase_ref / proxy_auth_ref）。
    pub ref_count: usize,
}

/// 凭证管理模态框（独立管理入口 C / 菜单「凭证管理…」）。
#[derive(Debug, Clone, Default)]
pub struct CredentialManagerModal {
    pub entries: Vec<CredentialRow>,
    pub selected: usize,
    pub error: Option<String>,
    /// 非空表示正在等待删除确认的凭证 id。
    pub delete_target: Option<String>,
    /// 本次打开管理弹窗后是否已重新验证主密码。
    pub plaintext_verified: bool,
    /// 是否正在显示选中凭证的明文（仅临时渲染状态）。
    pub plaintext_shown: bool,
    /// 60 秒无键鼠事件的自动隐藏截止时间。
    pub plaintext_until: Option<Instant>,
}

/// 查看密码明文前的主密码验证弹窗（输入始终掩码，验证在后台线程）。
#[derive(Debug)]
pub struct PlaintextVerifyModal {
    pub target_id: String,
    pub input: Zeroizing<String>,
    pub verifying: bool,
    pub error: Option<String>,
}

/// 凭证编辑框保存/取消后返回的位置。
#[derive(Debug, Clone)]
pub enum CredentialReturn {
    /// 返回凭证管理列表。
    Manager,
    /// 返回主机编辑器（内联新建凭证时），并自动绑定。
    HostEditor(Box<HostEditorModal>),
    /// 返回主机编辑器的多选配对弹窗（内联新建凭证并配对）。
    HostPairing(Box<CredentialPairModal>),
    /// 侧栏 p / 菜单「设置登录密码」：保存后绑定到该主机并同步配置。
    HostPassword { host_id: String },
    /// 直接关闭（例如编辑后无需返回列表）。
    Close,
}

/// 凭证新建 / 编辑模态框。
#[derive(Debug, Clone)]
pub struct CredentialEditorModal {
    /// `None` 表示新建；`Some(id)` 表示编辑已有凭证（重命名也在其中完成）。
    pub id: Option<String>,
    pub name: String,
    pub username: String,
    /// 新输入的密码（编辑时留空表示保持原密码，除非勾选清除）。
    pub password: String,
    /// 新输入的私钥口令（编辑时留空表示保持原口令，除非勾选清除）。
    pub key_passphrase: String,
    /// 编辑时显式清除已保存密码 / 私钥口令。
    pub clear_password: bool,
    pub clear_key_passphrase: bool,
    /// 当前字段：0 名称、1 用户名、2 密码、3 私钥口令、4 清除密码、5 清除口令。
    pub field: usize,
    pub editing: bool,
    pub error: Option<String>,
    pub return_to: CredentialReturn,
}

impl CredentialEditorModal {
    /// 字段名列表（编辑已有凭证时显示清除开关）。
    pub fn field_names(&self) -> Vec<&'static str> {
        let mut names = vec!["名称", "用户名", "密码", "私钥口令"];
        if self.id.is_some() {
            names.push("清除已存密码");
            names.push("清除已存口令");
        }
        names
    }

    pub fn field_count(&self) -> usize {
        self.field_names().len()
    }

    /// 字段是否可直接输入文本。
    pub fn is_text_field(idx: usize) -> bool {
        idx <= 3
    }

    /// 某个字段的展示值（密码/口令用掩码，绝不显示明文）。
    pub fn field_value_at(&self, idx: usize) -> String {
        match idx {
            0 => self.name.clone(),
            1 => self.username.clone(),
            2 => self.masked_secret(&self.password, "（未填写）"),
            3 => self.masked_secret(&self.key_passphrase, "（未填写）"),
            4 => {
                if self.clear_password {
                    "是".to_string()
                } else {
                    "否".to_string()
                }
            }
            5 => {
                if self.clear_key_passphrase {
                    "是".to_string()
                } else {
                    "否".to_string()
                }
            }
            _ => String::new(),
        }
    }

    fn masked_secret(&self, value: &str, empty: &str) -> String {
        if value.is_empty() {
            empty.to_string()
        } else {
            "*".repeat(value.chars().count())
        }
    }

    pub fn field_value(&self) -> String {
        self.field_value_at(self.field)
    }

    pub fn field_value_mut(&mut self) -> Option<&mut String> {
        match self.field {
            0 => Some(&mut self.name),
            1 => Some(&mut self.username),
            2 => Some(&mut self.password),
            3 => Some(&mut self.key_passphrase),
            _ => None,
        }
    }
}

/// 主机编辑器里的凭证选择项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredentialChoice {
    /// 使用已有凭证 id。
    Use(String),
    /// 新建凭证。
    New,
    /// 不使用凭证（手动输入密码）。
    None,
}

/// 主机编辑器凭证选择列表项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialChooserItem {
    pub label: String,
    pub choice: CredentialChoice,
}

/// 登录凭证多选配对条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairingItem {
    pub id: String,
    pub label: String,
    pub checked: bool,
    pub valid: bool,
    pub has_password: bool,
    pub has_key_passphrase: bool,
}

/// 主机编辑器“登录凭证（可多选）”配对弹窗。
#[derive(Debug, Clone)]
pub struct CredentialPairModal {
    pub host_editor: Box<HostEditorModal>,
    pub items: Vec<PairingItem>,
    pub selected: usize,
    pub error: Option<String>,
}

impl CredentialPairModal {
    pub fn checked_ids(&self) -> Vec<String> {
        self.items.iter().filter(|i| i.checked).map(|i| i.id.clone()).collect()
    }

    pub fn summary(&self) -> String {
        let labels: Vec<&str> = self.items.iter().filter(|i| i.checked).map(|i| i.label.as_str()).collect();
        match labels.len() {
            0 => "（未配对）".to_string(),
            1 => labels[0].to_string(),
            2 => format!("{}、{}", labels[0], labels[1]),
            n => format!("{}、{} 等 {n} 个", labels[0], labels[1]),
        }
    }
}

/// 主机编辑器打开凭证选择列表时的模态框（保留主机编辑器现场）。
#[derive(Debug, Clone)]
pub struct CredentialChooserModal {
    pub host_editor: Box<HostEditorModal>,
    pub items: Vec<CredentialChooserItem>,
    pub selected: usize,
    /// 是否用于选择代理认证凭证（写入 draft.proxy_auth_ref 而非登录配对）。
    pub proxy_mode: bool,
}

/// 侧栏 `p`：多配对主机选择要编辑的登录凭证。
#[derive(Debug, Clone)]
pub struct CredentialEditChooserModal {
    pub host_id: String,
    pub host_label: String,
    pub items: Vec<CredentialItem>,
    pub selected: usize,
}

/// 主机编辑器里的跳板机选择项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JumpChooserItem {
    pub label: String,
    /// `None` 表示不使用跳板机。
    pub host_id: Option<String>,
}

/// 主机编辑器打开跳板机选择列表时的模态框（保留主机编辑器现场）。
#[derive(Debug, Clone)]
pub struct JumpChooserModal {
    pub host_editor: Box<HostEditorModal>,
    pub items: Vec<JumpChooserItem>,
    pub selected: usize,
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
    /// 登录凭证多选配对（有序、去重、过滤空串）。
    pub credential_refs: Vec<String>,
    /// 跳板机主机 id（同配置内引用）。
    pub proxy_jump: Option<String>,
    /// 代理 URL（http:// / socks5://，禁止 userinfo）。
    pub proxy_url: String,
    /// 代理认证凭证 id。
    pub proxy_auth_ref: Option<String>,
    /// 分组名称。
    pub group: String,
    /// 主机颜色三态：None 跟随分组，Some("none") 显式无，具体颜色值自定义。
    pub color: Option<String>,
    /// 标签（逗号分隔的输入文本，保存时 trim/去空/去重）。
    pub tags: String,
    /// 收藏开关。
    pub favorite: bool,
    /// 最近成功连接时间（编辑保存时保留）。
    pub last_connected_at: u64,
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
            credential_refs: h.normalized_credential_refs(),
            proxy_jump: h.proxy_jump.clone(),
            proxy_url: h.proxy_url.clone(),
            proxy_auth_ref: h.proxy_auth_ref.clone(),
            group: h.group.clone(),
            color: h.color.clone(),
            tags: h.tags.join(", "),
            favorite: h.favorite,
            last_connected_at: h.last_connected_at,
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
        if self.username.trim().is_empty() && self.credential_refs.is_empty() {
            return Err("用户名不能为空（或至少配对 1 个带用户名的凭证）".to_string());
        }
        if let Some(jump_id) = self.proxy_jump.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if !self.id.trim().is_empty() && jump_id == self.id {
                return Err("跳板机不能引用自身（循环）".to_string());
            }
        }
        if !self.proxy_url.trim().is_empty() {
            crate::proxy::parse_proxy_url(&self.proxy_url).map_err(|e| e.to_string())?;
        }
        if let Some(color) = self.color.as_deref() {
            crate::config::normalize_color(color, true)?;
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
            credential_refs: {
                let mut refs = Vec::new();
                for raw in &self.credential_refs {
                    let id = raw.trim();
                    if !id.is_empty() && !refs.iter().any(|x: &String| x == id) {
                        refs.push(id.to_string());
                    }
                }
                refs
            },
            credential_ref: None,
            note: if self.note.is_empty() { None } else { Some(self.note.clone()) },
            proxy_jump: self
                .proxy_jump
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            proxy_url: self.proxy_url.trim().to_string(),
            proxy_auth_ref: self
                .proxy_auth_ref
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            group: self.group.trim().to_string(),
            color: self.color.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string),
            tags: parse_tags(&self.tags),
            favorite: self.favorite,
            last_connected_at: self.last_connected_at,
            pty_term: None,
            pty_color_mode: None,
        }
    }
}

/// 解析逗号分隔的标签：trim、去空、保序去重。
pub fn parse_tags(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in raw.split(',') {
        let t = part.trim();
        if !t.is_empty() && !out.iter().any(|x: &String| x == t) {
            out.push(t.to_string());
        }
    }
    out
}

/// 字段名列表（用于渲染与导航）。
pub const HOST_FIELDS: [&str; 15] = [
    "名称",
    "主机",
    "端口",
    "用户名",
    "认证方式",
    "私钥路径",
    "备注",
    "登录凭证",
    "跳板机",
    "代理 URL",
    "代理凭证",
    "分组",
    "颜色",
    "标签",
    "收藏",
];
/// 主机编辑器字段下标常量（避免硬编码迁移）。
pub const HOST_NAME_FIELD: usize = 0;
pub const HOST_HOST_FIELD: usize = 1;
pub const HOST_PORT_FIELD: usize = 2;
pub const HOST_USERNAME_FIELD: usize = 3;
pub const HOST_AUTH_FIELD: usize = 4;
pub const HOST_KEY_PATH_FIELD: usize = 5;
pub const HOST_NOTE_FIELD: usize = 6;
/// 主机编辑器「登录凭证」字段下标。
pub const HOST_CREDENTIAL_FIELD: usize = 7;
/// 主机编辑器「跳板机」字段下标。
pub const HOST_JUMP_FIELD: usize = 8;
/// 主机编辑器「代理 URL」字段下标。
pub const HOST_PROXY_URL_FIELD: usize = 9;
/// 主机编辑器「代理凭证」字段下标。
pub const HOST_PROXY_CRED_FIELD: usize = 10;
/// 主机编辑器「分组」字段下标。
pub const HOST_GROUP_FIELD: usize = 11;
/// 主机编辑器「颜色」字段下标。
pub const HOST_COLOR_FIELD: usize = 12;
/// 主机编辑器「标签」字段下标。
pub const HOST_TAGS_FIELD: usize = 13;
/// 主机编辑器「收藏」字段下标。
pub const HOST_FAVORITE_FIELD: usize = 14;

/// 文本输入框的目标。
#[derive(Debug)]
pub enum TextTarget {
    /// 为某个主机设置私钥口令（写入凭据库）。
    SetHostKeyPassphrase { host_id: String },
    /// 手动输入密码（用于协议层认证）。
    ManualPassword { target: Box<CredentialTarget> },
    /// 连接前/失败恢复的缺失秘密输入（掩码；不保存到磁盘）。
    PreConnectSecret {
        origin: ConnectionOrigin,
        credential_id: Option<String>,
        host_id: String,
        host_label: String,
        role: Role,
        kind: CredentialKind,
    },
    /// 认证失败后重新输入密码/口令（掩码；输入为空拒绝）。
    AuthFailureSecret {
        session_id: SessionId,
        slot: crate::session::CredentialSlot,
        kind: AuthRejectKind,
        credential_kind: CredentialKind,
    },
    /// SFTP 新建目录。
    SftpMkdir { session: SessionId },
    /// SFTP 重命名。
    SftpRename { session: SessionId, path: String },
    /// SFTP 下载到指定路径。
    SftpDownloadPath { session: SessionId, remote: String },
    /// SFTP 上传时选择本地文件路径。
    SftpUploadPath { session: SessionId },
    /// 重命名工作区。
    RenameWorkspace { workspace: u8 },
}

/// 文本输入框状态。
#[derive(Debug)]
pub struct TextInputModal {
    pub title: String,
    pub hint: String,
    pub input: String,
    /// 输入光标（按 Unicode 字符边界计，0..=字符数）。
    pub cursor: usize,
    pub target: TextTarget,
    pub error: Option<String>,
}

/// 确认框动作。
#[derive(Debug, Clone)]
pub enum ConfirmAction {
    DeleteHost(String),
    DeleteRemote {
        session: SessionId,
        path: String,
    },
    DisconnectSession(SessionId),
    /// 用户确认关闭会话（Live/Pending/认证/重连中）。
    CloseSession(SessionId),
    /// 用户确认退出程序。
    Quit,
    /// 用户确认覆盖已存在的导出文件。
    ConfirmExportConfig,
    /// 用户确认执行导入合并与原子提交。
    ConfirmImportConfig,
    /// 认证失败重输密码后，是否同时更新凭据库（y/N，默认 N）。
    UpdateVaultPassword {
        session_id: SessionId,
        slot: crate::session::CredentialSlot,
    },
    /// 关闭当前 Pane（多 Pane 容器确认；默认只关焦点 Pane）。
    ClosePane {
        pane: PaneId,
        session: Option<SessionId>,
    },
    /// 关闭整个 Tab（含其中全部 Pane）。
    CloseTab {
        panes: Vec<PaneId>,
        sessions: Vec<SessionId>,
    },
    /// 关闭整个工作区（非空工作区先确认，包含其中全部 Pane 与会话）。
    CloseWorkspace {
        workspace: u8,
        panes: Vec<PaneId>,
        sessions: Vec<SessionId>,
    },
    /// 删除分组（受影响主机置未分组）。
    DeleteGroup(String),
    /// 恢复默认设置（只作用于当前项或当前分类）。
    ResetSetting {
        category: usize,
        index: usize,
        whole_category: bool,
    },
}

/// 确认框状态。
#[derive(Debug, Clone)]
pub struct ConfirmModal {
    pub message: String,
    pub action: ConfirmAction,
}

/// 主机密钥变更确认框状态（R7）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostKeyConfirmModal {
    pub session_id: SessionId,
    pub attempt: u32,
    /// 角色（目标主机 / 跳板机）。
    pub role: Role,
    pub host: String,
    pub port: u16,
    /// known_hosts 中记录的旧指纹。
    pub expected: String,
    /// 本次连接实际收到的新指纹。
    pub actual: String,
    /// 展示名称（目标主机或跳板机名称）。
    pub label: String,
    /// 滚轮/键盘可选的确认项：0 = 信任并重连，1 = 取消。
    pub selected: usize,
    pub error: Option<String>,
}

/// 代理认证输入框（同时输入用户名 + 密码；只用于本次会话/重试，不保存配置）。
#[derive(Debug)]
pub struct ProxyAuthModal {
    pub request: CredentialRequest,
    pub username: String,
    pub password: String,
    /// 当前字段：0 用户名、1 密码。
    pub field: usize,
    pub error: Option<String>,
}

/// 端口转发规则运行状态。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ForwardStatus {
    /// 未运行。
    #[default]
    Stopped,
    /// 正在启动。
    Starting,
    /// 运行中。
    Running,
    /// 启动/运行失败（保留中文原因）。
    Error(String),
}

impl ForwardStatus {
    pub fn is_active(&self) -> bool {
        matches!(self, ForwardStatus::Starting | ForwardStatus::Running)
    }

    pub fn label(&self) -> String {
        match self {
            ForwardStatus::Stopped => "停止".to_string(),
            ForwardStatus::Starting => "启动中".to_string(),
            ForwardStatus::Running => "运行中".to_string(),
            ForwardStatus::Error(e) => format!("错误：{e}"),
        }
    }
}

/// 单条规则的运行期状态（UI 显示 + 重连恢复标记）。
#[derive(Debug, Clone, Default)]
pub struct ForwardRuleRuntime {
    pub status: ForwardStatus,
    pub actual_port: Option<u16>,
    pub session_id: Option<SessionId>,
    /// 会话断开后等待重连恢复（重连前在运行或 auto_start）。
    pub pending_restart: bool,
    pub stats: Option<std::sync::Arc<ForwardStats>>,
}

/// 端口转发管理模态框。
#[derive(Debug, Clone, Default)]
pub struct PortForwardModal {
    pub selected: usize,
    pub error: Option<String>,
}

/// 转发规则编辑草稿。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForwardDraft {
    pub id: String,
    pub name: String,
    pub host_id: String,
    pub kind: ForwardKind,
    pub bind_addr: String,
    pub bind_port: String,
    pub target_host: String,
    pub target_port: String,
    pub auto_start: bool,
}

impl ForwardDraft {
    pub fn from_rule(rule: &PortForwardRule) -> Self {
        Self {
            id: rule.id.clone(),
            name: rule.name.clone(),
            host_id: rule.host_id.clone(),
            kind: rule.kind,
            bind_addr: rule.bind_addr.clone(),
            bind_port: rule.bind_port.to_string(),
            target_host: rule.target_host.clone(),
            target_port: rule.target_port.to_string(),
            auto_start: rule.auto_start,
        }
    }
}

/// 转发规则编辑模态框字段。
pub const FORWARD_FIELDS: [&str; 8] =
    ["名称", "主机", "类型", "绑定地址", "绑定端口", "目标地址", "目标端口", "自动启动"];

/// 转发规则编辑模态框。
#[derive(Debug, Clone)]
pub struct PortForwardEditorModal {
    pub draft: ForwardDraft,
    pub field: usize,
    pub editing: bool,
    pub is_new: bool,
    pub error: Option<String>,
}

impl PortForwardEditorModal {
    /// 字段展示值（第 N 个字段）。
    pub fn field_value_at(&self, idx: usize, hosts: &[HostConfig]) -> String {
        match idx {
            0 => self.draft.name.clone(),
            1 => hosts
                .iter()
                .find(|h| h.id == self.draft.host_id)
                .map(|h| h.display_name())
                .unwrap_or_else(|| "（请选择主机）".to_string()),
            2 => self.draft.kind.label().to_string(),
            3 => self.draft.bind_addr.clone(),
            4 => self.draft.bind_port.clone(),
            5 => self.draft.target_host.clone(),
            6 => self.draft.target_port.clone(),
            7 => {
                if self.draft.auto_start {
                    "是".to_string()
                } else {
                    "否".to_string()
                }
            }
            _ => String::new(),
        }
    }

    pub fn field_value(&self, hosts: &[HostConfig]) -> String {
        self.field_value_at(self.field, hosts)
    }

    /// 可直接编辑的文本字段。
    pub fn is_text_field(idx: usize) -> bool {
        matches!(idx, 0 | 3 | 4 | 5 | 6)
    }

    pub fn field_value_mut(&mut self) -> Option<&mut String> {
        match self.field {
            0 => Some(&mut self.draft.name),
            3 => Some(&mut self.draft.bind_addr),
            4 => Some(&mut self.draft.bind_port),
            5 => Some(&mut self.draft.target_host),
            6 => Some(&mut self.draft.target_port),
            _ => None,
        }
    }
}

/// 转发规则编辑器的“主机选择列表”模态框。
#[derive(Debug, Clone)]
pub struct ForwardHostChooserModal {
    pub editor: Box<PortForwardEditorModal>,
    pub selected: usize,
}

/// 认证失败恢复菜单（p）。
#[derive(Debug, Clone)]
pub struct AuthRecoveryModal {
    pub session_id: SessionId,
    pub slot: crate::session::CredentialSlot,
    pub kind: AuthRejectKind,
    pub selected: usize,
}

impl AuthRecoveryModal {
    pub fn options(&self) -> Vec<&'static str> {
        if self.kind.can_reenter_secret() {
            vec!["重新输入密码/口令…", "更换凭证…", "取消"]
        } else {
            vec!["更换凭证…", "取消"]
        }
    }
}

/// 模态框。
#[derive(Debug)]
#[allow(clippy::large_enum_variant)]
pub enum Modal {
    MasterPassword(MasterPasswordModal),
    ChangeMasterPassword(ChangeMasterPasswordModal),
    Credentials(CredentialsModal),
    LoginCredentialChooser(LoginCredentialChooserModal),
    AuthRecovery(AuthRecoveryModal),
    HostPicker(HostPickerModal),
    HostEditor(HostEditorModal),
    CredentialManager(CredentialManagerModal),
    PlaintextVerify(PlaintextVerifyModal),
    CredentialEditor(CredentialEditorModal),
    CredentialChooser(CredentialChooserModal),
    CredentialEditChooser(CredentialEditChooserModal),
    CredentialPair(CredentialPairModal),
    GroupManager(GroupManagerModal),
    GroupNameEditor(GroupNameEditorModal),
    GroupChooser(GroupChooserModal),
    GroupAssign(GroupAssignModal),
    ColorPicker(ColorPickerModal),
    Settings(SettingsModal),
    JumpChooser(JumpChooserModal),
    ProxyAuth(ProxyAuthModal),
    Confirm(ConfirmModal),
    TextInput(TextInputModal),
    PortForward(PortForwardModal),
    PortForwardEditor(PortForwardEditorModal),
    ForwardHostChooser(ForwardHostChooserModal),
    OverwriteConfirm(OverwriteConfirmModal),
    LocalBrowser(LocalBrowserModal),
    UrlChooser(UrlChooserModal),
    Snippets(SnippetsModal),
    SnippetEditor(SnippetEditorModal),
    HostKeyConfirm(HostKeyConfirmModal),
    Locked(LockedModal),
    ExportConfig(ExportConfigModal),
    ImportConfig(ImportConfigModal),
    QuickHelp,
    Help,
    Message { title: String, body: String },
}

/// URL 多选列表弹窗状态（R11：视口内多个 URL 时选择打开）。
#[derive(Debug, Clone, Default)]
pub struct UrlChooserModal {
    pub urls: Vec<String>,
    pub selected: usize,
}

/// 快捷命令片段列表弹窗状态（R8）。
#[derive(Debug, Clone, Default)]
pub struct SnippetsModal {
    pub selected: usize,
    pub error: Option<String>,
}

/// 快捷命令片段编辑弹窗字段名。
pub const SNIPPET_FIELDS: [&str; 3] = ["名称", "内容", "发送回车"];

/// 快捷命令片段编辑弹窗状态（R8）。
#[derive(Debug, Clone)]
pub struct SnippetEditorModal {
    /// `None` 表示新建；`Some(i)` 表示编辑 `config.snippets[i]`。
    pub index: Option<usize>,
    pub name: String,
    pub payload: String,
    pub send_newline: bool,
    /// 当前字段：0 名称、1 内容、2 发送回车开关。
    pub field: usize,
    pub editing: bool,
    pub error: Option<String>,
}

impl SnippetEditorModal {
    pub fn field_count(&self) -> usize {
        SNIPPET_FIELDS.len()
    }

    pub fn field_value_at(&self, idx: usize) -> String {
        match idx {
            0 => self.name.clone(),
            1 => self.payload.clone(),
            2 => {
                if self.send_newline {
                    "是".to_string()
                } else {
                    "否".to_string()
                }
            }
            _ => String::new(),
        }
    }

    pub fn field_value(&self) -> String {
        self.field_value_at(self.field)
    }

    pub fn field_value_mut(&mut self) -> Option<&mut String> {
        match self.field {
            0 => Some(&mut self.name),
            1 => Some(&mut self.payload),
            _ => None,
        }
    }

    /// 转换为待校验/保存的片段。
    pub fn to_snippet(&self) -> Snippet {
        Snippet {
            name: self.name.trim().to_string(),
            payload: self.payload.clone(),
            send_newline: self.send_newline,
        }
    }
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

/// 自动重连默认延迟（2 秒，可被用户操作取消）。
pub const AUTO_RECONNECT_DELAY: Duration = Duration::from_secs(2);

/// 非主动断开后计划自动重连的描述（由主循环设置可取消的延迟任务）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoReconnectPlan {
    pub session_id: SessionId,
    pub attempt: u32,
    pub delay: Duration,
}

/// SFTP 后台事件。
/// SFTP 后台事件（全部携带 session_id + generation，旧 generation 事件由 App 丢弃）。
#[derive(Debug)]
pub enum SftpEvent {
    /// 目录列表结果（cwd 为实际列出的目录；重连回退 home 时 notice 给出提示）。
    Listed {
        session: SessionId,
        generation: u32,
        cwd: String,
        entries: Vec<SftpEntry>,
        notice: Option<String>,
    },
    /// 列目录失败。
    ListFailed { session: SessionId, generation: u32, message: String },
    /// 目录操作（mkdir / rename / remove）成功。
    OperationDone { session: SessionId, generation: u32, message: String, refresh: bool },
    /// 目录操作失败。
    OperationFailed { session: SessionId, generation: u32, message: String },
    /// 传输前预扫描完成。
    ScanDone { session: SessionId, generation: u32, job_id: u64, plan: FilePlan, conflicts: Vec<String> },
    /// 传输前预扫描失败。
    ScanFailed { session: SessionId, generation: u32, job_id: u64, message: String },
    /// 传输进度。
    TransferProgress { session: SessionId, generation: u32, task_id: u64, info: TransferProgressInfo },
    /// 传输完成。
    TransferDone { session: SessionId, generation: u32, task_id: u64, message: String, skipped: usize },
    /// 传输失败。
    TransferFailed { session: SessionId, generation: u32, task_id: u64, message: String },
    /// 传输取消（正常取消由协调者直接处理；此处用于非协调者取消路径）。
    TransferCancelled { session: SessionId, generation: u32, task_id: u64, message: String },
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
    /// 自动重连延迟到点（主循环处理：重新发起连接尝试）。
    ReconnectDue { session_id: SessionId, attempt: u32 },
    /// 认证恢复确认完成（更新或不更新凭据库后重试同一会话）。
    AuthRetryNow { session_id: SessionId },
    /// URL 打开任务完成（成功或失败原因），主循环交给 App 更新状态 / 剪贴板回退。
    UrlOpenResult { url: String, result: Result<(), String> },
    /// 外部 SIGINT/SIGTERM：请求正常退出并保存工作区。
    QuitSignal,
}

/// Ctrl+左键点击 URL 的按下候选（区分未拖动点击与拖选）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingUrlClick {
    pub url: String,
    pub col: u16,
    pub row: u16,
    pub dragged: bool,
}

/// 主机过滤匹配（R13）。
///
/// * 输入先 `trim()` 并按空白分词；
/// * 只要存在任意已知前缀 token（`group:` / `tag:` / `is:`，前缀名不区分大小写），
///   就按 AND 语义逐个 token 过滤：
///   - `group:` 精确匹配（不区分大小写），空值无约束；
///   - `tag:` 匹配任一标签精确相等（不区分大小写），空值无约束；
///   - `is:fav` 仅收藏，空值无约束；
///   - 普通 token 对 name / host / 有效用户名 / note / group / tags 做不区分大小写子串；
/// * 若没有任何前缀 token，保持旧行为：整个 trim 后的字符串做不区分大小写子串匹配
///   （兼容含空格的搜索词）。
pub fn host_matches_filter(query: &str, host: &HostConfig, effective_username: &str) -> bool {
    let q = query.trim();
    if q.is_empty() {
        return true;
    }
    let tokens: Vec<&str> = q.split_whitespace().collect();
    if tokens.is_empty() {
        return true;
    }
    let is_prefix = |tok: &str| {
        let lower = tok.to_lowercase();
        lower.starts_with("group:") || lower.starts_with("tag:") || lower.starts_with("is:")
    };
    let has_prefix = tokens.iter().any(|t| is_prefix(t));
    let haystack = |needle: &str| -> bool {
        let n = needle.to_lowercase();
        host.name.to_lowercase().contains(&n)
            || host.host.to_lowercase().contains(&n)
            || effective_username.to_lowercase().contains(&n)
            || host.note.as_deref().is_some_and(|note| note.to_lowercase().contains(&n))
            || host.group.to_lowercase().contains(&n)
            || host.tags.iter().any(|tag| tag.to_lowercase().contains(&n))
    };
    if !has_prefix {
        return haystack(q);
    }
    for tok in tokens {
        let lower = tok.to_lowercase();
        if let Some(v) = lower.strip_prefix("group:") {
            if v.is_empty() {
                continue;
            }
            if host.group.trim().to_lowercase() != v {
                return false;
            }
        } else if let Some(v) = lower.strip_prefix("tag:") {
            if v.is_empty() {
                continue;
            }
            if !host.tags.iter().any(|tag| tag.trim().to_lowercase() == v) {
                return false;
            }
        } else if let Some(v) = lower.strip_prefix("is:") {
            if v.is_empty() {
                continue;
            }
            match v {
                "fav" => {
                    if !host.favorite {
                        return false;
                    }
                }
                _ => return false,
            }
        } else if !haystack(tok) {
            return false;
        }
    }
    true
}

/// 列表过滤输入状态。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FilterState {
    /// 当前过滤词（不区分大小写的子串匹配）。
    pub query: String,
    /// 光标位置（按字符计）。
    pub cursor: usize,
    /// 是否正在输入过滤词（`/` 开启，Enter 结束输入但保留过滤，Esc 清空）。
    pub active: bool,
}

impl FilterState {
    /// 过滤词是否非空。
    pub fn is_filtering(&self) -> bool {
        !self.query.is_empty()
    }

    /// 字符数。
    pub fn char_len(&self) -> usize {
        self.query.chars().count()
    }

    /// 光标对应的字节偏移。
    pub fn cursor_byte(&self) -> usize {
        self.query.char_indices().nth(self.cursor).map(|(i, _)| i).unwrap_or(self.query.len())
    }

    /// 在光标处插入字符。
    pub fn insert_char(&mut self, c: char) {
        let idx = self.cursor_byte();
        self.query.insert(idx, c);
        self.cursor += 1;
    }

    /// 删除光标前一个字符。
    pub fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let prev = self.cursor - 1;
        let start = self.query.char_indices().nth(prev).map(|(i, _)| i).unwrap_or(0);
        let end = self.cursor_byte();
        self.query.replace_range(start..end, "");
        self.cursor = prev;
    }

    /// 删除光标处字符。
    pub fn delete(&mut self) {
        if self.cursor >= self.char_len() {
            return;
        }
        let start = self.cursor_byte();
        let end = self.query.char_indices().nth(self.cursor + 1).map(|(i, _)| i).unwrap_or(self.query.len());
        self.query.replace_range(start..end, "");
    }

    pub fn move_left(&mut self) {
        if self.cursor > 0 {
            self.cursor -= 1;
        }
    }

    pub fn move_right(&mut self) {
        if self.cursor < self.char_len() {
            self.cursor += 1;
        }
    }

    pub fn move_home(&mut self) {
        self.cursor = 0;
    }

    pub fn move_end(&mut self) {
        self.cursor = self.char_len();
    }

    /// 清空过滤词并重置光标。
    pub fn clear(&mut self) {
        self.query.clear();
        self.cursor = 0;
    }

    /// 退出编辑状态并清空过滤。
    pub fn reset(&mut self) {
        self.clear();
        self.active = false;
    }

    /// 不区分大小写的子串匹配；空过滤词匹配全部。
    pub fn matches(&self, text: &str) -> bool {
        if self.query.is_empty() {
            return true;
        }
        text.to_lowercase().contains(&self.query.to_lowercase())
    }
}

/// 单个会话的 SFTP 运行时（切换活动会话不销毁）。
#[derive(Debug)]
pub struct SftpRuntime {
    pub session_id: SessionId,
    /// 会话代际：重建 SFTP 时递增，旧事件丢弃。
    pub generation: u32,
    pub session: Option<Arc<SftpSession>>,
    pub cwd: String,
    pub entries: Vec<SftpEntry>,
    pub selected: usize,
    pub filter: FilterState,
    pub show_hidden: bool,
    pub busy: bool,
    /// 进行中的目录操作/列表数量。
    pub pending_ops: usize,
    pub message: Option<String>,
    /// 等待执行的传输队列（每会话串行）。
    pub queue: VecDeque<TransferJob>,
    /// 正在异步预扫描当前队首任务。
    pub scanning: bool,
    pub scan_job: Option<TransferJob>,
    pub scan_abort: Option<tokio::task::AbortHandle>,
    /// 预扫描完成但等待覆盖确认/启动的传输。
    pub pending_plan: Option<PreparedTransfer>,
    /// 正在运行的传输任务。
    pub active: Option<ActiveTransfer>,
    /// 本批传输记住的覆盖策略。
    pub batch_policy: Option<BatchOverwrite>,
    /// 正在重建 SFTP 会话（取消后）。
    pub rebuilding: bool,
}

impl SftpRuntime {
    pub fn new(session_id: SessionId, show_hidden: bool) -> Self {
        Self {
            session_id,
            generation: 0,
            session: None,
            cwd: String::new(),
            entries: Vec::new(),
            selected: 0,
            filter: FilterState::default(),
            show_hidden,
            busy: false,
            pending_ops: 0,
            message: None,
            queue: VecDeque::new(),
            scanning: false,
            scan_job: None,
            scan_abort: None,
            pending_plan: None,
            active: None,
            batch_policy: None,
            rebuilding: false,
        }
    }

    /// 供测试构造已就绪的运行时（不依赖真实会话）。
    pub fn for_test(session_id: SessionId, cwd: &str, entries: Vec<SftpEntry>) -> Self {
        Self {
            session_id,
            generation: 1,
            session: None,
            cwd: cwd.to_string(),
            entries,
            selected: 0,
            filter: FilterState::default(),
            show_hidden: false,
            busy: false,
            pending_ops: 0,
            message: None,
            queue: VecDeque::new(),
            scanning: false,
            scan_job: None,
            scan_abort: None,
            pending_plan: None,
            active: None,
            batch_policy: None,
            rebuilding: false,
        }
    }

    /// 重新派生 busy。
    pub fn sync_busy(&mut self) {
        self.busy = self.pending_ops > 0
            || self.scanning
            || self.pending_plan.is_some()
            || self.active.is_some()
            || self.rebuilding;
    }

    /// 活跃传输进度文本（面板底部显示）。
    pub fn progress_text(&self) -> Option<String> {
        if let Some(active) = &self.active {
            let pct = active.done.checked_mul(100).and_then(|d| d.checked_div(active.total)).unwrap_or(0);
            let file_note = if active.file_count > 1 {
                format!(" [{}/{}]", active.file_index + 1, active.file_count)
            } else {
                String::new()
            };
            return Some(format!(
                "{} {} {}{} {}/{} 字节（{pct}%）  Esc 取消",
                active.direction.arrow(),
                active.direction.label(),
                active.file_name,
                file_note,
                active.done,
                active.total
            ));
        }
        if self.scanning {
            return Some("正在扫描传输目标…".to_string());
        }
        None
    }
}

/// 预扫描完成、等待启动/覆盖确认的传输。
#[derive(Debug, Clone)]
pub struct PreparedTransfer {
    pub job: TransferJob,
    pub plan: FilePlan,
    pub conflicts: Vec<String>,
}

/// 正在运行的传输任务句柄（App 侧）。
pub struct ActiveTransfer {
    pub task_id: u64,
    pub direction: TransferDirection,
    pub file_name: String,
    pub done: u64,
    pub total: u64,
    pub file_index: usize,
    pub file_count: usize,
    pub cancel_tx: tokio::sync::watch::Sender<bool>,
    pub join: tokio::task::JoinHandle<()>,
    pub temp: Arc<TempTracker>,
    pub done_rx: Option<tokio::sync::oneshot::Receiver<TransferOutcome>>,
}

impl std::fmt::Debug for ActiveTransfer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ActiveTransfer")
            .field("task_id", &self.task_id)
            .field("direction", &self.direction)
            .field("file_name", &self.file_name)
            .field("done", &self.done)
            .field("total", &self.total)
            .finish()
    }
}

/// 覆盖确认里的待执行操作。
#[derive(Debug)]
pub enum OverwritePending {
    Transfer { session: SessionId, generation: u32, job: TransferJob, plan: FilePlan, conflicts: Vec<String> },
    Rename { session: SessionId, old: String, new: String },
}

impl OverwritePending {
    pub fn session_id(&self) -> SessionId {
        match self {
            OverwritePending::Transfer { session, .. } | OverwritePending::Rename { session, .. } => *session,
        }
    }
}

/// 覆盖确认框状态。
#[derive(Debug, Clone)]
pub struct OverwriteConfirmModal {
    pub session: SessionId,
    pub count: usize,
    pub files: Vec<String>,
    pub message: String,
}

/// 覆盖确认选择。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverwriteChoice {
    Overwrite,
    OverwriteAll,
    Skip,
    SkipAll,
    Cancel,
}

/// 本地浏览器条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub size: u64,
}

/// 本地浏览器模态框（上传选择本地文件或目录）。
#[derive(Debug, Clone)]
pub struct LocalBrowserModal {
    pub session: SessionId,
    pub remote_dir: String,
    pub cwd: PathBuf,
    pub entries: Vec<LocalEntry>,
    pub selected: usize,
    pub show_hidden: bool,
    pub filter: FilterState,
    pub path_editing: bool,
    pub path_input: String,
    pub error: Option<String>,
    pub notice: Option<String>,
    pub last_click: Option<(usize, Instant)>,
}

impl LocalBrowserModal {
    /// 按当前过滤词过滤后的可见条目下标。
    pub fn filtered_indices(&self) -> Vec<usize> {
        self.entries
            .iter()
            .enumerate()
            .filter(|(_, e)| self.filter.query.is_empty() || self.filter.matches(&e.name))
            .map(|(i, _)| i)
            .collect()
    }

    pub fn visible_selected_index(&self) -> Option<usize> {
        let visible = self.filtered_indices();
        visible.contains(&self.selected).then_some(self.selected)
    }
}

/// 应用状态。
pub struct App {
    pub config: AppConfig,
    pub vault: Option<Vault>,
    /// 主机列表（与 `config.hosts` 同步）。
    pub hosts: Vec<HostConfig>,
    /// 侧栏当前可见主机的原始下标（收藏置顶 + 排序 + 过滤后的视图索引）。
    pub visible_hosts: Vec<usize>,
    /// 当前选中的主机下标（原始 `hosts` 下标）。
    pub selected_host: usize,
    pub focus: Focus,
    /// 当前键盘模式（默认 [`Mode::Command`]）。
    pub mode: Mode,
    pub sidebar_visible: bool,
    pub sftp_visible: bool,
    /// 会话记录（含连接中 / 已连接 / 已断开 / 失败）。
    pub sessions: Vec<SessionRecord>,
    /// 当前激活会话在 `sessions` 中的下标。
    pub active: Option<usize>,
    pub modal: Option<Modal>,
    /// 当前展开的菜单（顶部菜单条下拉或右键上下文菜单）。
    pub menu: Option<OpenMenu>,
    /// 会话上下文菜单/关闭动作的目标会话（菜单被 take 后仍保留，执行后清除）。
    pub menu_target_session: Option<SessionId>,
    /// 右键菜单目标 Pane（恢复占位无 SessionId 时用于关闭/布局等动作）。
    pub menu_target_pane: Option<PaneId>,
    /// 工作区 chip 右键菜单目标工作区。
    pub menu_target_workspace: Option<u8>,
    pub status: Option<Status>,
    /// 密码提示匹配正则。
    pub prompt_re: Regex,
    /// 上一次匹配到的提示文本（用于避免重复弹窗）。
    pub last_prompt: Option<String>,
    /// 当前生效的窗口 Mod 键层（auto 无法确认时回退 Alt）。
    pub effective_window_mod: keymap::WindowMod,
    /// 本次启动是否已实际成功启用终端增强键盘协议（供 auto 选择 Super 与 UI 提示）。
    pub keyboard_protocol_enabled: bool,
    /// 当前平台（用于 `Cmd`/`Super`/`Win` 标签统一；Windows 仅标签抽象，不在 v0.6 发行范围）。
    pub platform: Platform,
    /// 启动时的终端环境快照（仅用于分类/诊断，不输出原始环境值）。
    pub terminal_env: TerminalEnv,
    /// 综合环境覆盖与实际协议启用后的 Super 键可达确认结果（可注入测试/诊断）。
    pub super_keyboard_confirmed: bool,
    /// 上一次鼠标单击（用于双击判定）。
    pub last_click: Option<(usize, Instant)>,
    /// 双击判定窗口。
    pub double_click_window: Duration,
    pub next_session_id: SessionId,
    pub quit: bool,
    pub layout: Layout,
    /// 侧栏主机列表过滤状态（切换焦点保留，Esc 清空）。
    pub sidebar_filter: FilterState,
    /// 终端回滚搜索状态（R6：底部搜索栏、匹配列表与高亮）。
    pub search: SearchState,
    /// 帮助弹窗滚动偏移（行）。
    pub help_scroll: usize,
    /// 帮助弹窗当前最大可滚动偏移（每帧绘制时更新）。
    pub help_max_scroll: usize,
    /// 完整手册内 `/` 搜索输入态。
    pub help_search_active: bool,
    /// 完整手册搜索词（仅内存，不持久化）。
    pub help_query: String,
    /// 当前帮助搜索循环的命中序号（`None` 表示尚未定位）。
    pub help_match_index: Option<usize>,
    /// 显式配置文件路径（由主程序或测试设置；为 `None` 时跳过自动保存）。
    pub config_path: Option<PathBuf>,
    /// 等待用户处理的凭据请求队列（一次只显示一个模态框）。
    pub credential_queue: VecDeque<CredentialRequest>,
    /// R7：等待用户确认的主机密钥变更队列。
    pub hostkey_queue: VecDeque<HostKeyConfirmModal>,
    /// 可注入时钟（自动锁定计时）。
    pub clock: Box<dyn Clock>,
    /// 最后一次用户输入时间（用于空闲自动锁定）。
    pub last_activity: Instant,
    /// 自动锁定后原凭据库路径（`Some` 表示当前处于锁定状态）。
    pub locked_vault_path: Option<PathBuf>,
    /// 等待确认覆盖的导出任务（R7）。
    pub pending_export: Option<PendingExport>,
    /// 等待确认的导入合并计划（R7）。
    pub pending_import: Option<PendingImport>,
    /// 自定义按键覆盖（R8 完整解析；阶段 0 默认空）。
    pub key_overrides: KeyOverrides,
    /// 每会话 SFTP 运行时（切换活动会话不销毁）。
    pub sftp_runtimes: HashMap<SessionId, SftpRuntime>,
    /// 重连前保存的 SFTP 原目录（用于断开/重连后回原 cwd 重列）。
    pub sftp_resume_cwd: HashMap<SessionId, String>,
    /// 覆盖确认中等待执行的操作。
    pub overwrite_pending: Option<OverwritePending>,
    /// 下一个传输任务 id（单调递增）。
    pub next_transfer_id: u64,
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
    /// 最近一次鼠标拖动事件的屏幕坐标（用于边缘自动滚动，可超出终端区域）。
    pub mouse_drag_pos: Option<(u16, u16)>,
    /// 最近一次鼠标拖动事件时间（用于 Up 丢失 / FocusLost 兜底）。
    pub last_drag_activity: Option<Instant>,
    /// 当前会话有新输出（用于触发密码提示检测）。
    pub dirty: bool,
    /// 端口转发规则（forwards.toml）。
    pub forwards: ForwardsFile,
    /// forwards.toml 显式路径（None 时跳过自动保存）。
    pub forwards_path: Option<PathBuf>,
    /// 每条转发规则的运行期状态。
    pub forward_runtime: HashMap<String, ForwardRuleRuntime>,
    /// 正在运行的转发句柄（按 rule_id）。
    pub forward_running: HashMap<String, RunningForward>,
    /// 远程转发注册表（目标连接共享）。
    pub forward_registry: std::sync::Arc<std::sync::Mutex<ForwardRegistry>>,
    /// 因会话断开而停止、等待重连恢复的规则 id。
    pub forward_pending_restart: HashSet<String>,
    /// 滚轮手势合并状态机（R12）。
    pub wheel_reducer: WheelReducer,
    /// 滚轮手势开始时命中的目标区域（批处理应用时使用）。
    pub wheel_target: Option<WheelTarget>,
    /// 滚轮每步滚动行数（1..=50，默认 3；非法配置回退默认值）。
    pub wheel_scroll_lines: usize,
    /// 滚轮手势静默合并窗口（毫秒，0..=1000，默认 145）。
    pub wheel_gesture_quiet_ms: u64,
    /// 是否在状态栏显示响铃提示（默认 true；始终不发声）。
    pub bell_enabled: bool,
    /// 上次显示“🔔 响铃”的时间（1 秒节流合并）。
    pub bell_last_shown: Option<Instant>,
    /// Ctrl+左键点击终端 URL 的按下候选（R11）；拖动后取消打开。
    pub url_press: Option<PendingUrlClick>,
    /// 凭据管理明文验证的后台结果通道。
    pub plaintext_verify_rx: Option<std::sync::mpsc::Receiver<Result<(), String>>>,
    /// 正在验证明文的目标凭证 id。
    pub plaintext_pending_id: Option<String>,
    /// 认证失败重输后，等待用户 y/N 确认是否写回凭据库的临时秘密。
    pub pending_vault_update_secret: Option<Zeroizing<String>>,
    /// i3 工作区集合（1..=9，根默认 Tabbed）。
    pub workspaces: WorkspaceSet,
    /// 下一独立 PaneId（不复用，恢复时不创建 SessionRecord）。
    pub next_pane_id: u64,
    /// 当前终端焦点 Pane（与工作区 FocusTarget 同步）。
    pub focused_pane: Option<PaneId>,
    /// 最大化/全屏的 Pane（不修改树）。
    pub zoomed_pane: Option<PaneId>,
    /// resize 模式（h/j/k/l 调整分割线，Enter/Esc 退出）。
    pub resize_mode: bool,
    /// 主机选择器选中后用于实际创建会话的布局位置。
    pub pending_connect_placement: Option<PanePlacement>,
    /// 分割线拖拽状态（实时调整 ratio）。
    pub split_drag: Option<SplitDragState>,
    /// 最近双击的分割线（双击恢复 1:1）。
    pub last_split_click: Option<(ContainerId, Instant)>,
    /// 最近单击的 Pane（双击判定）。
    pub last_pane_click: Option<(PaneId, Instant)>,
    /// 最近单击的 Pane 与终端单元格（同格双击选词；占位页同格双击连接）。
    pub last_terminal_click: Option<(PaneId, u16, u16, Instant)>,
}

impl App {
    /// 新建应用。
    pub fn new(mut config: AppConfig, vault: Option<Vault>) -> Self {
        let pattern = config.general.password_prompt_pattern.clone();
        let prompt_re = Regex::new(&pattern)
            .unwrap_or_else(|_| Regex::new(crate::config::DEFAULT_PROMPT_PATTERN).unwrap());
        let hosts = config.hosts.clone();
        let sidebar_visible = config.general.sidebar_visible;

        // 回滚键组：解析失败的条目被跳过，错误信息汇总到状态栏。
        let (scrollback_keys, sb_errors) = parse_specs(&config.general.scrollback_keys);
        let (scroll_line_keys, sl_errors) = parse_specs(&config.general.scroll_line_keys);
        let send_scrollback_to_remote = config.general.send_scrollback_to_remote;
        // R8：自定义按键绑定解析（非法/冲突条目忽略并记录中文错误）。
        let (key_overrides, kb_errors) = keymap::parse_keybindings(&config.keybindings);

        // R12：滚轮 / 响铃配置校验与回退默认。
        let mut wheel_scroll_lines = config.general.wheel_scroll_lines;
        let mut wheel_gesture_quiet_ms = config.general.wheel_gesture_quiet_ms;
        let bell_enabled = config.general.bell_enabled;
        let mut config_errors: Vec<String> = Vec::new();
        if let Err(e) = crate::snippet::validate_snippets(&config.snippets) {
            config_errors.push(format!("配置无效：{e}"));
        }
        // R7：vault_auto_lock_secs 范围 0..=86400，非法值报错并回退 0。
        if config.general.vault_auto_lock_secs > 86400 {
            config_errors.push(format!(
                "配置无效：vault_auto_lock_secs 必须在 0..=86400 之间（当前 {}，已回退默认值 0）",
                config.general.vault_auto_lock_secs
            ));
            config.general.vault_auto_lock_secs = 0;
        }
        if !(1..=50).contains(&wheel_scroll_lines) {
            config_errors.push(format!(
                "配置无效：wheel_scroll_lines 必须在 1..=50 之间（已回退默认值 {}）",
                crate::config::default_wheel_scroll_lines()
            ));
            wheel_scroll_lines = crate::config::default_wheel_scroll_lines();
        }
        if wheel_gesture_quiet_ms > 1000 {
            config_errors.push(format!(
                "配置无效：wheel_gesture_quiet_ms 必须在 0..=1000 之间（已回退默认值 {}）",
                crate::config::default_wheel_gesture_quiet_ms()
            ));
            wheel_gesture_quiet_ms = crate::config::default_wheel_gesture_quiet_ms();
        }
        // 回退默认值同时写回内存配置，避免后续保存仍带非法值。
        config.general.wheel_scroll_lines = wheel_scroll_lines;
        config.general.wheel_gesture_quiet_ms = wheel_gesture_quiet_ms;
        // R13：host_sort 非法值报错并回退 manual。
        if let Err(e) = validate_host_sort(&config.general.host_sort) {
            config_errors.push(format!("配置无效：{e}（已回退默认值 manual）"));
            config.general.host_sort = crate::config::default_host_sort();
        }
        // v0.6：主题/色彩/侧栏/恢复/Mod 配置非法值安全回退默认并记录警告。
        if let Err(e) = crate::config::validate_theme(&config.general.theme) {
            config_errors.push(format!("配置无效：{e}（已回退 default）"));
            config.general.theme = "default".to_string();
        }
        if let Err(e) = crate::config::validate_color_mode(&config.general.color_mode) {
            config_errors.push(format!("配置无效：{e}（已回退 auto）"));
            config.general.color_mode = "auto".to_string();
        }
        if let Err(e) = crate::config::validate_sidebar_group_mode(&config.general.sidebar_group_mode) {
            config_errors.push(format!("配置无效：{e}（已回退 grouped）"));
            config.general.sidebar_group_mode = "grouped".to_string();
        }
        if let Err(e) = crate::config::validate_restore_workspace(&config.general.restore_workspace) {
            config_errors.push(format!("配置无效：{e}（已回退 layout）"));
            config.general.restore_workspace = "layout".to_string();
        }
        if let Err(e) = crate::config::validate_window_mod_key(&config.general.window_mod_key) {
            config_errors.push(format!("配置无效：{e}（已回退 auto）"));
            config.general.window_mod_key = "auto".to_string();
        }
        if config.general.term.trim().is_empty() {
            config_errors.push("配置无效：term 不能为空（已回退 xterm-256color）".to_string());
            config.general.term = "xterm-256color".to_string();
        }
        if config.general.sidebar_width == 0 {
            config_errors.push("配置无效：sidebar_width 必须 ≥ 1（已回退 34）".to_string());
            config.general.sidebar_width = 34;
        }
        if let Err(e) = config.general.validate() {
            if !e.contains("wheel_scroll_lines")
                && !e.contains("wheel_gesture_quiet_ms")
                && !e.contains("host_sort")
            {
                config_errors.push(format!("配置无效：{e}"));
            }
        }

        let clock: Box<dyn Clock> = Box::new(SystemClock);
        let last_activity = clock.now();
        let platform = Platform::current();
        let terminal_env = TerminalEnv::from_env();
        let super_keyboard_confirmed = keymap::detect_super_keyboard_support_for(false);
        let effective_window_mod =
            keymap::effective_window_mod(&config.general.window_mod_key, super_keyboard_confirmed);
        let sftp_visible = config.general.sftp_visible;
        let mut app = Self {
            config,
            vault,
            hosts,
            visible_hosts: Vec::new(),
            selected_host: 0,
            focus: Focus::Terminal,
            mode: Mode::Command,
            sidebar_visible,
            sftp_visible,
            sessions: Vec::new(),
            active: None,
            modal: None,
            menu: None,
            menu_target_session: None,
            menu_target_pane: None,
            menu_target_workspace: None,
            status: None,
            prompt_re,
            last_prompt: None,
            effective_window_mod,
            keyboard_protocol_enabled: false,
            platform,
            terminal_env,
            super_keyboard_confirmed,
            last_click: None,
            double_click_window: Duration::from_millis(500),
            next_session_id: 1,
            quit: false,
            layout: Layout::default(),
            sidebar_filter: FilterState::default(),
            search: SearchState::default(),
            help_scroll: 0,
            help_max_scroll: 0,
            help_search_active: false,
            help_query: String::new(),
            help_match_index: None,
            config_path: None,
            credential_queue: VecDeque::new(),
            hostkey_queue: VecDeque::new(),
            clock,
            last_activity,
            locked_vault_path: None,
            pending_export: None,
            pending_import: None,
            key_overrides,
            sftp_runtimes: HashMap::new(),
            sftp_resume_cwd: HashMap::new(),
            overwrite_pending: None,
            next_transfer_id: 1,
            force_redraw: true,
            term_size: (80, 24),
            scrollback_keys,
            scroll_line_keys,
            send_scrollback_to_remote,
            clipboard: Box::new(SystemClipboard::new()),
            mouse_anchor: None,
            mouse_drag_pos: None,
            last_drag_activity: None,
            dirty: false,
            forwards: ForwardsFile::default(),
            forwards_path: None,
            forward_runtime: HashMap::new(),
            forward_running: HashMap::new(),
            forward_registry: std::sync::Arc::new(std::sync::Mutex::new(ForwardRegistry::new())),
            forward_pending_restart: HashSet::new(),
            wheel_reducer: WheelReducer::new(wheel_gesture_quiet_ms),
            wheel_target: None,
            wheel_scroll_lines,
            wheel_gesture_quiet_ms,
            bell_enabled,
            bell_last_shown: None,
            url_press: None,
            plaintext_verify_rx: None,
            plaintext_pending_id: None,
            pending_vault_update_secret: None,
            workspaces: WorkspaceSet::default(),
            next_pane_id: 1,
            focused_pane: None,
            zoomed_pane: None,
            resize_mode: false,
            pending_connect_placement: None,
            split_drag: None,
            last_split_click: None,
            last_pane_click: None,
            last_terminal_click: None,
        };

        app.rebuild_visible_hosts();

        // 配置错误在启动时就提示给用户。
        let mut errors = config_errors;
        errors.extend(app.config.load_warnings.clone());
        errors.extend(sb_errors);
        errors.extend(sl_errors);
        errors.extend(kb_errors);
        if !errors.is_empty() {
            app.set_status(errors.join("；"), StatusKind::Error);
        }
        app
    }

    /// 记录启动时增强键盘协议的实际启用结果，并重新计算 `window_mod_key=auto`。
    ///
    /// 环境显式覆盖（`WTUI_SUPER_KEYS` / `WTUI_KEYBOARD_PROTOCOL`）仍由 keymap 优先处理。
    pub fn set_keyboard_protocol_enabled(&mut self, enabled: bool) {
        self.keyboard_protocol_enabled = enabled;
        self.super_keyboard_confirmed = keymap::detect_super_keyboard_support_for(enabled);
        self.effective_window_mod =
            keymap::effective_window_mod(&self.config.general.window_mod_key, self.super_keyboard_confirmed);
        self.force_redraw = true;
    }

    /// 当前终端/平台/生效 Mod 的只读诊断；`?` 速查与 `H` 手册共用，绝不输出原始环境或秘密。
    pub fn terminal_diagnostics(&self) -> keymap::TerminalDiagnostics {
        keymap::build_terminal_diagnostics(
            &self.terminal_env,
            &self.config.general.window_mod_key,
            self.super_keyboard_confirmed,
            self.effective_window_mod,
            self.platform,
        )
    }

    // ---- R7 空闲自动锁定 ----------------------------------------------------

    /// 注入时钟（测试用假时钟）并把最后活动时间重置为当前时刻。
    pub fn set_clock(&mut self, clock: Box<dyn Clock>) {
        self.clock = clock;
        self.last_activity = self.clock.now();
    }

    /// 刷新最后用户输入时间（任意键/鼠标/文本输入）。
    pub fn touch_activity(&mut self) {
        self.last_activity = self.clock.now();
    }

    /// 凭据库当前是否已自动锁定。
    pub fn is_vault_locked(&self) -> bool {
        self.locked_vault_path.is_some()
    }

    /// 检查空闲超时并执行锁定；返回本次是否触发了锁定。
    pub fn check_auto_lock(&mut self) -> bool {
        if self.is_vault_locked() || self.vault.is_none() {
            return false;
        }
        let secs = self.config.general.vault_auto_lock_secs;
        if secs == 0 {
            return false;
        }
        let now = self.clock.now();
        if now.saturating_duration_since(self.last_activity) >= Duration::from_secs(secs) {
            self.lock_vault(now);
            true
        } else {
            false
        }
    }

    /// 立即锁定凭据库：清空内存 vault 解密条目、`SessionCreds` 并标记重连需重新提示；
    /// 关闭已打开的凭据/主密码/密码模态框（凭据请求重新排队）；活 SSH 会话保持不断开。
    pub fn lock_vault(&mut self, now: Instant) {
        if self.is_vault_locked() {
            return;
        }
        let Some(vault) = self.vault.take() else {
            return;
        };
        self.locked_vault_path = Some(vault.path().to_path_buf());
        self.plaintext_verify_rx = None;
        self.plaintext_pending_id = None;
        drop(vault); // Drop 中 zeroize key 与凭据明文
        for rec in &mut self.sessions {
            rec.creds = crate::session::SessionCreds::default();
            rec.creds_cleared_by_lock = true;
        }
        let prev = self.modal.take();
        let resume = match prev {
            None | Some(Modal::Locked(_)) => None,
            Some(Modal::Credentials(c)) => {
                if let CredentialTarget::ProtocolAuth { request } = c.target {
                    self.credential_queue.push_front(request);
                }
                None
            }
            Some(Modal::ProxyAuth(p)) => {
                self.credential_queue.push_front(p.request);
                None
            }
            Some(Modal::TextInput(t)) => match t.target {
                TextTarget::ManualPassword { target } => {
                    if let CredentialTarget::ProtocolAuth { request } = *target {
                        self.credential_queue.push_front(request);
                    }
                    None
                }
                _ => Some(Box::new(Modal::TextInput(t))),
            },
            Some(Modal::MasterPassword(_))
            | Some(Modal::ChangeMasterPassword(_))
            | Some(Modal::CredentialEditor(_))
            | Some(Modal::CredentialManager(_))
            | Some(Modal::PlaintextVerify(_))
            | Some(Modal::CredentialChooser(_))
            | Some(Modal::CredentialEditChooser(_))
            | Some(Modal::CredentialPair(_))
            | Some(Modal::LoginCredentialChooser(_))
            | Some(Modal::AuthRecovery(_))
            | Some(Modal::HostPicker(_)) => None,
            Some(other) => Some(Box::new(other)),
        };
        self.modal = Some(Modal::Locked(LockedModal { input: String::new(), error: None, resume }));
        self.last_activity = now;
        self.force_redraw = true;
        self.set_status("凭据库已自动锁定，请输入主密码解锁", StatusKind::Info);
    }

    /// 用主密码打开锁定的凭据库（不处理模态框恢复）。
    fn open_vault_after_lock(&mut self, password: &str) -> Result<(), String> {
        if password.is_empty() {
            return Err("请输入主密码".to_string());
        }
        let Some(path) = self.locked_vault_path.clone() else {
            return Err("凭据库当前未锁定".to_string());
        };
        let vault = Vault::open(&path, password).map_err(|e| e.to_string())?;
        self.vault = Some(vault);
        self.locked_vault_path = None;
        self.last_activity = self.clock.now();
        self.force_redraw = true;
        self.set_status("凭据库已解锁", StatusKind::Success);
        Ok(())
    }

    /// 提交主密码解锁（处理锁定模态框恢复并依次显示排队中的凭据请求）。
    pub fn submit_vault_unlock(&mut self, password: &str) -> Result<(), String> {
        self.open_vault_after_lock(password)?;
        let resume = match self.modal.take() {
            Some(Modal::Locked(m)) => m.resume,
            _ => None,
        };
        self.modal = resume.map(|b| *b);
        self.show_next_credential_request();
        Ok(())
    }

    // ---- R4 端口转发 -----------------------------------------------------

    /// 设置转发规则与显式 `forwards.toml` 路径（启动时由主程序加载）。
    pub fn set_forwards(&mut self, forwards: ForwardsFile, path: Option<PathBuf>) {
        self.forwards = forwards;
        self.forwards_path = path;
    }

    /// 保存 `forwards.toml`（无显式路径时静默跳过）。
    pub fn save_forwards(&mut self) -> Result<(), String> {
        if let Some(path) = self.forwards_path.clone() {
            self.forwards.save(&path).map_err(|e| format!("保存转发规则失败：{e}"))?;
        }
        Ok(())
    }

    /// 某规则的运行期状态（不存在时视为停止）。
    pub fn forward_runtime_status(&self, rule_id: &str) -> ForwardStatus {
        self.forward_runtime.get(rule_id).map(|r| r.status.clone()).unwrap_or_default()
    }

    /// 取（必要时创建）某规则的运行期状态。
    pub fn forward_runtime_entry_mut(&mut self, rule_id: &str) -> &mut ForwardRuleRuntime {
        self.forward_runtime.entry(rule_id.to_string()).or_default()
    }

    /// 规则状态显示文本（含实际端口）。
    pub fn forward_status_text(&self, rule_id: &str) -> String {
        let status = self.forward_runtime_status(rule_id);
        match &status {
            ForwardStatus::Running => match self.forward_runtime.get(rule_id).and_then(|r| r.actual_port) {
                Some(port) => format!("运行中 (:{port})"),
                None => "运行中".to_string(),
            },
            other => other.label(),
        }
    }

    /// 主机显示名（按 host_id 查主机列表）。
    pub fn host_label_by_id(&self, host_id: &str) -> String {
        self.hosts
            .iter()
            .find(|h| h.id == host_id)
            .map(|h| h.display_name())
            .unwrap_or_else(|| host_id.to_string())
    }

    /// 打开端口转发管理列表。
    pub fn open_forward_manager(&mut self) {
        let selected = self
            .modal
            .as_ref()
            .and_then(|m| match m {
                Modal::PortForward(m) => Some(m.selected),
                _ => None,
            })
            .unwrap_or(0)
            .min(self.forwards.rules.len().saturating_sub(1));
        self.modal = Some(Modal::PortForward(PortForwardModal { selected, error: None }));
        self.force_redraw = true;
    }

    /// 打开转发规则编辑框（`None` 新建，`Some(id)` 编辑已有）。
    pub fn open_forward_editor(&mut self, rule_id: Option<&str>) {
        let (draft, is_new) = match rule_id.and_then(|id| self.forwards.rule(id)) {
            Some(rule) => (ForwardDraft::from_rule(rule), false),
            None => {
                let id = self.forwards.generate_id();
                let host_id = self.hosts.first().map(|h| h.id.clone()).unwrap_or_default();
                (
                    ForwardDraft {
                        id,
                        name: String::new(),
                        host_id,
                        kind: ForwardKind::Local,
                        bind_addr: "127.0.0.1".to_string(),
                        bind_port: String::new(),
                        target_host: String::new(),
                        target_port: String::new(),
                        auto_start: false,
                    },
                    true,
                )
            }
        };
        self.modal = Some(Modal::PortForwardEditor(PortForwardEditorModal {
            draft,
            field: 0,
            editing: is_new,
            is_new,
            error: None,
        }));
        self.force_redraw = true;
    }

    /// 打开转发编辑器的主机选择列表。
    pub fn open_forward_host_chooser(&mut self, editor: PortForwardEditorModal) {
        let selected = self.hosts.iter().position(|h| h.id == editor.draft.host_id).unwrap_or(0);
        self.modal =
            Some(Modal::ForwardHostChooser(ForwardHostChooserModal { editor: Box::new(editor), selected }));
        self.force_redraw = true;
    }

    /// 在主机选择列表里选中主机并返回编辑器；主机列表为空时在编辑器显示错误。
    pub fn activate_forward_host_chooser_item(&mut self, chooser: ForwardHostChooserModal, idx: usize) {
        let mut editor = *chooser.editor;
        if let Some(host) = self.hosts.get(idx).cloned() {
            editor.draft.host_id = host.id;
            editor.error = None;
        } else {
            editor.error = Some("请先创建主机".to_string());
        }
        self.modal = Some(Modal::PortForwardEditor(editor));
        self.force_redraw = true;
    }

    /// 把编辑草稿校验并转换为规则；失败返回中文错误。
    pub fn validate_forward_editor(
        &self,
        editor: &PortForwardEditorModal,
    ) -> Result<PortForwardRule, String> {
        let d = &editor.draft;
        let id = d.id.trim().to_string();
        if id.is_empty() {
            return Err("规则 id 不能为空".to_string());
        }
        if editor.is_new && self.forwards.rule(&id).is_some() {
            return Err(format!("规则 id 重复：{id}"));
        }
        if !editor.is_new && self.forwards.rule(&id).is_none() {
            // 编辑的规则被并发删除：按新增处理会破坏唯一性，直接报错。
            return Err(format!("规则不存在：{id}"));
        }
        let bind_port = parse_port_input(&d.bind_port, "绑定端口")?;
        let (target_host, target_port) = match d.kind {
            ForwardKind::Dynamic => (String::new(), 0),
            _ => {
                let host = d.target_host.trim().to_string();
                if host.is_empty() {
                    return Err("目标地址不能为空".to_string());
                }
                let tp = parse_port_input(&d.target_port, "目标端口")?;
                (host, tp)
            }
        };
        let rule = PortForwardRule {
            id: id.clone(),
            name: d.name.trim().to_string(),
            host_id: d.host_id.trim().to_string(),
            kind: d.kind,
            bind_addr: d.bind_addr.trim().to_string(),
            bind_port,
            target_host,
            target_port,
            auto_start: d.auto_start,
        };
        let host_ids: Vec<String> = self.hosts.iter().map(|h| h.id.clone()).collect();
        ForwardsFile::validate_rule(&rule, &host_ids)?;
        Ok(rule)
    }

    /// 保存已校验的转发规则到内存与磁盘。
    pub fn apply_forward_rule(&mut self, rule: PortForwardRule, is_new: bool) -> Result<(), String> {
        if is_new && self.forwards.rule(&rule.id).is_some() {
            return Err(format!("规则 id 重复：{}", rule.id));
        }
        match self.forwards.rule_mut(&rule.id) {
            Some(existing) => *existing = rule.clone(),
            None => self.forwards.rules.push(rule.clone()),
        }
        let res = self.save_forwards();
        self.forward_runtime.entry(rule.id).or_default();
        res
    }

    /// 删除规则（内存 + 磁盘；调用方需先停止运行中的实例）。
    pub fn remove_forward_rule(&mut self, rule_id: &str) -> Result<(), String> {
        self.forwards.rules.retain(|r| r.id != rule_id);
        self.forward_runtime.remove(rule_id);
        self.forward_pending_restart.remove(rule_id);
        self.save_forwards()
    }

    /// 按几何方向移动焦点（Pane + 可见侧栏/SFTP）。返回是否需要重载 SFTP。
    pub fn focus_direction(&mut self, direction: Direction) -> bool {
        #[derive(Clone, Copy)]
        enum Area {
            Pane(PaneId),
            Sidebar,
            Sftp,
        }
        let current_rect = match self.focus {
            Focus::Sidebar => self.layout.sidebar,
            Focus::Sftp => self.layout.sftp,
            Focus::Terminal => self
                .focused_pane
                .or_else(|| self.active_workspace().focused_pane())
                .and_then(|p| self.layout.pane_rects.iter().find(|(id, _)| *id == p).map(|(_, r)| *r)),
        };
        let Some(current) = current_rect else {
            self.set_status("当前没有可聚焦的可见区域", StatusKind::Info);
            return false;
        };
        let mut candidates: Vec<(usize, Rect)> = Vec::new();
        let mut areas: HashMap<usize, Area> = HashMap::new();
        for (i, (pane, rect)) in self.layout.pane_rects.iter().enumerate() {
            if *pane == self.focused_pane.unwrap_or(PaneId(0)) && self.focus == Focus::Terminal {
                continue;
            }
            candidates.push((i, *rect));
            areas.insert(i, Area::Pane(*pane));
        }
        if self.sidebar_visible {
            if let Some(rect) = self.layout.sidebar {
                if self.focus != Focus::Sidebar {
                    let id = 100_000usize;
                    candidates.push((id, rect));
                    areas.insert(id, Area::Sidebar);
                }
            }
        }
        if self.sftp_visible && self.active_sftp_allowed() && self.active_sftp().is_some() {
            if let Some(rect) = self.layout.sftp {
                if self.focus != Focus::Sftp {
                    let id = 100_001usize;
                    candidates.push((id, rect));
                    areas.insert(id, Area::Sftp);
                }
            }
        }
        let Some(target_id) = crate::workspace::directional_rect(current, direction, &candidates) else {
            self.set_status("该方向没有可聚焦区域", StatusKind::Info);
            return false;
        };
        match areas.get(&target_id).copied() {
            Some(Area::Pane(pane)) => {
                self.focus_pane(pane, false);
                true
            }
            Some(Area::Sidebar) => {
                self.focus = Focus::Sidebar;
                self.force_redraw = true;
                true
            }
            Some(Area::Sftp) => {
                self.focus = Focus::Sftp;
                self.force_redraw = true;
                true
            }
            None => false,
        }
    }

    /// 调整当前焦点 Pane 所在分割容器的比例（±5%，10%–90%）。
    fn resize_focused_split(&mut self, direction: Direction) -> bool {
        let Some(pane) = self.focused_pane else { return false };
        let Some(ws) = self.workspaces.workspaces.get_mut(&self.workspaces.active) else { return false };
        let Some(leaf) = ws.leaf_container(pane) else { return false };
        let Some(parent) = ws.node(leaf).and_then(|n| n.parent) else {
            self.set_status("当前窗格没有可调整的分割线", StatusKind::Info);
            return false;
        };
        let Some(Container::Split { orient, ratio, first, .. }) = ws.container(parent).cloned() else {
            self.set_status("当前窗格没有可调整的分割线", StatusKind::Info);
            return false;
        };
        let is_first = first == leaf;
        let delta = match (orient, direction) {
            (Orient::Horizontal, Direction::Right) => {
                if is_first {
                    0.05
                } else {
                    -0.05
                }
            }
            (Orient::Horizontal, Direction::Left) => {
                if is_first {
                    -0.05
                } else {
                    0.05
                }
            }
            (Orient::Vertical, Direction::Down) => {
                if is_first {
                    0.05
                } else {
                    -0.05
                }
            }
            (Orient::Vertical, Direction::Up) => {
                if is_first {
                    -0.05
                } else {
                    0.05
                }
            }
            _ => {
                self.set_status("方向与当前分割线不匹配", StatusKind::Info);
                return false;
            }
        };
        let next = crate::workspace::normalize_ratio(ratio + delta);
        if (next - ratio).abs() < f32::EPSILON {
            return false;
        }
        ws.set_ratio(parent, next);
        self.set_status(format!("分割比例：{}%", (next * 100.0).round() as i32), StatusKind::Info);
        self.force_redraw = true;
        true
    }

    /// resize 模式按键处理（h/j/k/l/方向键 ±5%，Enter/Esc 退出）。
    fn handle_resize_mode_key(&mut self, key: KeyEvent) -> Option<Vec<Action>> {
        if !self.resize_mode {
            return None;
        }
        let dir = match key.code {
            KeyCode::Esc | KeyCode::Enter => {
                self.resize_mode = false;
                self.set_status("已退出调整大小模式", StatusKind::Info);
                self.force_redraw = true;
                return Some(Vec::new());
            }
            KeyCode::Char('h') | KeyCode::Left => Some(Direction::Left),
            KeyCode::Char('l') | KeyCode::Right => Some(Direction::Right),
            KeyCode::Char('j') | KeyCode::Down => Some(Direction::Down),
            KeyCode::Char('k') | KeyCode::Up => Some(Direction::Up),
            _ => None,
        };
        if let Some(dir) = dir {
            self.resize_focused_split(dir);
        }
        Some(Vec::new())
    }

    /// 窗口 Mod 层/命令 `n` 的统一派发。
    pub fn dispatch_window_intent(&mut self, intent: Intent) -> Vec<Action> {
        let mut actions = Vec::new();
        // 最大化仅对当前可见叶子有效；失效目标直接清理。
        if self.zoomed_pane.is_some() && self.visible_zoom_pane().is_none() {
            self.zoomed_pane = None;
            self.force_redraw = true;
        }
        // 最大化下方向键先退出缩放并保留当前焦点，避免意外移动或落到隐藏窗格。
        if matches!(
            intent,
            Intent::WindowFocusLeft
                | Intent::WindowFocusRight
                | Intent::WindowFocusUp
                | Intent::WindowFocusDown
        ) && self.visible_zoom_pane().is_some()
        {
            self.zoomed_pane = None;
            self.set_status("已退出最大化", StatusKind::Info);
            self.force_redraw = true;
            return actions;
        }
        let dir = match intent {
            Intent::WindowFocusLeft => Some(Direction::Left),
            Intent::WindowFocusRight => Some(Direction::Right),
            Intent::WindowFocusUp => Some(Direction::Up),
            Intent::WindowFocusDown => Some(Direction::Down),
            Intent::WindowMoveLeft => {
                self.swap_focused_pane(Direction::Left);
                None
            }
            Intent::WindowMoveRight => {
                self.swap_focused_pane(Direction::Right);
                None
            }
            Intent::WindowMoveUp => {
                self.swap_focused_pane(Direction::Up);
                None
            }
            Intent::WindowMoveDown => {
                self.swap_focused_pane(Direction::Down);
                None
            }
            Intent::WindowWorkspace1
            | Intent::WindowWorkspace2
            | Intent::WindowWorkspace3
            | Intent::WindowWorkspace4
            | Intent::WindowWorkspace5
            | Intent::WindowWorkspace6
            | Intent::WindowWorkspace7
            | Intent::WindowWorkspace8
            | Intent::WindowWorkspace9 => {
                let ws = match intent {
                    Intent::WindowWorkspace1 => 1,
                    Intent::WindowWorkspace2 => 2,
                    Intent::WindowWorkspace3 => 3,
                    Intent::WindowWorkspace4 => 4,
                    Intent::WindowWorkspace5 => 5,
                    Intent::WindowWorkspace6 => 6,
                    Intent::WindowWorkspace7 => 7,
                    Intent::WindowWorkspace8 => 8,
                    _ => 9,
                };
                self.switch_workspace(ws);
                if self.sftp_visible
                    && self.active_session().is_some_and(|r| r.is_connected())
                    && self.active_session().is_some_and(|r| !self.sftp_runtimes.contains_key(&r.id))
                {
                    actions.push(Action::ReloadSftpForActive);
                }
                None
            }
            Intent::WindowMoveToWorkspace1
            | Intent::WindowMoveToWorkspace2
            | Intent::WindowMoveToWorkspace3
            | Intent::WindowMoveToWorkspace4
            | Intent::WindowMoveToWorkspace5
            | Intent::WindowMoveToWorkspace6
            | Intent::WindowMoveToWorkspace7
            | Intent::WindowMoveToWorkspace8
            | Intent::WindowMoveToWorkspace9 => {
                let ws = match intent {
                    Intent::WindowMoveToWorkspace1 => 1,
                    Intent::WindowMoveToWorkspace2 => 2,
                    Intent::WindowMoveToWorkspace3 => 3,
                    Intent::WindowMoveToWorkspace4 => 4,
                    Intent::WindowMoveToWorkspace5 => 5,
                    Intent::WindowMoveToWorkspace6 => 6,
                    Intent::WindowMoveToWorkspace7 => 7,
                    Intent::WindowMoveToWorkspace8 => 8,
                    _ => 9,
                };
                self.move_focused_pane_to_workspace(ws);
                None
            }
            Intent::WindowSplitVertical => {
                if let Some(target) = self.focused_pane {
                    self.open_host_picker(PanePlacement::Split { target, orient: Orient::Horizontal });
                } else {
                    self.set_status("请先聚焦一个窗格再分屏", StatusKind::Info);
                }
                None
            }
            Intent::WindowSplitHorizontal => {
                if let Some(target) = self.focused_pane {
                    self.open_host_picker(PanePlacement::Split { target, orient: Orient::Vertical });
                } else {
                    self.set_status("请先聚焦一个窗格再分屏", StatusKind::Info);
                }
                None
            }
            Intent::WindowToggleSplit => {
                self.apply_layout_to_focus(None);
                None
            }
            Intent::WindowLayoutTabbed => {
                self.apply_layout_to_focus(Some(LayoutKind::Tabbed));
                None
            }
            Intent::WindowLayoutStacked => {
                self.apply_layout_to_focus(Some(LayoutKind::Stacked));
                None
            }
            Intent::WindowLayoutSplit => {
                self.apply_layout_to_focus(Some(LayoutKind::Split(Orient::Horizontal)));
                None
            }
            Intent::WindowToggleFullscreen => {
                if let Some(pane) = self.focused_pane {
                    self.zoomed_pane = if self.zoomed_pane == Some(pane) { None } else { Some(pane) };
                    self.set_status(
                        if self.zoomed_pane.is_some() {
                            "已最大化当前窗格"
                        } else {
                            "已退出最大化"
                        },
                        StatusKind::Info,
                    );
                    self.force_redraw = true;
                }
                None
            }
            Intent::WindowResizeMode => {
                self.resize_mode = !self.resize_mode;
                self.set_status(
                    if self.resize_mode {
                        "调整大小: h/j/k/l 调整分割线，Enter/Esc 退出"
                    } else {
                        "已退出调整大小模式"
                    },
                    StatusKind::Info,
                );
                self.force_redraw = true;
                None
            }
            Intent::WindowBalance => {
                self.active_workspace_mut().balance();
                self.set_status("已平衡当前工作区布局", StatusKind::Success);
                self.force_redraw = true;
                None
            }
            Intent::WindowFocusParent => {
                let pane = self.focused_pane;
                let target = self.active_workspace_mut().focus_parent(pane);
                match target {
                    Some(FocusTarget::Container(_)) => {
                        self.focus = Focus::Terminal;
                        self.set_status("已聚焦父容器（再按 Mod+a 返回子窗格）", StatusKind::Info);
                    }
                    Some(FocusTarget::Pane(p)) => {
                        self.focus_pane(p, false);
                    }
                    None => self.set_status("当前没有父容器", StatusKind::Info),
                }
                self.force_redraw = true;
                None
            }
            Intent::WindowClosePane => {
                actions.extend(self.request_close_focused_pane());
                None
            }
            Intent::WindowNewTab => {
                self.open_host_picker(PanePlacement::NewTab);
                None
            }
            Intent::WindowRenameWorkspace => {
                let ws = self.workspaces.active;
                self.open_rename_workspace_modal(ws);
                None
            }
            Intent::WindowPrevChild | Intent::WindowNextChild => {
                let delta = if intent == Intent::WindowPrevChild { -1 } else { 1 };
                let pane = self.focused_pane;
                let active_ws = self.workspaces.active;
                let cycled = self
                    .workspaces
                    .workspaces
                    .get_mut(&active_ws)
                    .and_then(|ws| ws.cycle_active_child(pane, delta));
                match cycled {
                    Some((cid, next, leaf)) => {
                        let child_count = match self.active_workspace().container(cid) {
                            Some(Container::Tabbed { children, .. })
                            | Some(Container::Stacked { children, .. }) => children.len(),
                            _ => 0,
                        };
                        let before = self.active_session().map(|r| r.id);
                        self.focus_pane(leaf, false);
                        self.set_status(
                            format!("已切换容器子项 {}/{}", next + 1, child_count.max(next + 1)),
                            StatusKind::Info,
                        );
                        if self.sftp_visible
                            && self.active_session().is_some_and(|r| Some(r.id) != before && r.is_connected())
                            && self.active_session().is_some_and(|r| !self.sftp_runtimes.contains_key(&r.id))
                        {
                            actions.push(Action::ReloadSftpForActive);
                        }
                    }
                    None => {
                        self.set_status("当前没有可切换的 Tabbed/Stacked 子项", StatusKind::Info);
                    }
                }
                self.force_redraw = true;
                None
            }
            _ => None,
        };
        if let Some(dir) = dir {
            let before = self.active_session().map(|r| r.id);
            if self.focus_direction(dir)
                && self.focus == Focus::Terminal
                && self.sftp_visible
                && self.active_session().is_some_and(|r| Some(r.id) != before && r.is_connected())
                && self.active_session().is_some_and(|r| !self.sftp_runtimes.contains_key(&r.id))
            {
                actions.push(Action::ReloadSftpForActive);
            }
        }
        actions
    }

    fn apply_layout_to_focus(&mut self, kind: Option<LayoutKind>) {
        let Some(pane) = self.focused_pane else {
            self.set_status("当前没有聚焦的窗格", StatusKind::Info);
            return;
        };
        let Some(ws) = self.workspaces.workspaces.get_mut(&self.workspaces.active) else { return };
        let target = match ws.focus {
            Some(FocusTarget::Container(c)) => Some(c),
            _ => ws.leaf_container(pane).and_then(|leaf| ws.node(leaf).and_then(|n| n.parent)),
        };
        let Some(target) = target else {
            self.set_status("当前窗格没有可切换布局的父容器", StatusKind::Info);
            return;
        };
        let desired = match kind {
            Some(k) => k,
            None => match ws.container(target) {
                Some(Container::Split { orient, .. }) => LayoutKind::Split(orient.toggled()),
                _ => LayoutKind::Split(Orient::Horizontal),
            },
        };
        if ws.set_layout(target, desired) {
            self.set_status("已切换布局", StatusKind::Success);
        } else {
            self.set_status("当前容器无法应用该布局", StatusKind::Info);
        }
        self.force_redraw = true;
    }

    /// 请求关闭当前焦点 Pane（多 Pane 容器二次确认；默认只关焦点 Pane）。
    pub fn request_close_focused_pane(&mut self) -> Vec<Action> {
        let Some(pane) = self.focused_pane else {
            self.set_status("当前没有聚焦的窗格", StatusKind::Info);
            return Vec::new();
        };
        let ws = self.active_workspace();
        let session = ws.panes.get(&pane).and_then(|p| p.session_id);
        let visible_leaves = ws.visible_leaf_ids();
        if visible_leaves.len() > 1 {
            let label = ws.panes.get(&pane).map(|p| p.title.clone()).unwrap_or_else(|| "窗格".into());
            self.modal = Some(Modal::Confirm(ConfirmModal {
                message: format!(
                    "确定关闭当前 Pane “{label}” 吗？当前容器共 {} 个 Pane；默认只关闭焦点 Pane。",
                    visible_leaves.len()
                ),
                action: ConfirmAction::ClosePane { pane, session },
            }));
            self.force_redraw = true;
            return Vec::new();
        }
        if let Some(sid) = session {
            self.request_close_session(sid)
        } else {
            self.remove_pane_record(pane);
            Vec::new()
        }
    }

    /// 请求关闭整个 Tab（根 Tabbed 的当前子节点）；单 Pane Tab 兼容既有确认逻辑。
    pub fn request_close_current_tab(&mut self) -> Vec<Action> {
        let ws = self.active_workspace();
        let Some((tab_idx, child)) = self
            .focused_pane
            .and_then(|p| ws.root_tab_for_pane(p))
            .or_else(|| ws.root_active_tab().and_then(|i| ws.root_tabs().get(i).copied().map(|c| (i, c))))
        else {
            if let Some(sid) = self.active_session().map(|r| r.id) {
                return self.request_close_session(sid);
            }
            return Vec::new();
        };
        let panes = ws.leaves_in(child);
        if panes.len() <= 1 {
            if let Some(sid) = panes.first().and_then(|p| ws.panes.get(p)).and_then(|p| p.session_id) {
                return self.request_close_session(sid);
            }
            let _ = tab_idx;
            self.modal = Some(Modal::Confirm(ConfirmModal {
                message: "确定关闭当前空 Tab 吗？".to_string(),
                action: ConfirmAction::CloseTab { panes, sessions: Vec::new() },
            }));
            return Vec::new();
        }
        let sessions: Vec<SessionId> =
            panes.iter().filter_map(|p| ws.panes.get(p)).filter_map(|p| p.session_id).collect();
        self.modal = Some(Modal::Confirm(ConfirmModal {
            message: format!("确定关闭当前 Tab 吗？将关闭其中 {} 个 Pane。", panes.len()),
            action: ConfirmAction::CloseTab { panes, sessions },
        }));
        self.force_redraw = true;
        Vec::new()
    }

    /// 按会话所在 Tab 请求关闭（Tab chip ✕ 使用）。
    pub fn request_close_tab_for_session(&mut self, session_id: SessionId) -> Vec<Action> {
        if let Some(pane) = self.pane_for_session(session_id) {
            let before = self.focused_pane;
            if self.workspace_id_for_pane(pane).is_some() {
                let mut ws_id = self.workspace_id_for_pane(pane);
                if let Some(id) = ws_id {
                    if let Some(ws) = self.workspaces.workspaces.get_mut(&id) {
                        if let Some((idx, _)) = ws.root_tab_for_pane(pane) {
                            ws.set_root_active_tab(idx);
                        }
                        ws.focus = Some(FocusTarget::Pane(pane));
                    }
                    self.workspaces.active = id;
                    self.focused_pane = Some(pane);
                }
                ws_id = None;
                let _ = ws_id;
            }
            let actions = self.request_close_current_tab();
            if actions.is_empty() && self.modal.is_none() {
                self.focused_pane = before;
            }
            actions
        } else {
            self.request_close_session(session_id)
        }
    }

    /// 按 Pane 所在 Tab 请求关闭（恢复占位 Pane 的 chip ✕ 使用）。
    pub fn request_close_tab_for_pane(&mut self, pane: PaneId) -> Vec<Action> {
        if self.workspace_id_for_pane(pane).is_none() {
            return Vec::new();
        }
        self.focus_pane(pane, false);
        self.request_close_current_tab()
    }

    /// 将工作区焦点/活动 Tab 与 `active` 会话对齐（兼容外部直接修改 active 的调用方）。
    pub fn reconcile_active_session_focus(&mut self) {
        // 最大化目标已不在当前工作区可见叶子中：自动清理失效 ZOOM 状态。
        if self.zoomed_pane.is_some() && self.visible_zoom_pane().is_none() {
            self.zoomed_pane = None;
            self.force_redraw = true;
        }
        let Some(sid) = self.active_session().map(|r| r.id) else {
            return;
        };
        let Some(pane) = self.pane_for_session(sid) else {
            return;
        };
        let Some(ws_id) = self.workspace_id_for_pane(pane) else {
            return;
        };
        // 已一致时不要覆盖 Container 级焦点（focus parent 后 active 仍指向原会话）。
        if self.workspaces.active == ws_id && self.focused_pane == Some(pane) {
            return;
        }
        let changed_workspace = self.workspaces.active != ws_id;
        if changed_workspace {
            self.workspaces.switch(ws_id);
            self.zoomed_pane = None;
            self.resize_mode = false;
        }
        self.focused_pane = Some(pane);
        if let Some(ws) = self.workspaces.workspaces.get_mut(&ws_id) {
            if let Some((tab_idx, _)) = ws.root_tab_for_pane(pane) {
                ws.set_root_active_tab(tab_idx);
            }
            ws.focus = Some(FocusTarget::Pane(pane));
        }
        if changed_workspace {
            self.force_redraw = true;
        }
    }

    /// 当前激活会话记录。
    pub fn active_session(&self) -> Option<&SessionRecord> {
        self.active.and_then(|i| self.sessions.get(i))
    }

    /// 当前激活会话记录（可变）。
    pub fn active_session_mut(&mut self) -> Option<&mut SessionRecord> {
        self.active.and_then(|i| self.sessions.get_mut(i))
    }

    /// 按会话 id 查找记录。
    pub fn record_by_id(&self, id: SessionId) -> Option<&SessionRecord> {
        self.sessions.iter().find(|r| r.id == id)
    }

    /// 按会话 id 查找记录（可变）。
    pub fn record_by_id_mut(&mut self, id: SessionId) -> Option<&mut SessionRecord> {
        self.sessions.iter_mut().find(|r| r.id == id)
    }

    /// 按会话 id 查找记录下标。
    pub fn record_index_by_id(&self, id: SessionId) -> Option<usize> {
        self.sessions.iter().position(|r| r.id == id)
    }

    /// 设置显式配置文件路径，用于自动保存 known_hosts / 导入结果等。
    pub fn set_config_path(&mut self, path: impl Into<PathBuf>) {
        self.config_path = Some(path.into());
    }

    /// 打开新 Tab / 分屏共用主机选择器（取消不留下空 Pane）。
    pub fn open_host_picker(&mut self, placement: PanePlacement) {
        if matches!(placement, PanePlacement::Split { target, .. } if self.workspace_id_for_pane(target).is_none())
        {
            self.set_status("当前没有可用的分屏目标窗格", StatusKind::Info);
            return;
        }
        if let PanePlacement::ReplacePlaceholder(pane) = placement {
            if self.workspace_id_for_pane(pane).is_none() {
                self.set_status("占位窗格已关闭", StatusKind::Info);
                return;
            }
        }
        self.menu = None;
        self.layout.menu_popup = None;
        self.layout.menu_items.clear();
        self.modal = Some(Modal::HostPicker(HostPickerModal {
            placement,
            selected: self.visible_selected_host().unwrap_or(0),
            filter: FilterState::default(),
            error: None,
        }));
        self.force_redraw = true;
    }

    /// 主机选择器当前过滤后的原始 host 下标。
    pub fn host_picker_indices(&self, picker: &HostPickerModal) -> Vec<usize> {
        self.hosts
            .iter()
            .enumerate()
            .filter(|(_, h)| {
                let eff = self.effective_username(h);
                host_matches_filter(&picker.filter.query, h, &eff)
            })
            .map(|(i, _)| i)
            .collect()
    }

    /// 主机选择器在过滤结果内移动选中项（组标题不参与）。
    pub fn host_picker_move_selection(&self, picker: &mut HostPickerModal, delta: isize) {
        let visible = self.host_picker_indices(picker);
        if visible.is_empty() {
            picker.selected = 0;
            return;
        }
        let pos = visible.iter().position(|&i| i == picker.selected).unwrap_or(0);
        let next = (pos as isize + delta).clamp(0, visible.len() as isize - 1) as usize;
        picker.selected = visible[next];
    }

    /// 主机选择器确认：设置本次连接布局并触发正常的连接前凭证解析。
    pub fn confirm_host_picker(&mut self, picker: HostPickerModal, host_idx: usize) -> Vec<Action> {
        let Some(host) = self.hosts.get(host_idx) else {
            self.modal = Some(Modal::HostPicker(HostPickerModal {
                error: Some("请选择一个有效主机".to_string()),
                ..picker
            }));
            return Vec::new();
        };
        let host_id = host.id.clone();
        let host_title = host.display_name();
        // 未找到主机的占位在用户确认选择器后立即替换 host_id；后续凭据取消不恢复旧失效引用。
        if let PanePlacement::ReplacePlaceholder(pane) = picker.placement {
            if let Some(ws_id) = self.workspace_id_for_pane(pane) {
                if let Some(ws) = self.workspaces.workspaces.get_mut(&ws_id) {
                    if let Some(rec) = ws.panes.get_mut(&pane) {
                        if rec.session_id.is_none() {
                            rec.host_id = Some(host_id.clone());
                            rec.title = host_title;
                        }
                    }
                }
            }
        }
        self.pending_connect_placement = Some(picker.placement);
        self.modal = None;
        self.force_redraw = true;
        vec![Action::Connect { host_id, password: None }]
    }

    /// 当前活动工作区。
    pub fn active_workspace(&self) -> &crate::workspace::Workspace {
        self.workspaces.active_workspace()
    }

    /// 当前活动工作区（可变）。
    pub fn active_workspace_mut(&mut self) -> &mut crate::workspace::Workspace {
        self.workspaces.active_workspace_mut()
    }

    /// 当前工作区中实际可见的 ZOOM Pane；失效的 `zoomed_pane` 返回 `None`。
    pub fn visible_zoom_pane(&self) -> Option<PaneId> {
        self.zoomed_pane.filter(|pane| self.active_workspace().visible_leaf_ids().contains(pane))
    }

    /// 按会话 id 查找绑定的 Pane（跨工作区）。
    pub fn pane_for_session(&self, session_id: SessionId) -> Option<PaneId> {
        self.workspaces
            .workspaces
            .values()
            .flat_map(|w| w.panes.values())
            .find(|p| p.session_id == Some(session_id))
            .map(|p| p.id)
    }

    /// 某个 Pane 的宿主工作区 id。
    pub fn workspace_id_for_pane(&self, pane: PaneId) -> Option<u8> {
        self.workspaces.workspaces.iter().find(|(_, w)| w.panes.contains_key(&pane)).map(|(id, _)| *id)
    }

    /// 聚焦指定 Pane（并在需要时切换工作区），同步 active SessionRecord。
    pub fn focus_pane(&mut self, pane: PaneId, switch_workspace: bool) -> bool {
        let Some(ws_id) = self.workspace_id_for_pane(pane) else { return false };
        let mut changed_workspace = false;
        if switch_workspace && self.workspaces.active != ws_id {
            self.workspaces.switch(ws_id);
            changed_workspace = true;
        }
        let Some(ws) = self.workspaces.workspaces.get_mut(&ws_id) else { return false };
        if let Some((tab_idx, _)) = ws.root_tab_for_pane(pane) {
            ws.set_root_active_tab(tab_idx);
        }
        ws.focus = Some(FocusTarget::Pane(pane));
        self.focused_pane = Some(pane);
        self.focus = Focus::Terminal;
        if changed_workspace || self.zoomed_pane.is_some_and(|zoomed| zoomed != pane) {
            self.zoomed_pane = None;
        }
        let session_id = ws.panes.get(&pane).and_then(|p| p.session_id);
        self.active = session_id.and_then(|sid| self.record_index_by_id(sid));
        self.deactivate_filter_input();
        self.force_redraw = true;
        true
    }

    /// 激活当前工作区内某个 Tabbed/Stacked 容器的指定子项，并把焦点切到其可见叶子 Pane。
    pub fn select_stack_title_item(&mut self, container: ContainerId, index: usize) -> bool {
        let Some(ws) = self.workspaces.workspaces.get_mut(&self.workspaces.active) else { return false };
        if !ws.set_active(container, index) {
            return false;
        }
        let Some(leaf) = ws.first_leaf_or_pane(container) else { return false };
        self.focus_pane(leaf, false)
    }

    /// 把活动会话/焦点同步到占位页所属会话，供鼠标点击 `p`/`R` 复用现有键盘语义。
    fn focus_session_for_placeholder_action(&mut self, session_id: SessionId) -> bool {
        if let Some(pane) = self.pane_for_session(session_id) {
            if !self.focus_pane(pane, true) {
                return false;
            }
            self.focus = Focus::Terminal;
            return true;
        }
        let Some(idx) = self.record_index_by_id(session_id) else { return false };
        self.active = Some(idx);
        self.focus = Focus::Terminal;
        self.force_redraw = true;
        true
    }

    /// 创建 Pending 会话记录（默认在当前工作区根 Tabbed 新开 Tab）。
    pub fn create_session_record(&mut self, host: HostConfig) -> SessionId {
        self.create_session_record_with_placement(host, None)
    }

    /// 创建 Pending 会话记录并按 placement 插入工作区树；失败分屏位置回退新 Tab。
    ///
    /// `PanePlacement::ReplacePlaceholder` 会把恢复的占位 Pane 直接绑定到新会话，
    /// 保留原 PaneId/树位置，并把保存的 cwd 转入新会话的 SFTP 恢复上下文。
    pub fn create_session_record_with_placement(
        &mut self,
        host: HostConfig,
        placement: Option<PanePlacement>,
    ) -> SessionId {
        let id = self.next_session_id;
        self.next_session_id += 1;
        let (w, h) = self.term_size;
        let mut record = SessionRecord::new(id, host.clone(), w.max(20), h.max(5));
        record.state = SessionState::Pending;
        let requested = placement.unwrap_or(PanePlacement::NewTab);

        let mut attached_pane = None;
        let mut resume_cwd = None;
        if let PanePlacement::ReplacePlaceholder(target) = requested {
            if let Some(ws_id) = self.workspace_id_for_pane(target) {
                let can_attach = self
                    .workspaces
                    .workspace(ws_id)
                    .and_then(|ws| ws.panes.get(&target))
                    .is_some_and(|pane| pane.session_id.is_none());
                if can_attach {
                    if let Some(ws) = self.workspaces.workspaces.get_mut(&ws_id) {
                        if let Some(pane) = ws.panes.get_mut(&target) {
                            pane.host_id = Some(host.id.clone());
                            pane.title = host.display_name();
                            pane.session_id = Some(id);
                            pane.restored_scrollback.clear();
                            resume_cwd = pane.cwd.take();
                            if let Some((tab_idx, _)) = ws.root_tab_for_pane(target) {
                                ws.set_root_active_tab(tab_idx);
                            }
                            ws.focus = Some(FocusTarget::Pane(target));
                        }
                    }
                    self.workspaces.active = ws_id;
                    attached_pane = Some(target);
                }
            }
        }

        let (pid, used_placement, attached) = if let Some(pane) = attached_pane {
            (pane, requested, true)
        } else {
            let pane_id = PaneId(self.next_pane_id);
            self.next_pane_id += 1;
            let mut pane = PaneRecord::new(pane_id, Some(host.id.clone()), host.display_name());
            pane.session_id = Some(id);
            let inserted = {
                let ws = self.workspaces.active_workspace_mut();
                let result = ws.insert_pane(pane.clone(), requested).map(|pid| (pid, requested));
                match result {
                    Ok(v) => v,
                    Err(_) => {
                        // 目标 Pane 已关闭/不存在：回退新 Tab，不留空 Pane。
                        let pid = ws.insert_pane(pane, PanePlacement::NewTab).expect("新 Tab 插入不应失败");
                        (pid, PanePlacement::NewTab)
                    }
                }
            };
            (inserted.0, inserted.1, false)
        };

        self.sessions.push(record);
        if attached {
            if let Some(cwd) = resume_cwd {
                self.sftp_resume_cwd.insert(id, cwd);
            }
            if let Some(rec) = self.sessions.last_mut() {
                rec.reload_sftp_after_reconnect = self.sftp_visible;
            }
        }
        self.active = Some(self.sessions.len() - 1);
        self.focused_pane = Some(pid);
        self.focus = Focus::Terminal;
        let ws = self.workspaces.active_workspace_mut();
        if let Some((tab_idx, _)) = ws.root_tab_for_pane(pid) {
            ws.set_root_active_tab(tab_idx);
        }
        ws.focus = Some(FocusTarget::Pane(pid));
        if matches!(used_placement, PanePlacement::Split { .. }) {
            self.zoomed_pane = None;
        }
        self.force_redraw = true;
        id
    }

    /// 当前焦点 Pane 若为恢复占位，则触发连接或打开主机选择器替换 host_id。
    pub fn connect_placeholder_pane(&mut self, pane: PaneId) -> Vec<Action> {
        let Some(ws_id) = self.workspace_id_for_pane(pane) else {
            return Vec::new();
        };
        let Some(pane_rec) = self.workspaces.workspace(ws_id).and_then(|ws| ws.panes.get(&pane)).cloned()
        else {
            return Vec::new();
        };
        if pane_rec.session_id.is_some() {
            return Vec::new();
        }
        let live_host = pane_rec
            .host_id
            .as_deref()
            .filter(|id| self.hosts.iter().any(|h| h.id == *id))
            .map(str::to_string);
        if let Some(host_id) = live_host {
            self.pending_connect_placement = Some(PanePlacement::ReplacePlaceholder(pane));
            self.force_redraw = true;
            vec![Action::Connect { host_id, password: None }]
        } else {
            self.open_host_picker(PanePlacement::ReplacePlaceholder(pane));
            Vec::new()
        }
    }

    /// 当前工作区可见 Tab（根 Tabbed 子节点）或旧会话列表回退。
    pub fn tab_entries(&self) -> Vec<TabEntry> {
        let ws = self.active_workspace();
        if ws.root.is_some() && !ws.panes.is_empty() {
            let root_tabs = ws.root_tabs();
            let mut entries = Vec::new();
            for (idx, child) in root_tabs.into_iter().enumerate() {
                let leaves = ws.leaves_in(child);
                if leaves.is_empty() {
                    continue;
                }
                let focused_leaf = self.focused_pane.filter(|p| leaves.contains(p));
                let leaf = focused_leaf.unwrap_or(leaves[0]);
                let pane = ws.panes.get(&leaf);
                let session_id = pane.and_then(|p| p.session_id);
                let rec = session_id.and_then(|sid| self.record_by_id(sid));
                let state = rec.map(|r| r.state);
                let title = rec
                    .map(|r| r.host_label.clone())
                    .or_else(|| pane.map(|p| p.title.clone()))
                    .unwrap_or_else(|| "会话".to_string());
                entries.push(TabEntry {
                    tab_index: idx,
                    pane: leaf,
                    session_id,
                    title,
                    state,
                    host_id: pane.and_then(|p| p.host_id.clone()),
                });
            }
            if !entries.is_empty() {
                return entries;
            }
        }
        // 旧测试/尚未接入工作区的会话列表回退。
        self.sessions
            .iter()
            .enumerate()
            .map(|(i, r)| TabEntry {
                tab_index: i,
                pane: PaneId(0),
                session_id: Some(r.id),
                title: r.host_label.clone(),
                state: Some(r.state),
                host_id: Some(r.host_id.clone()),
            })
            .collect()
    }

    /// 当前工作区 Tab 对应的会话记录下标（用于 [ / ] 切换）。
    pub fn tab_session_indices(&self) -> Vec<usize> {
        let mut out = Vec::new();
        for t in self.tab_entries() {
            let Some(sid) = t.session_id else { continue };
            if let Some(idx) = self.record_index_by_id(sid) {
                if !out.contains(&idx) {
                    out.push(idx);
                }
            }
        }
        out
    }

    /// 激活第 N 个 Tab（0 基）；返回是否会切换活动会话。
    pub fn activate_tab_index(&mut self, index: usize) -> bool {
        let tabs = self.tab_entries();
        let Some(entry) = tabs.get(index).cloned() else { return false };
        if entry.pane.0 != 0 {
            if let Some(ws) = self.workspaces.workspaces.get_mut(&self.workspaces.active) {
                ws.set_root_active_tab(index);
            }
            return self.focus_pane(entry.pane, false);
        }
        if let Some(sid) = entry.session_id {
            return self.activate_session_by_id(sid);
        }
        false
    }

    /// 切换到工作区 N（不存在则按需创建；空工作区不自动回收）。
    pub fn switch_workspace(&mut self, id: u8) -> bool {
        if !(1..=9).contains(&id) {
            self.set_status("工作区编号必须在 1..9 之间", StatusKind::Info);
            return false;
        }
        self.workspaces.switch(id);
        self.zoomed_pane = None;
        self.resize_mode = false;
        self.focus = Focus::Terminal;
        self.deactivate_filter_input();
        let pane = self.workspaces.active_workspace().focused_pane();
        if let Some(p) = pane {
            self.focus_pane(p, false);
        } else {
            self.focused_pane = None;
            self.active = None;
        }
        self.force_redraw = true;
        true
    }

    /// 重命名工作区（空串清除自定义名称）。
    pub fn rename_workspace(&mut self, id: u8, name: &str) {
        if let Some(ws) = self.workspaces.workspace_mut(id) {
            ws.set_name(name);
            let label = ws.display_name();
            self.set_status(format!("工作区 {label} 已重命名"), StatusKind::Success);
        }
        self.force_redraw = true;
    }

    /// 打开指定工作区的重命名输入框（窗口键与工作区右键菜单共用）。
    pub fn open_rename_workspace_modal(&mut self, id: u8) {
        if self.workspaces.workspace(id).is_none() {
            self.set_status(format!("工作区 {id} 不存在"), StatusKind::Info);
            return;
        }
        self.modal = Some(Modal::TextInput(TextInputModal {
            title: format!("重命名工作区 {id}"),
            hint: "输入新名称（留空清除名称）".to_string(),
            input: self.workspaces.workspace(id).and_then(|w| w.name.clone()).unwrap_or_default(),
            cursor: self
                .workspaces
                .workspace(id)
                .and_then(|w| w.name.as_ref())
                .map(|name| name.chars().count())
                .unwrap_or(0),
            target: TextTarget::RenameWorkspace { workspace: id },
            error: None,
        }));
        self.force_redraw = true;
    }

    /// 工作区 chip 的活动连接标记依据：仅统计绑定到该工作区 Pane 的
    /// `Connected / Authenticating / Reconnecting` 会话；Disconnected/Failed 不算。
    pub fn workspace_has_active_connection(&self, id: u8) -> bool {
        self.workspaces.workspace(id).is_some_and(|ws| {
            ws.panes.values().filter_map(|pane| pane.session_id).any(|session_id| {
                self.record_by_id(session_id).is_some_and(|rec| {
                    matches!(
                        rec.state,
                        SessionState::Connected | SessionState::Authenticating | SessionState::Reconnecting
                    )
                })
            })
        })
    }

    /// 请求关闭工作区：空工作区直接移除；非空工作区显示包含 Pane 数的确认框。
    pub fn request_close_workspace(&mut self, id: u8) -> Vec<Action> {
        let Some(ws) = self.workspaces.workspace(id) else {
            self.set_status(format!("工作区 {id} 不存在"), StatusKind::Info);
            return Vec::new();
        };
        if self.workspaces.workspaces.len() <= 1 {
            self.set_status("至少保留一个工作区；可关闭其窗格但不要删除最后一个工作区", StatusKind::Info);
            return Vec::new();
        }
        let panes: Vec<PaneId> = ws.panes.keys().copied().collect();
        let sessions: Vec<SessionId> = ws.panes.values().filter_map(|pane| pane.session_id).collect();
        if panes.is_empty() {
            self.close_workspace_now(id);
            return Vec::new();
        }
        let label = ws.display_name();
        let session_note =
            if sessions.is_empty() { String::new() } else { format!("、{} 个会话", sessions.len()) };
        self.modal = Some(Modal::Confirm(ConfirmModal {
            message: format!(
                "确定关闭工作区 “{label}” 吗？将关闭其中 {} 个 Pane{session_note}。",
                panes.len()
            ),
            action: ConfirmAction::CloseWorkspace { workspace: id, panes, sessions },
        }));
        self.force_redraw = true;
        Vec::new()
    }

    /// 执行工作区关闭并清理全部关联状态（确认后或空工作区直接关闭时调用）。
    ///
    /// 主循环的确认路径会先用统一异步 `close_session_by_id` 停止 Live/SFTP/转发，再调用这里
    /// 移除工作区并兜底清理仍残留的会话记录、占位 Pane、凭据队列与焦点状态。
    pub fn close_workspace_now(&mut self, id: u8) -> bool {
        let Some(ws) = self.workspaces.workspace(id) else {
            self.set_status(format!("工作区 {id} 不存在"), StatusKind::Info);
            return false;
        };
        let label = ws.display_name();
        let session_ids: Vec<SessionId> = ws.panes.values().filter_map(|pane| pane.session_id).collect();
        let was_active = self.workspaces.active == id;
        let active_was_in_closed = self.active_session().is_some_and(|rec| session_ids.contains(&rec.id));
        if let Err(e) = self.workspaces.remove(id) {
            self.set_status(e, StatusKind::Error);
            return false;
        }

        for session_id in &session_ids {
            self.cancel_overwrite_for_session(*session_id);
            if self.record_by_id(*session_id).is_some() {
                self.remove_session_record(*session_id);
            }
            self.drop_credential_requests_for(*session_id);
            self.sftp_runtimes.remove(session_id);
            self.sftp_resume_cwd.remove(session_id);
        }
        self.hostkey_queue.retain(|confirm| !session_ids.contains(&confirm.session_id));
        let modal_closed_session = match &self.modal {
            Some(Modal::AuthRecovery(modal)) => Some(modal.session_id),
            Some(Modal::HostKeyConfirm(modal)) => Some(modal.session_id),
            _ => None,
        };
        if modal_closed_session.is_some_and(|session_id| session_ids.contains(&session_id)) {
            self.modal = None;
        }

        let focus_left_workspace =
            self.focused_pane.is_some_and(|pane| self.workspace_id_for_pane(pane).is_none());
        if was_active || active_was_in_closed || focus_left_workspace {
            self.zoomed_pane = None;
            self.resize_mode = false;
            self.split_drag = None;
            self.mouse_anchor = None;
            self.mouse_drag_pos = None;
            self.last_drag_activity = None;
            self.url_press = None;
            self.last_click = None;
            self.last_pane_click = None;
            self.last_terminal_click = None;
            self.last_split_click = None;
            self.last_prompt = None;
            self.search.close();
            self.focus = Focus::Terminal;
            let next_pane = self.active_workspace().focused_pane();
            if let Some(pane) = next_pane {
                self.focus_pane(pane, false);
            } else {
                self.focused_pane = None;
                self.active = None;
            }
        }
        // 即使旧 Pane 已由确认路径关闭，也保证 active 不悬空。
        if self.active.is_some_and(|idx| idx >= self.sessions.len()) {
            self.active = self.sessions.len().checked_sub(1);
        }
        self.force_redraw = true;
        self.set_status(format!("工作区 {label} 已关闭"), StatusKind::Success);
        true
    }

    /// 移动当前焦点 Pane 到目标工作区（作为目标工作区新 Tab）。
    pub fn move_focused_pane_to_workspace(&mut self, target: u8) -> bool {
        if !(1..=9).contains(&target) {
            self.set_status("工作区编号必须在 1..9 之间", StatusKind::Info);
            return false;
        }
        let from = self.workspaces.active;
        let Some(pane) = self.focused_pane else {
            self.set_status("当前没有聚焦的窗格", StatusKind::Info);
            return false;
        };
        if from == target {
            return false;
        }
        if let Err(e) = self.workspaces.move_pane(from, target, pane) {
            self.set_status(e, StatusKind::Error);
            return false;
        }
        if let Some((_, ws)) =
            self.workspaces.workspaces.iter_mut().find(|(_, w)| w.panes.contains_key(&pane))
        {
            if let Some((idx, _)) = ws.root_tab_for_pane(pane) {
                ws.set_root_active_tab(idx);
            }
        }
        let remaining = self.active_workspace().focused_pane();
        self.focused_pane = remaining;
        if let Some(p) = remaining {
            let sid = self.active_workspace().panes.get(&p).and_then(|p| p.session_id);
            self.active = sid.and_then(|s| self.record_index_by_id(s));
        } else {
            self.active = None;
        }
        self.set_status(format!("已将窗格移动到工作区 {target}"), StatusKind::Success);
        self.force_redraw = true;
        true
    }

    /// 移除一个未关联会话的 Pane（关闭占位/空窗格）。
    pub fn remove_pane_record(&mut self, pane: PaneId) -> bool {
        let Some(ws_id) = self.workspace_id_for_pane(pane) else { return false };
        let mut next_session = None;
        if let Some(ws) = self.workspaces.workspaces.get_mut(&ws_id) {
            ws.remove_pane(pane);
            if self.workspaces.active == ws_id {
                next_session = ws.focused_pane().and_then(|p| ws.panes.get(&p)).and_then(|p| p.session_id);
            }
        }
        if self.focused_pane == Some(pane) {
            let next = self.workspaces.active_workspace().focused_pane();
            self.focused_pane = next;
            if next.is_none() {
                self.active = None;
            }
        }
        if self.zoomed_pane == Some(pane) {
            self.zoomed_pane = None;
        }
        if self.active.is_none() {
            self.active = next_session.and_then(|sid| self.record_index_by_id(sid));
        }
        self.force_redraw = true;
        true
    }

    /// 把当前焦点 Pane 与目标方向最近 Pane 交换（i3 move/swap）。
    pub fn swap_focused_pane(&mut self, direction: Direction) -> bool {
        let Some(current) = self.focused_pane else {
            self.set_status("当前没有聚焦的窗格", StatusKind::Info);
            return false;
        };
        let rects = self.layout.pane_rects.clone();
        let Some(neighbor) = crate::workspace::directional_focus(current, direction, &rects) else {
            self.set_status("该方向没有可交换的窗格", StatusKind::Info);
            return false;
        };
        let Some(ws) = self.workspaces.workspaces.get_mut(&self.workspaces.active) else { return false };
        if !ws.swap_panes(current, neighbor) {
            return false;
        }
        self.focused_pane = Some(current);
        ws.focus = Some(FocusTarget::Pane(current));
        self.force_redraw = true;
        true
    }

    /// 切换到指定会话下标：显示对应终端/占位；清理旧 SFTP 单例并在返回 Live 时请求重载。
    ///
    /// 返回 `true` 表示会话栏仍希望显示 SFTP（`sftp_visible`）且新活动会话 Live 但面板已清理，
    /// 需要主循环调用 `open_sftp_for_active` 重新加载。
    pub fn activate_session_index(&mut self, idx: usize) -> bool {
        if idx >= self.sessions.len() || self.active == Some(idx) {
            return false;
        }
        // 覆盖确认期间切换会话：取消该确认对应的任务（按方案）。
        if let Some(prev_id) = self.active_session().map(|r| r.id) {
            if self.overwrite_pending.as_ref().is_some_and(|p| p.session_id() == prev_id) {
                self.cancel_overwrite_for_session(prev_id);
            }
        }
        self.active = Some(idx);
        self.mouse_anchor = None;
        self.mouse_drag_pos = None;
        self.last_drag_activity = None;
        self.url_press = None;
        self.last_prompt = None;
        self.dirty = false;
        self.search.close();
        self.deactivate_filter_input();
        let new_id = self.sessions[idx].id;
        if let Some(pane) = self.pane_for_session(new_id) {
            let ws_id = self.workspace_id_for_pane(pane);
            if let Some(ws_id) = ws_id {
                if let Some(ws) = self.workspaces.workspaces.get_mut(&ws_id) {
                    if let Some((tab_idx, _)) = ws.root_tab_for_pane(pane) {
                        ws.set_root_active_tab(tab_idx);
                    }
                    ws.focus = Some(FocusTarget::Pane(pane));
                    self.focused_pane = Some(pane);
                    if self.workspaces.active != ws_id {
                        self.workspaces.switch(ws_id);
                    }
                }
            }
        }
        let live = self.sessions[idx].is_connected();
        if !live {
            if self.focus == Focus::Sftp {
                self.focus = Focus::Terminal;
            }
            self.ensure_focus_visible();
            self.force_redraw = true;
            return false;
        }
        self.ensure_focus_visible();
        self.force_redraw = true;
        // 需要为新活动会话打开 SFTP：sftp_visible 且该会话尚无 runtime（已有则复用）。
        self.sftp_visible && !self.sftp_runtimes.contains_key(&new_id)
    }

    /// 按会话 id 切换活动会话（旧接口；内部同步 Tab/Pane 焦点）。
    pub fn activate_session_by_id(&mut self, id: SessionId) -> bool {
        let Some(idx) = self.record_index_by_id(id) else {
            return false;
        };
        self.activate_session_index(idx)
    }

    /// 请求关闭会话：Pending/Authenticating/Connected/Reconnecting 先弹确认；
    /// Disconnected/Failed 直接返回关闭动作。
    pub fn request_close_session(&mut self, id: SessionId) -> Vec<Action> {
        let Some(rec) = self.record_by_id(id) else {
            return Vec::new();
        };
        if rec.state.is_active_for_quit() {
            let label = rec.host_label.clone();
            self.modal = Some(Modal::Confirm(ConfirmModal {
                message: format!("确定要关闭会话 “{label}” 吗？"),
                action: ConfirmAction::CloseSession(id),
            }));
            self.force_redraw = true;
            Vec::new()
        } else {
            vec![Action::CloseSession { session: id }]
        }
    }

    /// 命令模式数字 1–9：切换当前工作区根 Tabbed 的第 N 个 Tab（兼容旧会话列表回退）。
    pub fn select_session_number(&mut self, number: usize) -> Vec<Action> {
        if number == 0 {
            return Vec::new();
        }
        let has_ws_tabs = !self.active_workspace().panes.is_empty();
        if has_ws_tabs {
            let root_is_tabbed = matches!(
                self.active_workspace().root.and_then(|r| self.active_workspace().container(r)),
                Some(Container::Tabbed { .. }) | Some(Container::Stacked { .. })
            );
            if !root_is_tabbed {
                self.set_status("当前工作区根不是 Tabbed，无法用 1-9 切换 Tab", StatusKind::Info);
                return Vec::new();
            }
            let tabs = self.tab_entries();
            if number > tabs.len() {
                self.set_status(format!("没有第 {number} 个会话/Tab"), StatusKind::Info);
                return Vec::new();
            }
            let tab_idx = number - 1;
            if self.active_workspace().root_active_tab() == Some(tab_idx) {
                return Vec::new();
            }
            let before = self.active;
            self.activate_tab_index(tab_idx);
            if self.active == before {
                return Vec::new();
            }
            let need_sftp = self.active_session().is_some_and(|r| r.is_connected())
                && self.sftp_visible
                && self.active_session().is_some_and(|r| !self.sftp_runtimes.contains_key(&r.id));
            return if need_sftp { vec![Action::ReloadSftpForActive] } else { Vec::new() };
        }
        if number > self.sessions.len() {
            self.set_status(format!("没有第 {number} 个会话"), StatusKind::Info);
            return Vec::new();
        }
        let idx = number - 1;
        if self.active == Some(idx) {
            return Vec::new();
        }
        let need_sftp = self.activate_session_index(idx);
        if need_sftp {
            vec![Action::ReloadSftpForActive]
        } else {
            Vec::new()
        }
    }

    /// 移除会话记录并清理其凭据请求、连接任务、SFTP 面板；必要时调整 active。
    pub fn remove_session_record(&mut self, id: SessionId) -> Option<SessionRecord> {
        let idx = self.record_index_by_id(id)?;
        let removed_pane = self.pane_for_session(id);
        let removed = self.sessions.remove(idx);
        if let Some(cancel) = &removed.connect_cancel {
            cancel.cancel();
        }
        if let Some(task) = &removed.cancel {
            task.abort();
        }
        let was_active = self.active == Some(idx);
        if let Some(active) = self.active {
            if self.sessions.is_empty() {
                self.active = None;
            } else if active > idx {
                self.active = Some(active - 1);
            } else if active == idx {
                self.active = Some(idx.min(self.sessions.len() - 1));
            }
        }
        if let Some(pane) = removed_pane {
            let mut next_session: Option<SessionId> = None;
            let mut next_pane: Option<PaneId> = None;
            if let Some(ws_id) = self.workspace_id_for_pane(pane) {
                if let Some(ws) = self.workspaces.workspaces.get_mut(&ws_id) {
                    ws.remove_pane(pane);
                    if self.workspaces.active == ws_id {
                        let next = ws.focused_pane();
                        next_pane = next;
                        next_session = next.and_then(|p| ws.panes.get(&p)).and_then(|p| p.session_id);
                    }
                }
            }
            if self.focused_pane == Some(pane) {
                let next = next_pane.or_else(|| self.workspaces.active_workspace().focused_pane());
                self.focused_pane = next;
                if was_active {
                    next_session = next
                        .and_then(|p| self.workspaces.active_workspace().panes.get(&p))
                        .and_then(|p| p.session_id);
                }
            }
            if was_active {
                self.active = next_session.and_then(|sid| self.record_index_by_id(sid));
            }
            if self.zoomed_pane == Some(pane) {
                self.zoomed_pane = None;
            }
        }
        self.drop_credential_requests_for(id);
        self.cancel_overwrite_for_session(id);
        self.clear_sftp_for_session(id);
        if was_active {
            self.sftp_visible = false;
            self.mouse_anchor = None;
            self.mouse_drag_pos = None;
            self.last_drag_activity = None;
            self.last_prompt = None;
            self.search.close();
            self.ensure_focus_visible();
        }
        self.force_redraw = true;
        Some(removed)
    }

    /// 丢弃某会话的所有待处理凭据请求（队列与当前模态框），并关闭其 oneshot。
    pub fn drop_credential_requests_for(&mut self, session_id: SessionId) {
        let mut kept = VecDeque::new();
        while let Some(req) = self.credential_queue.pop_front() {
            if req.session_id == session_id {
                req.answer(None);
            } else {
                kept.push_back(req);
            }
        }
        self.credential_queue = kept;
        let target_session = match self.modal.as_ref() {
            Some(Modal::Credentials(c)) => match &c.target {
                CredentialTarget::ProtocolAuth { request } => Some(request.session_id),
                CredentialTarget::ShellPrompt { .. } => None,
            },
            Some(Modal::TextInput(t)) => match &t.target {
                TextTarget::ManualPassword { target } => match target.as_ref() {
                    CredentialTarget::ProtocolAuth { request } => Some(request.session_id),
                    CredentialTarget::ShellPrompt { .. } => None,
                },
                _ => None,
            },
            Some(Modal::ProxyAuth(p)) => Some(p.request.session_id),
            _ => None,
        };
        if target_session == Some(session_id) {
            // 丢弃模态框（其内部的 CredentialRequest 被 drop，connect 任务收到取消）。
            self.modal = None;
        }
    }

    /// 同步移除某会话的 SFTP 运行时（关闭 active 任务、中止预扫描；不触碰 sftp_visible）。
    ///
    /// 主循环的异步关闭/断开路径应优先调用 [`Self::stop_sftp_runtime`] 以等待任务清理临时文件。
    pub fn clear_sftp_for_session(&mut self, session_id: SessionId) {
        if let Some(mut rt) = self.sftp_runtimes.remove(&session_id) {
            if let Some(active) = rt.active.take() {
                let _ = active.cancel_tx.send(true);
                active.join.abort();
                if let Some(TempLocation::Local(path)) = active.temp.take() {
                    let _ = std::fs::remove_file(path);
                }
            }
            if let Some(abort) = rt.scan_abort.take() {
                abort.abort();
            }
            if !rt.cwd.is_empty() {
                self.sftp_resume_cwd.entry(session_id).or_insert(rt.cwd);
            }
        }
        self.force_redraw = true;
    }

    /// 取消某会话的覆盖确认（切换会话/关闭会话触发）。
    pub fn cancel_overwrite_for_session(&mut self, session_id: SessionId) {
        if self.overwrite_pending.as_ref().is_some_and(|p| p.session_id() == session_id) {
            self.overwrite_pending = None;
            if let Some(rt) = self.sftp_runtimes.get_mut(&session_id) {
                if rt.pending_plan.take().is_some() {
                    rt.sync_busy();
                }
            }
            if matches!(&self.modal, Some(Modal::OverwriteConfirm(m)) if m.session == session_id) {
                self.modal = None;
            }
            self.set_status("已取消传输", StatusKind::Info);
            self.force_redraw = true;
        }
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
        // R8：保存时重新解析按键绑定与片段校验，非法条目忽略并回报中文错误。
        let (key_overrides, mut validation_errors) = keymap::parse_keybindings(&self.config.keybindings);
        if let Err(e) = crate::snippet::validate_snippets(&self.config.snippets) {
            validation_errors.push(format!("配置无效：{e}"));
        }
        self.config.save(path).map_err(|e| format!("保存配置失败: {e}"))?;
        self.key_overrides = key_overrides;
        if !validation_errors.is_empty() {
            let msg = validation_errors.join("；");
            self.set_status(msg.clone(), StatusKind::Error);
            return Err(msg);
        }
        Ok(())
    }

    /// 使用显式配置路径保存；没有配置路径（例如某些测试构造）时静默跳过。
    pub fn save_config_if_known(&mut self) -> Result<(), String> {
        if let Some(path) = self.config_path.clone() {
            self.save_config(&path)
        } else {
            Ok(())
        }
    }

    /// 某个主机当前是否已有已连接会话（返回会话 id）。
    pub fn session_of_host(&self, host_id: &str) -> Option<SessionId> {
        self.sessions.iter().find(|s| s.host_id == host_id && s.is_connected()).map(|s| s.id)
    }

    /// 正在连接 / 等待认证 / 重连中的会话数量（从记录派生）。
    pub fn connecting_count(&self) -> usize {
        self.sessions
            .iter()
            .filter(|r| {
                matches!(
                    r.state,
                    SessionState::Pending | SessionState::Authenticating | SessionState::Reconnecting
                )
            })
            .count()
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

    /// 命中测试：工作区栏 chip。
    pub fn hit_test_workspace_chip(&self, col: u16, row: u16) -> Option<u8> {
        let pos = Position::new(col, row);
        self.layout.workspace_chips.iter().find(|(r, _)| r.contains(pos)).map(|(_, id)| *id)
    }

    /// 命中测试：分割线拖动区。
    pub fn hit_test_split_handle(&self, col: u16, row: u16) -> Option<(ContainerId, Orient)> {
        let pos = Position::new(col, row);
        self.layout
            .split_handles
            .iter()
            .find(|(r, _, _)| r.contains(pos))
            .map(|(_, cid, orient)| (*cid, *orient))
    }

    /// 命中测试：终端区域内的可见 Pane。
    pub fn hit_test_pane(&self, col: u16, row: u16) -> Option<PaneId> {
        let pos = Position::new(col, row);
        self.layout.pane_rects.iter().find(|(_, r)| r.contains(pos)).map(|(p, _)| *p)
    }

    /// 命中测试：Stacked/嵌套 Tabbed 标题条中的子项。
    pub fn hit_test_stack_title_item(&self, col: u16, row: u16) -> Option<(ContainerId, usize)> {
        let pos = Position::new(col, row);
        self.layout
            .stack_title_items
            .iter()
            .find(|(rect, _, _)| rect.contains(pos))
            .map(|(_, cid, index)| (*cid, *index))
    }

    /// 命中测试：认证失败占位页的 `p` / `R` 动作行。
    pub fn hit_test_placeholder_action(&self, col: u16, row: u16) -> Option<PlaceholderActionHit> {
        let pos = Position::new(col, row);
        self.layout.placeholder_actions.iter().find(|hit| hit.rect.contains(pos)).copied()
    }

    /// 命中测试：鼠标位置落在哪个会话 chip 上（包含 chip 主体与关闭 ✕）。
    pub fn hit_test_session_chip(&self, col: u16, row: u16) -> Option<SessionChipHit> {
        let pos = Position::new(col, row);
        self.layout.session_chips.iter().find(|h| h.rect.contains(pos)).copied()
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
        self.deactivate_filter_input();
        self.menu_target_session = None;
        self.menu_target_pane = None;
        self.menu_target_workspace = None;
        self.menu = Some(OpenMenu { kind, selected: 0, anchor: None, session_target: None });
        self.layout.menu_popup = None;
        self.layout.menu_items.clear();
        self.force_redraw = true;
    }

    /// 在指定坐标打开右键上下文菜单。
    pub fn open_context_menu(&mut self, kind: MenuKind, col: u16, row: u16) {
        self.deactivate_filter_input();
        self.menu_target_session = None;
        self.menu_target_pane = None;
        self.menu_target_workspace = None;
        self.menu = Some(OpenMenu { kind, selected: 0, anchor: Some((col, row)), session_target: None });
        self.layout.menu_popup = None;
        self.layout.menu_items.clear();
        self.force_redraw = true;
    }

    /// 把右键菜单目标会话/Pane 设为焦点（仅用于窗格类菜单动作）。
    fn focus_menu_target_pane(&mut self) {
        if let Some(pane) = self.menu_target_pane {
            self.focus_pane(pane, true);
        } else if let Some(sid) = self.menu_target_session {
            if let Some(pane) = self.pane_for_session(sid) {
                self.focus_pane(pane, true);
            }
        }
    }

    /// 在终端 Pane（含恢复占位）上打开右键菜单。
    fn open_pane_context_menu(&mut self, pane: PaneId, session_id: Option<SessionId>, col: u16, row: u16) {
        self.deactivate_filter_input();
        self.focus_pane(pane, false);
        self.menu_target_session = session_id;
        self.menu_target_pane = Some(pane);
        self.menu_target_workspace = None;
        self.menu = Some(OpenMenu {
            kind: MenuKind::SessionContext,
            selected: 0,
            anchor: Some((col, row)),
            session_target: session_id,
        });
        self.layout.menu_popup = None;
        self.layout.menu_items.clear();
        self.force_redraw = true;
    }

    /// 在会话 chip 上打开会话右键上下文菜单。
    fn open_session_context_menu(&mut self, session_id: SessionId, col: u16, row: u16) {
        self.deactivate_filter_input();
        self.menu_target_session = Some(session_id);
        self.menu_target_pane = None;
        self.menu_target_workspace = None;
        self.menu = Some(OpenMenu {
            kind: MenuKind::SessionContext,
            selected: 0,
            anchor: Some((col, row)),
            session_target: Some(session_id),
        });
        self.layout.menu_popup = None;
        self.layout.menu_items.clear();
        self.force_redraw = true;
    }

    /// 在工作区 chip 上打开工作区右键菜单（重命名 / 关闭）。
    fn open_workspace_context_menu(&mut self, workspace: u8, col: u16, row: u16) {
        self.deactivate_filter_input();
        self.menu_target_session = None;
        self.menu_target_pane = None;
        self.menu_target_workspace = Some(workspace);
        self.menu = Some(OpenMenu {
            kind: MenuKind::WorkspaceContext,
            selected: 0,
            anchor: Some((col, row)),
            session_target: None,
        });
        self.layout.menu_popup = None;
        self.layout.menu_items.clear();
        self.force_redraw = true;
    }

    /// 关闭当前菜单并清空菜单命中区域。
    pub fn close_menu(&mut self) {
        self.menu_target_session = None;
        self.menu_target_pane = None;
        self.menu_target_workspace = None;
        self.menu = None;
        self.layout.menu_popup = None;
        self.layout.menu_items.clear();
        self.force_redraw = true;
    }

    /// 某会话的 SFTP 运行时。
    pub fn sftp_runtime(&self, session_id: SessionId) -> Option<&SftpRuntime> {
        self.sftp_runtimes.get(&session_id)
    }

    /// 某会话的 SFTP 运行时（可变）。
    pub fn sftp_runtime_mut(&mut self, session_id: SessionId) -> Option<&mut SftpRuntime> {
        self.sftp_runtimes.get_mut(&session_id)
    }

    /// 当前活动会话的 SFTP 运行时。
    ///
    /// 无活动会话记录时（部分单元/界面测试直接注入单个 runtime）返回唯一存在的 runtime。
    pub fn active_sftp(&self) -> Option<&SftpRuntime> {
        if let Some(id) = self.active_session().map(|r| r.id) {
            return self.sftp_runtimes.get(&id);
        }
        if self.sessions.is_empty() && self.sftp_runtimes.len() == 1 {
            return self.sftp_runtimes.values().next();
        }
        None
    }

    /// 当前活动会话的 SFTP 运行时（可变）。
    pub fn active_sftp_mut(&mut self) -> Option<&mut SftpRuntime> {
        if let Some(id) = self.active_session().map(|r| r.id) {
            return self.sftp_runtimes.get_mut(&id);
        }
        if self.sessions.is_empty() && self.sftp_runtimes.len() == 1 {
            return self.sftp_runtimes.values_mut().next();
        }
        None
    }

    /// 当前活动会话是否允许使用 SFTP（无活动记录时保持既有测试/空状态行为）。
    pub fn active_sftp_allowed(&self) -> bool {
        if self.sessions.is_empty() {
            true
        } else {
            self.active_session().is_some_and(|r| r.is_connected())
        }
    }

    /// 当前可见的面板顺序：终端 → 侧栏（可见时）→ SFTP（可见时）。
    ///
    /// 隐藏的面板（`sidebar_visible == false` / `sftp_visible == false` 或活动会话非 Live）不会进入循环。
    pub fn visible_panels(&self) -> Vec<Focus> {
        let mut panels = vec![Focus::Terminal];
        if self.sidebar_visible {
            panels.push(Focus::Sidebar);
        }
        if self.sftp_visible && self.active_sftp_allowed() && self.active_sftp().is_some() {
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
            self.deactivate_filter_input();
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
            Focus::Sftp => !self.sftp_visible || !self.active_sftp_allowed() || self.active_sftp().is_none(),
        };
        if hidden {
            self.focus = Focus::Terminal;
            self.deactivate_filter_input();
            self.force_redraw = true;
        }
    }

    // ---- 退出确认 / 列表过滤 -------------------------------------------

    /// 当前活动会话数量（Pending / Authenticating / Connected / Reconnecting；
    /// Disconnected / Failed 不计入退出确认）。
    pub fn active_session_count(&self) -> usize {
        self.sessions.iter().filter(|s| s.state.is_active_for_quit()).count()
    }

    /// 请求退出：有活动/连接中/待认证会话时弹出确认框，否则立即退出。
    pub fn request_quit(&mut self) {
        let n = self.active_session_count();
        if n == 0 {
            self.quit = true;
            return;
        }
        self.modal = Some(Modal::Confirm(ConfirmModal {
            message: format!("当前有 {n} 个活动会话，确定退出？"),
            action: ConfirmAction::Quit,
        }));
        self.force_redraw = true;
    }

    /// 目前处于过滤输入状态的焦点面板。
    pub fn active_filter_panel(&self) -> Option<Focus> {
        match self.focus {
            Focus::Sidebar if self.sidebar_filter.active => Some(Focus::Sidebar),
            Focus::Sftp if self.active_sftp().is_some_and(|rt| rt.filter.active) => Some(Focus::Sftp),
            _ => None,
        }
    }

    /// 结束过滤输入状态（保留过滤词与过滤结果）。
    pub fn deactivate_filter_input(&mut self) {
        let sftp_active = self.active_sftp().is_some_and(|rt| rt.filter.active);
        if self.sidebar_filter.active || sftp_active {
            self.sidebar_filter.active = false;
            if let Some(rt) = self.active_sftp_mut() {
                rt.filter.active = false;
            }
            self.force_redraw = true;
        }
    }

    /// 计算侧栏当前可见主机下标（保存原始 `hosts` 下标）。
    ///
    /// 过滤语法见 [`host_matches_filter`]；收藏主机置顶，组内按 `general.host_sort`
    /// 排序（`manual` 保持原始顺序、`name` 不区分大小写升序、`recent` 按最近连接时间降序；
    /// 排序稳定，相同键保持原始顺序）。
    pub fn filtered_host_indices(&self) -> Vec<usize> {
        let mut visible: Vec<usize> = self
            .hosts
            .iter()
            .enumerate()
            .filter(|(_, h)| {
                let eff_user = self.effective_username(h);
                host_matches_filter(&self.sidebar_filter.query, h, &eff_user)
            })
            .map(|(i, _)| i)
            .collect();
        let sort_mode = self.config.general.host_sort.trim();
        match sort_mode {
            "name" => visible.sort_by(|&a, &b| {
                let ha = &self.hosts[a];
                let hb = &self.hosts[b];
                hb.favorite
                    .cmp(&ha.favorite)
                    .then_with(|| ha.display_name().to_lowercase().cmp(&hb.display_name().to_lowercase()))
            }),
            "recent" => visible.sort_by(|&a, &b| {
                let ha = &self.hosts[a];
                let hb = &self.hosts[b];
                hb.favorite.cmp(&ha.favorite).then_with(|| hb.last_connected_at.cmp(&ha.last_connected_at))
            }),
            // manual（以及未知值回退）：仅收藏置顶，其余保持原始顺序。
            _ => visible.sort_by(|&a, &b| self.hosts[b].favorite.cmp(&self.hosts[a].favorite)),
        }
        visible
    }

    /// 主机有效颜色值（主机色 > 显式 none > 组色 > 无）。
    pub fn effective_color_for_host(&self, host: &HostConfig) -> Option<String> {
        crate::config::effective_host_color(host, &self.config.groups)
    }

    /// 组颜色值。
    pub fn effective_group_color(&self, group: &str) -> Option<String> {
        crate::config::group_color(&self.config.groups, group)
    }

    /// 组列表（组配置 + 主机 group 推导，按组名不区分大小写排序）。
    pub fn group_rows(&self) -> Vec<GroupRow> {
        let mut names: BTreeMap<String, (String, Option<String>)> = BTreeMap::new();
        for (name, cfg) in &self.config.groups {
            let key = crate::config::group_name_key(name);
            if key.is_empty() {
                continue;
            }
            names.entry(key).or_insert_with(|| (name.trim().to_string(), cfg.color.clone()));
        }
        for h in &self.hosts {
            let raw = h.group.trim();
            if raw.is_empty() {
                continue;
            }
            let key = crate::config::group_name_key(raw);
            names.entry(key).or_insert_with(|| (raw.to_string(), None));
        }
        names
            .into_iter()
            .map(|(key, (name, color))| {
                let host_count =
                    self.hosts.iter().filter(|h| crate::config::group_name_key(&h.group) == key).count();
                GroupRow { name, color, host_count }
            })
            .collect()
    }

    /// 打开分组管理（可从主机编辑器分组选择器返回）。
    pub fn open_group_manager(&mut self, return_host_editor: Option<HostEditorModal>) {
        self.modal = Some(Modal::GroupManager(GroupManagerModal {
            selected: 0,
            error: None,
            return_host_editor: return_host_editor.map(Box::new),
        }));
        self.force_redraw = true;
    }

    /// 关闭分组管理：若从主机编辑器进入则恢复主机编辑器。
    pub fn close_group_manager(&mut self, mut m: GroupManagerModal) {
        if let Some(editor) = m.return_host_editor.take() {
            self.modal = Some(Modal::HostEditor(*editor));
        } else {
            self.modal = None;
        }
        self.force_redraw = true;
    }

    /// 打开新建/重命名组弹窗。
    pub fn open_group_name_editor(
        &mut self,
        original: Option<String>,
        return_host_editor: Option<HostEditorModal>,
    ) {
        let (input, color) = match original.as_deref() {
            Some(name) => (
                name.to_string(),
                self.config
                    .groups
                    .get(name)
                    .and_then(|g| g.color.clone())
                    .or_else(|| self.effective_group_color(name)),
            ),
            None => (String::new(), None),
        };
        self.modal = Some(Modal::GroupNameEditor(GroupNameEditorModal {
            original,
            input,
            color,
            field: 0,
            error: None,
            return_host_editor: return_host_editor.map(Box::new),
        }));
        self.force_redraw = true;
    }

    fn group_name_taken(&self, name: &str, except: Option<&str>) -> bool {
        let key = crate::config::group_name_key(name);
        if key.is_empty() {
            return false;
        }
        let except_key = except.map(crate::config::group_name_key);
        let active = |k: &str| except_key.as_deref() != Some(k);
        self.config
            .groups
            .keys()
            .any(|k| active(&crate::config::group_name_key(k)) && crate::config::group_name_key(k) == key)
            || self.hosts.iter().any(|h| {
                active(&crate::config::group_name_key(&h.group))
                    && crate::config::group_name_key(&h.group) == key
            })
    }

    /// 保存分组新建/重命名并更新主机归属与颜色键（原子保存 config.toml）。
    pub fn save_group_name_editor(&mut self, mut ed: GroupNameEditorModal) -> Result<String, String> {
        let name = crate::config::normalize_group_name(&ed.input);
        if name.is_empty() {
            let msg = "组名不能为空".to_string();
            ed.error = Some(msg.clone());
            self.modal = Some(Modal::GroupNameEditor(ed));
            return Err(msg);
        }
        if self.group_name_taken(&name, ed.original.as_deref()) {
            let msg = format!("分组 “{name}” 已存在（组名不区分大小写）");
            ed.error = Some(msg.clone());
            self.modal = Some(Modal::GroupNameEditor(ed));
            return Err(msg);
        }
        let color = match ed.color.as_deref() {
            Some(raw) => Some(crate::config::normalize_color(raw, false)?),
            None => None,
        };
        if let Some(old) = ed.original.clone() {
            if let Some(key) = crate::config::find_group_key(&self.config.groups, &old) {
                self.config.groups.remove(&key);
            }
            let old_key = crate::config::group_name_key(&old);
            for h in &mut self.hosts {
                if crate::config::group_name_key(&h.group) == old_key {
                    h.group = name.clone();
                }
            }
        }
        self.config.groups.insert(name.clone(), crate::config::GroupConfig { color });
        self.config.hosts = self.hosts.clone();
        if let Err(e) = self.save_config_file_only() {
            ed.error = Some(e.clone());
            self.modal = Some(Modal::GroupNameEditor(ed));
            return Err(e);
        }
        if let Some(editor) = ed.return_host_editor.take() {
            let mut editor = *editor;
            editor.draft.group = name.clone();
            editor.error = None;
            self.modal = Some(Modal::HostEditor(editor));
        } else {
            let selected =
                self.group_rows().iter().position(|g| g.name.eq_ignore_ascii_case(&name)).unwrap_or(0);
            self.modal = Some(Modal::GroupManager(GroupManagerModal {
                selected,
                error: None,
                return_host_editor: None,
            }));
        }
        self.set_status("分组已保存", StatusKind::Success);
        self.force_redraw = true;
        Ok(name)
    }

    /// 删除分组：受影响主机置未分组并移除颜色（不删除主机）。
    pub fn delete_group(&mut self, name: &str) -> Result<(), String> {
        let key = crate::config::group_name_key(name);
        if let Some(existing) = crate::config::find_group_key(&self.config.groups, name) {
            self.config.groups.remove(&existing);
        }
        for h in &mut self.hosts {
            if crate::config::group_name_key(&h.group) == key {
                h.group.clear();
            }
        }
        self.config.hosts = self.hosts.clone();
        self.save_config_file_only()?;
        self.open_group_manager(None);
        self.set_status("分组已删除，相关主机已置为未分组", StatusKind::Success);
        Ok(())
    }

    /// 设置/清除组颜色并原子保存。
    pub fn set_group_color(&mut self, name: &str, color: Option<String>) -> Result<(), String> {
        let clean = match color {
            Some(c) => Some(crate::config::normalize_color(&c, false)?),
            None => None,
        };
        let key = crate::config::find_group_key(&self.config.groups, name)
            .unwrap_or_else(|| name.trim().to_string());
        if key.is_empty() {
            return Err("组名不能为空".to_string());
        }
        self.config.groups.insert(key, crate::config::GroupConfig { color: clean });
        self.config.hosts = self.hosts.clone();
        self.save_config_file_only()?;
        self.force_redraw = true;
        Ok(())
    }

    /// 多选分配主机到组：勾选移到该组，取消勾选且原属该组则置未分组；保存 config。
    pub fn assign_hosts_to_group(&mut self, group: &str, checked_ids: &[String]) -> Result<(), String> {
        let canonical = crate::config::find_group_key(&self.config.groups, group)
            .unwrap_or_else(|| crate::config::normalize_group_name(group));
        if canonical.is_empty() {
            return Err("组名不能为空".to_string());
        }
        self.config.groups.entry(canonical.clone()).or_default();
        let group_key = crate::config::group_name_key(&canonical);
        for h in &mut self.hosts {
            if checked_ids.iter().any(|id| id == &h.id) {
                h.group = canonical.clone();
            } else if crate::config::group_name_key(&h.group) == group_key {
                h.group.clear();
            }
        }
        self.config.hosts = self.hosts.clone();
        self.save_config_file_only()?;
        self.rebuild_visible_hosts();
        self.set_status("主机分组已更新", StatusKind::Success);
        Ok(())
    }

    /// 打开主机编辑器分组选择器。
    pub fn open_group_chooser(&mut self, mut editor: HostEditorModal) {
        editor.editing = false;
        let mut items =
            vec![GroupChooserItem { label: "不分组".to_string(), color: None, choice: GroupChoice::None }];
        let mut selected = 0;
        for g in self.group_rows() {
            if g.name.eq_ignore_ascii_case(editor.draft.group.trim()) {
                selected = items.len();
            }
            let label = if g.host_count > 0 {
                format!("{}（{} 台主机）", g.name, g.host_count)
            } else {
                format!("{}（空组）", g.name)
            };
            items.push(GroupChooserItem { label, color: g.color, choice: GroupChoice::Existing(g.name) });
        }
        items.push(GroupChooserItem {
            label: "新建分组…".to_string(),
            color: None,
            choice: GroupChoice::New,
        });
        items.push(GroupChooserItem {
            label: "管理分组…".to_string(),
            color: None,
            choice: GroupChoice::Manage,
        });
        self.modal =
            Some(Modal::GroupChooser(GroupChooserModal { host_editor: Box::new(editor), items, selected }));
        self.force_redraw = true;
    }

    /// 激活分组选择器项。
    pub fn activate_group_chooser_item(&mut self, chooser: GroupChooserModal, idx: usize) {
        let Some(item) = chooser.items.get(idx).cloned() else {
            self.modal = Some(Modal::GroupChooser(chooser));
            return;
        };
        let mut editor = *chooser.host_editor;
        match item.choice {
            GroupChoice::None => {
                editor.draft.group.clear();
                editor.error = None;
                self.modal = Some(Modal::HostEditor(editor));
            }
            GroupChoice::Existing(name) => {
                editor.draft.group = name;
                editor.error = None;
                self.modal = Some(Modal::HostEditor(editor));
            }
            GroupChoice::New => {
                self.open_group_name_editor(None, Some(editor));
                return;
            }
            GroupChoice::Manage => {
                self.open_group_manager(Some(editor));
                return;
            }
        }
        self.force_redraw = true;
    }

    /// 构造颜色选择器项。
    pub fn color_picker_items(
        &self,
        target: &ColorPickerTarget,
        current: Option<&str>,
    ) -> Vec<ColorPickerItem> {
        let mut items = Vec::new();
        if matches!(target, ColorPickerTarget::Host(_)) {
            items.push(ColorPickerItem {
                label: "跟随分组颜色".to_string(),
                swatch: None,
                value: ColorPickerValue::Follow,
            });
            items.push(ColorPickerItem {
                label: "无颜色".to_string(),
                swatch: None,
                value: ColorPickerValue::None,
            });
        } else {
            items.push(ColorPickerItem {
                label: "无颜色".to_string(),
                swatch: None,
                value: ColorPickerValue::None,
            });
        }
        let names = [
            ("红色", "red"),
            ("橙色", "orange"),
            ("黄色", "yellow"),
            ("绿色", "green"),
            ("青色", "cyan"),
            ("蓝色", "blue"),
            ("紫色", "purple"),
            ("品红", "magenta"),
            ("粉色", "pink"),
            ("灰色", "gray"),
        ];
        for (zh, value) in names {
            items.push(ColorPickerItem {
                label: format!("{zh} {value}"),
                swatch: Some(value.to_string()),
                value: ColorPickerValue::Color(value.to_string()),
            });
        }
        items.push(ColorPickerItem {
            label: "自定义颜色 #RRGGBB…".to_string(),
            swatch: None,
            value: ColorPickerValue::Custom,
        });
        let _ = current;
        items
    }

    /// 打开主机颜色选择器（从主机编辑器“颜色”字段）。
    pub fn open_host_color_picker(&mut self, editor: HostEditorModal) {
        let current = editor.draft.color.clone();
        let target = ColorPickerTarget::Host(Box::new(editor));
        let items = self.color_picker_items(&target, current.as_deref());
        let mut custom_input = String::new();
        let selected = match current.as_deref() {
            None => 0,
            Some("none") => 1,
            Some(c) => items
                .iter()
                .position(|i| matches!(&i.value, ColorPickerValue::Color(v) if v.eq_ignore_ascii_case(c)))
                .unwrap_or_else(|| {
                    custom_input = c.to_string();
                    items.len().saturating_sub(1)
                }),
        };
        self.modal = Some(Modal::ColorPicker(ColorPickerModal {
            target,
            items,
            selected,
            custom_active: false,
            custom_input,
            error: None,
        }));
        self.force_redraw = true;
    }

    /// 打开新建/重命名组弹窗的颜色选择器（无“跟随分组”，首项为无颜色）。
    pub fn open_group_name_color_picker(&mut self, editor: GroupNameEditorModal) {
        let current = editor.color.clone();
        let target = ColorPickerTarget::GroupDraft(Box::new(editor));
        let items = self.color_picker_items(&target, current.as_deref());
        let mut custom_input = String::new();
        let selected = match current.as_deref() {
            None => 0,
            Some(c) => items
                .iter()
                .position(|i| matches!(&i.value, ColorPickerValue::Color(v) if v.eq_ignore_ascii_case(c)))
                .unwrap_or_else(|| {
                    custom_input = c.to_string();
                    items.len().saturating_sub(1)
                }),
        };
        self.modal = Some(Modal::ColorPicker(ColorPickerModal {
            target,
            items,
            selected,
            custom_active: false,
            custom_input,
            error: None,
        }));
        self.force_redraw = true;
    }

    /// 打开组颜色选择器。
    pub fn open_group_color_picker(&mut self, group: &str) {
        let current = self.effective_group_color(group);
        let target = ColorPickerTarget::Group(group.to_string());
        let items = self.color_picker_items(&target, current.as_deref());
        let mut custom_input = String::new();
        let selected = match current.as_deref() {
            None => 0,
            Some(c) => items
                .iter()
                .position(|i| matches!(&i.value, ColorPickerValue::Color(v) if v.eq_ignore_ascii_case(c)))
                .unwrap_or_else(|| {
                    custom_input = c.to_string();
                    items.len().saturating_sub(1)
                }),
        };
        self.modal = Some(Modal::ColorPicker(ColorPickerModal {
            target,
            items,
            selected,
            custom_active: false,
            custom_input,
            error: None,
        }));
        self.force_redraw = true;
    }

    /// 应用颜色选择器的具体值（调色板/无颜色/跟随）。
    pub fn apply_color_picker_choice(
        &mut self,
        picker: ColorPickerModal,
        value: ColorPickerValue,
    ) -> Result<(), String> {
        match value {
            ColorPickerValue::Custom => {
                let mut p = picker;
                p.custom_active = true;
                p.error = None;
                self.modal = Some(Modal::ColorPicker(p));
                return Ok(());
            }
            ColorPickerValue::Follow => {
                if let ColorPickerTarget::Host(mut editor) = picker.target {
                    editor.draft.color = None;
                    editor.error = None;
                    self.modal = Some(Modal::HostEditor(*editor));
                }
            }
            ColorPickerValue::None => match picker.target {
                ColorPickerTarget::Host(mut editor) => {
                    editor.draft.color = Some("none".to_string());
                    editor.error = None;
                    self.modal = Some(Modal::HostEditor(*editor));
                }
                ColorPickerTarget::Group(name) => {
                    self.set_group_color(&name, None)?;
                    let selected = self
                        .group_rows()
                        .iter()
                        .position(|g| g.name.eq_ignore_ascii_case(&name))
                        .unwrap_or(0);
                    self.modal = Some(Modal::GroupManager(GroupManagerModal {
                        selected,
                        error: None,
                        return_host_editor: None,
                    }));
                }
                ColorPickerTarget::GroupDraft(mut editor) => {
                    editor.color = None;
                    editor.error = None;
                    self.modal = Some(Modal::GroupNameEditor(*editor));
                }
            },
            ColorPickerValue::Color(value) => {
                let clean = crate::config::normalize_color(&value, false)?;
                match picker.target {
                    ColorPickerTarget::Host(mut editor) => {
                        editor.draft.color = Some(clean);
                        editor.error = None;
                        self.modal = Some(Modal::HostEditor(*editor));
                    }
                    ColorPickerTarget::Group(name) => {
                        self.set_group_color(&name, Some(clean))?;
                        let selected = self
                            .group_rows()
                            .iter()
                            .position(|g| g.name.eq_ignore_ascii_case(&name))
                            .unwrap_or(0);
                        self.modal = Some(Modal::GroupManager(GroupManagerModal {
                            selected,
                            error: None,
                            return_host_editor: None,
                        }));
                    }
                    ColorPickerTarget::GroupDraft(mut editor) => {
                        editor.color = Some(clean);
                        editor.error = None;
                        self.modal = Some(Modal::GroupNameEditor(*editor));
                    }
                }
            }
        }
        self.force_redraw = true;
        Ok(())
    }

    /// 取消颜色选择器（不修改草稿/配置）。
    pub fn cancel_color_picker(&mut self, picker: ColorPickerModal) {
        match picker.target {
            ColorPickerTarget::Host(editor) => self.modal = Some(Modal::HostEditor(*editor)),
            ColorPickerTarget::Group(name) => {
                let selected =
                    self.group_rows().iter().position(|g| g.name.eq_ignore_ascii_case(&name)).unwrap_or(0);
                self.modal = Some(Modal::GroupManager(GroupManagerModal {
                    selected,
                    error: None,
                    return_host_editor: None,
                }));
            }
            ColorPickerTarget::GroupDraft(editor) => {
                self.modal = Some(Modal::GroupNameEditor(*editor));
            }
        }
        self.force_redraw = true;
    }

    /// 取消分组名称编辑，返回来源弹窗。
    pub fn cancel_group_name_editor(&mut self, ed: GroupNameEditorModal) {
        if let Some(editor) = ed.return_host_editor {
            self.modal = Some(Modal::HostEditor(*editor));
        } else {
            let selected = ed
                .original
                .as_deref()
                .and_then(|name| self.group_rows().iter().position(|g| g.name.eq_ignore_ascii_case(name)))
                .unwrap_or(0);
            self.modal = Some(Modal::GroupManager(GroupManagerModal {
                selected,
                error: None,
                return_host_editor: None,
            }));
        }
        self.force_redraw = true;
    }

    /// 激活颜色选择器一行：调色板/无颜色立即应用，自定义项激活输入框。
    pub fn activate_color_picker_item(&mut self, picker: ColorPickerModal, idx: usize) {
        let Some(item) = picker.items.get(idx).cloned() else {
            self.modal = Some(Modal::ColorPicker(picker));
            return;
        };
        match item.value {
            ColorPickerValue::Custom => {
                let mut p = picker;
                p.selected = idx;
                p.custom_active = true;
                p.error = None;
                self.modal = Some(Modal::ColorPicker(p));
            }
            value => {
                let _ = self.apply_color_picker_choice(picker, value);
            }
        }
        self.force_redraw = true;
    }

    /// 提交颜色选择器自定义输入。
    pub fn submit_color_picker_custom(&mut self, mut picker: ColorPickerModal) -> Result<(), String> {
        let allow_none = matches!(picker.target, ColorPickerTarget::Host(_));
        match crate::config::normalize_color(&picker.custom_input, allow_none) {
            Ok(clean) => {
                let value = if allow_none && clean.eq_ignore_ascii_case("none") {
                    ColorPickerValue::None
                } else {
                    ColorPickerValue::Color(clean)
                };
                self.apply_color_picker_choice(picker, value)
            }
            Err(e) => {
                picker.error = Some(e.clone());
                self.modal = Some(Modal::ColorPicker(picker));
                Err(e)
            }
        }
    }

    /// 只写 config.toml 的统一原子入口（不动 vault/forwards）。
    fn save_config_file_only(&mut self) -> Result<(), String> {
        if let Some(path) = self.config_path.clone() {
            self.config.save(&path).map_err(|e| format!("保存配置失败: {e}"))?;
        }
        Ok(())
    }

    /// 打开设置面板。
    pub fn open_settings_modal(&mut self) {
        self.open_settings_modal_at(0, 0);
    }

    pub fn open_settings_modal_at(&mut self, category: usize, selected: usize) {
        self.modal = Some(Modal::Settings(SettingsModal {
            category: category.min(SETTING_CATEGORIES.len() - 1),
            selected,
            editing: false,
            input: String::new(),
            error: None,
        }));
        self.force_redraw = true;
    }

    /// 设置项的原始字符串值（供编辑/选择循环）。
    pub fn setting_raw_value(&self, key: &str) -> String {
        let g = &self.config.general;
        match key {
            "theme" => g.theme.clone(),
            "key_bar" => g.key_bar.to_string(),
            "workspace_bar" => g.workspace_bar.to_string(),
            "session_bar" => g.session_bar.to_string(),
            "sidebar_group_mode" => g.sidebar_group_mode.clone(),
            "sidebar_visible" => self.sidebar_visible.to_string(),
            "sidebar_width" => g.sidebar_width.to_string(),
            "sftp_visible" => self.sftp_visible.to_string(),
            "term" => g.term.clone(),
            "color_mode" => g.color_mode.clone(),
            "wheel_scroll_lines" => self.wheel_scroll_lines.to_string(),
            "bell_enabled" => self.bell_enabled.to_string(),
            "persist_scrollback_lines" => g.persist_scrollback_lines.to_string(),
            "restore_workspace" => g.restore_workspace.clone(),
            "restore_auto_connect" => g.restore_auto_connect.to_string(),
            "window_mod_key" => g.window_mod_key.clone(),
            "window_mod_in_terminal" => g.window_mod_in_terminal.to_string(),
            "auto_reconnect" => g.auto_reconnect.to_string(),
            "auto_reconnect_max_attempts" => g.auto_reconnect_max_attempts.to_string(),
            "keepalive_interval_secs" => g.keepalive_interval_secs.to_string(),
            "keepalive_max_misses" => g.keepalive_max_misses.to_string(),
            "connect_timeout_secs" => g.connect_timeout_secs.to_string(),
            "host_sort" => g.host_sort.clone(),
            "download_dir" => g.download_dir.clone(),
            "show_hidden_files" => g.show_hidden_files.to_string(),
            "modal_click_outside_closes" => g.modal_click_outside_closes.to_string(),
            _ => String::new(),
        }
    }

    /// 设置项展示值。
    pub fn setting_display_value(&self, def: &SettingDef) -> String {
        let raw = self.setting_raw_value(def.key);
        match def.kind {
            SettingKind::Bool => {
                if raw == "true" {
                    "是".to_string()
                } else {
                    "否".to_string()
                }
            }
            _ => raw,
        }
    }

    fn apply_setting_to_config(&mut self, key: &str, raw: &str) -> Result<(), String> {
        let value = raw.trim();
        match key {
            "theme" => self.config.general.theme = crate::config::validate_theme(value)?,
            "key_bar" => self.config.general.key_bar = parse_bool_setting(value, "key_bar")?,
            "workspace_bar" => {
                self.config.general.workspace_bar = parse_bool_setting(value, "workspace_bar")?
            }
            "session_bar" => self.config.general.session_bar = parse_bool_setting(value, "session_bar")?,
            "sidebar_group_mode" => {
                self.config.general.sidebar_group_mode = crate::config::validate_sidebar_group_mode(value)?
            }
            "sidebar_visible" => {
                let v = parse_bool_setting(value, "sidebar_visible")?;
                self.config.general.sidebar_visible = v;
                self.sidebar_visible = v;
            }
            "sidebar_width" => {
                let v: u16 = value.parse().map_err(|_| "sidebar_width 必须是 1..=200 的整数".to_string())?;
                if !(1..=200).contains(&v) {
                    return Err("sidebar_width 必须是 1..=200 的整数".to_string());
                }
                self.config.general.sidebar_width = v;
            }
            "sftp_visible" => {
                let v = parse_bool_setting(value, "sftp_visible")?;
                self.config.general.sftp_visible = v;
                self.sftp_visible = v;
            }
            "term" => {
                if value.is_empty() {
                    return Err("term 不能为空".to_string());
                }
                self.config.general.term = value.to_string();
            }
            "color_mode" => self.config.general.color_mode = crate::config::validate_color_mode(value)?,
            "wheel_scroll_lines" => {
                let v: usize =
                    value.parse().map_err(|_| "wheel_scroll_lines 必须在 1..=50 之间".to_string())?;
                if !(1..=50).contains(&v) {
                    return Err("wheel_scroll_lines 必须在 1..=50 之间".to_string());
                }
                self.config.general.wheel_scroll_lines = v;
                self.wheel_scroll_lines = v;
            }
            "bell_enabled" => {
                let v = parse_bool_setting(value, "bell_enabled")?;
                self.config.general.bell_enabled = v;
                self.bell_enabled = v;
            }
            "persist_scrollback_lines" => {
                self.config.general.persist_scrollback_lines = value
                    .parse::<usize>()
                    .map_err(|_| "persist_scrollback_lines 必须是非负整数".to_string())?;
            }
            "restore_workspace" => {
                self.config.general.restore_workspace = crate::config::validate_restore_workspace(value)?
            }
            "restore_auto_connect" => {
                self.config.general.restore_auto_connect = parse_bool_setting(value, "restore_auto_connect")?
            }
            "window_mod_key" => {
                self.config.general.window_mod_key = crate::config::validate_window_mod_key(value)?;
                let key_value = self.config.general.window_mod_key.clone();
                let super_confirmed =
                    keymap::detect_super_keyboard_support_for(self.keyboard_protocol_enabled);
                self.super_keyboard_confirmed = super_confirmed;
                self.effective_window_mod = keymap::effective_window_mod(&key_value, super_confirmed);
            }
            "window_mod_in_terminal" => {
                self.config.general.window_mod_in_terminal =
                    parse_bool_setting(value, "window_mod_in_terminal")?
            }
            "auto_reconnect" => {
                self.config.general.auto_reconnect = parse_bool_setting(value, "auto_reconnect")?
            }
            "auto_reconnect_max_attempts" => {
                self.config.general.auto_reconnect_max_attempts =
                    value.parse().map_err(|_| "auto_reconnect_max_attempts 必须是非负整数".to_string())?;
            }
            "keepalive_interval_secs" => {
                self.config.general.keepalive_interval_secs =
                    value.parse().map_err(|_| "keepalive_interval_secs 必须是非负整数".to_string())?;
            }
            "keepalive_max_misses" => {
                let v: usize = value.parse().map_err(|_| "keepalive_max_misses 必须 ≥ 1".to_string())?;
                if v < 1 {
                    return Err("keepalive_max_misses 必须 ≥ 1".to_string());
                }
                self.config.general.keepalive_max_misses = v;
            }
            "connect_timeout_secs" => {
                let v: u64 = value.parse().map_err(|_| "connect_timeout_secs 必须 ≥ 1".to_string())?;
                if v < 1 {
                    return Err("connect_timeout_secs 必须 ≥ 1".to_string());
                }
                self.config.general.connect_timeout_secs = v;
            }
            "host_sort" => {
                validate_host_sort(value)?;
                self.config.general.host_sort = value.to_string();
                self.rebuild_visible_hosts();
            }
            "download_dir" => self.config.general.download_dir = value.to_string(),
            "show_hidden_files" => {
                let v = parse_bool_setting(value, "show_hidden_files")?;
                self.config.general.show_hidden_files = v;
                for rt in self.sftp_runtimes.values_mut() {
                    rt.show_hidden = v;
                }
            }
            "modal_click_outside_closes" => {
                self.config.general.modal_click_outside_closes =
                    parse_bool_setting(value, "modal_click_outside_closes")?
            }
            _ => return Err(format!("未知设置项：{key}")),
        }
        Ok(())
    }

    /// 应用设置项（即时生效并写回 config.toml；不触碰 vault/forwards）。
    pub fn apply_setting_value(&mut self, key: &str, raw: &str) -> Result<(), String> {
        self.apply_setting_to_config(key, raw)?;
        self.save_config_file_only()?;
        self.force_redraw = true;
        Ok(())
    }

    /// 设置面板：Enter 对 bool/choice 立即切换，文本/整数进入编辑。
    pub fn activate_setting_item(&mut self, mut m: SettingsModal) -> SettingsModal {
        let defs = setting_defs(m.category);
        let Some(def) = defs.get(m.selected).copied() else {
            return m;
        };
        if m.editing {
            let raw = m.input.clone();
            match self.apply_setting_value(def.key, &raw) {
                Ok(()) => {
                    m.editing = false;
                    m.input.clear();
                    m.error = None;
                }
                Err(e) => m.error = Some(e),
            }
            return m;
        }
        match def.kind {
            SettingKind::Bool => {
                let cur = self.setting_raw_value(def.key) == "true";
                if let Err(e) = self.apply_setting_value(def.key, if cur { "false" } else { "true" }) {
                    m.error = Some(e);
                }
            }
            SettingKind::Choice(options) => {
                let cur = self.setting_raw_value(def.key);
                let pos = options.iter().position(|o| *o == cur).unwrap_or(0);
                let next = options[(pos + 1) % options.len()];
                if let Err(e) = self.apply_setting_value(def.key, next) {
                    m.error = Some(e);
                }
            }
            SettingKind::Text | SettingKind::Integer => {
                m.editing = true;
                m.input = self.setting_raw_value(def.key);
                m.error = None;
            }
        }
        m
    }

    /// 恢复默认：仅当前项或当前分类，并只写 config.toml。
    pub fn reset_settings_scope(
        &mut self,
        category: usize,
        index: usize,
        whole_category: bool,
    ) -> Result<(), String> {
        let defaults = crate::config::GeneralConfig::default();
        let defs = setting_defs(category);
        let targets: Vec<SettingDef> =
            if whole_category { defs } else { defs.get(index).copied().into_iter().collect() };
        for def in targets {
            let default_raw = match def.key {
                "theme" => defaults.theme.clone(),
                "key_bar" => defaults.key_bar.to_string(),
                "workspace_bar" => defaults.workspace_bar.to_string(),
                "session_bar" => defaults.session_bar.to_string(),
                "sidebar_group_mode" => defaults.sidebar_group_mode.clone(),
                "sidebar_visible" => defaults.sidebar_visible.to_string(),
                "sidebar_width" => defaults.sidebar_width.to_string(),
                "sftp_visible" => defaults.sftp_visible.to_string(),
                "term" => defaults.term.clone(),
                "color_mode" => defaults.color_mode.clone(),
                "wheel_scroll_lines" => defaults.wheel_scroll_lines.to_string(),
                "bell_enabled" => defaults.bell_enabled.to_string(),
                "persist_scrollback_lines" => defaults.persist_scrollback_lines.to_string(),
                "restore_workspace" => defaults.restore_workspace.clone(),
                "restore_auto_connect" => defaults.restore_auto_connect.to_string(),
                "window_mod_key" => defaults.window_mod_key.clone(),
                "window_mod_in_terminal" => defaults.window_mod_in_terminal.to_string(),
                "auto_reconnect" => defaults.auto_reconnect.to_string(),
                "auto_reconnect_max_attempts" => defaults.auto_reconnect_max_attempts.to_string(),
                "keepalive_interval_secs" => defaults.keepalive_interval_secs.to_string(),
                "keepalive_max_misses" => defaults.keepalive_max_misses.to_string(),
                "connect_timeout_secs" => defaults.connect_timeout_secs.to_string(),
                "host_sort" => defaults.host_sort.clone(),
                "download_dir" => defaults.download_dir.clone(),
                "show_hidden_files" => defaults.show_hidden_files.to_string(),
                "modal_click_outside_closes" => defaults.modal_click_outside_closes.to_string(),
                _ => String::new(),
            };
            self.apply_setting_to_config(def.key, &default_raw)?;
        }
        self.save_config_file_only()?;
        self.open_settings_modal_at(category, index);
        self.force_redraw = true;
        Ok(())
    }

    /// 按当前 `sidebar_group_mode` 生成侧栏显示行。
    pub fn sidebar_view_rows(&self) -> Vec<SidebarRow> {
        let filtered = self.filtered_host_indices();
        if self.config.general.sidebar_group_mode.trim().eq_ignore_ascii_case("flat") {
            return filtered.into_iter().map(|index| SidebarRow::Host { index }).collect();
        }
        let mut buckets: BTreeMap<String, (String, Vec<usize>)> = BTreeMap::new();
        for &idx in &filtered {
            let raw = self.hosts[idx].group.trim();
            if raw.is_empty() {
                buckets.entry(String::new()).or_insert_with(|| (String::new(), Vec::new())).1.push(idx);
                continue;
            }
            let canonical =
                crate::config::find_group_key(&self.config.groups, raw).unwrap_or_else(|| raw.to_string());
            let key = crate::config::group_name_key(&canonical);
            buckets.entry(key).or_insert_with(|| (canonical.clone(), Vec::new())).1.push(idx);
        }
        let only_ungrouped = buckets.len() == 1 && buckets.contains_key("");
        if only_ungrouped {
            return filtered.into_iter().map(|index| SidebarRow::Host { index }).collect();
        }
        let mut rows = Vec::new();
        let ungrouped = buckets.remove("");
        for (_, (name, hosts)) in buckets {
            let color = self.effective_group_color(&name);
            rows.push(SidebarRow::GroupHeader { name, color, count: hosts.len() });
            rows.extend(hosts.into_iter().map(|index| SidebarRow::Host { index }));
        }
        if let Some((_, hosts)) = ungrouped {
            rows.push(SidebarRow::GroupHeader {
                name: "未分组".to_string(),
                color: None,
                count: hosts.len(),
            });
            rows.extend(hosts.into_iter().map(|index| SidebarRow::Host { index }));
        }
        rows
    }

    /// 重新生成 `visible_hosts` 视图索引（并确保选中下标不越界）。
    pub fn rebuild_visible_hosts(&mut self) {
        self.visible_hosts = self.filtered_host_indices();
        if self.selected_host >= self.hosts.len() {
            self.selected_host = self.hosts.len().saturating_sub(1);
        }
    }

    /// 切换主机排序方式（校验非法值；保持当前选中主机，保存配置）。
    pub fn set_host_sort(&mut self, sort: &str) -> Result<(), String> {
        validate_host_sort(sort)?;
        let selected_id = self.hosts.get(self.selected_host).map(|h| h.id.clone());
        self.config.general.host_sort = sort.trim().to_string();
        self.rebuild_visible_hosts();
        if let Some(id) = selected_id {
            if let Some(idx) = self.hosts.iter().position(|h| h.id == id) {
                self.selected_host = idx;
            }
        }
        self.force_redraw = true;
        self.save_config_if_known()
    }

    /// 当前选中且在过滤结果中可见的主机下标；过滤后无匹配时为 `None`。
    pub fn visible_selected_host(&self) -> Option<usize> {
        let visible = self.filtered_host_indices();
        if visible.contains(&self.selected_host) {
            Some(self.selected_host)
        } else {
            None
        }
    }

    /// SFTP 过滤后的可见条目下标（原始 `entries` 下标）。
    pub fn filtered_sftp_indices(&self) -> Vec<usize> {
        let Some(rt) = self.active_sftp() else {
            return Vec::new();
        };
        let q = &rt.filter;
        rt.entries
            .iter()
            .enumerate()
            .filter(|(_, e)| q.query.is_empty() || q.matches(&e.name))
            .map(|(i, _)| i)
            .collect()
    }

    /// 当前选中且在过滤结果中可见的 SFTP 条目下标。
    pub fn visible_selected_sftp(&self) -> Option<usize> {
        let rt = self.active_sftp()?;
        let visible = self.filtered_sftp_indices();
        if visible.contains(&rt.selected) {
            Some(rt.selected)
        } else {
            None
        }
    }

    /// 侧栏过滤条件变化后，把选中项指向过滤后的第一个条目。
    pub fn sync_sidebar_filter_selection(&mut self) {
        if let Some(first) = self.filtered_host_indices().first().copied() {
            self.selected_host = first;
        }
        self.rebuild_visible_hosts();
        self.force_redraw = true;
    }

    /// SFTP 过滤条件变化后，把选中项指向过滤后的第一个条目。
    pub fn sync_sftp_filter_selection(&mut self) {
        if let Some(first) = self.filtered_sftp_indices().first().copied() {
            if let Some(rt) = self.active_sftp_mut() {
                rt.selected = first;
            }
        }
        self.force_redraw = true;
    }

    /// 清空侧栏过滤（保留当前选中主机）。
    pub fn clear_sidebar_filter(&mut self) {
        self.sidebar_filter.reset();
        self.rebuild_visible_hosts();
        self.force_redraw = true;
    }

    /// 清空当前活动会话的 SFTP 过滤（进入目录 / 刷新 / 重开面板时调用）。
    pub fn clear_sftp_filter(&mut self) {
        if let Some(rt) = self.active_sftp_mut() {
            if rt.filter != FilterState::default() {
                rt.filter = FilterState::default();
                self.force_redraw = true;
            }
        }
    }

    /// 命令模式按 `/`：对当前焦点列表开启过滤输入；终端焦点给出短提示。
    pub fn start_filter(&mut self) {
        match self.focus {
            Focus::Sidebar if self.sidebar_visible => {
                if let Some(rt) = self.active_sftp_mut() {
                    rt.filter.active = false;
                }
                self.sidebar_filter.active = true;
                self.sidebar_filter.cursor = self.sidebar_filter.char_len();
                self.force_redraw = true;
            }
            Focus::Sftp if self.sftp_visible && self.active_sftp().is_some() => {
                self.sidebar_filter.active = false;
                if let Some(rt) = self.active_sftp_mut() {
                    rt.filter.active = true;
                    rt.filter.cursor = rt.filter.char_len();
                }
                self.force_redraw = true;
            }
            _ => {
                self.set_status("终端焦点不支持过滤（请切换到侧栏或 SFTP）", StatusKind::Info);
            }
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
        if !host.group.trim().is_empty() {
            if let Some(canonical) = crate::config::find_group_key(&self.config.groups, &host.group) {
                host.group = canonical;
            } else {
                self.config.groups.entry(host.group.trim().to_string()).or_default();
            }
        }
        if host.name.trim().is_empty() {
            host.name = host.host.clone();
        }
        // 校验跳板机引用（不存在 / 自引用 / 多跳 / 循环）与代理凭证引用。
        if let Err(msg) =
            validate_proxy_jump(&self.hosts, &host).and_then(|()| self.validate_proxy_auth_ref(&host))
        {
            self.set_status(msg.clone(), StatusKind::Error);
            return Err(msg);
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
        self.rebuild_visible_hosts();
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

    /// 引用指定主机的转发规则数量（删除主机确认框显示）。
    pub fn forwards_referencing_host(&self, host_id: &str) -> usize {
        self.forwards.rules.iter().filter(|r| r.host_id == host_id).count()
    }

    /// 删除主机以及引用该主机的转发规则并保存配置与 forwards.toml。
    ///
    /// 按 host id 保持选中；被删除的是当前选中主机时选中第一个可见主机（无则 clamp）。
    /// 返回被一并删除的转发规则数量。
    pub fn delete_host(&mut self, id: &str) -> Result<usize, String> {
        let selected_id = self.hosts.get(self.selected_host).map(|h| h.id.clone());
        self.hosts.retain(|h| h.id != id);
        if let Some(sid) = selected_id.as_deref() {
            if sid != id {
                if let Some(idx) = self.hosts.iter().position(|h| h.id == sid) {
                    self.selected_host = idx;
                }
            }
        }
        let removed_rule_ids: Vec<String> =
            self.forwards.rules.iter().filter(|r| r.host_id == id).map(|r| r.id.clone()).collect();
        self.forwards.rules.retain(|r| r.host_id != id);
        for rid in &removed_rule_ids {
            self.forward_runtime.remove(rid);
            self.forward_pending_restart.remove(rid);
        }
        self.rebuild_visible_hosts();
        let selected_missing = self.selected_host >= self.hosts.len()
            || self.hosts.get(self.selected_host).is_none()
            || !self.visible_hosts.contains(&self.selected_host);
        if selected_missing {
            if let Some(first) = self.visible_hosts.first().copied() {
                self.selected_host = first;
            } else {
                self.selected_host = self.hosts.len().saturating_sub(1);
            }
        }
        self.force_redraw = true;
        self.config.hosts = self.hosts.clone();
        if let Some(path) = self.config_path.clone() {
            self.config.save(&path).map_err(|e| format!("保存配置失败: {e}"))?;
        }
        if !removed_rule_ids.is_empty() {
            self.save_forwards()?;
        }
        Ok(removed_rule_ids.len())
    }

    // ---- R7 加密导出/导入 ---------------------------------------------------

    /// 打开“导出配置…”模态框（vault 未启用/`--no-vault` 时在界面明确提示仅导出配置+转发）。
    pub fn open_export_config_modal(&mut self) {
        if self.is_vault_locked() {
            self.set_status("凭据库已锁定，请先输入主密码解锁", StatusKind::Info);
            return;
        }
        let notice = if self.vault.is_none() {
            Some("未启用凭据库（--no-vault）：仅导出配置与转发规则，不含凭据".to_string())
        } else {
            None
        };
        let suggested = self
            .config_path
            .as_ref()
            .and_then(|p| p.parent().map(|d| d.join("wtui-export.wtex")))
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "wtui-export.wtex".to_string());
        self.menu = None;
        self.layout.menu_popup = None;
        self.layout.menu_items.clear();
        self.modal = Some(Modal::ExportConfig(ExportConfigModal::new(suggested, notice.clone())));
        if let Some(n) = notice {
            self.set_status(n, StatusKind::Info);
        }
        self.force_redraw = true;
    }

    /// 打开“导入配置…”模态框。
    pub fn open_import_config_modal(&mut self) {
        if self.is_vault_locked() {
            self.set_status("凭据库已锁定，请先输入主密码解锁", StatusKind::Info);
            return;
        }
        self.menu = None;
        self.layout.menu_popup = None;
        self.layout.menu_items.clear();
        self.modal = Some(Modal::ImportConfig(ImportConfigModal::new()));
        self.force_redraw = true;
    }

    /// 组装当前导出载荷（凭据仅在已解锁内存中读取；配置不含任何密码）。
    pub fn build_export_payload(&self) -> ExportPayload {
        let mut cfg = self.config.clone();
        cfg.hosts = self.hosts.clone();
        cfg.general.sidebar_visible = self.sidebar_visible;
        let credentials = self.vault.as_ref().map(|v| v.list()).unwrap_or_default();
        crate::export::build_payload(cfg, credentials, self.forwards.rules.clone())
    }

    /// 提交导出表单：校验字段；目标已存在先进入覆盖确认，否则直接写出 0600 加密包。
    pub fn submit_export_config(&mut self, path: &str, password: &str, confirm: &str) -> Result<(), String> {
        if self.is_vault_locked() {
            let msg = "凭据库已锁定，请先输入主密码解锁".to_string();
            self.set_status(msg.clone(), StatusKind::Error);
            return Err(msg);
        }
        let raw = path.trim();
        if raw.is_empty() {
            let msg = "请输入导出路径".to_string();
            self.set_status(msg.clone(), StatusKind::Error);
            return Err(msg);
        }
        if password.is_empty() {
            let msg = "导出密码不能为空".to_string();
            self.set_status(msg.clone(), StatusKind::Error);
            return Err(msg);
        }
        if password != confirm {
            let msg = "两次输入的导出密码不一致".to_string();
            self.set_status(msg.clone(), StatusKind::Error);
            return Err(msg);
        }
        let target = crate::ssh::expand_tilde(raw);
        if target.is_dir() {
            let msg = format!("导出路径是一个目录：{}", target.display());
            self.set_status(msg.clone(), StatusKind::Error);
            return Err(msg);
        }
        let payload = self.build_export_payload();
        let pw = Zeroizing::new(password.to_string());
        if target.exists() {
            self.pending_export = Some(PendingExport { path: target.clone(), password: pw, payload });
            self.modal = Some(Modal::Confirm(ConfirmModal {
                message: format!("导出文件已存在：\n{}\n确定覆盖吗？", target.display()),
                action: ConfirmAction::ConfirmExportConfig,
            }));
            self.force_redraw = true;
            return Ok(());
        }
        self.perform_export_now(&target, &pw)
    }

    fn perform_export_now(&mut self, target: &Path, password: &str) -> Result<(), String> {
        let payload = self.build_export_payload();
        crate::export::write_export_file(target, &payload, password).map_err(|e| format!("导出失败：{e}"))?;
        let had_vault = self.vault.is_some();
        self.pending_export = None;
        self.modal = None;
        let msg = if had_vault {
            format!("已导出配置（含凭据，外层加密）到 {}", target.display())
        } else {
            format!("未启用凭据库：已仅导出配置与转发规则（不含凭据）到 {}", target.display())
        };
        self.set_status(msg, StatusKind::Success);
        self.force_redraw = true;
        Ok(())
    }

    /// 确认覆盖已存在的导出文件并写出。
    pub fn confirm_pending_export(&mut self) -> Result<(), String> {
        let Some(pending) = self.pending_export.take() else {
            let msg = "没有待确认的导出任务".to_string();
            self.set_status(msg.clone(), StatusKind::Error);
            return Err(msg);
        };
        match self.perform_export_now(&pending.path, pending.password.as_str()) {
            Ok(()) => Ok(()),
            Err(e) => {
                let target = pending.path.display().to_string();
                let pw = pending.password.as_str().to_string();
                let _ = pw;
                let notice = if self.vault.is_none() {
                    Some("未启用凭据库（--no-vault）：仅导出配置与转发规则，不含凭据".to_string())
                } else {
                    None
                };
                let mut m = ExportConfigModal::new(target, notice);
                m.error = Some(e.clone());
                self.modal = Some(Modal::ExportConfig(m));
                self.set_status(e.clone(), StatusKind::Error);
                Err(e)
            }
        }
    }

    /// 提交导入表单：解析/解密导出包 → 校验 vault 约束 → 合并计划 → 显示确认框。
    pub fn submit_import_config(&mut self, path: &str, password: &str) -> Result<(), String> {
        let fail = |this: &mut Self, msg: String| -> Result<(), String> {
            let mut m = ImportConfigModal::new();
            m.path = path.trim().to_string();
            m.error = Some(msg.clone());
            this.modal = Some(Modal::ImportConfig(m));
            this.set_status(msg.clone(), StatusKind::Error);
            this.force_redraw = true;
            Err(msg)
        };
        if self.is_vault_locked() {
            return fail(self, "凭据库已锁定，请先输入主密码解锁（含凭据的配置包需解锁后导入）".to_string());
        }
        let raw = path.trim();
        if raw.is_empty() {
            return fail(self, "请输入导入路径".to_string());
        }
        if password.is_empty() {
            return fail(self, "导入密码不能为空".to_string());
        }
        let target = crate::ssh::expand_tilde(raw);
        let payload = match crate::export::read_export_file(&target, password) {
            Ok(p) => p,
            Err(e) => return fail(self, format!("导入失败：{e}")),
        };
        if !payload.credentials.is_empty() && self.vault.is_none() {
            return fail(
                self,
                "导入包含凭据的配置包需要本地启用并解锁凭据库（当前未启用凭据库或使用 --no-vault）；已中止导入"
                    .to_string(),
            );
        }
        let local_creds = self.vault.as_ref().map(|v| v.entries_map()).unwrap_or_default();
        let mut local_cfg = self.config.clone();
        local_cfg.hosts = self.hosts.clone();
        local_cfg.general.sidebar_visible = self.sidebar_visible;
        let (plan, summary) =
            match crate::export::plan_merge(&local_cfg, &local_creds, &self.forwards.rules, &payload) {
                Ok(x) => x,
                Err(e) => return fail(self, format!("导入失败：{e}")),
            };
        let message = summary.confirm_text();
        self.pending_import = Some(PendingImport { plan, summary });
        self.modal =
            Some(Modal::Confirm(ConfirmModal { message, action: ConfirmAction::ConfirmImportConfig }));
        self.force_redraw = true;
        Ok(())
    }

    /// 确认导入：原子提交 config/vault/forwards（0600 临时文件 → .bak → 逐个 rename，失败回滚）。
    pub fn confirm_pending_import(&mut self) -> Result<(), String> {
        let Some(pending) = self.pending_import.take() else {
            let msg = "没有待确认的导入任务".to_string();
            self.set_status(msg.clone(), StatusKind::Error);
            return Err(msg);
        };
        let PendingImport { plan, summary } = pending;
        let result = (|| -> Result<(), String> {
            let Some(cfg_path) = self.config_path.clone() else {
                return Err("无法确定配置文件路径，无法导入".to_string());
            };
            let fwd_path = self
                .forwards_path
                .clone()
                .or_else(|| cfg_path.parent().map(|d| d.join(crate::FORWARDS_FILE_NAME)))
                .ok_or_else(|| "无法确定 forwards.toml 路径".to_string())?;
            let cfg_bytes = toml::to_string_pretty(&plan.config)
                .map_err(|e| format!("序列化配置失败：{e}"))?
                .into_bytes();
            let mut files: Vec<(PathBuf, Vec<u8>)> = vec![(cfg_path, cfg_bytes)];
            if plan.credentials_changed {
                let Some(vault) = self.vault.as_ref() else {
                    return Err("未启用凭据库，无法写入导入凭据".to_string());
                };
                let vault_path = vault.path().to_path_buf();
                let vault_bytes = vault
                    .encode_with_entries(&plan.credentials)
                    .map_err(|e| format!("加密凭据库失败：{e}"))?;
                files.push((vault_path, vault_bytes));
            }
            let fwd_file = crate::forward::ForwardsFile { rules: plan.forwards.clone() };
            let fwd_bytes = toml::to_string_pretty(&fwd_file)
                .map_err(|e| format!("序列化转发规则失败：{e}"))?
                .into_bytes();
            files.push((fwd_path, fwd_bytes));
            crate::export::atomic_commit(&files).map_err(|e| format!("导入提交失败（已回滚）：{e}"))?;
            Ok(())
        })();
        if let Err(e) = result {
            self.modal = None;
            self.set_status(e.clone(), StatusKind::Error);
            self.force_redraw = true;
            return Err(e);
        }
        let creds_changed = plan.credentials_changed;
        self.apply_merged_config(plan.config);
        self.forwards = crate::forward::ForwardsFile { rules: plan.forwards };
        if creds_changed {
            if let Some(vault) = self.vault.as_mut() {
                vault.replace_entries(plan.credentials);
            }
        }
        self.modal = None;
        self.force_redraw = true;
        let msg = format!(
            "导入完成：凭据 +{} 覆盖 {} 重命名 {}；主机 +{} 覆盖 {}；转发 +{} 覆盖 {} 跳过 {}；known_hosts +{} 覆盖 {}；清理悬空引用 {}、proxy_jump {}",
            summary.credentials_added,
            summary.credentials_overwritten,
            summary.credentials_renamed.len(),
            summary.hosts_added,
            summary.hosts_overwritten,
            summary.forwards_added,
            summary.forwards_overwritten,
            summary.forwards_skipped.len(),
            summary.known_hosts_added,
            summary.known_hosts_overwritten,
            summary.host_refs_cleared.len(),
            summary.proxy_jumps_cleared.len()
        );
        self.set_status(msg, StatusKind::Success);
        Ok(())
    }

    /// 把导入合并后的配置应用到 App 运行时（保持选中主机、重建视图/解析配置）。
    fn apply_merged_config(&mut self, new_cfg: AppConfig) {
        let prev_id = self.hosts.get(self.selected_host).map(|h| h.id.clone());
        self.config = new_cfg;
        // 规范化运行期配置范围（与 App::new 一致）。
        if validate_host_sort(&self.config.general.host_sort).is_err() {
            self.config.general.host_sort = crate::config::default_host_sort();
        }
        if self.config.general.vault_auto_lock_secs > 86400 {
            self.config.general.vault_auto_lock_secs = 0;
        }
        if !(1..=50).contains(&self.config.general.wheel_scroll_lines) {
            self.config.general.wheel_scroll_lines = crate::config::default_wheel_scroll_lines();
        }
        if self.config.general.wheel_gesture_quiet_ms > 1000 {
            self.config.general.wheel_gesture_quiet_ms = crate::config::default_wheel_gesture_quiet_ms();
        }
        self.hosts = self.config.hosts.clone();
        self.selected_host = prev_id
            .as_deref()
            .and_then(|id| self.hosts.iter().position(|h| h.id == id))
            .unwrap_or(0)
            .min(self.hosts.len().saturating_sub(1));
        self.sidebar_visible = self.config.general.sidebar_visible;
        self.prompt_re = Regex::new(&self.config.general.password_prompt_pattern)
            .unwrap_or_else(|_| Regex::new(crate::config::DEFAULT_PROMPT_PATTERN).unwrap());
        let (sb, _) = parse_specs(&self.config.general.scrollback_keys);
        let (sl, _) = parse_specs(&self.config.general.scroll_line_keys);
        self.scrollback_keys = sb;
        self.scroll_line_keys = sl;
        self.send_scrollback_to_remote = self.config.general.send_scrollback_to_remote;
        self.wheel_scroll_lines = self.config.general.wheel_scroll_lines;
        self.wheel_gesture_quiet_ms = self.config.general.wheel_gesture_quiet_ms;
        self.wheel_reducer.set_quiet_ms(self.wheel_gesture_quiet_ms);
        self.bell_enabled = self.config.general.bell_enabled;
        let (ov, _) = keymap::parse_keybindings(&self.config.keybindings);
        self.key_overrides = ov;
        self.last_activity = self.clock.now();
        self.rebuild_visible_hosts();
        self.force_redraw = true;
    }

    fn clear_pending_confirm(&mut self, action: &ConfirmAction) {
        match action {
            ConfirmAction::ConfirmExportConfig => self.pending_export = None,
            ConfirmAction::ConfirmImportConfig => self.pending_import = None,
            ConfirmAction::UpdateVaultPassword { .. } => {
                self.pending_vault_update_secret = None;
            }
            ConfirmAction::DeleteGroup(_) => self.open_group_manager(None),
            ConfirmAction::ResetSetting { category, index, .. } => {
                self.open_settings_modal_at(*category, *index);
            }
            _ => {}
        }
    }

    // ---- R7 修改主密码 ------------------------------------------------------

    /// 打开“修改主密码”模态框；未启用凭据库（含 `--no-vault`）时状态栏提示且不打开。
    pub fn open_change_master_password(&mut self) {
        if self.is_vault_locked() {
            self.set_status("凭据库已锁定，请先输入主密码解锁", StatusKind::Info);
            return;
        }
        if self.vault.is_none() {
            self.set_status("未启用凭据库（或使用了 --no-vault），无法修改主密码", StatusKind::Info);
            return;
        }
        self.menu = None;
        self.layout.menu_popup = None;
        self.layout.menu_items.clear();
        self.modal = Some(Modal::ChangeMasterPassword(ChangeMasterPasswordModal::default()));
        self.force_redraw = true;
    }

    /// 校验并提交修改主密码（成功后更新内存 vault key 并关闭模态框）。
    pub fn submit_change_master_password(
        &mut self,
        old_password: String,
        new_password: String,
        confirm: String,
    ) -> Result<(), String> {
        if old_password.is_empty() {
            return Err("请输入旧主密码".to_string());
        }
        if new_password.is_empty() {
            return Err("新主密码不能为空".to_string());
        }
        if new_password != confirm {
            return Err("两次输入的新主密码不一致".to_string());
        }
        let Some(vault) = self.vault.as_mut() else {
            return Err("未启用凭据库（或使用了 --no-vault），无法修改主密码".to_string());
        };
        vault.change_master_password(&old_password, &new_password).map_err(|e| {
            let msg = e.to_string();
            if msg.contains("旧主密码错误") {
                msg
            } else {
                format!("修改主密码失败：{msg}")
            }
        })?;
        self.modal = None;
        self.set_status("主密码已修改", StatusKind::Success);
        self.force_redraw = true;
        Ok(())
    }

    // ---- R8 快捷命令片段 ---------------------------------------------------

    /// 打开快捷命令片段列表模态框。
    pub fn open_snippet_list(&mut self) {
        self.open_snippet_list_selected(None);
    }

    /// 打开快捷命令片段列表模态框并选中指定条目。
    pub fn open_snippet_list_selected(&mut self, selected: Option<usize>) {
        let len = self.config.snippets.len();
        let mut idx = selected.unwrap_or(0);
        if len == 0 {
            idx = 0;
        } else if idx >= len {
            idx = len - 1;
        }
        self.menu = None;
        self.layout.menu_popup = None;
        self.layout.menu_items.clear();
        self.modal = Some(Modal::Snippets(SnippetsModal { selected: idx, error: None }));
        self.force_redraw = true;
    }

    /// 打开快捷片段编辑弹窗（`None` 新建，`Some(i)` 编辑）。
    pub fn open_snippet_editor(&mut self, index: Option<usize>) {
        match index {
            Some(i) => {
                let Some(snippet) = self.config.snippets.get(i).cloned() else {
                    if let Some(Modal::Snippets(m)) = self.modal.as_mut() {
                        m.error = Some("找不到该快捷片段".to_string());
                    }
                    return;
                };
                self.modal = Some(Modal::SnippetEditor(SnippetEditorModal {
                    index: Some(i),
                    name: snippet.name,
                    payload: snippet.payload,
                    send_newline: snippet.send_newline,
                    field: 0,
                    editing: false,
                    error: None,
                }));
            }
            None => {
                self.modal = Some(Modal::SnippetEditor(SnippetEditorModal {
                    index: None,
                    name: String::new(),
                    payload: String::new(),
                    send_newline: true,
                    field: 0,
                    editing: true,
                    error: None,
                }));
            }
        }
        self.force_redraw = true;
    }

    /// 校验快捷片段编辑弹窗（中文错误）。
    pub fn validate_snippet_editor(&self, editor: &SnippetEditorModal) -> Result<(), String> {
        crate::snippet::validate_snippet(&editor.to_snippet(), &self.config.snippets, editor.index)
    }

    /// 保存快捷片段编辑弹窗并写回配置（原子保存）；失败保持编辑框并显示中文错误。
    pub fn save_snippet(
        &mut self,
        mut editor: SnippetEditorModal,
        cfg_path: &std::path::Path,
    ) -> Result<(), String> {
        if let Err(msg) = self.validate_snippet_editor(&editor) {
            editor.error = Some(msg.clone());
            editor.editing = false;
            self.modal = Some(Modal::SnippetEditor(editor));
            return Err(msg);
        }
        let old = self.config.snippets.clone();
        let snippet = editor.to_snippet();
        let saved_index = match editor.index {
            Some(i) if i < self.config.snippets.len() => {
                self.config.snippets[i] = snippet;
                i
            }
            _ => {
                self.config.snippets.push(snippet);
                self.config.snippets.len() - 1
            }
        };
        match self.save_config(cfg_path) {
            Ok(()) => {
                self.open_snippet_list_selected(Some(saved_index));
                self.set_status("快捷片段已保存", StatusKind::Success);
                Ok(())
            }
            Err(e) => {
                self.config.snippets = old;
                editor.error = Some(e.clone());
                editor.editing = false;
                self.modal = Some(Modal::SnippetEditor(editor));
                Err(e)
            }
        }
    }

    /// 删除快捷片段并保存配置；失败恢复原列表并提示错误。
    pub fn delete_snippet(&mut self, index: usize, cfg_path: &std::path::Path) -> Result<(), String> {
        if index >= self.config.snippets.len() {
            let msg = "没有可删除的快捷片段".to_string();
            self.modal = Some(Modal::Snippets(SnippetsModal { selected: 0, error: Some(msg.clone()) }));
            return Err(msg);
        }
        let old = self.config.snippets.clone();
        self.config.snippets.remove(index);
        match self.save_config(cfg_path) {
            Ok(()) => {
                let selected = if self.config.snippets.is_empty() {
                    0
                } else {
                    index.min(self.config.snippets.len() - 1)
                };
                self.modal = Some(Modal::Snippets(SnippetsModal { selected, error: None }));
                self.set_status("快捷片段已删除", StatusKind::Success);
                Ok(())
            }
            Err(e) => {
                self.config.snippets = old;
                self.modal = Some(Modal::Snippets(SnippetsModal { selected: index, error: Some(e.clone()) }));
                Err(e)
            }
        }
    }

    /// 把指定快捷片段发送到当前活动的 Connected 会话。
    ///
    /// 远端开启 bracketed paste 时先发包裹后的 payload，再单独发送 `\r`（若
    /// `send_newline`）；否则发送 `payload` + `\r`；无活动会话时状态栏提示。
    pub fn send_snippet_index(&mut self, index: usize) -> Vec<Action> {
        let Some(snippet) = self.config.snippets.get(index).cloned() else {
            self.set_status("找不到该快捷片段", StatusKind::Error);
            return Vec::new();
        };
        let Some((session_id, mode)) =
            self.active_session().filter(|r| r.is_connected()).map(|r| (r.id, r.term.mode()))
        else {
            self.set_status("请先连接到一个主机", StatusKind::Info);
            return Vec::new();
        };
        let chunks = crate::snippet::encode_snippet(&snippet.payload, snippet.send_newline, &mode);
        self.set_status(format!("已发送快捷片段 “{}”", snippet.display_name()), StatusKind::Success);
        chunks.into_iter().map(|bytes| Action::SendInput { session: session_id, bytes }).collect()
    }

    // ---- 凭证体系：主机解析 / 凭证管理 / 编辑与选择 ---------------------

    /// 主机首個有效配对凭证（按配对顺序；兼容旧 `credential_ref`）。
    pub fn host_credential(&self, host: &HostConfig) -> Option<&Credential> {
        let vault = self.vault.as_ref()?;
        host.normalized_credential_refs().iter().find_map(|rid| vault.get(rid))
    }

    /// 主机的有效用户名：绑定凭证的 username 非空时优先，否则回退 host.username。
    pub fn effective_username(&self, host: &HostConfig) -> String {
        if let Some(cred) = self.host_credential(host) {
            let u = cred.username.trim();
            if !u.is_empty() {
                return u.to_string();
            }
        }
        host.username.clone()
    }

    /// 主机用于展示的 `user@host:port`（用户名按首个有效配对凭证解析）。
    pub fn effective_target(&self, host: &HostConfig) -> String {
        format!("{}@{}:{}", self.effective_username(host), host.host, host.port)
    }

    /// 主机连接时使用的私钥口令：优先绑定凭证里的 key_passphrase，
    /// 否则使用旧的 `host.key_passphrase_ref` 指向的条目。
    pub fn key_passphrase_for_host(&self, host: &HostConfig) -> Option<String> {
        if let Some(cred) = self.host_credential(host) {
            if let Some(kp) = cred.key_passphrase.as_ref() {
                return Some(kp.clone());
            }
        }
        host.key_passphrase_ref
            .as_ref()
            .and_then(|r| self.vault.as_ref().and_then(|v| v.key_passphrase(r).map(|s| s.to_string())))
    }

    /// 连接前准备主机配置：用凭证用户名覆盖 host.username（非空时）。
    pub fn prepare_host_for_connect(&self, host: &HostConfig) -> HostConfig {
        let mut out = host.clone();
        let user = self.effective_username(host);
        if !user.is_empty() {
            out.username = user;
        }
        out.pty_term = Some(self.config.general.term.clone());
        out.pty_color_mode = Some(self.config.general.color_mode.clone());
        out
    }

    /// 引用某凭证的主机数量（`credential_refs` / `key_passphrase_ref` / `proxy_auth_ref`）。
    pub fn credential_host_ref_count(&self, id: &str) -> usize {
        self.hosts
            .iter()
            .filter(|h| {
                h.normalized_credential_refs().iter().any(|r| r == id)
                    || h.key_passphrase_ref.as_deref() == Some(id)
                    || h.proxy_auth_ref.as_deref() == Some(id)
            })
            .count()
    }

    /// 通用配置引用某凭证的次数（`general.ssh_proxy_auth_ref`）。
    pub fn credential_general_ref_count(&self, id: &str) -> usize {
        usize::from(self.config.general.ssh_proxy_auth_ref.as_deref() == Some(id))
    }

    /// 引用某凭证的总数（主机 + 通用代理）。
    pub fn credential_ref_count(&self, id: &str) -> usize {
        self.credential_host_ref_count(id) + self.credential_general_ref_count(id)
    }

    /// 删除被引用凭证时的中文阻止提示。
    pub fn credential_delete_blocked_message(&self, id: &str) -> Option<String> {
        let host_refs = self.credential_host_ref_count(id);
        let general_refs = self.credential_general_ref_count(id);
        let total = host_refs + general_refs;
        if total == 0 {
            return None;
        }
        if general_refs == 0 {
            Some(format!("该凭证被 {host_refs} 台主机引用，无法删除（请先修改这些主机的凭证绑定）"))
        } else {
            Some(format!(
                "该凭证被引用 {total} 处（主机 {host_refs}、通用代理 {general_refs}），无法删除（请先解除主机/通用代理凭证绑定）"
            ))
        }
    }

    /// 为某一跳构造代理连接计划：该跳 `proxy_url` 优先，其次 `general.ssh_proxy`；
    /// 凭证引用该跳 `proxy_auth_ref` 优先，其次 `general.ssh_proxy_auth_ref`；都没有时使用
    /// SessionCreds 中的交互缓存。没有任何代理 URL 时返回 `None`。
    pub fn proxy_connect_plan(
        &self,
        hop_host: &HostConfig,
        creds: &crate::session::SessionCreds,
    ) -> Option<ProxyConnect> {
        let url = if !hop_host.proxy_url.trim().is_empty() {
            hop_host.proxy_url.trim()
        } else {
            self.config.general.ssh_proxy.trim()
        };
        if url.is_empty() {
            return None;
        }
        let auth_ref =
            hop_host.proxy_auth_ref.as_deref().map(str::trim).filter(|s| !s.is_empty()).or_else(|| {
                self.config.general.ssh_proxy_auth_ref.as_deref().map(str::trim).filter(|s| !s.is_empty())
            });
        let mut auth_ref_configured = false;
        let mut vault_auth = None;
        let mut auth_error = None;
        if let Some(rid) = auth_ref {
            auth_ref_configured = true;
            match &self.vault {
                None => auth_error = Some("未启用凭据库，无法读取代理认证凭证".to_string()),
                Some(vault) => match vault.get(rid) {
                    None => auth_error = Some(format!("代理认证凭证 “{rid}” 不存在")),
                    Some(cred) => match cred.password.as_deref().filter(|p| !p.is_empty()) {
                        None => auth_error = Some(format!("代理认证凭证 “{}” 没有密码", cred.name)),
                        Some(pw) => {
                            vault_auth = Some(ProxyAuth {
                                username: cred.username.trim().to_string(),
                                password: zeroize::Zeroizing::new(pw.to_string()),
                            });
                        }
                    },
                },
            }
        }
        let session_auth = creds.proxy_password.as_ref().filter(|p| !p.is_empty()).map(|pw| ProxyAuth {
            username: creds.proxy_user.clone().unwrap_or_default(),
            password: pw.clone(),
        });
        Some(ProxyConnect { url: url.to_string(), auth_ref_configured, vault_auth, session_auth, auth_error })
    }

    /// 凭证管理列表行（从凭据库与主机引用实时计算）。
    pub fn credential_rows(&self) -> Vec<CredentialRow> {
        let Some(vault) = &self.vault else {
            return Vec::new();
        };
        vault
            .list()
            .into_iter()
            .map(|(id, cred)| CredentialRow {
                ref_count: self.credential_ref_count(&id),
                has_password: cred.password.is_some(),
                has_key_passphrase: cred.key_passphrase.is_some(),
                name: cred.name.clone(),
                username: cred.username.clone(),
                id,
            })
            .collect()
    }

    /// 打开凭证管理模态框。
    pub fn open_credential_manager(&mut self) {
        self.open_credential_manager_selected(None);
    }

    /// 打开凭证管理模态框并选中指定凭证（找不到则选第一项）。
    pub fn open_credential_manager_selected(&mut self, selected_id: Option<&str>) {
        if self.is_vault_locked() {
            self.set_status("凭据库已锁定，请先输入主密码解锁", StatusKind::Info);
            return;
        }
        let entries = self.credential_rows();
        let mut selected = selected_id.and_then(|id| entries.iter().position(|r| r.id == id)).unwrap_or(0);
        if selected >= entries.len() {
            selected = entries.len().saturating_sub(1);
        }
        let error = if self.vault.is_none() {
            Some("未启用凭据库，无法管理凭证".to_string())
        } else {
            None
        };
        self.modal = Some(Modal::CredentialManager(CredentialManagerModal {
            entries,
            selected,
            error,
            ..Default::default()
        }));
        self.force_redraw = true;
    }

    /// 当前管理弹窗选中凭证 id。
    pub fn credential_manager_selected_id(&self) -> Option<String> {
        match self.modal.as_ref() {
            Some(Modal::CredentialManager(m)) => m.entries.get(m.selected).map(|r| r.id.clone()),
            Some(Modal::PlaintextVerify(v)) => Some(v.target_id.clone()),
            _ => None,
        }
    }

    /// 凭证管理按 `p` / 点击“显示密码”：未验证时先弹主密码验证；已验证则切换显隐。
    pub fn request_credential_plaintext_toggle(&mut self) {
        if self.is_vault_locked() {
            if let Some(Modal::CredentialManager(m)) = self.modal.as_mut() {
                m.error = Some("凭据库已锁定，请先解锁后再验证主密码".to_string());
            }
            return;
        }
        if self.vault.is_none() {
            if let Some(Modal::CredentialManager(m)) = self.modal.as_mut() {
                m.error = Some("未启用凭据库，无法查看密码明文".to_string());
            }
            return;
        }
        let Some(target_id) = self.credential_manager_selected_id() else {
            if let Some(Modal::CredentialManager(m)) = self.modal.as_mut() {
                m.error = Some("没有选中的凭证".to_string());
            }
            return;
        };
        let Some(Modal::CredentialManager(mut m)) = self.modal.take() else { return };
        if m.plaintext_verified {
            m.plaintext_shown = !m.plaintext_shown;
            m.plaintext_until =
                if m.plaintext_shown { Some(Instant::now() + Duration::from_secs(60)) } else { None };
            m.error = None;
            self.modal = Some(Modal::CredentialManager(m));
            self.force_redraw = true;
            return;
        }
        self.modal = Some(Modal::CredentialManager(m));
        self.modal = Some(Modal::PlaintextVerify(PlaintextVerifyModal {
            target_id,
            input: Zeroizing::new(String::new()),
            verifying: false,
            error: None,
        }));
        self.force_redraw = true;
    }

    /// 后台线程验证主密码（Argon2id 不阻塞 UI）。
    pub fn start_plaintext_verification(&mut self, password: Zeroizing<String>) -> Result<(), String> {
        if password.is_empty() {
            return Err("请输入主密码".to_string());
        }
        let Some(path) = self.vault.as_ref().map(|v| v.path().to_path_buf()) else {
            return Err("未启用凭据库，无法查看密码明文".to_string());
        };
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let result = Vault::open(&path, &password).map(|_| ()).map_err(|_| "主密码错误".to_string());
            let _ = tx.send(result);
        });
        self.plaintext_verify_rx = Some(rx);
        if let Some(Modal::PlaintextVerify(v)) = self.modal.as_ref() {
            self.plaintext_pending_id = Some(v.target_id.clone());
        }
        if let Some(Modal::PlaintextVerify(v)) = self.modal.as_mut() {
            v.input = Zeroizing::new(String::new());
            v.verifying = true;
            v.error = None;
        }
        self.force_redraw = true;
        Ok(())
    }

    /// 事件循环每帧轮询后台校验结果（非阻塞）。
    pub fn poll_plaintext_verify(&mut self) -> bool {
        let Some(rx) = self.plaintext_verify_rx.as_ref() else { return false };
        let result = match rx.try_recv() {
            Ok(r) => r,
            Err(std::sync::mpsc::TryRecvError::Empty) => return false,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Err("主密码验证失败".to_string()),
        };
        self.plaintext_verify_rx = None;
        let target_id = self.plaintext_pending_id.take().or_else(|| match self.modal.as_ref() {
            Some(Modal::PlaintextVerify(v)) => Some(v.target_id.clone()),
            _ => None,
        });
        match result {
            Ok(()) => {
                let mut m = match self.modal.take() {
                    Some(Modal::CredentialManager(m)) => m,
                    _ => CredentialManagerModal::default(),
                };
                m.entries = self.credential_rows();
                m.selected = target_id
                    .as_deref()
                    .and_then(|id| m.entries.iter().position(|r| r.id == id))
                    .unwrap_or(0);
                m.plaintext_verified = true;
                m.plaintext_shown = true;
                m.plaintext_until = Some(Instant::now() + Duration::from_secs(60));
                m.error = None;
                m.delete_target = None;
                self.modal = Some(Modal::CredentialManager(m));
                self.force_redraw = true;
                true
            }
            Err(err) => {
                if let Some(Modal::PlaintextVerify(v)) = self.modal.as_mut() {
                    v.verifying = false;
                    v.input = Zeroizing::new(String::new());
                    v.error = Some(err);
                }
                self.force_redraw = true;
                false
            }
        }
    }

    /// 管理弹窗内任意键鼠事件刷新 60 秒明文窗口。
    pub fn touch_credential_manager_activity(&mut self) {
        if let Some(Modal::CredentialManager(m)) = self.modal.as_mut() {
            if m.plaintext_verified {
                m.plaintext_until = Some(Instant::now() + Duration::from_secs(60));
            }
        }
    }

    /// 60 秒无键鼠事件后强制恢复掩码（保持管理弹窗打开）。
    pub fn check_plaintext_timeout(&mut self, now: Instant) -> bool {
        let expired = match self.modal.as_mut() {
            Some(Modal::CredentialManager(m)) => {
                m.plaintext_shown && m.plaintext_until.is_some_and(|t| now >= t)
            }
            _ => false,
        };
        if expired {
            if let Some(Modal::CredentialManager(m)) = self.modal.as_mut() {
                m.plaintext_shown = false;
                m.plaintext_verified = false;
                m.plaintext_until = None;
                m.error = Some("查看密码明文已超时，已恢复掩码；再次查看需重新验证主密码".to_string());
            }
            self.force_redraw = true;
        }
        expired
    }

    /// 关闭/锁定/退出时清理明文验证状态。
    pub fn clear_plaintext_render_state(&mut self) {
        self.plaintext_verify_rx = None;
        self.plaintext_pending_id = None;
        self.force_redraw = true;
        if let Some(Modal::CredentialManager(m)) = self.modal.as_mut() {
            m.plaintext_verified = false;
            m.plaintext_shown = false;
            m.plaintext_until = None;
        }
    }

    /// 打开凭证编辑框（`id = None` 为新建；`Some` 为编辑/重命名）。
    pub fn open_credential_editor_from_manager(&mut self, id: Option<String>) {
        if self.vault.is_none() {
            if let Some(Modal::CredentialManager(m)) = self.modal.as_mut() {
                m.error = Some("未启用凭据库，无法编辑凭证".to_string());
            }
            return;
        }
        let editor = match id {
            Some(id) => {
                let Some(cred) = self.vault.as_ref().and_then(|v| v.get(&id)).cloned() else {
                    if let Some(Modal::CredentialManager(m)) = self.modal.as_mut() {
                        m.error = Some("找不到该凭证".to_string());
                    }
                    return;
                };
                CredentialEditorModal {
                    id: Some(id),
                    name: cred.name,
                    username: cred.username,
                    password: String::new(),
                    key_passphrase: String::new(),
                    clear_password: false,
                    clear_key_passphrase: false,
                    field: 0,
                    editing: false,
                    error: None,
                    return_to: CredentialReturn::Manager,
                }
            }
            None => CredentialEditorModal {
                id: None,
                name: String::new(),
                username: String::new(),
                password: String::new(),
                key_passphrase: String::new(),
                clear_password: false,
                clear_key_passphrase: false,
                field: 0,
                editing: true,
                error: None,
                return_to: CredentialReturn::Manager,
            },
        };
        self.modal = Some(Modal::CredentialEditor(editor));
        self.force_redraw = true;
    }

    /// 校验凭证编辑框（中文错误信息）。
    pub fn validate_credential_editor(&self, editor: &CredentialEditorModal) -> Result<(), String> {
        if editor.name.trim().is_empty() {
            return Err("凭证名称不能为空".to_string());
        }
        if editor.username.trim().is_empty() {
            return Err("用户名不能为空".to_string());
        }
        if self.vault.as_ref().is_some_and(|v| v.name_exists(&editor.name, editor.id.as_deref())) {
            return Err("凭证名称已存在，请使用其他名称".to_string());
        }
        Ok(())
    }

    /// 把凭证编辑框保存到凭据库（并处理返回位置 / 主机绑定）。
    ///
    /// 校验或保存失败时保持编辑框打开并显示中文错误。
    pub fn save_credential(
        &mut self,
        mut editor: CredentialEditorModal,
        cfg_path: &std::path::Path,
    ) -> Result<String, String> {
        if let Err(msg) = self.validate_credential_editor(&editor) {
            editor.error = Some(msg.clone());
            self.modal = Some(Modal::CredentialEditor(editor));
            return Err(msg);
        }
        if self.vault.is_none() {
            let msg = "未启用凭据库，无法保存凭证".to_string();
            editor.error = Some(msg.clone());
            self.modal = Some(Modal::CredentialEditor(editor));
            return Err(msg);
        }
        let name = editor.name.trim().to_string();
        let username = editor.username.trim().to_string();

        let saved = (|| -> Result<(String, bool), String> {
            let vault = self.vault.as_mut().expect("已检查 vault");
            let (id, is_new) = if let Some(id) = editor.id.clone() {
                let mut cred = vault.get(&id).cloned().ok_or_else(|| "找不到要编辑的凭证".to_string())?;
                cred.name = name.clone();
                cred.username = username.clone();
                if editor.clear_password {
                    cred.password = None;
                } else if !editor.password.is_empty() {
                    cred.password = Some(editor.password.clone());
                }
                if editor.clear_key_passphrase {
                    cred.key_passphrase = None;
                } else if !editor.key_passphrase.is_empty() {
                    cred.key_passphrase = Some(editor.key_passphrase.clone());
                }
                vault.set(id.clone(), cred);
                (id, false)
            } else {
                let mut cred = Credential::named(name.clone(), username.clone());
                if !editor.password.is_empty() {
                    cred.password = Some(editor.password.clone());
                }
                if !editor.key_passphrase.is_empty() {
                    cred.key_passphrase = Some(editor.key_passphrase.clone());
                }
                (vault.add_credential(cred), true)
            };
            vault.save().map_err(|e| format!("保存凭据失败: {e}"))?;
            Ok((id, is_new))
        })();

        let (saved_id, is_new) = match saved {
            Ok(v) => v,
            Err(msg) => {
                editor.error = Some(msg.clone());
                self.modal = Some(Modal::CredentialEditor(editor));
                return Err(msg);
            }
        };
        let saved_name =
            self.vault.as_ref().and_then(|v| v.get(&saved_id)).map(|c| c.name.clone()).unwrap_or_default();

        match editor.return_to {
            CredentialReturn::Manager => {
                self.open_credential_manager_selected(Some(&saved_id));
                self.set_status(if is_new { "凭证已创建" } else { "凭证已保存" }, StatusKind::Success);
            }
            CredentialReturn::HostEditor(mut h) => {
                if !h.draft.credential_refs.iter().any(|r| r == &saved_id) {
                    h.draft.credential_refs.push(saved_id.clone());
                }
                if !username.is_empty() {
                    h.draft.username = username.clone();
                }
                h.credential_name = Some(saved_name.clone());
                h.error = None;
                self.modal = Some(Modal::HostEditor(*h));
                self.set_status("凭证已保存并配对到主机", StatusKind::Success);
            }
            CredentialReturn::HostPairing(mut pair) => {
                let saved_cred = self.vault.as_ref().and_then(|v| v.get(&saved_id)).cloned();
                let full_label =
                    saved_cred.as_ref().map(|c| c.display_label()).unwrap_or_else(|| saved_name.clone());
                let has_password =
                    saved_cred.as_ref().is_some_and(|c| c.password.as_deref().is_some_and(|p| !p.is_empty()));
                let has_key_passphrase = saved_cred
                    .as_ref()
                    .is_some_and(|c| c.key_passphrase.as_deref().is_some_and(|p| !p.is_empty()));
                if let Some(item) = pair.items.iter_mut().find(|i| i.id == saved_id) {
                    item.checked = true;
                    item.label = full_label;
                    item.valid = true;
                    item.has_password = has_password;
                    item.has_key_passphrase = has_key_passphrase;
                } else {
                    pair.items.push(PairingItem {
                        id: saved_id.clone(),
                        label: full_label,
                        checked: true,
                        valid: true,
                        has_password,
                        has_key_passphrase,
                    });
                }
                pair.host_editor.credential_name = Some(pair.summary());
                pair.error = None;
                self.modal = Some(Modal::CredentialPair(*pair));
                self.set_status("凭证已保存并加入配对", StatusKind::Success);
            }
            CredentialReturn::HostPassword { host_id } => {
                if let Some(h) = self.hosts.iter_mut().find(|h| h.id == host_id) {
                    if h.credential_refs.is_empty() {
                        h.credential_refs = vec![saved_id.clone()];
                    } else if !h.credential_refs.iter().any(|r| r == &saved_id) {
                        h.credential_refs.push(saved_id.clone());
                    }
                    if !username.is_empty() && h.credential_refs.len() == 1 {
                        h.username = username.clone();
                    }
                }
                self.sync_hosts_username(&saved_id, &username, cfg_path);
                self.modal = None;
                match self.save_config(cfg_path) {
                    Ok(()) => self.set_status(
                        if is_new { "登录凭证已创建并绑定" } else { "凭证已保存" },
                        StatusKind::Success,
                    ),
                    Err(e) => {
                        self.set_status(e.clone(), StatusKind::Error);
                        self.force_redraw = true;
                        return Err(e);
                    }
                }
            }
            CredentialReturn::Close => {
                self.sync_hosts_username(&saved_id, &username, cfg_path);
                self.modal = None;
                self.set_status(if is_new { "凭证已创建" } else { "凭证已保存" }, StatusKind::Success);
            }
        }
        self.force_redraw = true;
        Ok(saved_id)
    }

    /// 凭证用户名变化时同步引用它的主机配置（连接时其实已优先取凭证用户名）。
    fn sync_hosts_username(&mut self, cred_id: &str, username: &str, cfg_path: &std::path::Path) {
        let username = username.trim();
        if username.is_empty() {
            return;
        }
        let mut changed = false;
        for h in &mut self.hosts {
            let refs = h.normalized_credential_refs();
            // 仅单配对主机同步 username；多配对不得用某一个凭证覆盖其它凭证的用户名。
            if refs.len() == 1 && refs[0] == cred_id && h.username != username {
                h.username = username.to_string();
                changed = true;
            }
        }
        if changed {
            let _ = self.save_config(cfg_path);
        }
    }

    /// 删除凭证（被主机引用时阻止并返回中文错误）。
    pub fn delete_credential(&mut self, id: &str) -> Result<(), String> {
        if let Some(msg) = self.credential_delete_blocked_message(id) {
            if let Some(Modal::CredentialManager(m)) = self.modal.as_mut() {
                m.error = Some(msg.clone());
                m.delete_target = None;
            }
            return Err(msg);
        }
        let result = match self.vault.as_mut() {
            Some(vault) => {
                if vault.remove(id).is_none() {
                    Err("找不到该凭证".to_string())
                } else {
                    vault.save().map_err(|e| format!("保存凭据失败: {e}"))
                }
            }
            None => Err("未启用凭据库，无法删除凭证".to_string()),
        };
        match result {
            Ok(()) => {
                self.open_credential_manager();
                self.set_status("凭证已删除", StatusKind::Success);
                Ok(())
            }
            Err(msg) => {
                self.open_credential_manager();
                if let Some(Modal::CredentialManager(m)) = self.modal.as_mut() {
                    m.error = Some(msg.clone());
                }
                Err(msg)
            }
        }
    }

    /// 关闭凭证编辑框并回到调用方（取消 / Esc）。
    pub fn return_from_credential_editor(&mut self, return_to: CredentialReturn) {
        self.force_redraw = true;
        match return_to {
            CredentialReturn::Manager => self.open_credential_manager(),
            CredentialReturn::HostEditor(h) => self.modal = Some(Modal::HostEditor(*h)),
            CredentialReturn::HostPairing(p) => self.modal = Some(Modal::CredentialPair(*p)),
            CredentialReturn::HostPassword { .. } | CredentialReturn::Close => self.modal = None,
        }
    }

    /// 侧栏 p / 菜单「设置登录密码」：打开当前主机的凭证编辑框。
    ///
    /// 已绑定凭证则编辑该凭证（密码留空保持原密码）；未绑定则新建命名凭证，
    /// 保存后绑定到主机（不再写入 host_id 旧式条目）。
    pub fn open_host_password_editor(&mut self, host_id: &str) {
        if self.is_vault_locked() {
            self.set_status("凭据库已锁定，请先输入主密码解锁", StatusKind::Info);
            return;
        }
        let Some(host) = self.hosts.iter().find(|h| h.id == host_id).cloned() else {
            self.set_status("找不到该主机", StatusKind::Error);
            return;
        };
        if self.vault.is_none() {
            self.set_status("未启用凭据库，无法保存密码", StatusKind::Error);
            return;
        }
        let valid_pairs: Vec<(String, Credential)> = host
            .normalized_credential_refs()
            .into_iter()
            .filter_map(|id| self.vault.as_ref().and_then(|v| v.get(&id)).cloned().map(|c| (id, c)))
            .collect();
        if valid_pairs.len() > 1 {
            let items = valid_pairs
                .iter()
                .map(|(id, cred)| CredentialItem {
                    id: id.clone(),
                    label: cred.display_label(),
                    source: CredentialSource::Vault(id.clone()),
                })
                .collect();
            self.modal = Some(Modal::CredentialEditChooser(CredentialEditChooserModal {
                host_id: host_id.to_string(),
                host_label: host.display_name(),
                items,
                selected: 0,
            }));
            self.force_redraw = true;
            return;
        }
        if let Some((cred_id, cred)) = valid_pairs.into_iter().next() {
            let username =
                if cred.username.trim().is_empty() { host.username.clone() } else { cred.username.clone() };
            self.modal = Some(Modal::CredentialEditor(CredentialEditorModal {
                id: Some(cred_id),
                name: cred.name,
                username,
                password: String::new(),
                key_passphrase: String::new(),
                clear_password: false,
                clear_key_passphrase: false,
                field: 2,
                editing: true,
                error: None,
                return_to: CredentialReturn::HostPassword { host_id: host_id.to_string() },
            }));
            self.force_redraw = true;
            return;
        }
        let name = if host.name.trim().is_empty() { host.host.clone() } else { host.name.clone() };
        self.modal = Some(Modal::CredentialEditor(CredentialEditorModal {
            id: None,
            name,
            username: host.username.clone(),
            password: String::new(),
            key_passphrase: String::new(),
            clear_password: false,
            clear_key_passphrase: false,
            field: 2,
            editing: true,
            error: None,
            return_to: CredentialReturn::HostPassword { host_id: host_id.to_string() },
        }));
        self.force_redraw = true;
    }

    /// 多配对主机 `p` 选择后打开对应凭证编辑框（保留其它配对）。
    pub fn open_host_password_editor_for_credential(&mut self, host_id: &str, cred_id: &str) {
        let Some(host) = self.hosts.iter().find(|h| h.id == host_id).cloned() else {
            self.set_status("找不到该主机", StatusKind::Error);
            return;
        };
        let Some(cred) = self.vault.as_ref().and_then(|v| v.get(cred_id)).cloned() else {
            self.set_status("找不到该凭证", StatusKind::Error);
            return;
        };
        let username =
            if cred.username.trim().is_empty() { host.username.clone() } else { cred.username.clone() };
        self.modal = Some(Modal::CredentialEditor(CredentialEditorModal {
            id: Some(cred_id.to_string()),
            name: cred.name,
            username,
            password: String::new(),
            key_passphrase: String::new(),
            clear_password: false,
            clear_key_passphrase: false,
            field: 2,
            editing: true,
            error: None,
            return_to: CredentialReturn::HostPassword { host_id: host_id.to_string() },
        }));
        self.force_redraw = true;
    }

    /// 校验主机编辑器草稿（包含跳板机引用校验），中文错误。
    pub fn validate_host_draft(&self, draft: &HostDraft, is_new: bool) -> Result<(), String> {
        draft.validate()?;
        let mut host = draft.to_host();
        if is_new {
            // 新主机尚未分配 id；跳板机引用不可能指向自己。
            host.id = "\u{0}new-host".to_string();
        }
        validate_proxy_jump(&self.hosts, &host)?;
        self.validate_proxy_auth_ref(&host)?;
        if host.username.trim().is_empty() {
            let has_credential_user = host.normalized_credential_refs().iter().any(|id| {
                self.vault.as_ref().and_then(|v| v.get(id)).is_some_and(|c| !c.username.trim().is_empty())
            });
            if !has_credential_user {
                return Err("用户名不能为空：请填写用户名或配对至少一个带用户名的有效凭证".to_string());
            }
        }
        Ok(())
    }

    /// 校验主机 `proxy_auth_ref` 在已启用凭据库时存在且密码非空。
    fn validate_proxy_auth_ref(&self, host: &HostConfig) -> Result<(), String> {
        if let Some(rid) = host.proxy_auth_ref.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(vault) = &self.vault {
                match vault.get(rid) {
                    None => return Err(format!("代理认证凭证 “{rid}” 不存在")),
                    Some(cred) if cred.password.as_deref().is_none_or(|p| p.is_empty()) => {
                        return Err(format!("代理认证凭证 “{}” 没有密码", cred.name));
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }

    /// 打开主机编辑器的跳板机选择列表（“无” + 已有主机）。
    pub fn open_jump_chooser(&mut self, mut editor: HostEditorModal) {
        let mut items = vec![JumpChooserItem { label: "无（直连）".to_string(), host_id: None }];
        let mut selected = 0usize;
        let current = editor.draft.proxy_jump.clone();
        let self_id = editor.draft.id.clone();
        for h in &self.hosts {
            if !self_id.is_empty() && h.id == self_id {
                continue;
            }
            if current.as_deref() == Some(h.id.as_str()) {
                selected = items.len();
            }
            let suffix = if h.proxy_jump.as_deref().is_some_and(|p| !p.trim().is_empty()) {
                "（已配置跳板机，不可用）"
            } else {
                ""
            };
            items.push(JumpChooserItem {
                label: format!("{}（{}）{suffix}", h.display_name(), self.effective_target(h)),
                host_id: Some(h.id.clone()),
            });
        }
        editor.editing = false;
        self.modal =
            Some(Modal::JumpChooser(JumpChooserModal { host_editor: Box::new(editor), items, selected }));
        self.force_redraw = true;
    }

    /// 激活跳板机选择列表里的一项。
    pub fn activate_jump_chooser_item(&mut self, chooser: JumpChooserModal, idx: usize) {
        let Some(item) = chooser.items.get(idx).cloned() else {
            self.modal = Some(Modal::JumpChooser(chooser));
            return;
        };
        let mut editor = *chooser.host_editor;
        match &item.host_id {
            None => {
                editor.draft.proxy_jump = None;
                editor.jump_name = None;
                editor.error = None;
                self.modal = Some(Modal::HostEditor(editor));
            }
            Some(id) => {
                if let Some(jump) = self.hosts.iter().find(|h| &h.id == id) {
                    if jump.proxy_jump.as_deref().is_some_and(|p| !p.trim().is_empty()) {
                        editor.error = Some(format!(
                            "跳板机 “{}” 自身不能再配置跳板机（不支持多跳）",
                            jump.display_name()
                        ));
                        self.modal = Some(Modal::HostEditor(editor));
                        self.force_redraw = true;
                        return;
                    }
                    editor.jump_name = Some(jump.display_name());
                }
                editor.draft.proxy_jump = Some(id.clone());
                editor.error = None;
                self.modal = Some(Modal::HostEditor(editor));
            }
        }
        self.force_redraw = true;
    }

    /// 打开主机编辑器的凭证选择列表（已有凭证 + 新建凭证… + 不使用凭证）。
    pub fn open_credential_chooser(&mut self, editor: HostEditorModal) {
        let mut items = Vec::new();
        let mut selected = 0;
        if let Some(vault) = &self.vault {
            let bound = editor.draft.credential_refs.first().cloned();
            for (idx, (id, cred)) in vault.list().into_iter().enumerate() {
                if bound.as_deref() == Some(id.as_str()) {
                    selected = idx;
                }
                items.push(CredentialChooserItem {
                    label: cred.display_label(),
                    choice: CredentialChoice::Use(id),
                });
            }
        }
        items.push(CredentialChooserItem {
            label: "新建凭证…".to_string(), choice: CredentialChoice::New
        });
        items.push(CredentialChooserItem {
            label: "不使用凭证 / 手动输入".to_string(),
            choice: CredentialChoice::None,
        });
        self.modal = Some(Modal::CredentialChooser(CredentialChooserModal {
            host_editor: Box::new(editor),
            items,
            selected,
            proxy_mode: false,
        }));
        self.force_redraw = true;
    }

    /// 打开主机编辑器的登录凭证多选配对弹窗。
    pub fn open_credential_pairing(&mut self, mut editor: HostEditorModal) {
        editor.editing = false;
        editor.error = None;
        let current = editor.draft.credential_refs.clone();
        let mut items = Vec::new();
        if let Some(vault) = &self.vault {
            for (id, cred) in vault.list() {
                let checked = current.iter().any(|r| r == &id);
                items.push(PairingItem {
                    label: cred.display_label(),
                    id,
                    checked,
                    valid: true,
                    has_password: cred.password.as_deref().is_some_and(|p| !p.is_empty()),
                    has_key_passphrase: cred.key_passphrase.as_deref().is_some_and(|p| !p.is_empty()),
                });
            }
        }
        // 失效引用不静默删除：保留并标注，让用户可取消勾选。
        for id in &current {
            if !items.iter().any(|i| &i.id == id) {
                items.push(PairingItem {
                    label: format!("{id}（已失效）"),
                    id: id.clone(),
                    checked: true,
                    valid: false,
                    has_password: false,
                    has_key_passphrase: false,
                });
            }
        }
        let selected = items.iter().position(|i| i.checked).unwrap_or(0);
        self.modal = Some(Modal::CredentialPair(CredentialPairModal {
            host_editor: Box::new(editor),
            items,
            selected,
            error: None,
        }));
        self.force_redraw = true;
    }

    /// 应用多选配对结果并返回主机编辑器。
    pub fn finish_credential_pairing(&mut self, mut pair: CredentialPairModal, confirm: bool) {
        if confirm {
            let checked = pair.checked_ids();
            pair.host_editor.draft.credential_refs = checked.clone();
            pair.host_editor.credential_name = Some(pair.summary());
            // 单选配对且凭证带用户名时做一个显示/兼容同步；多选时不覆盖其它凭证对应的用户名。
            if checked.len() == 1 {
                if let Some(user) = self
                    .vault
                    .as_ref()
                    .and_then(|v| v.get(&checked[0]))
                    .map(|c| c.username.trim().to_string())
                    .filter(|u| !u.is_empty())
                {
                    pair.host_editor.draft.username = user;
                }
            }
        }
        self.modal = Some(Modal::HostEditor(*pair.host_editor));
        self.force_redraw = true;
    }

    /// 从多选配对弹窗打开内联新建凭证。
    pub fn open_new_credential_from_pair(&mut self, mut pair: CredentialPairModal) {
        if self.vault.is_none() {
            pair.error = Some("未启用凭据库，无法新建凭证".to_string());
            self.modal = Some(Modal::CredentialPair(pair));
            return;
        }
        let name = {
            let d = &pair.host_editor.draft;
            if d.name.trim().is_empty() {
                d.host.trim().to_string()
            } else {
                d.name.trim().to_string()
            }
        };
        let username = pair.host_editor.draft.username.clone();
        self.modal = Some(Modal::CredentialEditor(CredentialEditorModal {
            id: None,
            name,
            username,
            password: String::new(),
            key_passphrase: String::new(),
            clear_password: false,
            clear_key_passphrase: false,
            field: 0,
            editing: true,
            error: None,
            return_to: CredentialReturn::HostPairing(Box::new(pair)),
        }));
        self.force_redraw = true;
    }

    /// 激活主机编辑器凭证选择列表里的一项。
    pub fn activate_chooser_item(&mut self, chooser: CredentialChooserModal, idx: usize) {
        let Some(item) = chooser.items.get(idx).cloned() else {
            self.modal = Some(Modal::CredentialChooser(chooser));
            return;
        };
        let mut editor = *chooser.host_editor;
        if chooser.proxy_mode {
            match item.choice {
                CredentialChoice::Use(id) => {
                    let cred = self.vault.as_ref().and_then(|v| v.get(&id)).cloned();
                    editor.draft.proxy_auth_ref = Some(id);
                    editor.proxy_credential_name = cred.map(|c| c.name);
                    editor.error = None;
                    self.modal = Some(Modal::HostEditor(editor));
                }
                CredentialChoice::None => {
                    editor.draft.proxy_auth_ref = None;
                    editor.proxy_credential_name = None;
                    editor.error = None;
                    self.modal = Some(Modal::HostEditor(editor));
                }
                CredentialChoice::New => {
                    editor.error = Some("请先在凭证管理中新建代理凭证".to_string());
                    self.modal = Some(Modal::HostEditor(editor));
                }
            }
            self.force_redraw = true;
            return;
        }
        match item.choice {
            CredentialChoice::Use(id) => {
                let cred = self.vault.as_ref().and_then(|v| v.get(&id)).cloned();
                editor.draft.credential_refs = vec![id];
                if let Some(cred) = cred {
                    let username = cred.username.trim().to_string();
                    if !username.is_empty() {
                        editor.draft.username = username;
                    }
                    editor.credential_name = Some(cred.name.clone());
                }
                editor.error = None;
                self.modal = Some(Modal::HostEditor(editor));
            }
            CredentialChoice::New => {
                if self.vault.is_none() {
                    editor.error = Some("未启用凭据库，无法新建凭证".to_string());
                    self.modal = Some(Modal::HostEditor(editor));
                    return;
                }
                let name = editor.draft.name.trim().to_string();
                self.modal = Some(Modal::CredentialEditor(CredentialEditorModal {
                    id: None,
                    name,
                    username: editor.draft.username.clone(),
                    password: String::new(),
                    key_passphrase: String::new(),
                    clear_password: false,
                    clear_key_passphrase: false,
                    field: 0,
                    editing: true,
                    error: None,
                    return_to: CredentialReturn::HostEditor(Box::new(editor)),
                }));
            }
            CredentialChoice::None => {
                editor.draft.credential_refs.clear();
                editor.credential_name = None;
                editor.error = None;
                self.modal = Some(Modal::HostEditor(editor));
            }
        }
        self.force_redraw = true;
    }

    /// 打开主机编辑器的代理认证凭证选择列表（仅有密码的凭证 + 不使用）。
    pub fn open_proxy_credential_chooser(&mut self, mut editor: HostEditorModal) {
        let mut items = Vec::new();
        let mut selected = 0usize;
        if let Some(vault) = &self.vault {
            let bound = editor.draft.proxy_auth_ref.clone();
            for (idx, (id, cred)) in vault.list().into_iter().enumerate() {
                if cred.password.as_deref().is_none_or(|p| p.is_empty()) {
                    continue;
                }
                if bound.as_deref() == Some(id.as_str()) {
                    selected = items.len();
                    let _ = idx;
                }
                items.push(CredentialChooserItem {
                    label: format!("{}（代理认证）", cred.display_label()),
                    choice: CredentialChoice::Use(id),
                });
            }
        }
        let none_idx = items.len();
        items.push(CredentialChooserItem {
            label: "不使用（需要时交互输入用户名+密码）".to_string(),
            choice: CredentialChoice::None,
        });
        if editor.draft.proxy_auth_ref.is_none() || selected == 0 {
            // 未绑定或未找到绑定时默认选中“不使用”。
            if editor.draft.proxy_auth_ref.as_deref().is_none() {
                selected = none_idx;
            }
        }
        editor.editing = false;
        self.modal = Some(Modal::CredentialChooser(CredentialChooserModal {
            host_editor: Box::new(editor),
            items,
            selected,
            proxy_mode: true,
        }));
        self.force_redraw = true;
    }

    /// 处理 P / 菜单「设置私钥口令」：写入绑定凭证或新建凭据库条目（不再写 host_id 旧条目）。
    pub fn save_key_passphrase(
        &mut self,
        host_id: &str,
        input: String,
        cfg_path: &std::path::Path,
    ) -> Result<(), String> {
        let Some(host) = self.hosts.iter().find(|h| h.id == host_id).cloned() else {
            let msg = "找不到该主机".to_string();
            self.set_status(msg.clone(), StatusKind::Error);
            return Err(msg);
        };
        if self.is_vault_locked() {
            let msg = "凭据库已锁定，请先输入主密码解锁".to_string();
            self.set_status(msg.clone(), StatusKind::Error);
            return Err(msg);
        }
        if self.vault.is_none() {
            let msg = "未启用凭据库，无法保存私钥口令".to_string();
            self.set_status(msg.clone(), StatusKind::Error);
            return Err(msg);
        }
        let mut new_ref: Option<String> = None;
        let result = (|| -> Result<(), String> {
            let vault = self.vault.as_mut().expect("已检查 vault");
            if let Some(cid) =
                host.normalized_credential_refs().into_iter().find(|id| vault.get(id).is_some())
            {
                if let Some(mut cred) = vault.get(&cid).cloned() {
                    cred.key_passphrase = Some(input.clone());
                    vault.set(cid.clone(), cred);
                    return vault.save().map_err(|e| format!("保存凭据失败: {e}"));
                }
            }
            if let Some(rid) = host.key_passphrase_ref.as_ref() {
                if let Some(mut cred) = vault.get(rid).cloned() {
                    cred.key_passphrase = Some(input.clone());
                    vault.set(rid.clone(), cred);
                    return vault.save().map_err(|e| format!("保存凭据失败: {e}"));
                }
            }
            let name = if host.name.trim().is_empty() {
                format!("{} 私钥口令", host.host)
            } else {
                format!("{} 私钥口令", host.name.trim())
            };
            let mut cred = Credential::named(name, host.username.clone());
            cred.key_passphrase = Some(input.clone());
            let id = vault.add_credential(cred);
            vault.save().map_err(|e| format!("保存凭据失败: {e}"))?;
            new_ref = Some(id);
            Ok(())
        })();
        if let Err(msg) = result {
            self.set_status(msg.clone(), StatusKind::Error);
            return Err(msg);
        }
        if let Some(id) = new_ref {
            if let Some(h) = self.hosts.iter_mut().find(|h| h.id == host_id) {
                h.key_passphrase_ref = Some(id);
            }
            if let Err(e) = self.save_config(cfg_path) {
                self.set_status(e.clone(), StatusKind::Error);
                return Err(e);
            }
        }
        self.set_status("私钥口令已保存到凭据库", StatusKind::Success);
        Ok(())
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
            MenuCommand::CloseSession => {
                let target = self.menu_target_session.take().or_else(|| self.active_session().map(|r| r.id));
                if let Some(id) = target {
                    actions.extend(self.request_close_session(id));
                }
            }
            MenuCommand::ClosePane => {
                self.focus_menu_target_pane();
                let _ = self.menu_target_session.take();
                actions.extend(self.request_close_focused_pane());
            }
            MenuCommand::CloseTab => {
                let target = self.menu_target_session.take();
                if let Some(id) = target {
                    actions.extend(self.request_close_tab_for_session(id));
                } else if let Some(pane) = self.menu_target_pane.take() {
                    actions.extend(self.request_close_tab_for_pane(pane));
                } else {
                    actions.extend(self.request_close_current_tab());
                }
            }
            MenuCommand::RenameWorkspace => {
                let workspace = self.menu_target_workspace.take().unwrap_or(self.workspaces.active);
                self.open_rename_workspace_modal(workspace);
            }
            MenuCommand::CloseWorkspace => {
                let workspace = self.menu_target_workspace.take().unwrap_or(self.workspaces.active);
                actions.extend(self.request_close_workspace(workspace));
            }
            MenuCommand::SplitVertical => {
                self.focus_menu_target_pane();
                actions.extend(self.dispatch_window_intent(Intent::WindowSplitVertical));
            }
            MenuCommand::SplitHorizontal => {
                self.focus_menu_target_pane();
                actions.extend(self.dispatch_window_intent(Intent::WindowSplitHorizontal));
            }
            MenuCommand::ToggleSplit => {
                self.focus_menu_target_pane();
                actions.extend(self.dispatch_window_intent(Intent::WindowToggleSplit));
            }
            MenuCommand::LayoutTabbed => {
                self.focus_menu_target_pane();
                actions.extend(self.dispatch_window_intent(Intent::WindowLayoutTabbed));
            }
            MenuCommand::LayoutStacked => {
                self.focus_menu_target_pane();
                actions.extend(self.dispatch_window_intent(Intent::WindowLayoutStacked));
            }
            MenuCommand::ToggleFullscreen => {
                self.focus_menu_target_pane();
                actions.extend(self.dispatch_window_intent(Intent::WindowToggleFullscreen));
            }
            MenuCommand::FocusParent => {
                self.focus_menu_target_pane();
                actions.extend(self.dispatch_window_intent(Intent::WindowFocusParent));
            }
            MenuCommand::Balance => {
                self.focus_menu_target_pane();
                actions.extend(self.dispatch_window_intent(Intent::WindowBalance));
            }
            MenuCommand::MoveLeft => {
                self.focus_menu_target_pane();
                actions.extend(self.dispatch_window_intent(Intent::WindowMoveLeft));
            }
            MenuCommand::MoveRight => {
                self.focus_menu_target_pane();
                actions.extend(self.dispatch_window_intent(Intent::WindowMoveRight));
            }
            MenuCommand::MoveUp => {
                self.focus_menu_target_pane();
                actions.extend(self.dispatch_window_intent(Intent::WindowMoveUp));
            }
            MenuCommand::MoveDown => {
                self.focus_menu_target_pane();
                actions.extend(self.dispatch_window_intent(Intent::WindowMoveDown));
            }
            MenuCommand::Quit => self.request_quit(),
            MenuCommand::ManageSnippets => self.open_snippet_list(),
            MenuCommand::ChangeMasterPassword => self.open_change_master_password(),
            MenuCommand::ExportConfig => self.open_export_config_modal(),
            MenuCommand::ImportConfig => self.open_import_config_modal(),
            MenuCommand::NewHost => actions.push(Action::NewHost),
            MenuCommand::EditHost => actions.push(Action::EditHost),
            MenuCommand::DeleteHost => actions.push(Action::DeleteHost),
            MenuCommand::ImportSshConfig => actions.push(Action::ImportSshConfig),
            MenuCommand::ManageCredentials => actions.push(Action::ManageCredentials),
            MenuCommand::ManageGroups => self.open_group_manager(None),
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
            MenuCommand::Settings => self.open_settings_modal(),
            MenuCommand::ToggleSidebar => {
                self.sidebar_visible = !self.sidebar_visible;
                self.ensure_focus_visible();
                self.force_redraw = true;
            }
            MenuCommand::ToggleSftp => actions.push(Action::ToggleSftp),
            MenuCommand::CycleFocus => self.cycle_focus(),
            MenuCommand::SearchScrollback => self.start_search(),
            MenuCommand::ShowHelp => {
                self.help_scroll = 0;
                self.help_search_active = false;
                self.help_query.clear();
                self.modal = Some(Modal::Help);
            }
            MenuCommand::ShowAbout => {
                self.modal = Some(Modal::Message {
                    title: "关于".to_string(),
                    body: format!(
                        "windterm-tui {} —— 类 WindTerm 的 TUI SSH/SFTP 客户端。",
                        env!("CARGO_PKG_VERSION")
                    ),
                });
            }
            MenuCommand::ManageForwards => self.open_forward_manager(),
            MenuCommand::StartAllForwards => actions.push(Action::ForwardStartAll),
            MenuCommand::StopAllForwards => actions.push(Action::ForwardStopAll),
            MenuCommand::SftpDownload => {
                if let Some(rt) = self.active_sftp() {
                    if let Some(e) = rt.entries.get(rt.selected) {
                        actions.push(Action::SftpDownload { session: rt.session_id, remote: e.path.clone() });
                    }
                }
            }
            MenuCommand::SftpUpload => {
                if let Some(rt) = self.active_sftp() {
                    actions.push(Action::SftpUpload { session: rt.session_id });
                }
            }
            MenuCommand::SftpRename => {
                if let Some(rt) = self.active_sftp() {
                    actions.push(Action::SftpRename { session: rt.session_id });
                }
            }
            MenuCommand::SftpRemove => {
                if let Some(rt) = self.active_sftp() {
                    actions.push(Action::SftpRemove { session: rt.session_id });
                }
            }
            MenuCommand::SftpMkdir => {
                if let Some(rt) = self.active_sftp() {
                    actions.push(Action::SftpMkdir { session: rt.session_id });
                }
            }
            MenuCommand::SftpRefresh => {
                if let Some(rt) = self.active_sftp() {
                    actions.push(Action::SftpRefresh { session: rt.session_id });
                }
            }
            MenuCommand::SftpToggleHidden => {
                let session = if let Some(rt) = self.active_sftp_mut() {
                    rt.show_hidden = !rt.show_hidden;
                    rt.session_id
                } else {
                    return actions;
                };
                actions.push(Action::SftpRefresh { session });
            }
        }
        self.menu_target_session = None;
        self.menu_target_pane = None;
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
        self.mouse_drag_pos = None;
        self.last_drag_activity = None;
        self.open_context_menu(MenuKind::HostContext, col, row);
    }

    /// 右键或 Ctrl+单击 SFTP 行：选中该行并打开上下文菜单。
    fn open_sftp_context_menu(&mut self, idx: usize, col: u16, row: u16) {
        if let Some(rt) = self.active_sftp_mut() {
            rt.selected = idx;
        }
        self.focus = Focus::Sftp;
        self.mouse_anchor = None;
        self.mouse_drag_pos = None;
        self.last_drag_activity = None;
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
                self.touch_activity();
                let mut actions = Vec::new();
                if let Some(rec) = self.active_session().filter(|r| r.is_connected()) {
                    let mode = rec.term.mode();
                    let bytes = crate::keys::encode_paste_for_mode(&text, &mode);
                    actions.push(Action::SendInput { session: rec.id, bytes });
                }
                actions
            }
            Event::FocusLost => {
                // 终端失焦通常收不到鼠标 Up：立即结束拖动，保留已选的文本；分割拖动恢复原比例。
                let _ = self.finish_interrupted_drag(false);
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// 处理鼠标事件。
    pub fn handle_mouse(&mut self, m: MouseEvent) -> Vec<Action> {
        self.handle_mouse_at(m, Instant::now())
    }

    /// 处理鼠标事件（可注入当前时间，供滚轮手势合并测试使用）。
    pub fn handle_mouse_at(&mut self, m: MouseEvent, now: Instant) -> Vec<Action> {
        self.reconcile_active_session_focus();
        // R7：任意鼠标输入刷新空闲自动锁定计时。
        self.touch_activity();
        self.touch_credential_manager_activity();
        // 滚轮事件走手势合并状态机（终端 / 弹窗列表 / 侧栏 / SFTP）。
        if matches!(m.kind, MouseEventKind::ScrollUp | MouseEventKind::ScrollDown) {
            return self.handle_wheel_scroll(m, now);
        }
        // 任意非滚轮鼠标事件结束当前滚轮手势并应用累计批次。
        self.interrupt_wheel();
        // 新的鼠标按下清除旧的 URL 点击候选（抬起/拖动时保留）。
        if matches!(m.kind, MouseEventKind::Down(_)) {
            self.url_press = None;
        }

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
                if let Some(ws_id) = self.hit_test_workspace_chip(m.column, m.row) {
                    self.open_workspace_context_menu(ws_id, m.column, m.row);
                } else if let Some((cid, index)) = self.hit_test_stack_title_item(m.column, m.row) {
                    if self.select_stack_title_item(cid, index) {
                        if let Some(pane) = self.focused_pane {
                            let session_id =
                                self.active_workspace().panes.get(&pane).and_then(|p| p.session_id);
                            self.open_pane_context_menu(pane, session_id, m.column, m.row);
                        }
                    }
                } else if let Some(hit) = self.hit_test_session_chip(m.column, m.row) {
                    self.open_session_context_menu(hit.session_id, m.column, m.row);
                } else if let Some(idx) = self.hit_test_host(m.column, m.row) {
                    self.open_host_context_menu(idx, m.column, m.row);
                } else if let Some(idx) = self.hit_test_sftp(m.column, m.row) {
                    self.open_sftp_context_menu(idx, m.column, m.row);
                } else if let Some(pane) = self.hit_test_pane(m.column, m.row) {
                    let session_id = self.active_workspace().panes.get(&pane).and_then(|p| p.session_id);
                    self.open_pane_context_menu(pane, session_id, m.column, m.row);
                } else if self.hit_test_split_handle(m.column, m.row).is_some() {
                    if let Some(sid) = self
                        .focused_pane
                        .and_then(|p| self.active_workspace().panes.get(&p))
                        .and_then(|p| p.session_id)
                        .or_else(|| self.active_session().map(|r| r.id))
                    {
                        self.open_session_context_menu(sid, m.column, m.row);
                    }
                }
            }
            MouseEventKind::Down(MouseButton::Middle) => {
                // 终端区域中键粘贴（模态/菜单已在上方拦截，不会穿透）。
                let pos = Position::new(m.column, m.row);
                if self.layout.terminal.contains(pos) {
                    if let Some(pane) = self.hit_test_pane(m.column, m.row) {
                        self.focus_pane(pane, false);
                    }
                    self.focus = Focus::Terminal;
                    self.deactivate_filter_input();
                    actions.push(Action::PastePrimary);
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                // 终端区域：点击定位、拖动选择文本。
                self.mouse_anchor = None;
                self.mouse_drag_pos = None;
                self.last_drag_activity = None;
                if let Some(kind) = self.hit_test_menu_bar(m.column, m.row) {
                    // 点击顶部菜单条：打开下拉菜单。
                    self.open_bar_menu(kind);
                    return actions;
                }
                if let Some(ws_id) = self.hit_test_workspace_chip(m.column, m.row) {
                    if m.modifiers.contains(KeyModifiers::CONTROL) {
                        self.open_workspace_context_menu(ws_id, m.column, m.row);
                        return actions;
                    }
                    self.switch_workspace(ws_id);
                    if self.sftp_visible
                        && self.active_session().is_some_and(|r| r.is_connected())
                        && self.active_session().is_some_and(|r| !self.sftp_runtimes.contains_key(&r.id))
                    {
                        actions.push(Action::ReloadSftpForActive);
                    }
                    return actions;
                }
                if let Some(hit) = self.hit_test_session_chip(m.column, m.row) {
                    let pos = Position::new(m.column, m.row);
                    let tab = self.tab_entries().get(hit.index).cloned();
                    if m.modifiers.contains(KeyModifiers::CONTROL) {
                        if hit.session_id != 0 {
                            self.open_session_context_menu(hit.session_id, m.column, m.row);
                        } else if let Some(tab) = tab {
                            self.focus_pane(tab.pane, false);
                        }
                        return actions;
                    }
                    if hit.close_rect.contains(pos) {
                        if hit.session_id == 0 {
                            if let Some(tab) = tab {
                                actions.extend(self.request_close_tab_for_pane(tab.pane));
                            }
                        } else {
                            actions.extend(self.request_close_tab_for_session(hit.session_id));
                        }
                        return actions;
                    }
                    if hit.session_id == 0 {
                        let _ = self.activate_tab_index(hit.index);
                    } else {
                        let need_sftp = self.activate_session_by_id(hit.session_id);
                        if need_sftp {
                            actions.push(Action::ReloadSftpForActive);
                        }
                    }
                    return actions;
                }
                // Stacked/嵌套 Tabbed 标题子项：切换 active 并聚焦到该子项的可见叶子。
                if let Some((cid, index)) = self.hit_test_stack_title_item(m.column, m.row) {
                    let before = self.active_session().map(|r| r.id);
                    if self.select_stack_title_item(cid, index)
                        && self.sftp_visible
                        && self.active_session().is_some_and(|r| Some(r.id) != before && r.is_connected())
                        && self.active_session().is_some_and(|r| !self.sftp_runtimes.contains_key(&r.id))
                    {
                        actions.push(Action::ReloadSftpForActive);
                    }
                    return actions;
                }
                // 分割线：拖拽实时调整，双击 1:1。
                if let Some((cid, orient)) = self.hit_test_split_handle(m.column, m.row) {
                    let double = matches!(
                        self.last_split_click,
                        Some((prev_cid, prev_at))
                            if prev_cid == cid && now.duration_since(prev_at) <= self.double_click_window
                    );
                    if double {
                        self.last_split_click = None;
                        self.active_workspace_mut().set_ratio(cid, 0.5);
                        self.set_status("分割线已设为 1:1", StatusKind::Info);
                        self.force_redraw = true;
                        return actions;
                    }
                    self.last_split_click = Some((cid, now));
                    if let Some(ws) = self.workspaces.workspaces.get(&self.workspaces.active) {
                        if let Some(Container::Split { ratio, .. }) = ws.container(cid) {
                            let area = self
                                .layout
                                .split_areas
                                .iter()
                                .find(|(c, _)| *c == cid)
                                .map(|(_, r)| *r)
                                .unwrap_or(self.layout.terminal);
                            self.split_drag = Some(SplitDragState {
                                container: cid,
                                orient,
                                area,
                                origin: if orient == Orient::Horizontal { m.column } else { m.row },
                                original_ratio: *ratio,
                            });
                            self.mouse_drag_pos = Some((m.column, m.row));
                            self.last_drag_activity = Some(now);
                        }
                    }
                    return actions;
                }
                // 认证失败占位页：点击 p/R 行复用键盘 p/R 语义；非认证失败页不产生命中区。
                if let Some(hit) = self.hit_test_placeholder_action(m.column, m.row) {
                    let still_auth_failure = self.record_by_id(hit.session_id).is_some_and(|rec| {
                        rec.state == SessionState::Failed
                            && rec.auth_failure_kind.is_some()
                            && rec.term.is_empty()
                    });
                    if still_auth_failure && self.focus_session_for_placeholder_action(hit.session_id) {
                        match hit.action {
                            PlaceholderAction::AuthRecovery => {
                                let _ = self.trigger_auth_failure_p();
                            }
                            PlaceholderAction::Reconnect => {
                                actions.extend(self.dispatch_intent(Intent::Reconnect));
                            }
                        }
                    }
                    return actions;
                }
                // 点击终端 Pane：只切换焦点，不改变 Command/Terminal 模式；
                // 同格双击在占位页触发连接，在已连接会话中选中所在词。
                if let Some(pane) = self.hit_test_pane(m.column, m.row) {
                    let before = self.active_session().map(|r| r.id);
                    self.focus_pane(pane, false);
                    if self.sftp_visible
                        && self.active_session().is_some_and(|r| Some(r.id) != before && r.is_connected())
                        && self.active_session().is_some_and(|r| !self.sftp_runtimes.contains_key(&r.id))
                    {
                        actions.push(Action::ReloadSftpForActive);
                    }
                    let cell = self.terminal_cell(&m);
                    let double = cell.is_some_and(|(col, row)| {
                        matches!(
                            self.last_terminal_click,
                            Some((prev, c, r, at))
                                if prev == pane
                                    && c == col
                                    && r == row
                                    && now.duration_since(at) <= self.double_click_window
                        )
                    });
                    self.last_pane_click = if double { None } else { Some((pane, now)) };
                    self.last_terminal_click =
                        if double { None } else { cell.map(|(col, row)| (pane, col, row, now)) };
                    if double {
                        let pane_rec = self.active_workspace().panes.get(&pane).cloned();
                        if let Some(p) = pane_rec {
                            if p.session_id.is_none() {
                                self.mouse_anchor = None;
                                self.mouse_drag_pos = None;
                                self.last_drag_activity = None;
                                actions.extend(self.connect_placeholder_pane(pane));
                                return actions;
                            }
                        }
                        // 已在连接会话中：优先双击选词（不触发占位页连接）。
                        if let Some((col, row)) = cell {
                            if let Some(rec) =
                                self.active_session_mut().filter(|rec| rec.state == SessionState::Connected)
                            {
                                rec.term.select_word_at(col, row);
                            }
                        }
                        self.mouse_anchor = None;
                        self.mouse_drag_pos = None;
                        self.last_drag_activity = None;
                        self.force_redraw = true;
                        return actions;
                    }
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
                    self.deactivate_filter_input();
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
                    if let Some(rt) = self.active_sftp_mut() {
                        rt.selected = idx;
                    }
                    self.focus = Focus::Sftp;
                    self.deactivate_filter_input();
                } else if self.layout.terminal.contains(Position::new(m.column, m.row)) {
                    self.focus = Focus::Terminal;
                    self.deactivate_filter_input();
                    // 单击清空旧选区，拖动时再建立新选区。
                    self.mouse_anchor = self.terminal_cell(&m);
                    if self.mouse_anchor.is_some() {
                        self.mouse_drag_pos = Some((m.column, m.row));
                        self.last_drag_activity = Some(now);
                    }
                    if let Some(s) = self.active_session_mut() {
                        s.term.clear_selection();
                    }
                    // R11：命令模式终端区域 Ctrl+左键按下时记录是否命中 URL。
                    // 若释放前未拖动则打开；拖动则保持拖选（不触发打开）。
                    if m.modifiers.contains(KeyModifiers::CONTROL) && self.mode == Mode::Command {
                        if let Some((col, row)) = self.terminal_cell(&m) {
                            if let Some(url) = self.url_at_viewport_cell(col, row) {
                                self.url_press = Some(PendingUrlClick { url, col, row, dragged: false });
                            }
                        }
                    }
                    self.force_redraw = true;
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if let Some(drag) = self.split_drag {
                    let total = match drag.orient {
                        Orient::Horizontal => drag.area.width.max(1) as f32,
                        Orient::Vertical => drag.area.height.max(1) as f32,
                    };
                    let now_pos = if drag.orient == Orient::Horizontal { m.column } else { m.row };
                    let delta = (now_pos as i32 - drag.origin as i32) as f32 / total;
                    let ratio = crate::workspace::normalize_ratio(drag.original_ratio + delta);
                    self.active_workspace_mut().set_ratio(drag.container, ratio);
                    self.mouse_drag_pos = Some((m.column, m.row));
                    self.last_drag_activity = Some(now);
                    self.force_redraw = true;
                    return actions;
                }
                if let Some(p) = self.url_press.as_mut() {
                    p.dragged = true;
                }
                if self.mouse_anchor.is_none() {
                    return actions;
                }
                // 拖动选择：从按下位置拖到当前位置（上下越界钳制到边缘，tick 自动滚屏）。
                let Some((col, row)) = self.terminal_drag_cell(&m) else {
                    // 横向拖出终端区域时停止自动滚动，但保留已建立的选区。
                    self.mouse_drag_pos = None;
                    return actions;
                };
                let anchor = self.mouse_anchor.unwrap_or((col, row));
                self.mouse_anchor = Some(anchor);
                self.mouse_drag_pos = Some((m.column, m.row));
                self.last_drag_activity = Some(now);
                if let Some(s) = self.active_session_mut() {
                    s.term.start_selection(anchor.0, anchor.1);
                    s.term.update_selection(col, row);
                }
                self.force_redraw = true;
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if self.split_drag.take().is_some() {
                    self.mouse_drag_pos = None;
                    self.last_drag_activity = None;
                    self.force_redraw = true;
                    return actions;
                }
                self.mouse_anchor = None;
                self.mouse_drag_pos = None;
                self.last_drag_activity = None;
                if let Some(s) = self.active_session_mut() {
                    s.term.end_selection();
                }
                if let Some(pending) = self.url_press.take() {
                    let same_cell =
                        self.terminal_cell(&m).is_some_and(|(c, r)| c == pending.col && r == pending.row);
                    if !pending.dragged && same_cell && self.mode == Mode::Command {
                        actions.push(Action::OpenUrl { url: pending.url });
                    }
                }
                self.force_redraw = true;
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {}
            MouseEventKind::ScrollLeft | MouseEventKind::ScrollRight => {}
            _ => {}
        }
        actions
    }

    /// 滚轮事件当前命中的目标区域。
    fn wheel_target_for(&self, m: &MouseEvent) -> WheelTarget {
        if self.modal.is_some() {
            return WheelTarget::Modal;
        }
        if self.menu.is_some() {
            return WheelTarget::Ignore;
        }
        let pos = Position::new(m.column, m.row);
        if self.layout.terminal.contains(pos) {
            WheelTarget::Terminal
        } else if self.layout.sidebar.is_some_and(|r| r.contains(pos)) {
            WheelTarget::Sidebar
        } else if self.layout.sftp.is_some_and(|r| r.contains(pos)) {
            WheelTarget::Sftp
        } else {
            WheelTarget::Ignore
        }
    }

    /// 处理单个滚轮事件：累计到手势合并器，并在方向翻转 / 手势结束时应用批次。
    fn handle_wheel_scroll(&mut self, m: MouseEvent, now: Instant) -> Vec<Action> {
        let target = self.wheel_target_for(&m);
        if target == WheelTarget::Ignore {
            // 滚到无效区域：结束旧手势并应用累计批次。
            self.interrupt_wheel();
            return Vec::new();
        }
        // 鼠标从一个区域滚到另一个区域：旧手势立即结束，新区域开启新手势。
        if self.wheel_reducer.is_pending() && self.wheel_target != Some(target) {
            self.interrupt_wheel();
        }
        let direction = if matches!(m.kind, MouseEventKind::ScrollUp) {
            WheelDirection::Up
        } else {
            WheelDirection::Down
        };
        let batches = self.wheel_reducer.push(direction, now);
        for batch in batches {
            let old_target = self.wheel_target.take();
            self.apply_wheel_batch(batch, old_target);
        }
        if self.wheel_reducer.is_pending() {
            self.wheel_target = Some(target);
        }
        if target == WheelTarget::Terminal {
            vec![Action::None]
        } else {
            Vec::new()
        }
    }

    /// 结束当前滚轮手势并立即应用累计批次（按键 / 非滚轮鼠标事件）。
    fn interrupt_wheel(&mut self) {
        let target = self.wheel_target.take();
        if let Some(batch) = self.wheel_reducer.interrupt() {
            self.apply_wheel_batch(batch, target);
        }
    }

    /// 主循环 tick 调用：静默窗口到点则应用累计滚轮批次；返回是否发生了滚动。
    pub fn poll_wheel(&mut self, now: Instant) -> bool {
        if let Some(batch) = self.wheel_reducer.flush_due(now) {
            let target = self.wheel_target.take();
            self.apply_wheel_batch(batch, target);
            true
        } else {
            false
        }
    }

    /// 把一批滚轮步数应用到对应区域。
    fn apply_wheel_batch(&mut self, batch: WheelBatch, target: Option<WheelTarget>) {
        let target = target.unwrap_or(WheelTarget::Terminal);
        let lines = batch.lines(self.wheel_scroll_lines.max(1));
        match target {
            WheelTarget::Terminal => {
                if lines != 0 {
                    if let Some(rec) = self.active_session_mut() {
                        rec.term.scroll_display(lines);
                        self.force_redraw = true;
                    }
                }
            }
            WheelTarget::Modal => {
                if self.apply_modal_wheel(batch.direction, batch.steps) {
                    self.force_redraw = true;
                }
            }
            WheelTarget::Sidebar => {
                let delta = match batch.direction {
                    WheelDirection::Up => -(batch.steps as isize),
                    WheelDirection::Down => batch.steps as isize,
                };
                self.sidebar_move_selection(delta);
            }
            WheelTarget::Sftp => {
                let delta = match batch.direction {
                    WheelDirection::Up => -(batch.steps as isize),
                    WheelDirection::Down => batch.steps as isize,
                };
                self.sftp_move_selection(delta);
            }
            WheelTarget::Ignore => {}
        }
    }

    /// 弹窗列表 / 表单字段 / 帮助的滚轮处理。
    ///
    /// 列表移动 `selected`，表单移动当前 `field`；Help/QuickHelp 按行滚动，
    /// 其余无列表/无可滚内容的弹窗返回 `false`（事件仍已被模态框吞掉）。
    fn apply_modal_wheel(&mut self, direction: WheelDirection, steps: u32) -> bool {
        let delta = match direction {
            WheelDirection::Up => -(steps as isize),
            WheelDirection::Down => steps as isize,
        };
        let move_sel = |selected: &mut usize, len: usize, delta: isize| -> bool {
            if len == 0 {
                return false;
            }
            let cur = (*selected).min(len - 1);
            let next = (cur as isize + delta).clamp(0, len as isize - 1) as usize;
            if next != cur || *selected != cur {
                *selected = next;
                true
            } else {
                false
            }
        };
        let move_field = |field: &mut usize, len: usize, delta: isize| -> bool {
            if len == 0 {
                return false;
            }
            let cur = (*field).min(len - 1);
            let next = (cur as isize + delta).clamp(0, len as isize - 1) as usize;
            if next != cur || *field != cur {
                *field = next;
                true
            } else {
                false
            }
        };

        let Some(mut modal) = self.modal.take() else { return false };
        let moved = match &mut modal {
            Modal::HostPicker(p) => {
                let before = p.selected;
                self.host_picker_move_selection(p, delta);
                p.selected != before
            }
            Modal::Credentials(c) => move_sel(&mut c.selected, c.items.len(), delta),
            Modal::LoginCredentialChooser(c) => move_sel(&mut c.selected, c.items.len(), delta),
            Modal::AuthRecovery(m) => {
                let len = m.options().len();
                move_sel(&mut m.selected, len, delta)
            }
            Modal::HostEditor(h) => move_field(&mut h.field, HOST_FIELDS.len(), delta),
            Modal::CredentialManager(m) => move_sel(&mut m.selected, m.entries.len(), delta),
            Modal::CredentialEditor(e) => {
                let len = e.field_count();
                move_field(&mut e.field, len, delta)
            }
            Modal::CredentialChooser(c) => move_sel(&mut c.selected, c.items.len(), delta),
            Modal::CredentialEditChooser(c) => move_sel(&mut c.selected, c.items.len(), delta),
            Modal::CredentialPair(p) => move_sel(&mut p.selected, p.items.len(), delta),
            Modal::GroupManager(m) => {
                let len = self.group_rows().len();
                move_sel(&mut m.selected, len, delta)
            }
            Modal::GroupNameEditor(e) => move_field(&mut e.field, 2, delta),
            Modal::GroupChooser(c) => move_sel(&mut c.selected, c.items.len(), delta),
            Modal::GroupAssign(a) => move_sel(&mut a.selected, a.checked.len(), delta),
            Modal::ColorPicker(p) => move_sel(&mut p.selected, p.items.len(), delta),
            Modal::Settings(s) => {
                if s.editing {
                    false
                } else {
                    move_sel(&mut s.selected, setting_defs(s.category).len(), delta)
                }
            }
            Modal::JumpChooser(c) => move_sel(&mut c.selected, c.items.len(), delta),
            Modal::ProxyAuth(p) => move_field(&mut p.field, 2, delta),
            Modal::PortForward(m) => move_sel(&mut m.selected, self.forwards.rules.len(), delta),
            Modal::PortForwardEditor(e) => move_field(&mut e.field, FORWARD_FIELDS.len(), delta),
            Modal::ForwardHostChooser(c) => move_sel(&mut c.selected, self.hosts.len(), delta),
            Modal::LocalBrowser(lb) => {
                let visible = lb.filtered_indices();
                if visible.is_empty() {
                    false
                } else {
                    let cur_pos = visible.iter().position(|&i| i == lb.selected).unwrap_or(0) as isize;
                    let next_pos = (cur_pos + delta).clamp(0, visible.len() as isize - 1) as usize;
                    let next = visible[next_pos];
                    if next != lb.selected {
                        lb.selected = next;
                        true
                    } else {
                        false
                    }
                }
            }
            Modal::UrlChooser(c) => move_sel(&mut c.selected, c.urls.len(), delta),
            Modal::Snippets(m) => move_sel(&mut m.selected, self.config.snippets.len(), delta),
            Modal::SnippetEditor(e) => move_field(&mut e.field, SNIPPET_FIELDS.len(), delta),
            Modal::HostKeyConfirm(m) => move_sel(&mut m.selected, 2, delta),
            Modal::ChangeMasterPassword(m) => move_field(&mut m.field, 3, delta),
            Modal::ExportConfig(m) => move_field(&mut m.field, 3, delta),
            Modal::ImportConfig(m) => move_field(&mut m.field, 2, delta),
            Modal::Help | Modal::QuickHelp => {
                let before = self.help_scroll;
                let max = self.help_max_scroll;
                if delta < 0 {
                    self.help_scroll = self.help_scroll.saturating_sub((-delta) as usize);
                } else {
                    self.help_scroll = self.help_scroll.saturating_add(delta as usize).min(max);
                }
                self.help_scroll != before
            }
            Modal::MasterPassword(_)
            | Modal::PlaintextVerify(_)
            | Modal::Confirm(_)
            | Modal::TextInput(_)
            | Modal::OverwriteConfirm(_)
            | Modal::Locked(_)
            | Modal::Message { .. } => false,
        };
        self.modal = Some(modal);
        moved
    }

    // ---- R12 响铃 --------------------------------------------------------

    /// 每帧 / tick 消费所有会话的响铃标志。
    ///
    /// `bell_enabled=true` 时状态栏以 Info 显示“🔔 响铃”，1 秒内节流合并；
    /// `bell_enabled=false` 时只消费不显示；始终不发声。返回本 tick 是否显示了提示。
    pub fn poll_bell(&mut self, now: Instant) -> bool {
        let mut rang = false;
        for rec in &mut self.sessions {
            if rec.term.take_bell() {
                rang = true;
            }
        }
        if !rang || !self.bell_enabled {
            return false;
        }
        let show = match self.bell_last_shown {
            Some(last) => now.saturating_duration_since(last) >= Duration::from_secs(1),
            None => true,
        };
        if show {
            self.bell_last_shown = Some(now);
            self.set_status("🔔 响铃", StatusKind::Info);
            self.force_redraw = true;
        }
        show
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

    /// 点击模态框外是否应忽略（必须输入秘密/确认密钥或正在受保护编辑的弹窗）。
    ///
    /// `Confirm` 不在此列：点外按 Esc 语义取消，不执行破坏性动作。
    fn modal_outside_close_ignored(&self) -> bool {
        match &self.modal {
            Some(
                Modal::MasterPassword(_)
                | Modal::Locked(_)
                | Modal::PlaintextVerify(_)
                | Modal::HostKeyConfirm(_)
                | Modal::ChangeMasterPassword(_)
                | Modal::ExportConfig(_)
                | Modal::ImportConfig(_)
                | Modal::ProxyAuth(_)
                | Modal::CredentialEditor(_)
                | Modal::HostEditor(_)
                | Modal::PortForwardEditor(_)
                | Modal::SnippetEditor(_)
                | Modal::GroupNameEditor(_),
            ) => true,
            Some(Modal::TextInput(t)) => matches!(
                t.target,
                TextTarget::ManualPassword { .. }
                    | TextTarget::PreConnectSecret { .. }
                    | TextTarget::AuthFailureSecret { .. }
                    | TextTarget::SetHostKeyPassphrase { .. }
            ),
            _ => false,
        }
    }

    /// 模态框打开时的鼠标处理。
    ///
    /// * 左键：按钮/行执行对应点击语义；点击模态框外默认不穿透也不关闭，
    ///   `modal_click_outside_closes=true` 时按 Esc 语义关闭/取消；
    /// * 右键：在模态框矩形内严格复用该弹窗的 Esc 语义（永不执行确认）。
    fn handle_modal_mouse(&mut self, m: MouseEvent) -> Vec<Action> {
        if !matches!(m.kind, MouseEventKind::ScrollUp | MouseEventKind::ScrollDown) {
            self.url_press = None;
        }
        let mut actions = Vec::new();
        let pos = Position::new(m.column, m.row);
        let Some(ml) = self.layout.modal.clone() else {
            return actions;
        };
        let esc = || KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);

        if matches!(m.kind, MouseEventKind::Down(MouseButton::Right)) {
            if ml.rect.contains(pos) {
                return self.handle_modal_key(esc());
            }
            return actions;
        }
        if !matches!(m.kind, MouseEventKind::Down(MouseButton::Left)) {
            return actions;
        }

        let button_hit = ml.buttons.iter().find(|(r, _)| r.contains(pos)).copied();
        let row_hit = ml.rows.iter().find(|(r, _)| r.contains(pos)).copied();
        let button = button_hit.map(|(_, b)| b);
        let row = row_hit.map(|(_, i)| i);
        if button.is_none() && row.is_none() {
            // 空白或模态框外：不穿透到底层界面。开启“点外关闭”时按 Esc 语义，
            // 但必须输入秘密/确认密钥的弹窗与自带文本编辑态的弹窗按策略保留。
            if !ml.rect.contains(pos)
                && self.config.general.modal_click_outside_closes
                && !self.modal_outside_close_ignored()
            {
                return self.handle_modal_key(esc());
            }
            return actions;
        }
        let Some(modal) = self.modal.take() else {
            return actions;
        };
        match modal {
            Modal::MasterPassword(mut m) => {
                if let Some((rect, 0)) = row_hit {
                    let column = pos.x.saturating_sub(rect.x) as usize;
                    m.cursor = input_cursor_for_column(&m.input, column, true);
                }
                self.modal = Some(Modal::MasterPassword(m));
            }
            Modal::Confirm(c) => match button {
                Some(ModalButton::Confirm) => {
                    if matches!(c.action, ConfirmAction::Quit) {
                        self.quit = true;
                    }
                    actions.push(Action::ConfirmAction(c.action));
                }
                Some(ModalButton::Cancel | ModalButton::Close) => {
                    self.clear_pending_confirm(&c.action);
                    if let ConfirmAction::UpdateVaultPassword { session_id, .. } = c.action {
                        actions.push(Action::RetrySessionNow { session_id });
                    }
                }
                Some(_) => {
                    self.modal = Some(Modal::Confirm(c));
                }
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
                        _ => {
                            self.modal = Some(Modal::Credentials(c));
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
                        ModalButton::Confirm => match self.validate_host_draft(&h.draft, h.is_new) {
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
                        _ => {
                            self.modal = Some(Modal::HostEditor(h));
                        }
                    }
                } else if let Some(idx) = row {
                    if idx == HOST_CREDENTIAL_FIELD {
                        // 点击「登录凭证」字段：打开多选配对弹窗。
                        h.field = idx;
                        h.editing = false;
                        self.open_credential_pairing(h);
                    } else if idx == HOST_COLOR_FIELD {
                        h.field = idx;
                        h.editing = false;
                        self.open_host_color_picker(h);
                    } else if idx == HOST_GROUP_FIELD {
                        h.field = idx;
                        h.editing = false;
                        self.open_group_chooser(h);
                    } else if idx == HOST_JUMP_FIELD {
                        // 点击「跳板机」字段：直接打开跳板机选择列表。
                        h.field = idx;
                        h.editing = false;
                        self.open_jump_chooser(h);
                    } else if idx == HOST_PROXY_CRED_FIELD {
                        // 点击「代理凭证」字段：直接打开代理凭证选择列表。
                        h.field = idx;
                        h.editing = false;
                        self.open_proxy_credential_chooser(h);
                    } else if idx < HOST_FIELDS.len() {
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
            Modal::CredentialManager(mut m) => {
                if let Some(b) = button {
                    match b {
                        ModalButton::New => self.open_credential_editor_from_manager(None),
                        ModalButton::Edit => {
                            let id = m.entries.get(m.selected).map(|r| r.id.clone());
                            if let Some(id) = id {
                                self.open_credential_editor_from_manager(Some(id));
                            } else {
                                m.error = Some("没有可编辑的凭证".to_string());
                                self.modal = Some(Modal::CredentialManager(m));
                            }
                        }
                        ModalButton::Delete => {
                            if let Some(row) = m.entries.get(m.selected).cloned() {
                                if let Some(msg) = self.credential_delete_blocked_message(&row.id) {
                                    m.error = Some(msg);
                                } else {
                                    m.error = None;
                                    m.delete_target = Some(row.id);
                                }
                            }
                            self.modal = Some(Modal::CredentialManager(m));
                        }
                        ModalButton::Confirm => {
                            if let Some(id) = m.delete_target.clone() {
                                actions.push(Action::DeleteCredential { id });
                            } else {
                                self.modal = Some(Modal::CredentialManager(m));
                            }
                        }
                        ModalButton::Cancel => {
                            if m.delete_target.is_some() {
                                m.delete_target = None;
                                m.error = None;
                                self.modal = Some(Modal::CredentialManager(m));
                            }
                        }
                        ModalButton::Toggle => {
                            self.modal = Some(Modal::CredentialManager(m));
                            self.request_credential_plaintext_toggle();
                        }
                        ModalButton::Close => {
                            self.clear_plaintext_render_state();
                        }
                        _ => {
                            self.modal = Some(Modal::CredentialManager(m));
                        }
                    }
                } else if let Some(idx) = row {
                    if idx < m.entries.len() {
                        m.selected = idx;
                        m.error = None;
                        self.modal = Some(Modal::CredentialManager(m));
                    } else {
                        self.modal = Some(Modal::CredentialManager(m));
                    }
                } else {
                    self.modal = Some(Modal::CredentialManager(m));
                }
            }
            Modal::PlaintextVerify(mut v) => {
                if let Some(b) = button {
                    match b {
                        ModalButton::Confirm => {
                            if v.verifying {
                                self.modal = Some(Modal::PlaintextVerify(v));
                            } else {
                                let pw = std::mem::replace(&mut v.input, Zeroizing::new(String::new()));
                                self.modal = Some(Modal::PlaintextVerify(v));
                                if pw.is_empty() {
                                    if let Some(Modal::PlaintextVerify(v)) = self.modal.as_mut() {
                                        v.error = Some("请输入主密码".to_string());
                                    }
                                } else if let Err(e) = self.start_plaintext_verification(pw) {
                                    if let Some(Modal::PlaintextVerify(v)) = self.modal.as_mut() {
                                        v.error = Some(e);
                                    }
                                }
                            }
                        }
                        ModalButton::Cancel | ModalButton::Close => {
                            let id = self.plaintext_pending_id.take();
                            self.plaintext_verify_rx = None;
                            self.open_credential_manager_selected(id.as_deref());
                        }
                        _ => self.modal = Some(Modal::PlaintextVerify(v)),
                    }
                } else {
                    self.modal = Some(Modal::PlaintextVerify(v));
                }
            }
            Modal::CredentialEditor(mut e) => {
                if let Some(b) = button {
                    match b {
                        ModalButton::Confirm => match self.validate_credential_editor(&e) {
                            Ok(()) => {
                                actions.push(Action::SaveCredential { editor: Box::new(e) });
                            }
                            Err(msg) => {
                                e.error = Some(msg);
                                e.editing = false;
                                self.modal = Some(Modal::CredentialEditor(e));
                            }
                        },
                        ModalButton::Cancel | ModalButton::Close => {
                            self.return_from_credential_editor(e.return_to);
                        }
                        _ => {
                            self.modal = Some(Modal::CredentialEditor(e));
                        }
                    }
                } else if let Some(idx) = row {
                    if idx < e.field_count() {
                        e.field = idx;
                        e.editing = false;
                        self.modal = Some(Modal::CredentialEditor(e));
                    } else {
                        self.modal = Some(Modal::CredentialEditor(e));
                    }
                } else {
                    self.modal = Some(Modal::CredentialEditor(e));
                }
            }
            Modal::CredentialEditChooser(c) => {
                if let Some(b) = button {
                    match b {
                        ModalButton::Cancel | ModalButton::Close => {}
                        _ => self.modal = Some(Modal::CredentialEditChooser(c)),
                    }
                } else if let Some(idx) = row {
                    if let Some(item) = c.items.get(idx) {
                        let cred_id = item.id.clone();
                        let host_id = c.host_id.clone();
                        self.open_host_password_editor_for_credential(&host_id, &cred_id);
                    } else {
                        self.modal = Some(Modal::CredentialEditChooser(c));
                    }
                } else {
                    self.modal = Some(Modal::CredentialEditChooser(c));
                }
            }
            Modal::LoginCredentialChooser(c) => {
                if let Some(b) = button {
                    match b {
                        ModalButton::Cancel | ModalButton::Close => {}
                        _ => self.modal = Some(Modal::LoginCredentialChooser(c)),
                    }
                } else if let Some(idx) = row {
                    if let Some(item) = c.items.get(idx) {
                        actions.push(Action::ConfirmLoginCredential {
                            origin: c.origin.clone(),
                            credential_id: item.credential_id.clone(),
                        });
                    } else {
                        self.modal = Some(Modal::LoginCredentialChooser(c));
                    }
                } else {
                    self.modal = Some(Modal::LoginCredentialChooser(c));
                }
            }
            Modal::Settings(mut s) => {
                if let Some(b) = button {
                    match b {
                        ModalButton::Toggle => {
                            let defs = setting_defs(s.category);
                            if let Some(def) = defs.get(s.selected).copied() {
                                self.modal = Some(Modal::Confirm(ConfirmModal {
                                    message: format!("恢复设置项 “{}” 的默认值？", def.label),
                                    action: ConfirmAction::ResetSetting {
                                        category: s.category,
                                        index: s.selected,
                                        whole_category: false,
                                    },
                                }));
                            } else {
                                self.modal = Some(Modal::Settings(s));
                            }
                        }
                        ModalButton::Delete => {
                            self.modal = Some(Modal::Confirm(ConfirmModal {
                                message: format!(
                                    "恢复分类 “{}” 的全部默认值？不会改动主机/凭据/转发或其它分类。",
                                    SETTING_CATEGORIES.get(s.category).copied().unwrap_or("")
                                ),
                                action: ConfirmAction::ResetSetting {
                                    category: s.category,
                                    index: 0,
                                    whole_category: true,
                                },
                            }));
                        }
                        ModalButton::Close | ModalButton::Cancel => {}
                        _ => self.modal = Some(Modal::Settings(s)),
                    }
                } else if let Some(idx) = row {
                    if idx >= 1000 {
                        let category = (idx - 1000).min(SETTING_CATEGORIES.len() - 1);
                        s.category = category;
                        s.selected = 0;
                        s.editing = false;
                        s.input.clear();
                        s.error = None;
                        self.modal = Some(Modal::Settings(s));
                    } else if idx < setting_defs(s.category).len() {
                        if s.editing {
                            // 编辑中点到当前行：按 Enter 语义提交；点到另一行：先提交当前编辑，
                            // 成功后选中目标行，失败则保留编辑与错误信息。
                            let next_selected = idx;
                            let mut next = self.activate_setting_item(s);
                            if !next.editing && next_selected != next.selected {
                                next.selected = next_selected;
                            }
                            self.modal = Some(Modal::Settings(next));
                        } else if idx != s.selected {
                            // 第一次点击未选中行只选中；再次点击已选中行才激活。
                            s.selected = idx;
                            s.error = None;
                            self.modal = Some(Modal::Settings(s));
                        } else {
                            // 点击已选中行：与 Enter 相同的切换/循环/进入编辑语义。
                            let next = self.activate_setting_item(s);
                            self.modal = Some(Modal::Settings(next));
                        }
                    } else {
                        self.modal = Some(Modal::Settings(s));
                    }
                } else {
                    self.modal = Some(Modal::Settings(s));
                }
            }
            Modal::GroupManager(m) => {
                let rows = self.group_rows();
                if let Some(b) = button {
                    match b {
                        ModalButton::New => {
                            self.open_group_name_editor(None, m.return_host_editor.map(|b| *b))
                        }
                        ModalButton::Edit => {
                            if let Some(row) = rows.get(m.selected) {
                                self.open_group_name_editor(
                                    Some(row.name.clone()),
                                    m.return_host_editor.map(|b| *b),
                                );
                            } else {
                                self.modal = Some(Modal::GroupManager(m));
                            }
                        }
                        ModalButton::Delete => {
                            if let Some(row) = rows.get(m.selected) {
                                self.modal = Some(Modal::Confirm(ConfirmModal {
                                    message: format!(
                                        "确定删除分组 “{}” 吗？将影响 {} 台主机（置为未分组）。",
                                        row.name, row.host_count
                                    ),
                                    action: ConfirmAction::DeleteGroup(row.name.clone()),
                                }));
                            } else {
                                self.modal = Some(Modal::GroupManager(m));
                            }
                        }
                        ModalButton::Toggle => {
                            if let Some(row) = rows.get(m.selected) {
                                self.open_group_color_picker(&row.name);
                            } else {
                                self.modal = Some(Modal::GroupManager(m));
                            }
                        }
                        ModalButton::Confirm => {
                            if let Some(row) = rows.get(m.selected) {
                                let checked = self
                                    .hosts
                                    .iter()
                                    .map(|h| h.group.eq_ignore_ascii_case(&row.name))
                                    .collect();
                                self.modal = Some(Modal::GroupAssign(GroupAssignModal {
                                    group: row.name.clone(),
                                    selected: 0,
                                    checked,
                                    error: None,
                                }));
                            } else {
                                self.modal = Some(Modal::GroupManager(m));
                            }
                        }
                        ModalButton::Cancel | ModalButton::Close => self.close_group_manager(m),
                        _ => self.modal = Some(Modal::GroupManager(m)),
                    }
                } else if let Some(idx) = row {
                    if idx < rows.len() {
                        let mut m = m;
                        m.selected = idx;
                        m.error = None;
                        self.modal = Some(Modal::GroupManager(m));
                    } else {
                        self.modal = Some(Modal::GroupManager(m));
                    }
                } else {
                    self.modal = Some(Modal::GroupManager(m));
                }
            }
            Modal::GroupNameEditor(mut e) => {
                if let Some(b) = button {
                    match b {
                        ModalButton::Confirm => {
                            let _ = self.save_group_name_editor(e);
                        }
                        ModalButton::Cancel | ModalButton::Close => self.cancel_group_name_editor(e),
                        _ => self.modal = Some(Modal::GroupNameEditor(e)),
                    }
                } else if let Some(idx) = row {
                    e.field = idx.min(1);
                    e.error = None;
                    self.modal = Some(Modal::GroupNameEditor(e));
                } else {
                    self.modal = Some(Modal::GroupNameEditor(e));
                }
            }
            Modal::GroupChooser(c) => {
                if let Some(b) = button {
                    match b {
                        ModalButton::Cancel | ModalButton::Close => {
                            self.modal = Some(Modal::HostEditor(*c.host_editor));
                        }
                        _ => self.modal = Some(Modal::GroupChooser(c)),
                    }
                } else if let Some(idx) = row {
                    self.activate_group_chooser_item(c, idx);
                } else {
                    self.modal = Some(Modal::GroupChooser(c));
                }
            }
            Modal::GroupAssign(mut a) => {
                if let Some(b) = button {
                    match b {
                        ModalButton::Confirm => {
                            let checked_ids: Vec<String> = self
                                .hosts
                                .iter()
                                .enumerate()
                                .filter(|(i, _)| a.checked.get(*i).copied().unwrap_or(false))
                                .map(|(_, h)| h.id.clone())
                                .collect();
                            match self.assign_hosts_to_group(&a.group, &checked_ids) {
                                Ok(()) => {
                                    let selected = self
                                        .group_rows()
                                        .iter()
                                        .position(|g| g.name.eq_ignore_ascii_case(&a.group))
                                        .unwrap_or(0);
                                    self.modal = Some(Modal::GroupManager(GroupManagerModal {
                                        selected,
                                        error: None,
                                        return_host_editor: None,
                                    }));
                                }
                                Err(err) => {
                                    a.error = Some(err);
                                    self.modal = Some(Modal::GroupAssign(a));
                                }
                            }
                        }
                        ModalButton::Cancel | ModalButton::Close => {
                            let selected = self
                                .group_rows()
                                .iter()
                                .position(|g| g.name.eq_ignore_ascii_case(&a.group))
                                .unwrap_or(0);
                            self.modal = Some(Modal::GroupManager(GroupManagerModal {
                                selected,
                                error: None,
                                return_host_editor: None,
                            }));
                        }
                        _ => self.modal = Some(Modal::GroupAssign(a)),
                    }
                } else if let Some(idx) = row {
                    if idx < a.checked.len() {
                        a.checked[idx] = !a.checked[idx];
                        a.selected = idx;
                        a.error = None;
                    }
                    self.modal = Some(Modal::GroupAssign(a));
                } else {
                    self.modal = Some(Modal::GroupAssign(a));
                }
            }
            Modal::ColorPicker(p) => {
                if let Some(b) = button {
                    match b {
                        ModalButton::Confirm => {
                            if p.custom_active {
                                let _ = self.submit_color_picker_custom(p);
                            } else {
                                let idx = p.selected;
                                self.activate_color_picker_item(p, idx);
                            }
                        }
                        ModalButton::Cancel | ModalButton::Close => self.cancel_color_picker(p),
                        _ => self.modal = Some(Modal::ColorPicker(p)),
                    }
                } else if let Some(idx) = row {
                    self.activate_color_picker_item(p, idx);
                } else {
                    self.modal = Some(Modal::ColorPicker(p));
                }
            }
            Modal::HostPicker(p) => {
                if let Some(b) = button {
                    match b {
                        ModalButton::Cancel | ModalButton::Close => {
                            self.modal = None;
                            self.force_redraw = true;
                        }
                        _ => self.modal = Some(Modal::HostPicker(p)),
                    }
                } else if let Some(idx) = row {
                    actions.extend(self.confirm_host_picker(p, idx));
                } else {
                    self.modal = Some(Modal::HostPicker(p));
                }
            }
            Modal::AuthRecovery(m) => {
                if let Some(b) = button {
                    match b {
                        ModalButton::Cancel | ModalButton::Close => {
                            self.modal = None;
                            self.force_redraw = true;
                        }
                        _ => self.modal = Some(Modal::AuthRecovery(m)),
                    }
                } else if let Some(idx) = row {
                    self.activate_auth_recovery_option(m, idx);
                } else {
                    self.modal = Some(Modal::AuthRecovery(m));
                }
            }
            Modal::CredentialPair(mut p) => {
                if let Some(b) = button {
                    match b {
                        ModalButton::Confirm => self.finish_credential_pairing(p, true),
                        ModalButton::Cancel | ModalButton::Close => self.finish_credential_pairing(p, false),
                        ModalButton::New => self.open_new_credential_from_pair(p),
                        ModalButton::Clear => {
                            for item in &mut p.items {
                                item.checked = false;
                            }
                            p.error = None;
                            self.modal = Some(Modal::CredentialPair(p));
                        }
                        _ => self.modal = Some(Modal::CredentialPair(p)),
                    }
                } else if let Some(idx) = row {
                    if let Some(item) = p.items.get_mut(idx) {
                        item.checked = !item.checked;
                        p.selected = idx;
                        p.error = None;
                    }
                    self.modal = Some(Modal::CredentialPair(p));
                } else {
                    self.modal = Some(Modal::CredentialPair(p));
                }
                self.force_redraw = true;
            }
            Modal::CredentialChooser(c) => {
                if let Some(b) = button {
                    match b {
                        ModalButton::Cancel | ModalButton::Close => {
                            self.modal = Some(Modal::HostEditor(*c.host_editor));
                        }
                        _ => {
                            self.modal = Some(Modal::CredentialChooser(c));
                        }
                    }
                } else if let Some(idx) = row {
                    self.activate_chooser_item(c, idx);
                } else {
                    self.modal = Some(Modal::CredentialChooser(c));
                }
            }
            Modal::JumpChooser(c) => {
                if let Some(b) = button {
                    match b {
                        ModalButton::Cancel | ModalButton::Close => {
                            self.modal = Some(Modal::HostEditor(*c.host_editor));
                        }
                        _ => {
                            self.modal = Some(Modal::JumpChooser(c));
                        }
                    }
                } else if let Some(idx) = row {
                    self.activate_jump_chooser_item(c, idx);
                } else {
                    self.modal = Some(Modal::JumpChooser(c));
                }
            }
            Modal::ProxyAuth(mut p) => {
                if let Some(b) = button {
                    match b {
                        ModalButton::Confirm => {
                            if p.username.trim().is_empty() || p.password.is_empty() {
                                p.error = Some("请输入代理用户名和密码".to_string());
                                self.modal = Some(Modal::ProxyAuth(p));
                            } else {
                                actions.push(Action::SubmitProxyAuth {
                                    request: p.request,
                                    username: p.username.trim().to_string(),
                                    password: p.password,
                                });
                            }
                        }
                        ModalButton::Cancel | ModalButton::Close => {
                            actions.push(Action::CancelCredential {
                                target: CredentialTarget::ProtocolAuth { request: p.request },
                            });
                        }
                        _ => {
                            self.modal = Some(Modal::ProxyAuth(p));
                        }
                    }
                } else if let Some(idx) = row {
                    p.field = idx.min(1);
                    p.error = None;
                    self.modal = Some(Modal::ProxyAuth(p));
                } else {
                    self.modal = Some(Modal::ProxyAuth(p));
                }
            }
            Modal::PortForward(mut m) => {
                if let Some(b) = button {
                    match b {
                        ModalButton::New => self.open_forward_editor(None),
                        ModalButton::Edit => {
                            let id = self.forwards.rules.get(m.selected).map(|r| r.id.clone());
                            if let Some(id) = id {
                                self.open_forward_editor(Some(&id));
                            } else {
                                m.error = Some("没有可编辑的转发规则".to_string());
                                self.modal = Some(Modal::PortForward(m));
                            }
                        }
                        ModalButton::Delete => {
                            if let Some(id) = self.forwards.rules.get(m.selected).map(|r| r.id.clone()) {
                                m.error = None;
                                actions.push(Action::DeleteForwardRule { rule_id: id });
                                self.modal = Some(Modal::PortForward(m));
                            } else {
                                m.error = Some("没有可删除的转发规则".to_string());
                                self.modal = Some(Modal::PortForward(m));
                            }
                        }
                        ModalButton::Toggle => {
                            if let Some(id) = self.forwards.rules.get(m.selected).map(|r| r.id.clone()) {
                                m.error = None;
                                actions.push(Action::ForwardToggle { rule_id: id });
                            }
                            self.modal = Some(Modal::PortForward(m));
                        }
                        ModalButton::Cancel | ModalButton::Close => {}
                        _ => {
                            self.modal = Some(Modal::PortForward(m));
                        }
                    }
                } else if let Some(idx) = row {
                    if idx < self.forwards.rules.len() {
                        m.selected = idx;
                        m.error = None;
                        self.modal = Some(Modal::PortForward(m));
                    } else {
                        self.modal = Some(Modal::PortForward(m));
                    }
                } else {
                    self.modal = Some(Modal::PortForward(m));
                }
            }
            Modal::PortForwardEditor(mut e) => {
                if let Some(b) = button {
                    match b {
                        ModalButton::Confirm => match self.validate_forward_editor(&e) {
                            Ok(rule) => {
                                actions.push(Action::SaveForwardRule { rule, is_new: e.is_new });
                            }
                            Err(msg) => {
                                e.error = Some(msg);
                                e.editing = false;
                                self.modal = Some(Modal::PortForwardEditor(e));
                            }
                        },
                        ModalButton::Cancel | ModalButton::Close => self.open_forward_manager(),
                        _ => {
                            self.modal = Some(Modal::PortForwardEditor(e));
                        }
                    }
                } else if let Some(idx) = row {
                    if idx < FORWARD_FIELDS.len() {
                        if idx == 1 {
                            e.field = idx;
                            e.editing = false;
                            self.open_forward_host_chooser(e);
                        } else if idx == 2 {
                            e.field = idx;
                            e.editing = false;
                            e.draft.kind = e.draft.kind.next();
                            self.modal = Some(Modal::PortForwardEditor(e));
                        } else if idx == 7 {
                            e.field = idx;
                            e.editing = false;
                            e.draft.auto_start = !e.draft.auto_start;
                            self.modal = Some(Modal::PortForwardEditor(e));
                        } else {
                            e.field = idx;
                            e.editing = false;
                            self.modal = Some(Modal::PortForwardEditor(e));
                        }
                    } else {
                        self.modal = Some(Modal::PortForwardEditor(e));
                    }
                } else {
                    self.modal = Some(Modal::PortForwardEditor(e));
                }
            }
            Modal::ForwardHostChooser(c) => {
                if let Some(b) = button {
                    match b {
                        ModalButton::Cancel | ModalButton::Close => {
                            self.modal = Some(Modal::PortForwardEditor(*c.editor));
                        }
                        _ => {
                            self.modal = Some(Modal::ForwardHostChooser(c));
                        }
                    }
                } else if let Some(idx) = row {
                    self.activate_forward_host_chooser_item(c, idx);
                } else {
                    self.modal = Some(Modal::ForwardHostChooser(c));
                }
            }
            Modal::OverwriteConfirm(m) => {
                let choice = match button {
                    Some(ModalButton::Confirm) => Some(OverwriteChoice::Overwrite),
                    Some(ModalButton::OverwriteAll) => Some(OverwriteChoice::OverwriteAll),
                    Some(ModalButton::Skip) => Some(OverwriteChoice::Skip),
                    Some(ModalButton::SkipAll) => Some(OverwriteChoice::SkipAll),
                    Some(ModalButton::Cancel | ModalButton::Close) => Some(OverwriteChoice::Cancel),
                    _ => None,
                };
                match choice {
                    Some(choice) => {
                        actions.push(Action::ResolveOverwrite { session: m.session, choice });
                    }
                    None => self.modal = Some(Modal::OverwriteConfirm(m)),
                }
            }
            Modal::LocalBrowser(mut lb) => {
                if let Some(b) = button {
                    match b {
                        ModalButton::Confirm => {
                            if lb.path_editing {
                                Self::local_browser_apply_path(&mut lb);
                                self.modal = Some(Modal::LocalBrowser(lb));
                            } else {
                                match Self::local_browser_upload_action(&lb) {
                                    Ok(action) => actions.push(action),
                                    Err(msg) => {
                                        lb.error = Some(msg);
                                        self.modal = Some(Modal::LocalBrowser(lb));
                                    }
                                }
                            }
                        }
                        ModalButton::Parent => {
                            if lb.path_editing {
                                lb.path_editing = false;
                                self.modal = Some(Modal::LocalBrowser(lb));
                            } else {
                                Self::local_browser_parent(&mut lb);
                                self.modal = Some(Modal::LocalBrowser(lb));
                            }
                        }
                        ModalButton::ToggleHidden => {
                            Self::local_browser_toggle_hidden(&mut lb);
                            self.modal = Some(Modal::LocalBrowser(lb));
                        }
                        ModalButton::Cancel | ModalButton::Close => {
                            if lb.path_editing {
                                lb.path_editing = false;
                                lb.error = None;
                                self.modal = Some(Modal::LocalBrowser(lb));
                            }
                        }
                        _ => self.modal = Some(Modal::LocalBrowser(lb)),
                    }
                } else if let Some(idx) = row {
                    if idx == usize::MAX {
                        // 点击路径栏：进入路径编辑
                        lb.path_editing = true;
                        lb.path_input = lb.cwd.display().to_string();
                        lb.error = None;
                        self.modal = Some(Modal::LocalBrowser(lb));
                    } else if idx < lb.entries.len() {
                        let now = Instant::now();
                        let double = matches!(
                            lb.last_click,
                            Some((prev, at))
                                if prev == idx && now.duration_since(at) <= self.double_click_window
                        );
                        lb.selected = idx;
                        lb.last_click = Some((idx, now));
                        if double {
                            lb.last_click = None;
                            let entry = lb.entries.get(idx).cloned();
                            match entry {
                                Some(e) if e.is_dir => {
                                    Self::local_browser_goto(&mut lb, e.path);
                                    self.modal = Some(Modal::LocalBrowser(lb));
                                }
                                Some(e) => {
                                    if e.is_symlink {
                                        lb.error = Some(format!("不跟随符号链接：{}", e.name));
                                        self.modal = Some(Modal::LocalBrowser(lb));
                                    } else {
                                        actions.push(Action::UploadLocalPath {
                                            session: lb.session,
                                            local: e.path,
                                        });
                                    }
                                }
                                None => self.modal = Some(Modal::LocalBrowser(lb)),
                            }
                        } else {
                            self.modal = Some(Modal::LocalBrowser(lb));
                        }
                    } else {
                        self.modal = Some(Modal::LocalBrowser(lb));
                    }
                } else {
                    self.modal = Some(Modal::LocalBrowser(lb));
                }
            }
            Modal::TextInput(mut t) => match button {
                Some(ModalButton::Confirm) => {
                    actions.push(Action::SubmitTextInput { input: t.input.clone(), target: t.target });
                }
                Some(ModalButton::Cancel | ModalButton::Close) => {}
                Some(_) => {
                    self.modal = Some(Modal::TextInput(t));
                }
                None => {
                    if let Some((rect, 0)) = row_hit {
                        let secret = matches!(
                            t.target,
                            TextTarget::ManualPassword { .. }
                                | TextTarget::PreConnectSecret { .. }
                                | TextTarget::AuthFailureSecret { .. }
                                | TextTarget::SetHostKeyPassphrase { .. }
                        );
                        let column = m.column.saturating_sub(rect.x) as usize;
                        t.cursor = input_cursor_for_column(&t.input, column, secret);
                    }
                    self.modal = Some(Modal::TextInput(t));
                }
            },
            Modal::UrlChooser(c) => {
                if let Some(b) = button {
                    match b {
                        ModalButton::Cancel | ModalButton::Close => {}
                        _ => self.modal = Some(Modal::UrlChooser(c)),
                    }
                } else if let Some(idx) = row {
                    if let Some(url) = c.urls.get(idx).cloned() {
                        actions.push(Action::OpenUrl { url });
                    } else {
                        self.modal = Some(Modal::UrlChooser(c));
                    }
                } else {
                    self.modal = Some(Modal::UrlChooser(c));
                }
            }
            Modal::ExportConfig(mut m) => {
                if let Some(b) = button {
                    match b {
                        ModalButton::Confirm => {
                            let path = m.path.clone();
                            let pw = m.password.as_str().to_string();
                            let cf = m.confirm.as_str().to_string();
                            match self.submit_export_config(&path, &pw, &cf) {
                                Ok(()) => {}
                                Err(msg) => {
                                    m.error = Some(msg);
                                    self.modal = Some(Modal::ExportConfig(m));
                                }
                            }
                        }
                        ModalButton::Cancel | ModalButton::Close => {}
                        _ => self.modal = Some(Modal::ExportConfig(m)),
                    }
                } else if let Some(idx) = row {
                    m.field = idx.min(2);
                    m.error = None;
                    self.modal = Some(Modal::ExportConfig(m));
                } else {
                    self.modal = Some(Modal::ExportConfig(m));
                }
            }
            Modal::ImportConfig(mut m) => {
                if let Some(b) = button {
                    match b {
                        ModalButton::Confirm => {
                            let path = m.path.clone();
                            let pw = m.password.as_str().to_string();
                            let _ = self.submit_import_config(&path, &pw);
                        }
                        ModalButton::Cancel | ModalButton::Close => {}
                        _ => self.modal = Some(Modal::ImportConfig(m)),
                    }
                } else if let Some(idx) = row {
                    m.field = idx.min(1);
                    m.error = None;
                    self.modal = Some(Modal::ImportConfig(m));
                } else {
                    self.modal = Some(Modal::ImportConfig(m));
                }
            }
            Modal::Locked(mut m) => match button {
                Some(ModalButton::Confirm) => match self.open_vault_after_lock(&m.input) {
                    Ok(()) => {
                        self.modal = m.resume.take().map(|b| *b);
                        self.show_next_credential_request();
                    }
                    Err(msg) => {
                        m.error = Some(msg);
                        m.input.clear();
                        self.modal = Some(Modal::Locked(m));
                    }
                },
                _ => self.modal = Some(Modal::Locked(m)),
            },
            Modal::ChangeMasterPassword(mut m) => {
                if let Some(b) = button {
                    match b {
                        ModalButton::Confirm => match self.submit_change_master_password(
                            m.old.clone(),
                            m.new.clone(),
                            m.confirm.clone(),
                        ) {
                            Ok(()) => {}
                            Err(msg) => {
                                m.error = Some(msg);
                                self.modal = Some(Modal::ChangeMasterPassword(m));
                            }
                        },
                        ModalButton::Cancel | ModalButton::Close => {}
                        _ => self.modal = Some(Modal::ChangeMasterPassword(m)),
                    }
                } else if let Some(idx) = row {
                    m.field = idx.min(2);
                    m.error = None;
                    self.modal = Some(Modal::ChangeMasterPassword(m));
                } else {
                    self.modal = Some(Modal::ChangeMasterPassword(m));
                }
            }
            Modal::HostKeyConfirm(mut m) => match button {
                Some(ModalButton::Confirm) => match self.trust_host_key_mismatch(&m) {
                    Ok(action) => actions.push(action),
                    Err(msg) => {
                        m.error = Some(msg);
                        self.modal = Some(Modal::HostKeyConfirm(m));
                    }
                },
                Some(ModalButton::Cancel | ModalButton::Close) => {
                    self.decline_host_key_mismatch(&m);
                }
                _ => self.modal = Some(Modal::HostKeyConfirm(m)),
            },
            Modal::Snippets(mut m) => {
                if let Some(b) = button {
                    match b {
                        ModalButton::Confirm => {
                            let acts = self.send_snippet_index(m.selected);
                            if acts.is_empty() {
                                self.modal = Some(Modal::Snippets(m));
                            } else {
                                actions.extend(acts);
                            }
                        }
                        ModalButton::New => self.open_snippet_editor(None),
                        ModalButton::Edit => {
                            if self.config.snippets.is_empty() {
                                m.error = Some("没有可编辑的快捷片段".to_string());
                                self.modal = Some(Modal::Snippets(m));
                            } else {
                                self.open_snippet_editor(Some(m.selected));
                            }
                        }
                        ModalButton::Delete => {
                            if self.config.snippets.is_empty() {
                                m.error = Some("没有可删除的快捷片段".to_string());
                                self.modal = Some(Modal::Snippets(m));
                            } else {
                                actions.push(Action::DeleteSnippet { index: m.selected });
                                self.modal = Some(Modal::Snippets(m));
                            }
                        }
                        ModalButton::Cancel | ModalButton::Close => {}
                        _ => self.modal = Some(Modal::Snippets(m)),
                    }
                } else if let Some(idx) = row {
                    if idx < self.config.snippets.len() {
                        m.selected = idx;
                        m.error = None;
                        self.modal = Some(Modal::Snippets(m));
                    } else {
                        self.modal = Some(Modal::Snippets(m));
                    }
                } else {
                    self.modal = Some(Modal::Snippets(m));
                }
            }
            Modal::SnippetEditor(mut e) => {
                if let Some(b) = button {
                    match b {
                        ModalButton::Confirm => match self.validate_snippet_editor(&e) {
                            Ok(()) => actions.push(Action::SaveSnippet { editor: Box::new(e) }),
                            Err(msg) => {
                                e.error = Some(msg);
                                e.editing = false;
                                self.modal = Some(Modal::SnippetEditor(e));
                            }
                        },
                        ModalButton::Cancel | ModalButton::Close => {
                            self.open_snippet_list_selected(e.index);
                        }
                        _ => self.modal = Some(Modal::SnippetEditor(e)),
                    }
                } else if let Some(idx) = row {
                    if idx < SNIPPET_FIELDS.len() {
                        e.field = idx;
                        e.editing = false;
                        if idx == 2 {
                            e.send_newline = !e.send_newline;
                        }
                        self.modal = Some(Modal::SnippetEditor(e));
                    } else {
                        self.modal = Some(Modal::SnippetEditor(e));
                    }
                } else {
                    self.modal = Some(Modal::SnippetEditor(e));
                }
            }
            Modal::QuickHelp => {
                if button.is_none() {
                    self.modal = Some(Modal::QuickHelp);
                } else {
                    self.help_scroll = 0;
                }
            }
            Modal::Help => {
                if button.is_none() {
                    self.modal = Some(Modal::Help);
                } else {
                    self.help_scroll = 0;
                    self.help_search_active = false;
                    self.help_query.clear();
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

    /// 当前聚焦终端内容区域（多 Pane 时去掉边框；最大化/单 Pane 为整个 Pane）。
    fn terminal_content_rect(&self) -> Option<Rect> {
        let area = if self.layout.pane_rects.len() > 1 {
            let rect = self
                .focused_pane
                .and_then(|p| self.layout.pane_rects.iter().find(|(id, _)| *id == p).map(|(_, r)| *r))?;
            if rect.width > 2 && rect.height > 2 {
                Rect::new(rect.x + 1, rect.y + 1, rect.width - 2, rect.height - 2)
            } else {
                rect
            }
        } else if let Some((_, rect)) = self.layout.pane_rects.first() {
            *rect
        } else {
            self.layout.terminal
        };
        (area.width > 0 && area.height > 0).then_some(area)
    }

    /// 鼠标坐标 → 终端区域内的单元格坐标。
    fn terminal_cell(&self, m: &MouseEvent) -> Option<(u16, u16)> {
        let area = self.terminal_content_rect()?;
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

    /// 拖拽时把屏幕坐标映射到终端内容区域的边缘单元格（垂直越界时钳制首/末行）。
    fn terminal_drag_cell(&self, m: &MouseEvent) -> Option<(u16, u16)> {
        let area = self.terminal_content_rect()?;
        if m.column < area.x || m.column >= area.x.saturating_add(area.width) {
            return None;
        }
        let col = (m.column - area.x).min(area.width.saturating_sub(1));
        let row = if m.row < area.y {
            0
        } else if m.row >= area.y.saturating_add(area.height) {
            area.height.saturating_sub(1)
        } else {
            m.row - area.y
        };
        Some((col, row))
    }

    /// 拖拽位置在终端上/下边缘之外时返回滚动方向（正=向历史滚动，负=向最新滚动）。
    fn terminal_autoscroll_direction(&self, pos: Option<(u16, u16)>) -> i32 {
        let Some((column, row)) = pos else { return 0 };
        let Some(area) = self.terminal_content_rect() else { return 0 };
        if column < area.x || column >= area.x.saturating_add(area.width) {
            return 0;
        }
        if row < area.y {
            1
        } else if row >= area.y.saturating_add(area.height) {
            -1
        } else {
            0
        }
    }

    /// `Esc` 取消拖选/分割拖动；返回 `true` 表示该键已被消费。
    fn cancel_active_drag_with_esc(&mut self) -> bool {
        if let Some(drag) = self.split_drag.take() {
            self.active_workspace_mut().set_ratio(drag.container, drag.original_ratio);
            self.mouse_anchor = None;
            self.mouse_drag_pos = None;
            self.last_drag_activity = None;
            self.force_redraw = true;
            self.set_status("已取消调整大小", StatusKind::Info);
            return true;
        }
        if self.mouse_anchor.take().is_some() {
            if let Some(session) = self.active_session_mut() {
                session.term.clear_selection();
            }
            self.mouse_drag_pos = None;
            self.last_drag_activity = None;
            self.force_redraw = true;
            self.set_status("已取消拖选", StatusKind::Info);
            return true;
        }
        false
    }

    /// 结束被中断（Up 丢失 / FocusLost）的拖动。
    ///
    /// 分割拖动统一恢复拖动前比例（与 Esc 取消一致）；拖选保留已选文本。
    fn finish_interrupted_drag(&mut self, clear_selection: bool) -> bool {
        let mut changed = false;
        if let Some(drag) = self.split_drag.take() {
            self.active_workspace_mut().set_ratio(drag.container, drag.original_ratio);
            changed = true;
        }
        if self.mouse_anchor.take().is_some() {
            if let Some(session) = self.active_session_mut() {
                if clear_selection {
                    session.term.clear_selection();
                } else {
                    session.term.end_selection();
                }
            }
            changed = true;
        }
        self.mouse_drag_pos = None;
        self.last_drag_activity = None;
        if changed {
            self.force_redraw = true;
        }
        changed
    }

    /// 主循环每 tick 调用：拖选越界时自动滚动，并处理鼠标 Up 丢失兜底。
    ///
    /// 返回 `true` 表示滚动或收尾导致界面状态变化（已设置 `force_redraw`）。
    pub fn poll_drag_autoscroll(&mut self, now: Instant) -> bool {
        if self.split_drag.is_none() && self.mouse_anchor.is_none() {
            self.mouse_drag_pos = None;
            self.last_drag_activity = None;
            return false;
        }
        if self
            .last_drag_activity
            .is_some_and(|at| now.saturating_duration_since(at) >= MOUSE_DRAG_FALLBACK_TIMEOUT)
        {
            let changed = self.finish_interrupted_drag(false);
            if changed {
                self.set_status("鼠标拖动超时，已自动结束", StatusKind::Info);
            }
            return changed;
        }
        // 分割线拖动不做选区自动滚屏。
        if self.split_drag.is_some() {
            return false;
        }
        let direction = self.terminal_autoscroll_direction(self.mouse_drag_pos);
        if direction == 0 {
            return false;
        }
        let Some(area) = self.terminal_content_rect() else { return false };
        let Some(anchor) = self.mouse_anchor else { return false };
        let Some((mouse_col, _)) = self.mouse_drag_pos else { return false };
        let col = (mouse_col - area.x).min(area.width.saturating_sub(1));
        let row = if direction > 0 { 0 } else { area.height.saturating_sub(1) };
        let Some(session) = self.active_session_mut() else { return false };
        if session.term.selection_range().is_none() {
            session.term.start_selection(anchor.0, anchor.1);
        }
        session.term.scroll_display(direction * DRAG_AUTOSCROLL_LINES);
        session.term.update_selection(col, row);
        self.force_redraw = true;
        true
    }

    /// 处理按键。
    pub fn handle_key(&mut self, key: KeyEvent) -> Vec<Action> {
        self.reconcile_active_session_focus();
        // R7：任意按键输入刷新空闲自动锁定计时。
        self.touch_activity();
        self.touch_credential_manager_activity();
        // 任意按键结束当前滚轮手势并应用累计批次（R12）。
        self.interrupt_wheel();
        if self.modal.is_some() {
            return self.handle_modal_key(key);
        }
        if self.menu.is_some() {
            return self.handle_menu_key(key);
        }

        // 拖选 / 分割拖动中的 Esc：取消当前拖动并消费（不退终端模式、不发远端）。
        if key.code == KeyCode::Esc && key.modifiers.is_empty() && self.cancel_active_drag_with_esc() {
            return Vec::new();
        }

        // 优先级 1：复制 / 粘贴（Ctrl+Shift+C/V、Command+C/V）；高于窗口 Mod 层。
        if let Some(action) = clipboard_action(&key) {
            return vec![action];
        }

        // resize 模式优先消费 hjkl/方向键与 Enter/Esc。
        if let Some(actions) = self.handle_resize_mode_key(key) {
            return actions;
        }

        // 优先级 2：窗口 Mod 层（Command 模式默认拦截；Terminal 模式由 window_mod_in_terminal 控制）。
        let window_allowed = self.mode == Mode::Command || self.config.general.window_mod_in_terminal;
        if window_allowed {
            if let Some(intent) =
                keymap::window_intent_for_key(&key, self.effective_window_mod, &self.key_overrides)
            {
                return self.dispatch_window_intent(intent);
            }
        }

        // 过滤输入状态优先于命令模式单键。
        if self.active_filter_panel().is_some() {
            return self.handle_filter_key(key);
        }

        // R6：回滚搜索栏打开时，所有按键由搜索状态机消费（不发给远端）。
        if self.search.active {
            return self.handle_search_key(key);
        }

        // R5：SFTP 焦点且存在活动传输时，Esc 取消当前传输（不发送 raw ESC）。
        if self.mode == Mode::Command
            && self.focus == Focus::Sftp
            && key.code == KeyCode::Esc
            && key.modifiers.is_empty()
        {
            if let Some(rt) = self.active_sftp() {
                if rt.active.is_some() {
                    return vec![Action::SftpCancelTransfer { session: rt.session_id }];
                }
            }
        }

        match self.mode {
            Mode::Command => self.handle_command_key(key),
            Mode::Terminal => self.handle_terminal_mode_key(key),
        }
    }

    /// 进入终端（编辑）模式。
    fn enter_terminal_mode(&mut self) {
        self.deactivate_filter_input();
        self.mode = Mode::Terminal;
        self.focus = Focus::Terminal;
        self.force_redraw = true;
    }

    /// 命令模式按键处理：由 [`crate::keymap`] 的绑定表统一解析，再派发到对应动作。
    ///
    /// 命令模式下带 Ctrl / Alt / Cmd 的按键会被忽略（复制/粘贴已在外层处理）。
    fn handle_command_key(&mut self, key: KeyEvent) -> Vec<Action> {
        if self.focus == Focus::Terminal
            && key.code == KeyCode::Char('p')
            && key.modifiers.is_empty()
            && self.active_auth_failure().is_some()
            && self.trigger_auth_failure_p()
        {
            return Vec::new();
        }
        if key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER) {
            return Vec::new();
        }
        let ctx = match self.focus {
            Focus::Terminal => Context::CommandTerminal,
            Focus::Sidebar => Context::CommandSidebar,
            Focus::Sftp => Context::CommandSftp,
        };
        let Some(binding) =
            keymap::resolve_bindings(ctx, &self.key_overrides).into_iter().find(|b| b.matches(&key))
        else {
            return Vec::new();
        };
        if binding.intent == Intent::SelectSession {
            if let KeyCode::Char(c) = key.code {
                if let Some(n) = c.to_digit(10) {
                    return self.select_session_number(n as usize);
                }
            }
            return Vec::new();
        }
        self.dispatch_intent(binding.intent)
    }

    /// 派发绑定表里的动作标识（命令模式上下文）。
    fn dispatch_intent(&mut self, intent: Intent) -> Vec<Action> {
        let mut actions = Vec::new();
        match intent {
            Intent::Help => {
                self.help_scroll = 0;
                self.help_search_active = false;
                self.help_query.clear();
                self.modal = Some(Modal::QuickHelp);
            }
            Intent::ManualHelp => {
                self.help_scroll = 0;
                self.help_search_active = false;
                self.help_query.clear();
                self.modal = Some(Modal::Help);
            }
            Intent::Settings => self.open_settings_modal(),
            Intent::Quit => self.request_quit(),
            Intent::ToggleSidebar => {
                self.sidebar_visible = !self.sidebar_visible;
                self.ensure_focus_visible();
                self.force_redraw = true;
            }
            Intent::ToggleSftp => {
                if self.active_session().is_some() && !self.active_sftp_allowed() {
                    self.set_status("当前会话未连接，无法打开 SFTP", StatusKind::Info);
                } else {
                    actions.push(Action::ToggleSftp);
                }
            }
            Intent::Reconnect => {
                let placeholder =
                    (self.focus == Focus::Terminal).then_some(self.focused_pane).flatten().filter(|pane| {
                        self.active_workspace().panes.get(pane).is_some_and(|p| p.session_id.is_none())
                    });
                if let Some(pane) = placeholder {
                    actions.extend(self.connect_placeholder_pane(pane));
                } else {
                    actions.push(Action::Reconnect);
                }
            }
            Intent::Disconnect => actions.push(Action::Disconnect),
            Intent::CloseSession => {
                if self.focused_pane.is_some() && !self.active_workspace().panes.is_empty() {
                    actions.extend(self.request_close_current_tab());
                } else if let Some(id) = self.active_session().map(|r| r.id) {
                    actions.extend(self.request_close_session(id));
                }
            }
            Intent::WindowNewTab => {
                actions.extend(self.dispatch_window_intent(Intent::WindowNewTab));
            }
            Intent::SelectSession => {}
            Intent::ImportSshConfig => actions.push(Action::ImportSshConfig),
            Intent::ManageCredentials => actions.push(Action::ManageCredentials),
            Intent::PrevSession => actions.push(Action::PrevSession),
            Intent::NextSession => actions.push(Action::NextSession),
            Intent::SendRawEsc => {
                // 命令模式 Esc：把原始 ESC 字节发给当前活动会话（用于退出远端 vim 的 insert 等）。
                if let Some(s) = self.active_session().filter(|r| r.is_connected()) {
                    actions.push(Action::SendInput { session: s.id, bytes: vec![0x1b] });
                }
            }
            Intent::CycleFocusNext => self.cycle_focus(),
            Intent::CycleFocusPrev => self.cycle_focus_back(),
            Intent::EnterTerminalMode => {
                let placeholder =
                    (self.focus == Focus::Terminal).then_some(self.focused_pane).flatten().filter(|pane| {
                        self.active_workspace().panes.get(pane).is_some_and(|p| p.session_id.is_none())
                    });
                if let Some(pane) = placeholder {
                    actions.extend(self.connect_placeholder_pane(pane));
                } else {
                    self.enter_terminal_mode();
                }
            }
            Intent::StartFilter => self.start_filter(),
            Intent::ScrollLineDown => {
                self.scroll_line(KeyCode::Down);
            }
            Intent::ScrollLineUp => {
                self.scroll_line(KeyCode::Up);
            }
            Intent::ScrollTop => {
                self.scroll_page(KeyCode::Home);
            }
            Intent::ScrollBottom => {
                self.scroll_page(KeyCode::End);
            }
            Intent::SearchScrollback => {
                self.start_search();
            }
            Intent::OpenUrl => {
                actions.extend(self.open_url_from_viewport());
            }
            Intent::SendSnippet => {
                self.open_snippet_list();
            }
            Intent::SendPageUp | Intent::SendPageDown => {
                // 命令模式终端焦点下 PgUp/PgDn 直接作为真实按键发给远端。
                let code = if intent == Intent::SendPageUp { KeyCode::PageUp } else { KeyCode::PageDown };
                let Some(rec) = self.active_session().filter(|r| r.is_connected()) else {
                    return actions;
                };
                let term_mode = rec.term.mode();
                let id = rec.id;
                if let Some(bytes) = encode_key(&KeyEvent::new(code, KeyModifiers::NONE), &term_mode) {
                    actions.push(Action::SendInput { session: id, bytes });
                }
            }
            Intent::ListPrev => match self.focus {
                Focus::Sidebar => self.sidebar_move_selection(-1),
                Focus::Sftp => self.sftp_move_selection(-1),
                Focus::Terminal => {}
            },
            Intent::ListNext => match self.focus {
                Focus::Sidebar => self.sidebar_move_selection(1),
                Focus::Sftp => self.sftp_move_selection(1),
                Focus::Terminal => {}
            },
            Intent::ListFirst => match self.focus {
                Focus::Sidebar => self.sidebar_move_to_edge(true),
                Focus::Sftp => self.sftp_move_to_edge(true),
                Focus::Terminal => {}
            },
            Intent::ListLast => match self.focus {
                Focus::Sidebar => self.sidebar_move_to_edge(false),
                Focus::Sftp => self.sftp_move_to_edge(false),
                Focus::Terminal => {}
            },
            Intent::SidebarActivate => {
                if let Some(idx) = self.visible_selected_host() {
                    if let Some(h) = self.hosts.get(idx) {
                        let id = h.id.clone();
                        self.focus = Focus::Terminal;
                        self.mode = Mode::Terminal;
                        self.deactivate_filter_input();
                        self.force_redraw = true;
                        actions.push(Action::Connect { host_id: id, password: None });
                    }
                } else {
                    self.set_status("没有匹配的主机", StatusKind::Info);
                }
            }
            Intent::NewHost => actions.push(Action::NewHost),
            Intent::EditHost => {
                if self.visible_selected_host().is_some() {
                    actions.push(Action::EditHost);
                } else {
                    self.set_status("没有匹配的主机", StatusKind::Info);
                }
            }
            Intent::DeleteHost => {
                if self.visible_selected_host().is_some() {
                    actions.push(Action::DeleteHost);
                } else {
                    self.set_status("没有匹配的主机", StatusKind::Info);
                }
            }
            Intent::SetHostPassword => {
                if self.visible_selected_host().is_some() {
                    actions.push(Action::SetHostPassword);
                } else {
                    self.set_status("没有匹配的主机", StatusKind::Info);
                }
            }
            Intent::SetHostKeyPassphrase => {
                if self.visible_selected_host().is_some() {
                    actions.push(Action::SetHostKeyPassphrase);
                } else {
                    self.set_status("没有匹配的主机", StatusKind::Info);
                }
            }
            Intent::SftpActivate => {
                let Some(rt) = self.active_sftp() else {
                    return actions;
                };
                let session = rt.session_id;
                let entry = self.visible_selected_sftp().and_then(|i| rt.entries.get(i)).cloned();
                match entry {
                    Some(e) if e.is_dir => {
                        self.clear_sftp_filter();
                        actions.push(Action::SftpEnterDir { session, path: e.path });
                    }
                    Some(e) => {
                        actions.push(Action::SftpDownload { session, remote: e.path });
                    }
                    None => {
                        if !self.filtered_sftp_indices().is_empty() || rt.entries.is_empty() {
                            // 空列表或没有可见选中项：无操作。
                        } else {
                            self.set_status("没有匹配的文件", StatusKind::Info);
                        }
                    }
                }
            }
            Intent::SftpUpload => {
                if let Some(rt) = self.active_sftp() {
                    actions.push(Action::SftpUpload { session: rt.session_id });
                }
            }
            Intent::SftpDownload => {
                if let Some(rt) = self.active_sftp() {
                    if self.visible_selected_sftp().is_some() {
                        actions.push(Action::SftpDownload { session: rt.session_id, remote: String::new() });
                    } else {
                        self.set_status("没有匹配的文件", StatusKind::Info);
                    }
                }
            }
            Intent::SftpMkdir => {
                if let Some(rt) = self.active_sftp() {
                    actions.push(Action::SftpMkdir { session: rt.session_id });
                }
            }
            Intent::SftpRename => {
                if let Some(rt) = self.active_sftp() {
                    if self.visible_selected_sftp().is_some() {
                        actions.push(Action::SftpRename { session: rt.session_id });
                    } else {
                        self.set_status("没有匹配的文件", StatusKind::Info);
                    }
                }
            }
            Intent::SftpRemove => {
                if let Some(rt) = self.active_sftp() {
                    if self.visible_selected_sftp().is_some() {
                        actions.push(Action::SftpRemove { session: rt.session_id });
                    } else {
                        self.set_status("没有匹配的文件", StatusKind::Info);
                    }
                }
            }
            Intent::SftpToggleHidden => {
                if let Some(rt) = self.active_sftp_mut() {
                    rt.show_hidden = !rt.show_hidden;
                }
                self.clear_sftp_filter();
                if let Some(rt) = self.active_sftp() {
                    actions.push(Action::SftpRefresh { session: rt.session_id });
                }
            }
            Intent::SftpRefresh => {
                self.clear_sftp_filter();
                if let Some(rt) = self.active_sftp() {
                    actions.push(Action::SftpRefresh { session: rt.session_id });
                }
            }
            Intent::SftpParent => {
                self.clear_sftp_filter();
                if let Some(rt) = self.active_sftp() {
                    actions.push(Action::SftpEnterDir { session: rt.session_id, path: "..".into() });
                }
            }
            // 其它上下文（终端模式 / 过滤输入 / 菜单 / 弹窗）的动作不通过命令模式派发。
            _ => {}
        }
        actions
    }

    /// 侧栏在过滤后的可见主机之间移动选中项。
    fn sidebar_move_selection(&mut self, delta: isize) {
        let visible = self.filtered_host_indices();
        if visible.is_empty() {
            return;
        }
        let pos = visible.iter().position(|&i| i == self.selected_host);
        let next_pos = match pos {
            Some(p) => {
                let n = p as isize + delta;
                if n < 0 {
                    0
                } else if n as usize >= visible.len() {
                    visible.len() - 1
                } else {
                    n as usize
                }
            }
            None => {
                if delta >= 0 {
                    0
                } else {
                    visible.len() - 1
                }
            }
        };
        self.selected_host = visible[next_pos];
        self.force_redraw = true;
    }

    /// 侧栏选中过滤后的第一个 / 最后一个主机。
    fn sidebar_move_to_edge(&mut self, first: bool) {
        let visible = self.filtered_host_indices();
        if let Some(idx) = if first { visible.first() } else { visible.last() } {
            self.selected_host = *idx;
            self.force_redraw = true;
        }
    }

    /// SFTP 在过滤后的可见条目之间移动选中项。
    fn sftp_move_selection(&mut self, delta: isize) {
        let visible = self.filtered_sftp_indices();
        if visible.is_empty() {
            return;
        }
        let Some(rt) = self.active_sftp() else {
            return;
        };
        let pos = visible.iter().position(|&i| i == rt.selected);
        let next_pos = match pos {
            Some(p) => {
                let n = p as isize + delta;
                if n < 0 {
                    0
                } else if n as usize >= visible.len() {
                    visible.len() - 1
                } else {
                    n as usize
                }
            }
            None => {
                if delta >= 0 {
                    0
                } else {
                    visible.len() - 1
                }
            }
        };
        let next = visible[next_pos];
        if let Some(rt) = self.active_sftp_mut() {
            rt.selected = next;
        }
        self.force_redraw = true;
    }

    /// SFTP 选中过滤后的第一个 / 最后一个条目。
    fn sftp_move_to_edge(&mut self, first: bool) {
        let visible = self.filtered_sftp_indices();
        let Some(rt) = self.active_sftp_mut() else {
            return;
        };
        if let Some(idx) = if first { visible.first() } else { visible.last() } {
            rt.selected = *idx;
            self.force_redraw = true;
        }
    }

    /// 过滤输入状态下的按键处理（优先于命令模式单键）。
    fn handle_filter_key(&mut self, key: KeyEvent) -> Vec<Action> {
        let Some(panel_focus) = self.active_filter_panel() else {
            return Vec::new();
        };
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let blocked = key.modifiers.intersects(KeyModifiers::ALT | KeyModifiers::SUPER);
        match key.code {
            KeyCode::Esc => {
                if panel_focus == Focus::Sidebar {
                    self.clear_sidebar_filter();
                } else {
                    self.clear_sftp_filter();
                    if let Some(rt) = self.active_sftp_mut() {
                        if rt.selected >= rt.entries.len() {
                            rt.selected = rt.entries.len().saturating_sub(1);
                        }
                    }
                }
            }
            KeyCode::Enter => {
                if panel_focus == Focus::Sidebar {
                    self.sidebar_filter.active = false;
                } else if let Some(rt) = self.active_sftp_mut() {
                    rt.filter.active = false;
                }
                self.force_redraw = true;
            }
            KeyCode::Backspace => match panel_focus {
                Focus::Sidebar => {
                    self.sidebar_filter.backspace();
                    self.sync_sidebar_filter_selection();
                }
                Focus::Sftp => {
                    if let Some(rt) = self.active_sftp_mut() {
                        rt.filter.backspace();
                    }
                    self.sync_sftp_filter_selection();
                }
                _ => {}
            },
            KeyCode::Delete => match panel_focus {
                Focus::Sidebar => {
                    self.sidebar_filter.delete();
                    self.sync_sidebar_filter_selection();
                }
                Focus::Sftp => {
                    if let Some(rt) = self.active_sftp_mut() {
                        rt.filter.delete();
                    }
                    self.sync_sftp_filter_selection();
                }
                _ => {}
            },
            KeyCode::Left => match panel_focus {
                Focus::Sidebar => self.sidebar_filter.move_left(),
                Focus::Sftp => {
                    if let Some(rt) = self.active_sftp_mut() {
                        rt.filter.move_left();
                    }
                }
                _ => {}
            },
            KeyCode::Right => match panel_focus {
                Focus::Sidebar => self.sidebar_filter.move_right(),
                Focus::Sftp => {
                    if let Some(rt) = self.active_sftp_mut() {
                        rt.filter.move_right();
                    }
                }
                _ => {}
            },
            KeyCode::Home => match panel_focus {
                Focus::Sidebar => self.sidebar_filter.move_home(),
                Focus::Sftp => {
                    if let Some(rt) = self.active_sftp_mut() {
                        rt.filter.move_home();
                    }
                }
                _ => {}
            },
            KeyCode::End => match panel_focus {
                Focus::Sidebar => self.sidebar_filter.move_end(),
                Focus::Sftp => {
                    if let Some(rt) = self.active_sftp_mut() {
                        rt.filter.move_end();
                    }
                }
                _ => {}
            },
            KeyCode::Up => match panel_focus {
                Focus::Sidebar => self.sidebar_move_selection(-1),
                Focus::Sftp => self.sftp_move_selection(-1),
                _ => {}
            },
            KeyCode::Down => match panel_focus {
                Focus::Sidebar => self.sidebar_move_selection(1),
                Focus::Sftp => self.sftp_move_selection(1),
                _ => {}
            },
            KeyCode::Char(c) if ctrl && c.eq_ignore_ascii_case(&'u') => match panel_focus {
                Focus::Sidebar => {
                    self.sidebar_filter.clear();
                    self.sync_sidebar_filter_selection();
                }
                Focus::Sftp => {
                    if let Some(rt) = self.active_sftp_mut() {
                        rt.filter.clear();
                    }
                    self.sync_sftp_filter_selection();
                }
                _ => {}
            },
            KeyCode::Char(c) if !ctrl && !blocked => match panel_focus {
                Focus::Sidebar => {
                    self.sidebar_filter.insert_char(c);
                    self.sync_sidebar_filter_selection();
                }
                Focus::Sftp => {
                    if let Some(rt) = self.active_sftp_mut() {
                        rt.filter.insert_char(c);
                    }
                    self.sync_sftp_filter_selection();
                }
                _ => {}
            },
            _ => {}
        }
        self.force_redraw = true;
        Vec::new()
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
        let Some(rec) = self.active_session().filter(|r| r.is_connected()) else {
            return actions;
        };
        let term_mode = rec.term.mode();
        let id = rec.id;
        if let Some(bytes) = encode_key(&key, &term_mode) {
            actions.push(Action::SendInput { session: id, bytes });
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

    // ---- R6 终端回滚搜索 ------------------------------------------------

    /// 打开底部回滚搜索栏（仅命令模式焦点终端 / 菜单触发；需要当前有会话）。
    pub fn start_search(&mut self) {
        if self.active_session().is_none() {
            self.set_status("没有活动会话", StatusKind::Info);
            return;
        }
        self.search.open();
        self.deactivate_filter_input();
        self.mouse_anchor = None;
        self.mouse_drag_pos = None;
        self.last_drag_activity = None;
        self.force_redraw = true;
    }

    /// 退出搜索：清除高亮与查询，保留当前滚动位置。
    pub fn exit_search(&mut self) {
        if !self.search.active {
            return;
        }
        self.search.close();
        self.force_redraw = true;
    }

    /// 重新扫描终端网格并定位到最靠底部（最新）匹配。
    pub fn refresh_search(&mut self) {
        if !self.search.active {
            return;
        }
        let Some(rec) = self.active_session() else {
            self.search.close();
            self.force_redraw = true;
            return;
        };
        let matches = if self.search.query.is_empty() {
            Vec::new()
        } else {
            search_terminal(&rec.term, &self.search.query)
        };
        self.search.set_matches_bottom_most(matches);
        self.reveal_current_search_match();
        self.update_search_status();
        self.force_redraw = true;
    }

    /// 把当前匹配所在的网格行滚动到视口内。
    fn reveal_current_search_match(&mut self) {
        let Some(m) = self.search.current_match() else {
            return;
        };
        if let Some(rec) = self.active_session_mut() {
            let rows = rec.term.size().1 as usize;
            let delta = scroll_delta_to_reveal(m.line, rec.term.display_offset(), rows);
            if delta != 0 {
                rec.term.scroll_display(delta);
            }
        }
    }

    /// 更新状态栏中的匹配计数提示（无匹配 / 第 k/n 个匹配）。
    fn update_search_status(&mut self) {
        if !self.search.active || self.search.query.is_empty() {
            return;
        }
        if self.search.matches.is_empty() {
            self.set_status("无匹配", StatusKind::Info);
        } else {
            self.set_status(self.search.match_label(), StatusKind::Info);
        }
    }

    /// 搜索输入态 / 导航态按键处理。
    fn handle_search_key(&mut self, key: KeyEvent) -> Vec<Action> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let blocked = key.modifiers.intersects(KeyModifiers::ALT | KeyModifiers::SUPER);
        if self.search.editing {
            let mut changed = false;
            match key.code {
                KeyCode::Esc => {
                    self.exit_search();
                    return Vec::new();
                }
                KeyCode::Enter => {
                    if self.search.query.is_empty() {
                        self.set_status("请输入搜索词", StatusKind::Info);
                    } else {
                        self.search.editing = false;
                        self.update_search_status();
                        self.force_redraw = true;
                    }
                    return Vec::new();
                }
                KeyCode::Backspace => {
                    self.search.backspace();
                    changed = true;
                }
                KeyCode::Delete => {
                    self.search.delete();
                    changed = true;
                }
                KeyCode::Left => {
                    self.search.move_left();
                    self.force_redraw = true;
                }
                KeyCode::Right => {
                    self.search.move_right();
                    self.force_redraw = true;
                }
                KeyCode::Home => {
                    self.search.move_home();
                    self.force_redraw = true;
                }
                KeyCode::End => {
                    self.search.move_end();
                    self.force_redraw = true;
                }
                KeyCode::Char(c) if ctrl && c.eq_ignore_ascii_case(&'u') => {
                    self.search.clear();
                    changed = true;
                }
                KeyCode::Char(c) if !ctrl && !blocked => {
                    self.search.insert_char(c);
                    changed = true;
                }
                _ => {}
            }
            if changed {
                self.refresh_search();
            }
            self.force_redraw = true;
            Vec::new()
        } else {
            // 导航态：n 下一个、N 上一个、Esc 退出（清除高亮并保留滚动位置）。
            match key.code {
                KeyCode::Esc => {
                    self.exit_search();
                }
                KeyCode::Char('n') if !blocked => {
                    self.search.next_match();
                    self.reveal_current_search_match();
                    self.update_search_status();
                    self.force_redraw = true;
                }
                KeyCode::Char('N') if !blocked => {
                    self.search.prev_match();
                    self.reveal_current_search_match();
                    self.update_search_status();
                    self.force_redraw = true;
                }
                KeyCode::Backspace => {
                    // 方便回到输入态继续修改查询词。
                    self.search.editing = true;
                    self.force_redraw = true;
                }
                _ => {}
            }
            Vec::new()
        }
    }

    // ---- R11 终端 URL 识别与打开 ----------------------------------------

    /// 当前视口内的唯一 URL 列表（按首次出现顺序去重）。
    pub fn viewport_unique_urls(&self) -> Vec<String> {
        let Some(rec) = self.active_session() else {
            return Vec::new();
        };
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for u in rec.term.visible_urls() {
            if seen.insert(u.url.clone()) {
                out.push(u.url);
            }
        }
        out
    }

    /// 打开当前视口 URL：1 个直接打开，多个弹出列表选择，没有则状态栏提示。
    pub fn open_url_from_viewport(&mut self) -> Vec<Action> {
        if self.active_session().is_none() {
            self.set_status("没有活动会话", StatusKind::Info);
            return Vec::new();
        }
        let urls = self.viewport_unique_urls();
        if urls.is_empty() {
            self.set_status("当前视口没有 URL", StatusKind::Info);
            return Vec::new();
        }
        if urls.len() == 1 {
            return vec![Action::OpenUrl { url: urls[0].clone() }];
        }
        self.modal = Some(Modal::UrlChooser(UrlChooserModal { urls, selected: 0 }));
        self.force_redraw = true;
        Vec::new()
    }

    /// 视口单元格命中的 URL（用于 Ctrl+左键点击）。
    pub fn url_at_viewport_cell(&self, col: u16, row: u16) -> Option<String> {
        let rec = self.active_session()?;
        rec.term
            .visible_urls()
            .into_iter()
            .find(|u| u.row == row && col >= u.col_start && col < u.col_end)
            .map(|u| u.url)
    }

    /// 处理 URL 打开任务结果：成功提示；失败复制到剪贴板并提示原因。
    pub fn on_url_open_result(&mut self, url: &str, result: Result<(), String>) {
        let url_clean = crate::url::sanitize_status_text(url);
        match result {
            Ok(()) => {
                self.set_status(format!("已打开 {url_clean}"), StatusKind::Success);
            }
            Err(reason) => {
                let reason_clean = crate::url::sanitize_status_text(&reason);
                match self.clipboard.copy(url) {
                    Ok(()) => {
                        self.set_status(format!("已复制（无法打开：{reason_clean}）"), StatusKind::Error);
                    }
                    Err(e) => {
                        let copy_err = crate::url::sanitize_status_text(&e.to_string());
                        self.set_status(
                            format!("无法打开：{reason_clean}；复制到剪贴板失败：{copy_err}"),
                            StatusKind::Error,
                        );
                    }
                }
            }
        }
        self.force_redraw = true;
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
    pub fn paste_from_clipboard(&mut self) -> Result<Option<(SessionId, Vec<u8>)>, String> {
        let text = self.clipboard.paste().map_err(|e| e.to_string())?;
        if text.is_empty() {
            return Err("剪贴板是空的".to_string());
        }
        let Some(rec) = self.active_session().filter(|r| r.is_connected()) else {
            return Err("没有活动的会话".to_string());
        };
        let mode = rec.term.mode();
        let bytes = crate::keys::encode_paste_for_mode(&text, &mode);
        Ok(Some((rec.id, bytes)))
    }

    /// 读取主选区（Linux）或回退剪贴板并生成远端字节；中键粘贴复用 bracketed paste 流程。
    pub fn paste_from_primary(&mut self) -> Result<Option<(SessionId, Vec<u8>)>, String> {
        let text = self.clipboard.paste_primary().map_err(|e| e.to_string())?;
        if text.is_empty() {
            return Err("剪贴板是空的".to_string());
        }
        let Some(rec) = self.active_session().filter(|r| r.is_connected()) else {
            return Err("没有活动的会话".to_string());
        };
        let mode = rec.term.mode();
        let bytes = crate::keys::encode_paste_for_mode(&text, &mode);
        Ok(Some((rec.id, bytes)))
    }

    /// 在完整帮助中循环定位搜索匹配（回绕）；无匹配时仅提示且不移动滚动位置。
    pub fn help_cycle_match(&mut self, backward: bool) -> bool {
        let query = self.help_query.trim().to_lowercase();
        if query.is_empty() {
            self.set_status("请输入帮助搜索词", StatusKind::Info);
            return false;
        }
        let lines = keymap::help_lines(self, 106);
        let hits: Vec<usize> = lines
            .iter()
            .enumerate()
            .filter(|(_, line)| line.text.to_lowercase().contains(&query))
            .map(|(i, _)| i)
            .collect();
        if hits.is_empty() {
            self.help_match_index = None;
            self.set_status(format!("帮助中未找到 “{}”", self.help_query.trim()), StatusKind::Info);
            return false;
        }
        let count = hits.len();
        let next = match self.help_match_index.filter(|idx| *idx < count) {
            Some(idx) if backward => (idx + count - 1) % count,
            Some(idx) => (idx + 1) % count,
            None if backward => count - 1,
            None => 0,
        };
        self.help_match_index = Some(next);
        self.help_scroll = hits[next].min(self.help_max_scroll);
        self.set_status(format!("匹配 {}/{}", next + 1, count), StatusKind::Info);
        self.force_redraw = true;
        true
    }

    /// 模态框按键处理。
    fn handle_modal_key(&mut self, key: KeyEvent) -> Vec<Action> {
        let mut actions = Vec::new();
        let Some(modal) = self.modal.take() else {
            return actions;
        };
        match modal {
            Modal::MasterPassword(mut m) => {
                clamp_input_cursor(&m.input, &mut m.cursor);
                match key.code {
                    // 主密码是必须输入的秘密：Esc 被忽略并保留已输入内容/光标。
                    KeyCode::Esc => {
                        self.modal = Some(Modal::MasterPassword(m));
                    }
                    KeyCode::Enter => {
                        if m.confirm {
                            actions.push(Action::SubmitMasterPassword {
                                password: m.input.clone(),
                                confirm: true,
                            });
                        } else {
                            m.confirm = true;
                            m.input.clear();
                            m.cursor = 0;
                            m.error = None;
                            self.modal = Some(Modal::MasterPassword(m));
                        }
                    }
                    KeyCode::Left => {
                        m.cursor = m.cursor.saturating_sub(1);
                        self.modal = Some(Modal::MasterPassword(m));
                    }
                    KeyCode::Right => {
                        if m.cursor < input_char_len(&m.input) {
                            m.cursor += 1;
                        }
                        self.modal = Some(Modal::MasterPassword(m));
                    }
                    KeyCode::Home => {
                        m.cursor = 0;
                        self.modal = Some(Modal::MasterPassword(m));
                    }
                    KeyCode::End => {
                        m.cursor = input_char_len(&m.input);
                        self.modal = Some(Modal::MasterPassword(m));
                    }
                    KeyCode::Backspace => {
                        backspace_input(&mut m.input, &mut m.cursor);
                        self.modal = Some(Modal::MasterPassword(m));
                    }
                    KeyCode::Char(c) => {
                        insert_input_char(&mut m.input, &mut m.cursor, c);
                        self.modal = Some(Modal::MasterPassword(m));
                    }
                    _ => {
                        self.modal = Some(Modal::MasterPassword(m));
                    }
                }
            }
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
                    match self.validate_host_draft(&h.draft, h.is_new) {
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
                            if h.field == HOST_AUTH_FIELD {
                                // 认证方式：循环切换。
                                h.draft.auth = match h.draft.auth {
                                    AuthKind::Password => AuthKind::Key,
                                    AuthKind::Key => AuthKind::KeyOrPassword,
                                    AuthKind::KeyOrPassword => AuthKind::Password,
                                };
                                self.modal = Some(Modal::HostEditor(h));
                            } else if h.field == HOST_FAVORITE_FIELD {
                                h.draft.favorite = !h.draft.favorite;
                                self.modal = Some(Modal::HostEditor(h));
                            } else if h.field == HOST_CREDENTIAL_FIELD {
                                // 凭证字段：打开多选配对弹窗。
                                self.open_credential_pairing(h);
                            } else if h.field == HOST_GROUP_FIELD {
                                self.open_group_chooser(h);
                            } else if h.field == HOST_COLOR_FIELD {
                                self.open_host_color_picker(h);
                            } else if h.field == HOST_JUMP_FIELD {
                                // 跳板机字段：打开跳板机选择列表（已有主机 / 无）。
                                self.open_jump_chooser(h);
                            } else if h.field == HOST_PROXY_CRED_FIELD {
                                // 代理凭证字段：打开代理凭证选择列表。
                                self.open_proxy_credential_chooser(h);
                            } else {
                                h.editing = true;
                                h.error = None;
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
                        _ => {
                            self.modal = Some(Modal::HostEditor(h));
                        }
                    }
                }
            }
            Modal::PlaintextVerify(mut v) => {
                if v.verifying {
                    if key.code == KeyCode::Esc {
                        let id = self.plaintext_pending_id.take();
                        self.plaintext_verify_rx = None;
                        self.open_credential_manager_selected(id.as_deref());
                    } else {
                        self.modal = Some(Modal::PlaintextVerify(v));
                    }
                } else {
                    match key.code {
                        KeyCode::Esc => {
                            let id = self.plaintext_pending_id.take();
                            self.plaintext_verify_rx = None;
                            self.open_credential_manager_selected(id.as_deref());
                        }
                        KeyCode::Enter => {
                            let pw = std::mem::replace(&mut v.input, Zeroizing::new(String::new()));
                            if pw.is_empty() {
                                v.error = Some("请输入主密码".to_string());
                                self.modal = Some(Modal::PlaintextVerify(v));
                            } else {
                                self.modal = Some(Modal::PlaintextVerify(v));
                                if let Err(e) = self.start_plaintext_verification(pw) {
                                    if let Some(Modal::PlaintextVerify(v)) = self.modal.as_mut() {
                                        v.error = Some(e);
                                    }
                                }
                            }
                        }
                        KeyCode::Backspace => {
                            v.input.pop();
                            v.error = None;
                            self.modal = Some(Modal::PlaintextVerify(v));
                        }
                        KeyCode::Char(c)
                            if !key.modifiers.intersects(
                                KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER,
                            ) =>
                        {
                            v.input.push(c);
                            v.error = None;
                            self.modal = Some(Modal::PlaintextVerify(v));
                        }
                        _ => self.modal = Some(Modal::PlaintextVerify(v)),
                    }
                }
            }
            Modal::CredentialManager(mut m) => {
                if m.delete_target.is_some() {
                    match key.code {
                        KeyCode::Esc | KeyCode::Char('n') => {
                            m.delete_target = None;
                            m.error = None;
                            self.modal = Some(Modal::CredentialManager(m));
                        }
                        KeyCode::Enter | KeyCode::Char('y') => {
                            if let Some(id) = m.delete_target.clone() {
                                actions.push(Action::DeleteCredential { id });
                            }
                        }
                        _ => {
                            self.modal = Some(Modal::CredentialManager(m));
                        }
                    }
                } else {
                    match key.code {
                        KeyCode::Esc => {
                            self.clear_plaintext_render_state();
                        }
                        KeyCode::Char('p') => {
                            self.modal = Some(Modal::CredentialManager(m));
                            self.request_credential_plaintext_toggle();
                        }
                        KeyCode::Up | KeyCode::Char('k') => {
                            m.selected = m.selected.saturating_sub(1);
                            m.error = None;
                            self.modal = Some(Modal::CredentialManager(m));
                        }
                        KeyCode::Down | KeyCode::Char('j') => {
                            if m.selected + 1 < m.entries.len() {
                                m.selected += 1;
                            }
                            m.error = None;
                            self.modal = Some(Modal::CredentialManager(m));
                        }
                        KeyCode::Home | KeyCode::Char('g') => {
                            m.selected = 0;
                            m.error = None;
                            self.modal = Some(Modal::CredentialManager(m));
                        }
                        KeyCode::End | KeyCode::Char('G') => {
                            m.selected = m.entries.len().saturating_sub(1);
                            m.error = None;
                            self.modal = Some(Modal::CredentialManager(m));
                        }
                        KeyCode::Char('n') => {
                            self.open_credential_editor_from_manager(None);
                        }
                        KeyCode::Char('e') | KeyCode::Enter => {
                            let id = m.entries.get(m.selected).map(|r| r.id.clone());
                            if let Some(id) = id {
                                self.open_credential_editor_from_manager(Some(id));
                            } else {
                                m.error = Some("没有可编辑的凭证".to_string());
                                self.modal = Some(Modal::CredentialManager(m));
                            }
                        }
                        KeyCode::Char('d') => {
                            if let Some(row) = m.entries.get(m.selected).cloned() {
                                if let Some(msg) = self.credential_delete_blocked_message(&row.id) {
                                    m.error = Some(msg);
                                } else {
                                    m.error = None;
                                    m.delete_target = Some(row.id);
                                }
                            }
                            self.modal = Some(Modal::CredentialManager(m));
                        }
                        _ => {
                            self.modal = Some(Modal::CredentialManager(m));
                        }
                    }
                }
            }
            Modal::CredentialEditor(mut e) => {
                let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
                let blocked = key.modifiers.intersects(KeyModifiers::ALT | KeyModifiers::SUPER);
                if ctrl && matches!(key.code, KeyCode::Char('s') | KeyCode::Char('S')) {
                    match self.validate_credential_editor(&e) {
                        Ok(()) => {
                            actions.push(Action::SaveCredential { editor: Box::new(e) });
                        }
                        Err(msg) => {
                            e.error = Some(msg);
                            e.editing = false;
                            self.modal = Some(Modal::CredentialEditor(e));
                        }
                    }
                    return actions;
                }
                if e.editing {
                    match key.code {
                        KeyCode::Enter | KeyCode::Esc => {
                            e.editing = false;
                            self.modal = Some(Modal::CredentialEditor(e));
                        }
                        KeyCode::Backspace => {
                            if let Some(v) = e.field_value_mut() {
                                v.pop();
                            }
                            self.modal = Some(Modal::CredentialEditor(e));
                        }
                        KeyCode::Char(c) if !ctrl && !blocked => {
                            if let Some(v) = e.field_value_mut() {
                                v.push(c);
                            }
                            self.modal = Some(Modal::CredentialEditor(e));
                        }
                        _ => {
                            self.modal = Some(Modal::CredentialEditor(e));
                        }
                    }
                } else {
                    let count = e.field_count();
                    match key.code {
                        KeyCode::Esc => {
                            self.return_from_credential_editor(e.return_to);
                        }
                        KeyCode::Enter => {
                            if e.id.is_some() && e.field == 4 {
                                e.clear_password = !e.clear_password;
                                self.modal = Some(Modal::CredentialEditor(e));
                            } else if e.id.is_some() && e.field == 5 {
                                e.clear_key_passphrase = !e.clear_key_passphrase;
                                self.modal = Some(Modal::CredentialEditor(e));
                            } else if CredentialEditorModal::is_text_field(e.field) {
                                e.editing = true;
                                e.error = None;
                                self.modal = Some(Modal::CredentialEditor(e));
                            } else {
                                self.modal = Some(Modal::CredentialEditor(e));
                            }
                        }
                        KeyCode::Up => {
                            e.field = e.field.saturating_sub(1);
                            self.modal = Some(Modal::CredentialEditor(e));
                        }
                        KeyCode::Down => {
                            if e.field + 1 < count {
                                e.field += 1;
                            }
                            self.modal = Some(Modal::CredentialEditor(e));
                        }
                        KeyCode::Tab => {
                            e.field = (e.field + 1) % count;
                            self.modal = Some(Modal::CredentialEditor(e));
                        }
                        KeyCode::BackTab => {
                            e.field = (e.field + count - 1) % count;
                            self.modal = Some(Modal::CredentialEditor(e));
                        }
                        _ => {
                            self.modal = Some(Modal::CredentialEditor(e));
                        }
                    }
                }
            }
            Modal::LoginCredentialChooser(mut c) => match key.code {
                KeyCode::Esc => {}
                KeyCode::Up | KeyCode::Char('k') => {
                    c.selected = c.selected.saturating_sub(1);
                    self.modal = Some(Modal::LoginCredentialChooser(c));
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if c.selected + 1 < c.items.len() {
                        c.selected += 1;
                    }
                    self.modal = Some(Modal::LoginCredentialChooser(c));
                }
                KeyCode::Home | KeyCode::Char('g') => {
                    c.selected = 0;
                    self.modal = Some(Modal::LoginCredentialChooser(c));
                }
                KeyCode::End | KeyCode::Char('G') => {
                    c.selected = c.items.len().saturating_sub(1);
                    self.modal = Some(Modal::LoginCredentialChooser(c));
                }
                KeyCode::Enter => {
                    if let Some(item) = c.items.get(c.selected) {
                        actions.push(Action::ConfirmLoginCredential {
                            origin: c.origin.clone(),
                            credential_id: item.credential_id.clone(),
                        });
                    } else {
                        self.modal = Some(Modal::LoginCredentialChooser(c));
                    }
                }
                _ => self.modal = Some(Modal::LoginCredentialChooser(c)),
            },
            Modal::CredentialEditChooser(mut c) => match key.code {
                KeyCode::Esc => {}
                KeyCode::Up | KeyCode::Char('k') => {
                    c.selected = c.selected.saturating_sub(1);
                    self.modal = Some(Modal::CredentialEditChooser(c));
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if c.selected + 1 < c.items.len() {
                        c.selected += 1;
                    }
                    self.modal = Some(Modal::CredentialEditChooser(c));
                }
                KeyCode::Enter => {
                    if let Some(item) = c.items.get(c.selected) {
                        let cred_id = item.id.clone();
                        let host_id = c.host_id.clone();
                        self.open_host_password_editor_for_credential(&host_id, &cred_id);
                    } else {
                        self.modal = Some(Modal::CredentialEditChooser(c));
                    }
                }
                _ => self.modal = Some(Modal::CredentialEditChooser(c)),
            },
            Modal::Settings(mut s) => {
                let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
                if s.editing {
                    match key.code {
                        KeyCode::Esc => {
                            s.editing = false;
                            s.input.clear();
                            s.error = None;
                            self.modal = Some(Modal::Settings(s));
                        }
                        KeyCode::Enter => {
                            let next = self.activate_setting_item(s);
                            self.modal = Some(Modal::Settings(next));
                        }
                        KeyCode::Backspace => {
                            s.input.pop();
                            s.error = None;
                            self.modal = Some(Modal::Settings(s));
                        }
                        KeyCode::Char(c)
                            if !ctrl
                                && !key.modifiers.intersects(KeyModifiers::ALT | KeyModifiers::SUPER) =>
                        {
                            s.input.push(c);
                            s.error = None;
                            self.modal = Some(Modal::Settings(s));
                        }
                        _ => self.modal = Some(Modal::Settings(s)),
                    }
                } else {
                    let defs = setting_defs(s.category);
                    match key.code {
                        KeyCode::Esc => {}
                        KeyCode::Left | KeyCode::BackTab => {
                            s.category =
                                (s.category + SETTING_CATEGORIES.len() - 1) % SETTING_CATEGORIES.len();
                            s.selected = 0;
                            s.error = None;
                            self.modal = Some(Modal::Settings(s));
                        }
                        KeyCode::Right | KeyCode::Tab => {
                            s.category = (s.category + 1) % SETTING_CATEGORIES.len();
                            s.selected = 0;
                            s.error = None;
                            self.modal = Some(Modal::Settings(s));
                        }
                        KeyCode::Up | KeyCode::Char('k') => {
                            s.selected = s.selected.saturating_sub(1);
                            s.error = None;
                            self.modal = Some(Modal::Settings(s));
                        }
                        KeyCode::Down | KeyCode::Char('j') => {
                            if s.selected + 1 < defs.len() {
                                s.selected += 1;
                            }
                            s.error = None;
                            self.modal = Some(Modal::Settings(s));
                        }
                        KeyCode::Enter => {
                            let next = self.activate_setting_item(s);
                            self.modal = Some(Modal::Settings(next));
                        }
                        KeyCode::Char('r') => {
                            if let Some(def) = defs.get(s.selected).copied() {
                                self.modal = Some(Modal::Confirm(ConfirmModal {
                                    message: format!("恢复设置项 “{}” 的默认值？", def.label),
                                    action: ConfirmAction::ResetSetting {
                                        category: s.category,
                                        index: s.selected,
                                        whole_category: false,
                                    },
                                }));
                            }
                        }
                        KeyCode::Char('R') => {
                            self.modal = Some(Modal::Confirm(ConfirmModal {
                                message: format!(
                                    "恢复分类 “{}” 的全部默认值？不会改动主机/凭据/转发或其它分类。",
                                    SETTING_CATEGORIES.get(s.category).copied().unwrap_or("")
                                ),
                                action: ConfirmAction::ResetSetting {
                                    category: s.category,
                                    index: 0,
                                    whole_category: true,
                                },
                            }));
                        }
                        _ => self.modal = Some(Modal::Settings(s)),
                    }
                }
            }
            Modal::GroupManager(mut m) => {
                let rows = self.group_rows();
                match key.code {
                    KeyCode::Esc | KeyCode::Char('q') => self.close_group_manager(m),
                    KeyCode::Up | KeyCode::Char('k') => {
                        m.selected = m.selected.saturating_sub(1);
                        m.error = None;
                        self.modal = Some(Modal::GroupManager(m));
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        if m.selected + 1 < rows.len() {
                            m.selected += 1;
                        }
                        m.error = None;
                        self.modal = Some(Modal::GroupManager(m));
                    }
                    KeyCode::Home | KeyCode::Char('g') => {
                        m.selected = 0;
                        self.modal = Some(Modal::GroupManager(m));
                    }
                    KeyCode::End | KeyCode::Char('G') => {
                        m.selected = rows.len().saturating_sub(1);
                        self.modal = Some(Modal::GroupManager(m));
                    }
                    KeyCode::Char('n') => {
                        self.open_group_name_editor(None, m.return_host_editor.map(|b| *b));
                    }
                    KeyCode::Char('e') | KeyCode::Enter => {
                        if let Some(row) = rows.get(m.selected) {
                            self.open_group_name_editor(
                                Some(row.name.clone()),
                                m.return_host_editor.map(|b| *b),
                            );
                        } else {
                            m.error = Some("没有可编辑的分组".to_string());
                            self.modal = Some(Modal::GroupManager(m));
                        }
                    }
                    KeyCode::Char('d') => {
                        if let Some(row) = rows.get(m.selected) {
                            self.modal = Some(Modal::Confirm(ConfirmModal {
                                message: format!(
                                    "确定删除分组 “{}” 吗？将影响 {} 台主机（置为未分组）。",
                                    row.name, row.host_count
                                ),
                                action: ConfirmAction::DeleteGroup(row.name.clone()),
                            }));
                        } else {
                            m.error = Some("没有可删除的分组".to_string());
                            self.modal = Some(Modal::GroupManager(m));
                        }
                    }
                    KeyCode::Char('c') => {
                        if let Some(row) = rows.get(m.selected) {
                            self.open_group_color_picker(&row.name);
                        } else {
                            m.error = Some("没有可设置颜色的分组".to_string());
                            self.modal = Some(Modal::GroupManager(m));
                        }
                    }
                    KeyCode::Char('m') => {
                        if let Some(row) = rows.get(m.selected) {
                            let checked =
                                self.hosts.iter().map(|h| h.group.eq_ignore_ascii_case(&row.name)).collect();
                            self.modal = Some(Modal::GroupAssign(GroupAssignModal {
                                group: row.name.clone(),
                                selected: 0,
                                checked,
                                error: None,
                            }));
                        } else {
                            m.error = Some("没有可分配主机的分组".to_string());
                            self.modal = Some(Modal::GroupManager(m));
                        }
                    }
                    _ => self.modal = Some(Modal::GroupManager(m)),
                }
            }
            Modal::GroupNameEditor(mut e) => {
                let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
                if ctrl && matches!(key.code, KeyCode::Char('s') | KeyCode::Char('S')) {
                    let _ = self.save_group_name_editor(e);
                } else {
                    match key.code {
                        KeyCode::Esc => self.cancel_group_name_editor(e),
                        KeyCode::Up => {
                            e.field = e.field.saturating_sub(1);
                            e.error = None;
                            self.modal = Some(Modal::GroupNameEditor(e));
                        }
                        KeyCode::Down | KeyCode::Tab => {
                            e.field = (e.field + 1) % 2;
                            e.error = None;
                            self.modal = Some(Modal::GroupNameEditor(e));
                        }
                        KeyCode::BackTab => {
                            e.field = (e.field + 1) % 2;
                            e.error = None;
                            self.modal = Some(Modal::GroupNameEditor(e));
                        }
                        KeyCode::Enter if e.field == 0 => {
                            e.field = 1;
                            e.error = None;
                            self.modal = Some(Modal::GroupNameEditor(e));
                        }
                        KeyCode::Enter | KeyCode::Char(' ') if e.field == 1 => {
                            self.open_group_name_color_picker(e);
                        }
                        KeyCode::Backspace if e.field == 0 => {
                            e.input.pop();
                            e.error = None;
                            self.modal = Some(Modal::GroupNameEditor(e));
                        }
                        KeyCode::Char(c)
                            if e.field == 0
                                && !ctrl
                                && !key.modifiers.intersects(KeyModifiers::ALT | KeyModifiers::SUPER) =>
                        {
                            e.input.push(c);
                            e.error = None;
                            self.modal = Some(Modal::GroupNameEditor(e));
                        }
                        _ => self.modal = Some(Modal::GroupNameEditor(e)),
                    }
                }
            }
            Modal::GroupChooser(mut c) => match key.code {
                KeyCode::Esc => self.modal = Some(Modal::HostEditor(*c.host_editor)),
                KeyCode::Up | KeyCode::Char('k') => {
                    c.selected = c.selected.saturating_sub(1);
                    self.modal = Some(Modal::GroupChooser(c));
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if c.selected + 1 < c.items.len() {
                        c.selected += 1;
                    }
                    self.modal = Some(Modal::GroupChooser(c));
                }
                KeyCode::Enter => {
                    let idx = c.selected;
                    self.activate_group_chooser_item(c, idx);
                }
                _ => self.modal = Some(Modal::GroupChooser(c)),
            },
            Modal::GroupAssign(mut a) => match key.code {
                KeyCode::Esc => {
                    let selected = self
                        .group_rows()
                        .iter()
                        .position(|g| g.name.eq_ignore_ascii_case(&a.group))
                        .unwrap_or(0);
                    self.modal = Some(Modal::GroupManager(GroupManagerModal {
                        selected,
                        error: None,
                        return_host_editor: None,
                    }));
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    a.selected = a.selected.saturating_sub(1);
                    self.modal = Some(Modal::GroupAssign(a));
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if a.selected + 1 < a.checked.len() {
                        a.selected += 1;
                    }
                    self.modal = Some(Modal::GroupAssign(a));
                }
                KeyCode::Char(' ') | KeyCode::Enter => {
                    if let Some(slot) = a.checked.get_mut(a.selected) {
                        *slot = !*slot;
                    }
                    self.modal = Some(Modal::GroupAssign(a));
                }
                KeyCode::Char('s') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    let checked_ids: Vec<String> = self
                        .hosts
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| a.checked.get(*i).copied().unwrap_or(false))
                        .map(|(_, h)| h.id.clone())
                        .collect();
                    match self.assign_hosts_to_group(&a.group, &checked_ids) {
                        Ok(()) => {
                            let selected = self
                                .group_rows()
                                .iter()
                                .position(|g| g.name.eq_ignore_ascii_case(&a.group))
                                .unwrap_or(0);
                            self.modal = Some(Modal::GroupManager(GroupManagerModal {
                                selected,
                                error: None,
                                return_host_editor: None,
                            }));
                        }
                        Err(err) => {
                            a.error = Some(err);
                            self.modal = Some(Modal::GroupAssign(a));
                        }
                    }
                }
                _ => self.modal = Some(Modal::GroupAssign(a)),
            },
            Modal::ColorPicker(mut p) => {
                if p.custom_active {
                    match key.code {
                        KeyCode::Esc => {
                            p.custom_active = false;
                            p.error = None;
                            self.modal = Some(Modal::ColorPicker(p));
                        }
                        KeyCode::Enter => {
                            let _ = self.submit_color_picker_custom(p);
                        }
                        KeyCode::Backspace => {
                            p.custom_input.pop();
                            p.error = None;
                            self.modal = Some(Modal::ColorPicker(p));
                        }
                        KeyCode::Char(c)
                            if !key.modifiers.intersects(
                                KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER,
                            ) =>
                        {
                            p.custom_input.push(c);
                            p.error = None;
                            self.modal = Some(Modal::ColorPicker(p));
                        }
                        _ => self.modal = Some(Modal::ColorPicker(p)),
                    }
                } else {
                    match key.code {
                        KeyCode::Esc => self.cancel_color_picker(p),
                        KeyCode::Up | KeyCode::Char('k') => {
                            p.selected = p.selected.saturating_sub(1);
                            p.error = None;
                            self.modal = Some(Modal::ColorPicker(p));
                        }
                        KeyCode::Down | KeyCode::Char('j') => {
                            if p.selected + 1 < p.items.len() {
                                p.selected += 1;
                            }
                            p.error = None;
                            self.modal = Some(Modal::ColorPicker(p));
                        }
                        KeyCode::Enter => {
                            let idx = p.selected;
                            self.activate_color_picker_item(p, idx);
                        }
                        _ => self.modal = Some(Modal::ColorPicker(p)),
                    }
                }
            }
            Modal::HostPicker(mut p) => {
                let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
                if p.filter.active {
                    match key.code {
                        KeyCode::Esc => {
                            p.filter.reset();
                            p.error = None;
                            self.modal = Some(Modal::HostPicker(p));
                        }
                        KeyCode::Enter => {
                            let idx = p.selected;
                            actions.extend(self.confirm_host_picker(p, idx));
                        }
                        KeyCode::Backspace => {
                            p.filter.backspace();
                            self.host_picker_move_selection(&mut p, 0);
                            self.modal = Some(Modal::HostPicker(p));
                        }
                        KeyCode::Delete => {
                            p.filter.delete();
                            self.modal = Some(Modal::HostPicker(p));
                        }
                        KeyCode::Left => {
                            p.filter.move_left();
                            self.modal = Some(Modal::HostPicker(p));
                        }
                        KeyCode::Right => {
                            p.filter.move_right();
                            self.modal = Some(Modal::HostPicker(p));
                        }
                        KeyCode::Home => {
                            p.filter.move_home();
                            self.modal = Some(Modal::HostPicker(p));
                        }
                        KeyCode::End => {
                            p.filter.move_end();
                            self.modal = Some(Modal::HostPicker(p));
                        }
                        KeyCode::Char('u') if ctrl => {
                            p.filter.clear();
                            self.host_picker_move_selection(&mut p, 0);
                            self.modal = Some(Modal::HostPicker(p));
                        }
                        KeyCode::Char(c)
                            if !key.modifiers.intersects(
                                KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER,
                            ) =>
                        {
                            p.filter.insert_char(c);
                            self.host_picker_move_selection(&mut p, 0);
                            self.modal = Some(Modal::HostPicker(p));
                        }
                        _ => self.modal = Some(Modal::HostPicker(p)),
                    }
                } else {
                    match key.code {
                        KeyCode::Esc => {
                            self.modal = None;
                            self.force_redraw = true;
                        }
                        KeyCode::Up | KeyCode::Char('k') => {
                            self.host_picker_move_selection(&mut p, -1);
                            self.modal = Some(Modal::HostPicker(p));
                        }
                        KeyCode::Down | KeyCode::Char('j') => {
                            self.host_picker_move_selection(&mut p, 1);
                            self.modal = Some(Modal::HostPicker(p));
                        }
                        KeyCode::Home | KeyCode::Char('g') => {
                            self.host_picker_move_selection(&mut p, -1000);
                            self.modal = Some(Modal::HostPicker(p));
                        }
                        KeyCode::End | KeyCode::Char('G') => {
                            self.host_picker_move_selection(&mut p, 1000);
                            self.modal = Some(Modal::HostPicker(p));
                        }
                        KeyCode::Char('/') => {
                            p.filter.active = true;
                            p.filter.cursor = p.filter.char_len();
                            self.modal = Some(Modal::HostPicker(p));
                        }
                        KeyCode::Enter => {
                            let idx = p.selected;
                            actions.extend(self.confirm_host_picker(p, idx));
                        }
                        _ => self.modal = Some(Modal::HostPicker(p)),
                    }
                }
            }
            Modal::AuthRecovery(mut m) => match key.code {
                KeyCode::Esc | KeyCode::Char('n') => {
                    self.modal = None;
                    self.force_redraw = true;
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    m.selected = m.selected.saturating_sub(1);
                    self.modal = Some(Modal::AuthRecovery(m));
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if m.selected + 1 < m.options().len() {
                        m.selected += 1;
                    }
                    self.modal = Some(Modal::AuthRecovery(m));
                }
                KeyCode::Enter => {
                    let idx = m.selected;
                    self.activate_auth_recovery_option(m, idx);
                }
                _ => self.modal = Some(Modal::AuthRecovery(m)),
            },
            Modal::CredentialPair(mut p) => {
                let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
                match key.code {
                    KeyCode::Esc => self.finish_credential_pairing(p, false),
                    KeyCode::Up | KeyCode::Char('k') => {
                        p.selected = p.selected.saturating_sub(1);
                        self.modal = Some(Modal::CredentialPair(p));
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        if p.selected + 1 < p.items.len() {
                            p.selected += 1;
                        }
                        self.modal = Some(Modal::CredentialPair(p));
                    }
                    KeyCode::Char(' ') | KeyCode::Enter => {
                        if let Some(item) = p.items.get_mut(p.selected) {
                            item.checked = !item.checked;
                            p.error = None;
                        }
                        self.modal = Some(Modal::CredentialPair(p));
                    }
                    KeyCode::Char('n') if !ctrl => self.open_new_credential_from_pair(p),
                    KeyCode::Char('c') if !ctrl => {
                        for item in &mut p.items {
                            item.checked = false;
                        }
                        p.error = None;
                        self.modal = Some(Modal::CredentialPair(p));
                    }
                    KeyCode::Char('s') if ctrl => self.finish_credential_pairing(p, true),
                    _ => self.modal = Some(Modal::CredentialPair(p)),
                }
            }
            Modal::CredentialChooser(mut c) => match key.code {
                KeyCode::Esc => {
                    self.modal = Some(Modal::HostEditor(*c.host_editor));
                }
                KeyCode::Up => {
                    c.selected = c.selected.saturating_sub(1);
                    self.modal = Some(Modal::CredentialChooser(c));
                }
                KeyCode::Down => {
                    if c.selected + 1 < c.items.len() {
                        c.selected += 1;
                    }
                    self.modal = Some(Modal::CredentialChooser(c));
                }
                KeyCode::Enter => {
                    let idx = c.selected;
                    self.activate_chooser_item(c, idx);
                }
                _ => {
                    self.modal = Some(Modal::CredentialChooser(c));
                }
            },
            Modal::JumpChooser(mut c) => match key.code {
                KeyCode::Esc => {
                    self.modal = Some(Modal::HostEditor(*c.host_editor));
                }
                KeyCode::Up => {
                    c.selected = c.selected.saturating_sub(1);
                    self.modal = Some(Modal::JumpChooser(c));
                }
                KeyCode::Down => {
                    if c.selected + 1 < c.items.len() {
                        c.selected += 1;
                    }
                    self.modal = Some(Modal::JumpChooser(c));
                }
                KeyCode::Enter => {
                    let idx = c.selected;
                    self.activate_jump_chooser_item(c, idx);
                }
                _ => {
                    self.modal = Some(Modal::JumpChooser(c));
                }
            },
            Modal::ProxyAuth(mut p) => {
                let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
                let blocked = key.modifiers.intersects(KeyModifiers::ALT | KeyModifiers::SUPER);
                match key.code {
                    KeyCode::Esc => {
                        actions.push(Action::CancelCredential {
                            target: CredentialTarget::ProtocolAuth { request: p.request },
                        });
                    }
                    KeyCode::Tab | KeyCode::Up | KeyCode::Down => {
                        p.field = (p.field + 1) % 2;
                        p.error = None;
                        self.modal = Some(Modal::ProxyAuth(p));
                    }
                    KeyCode::Backspace => {
                        if p.field == 0 {
                            p.username.pop();
                        } else {
                            p.password.pop();
                        }
                        p.error = None;
                        self.modal = Some(Modal::ProxyAuth(p));
                    }
                    KeyCode::Enter => {
                        if p.field == 0 {
                            p.field = 1;
                            p.error = None;
                            self.modal = Some(Modal::ProxyAuth(p));
                        } else if p.username.trim().is_empty() || p.password.is_empty() {
                            p.error = Some("请输入代理用户名和密码".to_string());
                            self.modal = Some(Modal::ProxyAuth(p));
                        } else {
                            actions.push(Action::SubmitProxyAuth {
                                request: p.request,
                                username: p.username.trim().to_string(),
                                password: p.password,
                            });
                        }
                    }
                    KeyCode::Char(c) if !ctrl && !blocked => {
                        if p.field == 0 {
                            p.username.push(c);
                        } else {
                            p.password.push(c);
                        }
                        p.error = None;
                        self.modal = Some(Modal::ProxyAuth(p));
                    }
                    _ => {
                        self.modal = Some(Modal::ProxyAuth(p));
                    }
                }
            }
            Modal::PortForward(mut m) => {
                let rule_count = self.forwards.rules.len();
                match key.code {
                    KeyCode::Esc | KeyCode::Char('q') => {}
                    KeyCode::Up | KeyCode::Char('k') => {
                        m.selected = m.selected.saturating_sub(1);
                        m.error = None;
                        self.modal = Some(Modal::PortForward(m));
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        if m.selected + 1 < rule_count {
                            m.selected += 1;
                        }
                        m.error = None;
                        self.modal = Some(Modal::PortForward(m));
                    }
                    KeyCode::Char('a') => self.open_forward_editor(None),
                    KeyCode::Char('e') => {
                        let id = self.forwards.rules.get(m.selected).map(|r| r.id.clone());
                        if let Some(id) = id {
                            self.open_forward_editor(Some(&id));
                        } else {
                            m.error = Some("没有可编辑的转发规则".to_string());
                            self.modal = Some(Modal::PortForward(m));
                        }
                    }
                    KeyCode::Char('d') => {
                        if let Some(id) = self.forwards.rules.get(m.selected).map(|r| r.id.clone()) {
                            m.error = None;
                            actions.push(Action::DeleteForwardRule { rule_id: id });
                        } else {
                            m.error = Some("没有可删除的转发规则".to_string());
                        }
                        self.modal = Some(Modal::PortForward(m));
                    }
                    KeyCode::Enter | KeyCode::Char(' ') => {
                        if let Some(id) = self.forwards.rules.get(m.selected).map(|r| r.id.clone()) {
                            m.error = None;
                            actions.push(Action::ForwardToggle { rule_id: id });
                        } else {
                            m.error = Some("没有可操作的转发规则".to_string());
                        }
                        self.modal = Some(Modal::PortForward(m));
                    }
                    _ => {
                        self.modal = Some(Modal::PortForward(m));
                    }
                }
            }
            Modal::PortForwardEditor(mut e) => {
                let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
                let blocked = key.modifiers.intersects(KeyModifiers::ALT | KeyModifiers::SUPER);
                if ctrl && matches!(key.code, KeyCode::Char('s') | KeyCode::Char('S')) {
                    match self.validate_forward_editor(&e) {
                        Ok(rule) => {
                            actions.push(Action::SaveForwardRule { rule, is_new: e.is_new });
                        }
                        Err(msg) => {
                            e.error = Some(msg);
                            e.editing = false;
                            self.modal = Some(Modal::PortForwardEditor(e));
                        }
                    }
                    return actions;
                }
                if e.editing {
                    match key.code {
                        KeyCode::Enter | KeyCode::Esc => {
                            e.editing = false;
                            self.modal = Some(Modal::PortForwardEditor(e));
                        }
                        KeyCode::Backspace => {
                            if let Some(v) = e.field_value_mut() {
                                v.pop();
                            }
                            self.modal = Some(Modal::PortForwardEditor(e));
                        }
                        KeyCode::Char(c) if !ctrl && !blocked => {
                            if let Some(v) = e.field_value_mut() {
                                v.push(c);
                            }
                            self.modal = Some(Modal::PortForwardEditor(e));
                        }
                        _ => {
                            self.modal = Some(Modal::PortForwardEditor(e));
                        }
                    }
                } else {
                    match key.code {
                        KeyCode::Esc => self.open_forward_manager(),
                        KeyCode::Enter => match e.field {
                            1 => self.open_forward_host_chooser(e),
                            2 => {
                                e.draft.kind = e.draft.kind.next();
                                e.error = None;
                                self.modal = Some(Modal::PortForwardEditor(e));
                            }
                            7 => {
                                e.draft.auto_start = !e.draft.auto_start;
                                self.modal = Some(Modal::PortForwardEditor(e));
                            }
                            idx if PortForwardEditorModal::is_text_field(idx) => {
                                e.editing = true;
                                e.error = None;
                                self.modal = Some(Modal::PortForwardEditor(e));
                            }
                            _ => {
                                self.modal = Some(Modal::PortForwardEditor(e));
                            }
                        },
                        KeyCode::Char(' ') if e.field == 7 => {
                            e.draft.auto_start = !e.draft.auto_start;
                            self.modal = Some(Modal::PortForwardEditor(e));
                        }
                        KeyCode::Up => {
                            e.field = e.field.saturating_sub(1);
                            self.modal = Some(Modal::PortForwardEditor(e));
                        }
                        KeyCode::Down => {
                            if e.field + 1 < FORWARD_FIELDS.len() {
                                e.field += 1;
                            }
                            self.modal = Some(Modal::PortForwardEditor(e));
                        }
                        KeyCode::Tab => {
                            e.field = (e.field + 1) % FORWARD_FIELDS.len();
                            self.modal = Some(Modal::PortForwardEditor(e));
                        }
                        KeyCode::BackTab => {
                            e.field = (e.field + FORWARD_FIELDS.len() - 1) % FORWARD_FIELDS.len();
                            self.modal = Some(Modal::PortForwardEditor(e));
                        }
                        _ => {
                            self.modal = Some(Modal::PortForwardEditor(e));
                        }
                    }
                }
            }
            Modal::ForwardHostChooser(mut c) => {
                let host_count = self.hosts.len();
                match key.code {
                    KeyCode::Esc => {
                        self.modal = Some(Modal::PortForwardEditor(*c.editor));
                    }
                    KeyCode::Up | KeyCode::Char('k') => {
                        c.selected = c.selected.saturating_sub(1);
                        self.modal = Some(Modal::ForwardHostChooser(c));
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        if c.selected + 1 < host_count {
                            c.selected += 1;
                        }
                        self.modal = Some(Modal::ForwardHostChooser(c));
                    }
                    KeyCode::Enter => {
                        let idx = c.selected;
                        self.activate_forward_host_chooser_item(c, idx);
                    }
                    _ => {
                        self.modal = Some(Modal::ForwardHostChooser(c));
                    }
                }
            }
            Modal::OverwriteConfirm(m) => {
                let choice = match key.code {
                    KeyCode::Esc | KeyCode::Char('n') => Some(OverwriteChoice::Cancel),
                    KeyCode::Enter | KeyCode::Char('y') => Some(OverwriteChoice::Overwrite),
                    KeyCode::Char('a') => Some(OverwriteChoice::OverwriteAll),
                    KeyCode::Char('s') => Some(OverwriteChoice::SkipAll),
                    KeyCode::Char('p') => Some(OverwriteChoice::Skip),
                    _ => None,
                };
                match choice {
                    Some(choice) => {
                        actions.push(Action::ResolveOverwrite { session: m.session, choice });
                    }
                    None => self.modal = Some(Modal::OverwriteConfirm(m)),
                }
            }
            Modal::LocalBrowser(mut lb) => {
                let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
                let blocked = key.modifiers.intersects(KeyModifiers::ALT | KeyModifiers::SUPER);
                if lb.path_editing {
                    match key.code {
                        KeyCode::Esc => {
                            lb.path_editing = false;
                            lb.error = None;
                            self.modal = Some(Modal::LocalBrowser(lb));
                        }
                        KeyCode::Enter => {
                            Self::local_browser_apply_path(&mut lb);
                            self.modal = Some(Modal::LocalBrowser(lb));
                        }
                        KeyCode::Backspace => {
                            lb.path_input.pop();
                            self.modal = Some(Modal::LocalBrowser(lb));
                        }
                        KeyCode::Char(c) if !ctrl && !blocked => {
                            lb.path_input.push(c);
                            self.modal = Some(Modal::LocalBrowser(lb));
                        }
                        _ => self.modal = Some(Modal::LocalBrowser(lb)),
                    }
                } else if lb.filter.active {
                    match key.code {
                        KeyCode::Esc => {
                            lb.filter.reset();
                            if !lb.entries.is_empty() {
                                lb.selected = 0;
                            }
                            self.modal = Some(Modal::LocalBrowser(lb));
                        }
                        KeyCode::Enter => {
                            lb.filter.active = false;
                            self.modal = Some(Modal::LocalBrowser(lb));
                        }
                        KeyCode::Backspace => {
                            lb.filter.backspace();
                            Self::local_browser_clamp_selection(&mut lb);
                            self.modal = Some(Modal::LocalBrowser(lb));
                        }
                        KeyCode::Delete => {
                            lb.filter.delete();
                            Self::local_browser_clamp_selection(&mut lb);
                            self.modal = Some(Modal::LocalBrowser(lb));
                        }
                        KeyCode::Left => {
                            lb.filter.move_left();
                            self.modal = Some(Modal::LocalBrowser(lb));
                        }
                        KeyCode::Right => {
                            lb.filter.move_right();
                            self.modal = Some(Modal::LocalBrowser(lb));
                        }
                        KeyCode::Home => {
                            lb.filter.move_home();
                            self.modal = Some(Modal::LocalBrowser(lb));
                        }
                        KeyCode::End => {
                            lb.filter.move_end();
                            self.modal = Some(Modal::LocalBrowser(lb));
                        }
                        KeyCode::Up => {
                            Self::local_browser_move(&mut lb, -1);
                            self.modal = Some(Modal::LocalBrowser(lb));
                        }
                        KeyCode::Down => {
                            Self::local_browser_move(&mut lb, 1);
                            self.modal = Some(Modal::LocalBrowser(lb));
                        }
                        KeyCode::Char(c) if ctrl && c.eq_ignore_ascii_case(&'u') => {
                            lb.filter.clear();
                            Self::local_browser_clamp_selection(&mut lb);
                            self.modal = Some(Modal::LocalBrowser(lb));
                        }
                        KeyCode::Char(c) if !ctrl && !blocked => {
                            lb.filter.insert_char(c);
                            Self::local_browser_clamp_selection(&mut lb);
                            self.modal = Some(Modal::LocalBrowser(lb));
                        }
                        _ => self.modal = Some(Modal::LocalBrowser(lb)),
                    }
                } else {
                    match key.code {
                        KeyCode::Esc => {
                            // 关闭本地浏览器
                        }
                        KeyCode::Char('j') | KeyCode::Down => {
                            Self::local_browser_move(&mut lb, 1);
                            self.modal = Some(Modal::LocalBrowser(lb));
                        }
                        KeyCode::Char('k') | KeyCode::Up => {
                            Self::local_browser_move(&mut lb, -1);
                            self.modal = Some(Modal::LocalBrowser(lb));
                        }
                        KeyCode::Char('g') | KeyCode::Home => {
                            if let Some(first) = lb.filtered_indices().first().copied() {
                                lb.selected = first;
                            }
                            self.modal = Some(Modal::LocalBrowser(lb));
                        }
                        KeyCode::Char('G') | KeyCode::End => {
                            if let Some(last) = lb.filtered_indices().last().copied() {
                                lb.selected = last;
                            }
                            self.modal = Some(Modal::LocalBrowser(lb));
                        }
                        KeyCode::Enter => {
                            let entry = lb.entries.get(lb.selected).cloned();
                            match entry {
                                Some(e) if e.is_dir => {
                                    Self::local_browser_goto(&mut lb, e.path);
                                    self.modal = Some(Modal::LocalBrowser(lb));
                                }
                                Some(e) if e.is_symlink => {
                                    lb.error = Some(format!("不跟随符号链接：{}", e.name));
                                    self.modal = Some(Modal::LocalBrowser(lb));
                                }
                                Some(e) => {
                                    actions
                                        .push(Action::UploadLocalPath { session: lb.session, local: e.path });
                                }
                                None => {
                                    lb.error = Some("没有选中的条目".to_string());
                                    self.modal = Some(Modal::LocalBrowser(lb));
                                }
                            }
                        }
                        KeyCode::Char(' ') => match Self::local_browser_upload_action(&lb) {
                            Ok(action) => actions.push(action),
                            Err(msg) => {
                                lb.error = Some(msg);
                                self.modal = Some(Modal::LocalBrowser(lb));
                            }
                        },
                        KeyCode::Backspace | KeyCode::Char('.') => {
                            Self::local_browser_parent(&mut lb);
                            self.modal = Some(Modal::LocalBrowser(lb));
                        }
                        KeyCode::Char('h') => {
                            Self::local_browser_toggle_hidden(&mut lb);
                            self.modal = Some(Modal::LocalBrowser(lb));
                        }
                        KeyCode::Char('/') => {
                            lb.filter.active = true;
                            lb.filter.cursor = lb.filter.char_len();
                            self.modal = Some(Modal::LocalBrowser(lb));
                        }
                        KeyCode::Char('p') => {
                            lb.path_editing = true;
                            lb.path_input = lb.cwd.display().to_string();
                            lb.error = None;
                            self.modal = Some(Modal::LocalBrowser(lb));
                        }
                        _ => self.modal = Some(Modal::LocalBrowser(lb)),
                    }
                }
            }
            Modal::Confirm(c) => match key.code {
                KeyCode::Esc | KeyCode::Char('n') => {
                    self.clear_pending_confirm(&c.action);
                    if let ConfirmAction::UpdateVaultPassword { session_id, .. } = c.action {
                        actions.push(Action::RetrySessionNow { session_id });
                    }
                }
                KeyCode::Enter => {
                    if let ConfirmAction::UpdateVaultPassword { session_id, .. } = c.action {
                        // 更新凭据库确认默认 N：Enter 不写库，直接按内存新密码重试。
                        self.clear_pending_confirm(&c.action);
                        actions.push(Action::RetrySessionNow { session_id });
                    } else {
                        if matches!(c.action, ConfirmAction::Quit) {
                            self.quit = true;
                        }
                        actions.push(Action::ConfirmAction(c.action));
                    }
                }
                KeyCode::Char('y') => {
                    if matches!(c.action, ConfirmAction::Quit) {
                        self.quit = true;
                    }
                    actions.push(Action::ConfirmAction(c.action));
                }
                _ => {
                    self.modal = Some(Modal::Confirm(c));
                }
            },
            Modal::TextInput(mut t) => {
                clamp_input_cursor(&t.input, &mut t.cursor);
                match key.code {
                    KeyCode::Esc => {}
                    KeyCode::Enter => {
                        let must_nonempty = matches!(
                            t.target,
                            TextTarget::PreConnectSecret { .. } | TextTarget::AuthFailureSecret { .. }
                        );
                        if must_nonempty && t.input.trim().is_empty() {
                            t.error = Some("请输入密码/口令".to_string());
                            self.modal = Some(Modal::TextInput(t));
                        } else {
                            actions
                                .push(Action::SubmitTextInput { input: t.input.clone(), target: t.target });
                        }
                    }
                    KeyCode::Left => {
                        t.cursor = t.cursor.saturating_sub(1);
                        self.modal = Some(Modal::TextInput(t));
                    }
                    KeyCode::Right => {
                        if t.cursor < input_char_len(&t.input) {
                            t.cursor += 1;
                        }
                        self.modal = Some(Modal::TextInput(t));
                    }
                    KeyCode::Home => {
                        t.cursor = 0;
                        self.modal = Some(Modal::TextInput(t));
                    }
                    KeyCode::End => {
                        t.cursor = input_char_len(&t.input);
                        self.modal = Some(Modal::TextInput(t));
                    }
                    KeyCode::Backspace => {
                        backspace_input(&mut t.input, &mut t.cursor);
                        self.modal = Some(Modal::TextInput(t));
                    }
                    KeyCode::Char(c) => {
                        insert_input_char(&mut t.input, &mut t.cursor, c);
                        self.modal = Some(Modal::TextInput(t));
                    }
                    _ => {
                        self.modal = Some(Modal::TextInput(t));
                    }
                }
            }
            Modal::UrlChooser(mut c) => match key.code {
                KeyCode::Esc => {}
                KeyCode::Up | KeyCode::Char('k') => {
                    c.selected = c.selected.saturating_sub(1);
                    self.modal = Some(Modal::UrlChooser(c));
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if c.selected + 1 < c.urls.len() {
                        c.selected += 1;
                    }
                    self.modal = Some(Modal::UrlChooser(c));
                }
                KeyCode::Enter => {
                    if let Some(url) = c.urls.get(c.selected).cloned() {
                        actions.push(Action::OpenUrl { url });
                    } else {
                        self.modal = Some(Modal::UrlChooser(c));
                    }
                }
                _ => {
                    self.modal = Some(Modal::UrlChooser(c));
                }
            },
            Modal::ExportConfig(mut m) => {
                let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
                let blocked = key.modifiers.intersects(KeyModifiers::ALT | KeyModifiers::SUPER);
                match key.code {
                    KeyCode::Esc => {}
                    KeyCode::Tab | KeyCode::Up | KeyCode::Down => {
                        m.field = (m.field + 1) % 3;
                        m.error = None;
                        self.modal = Some(Modal::ExportConfig(m));
                    }
                    KeyCode::BackTab => {
                        m.field = (m.field + 2) % 3;
                        m.error = None;
                        self.modal = Some(Modal::ExportConfig(m));
                    }
                    KeyCode::Backspace => {
                        if let Some(v) = m.field_value_mut() {
                            v.pop();
                        }
                        m.error = None;
                        self.modal = Some(Modal::ExportConfig(m));
                    }
                    KeyCode::Enter => {
                        if m.field < 2 {
                            m.field += 1;
                            m.error = None;
                            self.modal = Some(Modal::ExportConfig(m));
                        } else {
                            let path = m.path.clone();
                            let pw = m.password.as_str().to_string();
                            let cf = m.confirm.as_str().to_string();
                            match self.submit_export_config(&path, &pw, &cf) {
                                Ok(()) => {}
                                Err(msg) => {
                                    m.error = Some(msg);
                                    self.modal = Some(Modal::ExportConfig(m));
                                }
                            }
                        }
                    }
                    KeyCode::Char(c) if !ctrl && !blocked => {
                        if let Some(v) = m.field_value_mut() {
                            v.push(c);
                        }
                        m.error = None;
                        self.modal = Some(Modal::ExportConfig(m));
                    }
                    _ => self.modal = Some(Modal::ExportConfig(m)),
                }
            }
            Modal::ImportConfig(mut m) => {
                let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
                let blocked = key.modifiers.intersects(KeyModifiers::ALT | KeyModifiers::SUPER);
                match key.code {
                    KeyCode::Esc => {}
                    KeyCode::Tab | KeyCode::Up | KeyCode::Down => {
                        m.field = (m.field + 1) % 2;
                        m.error = None;
                        self.modal = Some(Modal::ImportConfig(m));
                    }
                    KeyCode::BackTab => {
                        m.field = (m.field + 1) % 2;
                        m.error = None;
                        self.modal = Some(Modal::ImportConfig(m));
                    }
                    KeyCode::Backspace => {
                        if let Some(v) = m.field_value_mut() {
                            v.pop();
                        }
                        m.error = None;
                        self.modal = Some(Modal::ImportConfig(m));
                    }
                    KeyCode::Enter => {
                        if m.field == 0 {
                            m.field = 1;
                            m.error = None;
                            self.modal = Some(Modal::ImportConfig(m));
                        } else {
                            let path = m.path.clone();
                            let pw = m.password.as_str().to_string();
                            match self.submit_import_config(&path, &pw) {
                                Ok(()) => {}
                                Err(_) => {
                                    // submit_import_config 已在错误时重开带错误的导入模态框。
                                }
                            }
                        }
                    }
                    KeyCode::Char(c) if !ctrl && !blocked => {
                        if let Some(v) = m.field_value_mut() {
                            v.push(c);
                        }
                        m.error = None;
                        self.modal = Some(Modal::ImportConfig(m));
                    }
                    _ => self.modal = Some(Modal::ImportConfig(m)),
                }
            }
            Modal::Locked(mut m) => {
                let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
                let blocked = key.modifiers.intersects(KeyModifiers::ALT | KeyModifiers::SUPER);
                match key.code {
                    KeyCode::Esc => {
                        self.modal = Some(Modal::Locked(m));
                    }
                    KeyCode::Enter => match self.open_vault_after_lock(&m.input) {
                        Ok(()) => {
                            self.modal = m.resume.take().map(|b| *b);
                            self.show_next_credential_request();
                        }
                        Err(msg) => {
                            m.error = Some(msg);
                            m.input.clear();
                            self.modal = Some(Modal::Locked(m));
                        }
                    },
                    KeyCode::Backspace => {
                        m.input.pop();
                        m.error = None;
                        self.modal = Some(Modal::Locked(m));
                    }
                    KeyCode::Char(c) if !ctrl && !blocked => {
                        m.input.push(c);
                        m.error = None;
                        self.modal = Some(Modal::Locked(m));
                    }
                    _ => self.modal = Some(Modal::Locked(m)),
                }
            }
            Modal::ChangeMasterPassword(mut m) => {
                let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
                let blocked = key.modifiers.intersects(KeyModifiers::ALT | KeyModifiers::SUPER);
                match key.code {
                    KeyCode::Esc => {}
                    KeyCode::Tab | KeyCode::Up | KeyCode::Down => {
                        m.field = (m.field + 1) % 3;
                        m.error = None;
                        self.modal = Some(Modal::ChangeMasterPassword(m));
                    }
                    KeyCode::BackTab => {
                        m.field = (m.field + 2) % 3;
                        m.error = None;
                        self.modal = Some(Modal::ChangeMasterPassword(m));
                    }
                    KeyCode::Backspace => {
                        m.field_value_mut().pop();
                        m.error = None;
                        self.modal = Some(Modal::ChangeMasterPassword(m));
                    }
                    KeyCode::Enter => {
                        if m.field < 2 {
                            m.field += 1;
                            m.error = None;
                            self.modal = Some(Modal::ChangeMasterPassword(m));
                        } else {
                            match self.submit_change_master_password(
                                m.old.clone(),
                                m.new.clone(),
                                m.confirm.clone(),
                            ) {
                                Ok(()) => {}
                                Err(msg) => {
                                    m.error = Some(msg);
                                    self.modal = Some(Modal::ChangeMasterPassword(m));
                                }
                            }
                        }
                    }
                    KeyCode::Char(c) if !ctrl && !blocked => {
                        m.field_value_mut().push(c);
                        m.error = None;
                        self.modal = Some(Modal::ChangeMasterPassword(m));
                    }
                    _ => self.modal = Some(Modal::ChangeMasterPassword(m)),
                }
            }
            Modal::HostKeyConfirm(mut m) => match key.code {
                KeyCode::Esc | KeyCode::Char('n') => {
                    self.decline_host_key_mismatch(&m);
                }
                KeyCode::Up | KeyCode::Left => {
                    m.selected = 0;
                    self.modal = Some(Modal::HostKeyConfirm(m));
                }
                KeyCode::Down | KeyCode::Right | KeyCode::Tab | KeyCode::BackTab => {
                    m.selected = 1;
                    self.modal = Some(Modal::HostKeyConfirm(m));
                }
                KeyCode::Enter if m.selected.min(1) == 1 => self.decline_host_key_mismatch(&m),
                KeyCode::Enter | KeyCode::Char('y') => match self.trust_host_key_mismatch(&m) {
                    Ok(action) => actions.push(action),
                    Err(msg) => {
                        m.error = Some(msg);
                        self.modal = Some(Modal::HostKeyConfirm(m));
                    }
                },
                _ => self.modal = Some(Modal::HostKeyConfirm(m)),
            },
            Modal::Snippets(mut m) => {
                let len = self.config.snippets.len();
                match key.code {
                    KeyCode::Esc | KeyCode::Char('q') => {}
                    KeyCode::Up | KeyCode::Char('k') => {
                        m.selected = m.selected.saturating_sub(1);
                        m.error = None;
                        self.modal = Some(Modal::Snippets(m));
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        if len > 0 && m.selected + 1 < len {
                            m.selected += 1;
                        }
                        m.error = None;
                        self.modal = Some(Modal::Snippets(m));
                    }
                    KeyCode::Home | KeyCode::Char('g') => {
                        m.selected = 0;
                        m.error = None;
                        self.modal = Some(Modal::Snippets(m));
                    }
                    KeyCode::End | KeyCode::Char('G') => {
                        m.selected = len.saturating_sub(1);
                        m.error = None;
                        self.modal = Some(Modal::Snippets(m));
                    }
                    KeyCode::Char('a') => self.open_snippet_editor(None),
                    KeyCode::Char('e') => {
                        if len == 0 {
                            m.error = Some("没有可编辑的快捷片段".to_string());
                            self.modal = Some(Modal::Snippets(m));
                        } else {
                            self.open_snippet_editor(Some(m.selected));
                        }
                    }
                    KeyCode::Char('d') => {
                        if len == 0 {
                            m.error = Some("没有可删除的快捷片段".to_string());
                            self.modal = Some(Modal::Snippets(m));
                        } else {
                            actions.push(Action::DeleteSnippet { index: m.selected });
                            self.modal = Some(Modal::Snippets(m));
                        }
                    }
                    KeyCode::Enter => {
                        if len == 0 {
                            m.error = Some("没有可发送的快捷片段".to_string());
                            self.modal = Some(Modal::Snippets(m));
                        } else {
                            let acts = self.send_snippet_index(m.selected);
                            if acts.is_empty() {
                                // 无活动会话等未发送：保留列表以便重试。
                                self.modal = Some(Modal::Snippets(m));
                            } else {
                                actions.extend(acts);
                            }
                        }
                    }
                    _ => self.modal = Some(Modal::Snippets(m)),
                }
            }
            Modal::SnippetEditor(mut e) => {
                let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
                let blocked = key.modifiers.intersects(KeyModifiers::ALT | KeyModifiers::SUPER);
                if ctrl && matches!(key.code, KeyCode::Char('s') | KeyCode::Char('S')) {
                    match self.validate_snippet_editor(&e) {
                        Ok(()) => actions.push(Action::SaveSnippet { editor: Box::new(e) }),
                        Err(msg) => {
                            e.error = Some(msg);
                            e.editing = false;
                            self.modal = Some(Modal::SnippetEditor(e));
                        }
                    }
                    return actions;
                }
                if e.editing {
                    match key.code {
                        KeyCode::Enter | KeyCode::Esc => {
                            e.editing = false;
                            self.modal = Some(Modal::SnippetEditor(e));
                        }
                        KeyCode::Backspace => {
                            if let Some(v) = e.field_value_mut() {
                                v.pop();
                            }
                            self.modal = Some(Modal::SnippetEditor(e));
                        }
                        KeyCode::Char(c) if !ctrl && !blocked => {
                            if let Some(v) = e.field_value_mut() {
                                v.push(c);
                            }
                            self.modal = Some(Modal::SnippetEditor(e));
                        }
                        _ => self.modal = Some(Modal::SnippetEditor(e)),
                    }
                } else {
                    match key.code {
                        KeyCode::Esc => self.open_snippet_list_selected(e.index),
                        KeyCode::Enter => {
                            if e.field == 2 {
                                e.send_newline = !e.send_newline;
                                self.modal = Some(Modal::SnippetEditor(e));
                            } else if e.field <= 1 {
                                e.editing = true;
                                e.error = None;
                                self.modal = Some(Modal::SnippetEditor(e));
                            } else {
                                self.modal = Some(Modal::SnippetEditor(e));
                            }
                        }
                        KeyCode::Up => {
                            e.field = e.field.saturating_sub(1);
                            self.modal = Some(Modal::SnippetEditor(e));
                        }
                        KeyCode::Down => {
                            if e.field + 1 < SNIPPET_FIELDS.len() {
                                e.field += 1;
                            }
                            self.modal = Some(Modal::SnippetEditor(e));
                        }
                        KeyCode::Tab => {
                            e.field = (e.field + 1) % SNIPPET_FIELDS.len();
                            self.modal = Some(Modal::SnippetEditor(e));
                        }
                        KeyCode::BackTab => {
                            e.field = (e.field + SNIPPET_FIELDS.len() - 1) % SNIPPET_FIELDS.len();
                            self.modal = Some(Modal::SnippetEditor(e));
                        }
                        _ => self.modal = Some(Modal::SnippetEditor(e)),
                    }
                }
            }
            Modal::QuickHelp => match key.code {
                KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') => {
                    self.help_scroll = 0;
                }
                KeyCode::Char('j') | KeyCode::Down => {
                    self.help_scroll = (self.help_scroll + 1).min(self.help_max_scroll);
                    self.modal = Some(Modal::QuickHelp);
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    self.help_scroll = self.help_scroll.saturating_sub(1);
                    self.modal = Some(Modal::QuickHelp);
                }
                KeyCode::PageDown => {
                    self.help_scroll = (self.help_scroll + 10).min(self.help_max_scroll);
                    self.modal = Some(Modal::QuickHelp);
                }
                KeyCode::PageUp => {
                    self.help_scroll = self.help_scroll.saturating_sub(10);
                    self.modal = Some(Modal::QuickHelp);
                }
                KeyCode::Char('H') | KeyCode::F(1) => {
                    self.help_scroll = 0;
                    self.help_search_active = false;
                    self.help_match_index = None;
                    self.help_query.clear();
                    self.modal = Some(Modal::Help);
                }
                _ => self.modal = Some(Modal::QuickHelp),
            },
            Modal::Help => {
                if self.help_search_active {
                    match key.code {
                        KeyCode::Esc => {
                            self.help_search_active = false;
                            self.help_match_index = None;
                            self.help_query.clear();
                            self.modal = Some(Modal::Help);
                        }
                        KeyCode::Enter => {
                            if self.help_query.trim().is_empty() {
                                self.set_status("请输入帮助搜索词", StatusKind::Info);
                                self.modal = Some(Modal::Help);
                            } else {
                                self.help_search_active = false;
                                self.help_match_index = None;
                                self.help_cycle_match(false);
                                self.modal = Some(Modal::Help);
                            }
                        }
                        KeyCode::Backspace => {
                            self.help_query.pop();
                            self.help_match_index = None;
                            self.modal = Some(Modal::Help);
                        }
                        KeyCode::Char(c)
                            if !key.modifiers.intersects(
                                KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER,
                            ) =>
                        {
                            self.help_query.push(c);
                            self.help_match_index = None;
                            self.modal = Some(Modal::Help);
                        }
                        _ => self.modal = Some(Modal::Help),
                    }
                } else {
                    match key.code {
                        KeyCode::Esc | KeyCode::Char('q') => {
                            self.help_scroll = 0;
                            self.help_search_active = false;
                            self.help_match_index = None;
                            self.help_query.clear();
                        }
                        KeyCode::Enter => {
                            if self.help_query.trim().is_empty() {
                                self.help_scroll = 0;
                                self.help_search_active = false;
                                self.help_match_index = None;
                                self.help_query.clear();
                            } else {
                                self.help_cycle_match(false);
                                self.modal = Some(Modal::Help);
                            }
                        }
                        KeyCode::Char('/') => {
                            self.help_search_active = true;
                            self.help_match_index = None;
                            self.help_query.clear();
                            self.modal = Some(Modal::Help);
                        }
                        KeyCode::Char('n') if !self.help_query.trim().is_empty() => {
                            self.help_cycle_match(false);
                            self.modal = Some(Modal::Help);
                        }
                        KeyCode::Char('N') if !self.help_query.trim().is_empty() => {
                            self.help_cycle_match(true);
                            self.modal = Some(Modal::Help);
                        }
                        KeyCode::Char('j') | KeyCode::Down => {
                            self.help_scroll = (self.help_scroll + 1).min(self.help_max_scroll);
                            self.modal = Some(Modal::Help);
                        }
                        KeyCode::Char('k') | KeyCode::Up => {
                            self.help_scroll = self.help_scroll.saturating_sub(1);
                            self.modal = Some(Modal::Help);
                        }
                        KeyCode::PageDown => {
                            self.help_scroll = (self.help_scroll + 10).min(self.help_max_scroll);
                            self.modal = Some(Modal::Help);
                        }
                        KeyCode::PageUp => {
                            self.help_scroll = self.help_scroll.saturating_sub(10);
                            self.modal = Some(Modal::Help);
                        }
                        KeyCode::Char('g') | KeyCode::Home => {
                            self.help_scroll = 0;
                            self.modal = Some(Modal::Help);
                        }
                        KeyCode::Char('G') | KeyCode::End => {
                            self.help_scroll = self.help_max_scroll;
                            self.modal = Some(Modal::Help);
                        }
                        _ => {
                            self.modal = Some(Modal::Help);
                        }
                    }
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

    /// 凭据库中的凭据列表（用于密码提示弹窗）：只列出有密码的凭证，
    /// 展示为 `名称（用户名）`，最后是“手动输入密码…”。
    pub fn credential_items(&self) -> Vec<CredentialItem> {
        self.credential_items_for_kind(CredentialKind::Password)
    }

    /// 按凭据请求类型列出可选的已保存凭证。
    pub fn credential_items_for_kind(&self, kind: CredentialKind) -> Vec<CredentialItem> {
        let mut items = Vec::new();
        if let Some(vault) = &self.vault {
            for (id, cred) in vault.list() {
                let has_secret = match kind {
                    CredentialKind::Password | CredentialKind::ProxyPassword => cred.password.is_some(),
                    CredentialKind::KeyPassphrase => cred.key_passphrase.is_some(),
                };
                if has_secret {
                    items.push(CredentialItem {
                        id: id.clone(),
                        label: cred.display_label(),
                        source: CredentialSource::Vault(id),
                    });
                }
            }
        }
        let manual_label = match kind {
            CredentialKind::KeyPassphrase => "手动输入口令…",
            CredentialKind::Password | CredentialKind::ProxyPassword => "手动输入密码…",
        };
        items.push(CredentialItem {
            id: "__manual__".into(),
            label: manual_label.into(),
            source: CredentialSource::Manual,
        });
        items
    }

    /// 主机编辑器的配对凭证字段摘要（名称（用户名））。
    pub fn credential_summary_for_host(&self, host: &HostConfig) -> Option<String> {
        let pairs = self.valid_paired_credentials_for_host(host);
        let labels: Vec<String> = pairs.iter().map(|(_, c)| c.display_label()).collect();
        match labels.len() {
            0 => None,
            1 => Some(labels[0].clone()),
            2 => Some(format!("{}、{}", labels[0], labels[1])),
            n => Some(format!("{}、{} 等 {n} 个", labels[0], labels[1])),
        }
    }

    /// 主机有效配对凭证（存在、去重、保序）。不删除失效引用。
    pub fn valid_paired_credentials_for_host(&self, host: &HostConfig) -> Vec<(String, Credential)> {
        let Some(vault) = &self.vault else { return Vec::new() };
        let mut out = Vec::new();
        for id in host.normalized_credential_refs() {
            if out.iter().any(|(x, _): &(String, Credential)| x == &id) {
                continue;
            }
            if let Some(cred) = vault.get(&id) {
                out.push((id, cred.clone()));
            }
        }
        out
    }

    /// 本次认证缺失的秘密类型；没有缺失时返回 None。
    pub fn missing_secret_for_host(host: &HostConfig, cred: &Credential) -> Option<CredentialKind> {
        let has_pw = cred.password.as_deref().is_some_and(|p| !p.is_empty());
        let has_kp = cred.key_passphrase.as_deref().is_some_and(|p| !p.is_empty());
        match host.auth {
            AuthKind::Password => (!has_pw).then_some(CredentialKind::Password),
            AuthKind::Key => {
                if has_kp {
                    return None;
                }
                let path = host.private_key_path.as_deref().map(str::trim).filter(|s| !s.is_empty())?;
                let path = crate::ssh::expand_tilde(path);
                match russh::keys::load_secret_key(&path, None) {
                    Ok(_) => None,
                    Err(_) => Some(CredentialKind::KeyPassphrase),
                }
            }
            AuthKind::KeyOrPassword => {
                if has_pw || has_kp {
                    return None;
                }
                // 若私钥无需口令即可读取，则无需预输入；否则让协议层按缺失请求交互。
                None
            }
        }
    }

    /// 打开登录凭证选择（连接前多配对，或失败恢复“更换凭证”）。
    pub fn open_login_credential_chooser(
        &mut self,
        origin: ConnectionOrigin,
        role: Role,
        title: &str,
        include_manual: bool,
        current_id: Option<&str>,
    ) -> bool {
        let Some(host_id) = origin.host_id(&self.sessions).map(str::to_string) else {
            self.set_status("找不到目标主机", StatusKind::Error);
            return false;
        };
        let Some(host) = self.hosts.iter().find(|h| h.id == host_id).cloned() else {
            self.set_status("找不到目标主机", StatusKind::Error);
            return false;
        };
        let host_label = host.display_name();
        let pairs = self.valid_paired_credentials_for_host(&host);
        let mut items = Vec::new();
        if pairs.is_empty() {
            if let Some(vault) = &self.vault {
                for (id, cred) in vault.list() {
                    items.push(LoginCredentialItem {
                        current: current_id == Some(id.as_str()),
                        label: cred.display_label(),
                        has_password: cred.password.as_deref().is_some_and(|p| !p.is_empty()),
                        has_key_passphrase: cred.key_passphrase.as_deref().is_some_and(|p| !p.is_empty()),
                        credential_id: Some(id),
                    });
                }
            }
        } else {
            for (id, cred) in pairs {
                items.push(LoginCredentialItem {
                    current: current_id == Some(id.as_str()),
                    label: cred.display_label(),
                    has_password: cred.password.as_deref().is_some_and(|p| !p.is_empty()),
                    has_key_passphrase: cred.key_passphrase.as_deref().is_some_and(|p| !p.is_empty()),
                    credential_id: Some(id),
                });
            }
        }
        if include_manual {
            items.push(LoginCredentialItem {
                credential_id: None,
                label: if role == Role::Jump {
                    "手动输入跳板机密码…".to_string()
                } else {
                    "手动输入…".to_string()
                },
                has_password: false,
                has_key_passphrase: false,
                current: false,
            });
        }
        if items.is_empty() {
            self.set_status("没有可用凭证（请先在凭证管理中新建）", StatusKind::Error);
            return false;
        }
        let selected = items.iter().position(|i| i.current).unwrap_or(0);
        self.menu = None;
        self.layout.menu_popup = None;
        self.layout.menu_items.clear();
        self.modal = Some(Modal::LoginCredentialChooser(LoginCredentialChooserModal {
            origin,
            host_id,
            host_label,
            title: title.to_string(),
            items,
            selected,
            include_manual,
        }));
        self.force_redraw = true;
        true
    }

    /// 把凭据请求定位到非秘密槽位。
    pub fn credential_slot_for_request(&self, request: &CredentialRequest) -> crate::session::CredentialSlot {
        let rec = self.record_by_id(request.session_id);
        match request.role {
            Role::Jump => {
                let host = rec.and_then(|r| r.jump_host.as_ref());
                crate::session::CredentialSlot::jump(
                    host.map(|h| h.id.clone()).unwrap_or_default(),
                    request.host_label.clone(),
                    request.kind,
                )
            }
            Role::Target | Role::Proxy => crate::session::CredentialSlot::target(
                rec.map(|r| r.host_id.clone()).unwrap_or_default(),
                request.host_label.clone(),
                request.kind,
            ),
        }
    }

    /// 在收到答复前记录来源元数据（仅 id / 名称，不包含秘密）。
    pub fn note_credential_source(&mut self, target: &CredentialTarget, source: &CredentialSource) {
        let CredentialTarget::ProtocolAuth { request } = target else { return };
        let slot = self.credential_slot_for_request(request);
        let (credential_id, credential_name, manual) = match source {
            CredentialSource::Vault(id) => {
                (Some(id.clone()), self.vault.as_ref().and_then(|v| v.get(id)).map(|c| c.name.clone()), false)
            }
            CredentialSource::Manual => (None, None, true),
        };
        if let Some(rec) = self.record_by_id_mut(request.session_id) {
            if rec.attempt == request.attempt {
                rec.last_credential_slot = Some(slot.clone());
                rec.creds.set_source(crate::session::CredentialSourceMeta {
                    slot,
                    credential_id,
                    credential_name,
                    manual,
                });
            }
        }
    }

    /// 当前活动会话是否处于可恢复的认证失败状态。
    pub fn active_auth_failure(&self) -> Option<(SessionId, crate::session::CredentialSlot, AuthRejectKind)> {
        let rec = self.active_session()?;
        if rec.state != SessionState::Failed {
            return None;
        }
        let kind = rec.auth_failure_kind?;
        let slot =
            rec.auth_failure_slot.clone().or_else(|| rec.last_credential_slot.clone()).unwrap_or_else(|| {
                crate::session::CredentialSlot::target(
                    rec.host_id.clone(),
                    rec.host_label.clone(),
                    match kind {
                        AuthRejectKind::Password => CredentialKind::Password,
                        _ => CredentialKind::KeyPassphrase,
                    },
                )
            });
        Some((rec.id, slot, kind))
    }

    /// 认证失败时的上下文提示（键位提示栏/状态栏使用）。
    pub fn auth_failure_hint(&self) -> Option<String> {
        let (_, _, kind) = self.active_auth_failure()?;
        Some(if kind.can_reenter_secret() {
            "p 重输密码/换凭证 · R 重试".to_string()
        } else {
            "p 更换凭证/检查私钥 · R 重试".to_string()
        })
    }

    /// 按 `p` 打开认证失败恢复菜单。
    pub fn open_auth_recovery_modal(&mut self) -> bool {
        let Some((session_id, slot, kind)) = self.active_auth_failure() else {
            return false;
        };
        self.modal = Some(Modal::AuthRecovery(AuthRecoveryModal { session_id, slot, kind, selected: 0 }));
        self.force_redraw = true;
        true
    }

    /// 认证失败占位页 `p` 的统一入口（键盘 `p` 与鼠标点击共用）。
    pub fn trigger_auth_failure_p(&mut self) -> bool {
        self.open_auth_recovery_modal()
    }

    /// 根据槽位找到目标/跳板机配置（优先当前内存配置，回退会话快照）。
    pub fn host_for_slot(
        &self,
        session_id: SessionId,
        slot: &crate::session::CredentialSlot,
    ) -> Option<HostConfig> {
        let rec = self.record_by_id(session_id)?;
        let live = self.hosts.iter().find(|h| h.id == slot.host_id).cloned();
        if slot.role == Role::Jump {
            live.or_else(|| rec.jump_host.clone())
        } else {
            live.or_else(|| Some(rec.host.clone()))
        }
    }

    /// 打开认证失败后的掩码重输框。
    pub fn open_auth_reenter_input(
        &mut self,
        session_id: SessionId,
        slot: crate::session::CredentialSlot,
        kind: AuthRejectKind,
    ) {
        let host = self.host_for_slot(session_id, &slot);
        let label = host.as_ref().map(|h| h.display_name()).unwrap_or_else(|| slot.host_label.clone());
        let target_hint = host.as_ref().map(|h| h.target()).unwrap_or_default();
        let (title, hint) = match kind {
            AuthRejectKind::Password => (
                format!("重新输入密码（{label}）"),
                format!("{target_hint}；密码以 * 掩码显示，仅本次重试使用"),
            ),
            AuthRejectKind::KeyPassphrase => (
                format!("重新输入私钥口令（{label}）"),
                format!("{target_hint}；口令以 * 掩码显示，仅本次重试使用"),
            ),
            AuthRejectKind::PublicKey => ("更换凭证".into(), "公钥被拒，请更换凭证或检查私钥路径".into()),
        };
        let credential_kind = match kind {
            AuthRejectKind::KeyPassphrase => CredentialKind::KeyPassphrase,
            _ => CredentialKind::Password,
        };
        self.modal = Some(Modal::TextInput(TextInputModal {
            title,
            hint,
            input: String::new(),
            cursor: 0,
            target: TextTarget::AuthFailureSecret { session_id, slot, kind, credential_kind },
            error: None,
        }));
        self.force_redraw = true;
    }

    /// 打开认证失败后的“更换凭证”列表（按该跳配对规则）。
    pub fn open_auth_change_credential(
        &mut self,
        session_id: SessionId,
        slot: crate::session::CredentialSlot,
    ) -> bool {
        let origin = ConnectionOrigin::Recovery { session_id, slot: slot.clone() };
        let title = format!("更换凭证（{}）", slot.host_label);
        let current = self
            .record_by_id(session_id)
            .and_then(|r| r.creds.credential_id_for(slot.role, slot.kind))
            .map(str::to_string);
        self.open_login_credential_chooser(origin, slot.role, &title, true, current.as_deref())
    }

    /// 写入认证失败后手动重输的新秘密；返回 Some((id, name)) 表示应询问是否同步更新库。
    pub fn set_auth_failure_secret(
        &mut self,
        session_id: SessionId,
        slot: &crate::session::CredentialSlot,
        auth_kind: AuthRejectKind,
        secret: Zeroizing<String>,
    ) -> Option<(String, String)> {
        let credential_kind = match auth_kind {
            AuthRejectKind::KeyPassphrase => CredentialKind::KeyPassphrase,
            _ => CredentialKind::Password,
        };
        let (prev_source, local_secret) = {
            let rec = self.record_by_id(session_id)?;
            let prev = rec
                .creds
                .source_for(slot.role, slot.kind)
                .or_else(|| rec.creds.source_for(slot.role, credential_kind))
                .cloned();
            (prev, rec.creds.secret_for(slot.role, credential_kind).map(str::to_string))
        };
        let _ = local_secret;
        let rec = self.record_by_id_mut(session_id)?;
        rec.creds.clear_hop(slot.role);
        rec.creds.set_slot_secret(slot.role, credential_kind, secret);
        let slot_for_meta = crate::session::CredentialSlot { kind: credential_kind, ..slot.clone() };
        let cred_id = prev_source.as_ref().and_then(|m| m.credential_id.clone());
        let cred_name = prev_source.as_ref().and_then(|m| m.credential_name.clone());
        rec.creds.set_source(crate::session::CredentialSourceMeta {
            slot: slot_for_meta,
            credential_id: cred_id.clone(),
            credential_name: cred_name.clone(),
            manual: cred_id.is_none(),
        });
        if cred_id.is_some() && self.vault.is_some() && !self.is_vault_locked() {
            Some((cred_id.unwrap_or_default(), cred_name.unwrap_or_else(|| "未命名凭证".to_string())))
        } else {
            None
        }
    }

    /// 认证失败更新确认选择 y：只更新对应凭证的对应秘密，保留其它字段并原子保存。
    pub fn update_vault_secret_after_auth_failure(
        &mut self,
        session_id: SessionId,
        slot: &crate::session::CredentialSlot,
    ) -> Result<(), String> {
        let (cred_id, secret, field_kind) = {
            let rec =
                self.record_by_id(session_id).ok_or_else(|| "会话已关闭，无法更新凭证库".to_string())?;
            let kind = if slot.kind == CredentialKind::KeyPassphrase
                || rec.auth_failure_kind == Some(AuthRejectKind::KeyPassphrase)
            {
                CredentialKind::KeyPassphrase
            } else {
                CredentialKind::Password
            };
            let source = rec
                .creds
                .source_for(slot.role, kind)
                .or_else(|| rec.creds.source_for(slot.role, slot.kind))
                .ok_or_else(|| "找不到本次失败所用凭据来源".to_string())?;
            let id =
                source.credential_id.clone().ok_or_else(|| "本次密码为手动输入，不写入凭据库".to_string())?;
            let secret = rec
                .creds
                .secret_for(slot.role, kind)
                .ok_or_else(|| "没有可保存的新密码".to_string())?
                .to_string();
            (id, secret, kind)
        };
        let Some(vault) = self.vault.as_mut() else {
            return Err("凭据库未启用，无法更新".to_string());
        };
        let mut cred = vault.get(&cred_id).cloned().ok_or_else(|| "找不到对应凭证".to_string())?;
        match field_kind {
            CredentialKind::KeyPassphrase => cred.key_passphrase = Some(secret),
            _ => cred.password = Some(secret),
        }
        vault.set(cred_id, cred);
        vault.save().map_err(|e| format!("保存凭据库失败：{e}"))
    }

    /// 执行认证恢复菜单选项。
    pub fn activate_auth_recovery_option(&mut self, m: AuthRecoveryModal, idx: usize) {
        let options = m.options();
        if idx >= options.len() {
            self.modal = Some(Modal::AuthRecovery(m));
            return;
        }
        let choice = options[idx];
        if choice.starts_with("重新输入") {
            self.open_auth_reenter_input(m.session_id, m.slot, m.kind);
        } else if choice.starts_with("更换凭证") {
            self.open_auth_change_credential(m.session_id, m.slot);
        } else {
            self.modal = None;
            self.force_redraw = true;
        }
    }

    /// 某个凭据目标对应的凭据类型。
    pub fn credential_kind_for_target(target: &CredentialTarget) -> CredentialKind {
        match target {
            CredentialTarget::ProtocolAuth { request } => request.kind,
            CredentialTarget::ShellPrompt { .. } => CredentialKind::Password,
        }
    }

    /// 目标（协议认证主机 / shell 会话）当前绑定的凭证 id（用于选择列表置顶）。
    pub fn bound_credential_for_target(&self, target: &CredentialTarget) -> Option<String> {
        let primary = |h: &HostConfig| {
            h.normalized_credential_refs()
                .into_iter()
                .find(|id| self.vault.as_ref().is_some_and(|v| v.get(id).is_some()))
        };
        match target {
            CredentialTarget::ProtocolAuth { request } => match request.role {
                Role::Jump => {
                    self.record_by_id(request.session_id).and_then(|r| r.jump_host.as_ref()).and_then(primary)
                }
                Role::Proxy => None,
                Role::Target => {
                    self.record_by_id(request.session_id).and_then(|r| primary(&r.host)).or_else(|| {
                        self.record_by_id(request.session_id)
                            .and_then(|r| self.hosts.iter().find(|h| h.id == r.host_id))
                            .and_then(primary)
                    })
                }
            },
            CredentialTarget::ShellPrompt { session } => {
                self.record_by_id(*session).and_then(|r| primary(&r.host))
            }
        }
    }

    /// 处理远端输出（仅接受当前 attempt 且会话尚未关闭/失败的输出）。
    pub fn on_ssh_output(&mut self, session_id: SessionId, attempt: u32, data: &[u8]) {
        let Some(rec) = self.record_by_id_mut(session_id) else {
            return;
        };
        if rec.attempt != attempt || rec.user_closed {
            return;
        }
        if !matches!(
            rec.state,
            SessionState::Pending | SessionState::Authenticating | SessionState::Connected
        ) {
            return;
        }
        rec.term.feed(data);
        self.dirty = true;
    }

    /// 把连接任务的凭据请求加入队列；若没有模态框则立即弹出第一个请求。
    pub fn enqueue_credential_request(&mut self, request: CredentialRequest) {
        let valid = self.sessions.iter().find(|r| r.id == request.session_id).is_some_and(|r| {
            r.attempt == request.attempt
                && !r.user_closed
                && matches!(
                    r.state,
                    SessionState::Pending
                        | SessionState::Authenticating
                        | SessionState::Connected
                        | SessionState::Reconnecting
                )
        });
        if !valid {
            request.answer(None);
            return;
        }
        let slot = self.credential_slot_for_request(&request);
        if let Some(rec) = self.record_by_id_mut(request.session_id) {
            rec.mark_authenticating();
            rec.last_credential_slot = Some(slot);
        }
        self.credential_queue.push_back(request);
        self.show_next_credential_request();
    }

    /// 若当前没有模态框且队列中有请求，弹出队首请求。
    pub fn show_next_credential_request(&mut self) {
        if self.modal.is_some() || self.is_vault_locked() {
            return;
        }
        let Some(request) = self.credential_queue.pop_front() else {
            return;
        };
        // 请求所属会话可能已经取消/移除。
        let still_valid = self.record_by_id(request.session_id).is_some_and(|r| {
            r.attempt == request.attempt
                && !r.user_closed
                && matches!(
                    r.state,
                    SessionState::Pending
                        | SessionState::Authenticating
                        | SessionState::Connected
                        | SessionState::Reconnecting
                )
        });
        if !still_valid {
            request.answer(None);
            return;
        }
        if request.role == Role::Proxy {
            self.open_proxy_auth_modal(request);
            return;
        }
        // 跳板机/目标分别按自身主机的配对规则解析，互不混用。
        let host = self.record_by_id(request.session_id).and_then(|rec| match request.role {
            Role::Jump => rec.jump_host.clone(),
            Role::Target => Some(rec.host.clone()),
            Role::Proxy => None,
        });
        let pairs = host.as_ref().map(|h| self.valid_paired_credentials_for_host(h)).unwrap_or_default();
        if pairs.len() == 1 {
            let (cred_id, cred) = pairs[0].clone();
            let secret = match request.kind {
                CredentialKind::Password | CredentialKind::ProxyPassword => {
                    cred.password.as_deref().filter(|p| !p.is_empty())
                }
                CredentialKind::KeyPassphrase => cred.key_passphrase.as_deref().filter(|p| !p.is_empty()),
            };
            if let Some(secret) = secret {
                let slot = self.credential_slot_for_request(&request);
                let answer = CredentialAnswer {
                    username: (!cred.username.trim().is_empty()).then(|| cred.username.trim().to_string()),
                    secret: Zeroizing::new(secret.to_string()),
                };
                if let Some(rec) = self.record_by_id_mut(request.session_id) {
                    if rec.attempt == request.attempt {
                        rec.last_credential_slot = Some(slot.clone());
                        rec.creds.set_source(crate::session::CredentialSourceMeta {
                            slot,
                            credential_id: Some(cred_id.clone()),
                            credential_name: Some(cred.name.clone()),
                            manual: false,
                        });
                        rec.creds.set_slot_secret(request.role, request.kind, answer.secret.clone());
                    }
                }
                self.set_status(
                    format!("正在使用{}配对凭证 “{}” 登录", request.role, cred.name),
                    StatusKind::Info,
                );
                request.answer(Some(answer));
                return;
            }
            // 恰好 1 个配对凭证但缺少所需秘密：只弹该缺失项手动输入，不列未配对凭证。
            let label = request.host_label.clone();
            let title = match request.kind {
                CredentialKind::KeyPassphrase => format!("输入私钥口令（{label}）"),
                _ => format!("输入密码（{label}）"),
            };
            self.modal = Some(Modal::TextInput(TextInputModal {
                title,
                hint: format!(
                    "配对凭证 “{}” 缺少{}；仅本次连接使用，不保存",
                    cred.name,
                    request.kind.label()
                ),
                input: String::new(),
                cursor: 0,
                target: TextTarget::ManualPassword {
                    target: Box::new(CredentialTarget::ProtocolAuth { request }),
                },
                error: None,
            }));
            self.force_redraw = true;
            return;
        }
        let slot = self.credential_slot_for_request(&request);
        if let Some(rec) = self.record_by_id_mut(request.session_id) {
            rec.last_credential_slot = Some(slot);
        }
        let title = if request.role == Role::Jump {
            format!("选择登录凭证（{}）", request.host_label)
        } else {
            match request.kind {
                CredentialKind::Password => "选择密码（SSH 认证）".to_string(),
                CredentialKind::KeyPassphrase => "选择私钥口令（SSH 认证）".to_string(),
                CredentialKind::ProxyPassword => "选择代理密码".to_string(),
            }
        };
        self.open_credential_picker(CredentialTarget::ProtocolAuth { request }, &title);
    }

    /// 打开代理认证输入框（用户名 + 密码；不保存配置，仅用于本次会话/重试）。
    pub fn open_proxy_auth_modal(&mut self, request: CredentialRequest) {
        let username = request.username_hint.clone().unwrap_or_default();
        let field = if username.trim().is_empty() { 0 } else { 1 };
        self.menu = None;
        self.layout.menu_popup = None;
        self.layout.menu_items.clear();
        self.modal = Some(Modal::ProxyAuth(ProxyAuthModal {
            request,
            username,
            password: String::new(),
            field,
            error: None,
        }));
        self.force_redraw = true;
    }

    /// 打开凭据选择弹窗。
    ///
    /// 当前主机绑定的凭证排在最前并默认选中（但绝不自动发送，仍需用户显式确认）。
    pub fn open_credential_picker(&mut self, target: CredentialTarget, title: &str) {
        if self.is_vault_locked() {
            self.set_status("凭据库已锁定，请先输入主密码解锁", StatusKind::Info);
            return;
        }
        let kind = Self::credential_kind_for_target(&target);
        let host = match &target {
            CredentialTarget::ProtocolAuth { request } => {
                self.record_by_id(request.session_id).and_then(|rec| match request.role {
                    Role::Jump => rec.jump_host.clone(),
                    Role::Target => Some(rec.host.clone()),
                    Role::Proxy => None,
                })
            }
            CredentialTarget::ShellPrompt { session } => {
                self.record_by_id(*session).map(|rec| rec.host.clone())
            }
        };
        let pairs = host.as_ref().map(|h| self.valid_paired_credentials_for_host(h)).unwrap_or_default();
        let mut items = Vec::new();
        if pairs.is_empty() {
            items = self.credential_items_for_kind(kind);
            let bound = self.bound_credential_for_target(&target);
            if let Some(bound_id) = bound {
                if let Some(pos) =
                    items.iter().position(|i| i.source == CredentialSource::Vault(bound_id.clone()))
                {
                    let item = items.remove(pos);
                    items.insert(0, item);
                }
            }
        } else {
            // 配对主机只显示配对凭证（绝不混入未配对凭证），最后的手动项仍需显式确认。
            for (id, cred) in &pairs {
                let has_secret = match kind {
                    CredentialKind::Password | CredentialKind::ProxyPassword => {
                        cred.password.as_deref().is_some_and(|p| !p.is_empty())
                    }
                    CredentialKind::KeyPassphrase => {
                        cred.key_passphrase.as_deref().is_some_and(|p| !p.is_empty())
                    }
                };
                if !has_secret {
                    continue;
                }
                items.push(CredentialItem {
                    id: id.clone(),
                    label: cred.display_label(),
                    source: CredentialSource::Vault(id.clone()),
                });
            }
            let manual_label = match kind {
                CredentialKind::KeyPassphrase => "手动输入口令…",
                _ => "手动输入密码…",
            };
            items.push(CredentialItem {
                id: "__manual__".into(),
                label: manual_label.into(),
                source: CredentialSource::Manual,
            });
        }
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
    /// * 协议层认证：记录到 `SessionCreds` 并回传给等待中的连接任务；
    /// * 远端 shell 提示：把密码 + 回车发送到当前会话。
    pub async fn apply_credential(&mut self, target: CredentialTarget, answer: Option<CredentialAnswer>) {
        match target {
            CredentialTarget::ProtocolAuth { request } => {
                if let Some(answer) = answer {
                    let kind = request.kind;
                    let session_id = request.session_id;
                    let attempt = request.attempt;
                    if let Some(rec) = self.record_by_id_mut(session_id) {
                        if rec.attempt == attempt {
                            let role = request.role;
                            match (role, kind) {
                                (Role::Jump, CredentialKind::KeyPassphrase) => {
                                    rec.creds.jump_key_passphrase = Some(answer.secret.clone());
                                }
                                (Role::Jump, _) => {
                                    rec.creds.jump_password = Some(answer.secret.clone());
                                }
                                (_, CredentialKind::Password) => {
                                    rec.creds.password = Some(answer.secret.clone());
                                }
                                (_, CredentialKind::KeyPassphrase) => {
                                    rec.creds.key_passphrase = Some(answer.secret.clone());
                                }
                                (_, CredentialKind::ProxyPassword) => {
                                    rec.creds.proxy_user =
                                        answer.username.clone().filter(|u| !u.trim().is_empty());
                                    rec.creds.proxy_password = Some(answer.secret.clone());
                                }
                            }
                        }
                    }
                    request.answer(Some(answer));
                } else {
                    request.answer(None);
                }
            }
            CredentialTarget::ShellPrompt { session } => {
                if let Some(answer) = answer {
                    if !answer.secret.is_empty() {
                        if let Some(rec) = self.record_by_id(session) {
                            if let Some(live) = rec.live() {
                                let mut bytes = answer.secret.as_bytes().to_vec();
                                bytes.push(b'\r');
                                let _ = live.send(&bytes).await;
                                self.set_status("已发送密码", StatusKind::Success);
                            }
                        }
                    }
                }
            }
        }
    }

    /// 处理主机密钥被接受事件：更新 known_hosts 与 last_connected_at，并合并保存一次配置。
    ///
    /// 返回 `None` 表示事件属于已取消/旧 attempt（丢弃）；`Some(Ok(msg))` 为状态栏文案；
    /// `Some(Err(msg))` 表示配置保存失败。
    #[allow(clippy::too_many_arguments)]
    pub fn on_host_key_accepted(
        &mut self,
        session_id: SessionId,
        attempt: u32,
        role: Role,
        host: &str,
        port: u16,
        fingerprint: &str,
        verdict: HostKeyAcceptVerdict,
    ) -> Option<Result<String, String>> {
        let (record_host_id, record_jump_id, record_jump_label) = {
            let rec = self.record_by_id(session_id)?;
            if rec.attempt != attempt || rec.user_closed {
                return None;
            }
            (
                rec.host_id.clone(),
                rec.jump_host.as_ref().map(|h| h.id.clone()),
                rec.jump_host.as_ref().map(|h| h.display_name()),
            )
        };
        let key = format!("{host}:{port}");
        self.config.known_hosts.insert(key, fingerprint.to_string());
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        // 更新内存中的主机最近连接时间：跳板与目标分别更新各自的 host 条目。
        match role {
            Role::Jump => {
                if let Some(rec) = self.record_by_id_mut(session_id) {
                    if let Some(jh) = rec.jump_host.as_mut() {
                        if jh.host == host && jh.port == port {
                            jh.last_connected_at = now;
                        }
                    }
                }
                let updated = if let Some(jid) = record_jump_id.as_deref() {
                    if let Some(h) = self.hosts.iter_mut().find(|h| h.id == jid) {
                        if h.host == host && h.port == port {
                            h.last_connected_at = now;
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                } else {
                    false
                };
                if !updated {
                    if let Some(h) = self.hosts.iter_mut().find(|h| h.host == host && h.port == port) {
                        h.last_connected_at = now;
                    }
                }
            }
            Role::Target | Role::Proxy => {
                let is_record_host =
                    self.record_by_id(session_id).is_some_and(|r| r.host.host == host && r.host.port == port);
                if is_record_host || role == Role::Target {
                    if let Some(rec) = self.record_by_id_mut(session_id) {
                        rec.host.last_connected_at = now;
                        if let Some(h) = self.hosts.iter_mut().find(|h| h.id == record_host_id) {
                            h.last_connected_at = now;
                        }
                    }
                } else if let Some(h) = self.hosts.iter_mut().find(|h| h.host == host && h.port == port) {
                    h.last_connected_at = now;
                }
            }
        }
        let summary = match verdict {
            HostKeyAcceptVerdict::Accepted => format!("首次连接，已记录主机密钥指纹 {fingerprint}"),
            HostKeyAcceptVerdict::Matched => format!("主机密钥校验通过（{fingerprint}）"),
        };
        let status = if role == Role::Jump {
            let label = record_jump_label.unwrap_or_else(|| "跳板机".to_string());
            format!("跳板机 {label}：{summary}")
        } else {
            summary
        };
        self.rebuild_visible_hosts();
        match self.save_config_if_known() {
            Ok(()) => Some(Ok(status)),
            Err(e) => Some(Err(e)),
        }
    }

    /// 当前 Unix 时间戳（秒）；独立函数便于测试替换逻辑。
    fn now_unix(&self) -> u64 {
        SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
    }

    /// 连接成功（Ready）时更新主机 `last_connected_at` 并按当前排序重建视图、保存配置
    /// （只写 `config.toml`，不触碰 vault/forwards）。
    pub fn mark_host_connected(&mut self, host_id: &str) -> Result<(), String> {
        let now = self.now_unix();
        if let Some(h) = self.hosts.iter_mut().find(|h| h.id == host_id) {
            h.last_connected_at = now;
        }
        for rec in &mut self.sessions {
            if rec.host_id == host_id {
                rec.host.last_connected_at = now;
            }
        }
        self.config.hosts = self.hosts.clone();
        self.rebuild_visible_hosts();
        self.save_config_if_known()
    }

    /// 处理连接成功：把传输层会话挂到记录上并进入 Connected。
    pub fn on_ssh_ready(
        &mut self,
        session_id: SessionId,
        attempt: u32,
        session: Box<crate::ssh::SshSession>,
    ) -> bool {
        let Some(idx) = self.record_index_by_id(session_id) else {
            // 会话已移除：直接丢弃（Drop 会取消底层流）。
            return false;
        };
        if self.sessions[idx].attempt != attempt || self.sessions[idx].user_closed {
            return false;
        }
        let name = self.sessions[idx].host_label.clone();
        let target = self.sessions[idx].host.target();
        let mut session = session;
        let jump = session.take_jump();
        self.sessions[idx].auto_reconnect_attempts = 0;
        self.sessions[idx].attach_live(session, jump);
        if self.active.is_none() {
            self.active = Some(idx);
        }
        // R13：连接成功（Ready）更新内存 last_connected_at，并与 known_hosts 一起保存配置。
        let host_id = self.sessions[idx].host_id.clone();
        let now = self.now_unix();
        self.sessions[idx].host.last_connected_at = now;
        let save_err = self.mark_host_connected(&host_id).err();
        self.force_redraw = true;
        match save_err {
            Some(e) => {
                self.set_status(format!("已连接到 {name} ({target})，但{e}"), StatusKind::Error);
            }
            None => self.set_status(format!("已连接到 {name} ({target})"), StatusKind::Success),
        }
        true
    }

    /// 处理 `Disconnected` 终态事件。
    ///
    /// * 用户主动断开 → `Disconnected`；
    /// * 非主动且满足自动重连条件（auto_reconnect=true、max_attempts>0、非认证/主机密钥/代理/
    ///   配置类失败且仍有次数）→ 进入 `Reconnecting`、attempt+1、清空终端并返回延迟重连计划；
    /// * 重试耗尽或不可重试 → `Failed`（保留 last_error）。
    pub fn on_ssh_disconnected(
        &mut self,
        session_id: SessionId,
        attempt: u32,
        reason: SshFailure,
    ) -> Option<AutoReconnectPlan> {
        let idx = self.record_index_by_id(session_id)?;
        if self.sessions[idx].attempt != attempt {
            return None;
        }
        let user_closed = self.sessions[idx].user_closed;
        let already_disconnected = self.sessions[idx].state == SessionState::Disconnected;
        let had_sftp = self.sftp_visible && self.sftp_runtimes.contains_key(&session_id);
        let mut plan = None;
        if user_closed {
            if !already_disconnected {
                self.sessions[idx].mark_disconnected(None);
                self.sessions[idx].reload_sftp_after_reconnect = false;
                self.set_status("已断开连接", StatusKind::Info);
            }
        } else if matches!(reason, SshFailure::Cancelled) {
            if !already_disconnected {
                self.sessions[idx].mark_disconnected(Some(reason));
                self.sessions[idx].reload_sftp_after_reconnect = false;
                self.set_status("连接已断开", StatusKind::Info);
            }
        } else {
            // 认证被拒：区分密码/口令/公钥，记录槽位并清除被拒跳的旧内存秘密；强制命令模式。
            if let Some(auth_kind) = reason.auth_reject_kind() {
                let rejected_role = reason.auth_reject_role().unwrap_or(Role::Target);
                let fallback_kind = match auth_kind {
                    AuthRejectKind::KeyPassphrase | AuthRejectKind::PublicKey => {
                        CredentialKind::KeyPassphrase
                    }
                    AuthRejectKind::Password => CredentialKind::Password,
                };
                let (fallback_host_id, fallback_label) = {
                    let rec = &self.sessions[idx];
                    if rejected_role == Role::Jump {
                        let j = rec.jump_host.as_ref();
                        (
                            j.map(|h| h.id.clone()).unwrap_or_default(),
                            j.map(|h| h.display_name()).unwrap_or_else(|| "跳板机".to_string()),
                        )
                    } else {
                        (rec.host_id.clone(), rec.host_label.clone())
                    }
                };
                let slot = self.sessions[idx]
                    .last_credential_slot
                    .clone()
                    .filter(|s| s.role == rejected_role)
                    .or_else(|| {
                        self.sessions[idx].auth_failure_slot.clone().filter(|s| s.role == rejected_role)
                    })
                    .unwrap_or_else(|| crate::session::CredentialSlot {
                        role: rejected_role,
                        hop_index: u8::from(rejected_role == Role::Jump),
                        host_id: fallback_host_id,
                        host_label: fallback_label,
                        kind: fallback_kind,
                    });
                let slot = if slot.host_id.is_empty() {
                    crate::session::CredentialSlot {
                        host_id: if rejected_role == Role::Jump {
                            self.sessions[idx].jump_host.as_ref().map(|j| j.id.clone()).unwrap_or_default()
                        } else {
                            self.sessions[idx].host_id.clone()
                        },
                        ..slot
                    }
                } else {
                    slot
                };
                {
                    let rec = &mut self.sessions[idx];
                    rec.auth_failure_kind = Some(auth_kind);
                    rec.auth_failure_slot = Some(slot.clone());
                    rec.last_credential_slot = Some(slot.clone());
                    // 只清除被拒这一跳的旧秘密（目标失败保留跳板机密，反之亦然）。
                    rec.creds.clear_hop(slot.role);
                    rec.mark_failed(reason.clone());
                    rec.reload_sftp_after_reconnect = false;
                }
                self.mode = Mode::Command;
                self.focus = Focus::Terminal;
                self.set_status(
                    format!(
                        "认证失败（{}）：{}；按 p 重新输入/更换凭证，或按 R 重试",
                        slot.host_label, reason
                    ),
                    StatusKind::Error,
                );
                self.drop_credential_requests_for(session_id);
                self.force_redraw = true;
                return None;
            }
            // R7：主机密钥变更 → 确认框（每个 SessionId 只允许信任更新并重连一次）。
            if let SshFailure::HostKeyMismatch { role, host, port, expected, actual, name } = &reason {
                let already = self.sessions[idx].host_key_trust_reconnected;
                let label = if *role == Role::Jump {
                    name.clone()
                        .filter(|n| !n.trim().is_empty())
                        .or_else(|| self.sessions[idx].jump_host.as_ref().map(|j| j.display_name()))
                        .unwrap_or_else(|| host.clone())
                } else {
                    self.sessions[idx].host.display_name()
                };
                {
                    let rec = &mut self.sessions[idx];
                    rec.auth_failure_kind = None;
                    rec.auth_failure_slot = None;
                    rec.mark_failed(reason.clone());
                    rec.reload_sftp_after_reconnect = false;
                }
                if already {
                    self.set_status(
                        format!("主机密钥再次不一致（已因信任更新重连过一次，不再重复确认）：{reason}"),
                        StatusKind::Error,
                    );
                } else {
                    self.set_status(
                        format!("主机密钥不一致（{label}），请确认是否信任新指纹"),
                        StatusKind::Error,
                    );
                    self.hostkey_queue.push_back(HostKeyConfirmModal {
                        session_id,
                        attempt,
                        role: *role,
                        host: host.clone(),
                        port: *port,
                        expected: expected.clone(),
                        actual: actual.clone(),
                        label,
                        selected: 0,
                        error: None,
                    });
                    self.show_next_hostkey_confirm();
                }
                self.drop_credential_requests_for(session_id);
                self.force_redraw = true;
                return None;
            }
            let auto = self.config.general.auto_reconnect;
            let max_attempts = self.config.general.auto_reconnect_max_attempts;
            let retryable = reason.is_auto_reconnectable();
            let used = self.sessions[idx].auto_reconnect_attempts;
            if auto && max_attempts > 0 && retryable && used < max_attempts {
                let (cols, rows) = self.sessions[idx].term.size();
                let next_used = used + 1;
                {
                    let rec = &mut self.sessions[idx];
                    rec.auto_reconnect_attempts = next_used;
                    rec.begin_auto_reconnect(cols.max(20), rows.max(5));
                    rec.reload_sftp_after_reconnect = had_sftp;
                }
                let next_attempt = self.sessions[idx].attempt;
                let text = reason.to_string();
                self.set_status(
                    format!(
                        "连接中断（{text}），{} 秒后自动重连（第 {next_used}/{max_attempts} 次）…",
                        AUTO_RECONNECT_DELAY.as_secs()
                    ),
                    StatusKind::Error,
                );
                plan = Some(AutoReconnectPlan {
                    session_id,
                    attempt: next_attempt,
                    delay: AUTO_RECONNECT_DELAY,
                });
            } else {
                let text = reason.to_string();
                let exhausted = auto && max_attempts > 0 && retryable && used >= max_attempts;
                let status = if exhausted {
                    format!("自动重连已耗尽（{max_attempts} 次）：{text}")
                } else if text.starts_with("连接失败") {
                    text
                } else {
                    format!("连接失败：{text}")
                };
                let rec = &mut self.sessions[idx];
                rec.auth_failure_kind = None;
                rec.auth_failure_slot = None;
                rec.mark_failed(reason.clone());
                rec.reload_sftp_after_reconnect = false;
                self.set_status(status, StatusKind::Error);
            }
        }
        self.drop_credential_requests_for(session_id);
        self.force_redraw = true;
        plan
    }

    /// 显示队列中的下一个主机密钥确认框（仅当前无模态框时）。
    pub fn show_next_hostkey_confirm(&mut self) {
        if self.modal.is_some() {
            return;
        }
        let Some(m) = self.hostkey_queue.pop_front() else {
            return;
        };
        // 会话/尝试已过期则丢弃。
        let valid = self
            .record_by_id(m.session_id)
            .is_some_and(|r| r.attempt == m.attempt && r.state == SessionState::Failed);
        if !valid {
            self.show_next_hostkey_confirm();
            return;
        }
        self.menu = None;
        self.layout.menu_popup = None;
        self.layout.menu_items.clear();
        self.modal = Some(Modal::HostKeyConfirm(m));
        self.force_redraw = true;
    }

    /// 取消主机密钥信任：连接保持失败状态。
    pub fn decline_host_key_mismatch(&mut self, m: &HostKeyConfirmModal) {
        if let Some(rec) = self.record_by_id_mut(m.session_id) {
            if rec.attempt == m.attempt {
                rec.mark_failed(SshFailure::HostKeyMismatch {
                    role: m.role,
                    host: m.host.clone(),
                    port: m.port,
                    expected: m.expected.clone(),
                    actual: m.actual.clone(),
                    name: if m.role == Role::Jump { Some(m.label.clone()) } else { None },
                });
            }
        }
        self.set_status("已取消信任新的主机密钥，连接失败", StatusKind::Info);
        self.force_redraw = true;
        self.show_next_hostkey_confirm();
    }

    /// 信任新的主机密钥：校验 known_hosts 仍为 expected → 更新并保存配置 →
    /// 标记该 SessionId 已信任重连一次 → 切到新 attempt 的 Pending 并返回重连动作。
    ///
    /// `known_hosts` 期间被并发修改（不再等于 expected）时返回中文“已过期”错误且不做修改。
    pub fn trust_host_key_mismatch(&mut self, m: &HostKeyConfirmModal) -> Result<Action, String> {
        let key = format!("{}:{}", m.host, m.port);
        let current = self.config.known_hosts.get(&key).cloned();
        if current.as_deref() != Some(m.expected.as_str()) {
            let msg =
                format!("known_hosts 中 {key} 的指纹已发生变化（记录已过期），无法信任；请取消后重新连接");
            self.set_status(msg.clone(), StatusKind::Error);
            return Err(msg);
        }
        let Some(idx) = self.record_index_by_id(m.session_id) else {
            return Err("会话已关闭，无法重连".to_string());
        };
        if self.sessions[idx].attempt != m.attempt {
            return Err("该连接尝试已过期，无法重连".to_string());
        }
        self.config.known_hosts.insert(key, m.actual.clone());
        if let Err(e) = self.save_config_if_known() {
            // 保存失败：回滚内存中的 known_hosts。
            self.config.known_hosts.insert(format!("{}:{}", m.host, m.port), m.expected.clone());
            return Err(e);
        }
        let rec = &mut self.sessions[idx];
        rec.host_key_trust_reconnected = true;
        let (cols, rows) = rec.term.size();
        rec.start_new_attempt(cols.max(20), rows.max(5));
        let attempt = rec.attempt;
        let target = rec.host.target();
        self.drop_credential_requests_for(m.session_id);
        self.set_status(
            format!("已更新主机密钥指纹，正在重连 {target}（第 {attempt} 次）…"),
            StatusKind::Info,
        );
        self.force_redraw = true;
        Ok(Action::ReconnectTrusted { session: m.session_id })
    }

    /// 启动一条转发规则：优先活动且 Connected 且匹配 host_id 的会话，否则该 host 第一条 Connected 会话。
    pub async fn start_forward_rule(&mut self, rule_id: &str, preferred_session: Option<SessionId>) -> bool {
        let Some(rule) = self.forwards.rule(rule_id).cloned() else {
            self.set_status(format!("找不到转发规则：{rule_id}"), StatusKind::Error);
            return false;
        };
        if self.forward_running.contains_key(rule_id) {
            return true;
        }
        let pick = |this: &App| -> Option<SessionId> {
            if let Some(pref) = preferred_session {
                if let Some(rec) = this.record_by_id(pref) {
                    if rec.is_connected() && rec.host_id == rule.host_id && rec.live().is_some() {
                        return Some(rec.id);
                    }
                }
            }
            if let Some(rec) = this.active_session() {
                if rec.is_connected() && rec.host_id == rule.host_id && rec.live().is_some() {
                    return Some(rec.id);
                }
            }
            this.sessions
                .iter()
                .find(|r| r.is_connected() && r.host_id == rule.host_id && r.live().is_some())
                .map(|r| r.id)
        };
        let Some(session_id) = pick(self) else {
            self.forward_runtime_entry_mut(rule_id).status = ForwardStatus::Stopped;
            self.set_status(
                format!("请先连接主机（{}）", self.host_label_by_id(&rule.host_id)),
                StatusKind::Info,
            );
            self.force_redraw = true;
            return false;
        };
        let Some(handle) = self.record_by_id(session_id).and_then(|r| r.live().map(|l| l.handle.clone()))
        else {
            self.set_status("请先连接主机", StatusKind::Info);
            return false;
        };
        {
            let rt = self.forward_runtime_entry_mut(rule_id);
            rt.status = ForwardStatus::Starting;
            rt.actual_port = None;
            rt.session_id = Some(session_id);
            rt.stats = None;
        }
        self.force_redraw = true;
        match crate::forward::start_forward(&rule, session_id, handle, &self.forward_registry).await {
            Ok(running) => {
                let actual = running.actual_port;
                let stats = running.stats.clone();
                self.forward_running.insert(rule_id.to_string(), running);
                self.forward_pending_restart.remove(rule_id);
                let rt = self.forward_runtime_entry_mut(rule_id);
                rt.status = ForwardStatus::Running;
                rt.actual_port = Some(actual);
                rt.session_id = Some(session_id);
                rt.pending_restart = false;
                rt.stats = Some(stats);
                self.set_status(
                    format!(
                        "端口转发已启动：{} {} → {}",
                        rule.display_name(),
                        rule.bind_display(),
                        rule.target_display()
                    ),
                    StatusKind::Success,
                );
                self.force_redraw = true;
                true
            }
            Err(e) => {
                let rt = self.forward_runtime_entry_mut(rule_id);
                rt.status = ForwardStatus::Error(e.clone());
                rt.actual_port = None;
                rt.session_id = None;
                rt.stats = None;
                self.set_status(
                    format!("端口转发启动失败（{}）：{e}", rule.display_name()),
                    StatusKind::Error,
                );
                self.force_redraw = true;
                false
            }
        }
    }

    /// 停止单条规则（`user_initiated = true` 清除重连恢复标记）。
    pub async fn stop_forward_rule(&mut self, rule_id: &str, user_initiated: bool) {
        let was_active =
            self.forward_running.contains_key(rule_id) || self.forward_runtime_status(rule_id).is_active();
        if let Some(running) = self.forward_running.remove(rule_id) {
            running.stop().await;
        }
        if let Some(rt) = self.forward_runtime.get_mut(rule_id) {
            rt.status = ForwardStatus::Stopped;
            rt.actual_port = None;
            rt.session_id = None;
            rt.stats = None;
            if user_initiated {
                rt.pending_restart = false;
            }
        }
        if user_initiated || !was_active {
            self.forward_pending_restart.remove(rule_id);
        } else if was_active {
            self.forward_pending_restart.insert(rule_id.to_string());
        }
        self.force_redraw = true;
    }

    /// 会话断开/关闭时停止其关联规则；`preserve_restart` 为 true 时记录“重连后重启”。
    pub async fn stop_forwards_for_session(&mut self, session_id: SessionId, preserve_restart: bool) {
        let rule_ids: Vec<String> = self
            .forwards
            .rules
            .iter()
            .filter(|r| {
                self.forward_runtime.get(&r.id).is_some_and(|rt| rt.session_id == Some(session_id))
                    || self.forward_running.get(&r.id).is_some_and(|rf| rf.session_id == session_id)
            })
            .map(|r| r.id.clone())
            .collect();
        for rule_id in rule_ids {
            let was_running = self.forward_running.contains_key(&rule_id)
                || self.forward_runtime_status(&rule_id).is_active();
            if let Some(running) = self.forward_running.remove(&rule_id) {
                running.stop().await;
            }
            if let Some(rt) = self.forward_runtime.get_mut(&rule_id) {
                rt.status = ForwardStatus::Stopped;
                rt.actual_port = None;
                rt.session_id = None;
                rt.stats = None;
                rt.pending_restart = preserve_restart && was_running;
            }
            if preserve_restart && was_running {
                self.forward_pending_restart.insert(rule_id);
            } else if !preserve_restart {
                self.forward_pending_restart.remove(&rule_id);
            }
        }
        crate::forward::unregister_session(&self.forward_registry, session_id);
        self.force_redraw = true;
    }

    /// 新会话 Connected 后：启动该主机的 auto_start 规则，以及重连前在运行的规则。
    pub async fn restart_forwards_after_connect(&mut self, session_id: SessionId) {
        let Some(rec) = self.record_by_id(session_id) else { return };
        if !rec.is_connected() {
            return;
        }
        let host_id = rec.host_id.clone();
        let rule_ids: Vec<String> = self
            .forwards
            .rules
            .iter()
            .filter(|r| r.host_id == host_id)
            .filter(|r| {
                r.auto_start
                    || self.forward_pending_restart.contains(&r.id)
                    || self.forward_runtime.get(&r.id).is_some_and(|rt| rt.pending_restart)
            })
            .filter(|r| !self.forward_running.contains_key(&r.id))
            .map(|r| r.id.clone())
            .collect();
        for rule_id in rule_ids {
            self.forward_pending_restart.remove(&rule_id);
            if let Some(rt) = self.forward_runtime.get_mut(&rule_id) {
                rt.pending_restart = false;
            }
            self.start_forward_rule(&rule_id, Some(session_id)).await;
        }
    }

    /// 停止所有正在运行的规则（全部停止 / 退出）。
    pub async fn stop_all_running_forwards(&mut self, user_initiated: bool) {
        let ids: Vec<String> = self.forward_running.keys().cloned().collect();
        for rule_id in ids {
            self.stop_forward_rule(&rule_id, user_initiated).await;
        }
        // 清理可能残留的注册项。
        let sessions: Vec<SessionId> = self.sessions.iter().map(|r| r.id).collect();
        for sid in sessions {
            crate::forward::unregister_session(&self.forward_registry, sid);
        }
    }

    pub async fn stop_all_forwards(&mut self) {
        self.stop_all_running_forwards(false).await;
    }

    // ---- R5 SFTP 运行时、传输队列、取消重建、本地浏览器 -----------------------

    /// 解析默认下载目录：`download_dir` 不存在时回退 `$HOME` 并给出提示。
    pub fn resolve_download_dir(&self) -> (PathBuf, Option<String>) {
        let raw = crate::ssh::expand_tilde(&self.config.general.download_dir);
        if raw.is_dir() {
            return (raw, None);
        }
        if let Some(home) = dirs::home_dir() {
            if home.is_dir() {
                return (home, Some(format!("下载目录 {} 不存在，已回退到主目录", raw.display())));
            }
        }
        (raw, Some("下载目录不存在且无法找到主目录".to_string()))
    }

    fn read_local_entries(cwd: &Path, show_hidden: bool) -> Result<Vec<LocalEntry>, String> {
        let rd = std::fs::read_dir(cwd).map_err(|e| format!("读取本地目录 {} 失败：{e}", cwd.display()))?;
        let mut entries = Vec::new();
        for item in rd {
            let item = item.map_err(|e| format!("读取本地目录失败：{e}"))?;
            let name = item.file_name().to_string_lossy().to_string();
            if !show_hidden && name.starts_with('.') {
                continue;
            }
            let path = item.path();
            let meta = match std::fs::symlink_metadata(&path) {
                Ok(m) => m,
                Err(_) => continue,
            };
            let is_symlink = meta.file_type().is_symlink();
            let is_dir = if is_symlink {
                // 不跟随符号链接：符号链接按文件展示，不当作可进入目录。
                false
            } else {
                meta.is_dir()
            };
            entries.push(LocalEntry {
                name,
                path,
                is_dir,
                is_symlink,
                size: if is_dir { 0 } else { meta.len() },
            });
        }
        entries.sort_by(|a, b| {
            b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        Ok(entries)
    }

    /// 打开本地浏览器（上传选择本地文件/目录）。
    pub fn open_local_browser(&mut self, session_id: SessionId) {
        let Some(rt) = self.sftp_runtimes.get(&session_id) else {
            self.set_status("会话未打开 SFTP", StatusKind::Info);
            return;
        };
        let remote_dir = if rt.cwd.is_empty() { ".".to_string() } else { rt.cwd.clone() };
        let (cwd, notice) = self.resolve_download_dir();
        let show_hidden = self.config.general.show_hidden_files;
        let mut error = None;
        let entries = match Self::read_local_entries(&cwd, show_hidden) {
            Ok(e) => e,
            Err(e) => {
                error = Some(e);
                Vec::new()
            }
        };
        self.modal = Some(Modal::LocalBrowser(LocalBrowserModal {
            session: session_id,
            remote_dir,
            cwd,
            entries,
            selected: 0,
            show_hidden,
            filter: FilterState::default(),
            path_editing: false,
            path_input: String::new(),
            error,
            notice,
            last_click: None,
        }));
        self.force_redraw = true;
    }

    /// 本地浏览器：进入目录/切换到指定目录。
    pub fn local_browser_goto(lb: &mut LocalBrowserModal, dir: PathBuf) {
        match Self::read_local_entries(&dir, lb.show_hidden) {
            Ok(entries) => {
                lb.cwd = dir;
                lb.entries = entries;
                lb.selected = 0;
                lb.filter = FilterState::default();
                lb.path_editing = false;
                lb.path_input.clear();
                lb.error = None;
                lb.notice = None;
                lb.last_click = None;
            }
            Err(e) => {
                lb.error = Some(e);
                lb.path_editing = false;
            }
        }
    }

    /// 本地浏览器：上级目录。
    pub fn local_browser_parent(lb: &mut LocalBrowserModal) {
        if let Some(parent) = lb.cwd.parent() {
            let parent = parent.to_path_buf();
            Self::local_browser_goto(lb, parent);
        }
    }

    /// 本地浏览器：应用路径输入栏（绝对路径或 `~` 开头）。
    pub fn local_browser_apply_path(lb: &mut LocalBrowserModal) {
        let raw = lb.path_input.trim().to_string();
        if raw.is_empty() {
            lb.error = Some("路径不能为空".to_string());
            lb.path_editing = false;
            return;
        }
        let expanded = crate::ssh::expand_tilde(&raw);
        let target = if expanded.is_absolute() { expanded } else { lb.cwd.join(expanded) };
        match std::fs::symlink_metadata(&target) {
            Ok(meta) if meta.is_dir() => {
                Self::local_browser_goto(lb, target);
            }
            Ok(meta) if meta.is_file() => {
                let name = target.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                if let Some(parent) = target.parent() {
                    Self::local_browser_goto(lb, parent.to_path_buf());
                    if let Some(pos) = lb.entries.iter().position(|e| e.name == name) {
                        lb.selected = pos;
                    }
                    lb.path_editing = false;
                }
            }
            Ok(_) => {
                lb.error = Some(format!("不是文件或目录：{}", target.display()));
                lb.path_editing = false;
            }
            Err(_) => {
                lb.error = Some(format!("路径不存在：{}", target.display()));
                lb.path_editing = false;
            }
        }
    }

    /// 本地浏览器：过滤后把选中项收敛到第一个可见条目。
    pub fn local_browser_clamp_selection(lb: &mut LocalBrowserModal) {
        let visible = lb.filtered_indices();
        if visible.is_empty() {
            lb.selected = 0;
        } else if !visible.contains(&lb.selected) {
            lb.selected = visible[0];
        }
    }

    /// 本地浏览器：生成“上传当前选中条目”的动作（符号链接/空列表返回中文错误）。
    fn local_browser_upload_action(lb: &LocalBrowserModal) -> Result<Action, String> {
        let Some(entry) = lb.entries.get(lb.selected) else {
            return Err("没有选中的条目".to_string());
        };
        if entry.is_symlink {
            return Err(format!("不跟随符号链接：{}", entry.name));
        }
        Ok(Action::UploadLocalPath { session: lb.session, local: entry.path.clone() })
    }

    /// 本地浏览器：移动选中项（只在过滤后的可见条目中移动）。
    pub fn local_browser_move(lb: &mut LocalBrowserModal, delta: isize) {
        let visible = lb.filtered_indices();
        if visible.is_empty() {
            return;
        }
        let pos = visible.iter().position(|&i| i == lb.selected);
        let next_pos = match pos {
            Some(p) => {
                let n = p as isize + delta;
                if n < 0 {
                    0
                } else if n as usize >= visible.len() {
                    visible.len() - 1
                } else {
                    n as usize
                }
            }
            None => {
                if delta >= 0 {
                    0
                } else {
                    visible.len() - 1
                }
            }
        };
        lb.selected = visible[next_pos];
    }

    /// 本地浏览器：切换隐藏文件并重载当前目录。
    pub fn local_browser_toggle_hidden(lb: &mut LocalBrowserModal) {
        lb.show_hidden = !lb.show_hidden;
        let selected_name = lb.entries.get(lb.selected).map(|e| e.name.clone());
        let cwd = lb.cwd.clone();
        Self::local_browser_goto(lb, cwd);
        if let Some(name) = selected_name {
            if let Some(pos) = lb.entries.iter().position(|e| e.name == name) {
                lb.selected = pos;
            }
        }
    }

    /// 打开某会话的 SFTP 运行时（真实打开 sftp 子系统并异步列目录；重连时优先原 cwd，失败回退 home）。
    pub async fn open_sftp_session(
        &mut self,
        session_id: SessionId,
        app_tx: &mpsc::UnboundedSender<AppEvent>,
    ) {
        let live_handle = self.record_by_id(session_id).and_then(|r| {
            if r.is_connected() {
                r.live().map(|l| l.handle.clone())
            } else {
                None
            }
        });
        let Some(handle) = live_handle else {
            self.set_status("会话未连接，无法打开 SFTP", StatusKind::Info);
            return;
        };
        let show_hidden = self.config.general.show_hidden_files;
        let raw = match crate::ssh::open_sftp(&handle).await {
            Ok(s) => s,
            Err(e) => {
                self.set_status(format!("打开 SFTP 失败: {e}"), StatusKind::Error);
                return;
            }
        };
        let session = Arc::new(SftpSession::from_inner(raw));
        let resume = self.sftp_resume_cwd.remove(&session_id);
        let gen = {
            let rt = self
                .sftp_runtimes
                .entry(session_id)
                .or_insert_with(|| SftpRuntime::new(session_id, show_hidden));
            rt.generation = rt.generation.wrapping_add(1).max(1);
            rt.session = Some(session.clone());
            rt.show_hidden = show_hidden;
            rt.pending_ops = rt.pending_ops.saturating_add(1);
            rt.message = Some("正在连接 SFTP…".into());
            rt.sync_busy();
            rt.generation
        };
        self.sftp_visible = true;
        self.force_redraw = true;
        Self::spawn_initial_list(session, session_id, gen, resume, show_hidden, app_tx.clone());
    }

    fn spawn_initial_list(
        session: Arc<SftpSession>,
        session_id: SessionId,
        generation: u32,
        resume: Option<String>,
        show_hidden: bool,
        app_tx: mpsc::UnboundedSender<AppEvent>,
    ) {
        tokio::spawn(async move {
            let mut notice: Option<String> = None;
            let cwd = match resume {
                Some(dir) => match session.list(&dir, show_hidden).await {
                    Ok(entries) => {
                        let _ = app_tx.send(AppEvent::Sftp(SftpEvent::Listed {
                            session: session_id,
                            generation,
                            cwd: dir,
                            entries,
                            notice: None,
                        }));
                        return;
                    }
                    Err(e) => match session.home().await {
                        Ok(home) => {
                            notice = Some(format!("原目录 {dir} 不可用（{e}），已回到主目录"));
                            home
                        }
                        Err(e2) => {
                            let _ = app_tx.send(AppEvent::Sftp(SftpEvent::ListFailed {
                                session: session_id,
                                generation,
                                message: format!("列目录失败：{e}；无法获取家目录：{e2}"),
                            }));
                            return;
                        }
                    },
                },
                None => match session.home().await {
                    Ok(home) => home,
                    Err(e) => {
                        let _ = app_tx.send(AppEvent::Sftp(SftpEvent::ListFailed {
                            session: session_id,
                            generation,
                            message: e,
                        }));
                        return;
                    }
                },
            };
            match session.list(&cwd, show_hidden).await {
                Ok(entries) => {
                    let _ = app_tx.send(AppEvent::Sftp(SftpEvent::Listed {
                        session: session_id,
                        generation,
                        cwd,
                        entries,
                        notice,
                    }));
                }
                Err(e) => {
                    let _ = app_tx.send(AppEvent::Sftp(SftpEvent::ListFailed {
                        session: session_id,
                        generation,
                        message: e,
                    }));
                }
            }
        });
    }

    /// 为指定会话启动一次目录列举（并发安全，事件携带 generation）。
    pub fn spawn_sftp_list(
        &mut self,
        session_id: SessionId,
        path: Option<String>,
        app_tx: &mpsc::UnboundedSender<AppEvent>,
    ) -> bool {
        let Some(rt) = self.sftp_runtimes.get_mut(&session_id) else {
            return false;
        };
        let Some(session) = rt.session.clone() else {
            return false;
        };
        let generation = rt.generation;
        let target = match path {
            Some(p) if !p.is_empty() => p,
            _ => {
                if rt.cwd.is_empty() {
                    ".".to_string()
                } else {
                    rt.cwd.clone()
                }
            }
        };
        let show_hidden = rt.show_hidden;
        rt.pending_ops = rt.pending_ops.saturating_add(1);
        rt.sync_busy();
        self.force_redraw = true;
        let tx = app_tx.clone();
        tokio::spawn(async move {
            match session.list(&target, show_hidden).await {
                Ok(entries) => {
                    let _ = tx.send(AppEvent::Sftp(SftpEvent::Listed {
                        session: session_id,
                        generation,
                        cwd: target,
                        entries,
                        notice: None,
                    }));
                }
                Err(e) => {
                    let _ = tx.send(AppEvent::Sftp(SftpEvent::ListFailed {
                        session: session_id,
                        generation,
                        message: e,
                    }));
                }
            }
        });
        true
    }

    /// SFTP：进入目录（`..` 表示上一级）。
    pub fn sftp_enter_dir(
        &mut self,
        session_id: SessionId,
        path: String,
        app_tx: &mpsc::UnboundedSender<AppEvent>,
    ) {
        let target = if path == ".." {
            let cwd = self.sftp_runtimes.get(&session_id).map(|rt| rt.cwd.clone()).unwrap_or_default();
            crate::sftp::remote_parent(if cwd.is_empty() { "/" } else { &cwd })
        } else {
            path
        };
        if let Some(rt) = self.sftp_runtimes.get_mut(&session_id) {
            rt.filter = FilterState::default();
        }
        self.spawn_sftp_list(session_id, Some(target), app_tx);
    }

    /// SFTP：刷新当前目录（清空过滤）。
    pub fn sftp_refresh(&mut self, session_id: SessionId, app_tx: &mpsc::UnboundedSender<AppEvent>) {
        if let Some(rt) = self.sftp_runtimes.get_mut(&session_id) {
            rt.filter = FilterState::default();
        }
        let path = self.sftp_runtimes.get(&session_id).map(|rt| rt.cwd.clone());
        self.spawn_sftp_list(session_id, path, app_tx);
    }

    /// SFTP：新建目录（后台执行，结果带 generation 校验）。
    pub fn submit_sftp_mkdir(
        &mut self,
        session_id: SessionId,
        path: String,
        app_tx: &mpsc::UnboundedSender<AppEvent>,
    ) {
        let Some(rt) = self.sftp_runtimes.get_mut(&session_id) else {
            return;
        };
        let Some(session) = rt.session.clone() else {
            self.set_status("会话未打开 SFTP", StatusKind::Info);
            return;
        };
        let generation = rt.generation;
        rt.pending_ops = rt.pending_ops.saturating_add(1);
        rt.sync_busy();
        let tx = app_tx.clone();
        tokio::spawn(async move {
            let ev = match session.mkdir(&path).await {
                Ok(message) => {
                    SftpEvent::OperationDone { session: session_id, generation, message, refresh: true }
                }
                Err(message) => SftpEvent::OperationFailed { session: session_id, generation, message },
            };
            let _ = tx.send(AppEvent::Sftp(ev));
        });
    }

    /// SFTP：删除文件或目录（后台执行）。
    pub fn submit_sftp_remove(
        &mut self,
        session_id: SessionId,
        path: String,
        app_tx: &mpsc::UnboundedSender<AppEvent>,
    ) {
        let Some(rt) = self.sftp_runtimes.get_mut(&session_id) else {
            return;
        };
        let Some(session) = rt.session.clone() else {
            return;
        };
        let generation = rt.generation;
        rt.pending_ops = rt.pending_ops.saturating_add(1);
        rt.sync_busy();
        let tx = app_tx.clone();
        tokio::spawn(async move {
            let ev = match session.remove(&path).await {
                Ok(message) => {
                    SftpEvent::OperationDone { session: session_id, generation, message, refresh: true }
                }
                Err(message) => SftpEvent::OperationFailed { session: session_id, generation, message },
            };
            let _ = tx.send(AppEvent::Sftp(ev));
        });
    }

    /// SFTP：提交重命名（目标已存在时先弹覆盖确认）。
    pub async fn submit_sftp_rename(
        &mut self,
        session_id: SessionId,
        old: String,
        new: String,
        app_tx: &mpsc::UnboundedSender<AppEvent>,
    ) {
        if old == new {
            return;
        }
        let Some((session, generation)) =
            self.sftp_runtimes.get(&session_id).and_then(|rt| rt.session.clone().map(|s| (s, rt.generation)))
        else {
            self.set_status("会话未打开 SFTP", StatusKind::Info);
            return;
        };
        match session.exists(&new).await {
            Ok(true) => {
                self.overwrite_pending =
                    Some(OverwritePending::Rename { session: session_id, old, new: new.clone() });
                self.modal = Some(Modal::OverwriteConfirm(OverwriteConfirmModal {
                    session: session_id,
                    count: 1,
                    files: vec![new.clone()],
                    message: format!("目标 {new} 已存在，是否覆盖？"),
                }));
                let _ = generation;
                self.force_redraw = true;
            }
            Ok(false) => self.submit_rename_now(session_id, old, new, app_tx),
            Err(e) => self.set_status(e, StatusKind::Error),
        }
    }

    /// SFTP：执行重命名替换（后台执行；`posix_rename` 优先并带回退）。
    pub fn submit_rename_now(
        &mut self,
        session_id: SessionId,
        old: String,
        new: String,
        app_tx: &mpsc::UnboundedSender<AppEvent>,
    ) {
        let Some(rt) = self.sftp_runtimes.get_mut(&session_id) else {
            return;
        };
        let Some(session) = rt.session.clone() else {
            return;
        };
        let generation = rt.generation;
        rt.pending_ops = rt.pending_ops.saturating_add(1);
        rt.sync_busy();
        let tx = app_tx.clone();
        tokio::spawn(async move {
            let ev = match session.rename_replace(&old, &new).await {
                Ok(()) => SftpEvent::OperationDone {
                    session: session_id,
                    generation,
                    message: format!("已重命名为 {new}"),
                    refresh: true,
                },
                Err(message) => SftpEvent::OperationFailed { session: session_id, generation, message },
            };
            let _ = tx.send(AppEvent::Sftp(ev));
        });
    }

    /// 停止并移除某会话的 SFTP runtime（断开/关闭/重连前调用；等待取消任务、清理临时文件）。
    pub async fn stop_sftp_runtime(&mut self, session_id: SessionId) {
        self.cancel_overwrite_for_session(session_id);
        let Some(mut rt) = self.sftp_runtimes.remove(&session_id) else {
            return;
        };
        if !rt.cwd.is_empty() {
            self.sftp_resume_cwd.insert(session_id, rt.cwd.clone());
        }
        if let Some(abort) = rt.scan_abort.take() {
            abort.abort();
        }
        if let Some(active) = rt.active.take() {
            let _ = active.cancel_tx.send(true);
            let mut join = active.join;
            let temp = active.temp.clone();
            let mut done_rx = active.done_rx;
            let mut cleanup_remote = Vec::new();
            if let Some(rx) = done_rx.as_mut() {
                match tokio::time::timeout(Duration::from_millis(2600), rx).await {
                    Ok(Ok(outcome)) => {
                        cleanup_remote = outcome.cleanup_remote();
                        let _ = tokio::time::timeout(Duration::from_millis(200), &mut join).await;
                    }
                    Ok(Err(_)) | Err(_) => {
                        join.abort();
                        let _ = join.await;
                    }
                }
            } else {
                join.abort();
                let _ = join.await;
            }
            if let Some(TempLocation::Local(path)) = temp.take() {
                let _ = tokio::fs::remove_file(path).await;
            } else if let Some(TempLocation::Remote(path)) = temp.current() {
                if !cleanup_remote.contains(&path) {
                    cleanup_remote.push(path);
                }
            }
            if let Some(session) = rt.session.clone() {
                for path in cleanup_remote {
                    let _ =
                        tokio::time::timeout(Duration::from_millis(800), session.inner().remove_file(&path))
                            .await;
                }
            }
        }
        if let Some(rt2) = self.sftp_runtimes.get_mut(&session_id) {
            rt2.sync_busy();
        }
        // 当前焦点在 SFTP 且活动会话已无 runtime：收回焦点。
        self.ensure_focus_visible();
        self.force_redraw = true;
    }

    /// 取消当前活动传输：取消信号 → 等待任务内 2s close → 超时 abort → 递增 generation
    /// → 丢弃旧 Arc → 重建 SFTP 会话（旧事件按 generation 丢弃）→ 重列当前目录并推进队列。
    pub async fn cancel_active_transfer(
        &mut self,
        session_id: SessionId,
        app_tx: &mpsc::UnboundedSender<AppEvent>,
    ) -> bool {
        let Some(rt) = self.sftp_runtimes.get_mut(&session_id) else {
            return false;
        };
        let Some(active) = rt.active.take() else {
            return false;
        };
        let new_gen = rt.generation.wrapping_add(1).max(1);
        rt.generation = new_gen;
        rt.session = None;
        rt.rebuilding = true;
        rt.pending_ops = 0;
        rt.message = Some("正在取消传输并重建 SFTP 会话…".into());
        rt.sync_busy();
        self.force_redraw = true;

        let _ = active.cancel_tx.send(true);
        let ActiveTransfer { join, temp, done_rx, .. } = active;
        let mut join = join;
        let mut done_rx = done_rx;
        let mut cleanup_remote = Vec::new();
        if let Some(rx) = done_rx.as_mut() {
            match tokio::time::timeout(Duration::from_millis(2600), rx).await {
                Ok(Ok(outcome)) => {
                    cleanup_remote = outcome.cleanup_remote();
                    let _ = tokio::time::timeout(Duration::from_millis(200), &mut join).await;
                }
                Ok(Err(_)) | Err(_) => {
                    join.abort();
                    let _ = join.await;
                }
            }
        } else {
            join.abort();
            let _ = join.await;
        }
        if let Some(TempLocation::Local(path)) = temp.take() {
            let _ = tokio::fs::remove_file(path).await;
        } else if let Some(TempLocation::Remote(path)) = temp.current() {
            if !cleanup_remote.contains(&path) {
                cleanup_remote.push(path);
            }
        }

        let Some(handle) = self.record_by_id(session_id).and_then(|r| r.live().map(|l| l.handle.clone()))
        else {
            if let Some(rt) = self.sftp_runtimes.get_mut(&session_id) {
                if rt.generation == new_gen {
                    rt.rebuilding = false;
                    rt.message = Some("会话已断开，无法重建 SFTP".into());
                    rt.sync_busy();
                }
            }
            self.set_status("会话已断开，无法重建 SFTP", StatusKind::Error);
            return false;
        };
        let raw = match crate::ssh::open_sftp(&handle).await {
            Ok(r) => r,
            Err(e) => {
                if let Some(rt) = self.sftp_runtimes.get_mut(&session_id) {
                    if rt.generation == new_gen {
                        rt.rebuilding = false;
                        rt.message = Some(format!("重建 SFTP 失败：{e}"));
                        rt.sync_busy();
                    }
                }
                self.set_status(format!("重建 SFTP 失败：{e}"), StatusKind::Error);
                self.force_redraw = true;
                return false;
            }
        };
        let new_session = Arc::new(SftpSession::from_inner(raw));
        for path in cleanup_remote {
            let _ =
                tokio::time::timeout(Duration::from_secs(1), new_session.inner().remove_file(&path)).await;
        }
        let ok = match self.sftp_runtimes.get_mut(&session_id) {
            Some(rt) if rt.generation == new_gen => {
                rt.session = Some(new_session);
                rt.rebuilding = false;
                rt.message = Some("已取消传输，SFTP 会话已重建".into());
                rt.sync_busy();
                true
            }
            _ => false,
        };
        self.set_status("已取消传输", StatusKind::Info);
        self.force_redraw = true;
        if ok {
            let cwd = self.sftp_runtimes.get(&session_id).map(|rt| rt.cwd.clone()).unwrap_or_default();
            let path = if cwd.is_empty() { Some(".".to_string()) } else { Some(cwd) };
            self.spawn_sftp_list(session_id, path, app_tx);
            self.advance_transfer_queue(session_id, app_tx).await;
            true
        } else {
            false
        }
    }

    /// 加入上传任务队列（远程目标为当前目录）。
    pub async fn start_local_upload(
        &mut self,
        session_id: SessionId,
        local: PathBuf,
        app_tx: &mpsc::UnboundedSender<AppEvent>,
    ) {
        let Some(rt) = self.sftp_runtimes.get(&session_id) else {
            self.set_status("请先打开 SFTP 面板", StatusKind::Info);
            return;
        };
        let remote_dir = if rt.cwd.is_empty() { ".".to_string() } else { rt.cwd.clone() };
        let id = self.next_transfer_id;
        self.next_transfer_id += 1;
        let job = TransferJob { id, session_id, kind: TransferJobKind::Upload { local, remote_dir } };
        let name = job.display_name();
        if let Some(rt) = self.sftp_runtimes.get_mut(&session_id) {
            rt.queue.push_back(job);
            rt.sync_busy();
        }
        self.set_status(format!("已加入上传队列：{name}"), StatusKind::Info);
        self.force_redraw = true;
        self.advance_transfer_queue(session_id, app_tx).await;
    }

    /// 加入下载任务队列。
    pub async fn start_download(
        &mut self,
        session_id: SessionId,
        remote: String,
        local_dir: PathBuf,
        app_tx: &mpsc::UnboundedSender<AppEvent>,
    ) {
        if !self.sftp_runtimes.contains_key(&session_id) {
            self.set_status("请先打开 SFTP 面板", StatusKind::Info);
            return;
        }
        let id = self.next_transfer_id;
        self.next_transfer_id += 1;
        let job = TransferJob { id, session_id, kind: TransferJobKind::Download { remote, local_dir } };
        let name = job.display_name();
        if let Some(rt) = self.sftp_runtimes.get_mut(&session_id) {
            rt.queue.push_back(job);
            rt.sync_busy();
        }
        self.set_status(format!("已加入下载队列：{name}"), StatusKind::Info);
        self.force_redraw = true;
        self.advance_transfer_queue(session_id, app_tx).await;
    }

    /// 推进每会话传输队列：一次只预扫描/执行一个任务。
    pub async fn advance_transfer_queue(
        &mut self,
        session_id: SessionId,
        app_tx: &mpsc::UnboundedSender<AppEvent>,
    ) {
        let Some(rt) = self.sftp_runtimes.get_mut(&session_id) else {
            return;
        };
        if rt.active.is_some() || rt.scanning || rt.pending_plan.is_some() || rt.rebuilding {
            return;
        }
        let Some(session) = rt.session.clone() else {
            return;
        };
        let Some(job) = rt.queue.pop_front() else {
            if rt.batch_policy.is_some() {
                rt.batch_policy = None;
                rt.sync_busy();
            }
            return;
        };
        let generation = rt.generation;
        rt.scanning = true;
        rt.scan_job = Some(job.clone());
        rt.sync_busy();
        self.force_redraw = true;
        let tx = app_tx.clone();
        let job_for_task = job.clone();
        let scan_task = tokio::spawn(async move {
            let result: Result<(FilePlan, Vec<String>), String> = match &job_for_task.kind {
                TransferJobKind::Upload { local, remote_dir } => {
                    match crate::transfer::plan_upload(local, remote_dir) {
                        Ok(plan) => match crate::transfer::scan_conflicts(&session, &plan).await {
                            Ok(conflicts) => Ok((plan, conflicts)),
                            Err(e) => Err(e),
                        },
                        Err(e) => Err(e),
                    }
                }
                TransferJobKind::Download { remote, local_dir } => {
                    match crate::transfer::plan_download(&session, remote, local_dir).await {
                        Ok(plan) => match crate::transfer::scan_conflicts(&session, &plan).await {
                            Ok(conflicts) => Ok((plan, conflicts)),
                            Err(e) => Err(e),
                        },
                        Err(e) => Err(e),
                    }
                }
            };
            let ev = match result {
                Ok((plan, conflicts)) => SftpEvent::ScanDone {
                    session: session_id,
                    generation,
                    job_id: job_for_task.id,
                    plan,
                    conflicts,
                },
                Err(message) => SftpEvent::ScanFailed {
                    session: session_id,
                    generation,
                    job_id: job_for_task.id,
                    message,
                },
            };
            let _ = tx.send(AppEvent::Sftp(ev));
        });
        if let Some(rt) = self.sftp_runtimes.get_mut(&session_id) {
            rt.scan_abort = Some(scan_task.abort_handle());
        }
    }

    fn start_transfer_task(
        &mut self,
        session_id: SessionId,
        generation: u32,
        job: TransferJob,
        plan: FilePlan,
        skip_existing: bool,
        app_tx: &mpsc::UnboundedSender<AppEvent>,
    ) {
        let Some(session) = self.sftp_runtimes.get(&session_id).and_then(|rt| rt.session.clone()) else {
            self.set_status("会话未打开 SFTP", StatusKind::Info);
            return;
        };
        let task_id = job.id;
        let direction = plan.direction();
        let file_name = job.display_name();
        let total = plan.total_bytes();
        let file_count = plan.file_count();
        let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        let temp = Arc::new(TempTracker::default());
        let temp_task = temp.clone();
        let tx_progress = app_tx.clone();
        let cb: ProgressCallback = Arc::new(move |info: TransferProgressInfo| {
            let _ = tx_progress.send(AppEvent::Sftp(SftpEvent::TransferProgress {
                session: session_id,
                generation,
                task_id,
                info,
            }));
        });
        let tx_done = app_tx.clone();
        let plan_for_task = plan.clone();
        let session_for_task = session.clone();
        let join = tokio::spawn(async move {
            let outcome = crate::transfer::execute_plan(
                &session_for_task,
                &plan_for_task,
                TransferOptions { skip_existing },
                cancel_rx,
                Some(cb),
                temp_task,
            )
            .await;
            let ev = match &outcome {
                TransferOutcome::Done { message, skipped } => SftpEvent::TransferDone {
                    session: session_id,
                    generation,
                    task_id,
                    message: message.clone(),
                    skipped: *skipped,
                },
                TransferOutcome::Cancelled { message, .. } => SftpEvent::TransferCancelled {
                    session: session_id,
                    generation,
                    task_id,
                    message: message.clone(),
                },
                TransferOutcome::Failed { message, .. } => SftpEvent::TransferFailed {
                    session: session_id,
                    generation,
                    task_id,
                    message: message.clone(),
                },
            };
            let _ = done_tx.send(outcome);
            let _ = tx_done.send(AppEvent::Sftp(ev));
        });
        if let Some(rt) = self.sftp_runtimes.get_mut(&session_id) {
            rt.pending_plan = None;
            rt.active = Some(ActiveTransfer {
                task_id,
                direction,
                file_name,
                done: 0,
                total,
                file_index: 0,
                file_count,
                cancel_tx,
                join,
                temp,
                done_rx: Some(done_rx),
            });
            rt.sync_busy();
        }
        self.force_redraw = true;
    }

    /// 处理覆盖确认选择。
    pub async fn resolve_overwrite(
        &mut self,
        session_id: SessionId,
        choice: OverwriteChoice,
        app_tx: &mpsc::UnboundedSender<AppEvent>,
    ) {
        let Some(pending) = self.overwrite_pending.take() else {
            if matches!(&self.modal, Some(Modal::OverwriteConfirm(m)) if m.session == session_id) {
                self.modal = None;
            }
            return;
        };
        if pending.session_id() != session_id {
            self.overwrite_pending = Some(pending);
            return;
        }
        if matches!(&self.modal, Some(Modal::OverwriteConfirm(m)) if m.session == session_id) {
            self.modal = None;
        }
        self.force_redraw = true;
        match pending {
            OverwritePending::Transfer { session, generation, job, plan, .. } => {
                let valid = self
                    .sftp_runtimes
                    .get(&session)
                    .is_some_and(|rt| rt.generation == generation && rt.pending_plan.is_some());
                if !valid {
                    self.set_status("已取消传输", StatusKind::Info);
                    return;
                }
                match choice {
                    OverwriteChoice::Cancel => {
                        if let Some(rt) = self.sftp_runtimes.get_mut(&session) {
                            rt.pending_plan = None;
                            rt.sync_busy();
                        }
                        self.set_status("已取消传输", StatusKind::Info);
                        self.advance_transfer_queue(session, app_tx).await;
                    }
                    OverwriteChoice::Overwrite
                    | OverwriteChoice::OverwriteAll
                    | OverwriteChoice::Skip
                    | OverwriteChoice::SkipAll => {
                        let mut skip_existing =
                            matches!(choice, OverwriteChoice::Skip | OverwriteChoice::SkipAll);
                        if let Some(rt) = self.sftp_runtimes.get_mut(&session) {
                            rt.pending_plan = None;
                            match choice {
                                OverwriteChoice::OverwriteAll => {
                                    rt.batch_policy = Some(BatchOverwrite::OverwriteAll)
                                }
                                OverwriteChoice::SkipAll => rt.batch_policy = Some(BatchOverwrite::SkipAll),
                                _ => {}
                            }
                            if rt.batch_policy == Some(BatchOverwrite::SkipAll) {
                                skip_existing = true;
                            }
                            rt.sync_busy();
                        }
                        self.start_transfer_task(session, generation, job, plan, skip_existing, app_tx);
                    }
                }
            }
            OverwritePending::Rename { session, old, new } => match choice {
                OverwriteChoice::Overwrite | OverwriteChoice::OverwriteAll => {
                    self.submit_rename_now(session, old, new, app_tx);
                }
                OverwriteChoice::Skip | OverwriteChoice::SkipAll => {
                    self.set_status("已跳过重命名", StatusKind::Info);
                }
                OverwriteChoice::Cancel => {
                    self.set_status("已取消重命名", StatusKind::Info);
                }
            },
        }
    }

    /// 处理 SFTP 后台事件（generation 校验、队列推进）。
    pub async fn handle_sftp_event(&mut self, ev: SftpEvent, app_tx: &mpsc::UnboundedSender<AppEvent>) {
        let mut advance_session: Option<SessionId> = None;
        match ev {
            SftpEvent::Listed { session, generation, cwd, entries, notice } => {
                let mut ok = false;
                if let Some(rt) = self.sftp_runtimes.get_mut(&session) {
                    if rt.generation == generation {
                        rt.pending_ops = rt.pending_ops.saturating_sub(1);
                        rt.cwd = cwd;
                        rt.entries = entries;
                        rt.selected = 0;
                        rt.filter = FilterState::default();
                        if let Some(n) = notice {
                            rt.message = Some(n);
                        } else if rt.message.as_deref() == Some("正在连接 SFTP…") {
                            rt.message = None;
                        }
                        rt.sync_busy();
                        ok = true;
                    }
                }
                if ok {
                    self.force_redraw = true;
                    advance_session = Some(session);
                }
            }
            SftpEvent::ListFailed { session, generation, message } => {
                if let Some(rt) = self.sftp_runtimes.get_mut(&session) {
                    if rt.generation == generation {
                        rt.pending_ops = rt.pending_ops.saturating_sub(1);
                        rt.message = Some(message.clone());
                        rt.sync_busy();
                        self.set_status(message, StatusKind::Error);
                        self.force_redraw = true;
                    }
                }
            }
            SftpEvent::OperationDone { session, generation, message, refresh } => {
                let mut ok = false;
                if let Some(rt) = self.sftp_runtimes.get_mut(&session) {
                    if rt.generation == generation {
                        rt.pending_ops = rt.pending_ops.saturating_sub(1);
                        rt.message = Some(message.clone());
                        rt.sync_busy();
                        ok = true;
                    }
                }
                if ok {
                    self.set_status(message, StatusKind::Success);
                    self.force_redraw = true;
                    if refresh {
                        self.spawn_sftp_list(session, None, app_tx);
                    }
                    advance_session = Some(session);
                }
            }
            SftpEvent::OperationFailed { session, generation, message } => {
                if let Some(rt) = self.sftp_runtimes.get_mut(&session) {
                    if rt.generation == generation {
                        rt.pending_ops = rt.pending_ops.saturating_sub(1);
                        rt.message = Some(message.clone());
                        rt.sync_busy();
                        self.set_status(message, StatusKind::Error);
                        self.force_redraw = true;
                    }
                }
            }
            SftpEvent::ScanDone { session, generation, job_id, plan, conflicts } => {
                let mut job_for_confirm: Option<(TransferJob, u32, FilePlan, Vec<String>)> = None;
                let mut start_task: Option<(u32, TransferJob, FilePlan, bool)> = None;
                if let Some(rt) = self.sftp_runtimes.get_mut(&session) {
                    if rt.generation == generation
                        && rt.scanning
                        && rt.scan_job.as_ref().is_some_and(|j| j.id == job_id)
                    {
                        rt.scanning = false;
                        rt.scan_abort = None;
                        let job = rt.scan_job.take();
                        if let Some(job) = job {
                            if conflicts.is_empty() {
                                rt.sync_busy();
                                start_task = Some((generation, job, plan, false));
                            } else {
                                match rt.batch_policy {
                                    Some(BatchOverwrite::OverwriteAll) => {
                                        rt.sync_busy();
                                        start_task = Some((generation, job, plan, false));
                                    }
                                    Some(BatchOverwrite::SkipAll) => {
                                        rt.sync_busy();
                                        start_task = Some((generation, job, plan, true));
                                    }
                                    _ => {
                                        let prepared = PreparedTransfer {
                                            job: job.clone(),
                                            plan: plan.clone(),
                                            conflicts: conflicts.clone(),
                                        };
                                        rt.pending_plan = Some(prepared);
                                        rt.sync_busy();
                                        job_for_confirm = Some((job, generation, plan, conflicts));
                                    }
                                }
                            }
                        }
                    }
                }
                if let Some((generation, job, plan, skip)) = start_task {
                    self.start_transfer_task(session, generation, job, plan, skip, app_tx);
                } else if let Some((job, generation, plan, conflicts)) = job_for_confirm {
                    // 覆盖确认期间若已切换会话：取消该任务（按方案）。
                    if self.active_session().map(|r| r.id) != Some(session) {
                        if let Some(rt) = self.sftp_runtimes.get_mut(&session) {
                            rt.pending_plan = None;
                            rt.sync_busy();
                        }
                        self.set_status("已取消传输", StatusKind::Info);
                        advance_session = Some(session);
                    } else {
                        self.overwrite_pending = Some(OverwritePending::Transfer {
                            session,
                            generation,
                            job,
                            plan,
                            conflicts: conflicts.clone(),
                        });
                        self.modal = Some(Modal::OverwriteConfirm(OverwriteConfirmModal {
                            session,
                            count: conflicts.len(),
                            files: conflicts.iter().take(5).cloned().collect(),
                            message: format!("覆盖 {} 个已存在文件？", conflicts.len()),
                        }));
                        self.force_redraw = true;
                    }
                }
            }
            SftpEvent::ScanFailed { session, generation, job_id, message } => {
                let mut ok = false;
                if let Some(rt) = self.sftp_runtimes.get_mut(&session) {
                    if rt.generation == generation
                        && rt.scanning
                        && rt.scan_job.as_ref().is_some_and(|j| j.id == job_id)
                    {
                        rt.scanning = false;
                        rt.scan_job = None;
                        rt.scan_abort = None;
                        rt.message = Some(message.clone());
                        rt.sync_busy();
                        ok = true;
                    }
                }
                if ok {
                    self.set_status(format!("传输失败：{message}"), StatusKind::Error);
                    self.force_redraw = true;
                    advance_session = Some(session);
                }
            }
            SftpEvent::TransferProgress { session, generation, task_id, info } => {
                if let Some(rt) = self.sftp_runtimes.get_mut(&session) {
                    if rt.generation == generation {
                        if let Some(active) = rt.active.as_mut() {
                            if active.task_id == task_id {
                                active.direction = info.direction;
                                active.file_name = info.file_name;
                                active.done = info.done;
                                active.total = info.total;
                                active.file_index = info.file_index;
                                active.file_count = info.file_count;
                                self.force_redraw = true;
                            }
                        }
                    }
                }
            }
            SftpEvent::TransferDone { session, generation, task_id, message, skipped } => {
                let mut ok = false;
                if let Some(rt) = self.sftp_runtimes.get_mut(&session) {
                    if rt.generation == generation && rt.active.as_ref().is_some_and(|a| a.task_id == task_id)
                    {
                        rt.active.take();
                        rt.message = Some(message.clone());
                        if rt.queue.is_empty() && rt.pending_plan.is_none() && !rt.scanning {
                            rt.batch_policy = None;
                        }
                        rt.sync_busy();
                        ok = true;
                    }
                }
                if ok {
                    let text = if skipped > 0 {
                        format!("{message}（已跳过 {skipped} 个已存在文件）")
                    } else {
                        message
                    };
                    self.set_status(text, StatusKind::Success);
                    self.force_redraw = true;
                    advance_session = Some(session);
                }
            }
            SftpEvent::TransferFailed { session, generation, task_id, message } => {
                let mut ok = false;
                if let Some(rt) = self.sftp_runtimes.get_mut(&session) {
                    if rt.generation == generation && rt.active.as_ref().is_some_and(|a| a.task_id == task_id)
                    {
                        rt.active.take();
                        rt.message = Some(message.clone());
                        if rt.queue.is_empty() && rt.pending_plan.is_none() && !rt.scanning {
                            rt.batch_policy = None;
                        }
                        rt.sync_busy();
                        ok = true;
                    }
                }
                if ok {
                    self.set_status(message, StatusKind::Error);
                    self.force_redraw = true;
                    advance_session = Some(session);
                }
            }
            SftpEvent::TransferCancelled { session, generation, task_id, message } => {
                let mut ok = false;
                if let Some(rt) = self.sftp_runtimes.get_mut(&session) {
                    if rt.generation == generation && rt.active.as_ref().is_some_and(|a| a.task_id == task_id)
                    {
                        rt.active.take();
                        rt.message = Some(message.clone());
                        rt.sync_busy();
                        ok = true;
                    }
                }
                if ok {
                    self.set_status(message, StatusKind::Info);
                    self.force_redraw = true;
                    advance_session = Some(session);
                }
            }
        }
        if let Some(session) = advance_session {
            self.advance_transfer_queue(session, app_tx).await;
        }
    }

    /// 取出并清除“重连成功后重新打开 SFTP”标记。
    pub fn take_reload_sftp_request(&mut self, session_id: SessionId) -> bool {
        self.record_by_id_mut(session_id).is_some_and(|rec| {
            let flag = rec.reload_sftp_after_reconnect;
            rec.reload_sftp_after_reconnect = false;
            flag
        })
    }

    /// 检测远端密码提示（协议层之外的 shell 提示）。
    ///
    /// 返回 `true` 表示需要弹出凭据列表。
    pub fn detect_password_prompt(&mut self) -> bool {
        if !self.dirty {
            return false;
        }
        self.dirty = false;
        let s = match self.active_session() {
            Some(s) if s.is_connected() => s,
            _ => return false,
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
            HOST_NAME_FIELD => &mut self.draft.name,
            HOST_HOST_FIELD => &mut self.draft.host,
            HOST_PORT_FIELD => &mut self.draft.port,
            HOST_USERNAME_FIELD => &mut self.draft.username,
            HOST_KEY_PATH_FIELD => &mut self.draft.private_key_path,
            HOST_NOTE_FIELD => &mut self.draft.note,
            HOST_PROXY_URL_FIELD => &mut self.draft.proxy_url,
            HOST_GROUP_FIELD => &mut self.draft.group,
            HOST_TAGS_FIELD => &mut self.draft.tags,
            _ => &mut self.draft.name,
        }
    }

    /// 指定字段的只读值。
    pub fn field_value_at(&self, idx: usize) -> String {
        match idx {
            HOST_NAME_FIELD => self.draft.name.clone(),
            HOST_HOST_FIELD => self.draft.host.clone(),
            HOST_PORT_FIELD => self.draft.port.clone(),
            HOST_USERNAME_FIELD => self.draft.username.clone(),
            HOST_AUTH_FIELD => self.draft.auth.label().to_string(),
            HOST_KEY_PATH_FIELD => self.draft.private_key_path.clone(),
            HOST_NOTE_FIELD => self.draft.note.clone(),
            HOST_CREDENTIAL_FIELD => self.credential_display(),
            HOST_JUMP_FIELD => self.jump_display(),
            HOST_PROXY_URL_FIELD => self.draft.proxy_url.clone(),
            HOST_PROXY_CRED_FIELD => self.proxy_credential_display(),
            HOST_GROUP_FIELD => self.draft.group.clone(),
            HOST_COLOR_FIELD => self.color_display(),
            HOST_TAGS_FIELD => self.draft.tags.clone(),
            HOST_FAVORITE_FIELD => {
                if self.draft.favorite {
                    "是".to_string()
                } else {
                    "否".to_string()
                }
            }
            _ => String::new(),
        }
    }

    /// 当前字段的只读值。
    pub fn field_value(&self) -> String {
        self.field_value_at(self.field)
    }
}

/// 解析设置布尔文本。
fn parse_bool_setting(value: &str, key: &str) -> Result<bool, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "true" | "yes" | "1" | "on" | "是" => Ok(true),
        "false" | "no" | "0" | "off" | "否" => Ok(false),
        _ => Err(format!("{key} 必须是布尔值（是/否）")),
    }
}

/// 解析端口输入（1..=65535），返回中文错误。
pub fn parse_port_input(input: &str, label: &str) -> Result<u16, String> {
    match input.trim().parse::<u32>() {
        Ok(n) if (1..=65535).contains(&n) => Ok(n as u16),
        _ => Err(format!("{label}必须是 1-65535 之间的整数")),
    }
}

/// 应用需要执行的动作。
#[derive(Debug)]
#[allow(clippy::large_enum_variant)]
pub enum Action {
    /// 什么都不做（占位）。
    None,
    /// 向会话发送输入。
    SendInput {
        session: SessionId,
        bytes: Vec<u8>,
    },
    /// 通知所有会话窗口尺寸变化。
    ResizeAll {
        session: SessionId,
        cols: u16,
        rows: u16,
    },
    /// 连接到主机。
    Connect {
        host_id: String,
        password: Option<String>,
    },
    /// 连接前/失败恢复选择登录凭证（不保存秘密）。
    ConfirmLoginCredential {
        origin: ConnectionOrigin,
        credential_id: Option<String>,
    },
    /// 认证失败后以当前内存凭据立即开始新 attempt（不更新凭据库）。
    RetrySessionNow {
        session_id: SessionId,
    },
    /// 关闭指定 Pane（可选关联会话由主循环关闭会话记录）。
    ClosePane {
        pane: PaneId,
        session: Option<SessionId>,
    },
    /// 关闭整个 Tab（占位 Pane 与会话记录都清理）。
    CloseTab {
        panes: Vec<PaneId>,
        sessions: Vec<SessionId>,
    },
    /// 断开当前会话（保留记录与只读终端内容）。
    Disconnect,
    /// 关闭指定会话（移除记录并清理）。
    CloseSession {
        session: SessionId,
    },
    /// 重连当前会话。
    Reconnect,
    /// R7：信任主机密钥更新后重连该会话（记录已切到新 attempt 的 Pending 状态）。
    ReconnectTrusted {
        session: SessionId,
    },
    /// 切换到下一个 / 上一个会话。
    NextSession,
    PrevSession,
    /// 切换会话后按需重新打开/加载 SFTP 单例面板。
    ReloadSftpForActive,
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
    /// 凭证管理（新建 / 编辑 / 重命名 / 删除）。
    ManageCredentials,
    /// 为当前主机设置登录密码（打开凭证编辑框，写入命名凭证）。
    SetHostPassword,
    /// 为当前主机设置私钥口令（写入凭据库）。
    SetHostKeyPassphrase,
    /// 保存凭证编辑框（新建或更新）。
    SaveCredential {
        editor: Box<CredentialEditorModal>,
    },
    /// 删除未被引用的凭证。
    DeleteCredential {
        id: String,
    },
    /// 保存快捷命令片段编辑。
    SaveSnippet {
        editor: Box<SnippetEditorModal>,
    },
    /// 删除快捷命令片段。
    DeleteSnippet {
        index: usize,
    },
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
    /// 提交代理用户名 + 密码（内存保存到 SessionCreds，不写配置）。
    SubmitProxyAuth {
        request: CredentialRequest,
        username: String,
        password: String,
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
        session: SessionId,
        path: String,
    },
    /// SFTP：刷新。
    SftpRefresh {
        session: SessionId,
    },
    /// SFTP：上传（由 UI 弹出本地路径选择）。
    SftpUpload {
        session: SessionId,
    },
    /// SFTP：下载。
    SftpDownload {
        session: SessionId,
        remote: String,
    },
    /// SFTP：新建目录。
    SftpMkdir {
        session: SessionId,
    },
    /// Sftp：重命名。
    SftpRename {
        session: SessionId,
    },
    /// SFTP：删除。
    SftpRemove {
        session: SessionId,
    },
    /// 端口转发：启动规则。
    ForwardStart {
        rule_id: String,
    },
    /// 端口转发：停止规则。
    ForwardStop {
        rule_id: String,
    },
    /// 端口转发：切换规则启停。
    ForwardToggle {
        rule_id: String,
    },
    /// 端口转发：启动全部规则。
    ForwardStartAll,
    /// 端口转发：停止全部规则。
    ForwardStopAll,
    /// 端口转发：保存规则。
    SaveForwardRule {
        rule: PortForwardRule,
        is_new: bool,
    },
    /// 端口转发：删除规则。
    DeleteForwardRule {
        rule_id: String,
    },
    /// SFTP：上传本地文件或目录（来自本地浏览器/旧路径输入）。
    UploadLocalPath {
        session: SessionId,
        local: PathBuf,
    },
    /// 覆盖确认选择。
    ResolveOverwrite {
        session: SessionId,
        choice: OverwriteChoice,
    },
    /// SFTP：取消当前活动传输并重建 SFTP 会话。
    SftpCancelTransfer {
        session: SessionId,
    },
    /// 复制选中内容。
    CopySelection,
    /// 粘贴剪贴板内容。
    PasteFromClipboard,
    /// 中键粘贴 Linux 主选区（无主选区时由后端回退普通剪贴板）。
    PastePrimary,
    /// 打开 URL（外部 opener，异步有界等待；主循环 spawn）。
    OpenUrl {
        url: String,
    },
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
    let ctrl_shift = KeyModifiers::CONTROL | KeyModifiers::SHIFT;
    // 统一匹配器：大写 spec + CONTROL|SHIFT 同时兼容 Char('C') 与 Char('c')+SHIFT
    // 两种终端上报形态；macOS 的 SUPER+C/V 保留小写与大写形态。
    let super_only = key.modifiers == KeyModifiers::SUPER;
    let copy = [
        KeySpec { code: KeyCode::Char('C'), modifiers: ctrl_shift },
        KeySpec { code: KeyCode::Char('c'), modifiers: ctrl_shift },
    ];
    let paste = [
        KeySpec { code: KeyCode::Char('V'), modifiers: ctrl_shift },
        KeySpec { code: KeyCode::Char('v'), modifiers: ctrl_shift },
    ];
    if copy.iter().any(|s| s.matches(key)) {
        return Some(Action::CopySelection);
    }
    if paste.iter().any(|s| s.matches(key)) {
        return Some(Action::PasteFromClipboard);
    }
    // macOS Cmd+C/V 仅在无额外 Shift 时作为复制粘贴；Cmd+Shift+V 留给窗口 Mod 分屏别名。
    if super_only && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C')) {
        return Some(Action::CopySelection);
    }
    if super_only && matches!(key.code, KeyCode::Char('v') | KeyCode::Char('V')) {
        return Some(Action::PasteFromClipboard);
    }
    None
}

/// 把凭据库条目写入凭据库。
pub fn store_credential(
    vault: &mut Vault,
    id: &str,
    label: &str,
    password: Option<String>,
) -> Result<(), String> {
    let mut cred = vault.get(id).cloned().unwrap_or_else(|| Credential::new(label));
    cred.name = label.to_string();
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
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use zeroize::Zeroizing;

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
            assert!(matches!(a.modal, Some(Modal::QuickHelp)), "焦点 {focus:?} 下 ? 应打开速查帮助");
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
        assert!(s.active_sftp().unwrap().show_hidden);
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
        assert!(actions.is_empty(), "命令模式 n 现打开主机选择器：{actions:?}");
        assert!(matches!(a.modal, Some(Modal::HostPicker(_))));
        a.handle_key(key(KeyCode::Esc));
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
    fn ctrl_shift_lowercase_c_and_v_trigger_copy_and_paste() {
        let mut a = app();
        let actions =
            a.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL | KeyModifiers::SHIFT));
        assert!(matches!(actions.as_slice(), [Action::CopySelection]), "{actions:?}");
        let actions =
            a.handle_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL | KeyModifiers::SHIFT));
        assert!(matches!(actions.as_slice(), [Action::PasteFromClipboard]), "{actions:?}");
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
            credential_name: None,
            jump_name: None,
            proxy_credential_name: None,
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
        h.credential_refs = vec!["cred-id".into()];
        h.key_passphrase_ref = Some("pass-id".into());
        h.proxy_jump = Some("jump-id".into());
        let draft = HostDraft::from_host(&h);
        assert_eq!(draft.proxy_jump.as_deref(), Some("jump-id"));
        assert_eq!(draft.port, "2222");
        assert_eq!(draft.credential_refs.as_slice(), ["cred-id"]);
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
        assert!(saved.credential_refs.is_empty());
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
        a.hosts[0].credential_refs = vec!["h1".into()];
        a.hosts[0].key_passphrase_ref = Some("h1-key".into());
        let mut draft = HostDraft::from_host(&a.hosts[0]);
        assert_eq!(draft.credential_refs.as_slice(), ["h1"]);
        assert_eq!(draft.key_passphrase_ref.as_deref(), Some("h1-key"));
        draft.name = "alpha-edited".into();
        let idx = a.save_host(draft, false, &path).unwrap();
        assert_eq!(idx, 0);
        assert_eq!(a.hosts[0].name, "alpha-edited");
        assert_eq!(a.hosts[0].credential_refs.as_slice(), ["h1"]);
        assert_eq!(a.hosts[0].key_passphrase_ref.as_deref(), Some("h1-key"));

        let loaded = AppConfig::load(&path).unwrap();
        assert_eq!(loaded.hosts[0].credential_refs.as_slice(), ["h1"]);
        assert_eq!(loaded.hosts[0].key_passphrase_ref.as_deref(), Some("h1-key"));
    }

    // ---- B. 焦点切换 + Vim 模式 ----------------------------------------

    fn set_test_sftp(a: &mut App, session: SessionId, cwd: &str, entries: Vec<crate::sftp::SftpEntry>) {
        a.sftp_runtimes.insert(session, SftpRuntime::for_test(session, cwd, entries));
    }

    fn app_with_sftp() -> App {
        use crate::sftp::SftpEntry;
        let mut a = app();
        a.sftp_visible = true;
        set_test_sftp(
            &mut a,
            7,
            "/home/user",
            vec![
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
        );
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
        set_test_sftp(&mut a, 7, "/home/user", Vec::new());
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
        set_test_sftp(&mut a, 7, "/home/user", Vec::new());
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
        set_test_sftp(&mut a, 7, "/home/user", Vec::new());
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
        assert_eq!(a.active_sftp().unwrap().selected, 1);
        a.handle_key(ch('k'));
        assert_eq!(a.active_sftp().unwrap().selected, 0);
        a.handle_key(ch('G'));
        assert_eq!(a.active_sftp().unwrap().selected, 1);
        a.handle_key(ch('g'));
        assert_eq!(a.active_sftp().unwrap().selected, 0);

        // 保留现有快捷操作键：h 切换隐藏文件（而不是移动焦点）。
        let actions = a.handle_key(ch('h'));
        assert!(a.active_sftp().unwrap().show_hidden);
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
        assert!(a.sftp_runtimes.is_empty());
    }

    // ---- C. 命名凭证体系 -------------------------------------------------

    fn cred_app(hosts: Vec<HostConfig>) -> (App, tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let vpath = dir.path().join("vault.bin");
        let vault = Vault::create(&vpath, "master").unwrap();
        let cfg = AppConfig { hosts, ..Default::default() };
        let app = App::new(cfg, Some(vault));
        let cfg_path = dir.path().join("config.toml");
        (app, dir, cfg_path)
    }

    #[test]
    fn credential_manager_create_edit_rename_and_password_masking() {
        let (mut a, dir, cfg_path) = cred_app(vec![]);
        a.handle_key(ch('C'));
        a.open_credential_manager();
        assert!(matches!(a.modal, Some(Modal::CredentialManager(_))));
        // n → 新建凭证编辑框，初始在名称字段编辑。
        a.handle_key(ch('n'));
        match a.modal.as_ref() {
            Some(Modal::CredentialEditor(e)) => {
                assert!(e.id.is_none());
                assert!(e.editing);
                assert_eq!(e.field, 0);
            }
            other => panic!("应打开新建凭证模态框：{other:?}"),
        }
        for c in "生产机".chars() {
            a.handle_key(ch(c));
        }
        a.handle_key(key(KeyCode::Enter));
        a.handle_key(key(KeyCode::Down));
        a.handle_key(key(KeyCode::Enter));
        for c in "deploy".chars() {
            a.handle_key(ch(c));
        }
        a.handle_key(key(KeyCode::Enter));
        a.handle_key(key(KeyCode::Down));
        a.handle_key(key(KeyCode::Enter));
        for c in "cred-secret-pw".chars() {
            a.handle_key(ch(c));
        }
        // 密码展示必须为掩码，不能出现明文。
        match a.modal.as_ref() {
            Some(Modal::CredentialEditor(e)) => {
                assert_eq!(e.field_value_at(2), "*".repeat("cred-secret-pw".len()));
                assert!(!e.field_value_at(2).contains("cred-secret"));
            }
            other => panic!("{other:?}"),
        }
        let actions = a.handle_key(ctrl('s'));
        let editor = match actions.into_iter().next() {
            Some(Action::SaveCredential { editor }) => *editor,
            other => panic!("期望 SaveCredential，实际：{other:?}"),
        };
        let id = a.save_credential(editor, &cfg_path).expect("保存凭证应成功");
        assert!(id.starts_with("cred-"), "新凭证 id 应以 cred- 开头：{id}");
        let status = a.status.as_ref().unwrap();
        assert_eq!(status.kind, StatusKind::Success);
        assert!(!status.text.contains("cred-secret-pw"), "状态栏不应包含密码明文");
        assert!(matches!(a.modal, Some(Modal::CredentialManager(_))));
        match a.modal.as_ref() {
            Some(Modal::CredentialManager(m)) => {
                assert_eq!(m.entries.len(), 1);
                assert_eq!(m.entries[0].name, "生产机");
                assert_eq!(m.entries[0].username, "deploy");
                assert!(m.entries[0].has_password);
                assert_eq!(m.entries[0].ref_count, 0);
            }
            other => panic!("{other:?}"),
        }
        // 持久化并重载：密码与用户名都在，名称可重命名。
        let v = Vault::open(&dir.path().join("vault.bin"), "master").unwrap();
        assert_eq!(v.password(&id), Some("cred-secret-pw"));
        assert_eq!(v.username(&id), Some("deploy"));
        assert_eq!(v.get(&id).unwrap().name, "生产机");

        // 编辑：重命名 + 密码留空保持原密码。
        a.handle_key(ch('e'));
        match a.modal.as_mut() {
            Some(Modal::CredentialEditor(e)) => {
                assert_eq!(e.id.as_deref(), Some(id.as_str()));
                assert_eq!(e.name, "生产机");
                assert!(!e.editing);
            }
            other => panic!("{other:?}"),
        }
        a.handle_key(key(KeyCode::Enter));
        for _ in 0.."生产机".chars().count() {
            a.handle_key(key(KeyCode::Backspace));
        }
        for c in "生产机-改".chars() {
            a.handle_key(ch(c));
        }
        let actions = a.handle_key(ctrl('s'));
        let editor = match actions.into_iter().next() {
            Some(Action::SaveCredential { editor }) => *editor,
            other => panic!("{other:?}"),
        };
        let id2 = a.save_credential(editor, &cfg_path).unwrap();
        assert_eq!(id2, id, "重命名不应改变凭证 id");
        let v2 = Vault::open(&dir.path().join("vault.bin"), "master").unwrap();
        assert_eq!(v2.get(&id).unwrap().name, "生产机-改");
        assert_eq!(v2.password(&id), Some("cred-secret-pw"), "密码留空应保持原密码");
    }

    #[test]
    fn credential_editor_validation_and_duplicate_name_errors() {
        let (mut a, _dir, cfg_path) = cred_app(vec![]);
        // 先建一条凭证。
        a.vault.as_mut().unwrap().set("cred-1", Credential::with_password("已有", "root", "pw"));
        a.open_credential_manager();
        a.handle_key(ch('n'));
        // 名称空白：Ctrl+S 失败并保留模态框。
        let actions = a.handle_key(ctrl('s'));
        assert!(actions.is_empty(), "校验失败不应保存：{actions:?}");
        match a.modal.as_ref() {
            Some(Modal::CredentialEditor(e)) => {
                assert!(e.error.as_deref().unwrap_or("").contains("凭证名称不能为空"), "{:?}", e.error);
            }
            other => panic!("校验失败应保留编辑框：{other:?}"),
        }
        // 填入重复名称 + 空用户名。
        let mut editor = match a.modal.take() {
            Some(Modal::CredentialEditor(e)) => e,
            other => panic!("{other:?}"),
        };
        editor.name = "已有".into();
        editor.username = "".into();
        let err = a.save_credential(editor.clone(), &cfg_path).unwrap_err();
        assert!(err.contains("用户名不能为空"), "{err}");
        match a.modal.as_ref() {
            Some(Modal::CredentialEditor(e)) => {
                assert_eq!(e.error.as_deref(), Some("用户名不能为空"));
            }
            other => panic!("{other:?}"),
        }
        let mut editor = match a.modal.take() {
            Some(Modal::CredentialEditor(e)) => e,
            other => panic!("{other:?}"),
        };
        editor.username = "deploy".into();
        let err = a.save_credential(editor.clone(), &cfg_path).unwrap_err();
        assert!(err.contains("已存在"), "{err}");
        // 同一个凭证编辑自己时不算重名。
        editor.id = Some("cred-1".into());
        assert!(a.validate_credential_editor(&editor).is_ok());
        // 密码掩码展示在编辑框字段值中。
        editor.password = "another".into();
        assert_eq!(editor.field_value_at(2), "*******");
    }

    #[test]
    fn credential_delete_blocked_when_referenced_and_allowed_otherwise() {
        let mut h = HostConfig::new("h1", "alpha", "1.1.1.1");
        h.username = "root".into();
        h.credential_refs = vec!["cred-used".into()];
        let (mut a, dir, cfg_path) = cred_app(vec![h]);
        {
            let v = a.vault.as_mut().unwrap();
            v.set("cred-used", Credential::with_password("生产", "root", "pw"));
            v.set("cred-free", Credential::with_password("备用", "ops", "pw2"));
            v.save().unwrap();
        }
        a.open_credential_manager();
        assert_eq!(
            a.modal.as_ref().map(|m| match m {
                Modal::CredentialManager(m) => m.entries.iter().map(|r| r.ref_count).collect::<Vec<_>>(),
                _ => vec![],
            }),
            Some(vec![0, 1])
        );
        // 选中有引用的凭证（cred-used 按 id 排序在前）。
        match a.modal.as_ref() {
            Some(Modal::CredentialManager(m)) => assert_eq!(m.entries[m.selected].id, "cred-free"),
            _ => panic!(),
        }
        // 先选中第二行 cred-used，按 d 被阻止并提示引用数。
        a.handle_key(ch('j'));
        a.handle_key(ch('d'));
        match a.modal.as_ref() {
            Some(Modal::CredentialManager(m)) => {
                assert!(m.delete_target.is_none(), "被引用的凭证不应进入删除确认");
                let err = m.error.as_deref().unwrap_or("");
                assert!(err.contains("1 台主机引用"), "{err}");
                assert!(err.contains("无法删除"), "{err}");
            }
            other => panic!("{other:?}"),
        }
        let err = a.delete_credential("cred-used").unwrap_err();
        assert!(err.contains("引用"), "{err}");
        assert!(a.vault.as_ref().unwrap().get("cred-used").is_some());
        // 删除未被引用的凭证：d → 确认框 → y → Action::DeleteCredential。
        a.handle_key(ch('g'));
        a.handle_key(ch('d'));
        match a.modal.as_ref() {
            Some(Modal::CredentialManager(m)) => {
                assert_eq!(m.delete_target.as_deref(), Some("cred-free"));
            }
            other => panic!("{other:?}"),
        }
        // Esc 取消删除确认，回到列表。
        a.handle_key(key(KeyCode::Esc));
        match a.modal.as_ref() {
            Some(Modal::CredentialManager(m)) => assert!(m.delete_target.is_none()),
            other => panic!("{other:?}"),
        }
        a.handle_key(ch('d'));
        let actions = a.handle_key(ch('y'));
        let id = match actions.as_slice() {
            [Action::DeleteCredential { id }] => id.clone(),
            other => panic!("期望 DeleteCredential：{other:?}"),
        };
        a.delete_credential(&id).unwrap();
        assert!(a.vault.as_ref().unwrap().get("cred-free").is_none());
        assert!(matches!(a.modal, Some(Modal::CredentialManager(_))));
        let _ = (dir, cfg_path);
    }

    #[test]
    fn credential_edit_updates_password_clear_toggle_and_syncs_hosts() {
        let mut h = HostConfig::new("h1", "alpha", "1.1.1.1");
        h.username = "old".into();
        h.credential_refs = vec!["cred-1".into()];
        let (mut a, dir, cfg_path) = cred_app(vec![h]);
        {
            let v = a.vault.as_mut().unwrap();
            let mut c = Credential::with_password("生产", "root", "oldpw");
            c.key_passphrase = Some("oldkp".into());
            v.set("cred-1", c);
            v.save().unwrap();
        }
        // 编辑：改用户名（host.username 同步）+ 新密码。
        let editor = CredentialEditorModal {
            id: Some("cred-1".into()),
            name: "生产".into(),
            username: "deploy".into(),
            password: "newpw".into(),
            key_passphrase: String::new(),
            clear_password: false,
            clear_key_passphrase: false,
            field: 0,
            editing: false,
            error: None,
            return_to: CredentialReturn::Close,
        };
        a.save_credential(editor, &cfg_path).unwrap();
        let v = Vault::open(&dir.path().join("vault.bin"), "master").unwrap();
        assert_eq!(v.username("cred-1"), Some("deploy"));
        assert_eq!(v.password("cred-1"), Some("newpw"));
        assert_eq!(v.key_passphrase("cred-1"), Some("oldkp"), "口令留空应保持原口令");
        assert_eq!(a.hosts[0].username, "deploy", "修改凭证用户名应同步引用它的主机");
        let loaded = AppConfig::load(&cfg_path).unwrap();
        assert_eq!(loaded.hosts[0].username, "deploy");
        // 显式清除密码并清空口令开关。
        let editor = CredentialEditorModal {
            id: Some("cred-1".into()),
            name: "生产".into(),
            username: "deploy".into(),
            password: String::new(),
            key_passphrase: String::new(),
            clear_password: true,
            clear_key_passphrase: true,
            field: 0,
            editing: false,
            error: None,
            return_to: CredentialReturn::Close,
        };
        a.save_credential(editor, &cfg_path).unwrap();
        let v = Vault::open(&dir.path().join("vault.bin"), "master").unwrap();
        assert!(v.password("cred-1").is_none());
        assert!(v.key_passphrase("cred-1").is_none());
        assert_eq!(v.username("cred-1"), Some("deploy"));
    }

    #[test]
    fn host_editor_choose_existing_credential_syncs_username_and_ref() {
        let (mut a, dir, cfg_path) = cred_app(vec![]);
        let id = {
            let v = a.vault.as_mut().unwrap();
            let id = v.add_credential(Credential::with_password("生产机", "deploy", "pw"));
            v.save().unwrap();
            id
        };
        let mut m = HostEditorModal::for_new_host("local");
        m.draft.name = "web".into();
        m.draft.host = "10.0.0.9".into();
        m.field = HOST_CREDENTIAL_FIELD;
        m.editing = false;
        a.modal = Some(Modal::HostEditor(m));
        // Enter 打开多选配对弹窗。
        let actions = a.handle_key(key(KeyCode::Enter));
        assert!(actions.is_empty());
        match a.modal.as_ref() {
            Some(Modal::CredentialPair(c)) => {
                assert_eq!(c.items.len(), 1);
                assert_eq!(c.items[0].label, "生产机（deploy）");
                assert!(!c.items[0].checked);
            }
            other => panic!("应打开多选配对弹窗：{other:?}"),
        }
        // Space 勾选，Ctrl+S 确定返回主机编辑器。
        a.handle_key(key(KeyCode::Char(' ')));
        a.handle_key(ctrl('s'));
        match a.modal.as_ref() {
            Some(Modal::HostEditor(h)) => {
                assert_eq!(h.draft.credential_refs.as_slice(), [id.as_str()]);
                assert_eq!(h.draft.username, "deploy", "单选配对应同步用户名");
                assert_eq!(h.credential_name.as_deref(), Some("生产机（deploy）"));
                assert_eq!(h.field_value_at(HOST_CREDENTIAL_FIELD), "生产机（deploy）");
            }
            other => panic!("{other:?}"),
        }
        // Ctrl+S 保存主机。
        let actions = a.handle_key(ctrl('s'));
        let (draft, is_new) = match actions.as_slice() {
            [Action::SaveHost { draft, is_new }] => (draft.clone(), *is_new),
            other => panic!("{other:?}"),
        };
        a.save_host(draft, is_new, &cfg_path).unwrap();
        let loaded = AppConfig::load(&cfg_path).unwrap();
        assert_eq!(loaded.hosts[0].credential_refs.as_slice(), [id.as_str()]);
        assert_eq!(loaded.hosts[0].username, "deploy");
        // 重新打开编辑显示已配对摘要；未配对显示（未配对）。
        let cred_name = a.credential_summary_for_host(&a.hosts[0]);
        let edit = HostEditorModal::for_existing(&a.hosts[0], cred_name);
        assert_eq!(edit.field_value_at(HOST_CREDENTIAL_FIELD), "生产机（deploy）");
        let mut unbound = a.hosts[0].clone();
        unbound.credential_refs.clear();
        let edit2 = HostEditorModal::for_existing(&unbound, None);
        assert_eq!(edit2.field_value_at(HOST_CREDENTIAL_FIELD), "（未配对）");
        // 选择“不使用凭证 / 手动输入”清除引用。
        let mut m = edit;
        m.field = HOST_CREDENTIAL_FIELD;
        m.editing = false;
        a.modal = Some(Modal::HostEditor(m));
        a.handle_key(key(KeyCode::Enter));
        // 配对弹窗按 c 清空，Ctrl+S 确定。
        a.handle_key(ch('c'));
        a.handle_key(ctrl('s'));
        match a.modal.as_ref() {
            Some(Modal::HostEditor(h)) => {
                assert!(h.draft.credential_refs.is_empty());
                assert_eq!(h.field_value_at(HOST_CREDENTIAL_FIELD), "（未配对）");
            }
            other => panic!("{other:?}"),
        }
        let _ = dir;
    }

    #[test]
    fn host_editor_inline_new_credential_binds_after_save() {
        let (mut a, dir, cfg_path) = cred_app(vec![]);
        let mut m = HostEditorModal::for_new_host("root");
        m.draft.name = "web".into();
        m.draft.host = "10.0.0.7".into();
        m.field = HOST_CREDENTIAL_FIELD;
        m.editing = false;
        a.modal = Some(Modal::HostEditor(m));
        a.handle_key(key(KeyCode::Enter));
        // 空凭据库：多选配对弹窗，按 n 内联新建。
        match a.modal.as_ref() {
            Some(Modal::CredentialPair(p)) => {
                assert!(p.items.is_empty());
            }
            other => panic!("{other:?}"),
        }
        a.handle_key(ch('n'));
        match a.modal.as_ref() {
            Some(Modal::CredentialEditor(e)) => {
                assert!(e.id.is_none());
                assert_eq!(e.name, "web", "内联新建预填主机名");
                assert_eq!(e.username, "root", "内联新建预填主机用户名");
                assert!(matches!(e.return_to, CredentialReturn::HostPairing(_)));
            }
            other => panic!("应打开新建凭证编辑框：{other:?}"),
        }
        // 改名为 web-cred，进入用户名和密码字段填写。
        for _ in 0.."web".chars().count() {
            a.handle_key(key(KeyCode::Backspace));
        }
        for c in "web-cred".chars() {
            a.handle_key(ch(c));
        }
        a.handle_key(key(KeyCode::Enter));
        a.handle_key(key(KeyCode::Down));
        a.handle_key(key(KeyCode::Enter));
        // 用户名预填了主机用户名 root，先清空再输入 ops。
        for _ in 0.."root".chars().count() {
            a.handle_key(key(KeyCode::Backspace));
        }
        for c in "ops".chars() {
            a.handle_key(ch(c));
        }
        a.handle_key(key(KeyCode::Enter));
        a.handle_key(key(KeyCode::Down));
        a.handle_key(key(KeyCode::Enter));
        for c in "inline-pw".chars() {
            a.handle_key(ch(c));
        }
        let actions = a.handle_key(ctrl('s'));
        let editor = match actions.into_iter().next() {
            Some(Action::SaveCredential { editor }) => *editor,
            other => panic!("{other:?}"),
        };
        let cred_id = a.save_credential(editor, &cfg_path).unwrap();
        assert!(cred_id.starts_with("cred-"));
        match a.modal.as_ref() {
            Some(Modal::CredentialPair(p)) => {
                assert_eq!(p.checked_ids(), vec![cred_id.clone()]);
                assert_eq!(p.items[0].label, "web-cred（ops）");
            }
            other => panic!("保存凭证后应回到配对弹窗：{other:?}"),
        }
        // 配对确认后回到主机编辑器。
        a.handle_key(ctrl('s'));
        match a.modal.as_ref() {
            Some(Modal::HostEditor(h)) => {
                assert_eq!(h.draft.credential_refs.as_slice(), [cred_id.as_str()]);
                assert_eq!(h.draft.username, "ops", "内联新建后自动填好用户名");
                assert_eq!(h.credential_name.as_deref(), Some("web-cred（ops）"));
                assert_eq!(h.field_value_at(HOST_CREDENTIAL_FIELD), "web-cred（ops）");
            }
            other => panic!("配对确认后应回到主机编辑框：{other:?}"),
        }
        let v = Vault::open(&dir.path().join("vault.bin"), "master").unwrap();
        assert_eq!(v.password(&cred_id), Some("inline-pw"));
        assert_eq!(v.username(&cred_id), Some("ops"));
        // 再保存主机。
        let actions = a.handle_key(ctrl('s'));
        let (draft, is_new) = match actions.as_slice() {
            [Action::SaveHost { draft, is_new }] => (draft.clone(), *is_new),
            other => panic!("{other:?}"),
        };
        a.save_host(draft, is_new, &cfg_path).unwrap();
        let loaded = AppConfig::load(&cfg_path).unwrap();
        assert_eq!(loaded.hosts[0].credential_refs.as_slice(), [cred_id.as_str()]);
        assert_eq!(loaded.hosts[0].username, "ops");
    }

    #[test]
    fn host_draft_validate_allows_empty_username_only_with_credential() {
        let mut d = HostDraft {
            id: String::new(),
            name: "web".into(),
            host: "10.0.0.7".into(),
            port: "22".into(),
            username: "  ".into(),
            auth: AuthKind::Password,
            private_key_path: String::new(),
            note: String::new(),
            key_passphrase_ref: None,
            credential_refs: Vec::new(),
            proxy_jump: None,
            proxy_url: String::new(),
            proxy_auth_ref: None,
            group: String::new(),
            color: None,
            tags: String::new(),
            favorite: false,
            last_connected_at: 0,
        };
        assert!(d.validate().unwrap_err().contains("用户名"));
        d.credential_refs = vec!["cred-1".into()];
        assert!(d.validate().is_ok(), "绑定凭证时主机不必单独填用户名");
    }

    fn cred_request_target(
        session_id: SessionId,
        kind: CredentialKind,
    ) -> (CredentialTarget, tokio::sync::oneshot::Receiver<Option<CredentialAnswer>>) {
        let (tx, rx) = tokio::sync::oneshot::channel();
        (
            CredentialTarget::ProtocolAuth {
                request: CredentialRequest {
                    request_id: 1,
                    session_id,
                    attempt: 1,
                    role: Role::Target,
                    host_label: "alpha".into(),
                    kind,
                    username_hint: None,
                    reply: tx,
                },
            },
            rx,
        )
    }

    #[tokio::test]
    async fn credential_picker_shows_name_username_orders_bound_first_and_never_autosends() {
        let mut h = HostConfig::new("h1", "alpha", "1.1.1.1");
        h.username = "local".into();
        h.credential_refs = vec!["cred-b".into()];
        let (mut a, dir, _cfg) = cred_app(vec![h.clone()]);
        a.sessions.push(SessionRecord::new(1, h, 80, 24));
        a.active = Some(0);
        {
            let v = a.vault.as_mut().unwrap();
            v.set("cred-a", Credential::with_password("备用", "ops", "pw-a"));
            v.set("cred-b", Credential::with_password("生产", "deploy", "pw-b"));
            v.set("cred-nopw", Credential::named("仅口令", "keyuser"));
            v.save().unwrap();
        }
        let (target, mut rx) = cred_request_target(1, CredentialKind::Password);
        a.open_credential_picker(target, "选择密码（SSH 认证）");
        match a.modal.as_ref() {
            Some(Modal::Credentials(c)) => {
                let labels: Vec<&str> = c.items.iter().map(|i| i.label.as_str()).collect();
                assert_eq!(labels[0], "生产（deploy）", "配对主机只列配对凭证：{labels:?}");
                assert!(!labels.contains(&"备用（ops）"), "不得混入未配对凭证");
                assert!(!labels.iter().any(|l| l.contains("仅口令")), "没有密码的凭证不列入密码选择");
                assert_eq!(*labels.last().unwrap(), "手动输入密码…");
                assert_eq!(c.selected, 0, "绑定凭证默认选中");
            }
            other => panic!("{other:?}"),
        }
        // 打开弹窗绝不自动发送密码：reply 通道还没有收到任何东西。
        assert!(rx.try_recv().is_err(), "弹窗打开时绝不能自动发送密码");
        // 模拟用户显式选择第一条绑定凭证。
        let item = match a.modal.take() {
            Some(Modal::Credentials(c)) => c.items[c.selected].clone(),
            _ => panic!(),
        };
        assert!(matches!(item.source, CredentialSource::Vault(ref id) if id == "cred-b"));
        let cred = a.vault.as_ref().unwrap().get("cred-b").unwrap().clone();
        let answer = CredentialAnswer {
            username: Some(cred.username.clone()),
            secret: Zeroizing::new(cred.password.clone().unwrap_or_default()),
        };
        // 验证 apply_credential 的协议层回复内容。
        let (target2, rx2) = cred_request_target(1, CredentialKind::Password);
        a.apply_credential(target2, Some(answer.clone())).await;
        let got = rx2.await.unwrap().unwrap();
        assert_eq!(got, answer);
        assert!(got.secret.as_str() == "pw-b");
        let _ = dir;
    }

    #[tokio::test]
    async fn unified_password_roundtrip_through_oneshot() {
        let (mut a, _dir, _cfg) = cred_app(vec![]);
        let (target, rx) = cred_request_target(1, CredentialKind::Password);
        let answer =
            CredentialAnswer { username: Some("user".into()), secret: Zeroizing::new("once-pw".into()) };
        a.apply_credential(target, Some(answer)).await;
        let got = rx.await.unwrap().unwrap();
        assert_eq!(got.username.as_deref(), Some("user"));
        assert_eq!(got.secret.as_str(), "once-pw");
        let dbg = format!("{got:?}");
        assert!(!dbg.contains("once-pw"), "Debug 输出不应包含密码明文：{dbg}");
    }

    #[tokio::test]
    async fn credential_request_none_cancels_and_records_credentials() {
        let (mut a, _dir, _cfg) = cred_app(vec![]);
        let h = HostConfig::new("h1", "alpha", "1.1.1.1");
        a.sessions.push(SessionRecord::new(1, h, 80, 24));
        a.active = Some(0);
        let (target, rx) = cred_request_target(1, CredentialKind::Password);
        a.apply_credential(
            target,
            Some(CredentialAnswer { username: None, secret: Zeroizing::new("pw".into()) }),
        )
        .await;
        assert!(rx.await.unwrap().is_some());
        assert_eq!(a.sessions[0].creds.password.as_ref().map(|s| s.as_str()), Some("pw"));
        let (target2, rx2) = cred_request_target(1, CredentialKind::Password);
        a.apply_credential(target2, None).await;
        assert!(rx2.await.unwrap().is_none());
    }

    #[test]
    fn sidebar_p_edits_bound_credential_or_creates_named_credential_not_host_id_entry() {
        let mut h = HostConfig::new("h1", "alpha", "1.1.1.1");
        h.username = "root".into();
        let (mut a, dir, cfg_path) = cred_app(vec![h]);
        // 未绑定：p 打开新建凭证编辑框，保存后绑定新 cred-... id。
        a.open_host_password_editor("h1");
        match a.modal.as_ref() {
            Some(Modal::CredentialEditor(e)) => {
                assert!(e.id.is_none());
                assert_eq!(e.username, "root");
                assert_eq!(e.field, 2);
                assert!(e.editing);
                assert!(matches!(e.return_to, CredentialReturn::HostPassword { .. }));
            }
            other => panic!("{other:?}"),
        }
        // 输入密码并保存。
        for c in "p-flow-pw".chars() {
            a.handle_key(ch(c));
        }
        let actions = a.handle_key(ctrl('s'));
        let editor = match actions.into_iter().next() {
            Some(Action::SaveCredential { editor }) => *editor,
            other => panic!("{other:?}"),
        };
        let id = a.save_credential(editor, &cfg_path).unwrap();
        assert!(id.starts_with("cred-"));
        assert_eq!(a.hosts[0].credential_refs.as_slice(), [id.as_str()]);
        let v = Vault::open(&dir.path().join("vault.bin"), "master").unwrap();
        assert!(v.get("h1").is_none(), "不应再按 host_id 旧式条目写入密码");
        assert_eq!(v.password(&id), Some("p-flow-pw"));
        assert_eq!(a.effective_username(&a.hosts[0]), "root");
        // 已绑定：再次 p 打开同一凭证编辑（密码留空保持原密码）。
        a.open_host_password_editor("h1");
        match a.modal.as_ref() {
            Some(Modal::CredentialEditor(e)) => {
                assert_eq!(e.id.as_deref(), Some(id.as_str()));
                assert!(e.password.is_empty());
            }
            other => panic!("{other:?}"),
        }
        for c in "p-flow-pw2".chars() {
            a.handle_key(ch(c));
        }
        let actions = a.handle_key(ctrl('s'));
        let editor = match actions.into_iter().next() {
            Some(Action::SaveCredential { editor }) => *editor,
            other => panic!("{other:?}"),
        };
        assert_eq!(a.save_credential(editor, &cfg_path).unwrap(), id, "不应新建条目");
        let v = Vault::open(&dir.path().join("vault.bin"), "master").unwrap();
        assert_eq!(v.password(&id), Some("p-flow-pw2"));
    }

    #[test]
    fn legacy_host_id_credential_still_works_and_edits_in_place() {
        let mut h = HostConfig::new("h1", "alpha", "1.1.1.1");
        h.username = "root".into();
        h.credential_refs = vec!["h1".into()];
        let (mut a, dir, cfg_path) = cred_app(vec![h]);
        {
            let v = a.vault.as_mut().unwrap();
            let mut c = Credential::new("root@1.1.1.1");
            c.password = Some("legacy-pw".into());
            v.set("h1", c);
            v.save().unwrap();
        }
        assert_eq!(a.effective_username(&a.hosts[0]), "root", "旧条目无 username 时回退 host.username");
        a.open_host_password_editor("h1");
        match a.modal.as_ref() {
            Some(Modal::CredentialEditor(e)) => {
                assert_eq!(e.id.as_deref(), Some("h1"));
                assert_eq!(e.name, "root@1.1.1.1");
                assert_eq!(e.username, "root", "旧条目空用户名编辑时预填主机用户名");
            }
            other => panic!("{other:?}"),
        }
        // 密码留空保持旧密码。
        let editor = match a.modal.take() {
            Some(Modal::CredentialEditor(mut e)) => {
                e.editing = false;
                e
            }
            _ => panic!(),
        };
        a.save_credential(editor, &cfg_path).unwrap();
        let v = Vault::open(&dir.path().join("vault.bin"), "master").unwrap();
        assert!(v.get("h1").is_some());
        assert_eq!(v.password("h1"), Some("legacy-pw"));
        assert_eq!(v.username("h1"), Some("root"));
    }

    #[test]
    fn key_passphrase_uses_bound_credential_and_keeps_legacy_ref() {
        let mut h1 = HostConfig::new("h1", "alpha", "1.1.1.1");
        h1.username = "root".into();
        h1.credential_refs = vec!["cred-1".into()];
        let mut h2 = HostConfig::new("h2", "beta", "2.2.2.2");
        h2.username = "root".into();
        let mut h3 = HostConfig::new("h3", "gamma", "3.3.3.3");
        h3.username = "root".into();
        h3.key_passphrase_ref = Some("h3".into());
        let (mut a, dir, cfg_path) = cred_app(vec![h1, h2, h3]);
        {
            let v = a.vault.as_mut().unwrap();
            v.set("cred-1", Credential::with_password("生产", "root", "pw"));
            v.set("h3", {
                let mut c = Credential::new("old key");
                c.key_passphrase = Some("old-kp".into());
                c
            });
            v.save().unwrap();
        }
        // 绑定凭证的主机：口令写入该凭证，优先于旧 key_passphrase_ref。
        a.save_key_passphrase("h1", "bound-kp".into(), &cfg_path).unwrap();
        assert_eq!(a.key_passphrase_for_host(&a.hosts[0]).as_deref(), Some("bound-kp"));
        // 无绑定也无旧 ref：新建命名条目（不是 host_id 条目）并写 host.key_passphrase_ref。
        a.save_key_passphrase("h2", "new-kp".into(), &cfg_path).unwrap();
        let new_ref = a.hosts[1].key_passphrase_ref.clone().expect("应写入 key_passphrase_ref");
        assert!(new_ref.starts_with("cred-"), "{new_ref}");
        assert_eq!(a.key_passphrase_for_host(&a.hosts[1]).as_deref(), Some("new-kp"));
        // 旧 host_id ref 条目仍可读取并原地更新。
        assert_eq!(a.key_passphrase_for_host(&a.hosts[2]).as_deref(), Some("old-kp"));
        a.save_key_passphrase("h3", "old-kp2".into(), &cfg_path).unwrap();
        assert_eq!(a.hosts[2].key_passphrase_ref.as_deref(), Some("h3"));
        assert_eq!(a.key_passphrase_for_host(&a.hosts[2]).as_deref(), Some("old-kp2"));
        let v = Vault::open(&dir.path().join("vault.bin"), "master").unwrap();
        assert!(v.get("h2").is_none(), "不应按 host_id 写入私钥口令");
        assert_eq!(v.key_passphrase(&new_ref), Some("new-kp"));
        assert_eq!(v.key_passphrase("h3"), Some("old-kp2"));
        let loaded = AppConfig::load(&cfg_path).unwrap();
        assert_eq!(loaded.hosts[1].key_passphrase_ref.as_deref(), Some(new_ref.as_str()));
    }

    #[test]
    fn global_c_key_triggers_manage_credentials_from_any_focus() {
        for focus in [Focus::Terminal, Focus::Sidebar, Focus::Sftp] {
            let mut a = app_with_sftp();
            a.focus = focus;
            let actions = a.handle_key(ch('C'));
            assert!(
                matches!(actions.as_slice(), [Action::ManageCredentials]),
                "焦点 {focus:?} 下 C 应打开凭证管理：{actions:?}"
            );
        }
        // 终端模式下 C 作为普通输入发给远端/无会话时不触发管理命令。
        let mut a = app();
        a.mode = Mode::Terminal;
        let actions = a.handle_key(ch('C'));
        assert!(!matches!(actions.as_slice(), [Action::ManageCredentials]));
    }

    #[test]
    fn host_menu_has_manage_credentials_command() {
        let mut a = app();
        let actions = a.activate_menu_item(
            MenuKind::Host,
            crate::menu::menu_item_index(MenuKind::Host, MenuCommand::ManageCredentials).unwrap(),
        );
        assert!(matches!(actions.as_slice(), [Action::ManageCredentials]), "{actions:?}");
    }

    #[test]
    fn credential_can_be_shared_by_multiple_hosts_and_rename_keeps_references() {
        let mut h1 = HostConfig::new("h1", "alpha", "1.1.1.1");
        h1.username = "old1".into();
        h1.credential_refs = vec!["cred-1".into()];
        let mut h2 = HostConfig::new("h2", "beta", "2.2.2.2");
        h2.username = "old2".into();
        h2.credential_refs = vec!["cred-1".into()];
        let (mut a, dir, cfg_path) = cred_app(vec![h1, h2]);
        {
            let v = a.vault.as_mut().unwrap();
            v.set("cred-1", Credential::with_password("共享", "ops", "common-pw"));
            v.save().unwrap();
        }
        assert_eq!(a.credential_ref_count("cred-1"), 2);
        assert_eq!(a.effective_username(&a.hosts[0]), "ops");
        assert_eq!(a.effective_username(&a.hosts[1]), "ops");
        // 重命名不影响两台主机的引用。
        let editor = CredentialEditorModal {
            id: Some("cred-1".into()),
            name: "共享-改名".into(),
            username: "ops".into(),
            password: String::new(),
            key_passphrase: String::new(),
            clear_password: false,
            clear_key_passphrase: false,
            field: 0,
            editing: false,
            error: None,
            return_to: CredentialReturn::Close,
        };
        a.save_credential(editor, &cfg_path).unwrap();
        assert_eq!(a.hosts[0].credential_refs.as_slice(), ["cred-1"]);
        assert_eq!(a.hosts[1].credential_refs.as_slice(), ["cred-1"]);
        // 改用户名对两台主机都生效并持久化。
        let editor = CredentialEditorModal {
            id: Some("cred-1".into()),
            name: "共享-改名".into(),
            username: "ops2".into(),
            password: "new-shared".into(),
            key_passphrase: String::new(),
            clear_password: false,
            clear_key_passphrase: false,
            field: 0,
            editing: false,
            error: None,
            return_to: CredentialReturn::Close,
        };
        a.save_credential(editor, &cfg_path).unwrap();
        let loaded = AppConfig::load(&cfg_path).unwrap();
        assert_eq!(loaded.hosts[0].username, "ops2");
        assert_eq!(loaded.hosts[1].username, "ops2");
        let v = Vault::open(&dir.path().join("vault.bin"), "master").unwrap();
        assert_eq!(v.get("cred-1").unwrap().name, "共享-改名");
        assert_eq!(v.password("cred-1"), Some("new-shared"));
        // 被两台主机引用时阻止删除并提示 2 台。
        let err = a.delete_credential("cred-1").unwrap_err();
        assert!(err.contains("2 台主机引用"), "{err}");
    }

    // ---- C. 列表过滤 / 退出确认 / 键盘发现性 -----------------------------

    #[test]
    fn sidebar_filter_filters_selection_and_actions_target_visible_host() {
        let mut a = app();
        a.focus = Focus::Sidebar;
        a.sidebar_visible = true;
        a.hosts[0].username = "root".into();
        a.hosts[0].note = Some("prod db".into());
        a.hosts[1].username = "admin".into();

        // `/` 开启过滤输入；输入期间字母不会触发命令模式单键（b 不会关侧栏）。
        let actions = a.handle_key(ch('/'));
        assert!(actions.is_empty());
        assert!(a.sidebar_filter.active);
        assert!(a.sidebar_visible);
        a.handle_key(ch('b'));
        assert_eq!(a.sidebar_filter.query, "b", "过滤输入时字母应进入输入框");
        assert!(a.sidebar_visible, "过滤输入时 b 不应触发侧栏开关");
        a.handle_key(ch('e'));
        assert_eq!(a.sidebar_filter.query, "be");
        assert_eq!(a.selected_host, 1, "过滤后选中项应指向第一个匹配条目");
        // 光标编辑：左移后插入，Backspace 删除。
        a.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
        a.handle_key(ch('X'));
        assert_eq!(a.sidebar_filter.query, "bXe");
        a.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
        assert_eq!(a.sidebar_filter.query, "be");
        // Enter 确认并退出输入（保留过滤词与焦点）。
        let actions = a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(actions.is_empty());
        assert!(!a.sidebar_filter.active);
        assert_eq!(a.sidebar_filter.query, "be");
        assert_eq!(a.focus, Focus::Sidebar);
        // 过滤后的可见列表只有一个条目，j/k 不越界。
        a.handle_key(ch('j'));
        assert_eq!(a.selected_host, 1);
        // 确认后 Enter 作用于过滤后的可见选中项（beta → h2）。
        let actions = a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(
            actions.as_slice(),
            [Action::Connect { host_id, .. }] if host_id == "h2"
        ));

        // 返回侧栏：过滤词保留；重新进入输入按 Esc 清空过滤并恢复完整列表。
        a.mode = Mode::Command;
        a.focus = Focus::Sidebar;
        a.handle_key(ch('/'));
        assert!(a.sidebar_filter.active);
        let actions = a.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(actions.is_empty());
        assert!(!a.sidebar_filter.active);
        assert!(a.sidebar_filter.query.is_empty());
        assert_eq!(a.filtered_host_indices(), vec![0, 1]);

        // 匹配名称 / 地址 / 用户名 / 备注；不区分大小写。
        for (q, expect) in [
            ("ALP", vec![0]),
            ("2.2.2", vec![1]),
            ("ADMIN", vec![1]),
            ("PROD DB", vec![0]),
            ("root", vec![0]),
        ] {
            a.sidebar_filter.clear();
            a.sidebar_filter.query = q.to_string();
            assert_eq!(a.filtered_host_indices(), expect, "过滤词 {q}");
        }
        a.sidebar_filter.reset();

        // 无匹配时列表为空，操作不作用于隐藏主机。
        a.handle_key(ch('/'));
        for c in "zzz".chars() {
            a.handle_key(ch(c));
        }
        assert!(a.filtered_host_indices().is_empty());
        assert!(a.visible_selected_host().is_none());
        let actions = a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(actions.is_empty());
        assert!(!a.sidebar_filter.active);
        let actions = a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(actions.is_empty(), "无匹配时 Enter 不应连接隐藏主机：{actions:?}");
        let actions = a.handle_key(ch('d'));
        assert!(actions.is_empty(), "无匹配时 d 不应删除隐藏主机：{actions:?}");
        // Ctrl+U 清空过滤（输入状态下）。
        a.handle_key(ch('/'));
        a.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert!(a.sidebar_filter.query.is_empty());
        assert!(a.sidebar_filter.active);
    }

    #[test]
    fn sidebar_filter_selection_walks_only_visible_matches() {
        let mut a = app();
        a.hosts.push(HostConfig::new("h3", "gamma", "3.3.3.3"));
        a.hosts.push(HostConfig::new("h4", "delta", "4.4.4.4"));
        a.focus = Focus::Sidebar;
        a.sidebar_visible = true;
        // 过滤输入输入字符后 Enter 确认，随后命令模式 j/k/g/G 作用于过滤后的可见项。
        a.handle_key(ch('/'));
        a.handle_key(ch('a'));
        assert_eq!(a.sidebar_filter.query, "a");
        a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let visible = a.filtered_host_indices();
        assert!(!visible.is_empty());
        let first = visible[0];
        assert_eq!(a.selected_host, first);
        a.handle_key(ch('j'));
        if visible.len() > 1 {
            assert_eq!(a.selected_host, visible[1]);
        }
        a.handle_key(ch('G'));
        assert_eq!(a.selected_host, *visible.last().unwrap());
        a.handle_key(ch('g'));
        assert_eq!(a.selected_host, visible[0]);
        // 过滤结果只有 beta 时 Enter 连接 beta。
        a.sidebar_filter.query = "beta".into();
        a.sync_sidebar_filter_selection();
        assert_eq!(a.hosts[a.selected_host].id, "h2");
        assert_eq!(a.sidebar_filter.query, "beta");
    }

    #[test]
    fn sftp_filter_filters_selection_and_clears_on_dir_and_refresh() {
        let mut a = app_with_sftp();
        a.focus = Focus::Sftp;
        let extra = SftpEntry {
            name: "Beta.log".into(),
            path: "/home/user/Beta.log".into(),
            is_dir: false,
            size: 3,
            permissions: None,
        };
        a.active_sftp_mut().unwrap().entries.push(extra);
        // entries: a.txt(0), docs(1), Beta.log(2)

        a.handle_key(ch('/'));
        assert!(a.active_sftp().unwrap().filter.active);
        // 过滤输入期间字母进入输入框（x 不触发删除远端文件）。
        a.handle_key(ch('x'));
        assert_eq!(a.active_sftp().unwrap().filter.query, "x");
        assert_eq!(a.filtered_sftp_indices(), vec![0], "a.txt 匹配 x");
        assert_eq!(a.active_sftp().unwrap().selected, 0);
        // Ctrl+U 清空。
        a.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert!(a.active_sftp().unwrap().filter.query.is_empty());
        // 不区分大小写子串匹配文件名：doc → docs(1)。
        for c in "DOC".chars() {
            a.handle_key(ch(c));
        }
        assert_eq!(a.filtered_sftp_indices(), vec![1]);
        assert_eq!(a.active_sftp().unwrap().selected, 1);
        a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(!a.active_sftp().unwrap().filter.active);
        let actions = a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(
            actions.as_slice(),
            [Action::SftpEnterDir { session: 7, path }] if path == "/home/user/docs"
        ));
        assert!(a.active_sftp().unwrap().filter.query.is_empty(), "进入目录应清空 SFTP 过滤");
        assert!(!a.active_sftp().unwrap().filter.active);

        // 刷新也清空过滤。
        a.active_sftp_mut().unwrap().filter.query = "a.txt".into();
        a.active_sftp_mut().unwrap().filter.active = false;
        let actions = a.handle_key(ch('f'));
        assert!(matches!(actions.as_slice(), [Action::SftpRefresh { session: 7 }]));
        assert!(a.active_sftp().unwrap().filter.query.is_empty(), "刷新应清空 SFTP 过滤");

        // 过滤后只有两个匹配项（a.txt 与 Beta.log），导航只在可见项之间移动。
        a.handle_key(ch('/'));
        for c in "t".chars() {
            a.handle_key(ch(c));
        }
        // "t" 匹配 a.txt(0) 和 Beta.log(2)（docs 不含 t）。
        assert_eq!(a.filtered_sftp_indices(), vec![0, 2]);
        assert_eq!(a.active_sftp().unwrap().selected, 0);
        a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        a.handle_key(ch('j'));
        assert_eq!(a.active_sftp().unwrap().selected, 2);
        let actions = a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(
            matches!(
                actions.as_slice(),
                [Action::SftpDownload { session: 7, remote }] if remote == "/home/user/Beta.log"
            ),
            "Enter 应作用于过滤后的可见选中项：{actions:?}"
        );

        // 无匹配时不产生操作。
        a.handle_key(ch('/'));
        for c in "nope".chars() {
            a.handle_key(ch(c));
        }
        assert!(a.filtered_sftp_indices().is_empty());
        a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let actions = a.handle_key(ch('x'));
        assert!(actions.is_empty(), "无匹配时 x 不应删除隐藏条目：{actions:?}");
        let actions = a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(actions.is_empty(), "无匹配时 Enter 不应作用于隐藏条目：{actions:?}");

        // Esc 清空并退出输入。
        a.handle_key(ch('/'));
        assert!(a.active_sftp().unwrap().filter.active);
        a.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(!a.active_sftp().unwrap().filter.active);
        assert!(a.active_sftp().unwrap().filter.query.is_empty());
        assert_eq!(a.filtered_sftp_indices(), vec![0, 1, 2]);
    }

    #[test]
    fn filter_persists_across_focus_switch_and_does_not_trigger_on_terminal_focus() {
        let mut a = app_with_sftp();
        a.focus = Focus::Sidebar;
        a.sidebar_visible = true;
        a.handle_key(ch('/'));
        a.sidebar_filter.query = "beta".into();
        a.sync_sidebar_filter_selection();
        a.sidebar_filter.active = false;
        // 切换焦点（l / Tab）不清空过滤。
        a.handle_key(ch('l'));
        assert_eq!(a.focus, Focus::Sftp);
        assert_eq!(a.sidebar_filter.query, "beta");
        assert_eq!(a.filtered_host_indices(), vec![1]);
        // 终端焦点按 `/` 不开启过滤并给出短提示。
        a.focus = Focus::Terminal;
        let actions = a.handle_key(ch('/'));
        assert!(actions.is_empty());
        assert!(a.active_filter_panel().is_none());
        let status = a.status.as_ref().expect("终端焦点按 / 应有状态栏提示");
        assert!(status.text.contains("过滤"), "{}", status.text);
    }

    #[test]
    fn host_key_accepted_updates_known_hosts_and_saves_once_with_explicit_path() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("config.toml");
        let mut cfg = AppConfig::default();
        let host = HostConfig::new("h1", "alpha", "10.0.0.1");
        cfg.hosts.push(host.clone());
        let mut a = app_with(cfg);
        a.set_config_path(&cfg_path);
        let id = a.create_session_record(host);
        let res = a
            .on_host_key_accepted(
                id,
                1,
                Role::Target,
                "10.0.0.1",
                22,
                "SHA256:abc",
                HostKeyAcceptVerdict::Accepted,
            )
            .expect("当前 attempt 应接受事件");
        assert!(res.unwrap().contains("首次连接"));
        let saved = AppConfig::load(&cfg_path).unwrap();
        assert_eq!(saved.known_hosts.get("10.0.0.1:22").map(String::as_str), Some("SHA256:abc"));
        assert!(saved.hosts[0].last_connected_at > 0, "应在同一次保存里更新 last_connected_at");
        assert_eq!(a.record_by_id(id).unwrap().host.last_connected_at, saved.hosts[0].last_connected_at);

        // 旧 attempt / 已取消会话的事件应丢弃且不改写配置。
        assert!(a
            .on_host_key_accepted(
                id,
                2,
                Role::Target,
                "10.0.0.1",
                22,
                "SHA256:stale",
                HostKeyAcceptVerdict::Accepted,
            )
            .is_none());
        let saved = AppConfig::load(&cfg_path).unwrap();
        assert_eq!(saved.known_hosts.get("10.0.0.1:22").map(String::as_str), Some("SHA256:abc"));
    }

    #[test]
    fn host_key_accepted_without_config_path_skips_save_without_crashing() {
        let mut cfg = AppConfig::default();
        let host = HostConfig::new("h1", "alpha", "10.0.0.1");
        cfg.hosts.push(host.clone());
        let mut a = app_with(cfg);
        let id = a.create_session_record(host);
        let res = a
            .on_host_key_accepted(
                id,
                1,
                Role::Target,
                "10.0.0.1",
                22,
                "SHA256:abc",
                HostKeyAcceptVerdict::Matched,
            )
            .expect("事件应被接受");
        assert!(res.is_ok(), "无配置路径时应静默跳过保存");
        assert_eq!(a.config.known_hosts.get("10.0.0.1:22").map(String::as_str), Some("SHA256:abc"));
    }

    #[test]
    fn output_and_disconnected_follow_attempt_and_state_rules() {
        let mut a = app();
        let host = HostConfig::new("h1", "alpha", "1.1.1.1");
        let id = a.create_session_record(host);
        {
            let rec = a.record_by_id_mut(id).unwrap();
            rec.mark_authenticating();
            rec.term.feed(b"hello\r\n");
        }
        // 当前 attempt、合理状态下写入终端。
        a.on_ssh_output(id, 1, b"world\r\n");
        assert!(a.record_by_id(id).unwrap().term.visible_lines().iter().any(|l| l.contains("world")));
        // 旧 attempt 丢弃。
        a.on_ssh_output(id, 2, b"stale\r\n");
        assert!(!a.record_by_id(id).unwrap().term.visible_lines().iter().any(|l| l.contains("stale")));

        // 非主动断开 → Failed，带 last_error；之后同 attempt 输出丢弃。
        let _ = a.on_ssh_disconnected(id, 1, SshFailure::ConnectionClosed);
        let rec = a.record_by_id(id).unwrap();
        assert_eq!(rec.state, SessionState::Failed);
        assert_eq!(rec.last_error, Some(SshFailure::ConnectionClosed));
        assert!(rec.term.visible_lines().iter().any(|l| l.contains("hello")), "终端内容应保留");
        a.on_ssh_output(id, 1, b"after-fail\r\n");
        assert!(!a.record_by_id(id).unwrap().term.visible_lines().iter().any(|l| l.contains("after-fail")));

        // 主动断开（user_closed）→ Disconnected，保留内容且不报错状态。
        let host2 = HostConfig::new("h2", "beta", "2.2.2.2");
        let id2 = a.create_session_record(host2);
        a.record_by_id_mut(id2).unwrap().term.feed(b"kept\r\n");
        a.record_by_id_mut(id2).unwrap().user_closed = true;
        let _ = a.on_ssh_disconnected(id2, 1, SshFailure::ConnectionClosed);
        let rec2 = a.record_by_id(id2).unwrap();
        assert_eq!(rec2.state, SessionState::Disconnected);
        assert!(rec2.term.visible_lines().iter().any(|l| l.contains("kept")));
    }

    #[test]
    fn pending_session_removal_aborts_task_clamps_active_and_cleans_sftp() {
        let mut a = app();
        let id1 = a.create_session_record(HostConfig::new("h1", "a", "1.1.1.1"));
        let id2 = a.create_session_record(HostConfig::new("h2", "b", "2.2.2.2"));
        a.remove_session_record(id2);
        assert_eq!(a.active, Some(0));
        assert_eq!(a.sessions.len(), 1);
        assert_eq!(a.sessions[0].id, id1);

        // SFTP 面板属于被关闭的会话时一并清理。
        a.sftp_visible = true;
        set_test_sftp(&mut a, id1, "/", Vec::new());
        a.remove_session_record(id1);
        assert!(!a.sftp_runtimes.contains_key(&id1));
        assert!(!a.sftp_visible);
        assert!(a.sessions.is_empty());
        assert_eq!(a.active, None);
    }

    #[tokio::test]
    async fn credential_queue_cancelled_on_session_removal_and_next_request_shown_after_modal() {
        let mut a = app();
        let host = HostConfig::new("h1", "alpha", "1.1.1.1");
        let id = a.create_session_record(host.clone());
        let mk = |rid: u64| {
            let (tx, rx) = tokio::sync::oneshot::channel();
            (
                CredentialRequest {
                    request_id: rid,
                    session_id: id,
                    attempt: 1,
                    role: Role::Target,
                    host_label: "alpha".into(),
                    kind: CredentialKind::Password,
                    username_hint: None,
                    reply: tx,
                },
                rx,
            )
        };
        let (req1, _rx1) = mk(1);
        let (req2, mut rx2) = mk(2);
        a.enqueue_credential_request(req1);
        assert!(matches!(a.modal, Some(Modal::Credentials(_))));
        assert_eq!(a.record_by_id(id).unwrap().state, SessionState::Authenticating);
        // 第二个请求排队等待（一次一个模态框）。
        a.enqueue_credential_request(req2);
        assert_eq!(a.credential_queue.len(), 1);
        // 会话移除时丢弃其队列请求与当前模态框，下一个请求不会被打开。
        a.remove_session_record(id);
        assert!(a.modal.is_none());
        assert!(a.credential_queue.is_empty());
        assert!(matches!(rx2.try_recv(), Ok(None) | Err(tokio::sync::oneshot::error::TryRecvError::Closed)));
    }

    #[tokio::test]
    async fn removing_pending_record_aborts_task_cancels_stream_and_ignores_late_events() {
        let mut a = app();
        let host = HostConfig::new("h1", "alpha", "1.1.1.1");
        let id = a.create_session_record(host);
        let cancel = crate::ssh::CancelHandle::new();
        let (done_tx, mut done_rx) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(30)).await;
            let _ = done_tx.send(());
        });
        {
            let rec = a.record_by_id_mut(id).unwrap();
            rec.cancel = Some(task.abort_handle());
            rec.connect_cancel = Some(cancel.clone());
        }
        a.remove_session_record(id);
        assert!(cancel.is_cancelled(), "移除 Pending 记录应触发 GuardedStream 取消");
        let join_res = tokio::time::timeout(Duration::from_secs(1), task).await.expect("连接任务应被 abort");
        assert!(join_res.unwrap_err().is_cancelled());
        assert!(done_rx.try_recv().is_err(), "被取消任务不应再发送迟到事件");
        // 迟到事件对已移除会话应被忽略且不崩溃。
        a.on_ssh_output(id, 1, b"late\r\n");
        let _ = a.on_ssh_disconnected(id, 1, SshFailure::ConnectionClosed);
        assert!(a.sessions.is_empty());
    }

    #[test]
    fn key_overrides_affect_command_mode_dispatch() {
        let mut a = app();
        a.focus = Focus::Sidebar;
        a.sidebar_visible = true;
        a.key_overrides
            .insert(crate::keymap::IntentId::NewHost, crate::keybind::KeyChord::parse("m").unwrap());
        let actions = a.handle_key(ch('m'));
        assert!(matches!(actions.as_slice(), [Action::NewHost]), "{actions:?}");
        let actions = a.handle_key(ch('a'));
        assert!(actions.is_empty(), "被覆盖的旧键 a 不应再触发 NewHost：{actions:?}");
    }

    #[test]
    fn pending_cancel_and_close_key_emit_expected_actions() {
        let mut a = app();
        a.create_session_record(HostConfig::new("p1", "p1", "127.0.0.1"));
        let actions = a.handle_key(ch('X'));
        assert!(matches!(actions.as_slice(), [Action::Disconnect]), "{actions:?}");
        // Pending 会话按 w 需要确认；确认后返回关闭动作。
        let actions = a.handle_key(ch('w'));
        assert!(actions.is_empty(), "Pending 会话关闭应先确认：{actions:?}");
        assert!(matches!(
            a.modal.as_ref(),
            Some(Modal::Confirm(c)) if matches!(c.action, ConfirmAction::CloseSession(_))
        ));
        let actions = a.handle_key(ch('y'));
        assert!(
            matches!(actions.as_slice(), [Action::ConfirmAction(ConfirmAction::CloseSession(_))]),
            "{actions:?}"
        );
    }

    #[test]
    fn reconnect_key_enabled_for_failed_and_disconnected_records() {
        for state in [SessionState::Failed, SessionState::Disconnected, SessionState::Connected] {
            let mut a = app();
            let host = HostConfig::new("h1", "alpha", "1.1.1.1");
            let id = a.create_session_record(host);
            {
                let rec = a.record_by_id_mut(id).unwrap();
                if state == SessionState::Failed {
                    rec.mark_failed(SshFailure::ConnectionClosed);
                } else if state == SessionState::Disconnected {
                    rec.mark_disconnected(None);
                } else {
                    // Connected 需要 Live 才会 is_connected；这里直接检查 keymap 谓词用的状态集合。
                    rec.state = SessionState::Connected;
                }
            }
            let items = keymap::key_bar_items(&a);
            let reconnect = items.iter().find(|it| it.display == "R").expect("R 应在提示栏");
            assert!(reconnect.enabled, "{state:?} 时 R 应可用");
            if state != SessionState::Connected {
                let actions = a.handle_key(ch('R'));
                assert!(matches!(actions.as_slice(), [Action::Reconnect]), "{state:?}: {actions:?}");
            }
        }
    }

    #[test]
    fn quit_requires_confirmation_when_sessions_are_connecting() {
        let mut a = app();
        assert_eq!(a.active_session_count(), 0);
        a.create_session_record(HostConfig::new("p1", "p1", "127.0.0.1"));
        a.create_session_record(HostConfig::new("p2", "p2", "127.0.0.1"));
        assert_eq!(a.active_session_count(), 2);
        let actions = a.handle_key(ch('q'));
        assert!(actions.is_empty());
        assert!(!a.quit, "有连接中会话时 q 不应立即退出");
        match &a.modal {
            Some(Modal::Confirm(c)) => {
                assert!(c.message.contains("当前有 2 个活动会话，确定退出？"), "{}", c.message);
                assert!(matches!(c.action, ConfirmAction::Quit));
            }
            other => panic!("应弹出退出确认框，实际：{other:?}"),
        }
        // Esc 取消，留在界面。
        let actions = a.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(actions.is_empty());
        assert!(!a.quit);
        assert!(a.modal.is_none(), "取消后应回到界面");
        // n 取消。
        a.handle_key(ch('q'));
        a.handle_key(ch('n'));
        assert!(!a.quit);
        assert!(a.modal.is_none());
        // y 确认：产生 ConfirmAction::Quit（并设置 quit）。
        a.handle_key(ch('q'));
        let actions = a.handle_key(ch('y'));
        assert!(matches!(actions.as_slice(), [Action::ConfirmAction(ConfirmAction::Quit)]));
        assert!(a.quit);
    }

    #[test]
    fn menu_session_quit_uses_confirmation_when_sessions_exist() {
        let mut a = app();
        a.create_session_record(HostConfig::new("p1", "p1", "127.0.0.1"));
        let idx = crate::menu::menu_item_index(MenuKind::Session, MenuCommand::Quit).unwrap();
        let actions = a.activate_menu_item(MenuKind::Session, idx);
        assert!(actions.is_empty());
        assert!(!a.quit);
        assert!(matches!(a.modal, Some(Modal::Confirm(_))));
        // 没有会话时立即退出。
        let mut b = app();
        let actions = b.activate_menu_item(MenuKind::Session, idx);
        assert!(actions.is_empty());
        assert!(b.quit);
        assert!(b.modal.is_none());
    }

    #[test]
    fn question_mark_in_terminal_mode_is_forwarded_not_help() {
        let mut a = app();
        a.mode = Mode::Terminal;
        a.focus = Focus::Terminal;
        let actions = a.handle_key(ch('?'));
        assert!(actions.is_empty());
        assert!(a.modal.is_none(), "终端模式 ? 不应打开帮助");
        assert_eq!(a.mode, Mode::Terminal);
    }

    #[test]
    fn help_scroll_keys_update_scroll_and_close_resets() {
        let mut a = app();
        a.modal = Some(Modal::Help);
        a.help_max_scroll = 20;
        a.help_scroll = 0;
        a.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
        assert_eq!(a.help_scroll, 1);
        a.handle_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
        assert_eq!(a.help_scroll, 11);
        a.handle_key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE));
        assert_eq!(a.help_scroll, 1);
        a.handle_key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::NONE));
        assert_eq!(a.help_scroll, 20);
        a.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE));
        assert_eq!(a.help_scroll, 0);
        a.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
        a.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(a.modal.is_none());
        assert_eq!(a.help_scroll, 0);
    }

    #[test]
    fn host_editor_jump_chooser_selects_none_and_existing_host() {
        let mut a = app();
        a.hosts[0].name = "alpha".into();
        a.hosts[1].name = "beta".into();
        let mut m = HostEditorModal::for_new_host("root");
        m.draft.host = "10.0.0.9".into();
        m.draft.name = "target".into();
        m.field = HOST_JUMP_FIELD;
        m.editing = false;
        a.modal = Some(Modal::HostEditor(m));
        // Enter 打开选择列表：“无” + 两台已有主机。
        let actions = a.handle_key(key(KeyCode::Enter));
        assert!(actions.is_empty());
        match a.modal.as_ref() {
            Some(Modal::JumpChooser(c)) => {
                assert_eq!(c.items.len(), 3);
                assert_eq!(c.items[0].host_id, None);
                assert_eq!(c.items[1].host_id.as_deref(), Some("h1"));
            }
            other => panic!("期望跳板机选择弹窗：{other:?}"),
        }
        // 选第三项 beta（无 → h1 → h2）。
        a.handle_key(key(KeyCode::Down));
        a.handle_key(key(KeyCode::Down));
        a.handle_key(key(KeyCode::Enter));
        match a.modal.as_ref() {
            Some(Modal::HostEditor(h)) => {
                assert_eq!(h.draft.proxy_jump.as_deref(), Some("h2"));
                assert_eq!(h.jump_name.as_deref(), Some("beta"));
                assert_eq!(h.field_value_at(HOST_JUMP_FIELD), "beta");
            }
            other => panic!("应回到主机编辑框：{other:?}"),
        }
        // 再次打开选择“无”（当前选中 h2，向上两次回到“无”）。
        let _ = a.handle_key(key(KeyCode::Enter));
        a.handle_key(key(KeyCode::Up));
        a.handle_key(key(KeyCode::Up));
        a.handle_key(key(KeyCode::Enter));
        match a.modal.as_ref() {
            Some(Modal::HostEditor(h)) => {
                assert!(h.draft.proxy_jump.is_none());
                assert_eq!(h.field_value_at(HOST_JUMP_FIELD), "（无）");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn save_host_rejects_invalid_jump_references_with_chinese_errors() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let mut a = app();
        a.hosts[0].username = "root".into();
        a.hosts[1].username = "root".into();
        // 自引用。
        let mut d = HostDraft::from_host(&a.hosts[0]);
        d.proxy_jump = Some("h1".into());
        assert!(a.validate_host_draft(&d, false).unwrap_err().contains("自身"));
        assert!(a.save_host(d, false, &path).unwrap_err().contains("自身"));
        // 不存在。
        let mut d = HostDraft::from_host(&a.hosts[0]);
        d.proxy_jump = Some("nope".into());
        let err = a.save_host(d, false, &path).unwrap_err();
        assert!(err.contains("找不到跳板机"), "{err}");
        // 跳板机自身已有跳板机（多跳）。
        a.hosts[1].proxy_jump = Some("h1".into()); // h2 -> h1；h1 尚未配置
        let mut d = HostDraft::from_host(&a.hosts[0]);
        d.proxy_jump = Some("h2".into());
        let err = a.save_host(d, false, &path).unwrap_err();
        assert!(err.contains("多跳") || err.contains("循环"), "{err}");
        // 合法引用保存并持久化。
        a.hosts[1].proxy_jump = None;
        let mut d = HostDraft::from_host(&a.hosts[0]);
        d.proxy_jump = Some("h2".into());
        let idx = a.save_host(d, false, &path).unwrap();
        assert_eq!(idx, 0);
        let loaded = AppConfig::load(&path).unwrap();
        assert_eq!(loaded.hosts[0].proxy_jump.as_deref(), Some("h2"));
    }

    #[tokio::test]
    async fn jump_credential_prompt_title_and_storage_use_jump_role() {
        let mut a = app();
        let host = HostConfig::new("h1", "alpha", "10.0.0.1");
        let id = a.create_session_record(host);
        let mut jump = HostConfig::new("j", "jumphost", "10.0.0.2");
        jump.username = "ops".into();
        a.record_by_id_mut(id).unwrap().jump_host = Some(jump);
        let (tx, _rx) = tokio::sync::oneshot::channel();
        let req = CredentialRequest {
            request_id: 9,
            session_id: id,
            attempt: 1,
            role: Role::Jump,
            host_label: "跳板机 jumphost".into(),
            kind: CredentialKind::Password,
            username_hint: Some("ops".into()),
            reply: tx,
        };
        a.enqueue_credential_request(req);
        let target = match a.modal.take() {
            Some(Modal::Credentials(c)) => {
                assert!(c.title.contains("跳板机") && c.title.contains("jumphost"), "{}", c.title);
                c.target
            }
            other => panic!("期望凭据弹窗：{other:?}"),
        };
        let answer = CredentialAnswer { username: None, secret: zeroize::Zeroizing::new("jump-pw".into()) };
        a.apply_credential(target, Some(answer)).await;
        let rec = a.record_by_id(id).unwrap();
        assert_eq!(rec.creds.jump_password.as_ref().map(|s| s.as_str()), Some("jump-pw"));
        assert!(rec.creds.password.is_none(), "跳板密码不应写入目标密码字段");
    }

    #[test]
    fn host_draft_roundtrip_and_userinfo_validation_for_proxy() {
        let mut h = HostConfig::new("id", "name", "host");
        h.username = "u".into();
        h.proxy_url = "socks5://127.0.0.1:1080".into();
        h.proxy_auth_ref = Some("cred-p".into());
        let draft = HostDraft::from_host(&h);
        assert_eq!(draft.proxy_url, "socks5://127.0.0.1:1080");
        assert_eq!(draft.proxy_auth_ref.as_deref(), Some("cred-p"));
        assert_eq!(draft.to_host(), h);

        let mut bad = draft.clone();
        bad.proxy_url = "http://user:TOPSECRET@proxy.local:8080".into();
        let err = bad.validate().unwrap_err();
        assert!(err.contains("userinfo") || err.contains("用户名"), "{err}");
        assert!(!err.contains("TOPSECRET"), "校验错误不得回显敏感原文：{err}");
    }

    #[test]
    fn proxy_auth_modal_enters_username_password_and_stores_only_in_session_creds() {
        let mut a = app();
        a.hosts[0].username = "root".into();
        let id = a.create_session_record(a.hosts[0].clone());
        // 无用户名提示 → 从字段 0 开始输入用户名，再切到密码字段。
        let (tx, _rx) = tokio::sync::oneshot::channel();
        a.enqueue_credential_request(CredentialRequest {
            request_id: 1,
            session_id: id,
            attempt: 1,
            role: Role::Proxy,
            host_label: "代理 127.0.0.1:8080".into(),
            kind: CredentialKind::ProxyPassword,
            username_hint: None,
            reply: tx,
        });
        match a.modal.as_ref() {
            Some(Modal::ProxyAuth(p)) => {
                assert_eq!(p.field, 0);
                assert!(p.request.host_label.contains("代理"));
            }
            other => panic!("应弹出代理认证输入框：{other:?}"),
        }
        for c in "pxuser".chars() {
            a.handle_key(ch(c));
        }
        // Tab 切到密码字段。
        a.handle_key(key(KeyCode::Tab));
        match a.modal.as_ref() {
            Some(Modal::ProxyAuth(p)) => assert_eq!(p.field, 1),
            other => panic!("{other:?}"),
        }
        for c in "pxpass".chars() {
            a.handle_key(ch(c));
        }
        // 密码字段按 Enter 提交（表单校验：空用户名/密码拒绝）。
        let actions = a.handle_key(key(KeyCode::Enter));
        let (request, user, pass) = match actions.as_slice() {
            [Action::SubmitProxyAuth { request, username, password }] => {
                let user = username.clone();
                let pass = password.clone();
                let target = CredentialTarget::ProtocolAuth {
                    request: CredentialRequest {
                        request_id: request.request_id,
                        session_id: request.session_id,
                        attempt: request.attempt,
                        role: request.role,
                        host_label: request.host_label.clone(),
                        kind: request.kind,
                        username_hint: request.username_hint.clone(),
                        reply: tokio::sync::oneshot::channel().0,
                    },
                };
                drop(target);
                (request.request_id, user, pass)
            }
            other => panic!("期望 SubmitProxyAuth：{other:?}"),
        };
        assert_eq!((request, user.as_str(), pass.as_str()), (1, "pxuser", "pxpass"));
    }

    #[tokio::test]
    async fn proxy_auth_modal_cancel_replies_none_and_submit_stores_session_creds() {
        let mut a = app();
        let id = a.create_session_record(a.hosts[0].clone());
        // 取消：Esc 产生 CancelCredential，请求收到 None。
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        a.enqueue_credential_request(CredentialRequest {
            request_id: 2,
            session_id: id,
            attempt: 1,
            role: Role::Proxy,
            host_label: "代理 p:80".into(),
            kind: CredentialKind::ProxyPassword,
            username_hint: Some("hint".into()),
            reply: tx,
        });
        let actions = a.handle_key(key(KeyCode::Esc));
        match actions.into_iter().next() {
            Some(Action::CancelCredential { target: CredentialTarget::ProtocolAuth { request } }) => {
                request.answer(None);
            }
            other => panic!("期望 CancelCredential：{other:?}"),
        }
        assert!(matches!(rx.try_recv(), Ok(None)), "取消后连接任务应收到 None");

        // 提交：apply_credential 写入 SessionCreds（不写 password 字段，也不保存到配置）。
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        a.enqueue_credential_request(CredentialRequest {
            request_id: 3,
            session_id: id,
            attempt: 1,
            role: Role::Proxy,
            host_label: "代理 p:80".into(),
            kind: CredentialKind::ProxyPassword,
            username_hint: Some("hint".into()),
            reply: tx,
        });
        let target = match a.modal.take() {
            Some(Modal::ProxyAuth(p)) => CredentialTarget::ProtocolAuth { request: p.request },
            other => panic!("{other:?}"),
        };
        a.apply_credential(
            target,
            Some(CredentialAnswer {
                username: Some("px".into()),
                secret: zeroize::Zeroizing::new("pw".into()),
            }),
        )
        .await;
        let rec = a.record_by_id(id).unwrap();
        assert_eq!(rec.creds.proxy_user.as_deref(), Some("px"));
        assert_eq!(rec.creds.proxy_password.as_ref().map(|s| s.as_str()), Some("pw"));
        assert!(rec.creds.password.is_none());
        assert!(matches!(rx.try_recv(), Ok(Some(_))));
        let dbg = format!("{rec:?}");
        assert!(!dbg.contains("pw"), "Debug 不得泄露代理密码：{dbg}");
    }

    #[test]
    fn proxy_plan_priority_auth_ref_and_session_creds() {
        use crate::vault::{Credential, Vault};
        let dir = tempfile::tempdir().unwrap();
        let vpath = dir.path().join("vault.bin");
        let mut v = Vault::create(&vpath, "master").unwrap();
        v.set("cred-g", Credential::with_password("通用代理", "gu", "gpw"));
        v.set("cred-h", Credential::with_password("主机代理", "hu", "hpw"));
        v.set("cred-nopw", Credential::named("无密码", "nu"));
        v.save().unwrap();
        let vault = Vault::open(&vpath, "master").unwrap();

        let mut cfg = AppConfig::default();
        cfg.general.ssh_proxy = "socks5://global.proxy:1080".into();
        cfg.general.ssh_proxy_auth_ref = Some("cred-g".into());
        let mut host = HostConfig::new("h1", "alpha", "10.0.0.1");
        host.username = "root".into();
        cfg.hosts.push(host.clone());
        let mut a = App::new(cfg, Some(vault));

        let creds = crate::session::SessionCreds::default();
        // 1) 主机未配 proxy_url → 用 general.ssh_proxy；auth_ref 回退到 general。
        let plan = a.proxy_connect_plan(&host, &creds).expect("应生成代理计划");
        assert_eq!(plan.url, "socks5://global.proxy:1080");
        assert!(plan.auth_ref_configured);
        let va = plan.vault_auth.as_ref().expect("应解析通用代理凭证");
        assert_eq!(va.username, "gu");
        assert_eq!(va.password.as_str(), "gpw");
        assert!(plan.auth_error.is_none());

        // 2) 主机 proxy_url 与 proxy_auth_ref 优先于通用配置。
        host.proxy_url = "http://host.proxy:8080".into();
        host.proxy_auth_ref = Some("cred-h".into());
        let plan = a.proxy_connect_plan(&host, &creds).unwrap();
        assert_eq!(plan.url, "http://host.proxy:8080");
        let va = plan.vault_auth.as_ref().unwrap();
        assert_eq!((va.username.as_str(), va.password.as_str()), ("hu", "hpw"));

        // 3) 引用缺失 / 无密码 → 结构化 auth_error（中文，不泄露秘密）。
        host.proxy_auth_ref = Some("missing".into());
        let plan = a.proxy_connect_plan(&host, &creds).unwrap();
        assert!(plan.auth_error.as_deref().unwrap_or("").contains("不存在"));
        assert!(plan.vault_auth.is_none());
        host.proxy_auth_ref = Some("cred-nopw".into());
        let plan = a.proxy_connect_plan(&host, &creds).unwrap();
        assert!(plan.auth_error.as_deref().unwrap_or("").contains("没有密码"));

        // 4) 未配置 ref 时使用 SessionCreds 中已交互保存的凭据，不标记 auth_ref。
        host.proxy_auth_ref = None;
        a.config.general.ssh_proxy_auth_ref = None;
        let creds2 = crate::session::SessionCreds {
            proxy_user: Some("su".into()),
            proxy_password: Some(zeroize::Zeroizing::new("spw".into())),
            ..Default::default()
        };
        let plan = a.proxy_connect_plan(&host, &creds2).unwrap();
        assert!(!plan.auth_ref_configured);
        let sa = plan.session_auth.as_ref().unwrap();
        assert_eq!((sa.username.as_str(), sa.password.as_str()), ("su", "spw"));

        // 5) 没有任何代理 URL → None。
        a.config.general.ssh_proxy.clear();
        host.proxy_url.clear();
        assert!(a.proxy_connect_plan(&host, &creds).is_none());
    }

    #[test]
    fn proxy_auth_ref_counts_toward_ref_count_and_blocks_delete() {
        use crate::vault::{Credential, Vault};
        let dir = tempfile::tempdir().unwrap();
        let vpath = dir.path().join("vault.bin");
        let mut v = Vault::create(&vpath, "master").unwrap();
        v.set("cred-p", Credential::with_password("代理", "pu", "ppw"));
        v.save().unwrap();
        let vault = Vault::open(&vpath, "master").unwrap();
        let mut cfg = AppConfig::default();
        cfg.general.ssh_proxy_auth_ref = Some("cred-p".into());
        let mut h1 = HostConfig::new("h1", "a", "1.1.1.1");
        h1.credential_refs = vec!["cred-p".into()];
        let mut h2 = HostConfig::new("h2", "b", "2.2.2.2");
        h2.proxy_auth_ref = Some("cred-p".into());
        cfg.hosts.push(h1);
        cfg.hosts.push(h2);
        let mut a = App::new(cfg, Some(vault));
        assert_eq!(a.credential_host_ref_count("cred-p"), 2);
        assert_eq!(a.credential_general_ref_count("cred-p"), 1);
        assert_eq!(a.credential_ref_count("cred-p"), 3);
        a.open_credential_manager();
        match a.modal.as_ref() {
            Some(Modal::CredentialManager(m)) => {
                assert_eq!(m.entries[0].ref_count, 3, "凭证管理应展示含代理引用的总数");
            }
            other => panic!("{other:?}"),
        }
        let err = a.delete_credential("cred-p").unwrap_err();
        assert!(err.contains("3 处") && err.contains("通用代理"), "{err}");
        a.config.general.ssh_proxy_auth_ref = None;
        assert_eq!(a.credential_ref_count("cred-p"), 2);
        let err = a.delete_credential("cred-p").unwrap_err();
        assert!(err.contains("2 台主机引用"), "{err}");
        a.hosts[1].proxy_auth_ref = None;
        assert_eq!(a.credential_ref_count("cred-p"), 1);
        a.hosts[0].credential_refs.clear();
        assert_eq!(a.credential_ref_count("cred-p"), 0);
        a.delete_credential("cred-p").unwrap();
    }

    #[test]
    fn host_editor_proxy_credential_chooser_sets_proxy_auth_ref() {
        use crate::vault::{Credential, Vault};
        let dir = tempfile::tempdir().unwrap();
        let vpath = dir.path().join("vault.bin");
        let mut v = Vault::create(&vpath, "master").unwrap();
        v.set("cred-p", Credential::with_password("代理", "pu", "ppw"));
        v.set("cred-nopw", Credential::named("无密码", "nu"));
        v.save().unwrap();
        let vault = Vault::open(&vpath, "master").unwrap();
        let mut cfg = AppConfig::default();
        cfg.hosts.push(HostConfig::new("h1", "alpha", "10.0.0.1"));
        let mut a = App::new(cfg, Some(vault));
        let host = HostConfig::new("new", "web", "10.0.0.9");
        let mut m = HostEditorModal::for_existing(&host, None);
        m.field = HOST_PROXY_CRED_FIELD;
        a.modal = Some(Modal::HostEditor(m));
        let actions = a.handle_key(key(KeyCode::Enter));
        assert!(actions.is_empty());
        match a.modal.as_ref() {
            Some(Modal::CredentialChooser(c)) => {
                assert!(c.proxy_mode);
                assert_eq!(c.items.len(), 2, "只列出有密码的凭证 + 不使用");
                assert!(c.items[0].label.contains("代理"));
            }
            other => panic!("期望代理凭证选择框：{other:?}"),
        }
        // 默认选中“不使用”，向上移动到第一条有密码凭证。
        let _ = a.handle_key(key(KeyCode::Up));
        let actions = a.handle_key(key(KeyCode::Enter));
        assert!(actions.is_empty());
        match a.modal.as_ref() {
            Some(Modal::HostEditor(h)) => {
                assert_eq!(h.draft.proxy_auth_ref.as_deref(), Some("cred-p"));
                assert_eq!(h.proxy_credential_name.as_deref(), Some("代理"));
                assert_eq!(h.field_value_at(HOST_PROXY_CRED_FIELD), "代理");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn auto_reconnect_schedules_retries_and_exhausts() {
        let mut cfg = AppConfig::default();
        cfg.general.auto_reconnect = true;
        cfg.general.auto_reconnect_max_attempts = 2;
        let mut a = App::new(cfg, None);
        let host = HostConfig::new("h1", "alpha", "10.0.0.1");
        let id = a.create_session_record(host);
        a.record_by_id_mut(id).unwrap().term.feed(b"old-output\r\n");
        a.record_by_id_mut(id).unwrap().state = SessionState::Connected;

        let plan = a.on_ssh_disconnected(id, 1, SshFailure::ConnectionClosed).expect("应计划自动重连");
        assert_eq!(plan.session_id, id);
        assert_eq!(plan.attempt, 2);
        assert_eq!(plan.delay, AUTO_RECONNECT_DELAY);
        {
            let rec = a.record_by_id(id).unwrap();
            assert_eq!(rec.state, SessionState::Reconnecting);
            assert_eq!(rec.attempt, 2);
            assert_eq!(rec.auto_reconnect_attempts, 1);
            assert!(rec.term.is_empty(), "自动重连应重建/清空终端");
            assert!(rec.last_error.is_none());
            assert!(matches!(rec.conn, crate::session::SessionConn::Reconnecting));
        }
        assert!(a.status.as_ref().unwrap().text.contains("自动重连"));

        // 延迟到点开始新尝试（Reconnecting → Pending）。
        a.record_by_id_mut(id).unwrap().begin_auto_reconnect_connect();
        assert_eq!(a.record_by_id(id).unwrap().state, SessionState::Pending);
        // 第 2 次失败 → 还有 1 次机会（max=2）。
        let plan2 = a
            .on_ssh_disconnected(id, 2, SshFailure::Timeout { phase: "TCP".into() })
            .expect("应计划第 2 次自动重连");
        assert_eq!(plan2.attempt, 3);
        assert_eq!(a.record_by_id(id).unwrap().auto_reconnect_attempts, 2);
        // 第 3 次失败 → 耗尽 → Failed 保留 last_error。
        let plan3 = a.on_ssh_disconnected(id, 3, SshFailure::ConnectionClosed);
        assert!(plan3.is_none());
        let rec = a.record_by_id(id).unwrap();
        assert_eq!(rec.state, SessionState::Failed);
        assert_eq!(rec.last_error, Some(SshFailure::ConnectionClosed));
        assert!(a.status.as_ref().unwrap().text.contains("自动重连已耗尽"));
    }

    #[test]
    fn auto_reconnect_disabled_zero_or_non_retryable_fails_without_retry() {
        // 关闭自动重连。
        let mut a = app();
        let id = a.create_session_record(HostConfig::new("h1", "alpha", "10.0.0.1"));
        assert!(a.on_ssh_disconnected(id, 1, SshFailure::ConnectionClosed).is_none());
        assert_eq!(a.record_by_id(id).unwrap().state, SessionState::Failed);

        // max_attempts=0 等同不自动重连。
        let mut cfg = AppConfig::default();
        cfg.general.auto_reconnect = true;
        cfg.general.auto_reconnect_max_attempts = 0;
        let mut b = App::new(cfg, None);
        let id = b.create_session_record(HostConfig::new("h1", "alpha", "10.0.0.1"));
        assert!(b.on_ssh_disconnected(id, 1, SshFailure::ConnectionClosed).is_none());
        assert_eq!(b.record_by_id(id).unwrap().state, SessionState::Failed);

        // 认证 / 主机密钥 / 代理失败不自动重连。
        let mut cfg = AppConfig::default();
        cfg.general.auto_reconnect = true;
        cfg.general.auto_reconnect_max_attempts = 3;
        for reason in [
            SshFailure::Auth("bad".into()),
            SshFailure::Proxy("407".into()),
            SshFailure::HostKeyMismatch {
                role: Role::Target,
                host: "h".into(),
                port: 22,
                expected: "a".into(),
                actual: "b".into(),
                name: None,
            },
        ] {
            let mut c = App::new(cfg.clone(), None);
            let id = c.create_session_record(HostConfig::new("h1", "alpha", "10.0.0.1"));
            assert!(c.on_ssh_disconnected(id, 1, reason.clone()).is_none(), "{reason:?}");
            let rec = c.record_by_id(id).unwrap();
            assert_eq!(rec.state, SessionState::Failed);
            assert_eq!(rec.auto_reconnect_attempts, 0);
        }

        // Cancelled 且非主动 → Disconnected（不重连）；user_closed → Disconnected。
        let mut d = App::new(cfg.clone(), None);
        let id = d.create_session_record(HostConfig::new("h1", "alpha", "10.0.0.1"));
        assert!(d.on_ssh_disconnected(id, 1, SshFailure::Cancelled).is_none());
        assert_eq!(d.record_by_id(id).unwrap().state, SessionState::Disconnected);
        let id2 = d.create_session_record(HostConfig::new("h2", "beta", "10.0.0.2"));
        d.record_by_id_mut(id2).unwrap().user_closed = true;
        assert!(d.on_ssh_disconnected(id2, 1, SshFailure::ConnectionClosed).is_none());
        assert_eq!(d.record_by_id(id2).unwrap().state, SessionState::Disconnected);
    }

    #[test]
    fn auto_reconnect_records_sftp_reload_and_clears_sftp_panel() {
        let mut cfg = AppConfig::default();
        cfg.general.auto_reconnect = true;
        cfg.general.auto_reconnect_max_attempts = 1;
        let mut a = App::new(cfg, None);
        let id = a.create_session_record(HostConfig::new("h1", "alpha", "10.0.0.1"));
        a.sftp_visible = true;
        set_test_sftp(&mut a, id, "/home", Vec::new());
        let plan = a.on_ssh_disconnected(id, 1, SshFailure::ConnectionClosed);
        assert!(plan.is_some());
        assert!(a.record_by_id(id).unwrap().reload_sftp_after_reconnect);
        // 主循环随后调用 stop_sftp_runtime 清理旧 runtime 并保留 resume cwd。
        a.clear_sftp_for_session(id);
        assert!(!a.sftp_runtimes.contains_key(&id));
        assert_eq!(a.sftp_resume_cwd.get(&id).map(String::as_str), Some("/home"));
        assert!(a.take_reload_sftp_request(id), "应返回重载标记");
        assert!(!a.take_reload_sftp_request(id), "标记取出后清零");
    }

    #[tokio::test]
    async fn credential_queue_supports_multiple_sessions_and_cancel() {
        let mut a = app();
        let id1 = a.create_session_record(HostConfig::new("h1", "alpha", "10.0.0.1"));
        let id2 = a.create_session_record(HostConfig::new("h2", "beta", "10.0.0.2"));
        let mk = |rid: u64, sid: SessionId| {
            let (tx, rx) = tokio::sync::oneshot::channel();
            (
                CredentialRequest {
                    request_id: rid,
                    session_id: sid,
                    attempt: 1,
                    role: Role::Target,
                    host_label: "host".into(),
                    kind: CredentialKind::Password,
                    username_hint: None,
                    reply: tx,
                },
                rx,
            )
        };
        let (r1, mut rx1) = mk(1, id1);
        let (r2, mut rx2) = mk(2, id2);
        a.enqueue_credential_request(r1);
        a.enqueue_credential_request(r2);
        assert!(matches!(a.modal, Some(Modal::Credentials(_))));
        assert_eq!(a.credential_queue.len(), 1);
        // 移除会话 1：其当前模态框被丢弃并应答 None；队列中的会话 2 请求随后可显示。
        a.remove_session_record(id1);
        assert!(a.modal.is_none());
        assert!(
            matches!(rx1.try_recv(), Ok(None) | Err(tokio::sync::oneshot::error::TryRecvError::Closed)),
            "会话 1 请求应收到取消/关闭"
        );
        assert_eq!(a.credential_queue.len(), 1);
        a.show_next_credential_request();
        match a.modal.as_ref() {
            Some(Modal::Credentials(c)) => match &c.target {
                CredentialTarget::ProtocolAuth { request } => {
                    assert_eq!(request.session_id, id2);
                    assert_eq!(request.request_id, 2);
                }
                other => panic!("{other:?}"),
            },
            other => panic!("应显示会话 2 的请求：{other:?}"),
        }
        // 移除会话 2：丢弃模态框并取消请求。
        a.remove_session_record(id2);
        assert!(a.modal.is_none());
        assert!(matches!(rx2.try_recv(), Ok(None) | Err(tokio::sync::oneshot::error::TryRecvError::Closed)));
    }

    #[test]
    fn digit_keys_select_nth_session_in_command_mode() {
        let mut a = app();
        for name in ["alpha", "beta", "gamma"] {
            a.create_session_record(HostConfig::new(name, name, "127.0.0.1"));
        }
        a.active = Some(0);
        let actions = a.handle_key(ch('2'));
        assert!(actions.is_empty(), "{actions:?}");
        assert_eq!(a.active, Some(1));
        assert_eq!(a.active_session().unwrap().host_label, "beta");

        // Failed 记录也可用数字选中（显示失败占位视图）。
        a.sessions[2].mark_failed(SshFailure::ConnectionClosed);
        let actions = a.handle_key(ch('3'));
        assert!(actions.is_empty());
        assert_eq!(a.active, Some(2));
        assert_eq!(a.active_session().unwrap().state, SessionState::Failed);

        // 0 无绑定；超出记录数给出提示且不改变 active。
        let actions = a.handle_key(ch('0'));
        assert!(actions.is_empty());
        assert_eq!(a.active, Some(2));
        let actions = a.handle_key(ch('4'));
        assert!(actions.is_empty());
        assert_eq!(a.active, Some(2));
        assert!(a.status.as_ref().unwrap().text.contains("没有第 4 个会话"));

        // 终端模式下数字不触发命令模式切换（由 handle_terminal_mode_key 处理）。
        a.mode = Mode::Terminal;
        let actions = a.handle_key(ch('1'));
        assert!(actions.is_empty());
        assert_eq!(a.active, Some(2), "终端模式数字不应切换会话");
    }

    #[test]
    fn close_session_key_confirms_active_states_and_directly_removes_terminal_states() {
        for state in [
            SessionState::Pending,
            SessionState::Authenticating,
            SessionState::Connected,
            SessionState::Reconnecting,
        ] {
            let mut a = app();
            let id = a.create_session_record(HostConfig::new("h1", "alpha", "1.1.1.1"));
            a.active = Some(0);
            a.sessions[0].state = state;
            let actions = a.handle_key(ch('w'));
            assert!(actions.is_empty(), "{state:?} 关闭应先确认：{actions:?}");
            match a.modal.as_ref() {
                Some(Modal::Confirm(c)) => {
                    assert!(matches!(c.action, ConfirmAction::CloseSession(sid) if sid == id));
                    assert!(c.message.contains("alpha"), "确认框应包含会话名：{}", c.message);
                }
                other => panic!("{state:?} 应弹出关闭确认框：{other:?}"),
            }
            // y 确认产生 ConfirmAction::CloseSession（由主循环执行实际关闭）。
            let actions = a.handle_key(ch('y'));
            assert!(
                matches!(actions.as_slice(), [Action::ConfirmAction(ConfirmAction::CloseSession(sid))] if *sid == id),
                "{state:?}: {actions:?}"
            );
            // Esc 取消不关闭。
            let mut b = app();
            let idb = b.create_session_record(HostConfig::new("h1", "alpha", "1.1.1.1"));
            b.active = Some(0);
            b.sessions[0].state = state;
            b.handle_key(ch('w'));
            let actions = b.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
            assert!(actions.is_empty());
            assert!(b.modal.is_none());
            assert!(b.record_by_id(idb).is_some(), "取消关闭后记录应保留");
        }
        for state in [SessionState::Failed, SessionState::Disconnected] {
            let mut a = app();
            let id = a.create_session_record(HostConfig::new("h1", "alpha", "1.1.1.1"));
            a.active = Some(0);
            match state {
                SessionState::Failed => a.sessions[0].mark_failed(SshFailure::ConnectionClosed),
                SessionState::Disconnected => a.sessions[0].mark_disconnected(None),
                _ => unreachable!(),
            }
            let actions = a.handle_key(ch('w'));
            assert!(a.modal.is_none(), "{state:?} 关闭不应弹确认");
            assert!(
                matches!(actions.as_slice(), [Action::CloseSession { session }] if *session == id),
                "{state:?}: {actions:?}"
            );
        }
    }

    #[test]
    fn session_menu_and_chip_context_menu_request_close_for_target() {
        let mut a = app();
        let id1 = a.create_session_record(HostConfig::new("h1", "alpha", "1.1.1.1"));
        let id2 = a.create_session_record(HostConfig::new("h2", "beta", "2.2.2.2"));
        a.active = Some(0);
        // 顶部会话菜单“关闭会话”作用于当前活动会话。
        let idx = crate::menu::menu_item_index(MenuKind::Session, MenuCommand::CloseSession).unwrap();
        let actions = a.activate_menu_item(MenuKind::Session, idx);
        assert!(actions.is_empty());
        match a.modal.as_ref() {
            Some(Modal::Confirm(c)) => {
                assert!(matches!(c.action, ConfirmAction::CloseSession(sid) if sid == id1));
            }
            other => panic!("{other:?}"),
        }
        a.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

        // 非活动 Failed 会话的上下文菜单直接返回关闭动作（无需确认）。
        a.sessions[1].mark_failed(SshFailure::ConnectionClosed);
        a.menu_target_session = Some(id2);
        let idx = crate::menu::menu_item_index(MenuKind::SessionContext, MenuCommand::CloseSession).unwrap();
        let actions = a.activate_menu_item(MenuKind::SessionContext, idx);
        assert!(
            matches!(actions.as_slice(), [Action::CloseSession { session }] if *session == id2),
            "{actions:?}"
        );
        assert!(a.menu_target_session.is_none(), "执行后应清除上下文目标");
        assert!(a.active_session().is_some_and(|r| r.id == id1), "关闭非活动会话不应改变 active");
    }

    #[test]
    fn switch_to_non_live_hides_sftp_and_moves_focus_but_preserves_runtime() {
        let mut a = app();
        let id1 = a.create_session_record(HostConfig::new("h1", "alpha", "1.1.1.1"));
        let _id2 = a.create_session_record(HostConfig::new("h2", "beta", "2.2.2.2"));
        a.active = Some(0);
        a.sftp_visible = true;
        set_test_sftp(&mut a, id1, "/home/alpha", Vec::new());
        a.focus = Focus::Sftp;
        assert!(!a.active_sftp_allowed(), "Pending 活动会话不允许 SFTP");
        assert!(!a.visible_panels().contains(&Focus::Sftp), "非 Live 时 SFTP 不进入焦点循环");
        a.ensure_focus_visible();
        assert_eq!(a.focus, Focus::Terminal, "非 Live 时焦点应收回终端");

        // 切到另一条非 Live 记录：保留各会话独立 runtime，只隐藏 SFTP 面板。
        a.sftp_visible = true;
        a.focus = Focus::Sftp;
        let need_sftp = a.activate_session_index(1);
        assert!(!need_sftp);
        assert!(a.sftp_runtimes.contains_key(&id1), "切换会话不应销毁旧会话 runtime");
        assert!(a.sftp_visible, "切换非 Live 不清除用户此前开启 SFTP 的意愿");
        assert_eq!(a.focus, Focus::Terminal);
        assert_eq!(a.active, Some(1));
        let items = keymap::key_bar_items(&a);
        let s_item = items.iter().find(|i| i.display == "s").expect("s 应在提示栏");
        assert!(!s_item.enabled, "非 Live 会话时 SFTP 键应禁用/略暗");
        let actions = a.handle_key(ch('s'));
        assert!(actions.is_empty(), "非 Live 会话按 s 不应开关 SFTP：{actions:?}");
        assert!(a.status.as_ref().is_some_and(|s| s.text.contains("无法打开 SFTP")));
    }

    #[test]
    fn quit_confirmation_counts_only_active_task_states() {
        let mut a = app();
        for (name, state) in [
            ("pending", SessionState::Pending),
            ("auth", SessionState::Authenticating),
            ("conn", SessionState::Connected),
            ("reconn", SessionState::Reconnecting),
            ("disc", SessionState::Disconnected),
            ("fail", SessionState::Failed),
        ] {
            let id = a.create_session_record(HostConfig::new(name, name, "127.0.0.1"));
            let rec = a.record_by_id_mut(id).unwrap();
            match state {
                SessionState::Failed => rec.mark_failed(SshFailure::ConnectionClosed),
                SessionState::Disconnected => rec.mark_disconnected(None),
                other => rec.state = other,
            }
        }
        assert_eq!(a.active_session_count(), 4, "仅统计 Pending/Authenticating/Connected/Reconnecting");
        let actions = a.handle_key(ch('q'));
        assert!(actions.is_empty());
        match a.modal.as_ref() {
            Some(Modal::Confirm(c)) => {
                assert_eq!(c.message, "当前有 4 个活动会话，确定退出？");
                assert!(matches!(c.action, ConfirmAction::Quit));
            }
            other => panic!("{other:?}"),
        }
    }

    // ---- R6 回滚搜索 -------------------------------------------------------

    fn app_with_searchable_term(lines: &[&str]) -> App {
        let mut a = app();
        let id = a.create_session_record(HostConfig::new("h1", "alpha", "127.0.0.1"));
        let mut data = String::new();
        for l in lines {
            data.push_str(l);
            data.push_str("\r\n");
        }
        a.record_by_id_mut(id).unwrap().term.feed(data.as_bytes());
        a.focus = Focus::Terminal;
        a
    }

    #[test]
    fn search_keyboard_state_transitions_input_navigation_and_escape() {
        let lines: Vec<String> = (0..40).map(|i| format!("row{i} foo")).collect();
        let refs: Vec<&str> = lines.iter().map(|s| s.as_str()).collect();
        let mut a = app_with_searchable_term(&refs);

        // f 打开搜索输入态。
        let actions = a.handle_key(ch('f'));
        assert!(actions.is_empty());
        assert!(a.search.active && a.search.editing, "f 应打开搜索输入栏");
        assert_eq!(a.search.query, "");

        // 实时增量输入 + 定位到最底部（最新）匹配。
        for c in "foo".chars() {
            a.handle_key(ch(c));
        }
        assert_eq!(a.search.query, "foo");
        assert_eq!(a.search.matches.len(), 40);
        assert_eq!(a.search.current, Some(39), "默认定位到最底部（最新）匹配");
        let cur = a.search.current_match().unwrap();
        let rows = a.sessions[0].term.size().1 as usize;
        let viewport_row = cur.line.0 + a.sessions[0].term.display_offset() as i32;
        assert!((0..rows as i32).contains(&viewport_row), "匹配行应滚动到视口内：{viewport_row}");
        assert!(a.sessions[0].term.visible_lines().iter().any(|l| l.contains("row39")), "最新匹配应可见");
        assert!(a.status.as_ref().is_some_and(|s| s.text.contains("第 40/40 个匹配")));

        // 输入编辑：Backspace / 左右光标 / Ctrl+U 清空。
        a.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
        assert_eq!(a.search.query, "fo");
        a.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
        a.handle_key(ch('X'));
        assert_eq!(a.search.query, "fXo");
        a.handle_key(ctrl('u'));
        assert_eq!(a.search.query, "");
        assert!(a.search.matches.is_empty());
        for c in "row5".chars() {
            a.handle_key(ch(c));
        }
        // row5 只在历史中 → 触发向上滚动。
        let offset_after_search = a.sessions[0].term.display_offset();
        assert!(offset_after_search > 0, "匹配历史行时应向上滚动：{offset_after_search}");

        // Enter 进入导航态；n/N 在单匹配时保持，其他键被搜索状态消费。
        a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(a.search.active && !a.search.editing, "Enter 应进入导航态");
        assert_eq!(a.search.current, Some(0));
        a.handle_key(ch('n'));
        assert_eq!(a.search.current, Some(0));
        a.handle_key(ch('N'));
        assert_eq!(a.search.current, Some(0));
        a.handle_key(ch('f'));
        assert!(a.search.active && !a.search.editing, "导航态按键不应穿透到命令模式");
        a.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(!a.search.active);
    }

    #[test]
    fn search_navigation_cycles_and_escape_preserves_scroll_and_clears() {
        let lines: Vec<String> =
            (0..30).map(|i| if i % 10 == 5 { format!("hit{i}") } else { format!("miss{i}") }).collect();
        let refs: Vec<&str> = lines.iter().map(|s| s.as_str()).collect();
        let mut a = app_with_searchable_term(&refs);
        a.handle_key(ch('f'));
        for c in "hit".chars() {
            a.handle_key(ch(c));
        }
        assert_eq!(a.search.matches.len(), 3);
        assert_eq!(a.search.current, Some(2), "定位到最新匹配 hit25");
        assert!(a.output_contains_visible("hit25"));
        a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        // n：下一个（循环回最早的 hit5）；N：回到 hit25。
        a.handle_key(ch('n'));
        assert_eq!(a.search.current, Some(0));
        assert!(a.output_contains_visible("hit5"));
        a.handle_key(ch('N'));
        assert_eq!(a.search.current, Some(2));
        assert!(a.output_contains_visible("hit25"));
        // Esc 退出：清楚查询/匹配，但保留当前滚动位置。
        let offset = a.sessions[0].term.display_offset();
        a.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(!a.search.active);
        assert!(a.search.matches.is_empty());
        assert!(a.search.query.is_empty());
        assert_eq!(a.sessions[0].term.display_offset(), offset, "Esc 应保留滚动位置");
        assert!(a.force_redraw);
    }

    impl App {
        fn output_contains_visible(&self, needle: &str) -> bool {
            self.active_session().is_some_and(|r| r.term.visible_lines().iter().any(|l| l.contains(needle)))
        }
    }

    #[test]
    fn search_no_match_shows_status_and_keeps_search_open() {
        let mut a = app_with_searchable_term(&["hello world", "second line"]);
        a.handle_key(ch('f'));
        for c in "zzz".chars() {
            a.handle_key(ch(c));
        }
        assert!(a.search.active);
        assert!(a.search.matches.is_empty());
        assert_eq!(a.search.match_label(), "无匹配");
        assert!(a.status.as_ref().is_some_and(|s| s.text.contains("无匹配")), "{:?}", a.status);
        a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(!a.search.editing, "有查询时 Enter 仍进入导航态");
        a.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(!a.search.active);
    }

    #[test]
    fn search_guard_sftp_f_refreshes_and_terminal_mode_f_is_remote() {
        // SFTP 焦点 f 仍是刷新，不打开搜索。
        let mut a = app_with_sftp();
        a.focus = Focus::Sftp;
        let actions = a.handle_key(ch('f'));
        assert!(
            matches!(actions.as_slice(), [Action::SftpRefresh { session: 7 }]),
            "SFTP 焦点 f 应触发刷新而不是搜索：{actions:?}"
        );
        assert!(!a.search.active, "SFTP 焦点 f 不应打开搜索");
        let terminal_b = crate::keymap::bindings_for(Context::CommandTerminal)
            .into_iter()
            .find(|b| b.display == "f")
            .expect("终端焦点应有 f 绑定");
        assert_eq!(terminal_b.intent, Intent::SearchScrollback);
        let sftp_b = crate::keymap::bindings_for(Context::CommandSftp)
            .into_iter()
            .find(|b| b.display == "f")
            .expect("SFTP 焦点应有 f 绑定");
        assert_eq!(sftp_b.intent, Intent::SftpRefresh);

        // 终端模式下 f 不进入搜索（无连接时也不产生本地搜索状态）。
        let mut a2 = app_with_searchable_term(&["hello"]);
        a2.mode = Mode::Terminal;
        let actions = a2.handle_key(ch('f'));
        assert!(actions.is_empty());
        assert!(!a2.search.active, "终端模式 f 不应打开搜索");
    }

    #[test]
    fn search_menu_item_starts_search() {
        let mut a = app_with_searchable_term(&["hello"]);
        let idx = crate::menu::menu_item_index(MenuKind::View, MenuCommand::SearchScrollback)
            .expect("视图菜单应有搜索回滚");
        let actions = a.activate_menu_item(MenuKind::View, idx);
        assert!(actions.is_empty());
        assert!(a.search.active && a.search.editing);
    }

    // ---- R12 滚轮手势合并与响铃 -------------------------------------------

    fn scroll_event(kind: MouseEventKind, col: u16, row: u16) -> MouseEvent {
        MouseEvent { kind, column: col, row, modifiers: KeyModifiers::NONE }
    }

    fn app_with_many_lines(count: usize) -> App {
        let lines: Vec<String> = (0..count).map(|i| format!("line{i}")).collect();
        let refs: Vec<&str> = lines.iter().map(|s| s.as_str()).collect();
        let mut a = app_with_searchable_term(&refs);
        a.layout.terminal = Rect::new(0, 0, 80, 20);
        a
    }

    #[test]
    fn wheel_gesture_merges_applies_lines_and_quiet_flush() {
        let mut a = app_with_many_lines(200);
        let t = Instant::now();
        let up = scroll_event(MouseEventKind::ScrollUp, 5, 5);
        for i in 0..3 {
            let actions = a.handle_mouse_at(up, t + Duration::from_millis(i * 20));
            assert!(matches!(actions.as_slice(), [Action::None]), "{actions:?}");
        }
        assert_eq!(a.sessions[0].term.display_offset(), 0, "静默窗口结束前不应应用");
        assert!(!a.poll_wheel(t + Duration::from_millis(40 + 144)), "144ms 未到静默窗口");
        assert_eq!(a.sessions[0].term.display_offset(), 0);
        assert!(a.poll_wheel(t + Duration::from_millis(40 + 145)), "145ms 应应用累计批次");
        assert_eq!(a.sessions[0].term.display_offset(), 9, "3 步 × 默认 3 行 = 9 行");

        // 反向滚轮：立即结束旧手势并开启新手势，旧批次立即应用。
        let t2 = t + Duration::from_millis(500);
        let down = scroll_event(MouseEventKind::ScrollDown, 5, 5);
        let actions = a.handle_mouse_at(down, t2);
        assert!(matches!(actions.as_slice(), [Action::None]));
        assert!(a.handle_mouse_at(up, t2 + Duration::from_millis(10)).len() == 1);
        assert_eq!(a.sessions[0].term.display_offset(), 6, "反向立即应用旧的 1 步向下（-3 行）");
        // 新手势（Up）在静默后应用。
        assert!(a.poll_wheel(t2 + Duration::from_millis(10 + 145)));
        assert_eq!(a.sessions[0].term.display_offset(), 9);
    }

    #[test]
    fn wheel_keyboard_interrupt_and_batch_cap() {
        let mut a = app_with_many_lines(200);
        let t = Instant::now();
        let up = scroll_event(MouseEventKind::ScrollUp, 5, 5);
        a.handle_mouse_at(up, t);
        a.handle_mouse_at(up, t + Duration::from_millis(10));
        assert_eq!(a.sessions[0].term.display_offset(), 0);
        // 任意按键立即结束手势并应用累计 2 步 × 3 行 = 6 行；随后 k 自身向上回滚 1 行。
        a.handle_key(ch('k'));
        assert_eq!(a.sessions[0].term.display_offset(), 7, "按键打断应先应用 6 行，再执行 k 的 1 行");
        // 再向下滚回底部。
        a.sessions[0].term.scroll_to_bottom();
        assert_eq!(a.sessions[0].term.display_offset(), 0);

        // 20 个滚轮事件合并后单批上限 12 步 → 12 × 3 = 36 行。
        for i in 0..20 {
            a.handle_mouse_at(up, t + Duration::from_millis(1000 + i));
        }
        assert!(a.poll_wheel(t + Duration::from_millis(1000 + 20 + 145)));
        assert_eq!(a.sessions[0].term.display_offset(), 36, "单批上限 12 步");
    }

    #[test]
    fn wheel_uses_configured_speed_and_invalid_values_fallback() {
        let mut cfg = AppConfig::default();
        cfg.general.wheel_scroll_lines = 5;
        cfg.general.wheel_gesture_quiet_ms = 0;
        let mut a = App::new(cfg, None);
        let id = a.create_session_record(HostConfig::new("h1", "alpha", "127.0.0.1"));
        let mut data = String::new();
        for i in 0..100 {
            data.push_str(&format!("l{i}\r\n"));
        }
        a.record_by_id_mut(id).unwrap().term.feed(data.as_bytes());
        a.layout.terminal = Rect::new(0, 0, 80, 20);
        let t = Instant::now();
        a.handle_mouse_at(scroll_event(MouseEventKind::ScrollUp, 5, 5), t);
        assert!(a.poll_wheel(t), "quiet=0 应立即输出");
        assert_eq!(a.sessions[0].term.display_offset(), 5, "每步 5 行");

        let mut bad = AppConfig::default();
        bad.general.wheel_scroll_lines = 0;
        bad.general.wheel_gesture_quiet_ms = 2000;
        let a = App::new(bad, None);
        assert_eq!(a.wheel_scroll_lines, 3, "非法值回退默认 3");
        assert_eq!(a.wheel_gesture_quiet_ms, 145, "非法值回退默认 145");
        assert_eq!(a.config.general.wheel_scroll_lines, 3, "内存配置也回退默认");
        assert_eq!(a.config.general.wheel_gesture_quiet_ms, 145);
        let msg = a.status.as_ref().map(|s| s.text.clone()).unwrap_or_default();
        assert!(msg.contains("wheel_scroll_lines") && msg.contains("wheel_gesture_quiet_ms"), "{msg}");
    }

    #[test]
    fn wheel_in_modal_moves_list_selection_and_sidebar_moves_selection() {
        let mut a = app_with_many_lines(5);
        a.modal = Some(Modal::Credentials(CredentialsModal {
            title: "选择".into(),
            items: vec![
                CredentialItem { id: "a".into(), label: "A".into(), source: CredentialSource::Manual },
                CredentialItem { id: "b".into(), label: "B".into(), source: CredentialSource::Manual },
                CredentialItem { id: "c".into(), label: "C".into(), source: CredentialSource::Manual },
            ],
            selected: 0,
            target: CredentialTarget::ShellPrompt { session: 1 },
        }));
        let t = Instant::now();
        let down = scroll_event(MouseEventKind::ScrollDown, 30, 10);
        a.handle_mouse_at(down, t);
        a.handle_mouse_at(down, t + Duration::from_millis(10));
        assert!(a.poll_wheel(t + Duration::from_millis(10 + 145)));
        match a.modal.as_ref() {
            Some(Modal::Credentials(c)) => assert_eq!(c.selected, 2, "滚轮向下移动弹窗列表选中项"),
            other => panic!("{other:?}"),
        }
        a.modal = None;

        // 侧栏滚轮：向下 2 步移动选中主机（与终端区域不重叠）。
        a.layout.terminal = Rect::new(0, 0, 58, 20);
        a.layout.sidebar = Some(Rect::new(60, 2, 20, 15));
        let sb_down = scroll_event(MouseEventKind::ScrollDown, 70, 5);
        let t2 = t + Duration::from_millis(500);
        a.handle_mouse_at(sb_down, t2);
        a.handle_mouse_at(sb_down, t2 + Duration::from_millis(10));
        assert!(a.poll_wheel(t2 + Duration::from_millis(10 + 145)));
        assert_eq!(a.selected_host, 1, "侧栏选中项应随滚轮下移");
    }

    #[test]
    fn bell_poll_status_throttle_and_disabled_consumes_only() {
        let t = Instant::now();
        let mut a = app();
        let id = a.create_session_record(HostConfig::new("h1", "alpha", "127.0.0.1"));
        a.record_by_id_mut(id).unwrap().term.feed(b"hi\x07");
        assert!(a.poll_bell(t), "首次响铃应显示提示");
        let status = a.status.as_ref().expect("status");
        assert_eq!(status.text, "🔔 响铃");
        assert_eq!(status.kind, StatusKind::Info);
        assert!(!a.record_by_id(id).unwrap().term.bell_pending(), "消费后应清除");

        // 1 秒窗内再次响铃：只消费不重复显示，不覆盖其它状态。
        a.set_status("其它消息", StatusKind::Success);
        a.record_by_id_mut(id).unwrap().term.feed(b"\x07");
        assert!(!a.poll_bell(t + Duration::from_millis(500)), "1 秒内节流合并");
        assert_eq!(a.status.as_ref().unwrap().text, "其它消息", "节流期间不应覆盖状态");
        assert!(!a.record_by_id(id).unwrap().term.bell_pending());

        // 超过 1 秒后再次响铃可显示。
        a.record_by_id_mut(id).unwrap().term.feed(b"\x07");
        assert!(a.poll_bell(t + Duration::from_secs(1)));
        assert_eq!(a.status.as_ref().unwrap().text, "🔔 响铃");

        // bell_enabled=false：只消费不显示。
        let mut cfg = AppConfig::default();
        cfg.general.bell_enabled = false;
        let mut b = App::new(cfg, None);
        let bid = b.create_session_record(HostConfig::new("h1", "alpha", "127.0.0.1"));
        b.record_by_id_mut(bid).unwrap().term.feed(b"\x07");
        assert!(!b.poll_bell(t));
        assert!(b.status.is_none(), "禁用响铃提示时不应写入状态栏");
        assert!(!b.record_by_id(bid).unwrap().term.bell_pending(), "仍应消费清除 flag");
    }

    // ---- R11 终端 URL 识别与打开 -----------------------------------------

    fn app_with_urls(content: &[u8]) -> App {
        let mut a = app();
        let id = a.create_session_record(HostConfig::new("h1", "alpha", "127.0.0.1"));
        a.record_by_id_mut(id).unwrap().term.feed(content);
        a.focus = Focus::Terminal;
        a.layout.terminal = Rect::new(0, 2, 80, 20);
        a
    }

    #[test]
    fn open_url_key_opens_single_or_lists_multiple_and_dedupes() {
        // 单个 URL 直接打开。
        let mut a = app_with_urls(b"visit http://one.test/x now\r\n");
        let actions = a.handle_key(ch('o'));
        match actions.as_slice() {
            [Action::OpenUrl { url }] => assert_eq!(url, "http://one.test/x"),
            other => panic!("o 应返回 OpenUrl：{other:?}"),
        }
        assert!(a.modal.is_none());

        // 多个 URL 弹出列表选择；重复 URL 去重。
        let mut a = app_with_urls(b"http://a.test/x http://b.test/y http://a.test/x\r\n");
        let actions = a.handle_key(ch('o'));
        assert!(actions.is_empty());
        match a.modal.as_ref() {
            Some(Modal::UrlChooser(c)) => {
                assert_eq!(c.urls, vec!["http://a.test/x".to_string(), "http://b.test/y".to_string()]);
                assert_eq!(c.selected, 0);
            }
            other => panic!("多个 URL 应打开选择列表：{other:?}"),
        }
        // 方向键 / j 移动选择，Enter 返回选中 URL。
        let actions = a.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert!(actions.is_empty());
        match a.modal.as_ref() {
            Some(Modal::UrlChooser(c)) => assert_eq!(c.selected, 1),
            other => panic!("{other:?}"),
        }
        let actions = a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(
            matches!(actions.as_slice(), [Action::OpenUrl { url }] if url == "http://b.test/y"),
            "{actions:?}"
        );
        assert!(a.modal.is_none());

        // Esc 取消关闭列表。
        a.handle_key(ch('o'));
        assert!(matches!(a.modal, Some(Modal::UrlChooser(_))));
        a.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(a.modal.is_none());

        // 无视口 URL 时状态栏提示。
        let mut a = app_with_urls(b"nothing to see\r\n");
        let actions = a.handle_key(ch('o'));
        assert!(actions.is_empty());
        assert!(a.status.as_ref().is_some_and(|s| s.text.contains("没有 URL")), "{:?}", a.status);

        // o 是全局命令模式键：侧栏 / SFTP 焦点同样打开当前视口 URL。
        for focus in [Focus::Sidebar, Focus::Sftp] {
            let mut a = app_with_urls(b"visit http://one.test/x now\r\n");
            a.focus = focus;
            let actions = a.handle_key(ch('o'));
            assert!(
                matches!(actions.as_slice(), [Action::OpenUrl { url }] if url == "http://one.test/x"),
                "焦点 {focus:?} 下 o 应打开视口 URL：{actions:?}"
            );
        }
    }

    #[test]
    fn ctrl_click_url_opens_without_drag_and_keeps_drag_selection() {
        let mut a = app_with_urls(b"go http://example.com/path end\r\n");
        let area = a.layout.terminal;
        let col = area.x + 3; // "go " 之后 http 起始列
        let row = area.y;
        let down = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: col,
            row,
            modifiers: KeyModifiers::CONTROL,
        };
        let up = MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: col,
            row,
            modifiers: KeyModifiers::CONTROL,
        };
        let actions = a.handle_mouse(down);
        assert!(actions.is_empty(), "按下只记录候选：{actions:?}");
        assert!(a.url_press.is_some());
        let actions = a.handle_mouse(up);
        assert!(
            matches!(actions.as_slice(), [Action::OpenUrl { url }] if url == "http://example.com/path"),
            "Ctrl+左键未拖动应打开 URL：{actions:?}"
        );
        assert!(a.url_press.is_none());

        // 拖动：Ctrl+左键按下后 Drag，再 Up 不打开 URL，保持拖选。
        let actions = a.handle_mouse(down);
        assert!(actions.is_empty());
        let drag = MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: col + 3,
            row,
            modifiers: KeyModifiers::CONTROL,
        };
        a.handle_mouse(drag);
        let actions = a.handle_mouse(up);
        assert!(actions.is_empty(), "有拖动不应触发打开：{actions:?}");
        let selection = a.active_session().and_then(|r| r.term.selection_text()).unwrap_or_default();
        assert!(selection.contains("http"), "拖动后应保留文本选区：{selection:?}");

        // 非 Ctrl 点击不触发打开。
        let mut a2 = app_with_urls(b"go http://example.com/path end\r\n");
        let plain_down = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        };
        let plain_up = MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        };
        a2.handle_mouse(plain_down);
        assert!(a2.url_press.is_none());
        let actions = a2.handle_mouse(plain_up);
        assert!(actions.is_empty());

        // 终端模式不触发 Ctrl+左键打开。
        let mut a3 = app_with_urls(b"go http://example.com/path end\r\n");
        a3.layout.terminal = Rect::new(0, 2, 80, 20);
        a3.mode = Mode::Terminal;
        a3.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: col,
            row,
            modifiers: KeyModifiers::CONTROL,
        });
        assert!(a3.url_press.is_none(), "终端模式不应记录 URL 点击候选");
        let actions = a3.handle_mouse(MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: col,
            row,
            modifiers: KeyModifiers::CONTROL,
        });
        assert!(actions.is_empty());

        // 菜单打开时不触发（点击先被菜单消费，且不记录候选）。
        let mut a4 = app_with_urls(b"go http://example.com/path end\r\n");
        a4.open_bar_menu(MenuKind::View);
        a4.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: col,
            row,
            modifiers: KeyModifiers::CONTROL,
        });
        assert!(a4.url_press.is_none());
        let actions = a4.handle_mouse(MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: col,
            row,
            modifiers: KeyModifiers::CONTROL,
        });
        assert!(actions.is_empty(), "菜单打开时不应打开 URL：{actions:?}");
    }

    struct RecordingClipboard {
        copied: Arc<std::sync::Mutex<Vec<String>>>,
        fail: bool,
    }

    impl ClipboardBackend for RecordingClipboard {
        fn copy(&self, text: &str) -> Result<(), crate::clipboard::ClipboardError> {
            if self.fail {
                return Err(crate::clipboard::ClipboardError::Failed("测试失败".into()));
            }
            self.copied.lock().unwrap().push(text.to_string());
            Ok(())
        }
        fn paste(&self) -> Result<String, crate::clipboard::ClipboardError> {
            Ok(String::new())
        }
    }

    #[test]
    fn url_open_result_success_fallback_clipboard_and_sanitizes_text() {
        let copied = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut a = app();
        a.clipboard = Box::new(RecordingClipboard { copied: copied.clone(), fail: false });
        a.on_url_open_result("http://example.com/a", Ok(()));
        let status = a.status.clone().unwrap();
        assert_eq!(status.kind, StatusKind::Success);
        assert!(
            status.text.contains("已打开") && status.text.contains("http://example.com/a"),
            "{}",
            status.text
        );

        // 失败：复制 URL 到剪贴板并提示原因；控制字符/ANSI 被清理。
        a.on_url_open_result(
            "http://example.com/b\x1b[31m",
            Err("xdotool 退出码 3\x07\n\x1b[0m".to_string()),
        );
        let status = a.status.clone().unwrap();
        assert_eq!(status.kind, StatusKind::Error);
        assert!(status.text.contains("已复制（无法打开："), "{}", status.text);
        assert!(status.text.contains("退出码 3"), "{}", status.text);
        assert!(!status.text.contains('\x1b') && !status.text.contains('\x07'), "{:?}", status.text);
        assert!(!status.text.contains('\n'));
        assert_eq!(copied.lock().unwrap().as_slice(), &["http://example.com/b\x1b[31m".to_string()]);

        // 剪贴板也失败：提示复制失败原因。
        let mut b = app();
        b.clipboard =
            Box::new(RecordingClipboard { copied: Arc::new(std::sync::Mutex::new(Vec::new())), fail: true });
        b.on_url_open_result("http://example.com/c", Err("无法启动 opener".into()));
        let status = b.status.clone().unwrap();
        assert_eq!(status.kind, StatusKind::Error);
        assert!(status.text.contains("无法打开：无法启动 opener"), "{}", status.text);
        assert!(status.text.contains("复制到剪贴板失败"), "{}", status.text);
    }
    // ---- R13：分组/标签/收藏、排序与过滤增强 --------------------------------

    #[test]
    fn r13_parse_tags_trims_drops_empty_and_dedupes() {
        assert_eq!(parse_tags(" web, linux ,, web ,  db "), vec!["web", "linux", "db"]);
        assert!(parse_tags(" , , ").is_empty());
    }

    #[test]
    fn r13_host_draft_roundtrip_and_editor_fields() {
        let mut h = HostConfig::new("id", "name", "host");
        h.username = "u".into();
        h.group = "prod".into();
        h.tags = vec!["web".into(), "linux".into()];
        h.favorite = true;
        let draft = HostDraft::from_host(&h);
        assert_eq!(draft.group, "prod");
        assert_eq!(draft.tags, "web, linux");
        assert!(draft.favorite);
        let back = draft.to_host();
        assert_eq!(back, h);
        assert_eq!(back.tags, vec!["web", "linux"]);

        // 编辑器字段常量与可编辑字段映射。
        assert_eq!(HOST_FIELDS.len(), 15);
        assert_eq!(HOST_FIELDS[HOST_COLOR_FIELD], "颜色");
        assert_eq!(HOST_FIELDS[HOST_GROUP_FIELD], "分组");
        assert_eq!(HOST_FIELDS[HOST_TAGS_FIELD], "标签");
        assert_eq!(HOST_FIELDS[HOST_FAVORITE_FIELD], "收藏");
        let mut m = HostEditorModal::for_existing(&h, None);
        m.field = HOST_GROUP_FIELD;
        assert_eq!(m.field_value(), "prod");
        m.field_value_mut().push_str("-cn");
        assert_eq!(m.draft.group, "prod-cn");
        m.field = HOST_TAGS_FIELD;
        m.field_value_mut().push_str(", db");
        assert_eq!(m.field_value_at(HOST_TAGS_FIELD), "web, linux, db");
        assert_eq!(m.field_value_at(HOST_FAVORITE_FIELD), "是");
        // Enter 切换收藏开关。
        let mut a = app();
        let mut ed = HostEditorModal::for_new_host("root");
        ed.field = HOST_FAVORITE_FIELD;
        ed.editing = false;
        a.modal = Some(Modal::HostEditor(ed));
        a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        match a.modal.as_ref() {
            Some(Modal::HostEditor(h)) => {
                assert!(h.draft.favorite);
                assert_eq!(h.field_value_at(HOST_FAVORITE_FIELD), "是");
            }
            other => panic!("应仍在主机编辑框：{other:?}"),
        }
    }

    fn r13_host(
        id: &str,
        name: &str,
        host: &str,
        group: &str,
        tags: &[&str],
        favorite: bool,
        ts: u64,
    ) -> HostConfig {
        let mut h = HostConfig::new(id, name, host);
        h.username = "root".into();
        h.group = group.into();
        h.tags = tags.iter().map(|s| s.to_string()).collect();
        h.favorite = favorite;
        h.last_connected_at = ts;
        h
    }

    #[test]
    fn r13_sidebar_filter_prefixes_and_old_behavior() {
        let mut cfg = AppConfig::default();
        let mut h1 = r13_host("h1", "alpha", "10.0.0.1", "Prod", &["web", "Linux"], true, 0);
        h1.note = Some("prod db".into());
        let mut h2 = r13_host("h2", "beta two", "10.0.0.2", "staging", &["db"], false, 0);
        h2.note = Some("db prod".into());
        let h3 = r13_host("h3", "gamma", "10.0.0.3", "", &[], false, 0);
        cfg.hosts.extend([h1, h2, h3]);
        let mut a = app_with(cfg);

        let q = |a: &mut App, query: &str| -> Vec<usize> {
            a.sidebar_filter.query = query.to_string();
            a.filtered_host_indices()
        };
        assert_eq!(q(&mut a, ""), vec![0, 1, 2]);
        assert_eq!(q(&mut a, "   "), vec![0, 1, 2], "空白 trim 后匹配全部");
        // 无前缀：保持旧整体子串（含空格按原样匹配单个字段）。
        assert_eq!(q(&mut a, "prod db"), vec![0]);
        assert_eq!(q(&mut a, "db prod"), vec![1]);
        assert_eq!(q(&mut a, "ALPHA"), vec![0]);
        assert_eq!(q(&mut a, "prod"), vec![0, 1], "普通 token 也匹配 group 子串");
        assert_eq!(q(&mut a, "linux"), vec![0], "普通 token 匹配标签子串");
        // 前缀：精确匹配 group / tag / is:fav，大小写不敏感。
        assert_eq!(q(&mut a, "group:prod"), vec![0]);
        assert_eq!(q(&mut a, "GROUP:PROD"), vec![0]);
        assert_eq!(q(&mut a, "group:pro"), Vec::<usize>::new(), "group 精确匹配而非子串");
        assert_eq!(q(&mut a, "tag:linux"), vec![0]);
        assert_eq!(q(&mut a, "TAG:DB"), vec![1]);
        assert_eq!(q(&mut a, "tag:li"), Vec::<usize>::new(), "tag 精确匹配而非子串");
        assert_eq!(q(&mut a, "is:fav"), vec![0]);
        assert_eq!(q(&mut a, "IS:FAV"), vec![0]);
        // 组合 AND。
        assert_eq!(q(&mut a, "group:prod tag:web is:fav alpha"), vec![0]);
        assert_eq!(q(&mut a, "group:prod tag:web alpha 2.2.2"), Vec::<usize>::new());
        assert_eq!(q(&mut a, "group:prod admin"), Vec::<usize>::new());
        // 空值前缀无约束。
        assert_eq!(q(&mut a, "group:"), vec![0, 1, 2]);
        assert_eq!(q(&mut a, "tag: is:"), vec![0, 1, 2]);
        assert_eq!(q(&mut a, "group: is:fav"), vec![0]);
        assert_eq!(q(&mut a, "group: tag:"), vec![0, 1, 2]);
        // 无匹配。
        assert!(q(&mut a, "group:nope").is_empty());
        assert!(q(&mut a, "zzz").is_empty());
        assert!(q(&mut a, "is:other").is_empty());
    }

    #[test]
    fn r13_sidebar_filter_matches_credential_effective_username() {
        use crate::vault::{Credential, Vault};
        let dir = tempfile::tempdir().unwrap();
        let vpath = dir.path().join("vault.bin");
        let mut vault = Vault::create(&vpath, "master").unwrap();
        vault.set("cred-1", Credential::with_password("生产", "creduser", "pw"));
        vault.save().unwrap();
        let vault = Vault::open(&vpath, "master").unwrap();
        let mut host = r13_host("h1", "alpha", "10.0.0.1", "", &[], false, 0);
        host.username = "display-user".into();
        host.credential_refs = vec!["cred-1".into()];
        let mut cfg = AppConfig::default();
        cfg.hosts.push(host);
        let mut a = App::new(cfg, Some(vault));
        a.sidebar_filter.query = "creduser".into();
        assert_eq!(a.filtered_host_indices(), vec![0], "应匹配凭证用户名");
        a.sidebar_filter.query = "display-user".into();
        assert!(a.filtered_host_indices().is_empty(), "凭证用户名优先于 host.username");
    }

    #[test]
    fn r13_visible_hosts_sorting_favorites_and_stability() {
        let mut cfg = AppConfig::default();
        let hosts = vec![
            r13_host("h1", "delta", "1.1.1.1", "", &[], false, 10),
            r13_host("h2", "Bravo", "2.2.2.2", "", &[], true, 5),
            r13_host("h3", "charlie", "3.3.3.3", "", &[], false, 30),
            r13_host("h4", "alpha", "4.4.4.4", "", &[], true, 20),
            r13_host("h5", "echo", "5.5.5.5", "", &[], false, 10),
        ];
        cfg.hosts = hosts.clone();
        let mut a = app_with(cfg);
        // manual：收藏 h2,h4 置顶，其余保持原始顺序。
        assert_eq!(a.filtered_host_indices(), vec![1, 3, 0, 2, 4]);
        assert_eq!(a.visible_hosts, vec![1, 3, 0, 2, 4]);

        // name：收藏组内升序 alpha(h4), Bravo(h2)；非收藏 delta? charlie, delta, echo。
        a.set_host_sort("name").unwrap();
        assert_eq!(a.visible_hosts, vec![3, 1, 2, 0, 4]);
        // recent：收藏按时间降序 h4(20),h2(5)；非收藏 h3(30), h1(10)/h5(10) 保持原顺序。
        a.set_host_sort("recent").unwrap();
        assert_eq!(a.visible_hosts, vec![3, 1, 2, 0, 4]);
        // 稳定：相同 last_connected_at 保持原始顺序。
        assert!(a.visible_hosts.iter().position(|&i| i == 0) < a.visible_hosts.iter().position(|&i| i == 4));
        // recent 按时间降序（h3 ts=30 在非收藏最前）。
        assert_eq!(a.visible_hosts[2], 2);

        // 非法值报错且不改变当前排序。
        assert!(a.set_host_sort("bogus").is_err());
        assert_eq!(a.config.general.host_sort, "recent");
        // set 排序保持选中主机 id。
        a.selected_host = 2;
        a.set_host_sort("name").unwrap();
        assert_eq!(a.hosts[a.selected_host].id, "h3");
    }

    #[test]
    fn r13_invalid_host_sort_in_config_falls_back_to_manual_with_error_status() {
        let mut cfg = AppConfig::default();
        cfg.general.host_sort = "bogus".into();
        cfg.hosts.push(r13_host("h1", "a", "1.1.1.1", "", &[], true, 0));
        cfg.hosts.push(r13_host("h2", "b", "2.2.2.2", "", &[], false, 0));
        let a = app_with(cfg);
        assert_eq!(a.config.general.host_sort, "manual");
        assert_eq!(a.visible_hosts, vec![0, 1], "回退 manual 后收藏置顶");
        let status = a.status.clone().unwrap();
        assert_eq!(status.kind, StatusKind::Error);
        assert!(status.text.contains("host_sort") && status.text.contains("manual"), "{}", status.text);
    }

    #[test]
    fn r13_sorted_view_keyboard_navigation_and_enter_use_original_mapping() {
        let cfg = AppConfig {
            hosts: vec![
                r13_host("h1", "alpha", "1.1.1.1", "", &[], false, 0),
                r13_host("h2", "beta", "2.2.2.2", "", &[], true, 0),
                r13_host("h3", "gamma", "3.3.3.3", "", &[], false, 0),
            ],
            ..Default::default()
        };
        let mut a = app_with(cfg);
        a.focus = Focus::Sidebar;
        a.sidebar_visible = true;
        // 视图顺序：h2(原始 1), h1(0), h3(2)。
        assert_eq!(a.visible_hosts, vec![1, 0, 2]);
        a.selected_host = 1;
        a.handle_key(ch('j'));
        assert_eq!(a.selected_host, 0);
        a.handle_key(ch('j'));
        assert_eq!(a.selected_host, 2);
        a.handle_key(ch('k'));
        assert_eq!(a.selected_host, 0);
        a.handle_key(ch('g'));
        assert_eq!(a.selected_host, 1);
        let actions = a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(
            matches!(actions.as_slice(), [Action::Connect { host_id, .. }] if host_id == "h2"),
            "{actions:?}"
        );
        // 删除当前选中主机后按 host id 保持其余选中（若仍存在）。
        a.selected_host = 0; // h1
        let mut app2 = app_with(AppConfig { hosts: a.hosts.clone(), ..Default::default() });
        app2.selected_host = 2; // h3
        let removed = app2.delete_host("h1").unwrap();
        assert_eq!(removed, 0);
        assert_eq!(app2.hosts[app2.selected_host].id, "h3");
        assert_eq!(app2.visible_hosts, vec![0, 1], "删除后重建视图：h2(0), h3(1)");
    }

    #[test]
    fn r13_delete_host_removes_referencing_forwards_and_saves() {
        use crate::forward::{ForwardsFile, PortForwardRule};
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("config.toml");
        let fwd_path = dir.path().join("forwards.toml");
        let mut cfg = AppConfig::default();
        cfg.hosts.push(r13_host("h1", "alpha", "1.1.1.1", "", &[], false, 0));
        cfg.hosts.push(r13_host("h2", "beta", "2.2.2.2", "", &[], false, 0));
        let mut a = app_with(cfg);
        a.set_config_path(&cfg_path);
        let mut r1 = PortForwardRule {
            id: "f-1".into(),
            name: "one".into(),
            host_id: "h1".into(),
            kind: crate::forward::ForwardKind::Local,
            bind_addr: "127.0.0.1".into(),
            bind_port: 18001,
            target_host: "10.0.0.1".into(),
            target_port: 80,
            auto_start: false,
        };
        let mut r2 = r1.clone();
        r2.id = "f-2".into();
        r2.name = "two".into();
        r2.host_id = "h2".into();
        r1.bind_port = 18002;
        a.set_forwards(ForwardsFile { rules: vec![r1, r2] }, Some(fwd_path.clone()));
        assert_eq!(a.forwards_referencing_host("h1"), 1);
        a.selected_host = 1; // h2
        let removed = a.delete_host("h1").unwrap();
        assert_eq!(removed, 1);
        assert_eq!(a.hosts.len(), 1);
        assert_eq!(a.hosts[0].id, "h2");
        assert_eq!(a.hosts[a.selected_host].id, "h2", "按 host id 保持选中");
        assert_eq!(a.forwards.rules.len(), 1);
        assert_eq!(a.forwards.rules[0].host_id, "h2");
        assert_eq!(AppConfig::load(&cfg_path).unwrap().hosts.len(), 1, "配置应保存");
        assert_eq!(ForwardsFile::load(&fwd_path).unwrap().rules.len(), 1, "forwards 应保存");
        assert_eq!(a.forwards_referencing_host("h1"), 0);

        // 删除当前选中主机：选中项 clamp。
        let removed = a.delete_host("h2").unwrap();
        assert_eq!(removed, 1);
        assert!(a.hosts.is_empty());
        assert_eq!(a.selected_host, 0);
        assert!(a.forwards.rules.is_empty());
        assert!(AppConfig::load(&cfg_path).unwrap().hosts.is_empty());
        assert!(ForwardsFile::load(&fwd_path).unwrap().rules.is_empty());
    }

    #[test]
    fn r13_mark_host_connected_updates_timestamp_and_saves_config_only() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("config.toml");
        let mut cfg = AppConfig::default();
        cfg.hosts.push(r13_host("h1", "alpha", "1.1.1.1", "", &[], false, 0));
        cfg.known_hosts.insert("1.1.1.1:22".into(), "SHA256:known".into());
        let mut a = app_with(cfg);
        a.set_config_path(&cfg_path);
        assert_eq!(a.hosts[0].last_connected_at, 0);
        a.mark_host_connected("h1").unwrap();
        assert!(a.hosts[0].last_connected_at > 0);
        let saved = AppConfig::load(&cfg_path).unwrap();
        assert_eq!(saved.hosts[0].last_connected_at, a.hosts[0].last_connected_at);
        assert_eq!(saved.known_hosts.get("1.1.1.1:22").map(String::as_str), Some("SHA256:known"));
        assert!(!dir.path().join("vault.bin").exists(), "不应写 vault");
        assert!(!dir.path().join("forwards.toml").exists(), "不应写 forwards");
        // recent 排序立即反映新连接时间。
        a.set_host_sort("recent").unwrap();
        assert_eq!(a.hosts[a.selected_host].id, "h1");
    }
    // ---- R8：自定义按键绑定与快捷命令片段 ------------------------------------

    #[test]
    fn r8_app_loads_keybindings_and_help_keybar_show_overrides() {
        let mut cfg = AppConfig::default();
        cfg.keybindings.insert("quit".into(), "z".into());
        cfg.keybindings.insert("scroll_line_down".into(), "m".into());
        let mut a = app_with(cfg);
        assert_eq!(a.key_overrides.len(), 2);
        a.focus = Focus::Terminal;
        let items = keymap::key_bar_items(&a);
        assert!(items.iter().any(|i| i.display == "z" && i.label == "退出"), "{items:?}");
        assert!(items.iter().any(|i| i.display == "m" && i.label == "向下回滚"), "{items:?}");
        assert!(!items.iter().any(|i| i.display == "q" || i.display == "j/↓"), "{items:?}");
        let help = keymap::help_lines(&a, 120).into_iter().map(|l| l.text).collect::<Vec<_>>().join("\n");
        assert!(help.contains("z 退出"), "{help}");
        assert!(help.contains("m 向下回滚"), "{help}");
        // 实际按键：z 退出，q 不再触发退出。
        let actions = a.handle_key(ch('q'));
        assert!(actions.is_empty());
        assert!(!a.quit, "被覆盖的默认键 q 不应再触发退出");
        a.handle_key(ch('z'));
        assert!(a.quit, "覆盖键 z 应触发退出");

        // 默认配置不变：默认 App 的绑定仍为 q / j/↓。
        let d = app();
        assert!(d.key_overrides.is_empty());
        let items = keymap::key_bar_items(&d);
        assert!(items.iter().any(|i| i.display == "q" && i.label == "退出"));
    }

    #[test]
    fn r8_invalid_keybindings_and_conflicts_reported_and_ignored() {
        let mut cfg = AppConfig::default();
        cfg.keybindings.insert("help".into(), "hyper+q".into()); // 非法修饰键
        cfg.keybindings.insert("quit".into(), "z".into()); // 合法
        cfg.keybindings.insert("nope".into(), "x".into()); // 未知 intent
        cfg.keybindings.insert("reconnect".into(), "r".into()); // 与默认 SFTP 重命名冲突? reconnect=r：SFTP r 默认是 rename；冲突
        let a = app_with(cfg);
        let status = a.status.clone().expect("应有状态栏错误");
        assert_eq!(status.kind, StatusKind::Error);
        assert!(status.text.contains("help") && status.text.contains("无效"), "{}", status.text);
        assert!(status.text.contains("nope") && status.text.contains("未知或不可覆盖"), "{}", status.text);
        assert!(status.text.contains("reconnect") && status.text.contains("冲突"), "{}", status.text);
        // 合法条目仍然生效，非法/冲突条目被忽略（保留默认键）。
        assert_eq!(a.key_overrides.len(), 1);
        assert!(a.key_overrides.contains_key(&keymap::IntentId::Quit));
        assert!(!a.key_overrides.contains_key(&keymap::IntentId::Help));
        assert!(!a.key_overrides.contains_key(&keymap::IntentId::Reconnect));
        let items = keymap::key_bar_items(&a);
        assert!(items.iter().any(|i| i.display == "z" && i.label == "退出"), "{items:?}");
        assert!(items.iter().any(|i| i.display == "?" && i.label == "帮助"), "{items:?}");
    }

    #[test]
    fn r8_invalid_snippets_on_load_reported_in_status() {
        let mut cfg = AppConfig::default();
        cfg.snippets.push(Snippet::new("", "x"));
        let a = app_with(cfg);
        let status = a.status.clone().expect("应提示片段校验错误");
        assert_eq!(status.kind, StatusKind::Error);
        assert!(status.text.contains("快捷片段名称不能为空"), "{}", status.text);

        let mut cfg = AppConfig::default();
        cfg.snippets.push(Snippet::new("dup", "a"));
        cfg.snippets.push(Snippet::new("dup", "b"));
        let a = app_with(cfg);
        assert!(a.status.as_ref().unwrap().text.contains("重复"), "{:?}", a.status);
    }

    #[test]
    fn r8_save_config_validates_keybindings_and_snippets() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let mut cfg = AppConfig::default();
        cfg.keybindings.insert("quit".into(), "z".into());
        cfg.keybindings.insert("help".into(), "hyper+q".into());
        let mut a = app_with(cfg);
        a.set_config_path(&path);
        let err = a.save_config(&path).unwrap_err();
        assert!(err.contains("help") && err.contains("无效"), "{err}");
        let status = a.status.clone().unwrap();
        assert_eq!(status.kind, StatusKind::Error);
        assert!(path.exists(), "配置应已写出（仅忽略非法按键条目）");
        assert!(a.key_overrides.contains_key(&keymap::IntentId::Quit), "其余条目生效");
        assert!(!a.key_overrides.contains_key(&keymap::IntentId::Help));

        // 片段非法同样报错。
        a.config.keybindings.clear();
        a.config.snippets.push(Snippet::new("bad", "a\0b"));
        let err = a.save_config(&path).unwrap_err();
        assert!(err.contains("NUL"), "{err}");
        // 清理后保存成功。
        a.config.snippets.clear();
        a.save_config(&path).unwrap();
        assert!(a.status.as_ref().unwrap().text.contains("") || a.status.is_some());
    }

    #[test]
    fn batch_b_reserved_and_esc_keybinding_conflicts_reported_on_startup_and_save() {
        let mut cfg = AppConfig::default();
        cfg.keybindings.insert("focus_left".into(), "esc".into());
        cfg.keybindings.insert("split_vertical".into(), "ctrl+shift+v".into());
        cfg.keybindings.insert("split_horizontal".into(), "super+v".into());
        cfg.keybindings.insert("quit".into(), "z".into());
        let a = app_with(cfg);
        let status = a.status.clone().expect("启动应提示按键冲突");
        assert_eq!(status.kind, StatusKind::Error);
        assert!(status.text.contains("focus_left") && status.text.contains("Esc"), "{}", status.text);
        assert!(
            status.text.contains("split_vertical") && status.text.contains("保留的剪贴板粘贴"),
            "{}",
            status.text
        );
        assert!(
            status.text.contains("split_horizontal") && status.text.contains("保留的剪贴板粘贴"),
            "{}",
            status.text
        );
        assert_eq!(a.key_overrides.len(), 1, "仅合法覆盖生效：{:?}", a.key_overrides);
        assert!(a.key_overrides.contains_key(&keymap::IntentId::Quit));
        assert!(!a.key_overrides.contains_key(&keymap::IntentId::WindowFocusLeft));
        assert!(!a.key_overrides.contains_key(&keymap::IntentId::WindowSplitVertical));
        assert!(!a.key_overrides.contains_key(&keymap::IntentId::WindowSplitHorizontal));

        // 设置保存/配置保存入口同样拒绝保留剪贴板快捷键，合法条目保留。
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let mut cfg = AppConfig::default();
        cfg.keybindings.insert("quit".into(), "z".into());
        cfg.keybindings.insert("help".into(), "ctrl+shift+c".into());
        cfg.keybindings.insert("toggle_sidebar".into(), "super+v".into());
        let mut a = app_with(cfg);
        a.set_config_path(&path);
        let err = a.save_config(&path).unwrap_err();
        assert!(err.contains("help") && err.contains("保留的剪贴板复制"), "{err}");
        assert!(err.contains("toggle_sidebar") && err.contains("保留的剪贴板粘贴"), "{err}");
        let status = a.status.clone().expect("保存应返回状态错误");
        assert_eq!(status.kind, StatusKind::Error);
        assert!(a.key_overrides.contains_key(&keymap::IntentId::Quit));
        assert!(!a.key_overrides.contains_key(&keymap::IntentId::Help));
        assert!(!a.key_overrides.contains_key(&keymap::IntentId::ToggleSidebar));
        assert!(path.exists(), "配置仍应写出（仅忽略冲突条目）");
    }

    #[test]
    fn batch_b_altgr_printable_text_and_ctrl_alt_window_layer_tradeoff() {
        use alacritty_terminal::term::TermMode;

        let overrides = keymap::KeyOverrides::new();
        // Ctrl+Alt+@ 不是已注册窗口键，终端模式即使 window_mod_in_terminal=true 也不会被窗口层截获，
        // 且 encode_key 按 AltGr 文本直接发送 '@'。
        let altgr_at = KeyEvent::new(KeyCode::Char('@'), KeyModifiers::CONTROL | KeyModifiers::ALT);
        assert_eq!(keymap::window_intent_for_key(&altgr_at, keymap::WindowMod::CtrlAlt, &overrides), None);
        assert_eq!(encode_key(&altgr_at, &TermMode::default()), Some(b"@".to_vec()));

        // 已知架构冲突：Ctrl+Alt+h 已是窗口键（window_mod_in_terminal=true 时被拦截）；
        // 在直通路径（window_mod_in_terminal=false）中 encode_key 仍按 AltGr 字符发送 'h'。
        let altgr_h = KeyEvent::new(KeyCode::Char('h'), KeyModifiers::CONTROL | KeyModifiers::ALT);
        assert_eq!(
            keymap::window_intent_for_key(&altgr_h, keymap::WindowMod::CtrlAlt, &overrides),
            Some(Intent::WindowFocusLeft)
        );
        assert_eq!(encode_key(&altgr_h, &TermMode::default()), Some(b"h".to_vec()));

        // Ctrl+Alt+{ / } 带 Shift 的 AltGr 组合直接发送 UTF-8 字符，不叠加 ESC 前缀。
        let altgr_brace = KeyEvent::new(
            KeyCode::Char('{'),
            KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT,
        );
        assert_eq!(encode_key(&altgr_brace, &TermMode::default()), Some(b"{".to_vec()));
    }

    #[test]
    fn r8_snippet_crud_validation_and_persistence() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("config.toml");
        let mut a = app();
        a.set_config_path(&cfg_path);
        a.open_snippet_list();
        assert!(matches!(a.modal, Some(Modal::Snippets(_))));
        a.open_snippet_editor(None);
        let mut editor = match a.modal.take() {
            Some(Modal::SnippetEditor(e)) => e,
            other => panic!("应打开片段编辑框：{other:?}"),
        };
        editor.name = "uptime".into();
        editor.payload = "uptime -p".into();
        assert!(editor.send_newline);
        assert!(editor.editing);
        // 校验空名称。
        let mut bad = editor.clone();
        bad.name = "  ".into();
        let err = a.save_snippet(bad, &cfg_path).unwrap_err();
        assert!(err.contains("名称不能为空"), "{err}");
        match a.modal.as_ref() {
            Some(Modal::SnippetEditor(ed)) => assert!(ed.error.as_deref().unwrap().contains("名称不能为空")),
            other => panic!("校验失败应保留编辑框：{other:?}"),
        }
        assert!(a.config.snippets.is_empty());
        // 从编辑框保存。
        a.save_snippet(editor, &cfg_path).unwrap();
        assert_eq!(a.config.snippets.len(), 1);
        assert_eq!(a.config.snippets[0].name, "uptime");
        assert_eq!(a.config.snippets[0].payload, "uptime -p");
        assert!(matches!(a.modal, Some(Modal::Snippets(_))));
        let saved = AppConfig::load(&cfg_path).unwrap();
        assert_eq!(saved.snippets.len(), 1);
        assert_eq!(saved.snippets[0].payload, "uptime -p");
        assert!(saved.snippets[0].send_newline);

        // 重名拒绝。
        a.open_snippet_editor(None);
        let mut dup = match a.modal.take() {
            Some(Modal::SnippetEditor(e)) => e,
            _ => panic!("missing editor"),
        };
        dup.name = "uptime".into();
        dup.payload = "x".into();
        let err = a.save_snippet(dup.clone(), &cfg_path).unwrap_err();
        assert!(err.contains("重复"), "{err}");
        // NUL 拒绝。
        dup.name = "other".into();
        dup.payload = "a\0b".into();
        let err = a.save_snippet(dup, &cfg_path).unwrap_err();
        assert!(err.contains("NUL"), "{err}");

        // 编辑已有片段（改内容 + 关闭回车）；编辑自身允许保持同名。
        a.open_snippet_editor(Some(0));
        let mut ed = match a.modal.take() {
            Some(Modal::SnippetEditor(e)) => e,
            _ => panic!("missing editor"),
        };
        assert_eq!(ed.name, "uptime");
        assert_eq!(ed.payload, "uptime -p");
        ed.payload = "uptime".into();
        ed.send_newline = false;
        a.save_snippet(ed.clone(), &cfg_path).unwrap();
        assert_eq!(a.config.snippets.len(), 1);
        assert_eq!(a.config.snippets[0].payload, "uptime");
        assert!(!a.config.snippets[0].send_newline);
        let saved = AppConfig::load(&cfg_path).unwrap();
        assert!(!saved.snippets[0].send_newline);

        // 删除并持久化。
        a.delete_snippet(0, &cfg_path).unwrap();
        assert!(a.config.snippets.is_empty());
        assert!(AppConfig::load(&cfg_path).unwrap().snippets.is_empty());
        assert!(matches!(a.modal, Some(Modal::Snippets(_))));
    }

    #[test]
    fn r8_snippet_send_without_session_and_keyboard_open() {
        let mut cfg = AppConfig::default();
        cfg.snippets.push(Snippet::new("ls", "ls -la"));
        let mut a = app_with(cfg);
        let acts = a.send_snippet_index(0);
        assert!(acts.is_empty());
        let status = a.status.clone().unwrap();
        assert!(status.text.contains("请先连接到一个主机"), "{}", status.text);

        // 命令模式 S 打开片段列表；终端模式 S 不打开本地列表。
        a.status = None;
        a.focus = Focus::Terminal;
        let acts = a.handle_key(ch('S'));
        assert!(acts.is_empty());
        assert!(matches!(a.modal, Some(Modal::Snippets(_))), "S 应打开快捷片段列表");
        a.modal = None;
        a.mode = Mode::Terminal;
        let acts = a.handle_key(ch('S'));
        assert!(acts.is_empty());
        assert!(a.modal.is_none(), "终端模式 S 不应打开本地片段列表");
    }

    #[test]
    fn r8_snippet_list_keyboard_flows() {
        let mut cfg = AppConfig::default();
        cfg.snippets.push(Snippet::new("ls", "ls"));
        cfg.snippets.push(Snippet::new("pwd", "pwd"));
        let mut a = app_with(cfg);
        a.open_snippet_list();
        a.handle_key(ch('j'));
        match a.modal.as_ref() {
            Some(Modal::Snippets(m)) => assert_eq!(m.selected, 1),
            other => panic!("{other:?}"),
        }
        a.handle_key(ch('k'));
        a.handle_key(ch('a'));
        match a.modal.as_ref() {
            Some(Modal::SnippetEditor(e)) => {
                assert!(e.index.is_none());
                assert!(e.editing, "新建片段应直接进入名称编辑");
            }
            other => panic!("a 应打开新建编辑框：{other:?}"),
        }
        // 输入名称 → Enter 结束编辑 → ↓ 到内容字段 → Enter 编辑 → 输入内容。
        a.handle_key(ch('h'));
        a.handle_key(ch('i'));
        a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        a.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        a.handle_key(ch('x'));
        a.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        a.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)); // 关闭回车
        match a.modal.as_ref() {
            Some(Modal::SnippetEditor(e)) => {
                assert_eq!(e.name, "hi");
                assert_eq!(e.payload, "x");
                assert!(!e.send_newline);
            }
            other => panic!("{other:?}"),
        }
        let actions = a.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert!(
            matches!(actions.as_slice(), [Action::SaveSnippet { editor }] if editor.name == "hi" && editor.payload == "x" && !editor.send_newline),
            "{actions:?}"
        );
        // 列表 d 产生删除动作；e 打开编辑框。
        a.modal = Some(Modal::Snippets(SnippetsModal { selected: 1, error: None }));
        let actions = a.handle_key(ch('d'));
        assert!(matches!(actions.as_slice(), [Action::DeleteSnippet { index: 1 }]), "{actions:?}");
        a.modal = Some(Modal::Snippets(SnippetsModal { selected: 1, error: None }));
        a.handle_key(ch('e'));
        match a.modal.as_ref() {
            Some(Modal::SnippetEditor(e)) => {
                assert_eq!(e.index, Some(1));
                assert_eq!(e.name, "pwd");
            }
            other => panic!("{other:?}"),
        }
    }
    // ---- R7：主机密钥变更确认 ------------------------------------------------

    fn r7_mismatch(
        role: Role,
        host: &str,
        port: u16,
        expected: &str,
        actual: &str,
        name: Option<&str>,
    ) -> SshFailure {
        SshFailure::HostKeyMismatch {
            role,
            host: host.into(),
            port,
            expected: expected.into(),
            actual: actual.into(),
            name: name.map(str::to_string),
        }
    }

    #[test]
    fn r7_host_key_mismatch_modal_shows_role_label_and_fingerprints() {
        // 目标主机。
        let mut cfg = AppConfig::default();
        let mut host = HostConfig::new("h1", "prod-web", "10.0.0.1");
        host.username = "root".into();
        cfg.hosts.push(host.clone());
        cfg.known_hosts.insert("10.0.0.1:22".into(), "SHA256:old".into());
        let mut a = app_with(cfg);
        let id = a.create_session_record(host);
        a.on_ssh_disconnected(
            id,
            1,
            r7_mismatch(Role::Target, "10.0.0.1", 22, "SHA256:old", "SHA256:new", None),
        );
        assert_eq!(a.record_by_id(id).unwrap().state, SessionState::Failed);
        match a.modal.as_ref() {
            Some(Modal::HostKeyConfirm(m)) => {
                assert_eq!(m.session_id, id);
                assert_eq!(m.attempt, 1);
                assert_eq!(m.role, Role::Target);
                assert_eq!(m.label, "prod-web");
                assert_eq!((m.host.as_str(), m.port), ("10.0.0.1", 22));
                assert_eq!(m.expected, "SHA256:old");
                assert_eq!(m.actual, "SHA256:new");
            }
            other => panic!("应弹出主机密钥确认框：{other:?}"),
        }
        assert!(a.status.as_ref().unwrap().text.contains("主机密钥不一致"));

        // 跳板机：显示跳板机名称与地址。
        let mut cfg = AppConfig::default();
        let target = HostConfig::new("t", "target", "10.0.0.2");
        let mut jump = HostConfig::new("j", "bastion", "10.0.0.9");
        jump.port = 2222;
        jump.username = "ops".into();
        cfg.hosts.push(target.clone());
        cfg.hosts.push(jump.clone());
        cfg.known_hosts.insert("10.0.0.9:2222".into(), "SHA256:jold".into());
        let mut b = app_with(cfg);
        let id = b.create_session_record(target);
        b.record_by_id_mut(id).unwrap().jump_host = Some(jump);
        b.on_ssh_disconnected(
            id,
            1,
            r7_mismatch(Role::Jump, "10.0.0.9", 2222, "SHA256:jold", "SHA256:jnew", Some("bastion")),
        );
        match b.modal.as_ref() {
            Some(Modal::HostKeyConfirm(m)) => {
                assert_eq!(m.role, Role::Jump);
                assert_eq!(m.label, "bastion");
                assert_eq!((m.host.as_str(), m.port), ("10.0.0.9", 2222));
                assert_eq!(m.expected, "SHA256:jold");
                assert_eq!(m.actual, "SHA256:jnew");
            }
            other => panic!("跳板 mismatch 应弹确认框：{other:?}"),
        }
    }

    #[test]
    fn r7_host_key_trust_updates_saves_reconnects_once_and_second_mismatch_fails_without_modal() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("config.toml");
        let mut cfg = AppConfig::default();
        let host = HostConfig::new("h1", "prod", "10.0.0.1");
        cfg.hosts.push(host.clone());
        cfg.known_hosts.insert("10.0.0.1:22".into(), "SHA256:old".into());
        let mut a = app_with(cfg);
        a.set_config_path(&cfg_path);
        let id = a.create_session_record(host);
        a.record_by_id_mut(id).unwrap().term.feed(b"old-output\r\n");
        a.on_ssh_disconnected(
            id,
            1,
            r7_mismatch(Role::Target, "10.0.0.1", 22, "SHA256:old", "SHA256:new", None),
        );
        assert!(matches!(a.modal, Some(Modal::HostKeyConfirm(_))));
        // Enter/y 信任：更新 known_hosts、保存配置、切到新 attempt Pending 并返回重连动作。
        let actions = a.handle_key(ch('y'));
        assert!(
            matches!(actions.as_slice(), [Action::ReconnectTrusted { session }] if *session == id),
            "{actions:?}"
        );
        assert!(a.modal.is_none());
        assert_eq!(a.config.known_hosts.get("10.0.0.1:22").map(String::as_str), Some("SHA256:new"));
        let saved = AppConfig::load(&cfg_path).unwrap();
        assert_eq!(saved.known_hosts.get("10.0.0.1:22").map(String::as_str), Some("SHA256:new"));
        {
            let rec = a.record_by_id(id).unwrap();
            assert_eq!(rec.state, SessionState::Pending);
            assert_eq!(rec.attempt, 2, "信任更新后应以新 attempt 重连一次");
            assert!(rec.host_key_trust_reconnected);
            assert!(rec.term.is_empty());
            assert!(rec.last_error.is_none());
        }
        // 同一 SessionId 第二次 mismatch：不再弹确认框，直接 Failed。
        a.on_ssh_disconnected(
            id,
            2,
            r7_mismatch(Role::Target, "10.0.0.1", 22, "SHA256:new", "SHA256:evil", None),
        );
        assert!(a.modal.is_none(), "第二次 mismatch 不应再弹确认框");
        let rec = a.record_by_id(id).unwrap();
        assert_eq!(rec.state, SessionState::Failed);
        assert!(matches!(rec.last_error, Some(SshFailure::HostKeyMismatch { .. })));
        assert_eq!(a.config.known_hosts.get("10.0.0.1:22").map(String::as_str), Some("SHA256:new"));
        let status = a.status.clone().unwrap();
        assert_eq!(status.kind, StatusKind::Error);
        assert!(status.text.contains("主机密钥再次不一致"), "{}", status.text);
        assert!(status.text.contains("不再重复确认"), "{}", status.text);
    }

    #[test]
    fn r7_host_key_trust_checks_current_known_hosts_is_still_expected() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("config.toml");
        let mut cfg = AppConfig::default();
        let host = HostConfig::new("h1", "prod", "10.0.0.1");
        cfg.hosts.push(host.clone());
        cfg.known_hosts.insert("10.0.0.1:22".into(), "SHA256:old".into());
        let mut a = app_with(cfg);
        a.set_config_path(&cfg_path);
        let id = a.create_session_record(host);
        a.on_ssh_disconnected(
            id,
            1,
            r7_mismatch(Role::Target, "10.0.0.1", 22, "SHA256:old", "SHA256:new", None),
        );
        // known_hosts 期间被并发修改：不再是 expected → 过期错误，不修改任何内容。
        a.config.known_hosts.insert("10.0.0.1:22".into(), "SHA256:concurrent".into());
        let actions = a.handle_key(ch('y'));
        assert!(actions.is_empty(), "过期时不应发起重连：{actions:?}");
        assert_eq!(a.config.known_hosts.get("10.0.0.1:22").map(String::as_str), Some("SHA256:concurrent"));
        assert_eq!(a.record_by_id(id).unwrap().state, SessionState::Failed);
        assert_eq!(a.record_by_id(id).unwrap().attempt, 1);
        match a.modal.as_ref() {
            Some(Modal::HostKeyConfirm(m)) => {
                let err = m.error.as_deref().expect("应显示过期错误");
                assert!(err.contains("过期") || err.contains("变化"), "{err}");
            }
            other => panic!("应保留确认框并显示错误：{other:?}"),
        }
        assert!(!cfg_path.exists(), "过期时不应写配置");
    }

    #[test]
    fn r7_host_key_mismatch_cancel_marks_failed() {
        let mut cfg = AppConfig::default();
        let host = HostConfig::new("h1", "prod", "10.0.0.1");
        cfg.hosts.push(host.clone());
        cfg.known_hosts.insert("10.0.0.1:22".into(), "SHA256:old".into());
        let mut a = app_with(cfg);
        let id = a.create_session_record(host);
        a.on_ssh_disconnected(
            id,
            1,
            r7_mismatch(Role::Target, "10.0.0.1", 22, "SHA256:old", "SHA256:new", None),
        );
        let actions = a.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(actions.is_empty());
        assert!(a.modal.is_none());
        let rec = a.record_by_id(id).unwrap();
        assert_eq!(rec.state, SessionState::Failed);
        assert!(matches!(rec.last_error, Some(SshFailure::HostKeyMismatch { .. })));
        assert!(!rec.host_key_trust_reconnected);
        assert_eq!(a.config.known_hosts.get("10.0.0.1:22").map(String::as_str), Some("SHA256:old"));
        assert!(a.status.as_ref().unwrap().text.contains("取消信任"));
    }

    // ---- R7：修改主密码 --------------------------------------------------------

    #[test]
    fn r7_change_master_password_requires_vault_and_validates_inputs() {
        let mut a = app();
        a.open_change_master_password();
        assert!(a.modal.is_none(), "未启用 vault 时不应打开模态框");
        assert!(a.status.as_ref().unwrap().text.contains("未启用凭据库"), "{:?}", a.status);

        let dir = tempfile::tempdir().unwrap();
        let vpath = dir.path().join("vault.bin");
        let mut v = Vault::create(&vpath, "old-pw").unwrap();
        v.set("cred-1", Credential::with_password("n", "u", "secret"));
        v.save().unwrap();
        let vault = Vault::open(&vpath, "old-pw").unwrap();
        let mut b = App::new(AppConfig::default(), Some(vault));
        b.open_change_master_password();
        assert!(matches!(b.modal, Some(Modal::ChangeMasterPassword(_))));
        // 字段掩码显示，不泄露明文。
        if let Some(Modal::ChangeMasterPassword(m)) = b.modal.as_mut() {
            m.old = "old-pw".into();
            m.new = "new-pw".into();
            assert!(!m.field_value_at(0).contains("old-pw"));
            assert!(m.field_value_at(0).chars().all(|c| c == '*'));
            assert_eq!(m.field_value_at(2), "（空）");
            m.confirm = "different".into();
        }
        let err = b.submit_change_master_password("old-pw".into(), "new-pw".into(), "different".into());
        assert_eq!(err.unwrap_err(), "两次输入的新主密码不一致");
        let err = b.submit_change_master_password("old-pw".into(), "".into(), "".into());
        assert!(err.unwrap_err().contains("不能为空"));
        let err = b.submit_change_master_password("wrong".into(), "new-pw".into(), "new-pw".into());
        assert!(err.unwrap_err().contains("旧主密码错误"));
        // 失败后旧密码仍可打开。
        assert!(Vault::open(&vpath, "old-pw").is_ok());

        // 成功后旧密码失效、新密码可解、内存 vault key 已更新。
        b.submit_change_master_password("old-pw".into(), "new-pw".into(), "new-pw".into()).unwrap();
        assert!(b.modal.is_none());
        assert!(b.status.as_ref().unwrap().text.contains("主密码已修改"));
        assert!(Vault::open(&vpath, "old-pw").is_err());
        let reopened = Vault::open(&vpath, "new-pw").unwrap();
        assert_eq!(reopened.password("cred-1"), Some("secret"));
        // 内存 vault 保存后仍用新 key 可解。
        b.vault.as_mut().unwrap().set("cred-2", Credential::with_password("n2", "u2", "p2"));
        b.vault.as_mut().unwrap().save().unwrap();
        let reopened = Vault::open(&vpath, "new-pw").unwrap();
        assert_eq!(reopened.password("cred-2"), Some("p2"));
    }

    #[test]
    fn r7_change_master_password_modal_keyboard_flow() {
        let dir = tempfile::tempdir().unwrap();
        let vpath = dir.path().join("vault.bin");
        let vault = Vault::create(&vpath, "old").unwrap();
        let mut a = App::new(AppConfig::default(), Some(vault));
        a.open_change_master_password();
        // 输入旧密码 → Enter 到新密码 → 输入 → Enter 到确认 → 输入 → Enter 提交。
        for c in "old".chars() {
            a.handle_key(ch(c));
        }
        a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        for c in "newpw".chars() {
            a.handle_key(ch(c));
        }
        a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        for c in "newpw".chars() {
            a.handle_key(ch(c));
        }
        let actions = a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(actions.is_empty());
        assert!(a.modal.is_none());
        assert!(Vault::open(&vpath, "newpw").is_ok());
        assert!(Vault::open(&vpath, "old").is_err());
        let bak = Vault::backup_path(&vpath);
        assert!(Vault::open(&bak, "old").is_ok());
    }

    #[test]
    fn r7_host_menu_has_change_master_password_entry() {
        assert!(crate::menu::menu_item_index(
            crate::menu::MenuKind::Host,
            crate::menu::MenuCommand::ChangeMasterPassword
        )
        .is_some());
    }

    // ---- R7：空闲自动锁定 ------------------------------------------------------

    struct FakeClock(std::sync::Arc<std::sync::Mutex<Instant>>);

    impl Clock for FakeClock {
        fn now(&self) -> Instant {
            *self.0.lock().unwrap()
        }
    }

    fn fake_clock() -> (std::sync::Arc<std::sync::Mutex<Instant>>, Box<dyn Clock>) {
        let base = std::sync::Arc::new(std::sync::Mutex::new(Instant::now()));
        (base.clone(), Box::new(FakeClock(base)))
    }

    fn advance_clock(clock: &std::sync::Arc<std::sync::Mutex<Instant>>, secs: u64) {
        let mut g = clock.lock().unwrap();
        *g += Duration::from_secs(secs);
    }

    fn r7_app_with_vault(
        auto_lock_secs: u64,
    ) -> (App, tempfile::TempDir, PathBuf, std::sync::Arc<std::sync::Mutex<Instant>>) {
        let dir = tempfile::tempdir().unwrap();
        let vpath = dir.path().join("vault.bin");
        let mut vault = Vault::create(&vpath, "master-pw").unwrap();
        vault.set("cred-1", Credential::with_password("生产", "root", "secret-pw"));
        vault.save().unwrap();
        let vault = Vault::open(&vpath, "master-pw").unwrap();
        let mut cfg = AppConfig::default();
        cfg.general.vault_auto_lock_secs = auto_lock_secs;
        cfg.hosts.push(HostConfig::new("h1", "alpha", "10.0.0.1"));
        let mut a = App::new(cfg, Some(vault));
        let (clock, boxed) = fake_clock();
        a.set_clock(boxed);
        (a, dir, vpath, clock)
    }

    #[test]
    fn r7_auto_lock_fires_on_timeout_clears_vault_and_session_creds() {
        let (mut a, _dir, _vpath, clock) = r7_app_with_vault(10);
        let id = a.create_session_record(HostConfig::new("h1", "alpha", "10.0.0.1"));
        {
            let rec = a.record_by_id_mut(id).unwrap();
            rec.state = SessionState::Authenticating;
            rec.creds.password = Some(Zeroizing::new("pw".into()));
            rec.creds.key_passphrase = Some(Zeroizing::new("kp".into()));
            rec.creds.jump_password = Some(Zeroizing::new("jpw".into()));
            rec.creds.proxy_password = Some(Zeroizing::new("ppw".into()));
        }
        assert!(a.vault.is_some());
        advance_clock(&clock, 9);
        assert!(!a.check_auto_lock(), "未到 10 秒不应锁定");
        assert!(!a.is_vault_locked());
        advance_clock(&clock, 1);
        assert!(a.check_auto_lock(), "满 10 秒应锁定");
        assert!(a.is_vault_locked());
        assert!(a.vault.is_none(), "锁定后内存 vault 解密条目应清空");
        assert!(a.locked_vault_path.as_ref().is_some_and(|p| p.ends_with("vault.bin")));
        assert!(a.credential_rows().is_empty());
        assert!(a.host_credential(&a.hosts[0]).is_none());
        match a.modal.as_ref() {
            Some(Modal::Locked(m)) => {
                assert!(m.input.is_empty() && m.error.is_none());
            }
            other => panic!("应显示锁定模态框：{other:?}"),
        }
        let rec = a.record_by_id(id).unwrap();
        assert!(rec.creds.password.is_none());
        assert!(rec.creds.key_passphrase.is_none());
        assert!(rec.creds.jump_password.is_none());
        assert!(rec.creds.proxy_password.is_none());
        assert!(rec.creds_cleared_by_lock, "应标记重连需重新提示凭据");
        assert_eq!(rec.state, SessionState::Authenticating, "活会话状态不应被断开");
        assert!(a.status.as_ref().unwrap().text.contains("自动锁定"));
        // 已锁定后再次检查不重复触发。
        assert!(!a.check_auto_lock());
    }

    #[test]
    fn r7_auto_lock_input_resets_timer_and_unlock_restores() {
        let (mut a, _dir, _vpath, clock) = r7_app_with_vault(10);
        // 键输入刷新计时。
        advance_clock(&clock, 6);
        let _ = a.handle_key(ch('?'));
        if a.modal.is_some() {
            a.modal = None;
        }
        advance_clock(&clock, 9);
        assert!(!a.check_auto_lock(), "输入后 9 秒不应锁定（即使距初始已 15 秒）");
        // 鼠标输入刷新计时。
        advance_clock(&clock, 6);
        let mv = MouseEvent { kind: MouseEventKind::Moved, column: 1, row: 1, modifiers: KeyModifiers::NONE };
        a.handle_mouse_at(mv, Instant::now());
        advance_clock(&clock, 9);
        assert!(!a.check_auto_lock(), "鼠标输入后 9 秒不应锁定");
        // 文本输入（Paste）刷新计时。
        advance_clock(&clock, 6);
        let _ = a.handle_event(Event::Paste("x".into()));
        advance_clock(&clock, 9);
        assert!(!a.check_auto_lock(), "文本输入后 9 秒不应锁定");
        // 到时锁定。
        advance_clock(&clock, 1);
        assert!(a.check_auto_lock());
        assert!(a.is_vault_locked());
        assert!(matches!(a.modal, Some(Modal::Locked(_))));
        // 锁定模态框要求主密码解锁：错误密码保留模态框并提示。
        for c in "wrong".chars() {
            a.handle_key(ch(c));
        }
        let actions = a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(actions.is_empty());
        match a.modal.as_ref() {
            Some(Modal::Locked(m)) => {
                assert!(m.error.as_deref().unwrap_or("").contains("主密码错误"), "{:?}", m.error);
                assert!(m.input.is_empty(), "错误后应清空输入");
            }
            other => panic!("{other:?}"),
        }
        assert!(a.is_vault_locked());
        // Esc 不能跳过锁定。
        a.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(a.is_vault_locked() && matches!(a.modal, Some(Modal::Locked(_))));
        // 正确主密码解锁。
        for c in "master-pw".chars() {
            a.handle_key(ch(c));
        }
        a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(!a.is_vault_locked());
        assert!(a.vault.is_some());
        assert!(a.modal.is_none());
        assert!(a.status.as_ref().unwrap().text.contains("已解锁"));
        assert_eq!(a.vault.as_ref().unwrap().password("cred-1"), Some("secret-pw"));
        // 解锁后计时重新开始。
        advance_clock(&clock, 9);
        assert!(!a.check_auto_lock());
        advance_clock(&clock, 1);
        assert!(a.check_auto_lock());
    }

    #[test]
    fn r7_auto_lock_closes_credential_modal_and_queues_requests_for_unlock() {
        let (mut a, _dir, _vpath, clock) = r7_app_with_vault(5);
        let id = a.create_session_record(HostConfig::new("h1", "alpha", "10.0.0.1"));
        let (tx1, _rx1) = tokio::sync::oneshot::channel();
        let req1 = CredentialRequest {
            request_id: 101,
            session_id: id,
            attempt: 1,
            role: Role::Target,
            host_label: "alpha".into(),
            kind: CredentialKind::Password,
            username_hint: None,
            reply: tx1,
        };
        a.enqueue_credential_request(req1);
        assert!(matches!(a.modal, Some(Modal::Credentials(_))), "应弹出凭据选择框");
        // 自动锁定：凭据框关闭，其协议请求重新入队。
        advance_clock(&clock, 5);
        assert!(a.check_auto_lock());
        assert!(matches!(a.modal, Some(Modal::Locked(_))));
        assert_eq!(a.credential_queue.len(), 1, "被关闭的凭据请求应重新排队");
        // 锁定期间到达的新请求留在队列，不显示。
        let (tx2, _rx2) = tokio::sync::oneshot::channel();
        let req2 = CredentialRequest {
            request_id: 102,
            session_id: id,
            attempt: 1,
            role: Role::Target,
            host_label: "alpha".into(),
            kind: CredentialKind::Password,
            username_hint: None,
            reply: tx2,
        };
        a.enqueue_credential_request(req2);
        assert!(matches!(a.modal, Some(Modal::Locked(_))));
        assert_eq!(a.credential_queue.len(), 2, "新请求应留在队列等待解锁");
        a.show_next_credential_request();
        assert!(matches!(a.modal, Some(Modal::Locked(_))), "锁定期间不弹凭据请求");
        // 解锁后依次显示队列请求。
        a.submit_vault_unlock("master-pw").unwrap();
        match a.modal.as_ref() {
            Some(Modal::Credentials(c)) => match &c.target {
                CredentialTarget::ProtocolAuth { request } => assert_eq!(request.request_id, 101),
                other => panic!("{other:?}"),
            },
            other => panic!("解锁后应显示第一个排队请求：{other:?}"),
        }
        assert_eq!(a.credential_queue.len(), 1);
        // 取消第一个请求后，下一个请求在下次显示时出现。
        let actions = a.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(matches!(actions.as_slice(), [Action::CancelCredential { .. }]), "{actions:?}");
        a.show_next_credential_request();
        match a.modal.as_ref() {
            Some(Modal::Credentials(c)) => match &c.target {
                CredentialTarget::ProtocolAuth { request } => assert_eq!(request.request_id, 102),
                other => panic!("{other:?}"),
            },
            other => panic!("应显示第二个排队请求：{other:?}"),
        }
    }

    #[test]
    fn r7_auto_lock_requeues_proxy_auth_and_manual_password_modals() {
        let (mut a, _dir, _vpath, clock) = r7_app_with_vault(5);
        let id = a.create_session_record(HostConfig::new("h1", "alpha", "10.0.0.1"));
        // ProxyAuth 模态框。
        let (tx, _rx) = tokio::sync::oneshot::channel();
        let req = CredentialRequest {
            request_id: 201,
            session_id: id,
            attempt: 1,
            role: Role::Proxy,
            host_label: "proxy".into(),
            kind: CredentialKind::ProxyPassword,
            username_hint: Some("u".into()),
            reply: tx,
        };
        a.open_proxy_auth_modal(req);
        assert!(matches!(a.modal, Some(Modal::ProxyAuth(_))));
        advance_clock(&clock, 5);
        assert!(a.check_auto_lock());
        assert!(matches!(a.modal, Some(Modal::Locked(_))));
        assert_eq!(a.credential_queue.len(), 1);
        a.submit_vault_unlock("master-pw").unwrap();
        match a.modal.as_ref() {
            Some(Modal::ProxyAuth(p)) => assert_eq!(p.request.request_id, 201),
            other => panic!("解除锁定后应重新显示代理认证框：{other:?}"),
        }

        // 手动密码 TextInput 模态框。
        let (mut b, _dir2, _vpath2, clock2) = r7_app_with_vault(5);
        let id2 = b.create_session_record(HostConfig::new("h1", "alpha", "10.0.0.1"));
        let (tx2, _rx2) = tokio::sync::oneshot::channel();
        let req2 = CredentialRequest {
            request_id: 202,
            session_id: id2,
            attempt: 1,
            role: Role::Target,
            host_label: "alpha".into(),
            kind: CredentialKind::Password,
            username_hint: None,
            reply: tx2,
        };
        let target = CredentialTarget::ProtocolAuth { request: req2 };
        b.modal = Some(Modal::TextInput(TextInputModal {
            title: "手动输入密码".into(),
            hint: "".into(),
            input: "typed-secret".into(),
            cursor: "typed-secret".chars().count(),
            target: TextTarget::ManualPassword { target: Box::new(target) },
            error: None,
        }));
        b.lock_vault(clock2.lock().unwrap().to_owned());
        assert!(matches!(b.modal, Some(Modal::Locked(_))));
        assert_eq!(b.credential_queue.len(), 1);
        b.submit_vault_unlock("master-pw").unwrap();
        match b.modal.as_ref() {
            Some(Modal::Credentials(c)) => match &c.target {
                CredentialTarget::ProtocolAuth { request } => assert_eq!(request.request_id, 202),
                _ => panic!("should be protocol auth"),
            },
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn r7_auto_lock_disabled_without_vault_or_when_zero_and_invalid_config() {
        // --no-vault（无 vault）不启用。
        let mut cfg = AppConfig::default();
        cfg.general.vault_auto_lock_secs = 1;
        let mut no_vault = App::new(cfg, None);
        let (clock, boxed) = fake_clock();
        no_vault.set_clock(boxed);
        advance_clock(&clock, 100);
        assert!(!no_vault.check_auto_lock());
        assert!(!no_vault.is_vault_locked());

        // 默认 0 关闭。
        let (mut zero, _dir, _vpath, clock) = r7_app_with_vault(0);
        advance_clock(&clock, 100000);
        assert!(!zero.check_auto_lock());
        assert!(!zero.is_vault_locked());

        // 非法值 86401 回退 0 并报错。
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::create(&dir.path().join("vault.bin"), "m").unwrap();
        let mut cfg = AppConfig::default();
        cfg.general.vault_auto_lock_secs = 86401;
        let bad = App::new(cfg, Some(vault));
        assert_eq!(bad.config.general.vault_auto_lock_secs, 0);
        let status = bad.status.clone().unwrap();
        assert_eq!(status.kind, StatusKind::Error);
        assert!(status.text.contains("vault_auto_lock_secs"), "{}", status.text);
    }

    #[test]
    fn r7_credential_manager_and_change_password_require_unlock() {
        let (mut a, _dir, _vpath, clock) = r7_app_with_vault(5);
        advance_clock(&clock, 5);
        assert!(a.check_auto_lock());
        a.open_credential_manager();
        assert!(matches!(a.modal, Some(Modal::Locked(_))), "锁定期间不应打开凭证管理");
        assert!(a.status.as_ref().unwrap().text.contains("已锁定"));
        a.open_change_master_password();
        assert!(matches!(a.modal, Some(Modal::Locked(_))), "锁定期间不应打开修改主密码");
        assert!(a.status.as_ref().unwrap().text.contains("已锁定"));
        a.open_host_password_editor("h1");
        assert!(matches!(a.modal, Some(Modal::Locked(_))));
        // 解锁后恢复可用。
        a.submit_vault_unlock("master-pw").unwrap();
        a.open_credential_manager();
        assert!(matches!(a.modal, Some(Modal::CredentialManager(_))));
    }

    // ---- R7：加密导出 / 导入 ---------------------------------------------------

    fn r7_rule(id: &str, host_id: &str) -> crate::forward::PortForwardRule {
        crate::forward::PortForwardRule {
            id: id.into(),
            name: format!("rule-{id}"),
            host_id: host_id.into(),
            kind: crate::forward::ForwardKind::Local,
            bind_addr: "127.0.0.1".into(),
            bind_port: 18080,
            target_host: "10.0.0.5".into(),
            target_port: 80,
            auto_start: false,
        }
    }

    #[test]
    fn r7_export_import_roundtrip_to_another_directory_vault_and_references() {
        let dir_a = tempfile::tempdir().unwrap();
        let dir_b = tempfile::tempdir().unwrap();
        let vpath_a = dir_a.path().join("vault.bin");
        let mut va = Vault::create(&vpath_a, "master-a").unwrap();
        va.set("cred-1", Credential::with_password("生产", "root", "pw-a"));
        va.set("cred-proxy", Credential::with_password("代理", "pu", "ppw"));
        va.save().unwrap();
        let va = Vault::open(&vpath_a, "master-a").unwrap();
        let mut cfg_a = AppConfig::default();
        cfg_a.general.ssh_proxy = "socks5://proxy.local:1080".into();
        cfg_a.general.ssh_proxy_auth_ref = Some("cred-proxy".into());
        let mut jump = HostConfig::new("jump-1", "bastion", "10.0.0.9");
        jump.username = "ops".into();
        let mut host = HostConfig::new("host-1", "web", "10.0.0.1");
        host.username = "root".into();
        host.credential_refs = vec!["cred-1".into()];
        host.proxy_jump = Some("jump-1".into());
        host.proxy_auth_ref = Some("cred-proxy".into());
        host.group = "prod".into();
        host.tags = vec!["web".into()];
        host.favorite = true;
        cfg_a.hosts = vec![host, jump];
        cfg_a.known_hosts.insert("10.0.0.1:22".into(), "SHA256:web".into());
        cfg_a.keybindings.insert("quit".into(), "z".into());
        cfg_a.snippets.push(Snippet::new("ls", "ls -la"));
        let mut app_a = App::new(cfg_a, Some(va));
        app_a.set_config_path(dir_a.path().join("config.toml"));
        app_a.set_forwards(
            ForwardsFile { rules: vec![r7_rule("f-1", "host-1")] },
            Some(dir_a.path().join("forwards.toml")),
        );
        let export_path = dir_a.path().join("backup.wtex");
        app_a.submit_export_config(export_path.to_str().unwrap(), "export-pw", "export-pw").unwrap();
        assert!(export_path.exists());
        assert!(app_a.status.as_ref().unwrap().text.contains("已导出配置"));
        let raw = std::fs::read(&export_path).unwrap();
        assert_eq!(&raw[..5], b"WTEX1");
        assert!(!String::from_utf8_lossy(&raw).contains("pw-a"), "导出包不得含明文密码");

        // 另一目录中的 vault：本地已有同名不同 id 凭据（测试重命名）与本地主机。
        let vpath_b = dir_b.path().join("vault.bin");
        let mut vb = Vault::create(&vpath_b, "master-b").unwrap();
        vb.set("cred-local", Credential::with_password("生产", "local", "local-pw"));
        vb.set("cred-other", Credential::with_password("其他", "other", "opw"));
        vb.save().unwrap();
        let vb = Vault::open(&vpath_b, "master-b").unwrap();
        let mut cfg_b = AppConfig::default();
        cfg_b.hosts.push(HostConfig::new("local-host", "local", "192.168.0.1"));
        let mut app_b = App::new(cfg_b, Some(vb));
        let cfg_b_path = dir_b.path().join("config.toml");
        let fwd_b_path = dir_b.path().join("forwards.toml");
        app_b.set_config_path(&cfg_b_path);
        app_b.set_forwards(ForwardsFile::default(), Some(fwd_b_path.clone()));
        app_b.submit_import_config(export_path.to_str().unwrap(), "export-pw").unwrap();
        assert!(matches!(app_b.modal, Some(Modal::Confirm(_))));
        {
            let pending = app_b.pending_import.as_ref().expect("应有待确认导入");
            assert_eq!(pending.summary.credentials_added, 2);
            assert_eq!(pending.summary.credentials_renamed.len(), 1, "不同 id 同名应重命名");
            assert_eq!(pending.summary.credentials_renamed[0].id, "cred-1");
            assert_eq!(pending.summary.hosts_added, 2);
            assert_eq!(pending.summary.forwards_added, 1);
            assert_eq!(pending.summary.known_hosts_added, 1);
            // 确认框文本包含数量与安全相关字段变化。
            match app_b.modal.as_ref() {
                Some(Modal::Confirm(c)) => {
                    assert!(matches!(c.action, ConfirmAction::ConfirmImportConfig));
                    assert!(c.message.contains("导入配置汇总") && c.message.contains("安全相关字段变化"));
                }
                _ => panic!(),
            }
        }
        app_b.confirm_pending_import().unwrap();
        assert!(app_b.modal.is_none());
        assert!(app_b.status.as_ref().unwrap().text.contains("导入完成"));
        // 配置文件写入并引用完整可用。
        let saved = AppConfig::load(&cfg_b_path).unwrap();
        assert!(saved.hosts.iter().any(|h| h.id == "host-1"));
        assert!(saved.hosts.iter().any(|h| h.id == "local-host"));
        assert_eq!(saved.general.ssh_proxy, "socks5://proxy.local:1080");
        assert_eq!(saved.keybindings.get("quit").map(String::as_str), Some("z"));
        assert_eq!(saved.snippets.len(), 1);
        let host1 = saved.hosts.iter().find(|h| h.id == "host-1").unwrap();
        assert_eq!(host1.credential_refs.as_slice(), ["cred-1"]);
        assert_eq!(host1.proxy_jump.as_deref(), Some("jump-1"));
        assert_eq!(host1.proxy_auth_ref.as_deref(), Some("cred-proxy"));
        assert_eq!(saved.general.ssh_proxy_auth_ref.as_deref(), Some("cred-proxy"));
        // 转发规则写入。
        let fwd_saved = ForwardsFile::load(&fwd_b_path).unwrap();
        assert_eq!(fwd_saved.rules.len(), 1);
        assert_eq!(fwd_saved.rules[0].id, "f-1");
        // vault B 用本地主密码可解，凭据合并/重命名/本地保留。
        assert!(Vault::open(&vpath_b, "master-b").is_ok(), "本地主密码不变");
        let vault_b = Vault::open(&vpath_b, "master-b").unwrap();
        assert_eq!(vault_b.password("cred-1"), Some("pw-a"));
        assert_eq!(vault_b.get("cred-1").unwrap().name, "生产 (imported 1)");
        assert_eq!(vault_b.password("cred-local"), Some("local-pw"));
        assert_eq!(vault_b.password("cred-other"), Some("opw"));
        assert_eq!(vault_b.password("cred-proxy"), Some("ppw"));
        // 导入后 App 内存与配置一致，引用可用。
        assert!(app_b.vault.as_ref().unwrap().get("cred-1").is_some());
        assert_eq!(app_b.hosts.len(), 3);
        assert!(app_b.forwards.rules.iter().any(|r| r.id == "f-1"));
        assert!(dir_b.path().join("vault.bin.bak").exists(), "旧 vault 应备份");
        assert!(
            dir_b.path().join("config.toml.bak").exists() || !dir_b.path().join("config.toml.bak").exists()
        );
    }

    #[test]
    fn r7_export_no_vault_only_config_and_forwards_and_import_requires_vault_for_credentials() {
        // 无 vault（--no-vault）导出：只含 config+forwards，并明确提示。
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = AppConfig::default();
        cfg.hosts.push(HostConfig::new("h1", "web", "10.0.0.1"));
        let mut app = App::new(cfg, None);
        app.set_config_path(dir.path().join("config.toml"));
        app.set_forwards(
            ForwardsFile { rules: vec![r7_rule("f-1", "h1")] },
            Some(dir.path().join("forwards.toml")),
        );
        app.open_export_config_modal();
        match app.modal.as_ref() {
            Some(Modal::ExportConfig(m)) => {
                assert!(m.notice.as_deref().unwrap_or("").contains("不含凭据"), "{:?}", m.notice);
            }
            other => panic!("{other:?}"),
        }
        let path = dir.path().join("config-only.wtex");
        app.submit_export_config(path.to_str().unwrap(), "pw", "pw").unwrap();
        assert!(app.status.as_ref().unwrap().text.contains("不含凭据"));
        let payload = crate::export::read_export_file(&path, "pw").unwrap();
        assert!(payload.credentials.is_empty(), "无 vault 导出不含凭据");
        assert_eq!(payload.forwards.len(), 1);

        // 配置包可在 --no-vault 导入。
        let dir2 = tempfile::tempdir().unwrap();
        let mut app2 = App::new(AppConfig::default(), None);
        app2.set_config_path(dir2.path().join("config.toml"));
        app2.set_forwards(ForwardsFile::default(), Some(dir2.path().join("forwards.toml")));
        app2.submit_import_config(path.to_str().unwrap(), "pw").unwrap();
        app2.confirm_pending_import().unwrap();
        assert_eq!(app2.hosts.len(), 1);
        assert_eq!(app2.forwards.rules.len(), 1);
        assert!(AppConfig::load(&dir2.path().join("config.toml")).unwrap().hosts.len() == 1);

        // 含凭据的包在无 vault 时导入报错中止且不改文件。
        let dir_a = tempfile::tempdir().unwrap();
        let vpath = dir_a.path().join("vault.bin");
        let mut va = Vault::create(&vpath, "ma").unwrap();
        va.set("cred-1", Credential::with_password("c", "u", "p"));
        va.save().unwrap();
        let va = Vault::open(&vpath, "ma").unwrap();
        let mut app_a = App::new(AppConfig::default(), Some(va));
        app_a.set_config_path(dir_a.path().join("config.toml"));
        app_a.set_forwards(ForwardsFile::default(), Some(dir_a.path().join("forwards.toml")));
        let cred_path = dir_a.path().join("with-creds.wtex");
        app_a.submit_export_config(cred_path.to_str().unwrap(), "pw", "pw").unwrap();

        let before = std::fs::read(dir2.path().join("config.toml")).unwrap();
        let err = app2.submit_import_config(cred_path.to_str().unwrap(), "pw").unwrap_err();
        assert!(err.contains("需要本地启用并解锁凭据库"), "{err}");
        assert_eq!(std::fs::read(dir2.path().join("config.toml")).unwrap(), before, "中止导入不应改文件");
        assert!(app2.pending_import.is_none());

        // 错误密码 / 篡改包。
        let err = app2.submit_import_config(path.to_str().unwrap(), "wrong").unwrap_err();
        assert!(err.contains("导出密码错误") || err.contains("无法解密"), "{err}");
        let mut bad = std::fs::read(&path).unwrap();
        let last = bad.len() - 1;
        bad[last] ^= 0xff;
        let bad_path = dir2.path().join("bad.wtex");
        std::fs::write(&bad_path, &bad).unwrap();
        let err = app2.submit_import_config(bad_path.to_str().unwrap(), "pw").unwrap_err();
        assert!(err.contains("导入失败"), "{err}");
    }

    #[test]
    fn r7_export_overwrite_confirm_and_cancel_and_import_cancel_clears_pending() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = AppConfig::default();
        cfg.hosts.push(HostConfig::new("h1", "web", "10.0.0.1"));
        let mut app = App::new(cfg, None);
        app.set_config_path(dir.path().join("config.toml"));
        app.set_forwards(ForwardsFile::default(), Some(dir.path().join("forwards.toml")));
        let path = dir.path().join("existing.wtex");
        std::fs::write(&path, b"old-export").unwrap();
        app.submit_export_config(path.to_str().unwrap(), "pw", "pw").unwrap();
        assert!(matches!(app.modal, Some(Modal::Confirm(_))));
        assert!(app.pending_export.is_some());
        assert_eq!(std::fs::read(&path).unwrap(), b"old-export", "确认前不应覆盖");
        // 取消：清空 pending，文件不变。
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(app.modal.is_none());
        assert!(app.pending_export.is_none());
        assert_eq!(std::fs::read(&path).unwrap(), b"old-export");
        // 再次提交并确认覆盖：写到 0600，旧文件备份 .bak。
        app.submit_export_config(path.to_str().unwrap(), "pw", "pw").unwrap();
        app.confirm_pending_export().unwrap();
        assert!(app.pending_export.is_none());
        assert_eq!(&std::fs::read(&path).unwrap()[..5], b"WTEX1");
        assert_eq!(std::fs::read(crate::export::backup_path(&path)).unwrap(), b"old-export");
        // 校验失败。
        let err = app.submit_export_config(path.to_str().unwrap(), "pw", "other").unwrap_err();
        assert!(err.contains("不一致"), "{err}");
        let err = app.submit_export_config(path.to_str().unwrap(), "", "").unwrap_err();
        assert!(err.contains("不能为空"), "{err}");
        let err = app.submit_export_config(dir.path().to_str().unwrap(), "pw", "pw").unwrap_err();
        assert!(err.contains("目录"), "{err}");

        // 导入确认框取消清空待确认计划（含凭据明文内存）。
        let dir2 = tempfile::tempdir().unwrap();
        let mut app2 = App::new(AppConfig::default(), None);
        app2.set_config_path(dir2.path().join("config.toml"));
        app2.set_forwards(ForwardsFile::default(), Some(dir2.path().join("forwards.toml")));
        app2.submit_import_config(path.to_str().unwrap(), "pw").unwrap();
        assert!(app2.pending_import.is_some());
        app2.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE));
        assert!(app2.modal.is_none());
        assert!(app2.pending_import.is_none(), "取消导入应清空待确认计划");
    }

    #[test]
    fn r7_import_commit_failure_rolls_back_and_cleans_temps() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("config.toml");
        let fwd_path = dir.path().join("forwards.toml");
        std::fs::write(&cfg_path, b"old-config-content").unwrap();
        // 让 forwards.toml 成为目录：写临时文件后备份步骤失败 → 回滚/清理。
        std::fs::create_dir(&fwd_path).unwrap();

        // 准备一个只含 config/forwards 的导出包。
        let dir_src = tempfile::tempdir().unwrap();
        let mut payload_cfg = AppConfig::default();
        payload_cfg.hosts.push(HostConfig::new("imported", "imported", "10.0.0.99"));
        let payload = crate::export::ExportPayload {
            format_version: 1,
            config: payload_cfg,
            credentials: vec![],
            forwards: vec![r7_rule("f-new", "imported")],
        };
        let src = dir_src.path().join("src.wtex");
        crate::export::write_export_file(&src, &payload, "pw").unwrap();

        let mut app = App::new(AppConfig::default(), None);
        app.set_config_path(&cfg_path);
        app.set_forwards(ForwardsFile::default(), Some(fwd_path.clone()));
        app.submit_import_config(src.to_str().unwrap(), "pw").unwrap();
        let err = app.confirm_pending_import().unwrap_err();
        assert!(err.contains("导入提交失败"), "{err}");
        assert_eq!(std::fs::read(&cfg_path).unwrap(), b"old-config-content", "失败后原配置不变");
        assert!(!dir.path().join("config.toml.tmp").exists(), "临时文件应清理");
        assert!(!dir.path().join("forwards.toml.tmp").exists(), "临时文件应清理");
        assert!(app.hosts.is_empty(), "失败时内存配置不应用");
        assert!(app.forwards.rules.is_empty());
        assert!(app.pending_import.is_none());
        let status = app.status.clone().unwrap();
        assert_eq!(status.kind, StatusKind::Error);
    }

    #[test]
    fn r7_import_dangling_refs_cleaned_and_general_security_changes_reported() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = App::new(AppConfig::default(), None);
        app.set_config_path(dir.path().join("config.toml"));
        app.set_forwards(ForwardsFile::default(), Some(dir.path().join("forwards.toml")));
        let mut payload_cfg = AppConfig::default();
        let mut host = HostConfig::new("h1", "web", "10.0.0.1");
        host.username = "root".into();
        host.credential_refs = vec!["missing-cred".into()];
        payload_cfg.hosts.push(host);
        payload_cfg.general.ssh_proxy = "http://evil-proxy:8080".into();
        payload_cfg.general.auto_reconnect = true;
        let payload = crate::export::ExportPayload {
            format_version: 1,
            config: payload_cfg,
            credentials: vec![],
            forwards: vec![],
        };
        let src = dir.path().join("src.wtex");
        crate::export::write_export_file(&src, &payload, "pw").unwrap();
        app.submit_import_config(src.to_str().unwrap(), "pw").unwrap();
        match app.modal.as_ref() {
            Some(Modal::Confirm(c)) => {
                assert!(c.message.contains("悬空引用清理"), "{}", c.message);
                assert!(c.message.contains("安全相关字段变化"), "{}", c.message);
                assert!(c.message.contains("ssh_proxy"), "{}", c.message);
            }
            other => panic!("{other:?}"),
        }
        app.confirm_pending_import().unwrap();
        assert!(app.hosts[0].credential_refs.is_empty(), "悬空引用应清空");
        assert_eq!(app.config.general.ssh_proxy, "http://evil-proxy:8080");
    }

    #[test]
    fn r7_export_import_modals_validate_and_mask() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = App::new(AppConfig::default(), None);
        app.set_config_path(dir.path().join("config.toml"));
        app.open_export_config_modal();
        match app.modal.as_mut() {
            Some(Modal::ExportConfig(m)) => {
                m.path = dir.path().join("x.wtex").display().to_string();
                m.password = Zeroizing::new("secret-export".into());
                m.confirm = Zeroizing::new("secret-export".into());
                assert!(!m.field_value_at(1).contains("secret-export"));
                assert!(m.field_value_at(1).chars().all(|c| c == '*'));
                assert!(!format!("{m:?}").contains("secret-export"), "Debug 不应泄露导出密码");
            }
            other => panic!("{other:?}"),
        }
        let path = dir.path().join("x.wtex");
        app.submit_export_config(path.to_str().unwrap(), "secret-export", "secret-export").unwrap();
        assert!(path.exists());

        app.open_import_config_modal();
        match app.modal.as_mut() {
            Some(Modal::ImportConfig(m)) => {
                m.path = path.display().to_string();
                m.password = Zeroizing::new("secret-export".into());
                assert!(!m.field_value_at(1).contains("secret-export"));
                assert!(!format!("{m:?}").contains("secret-export"));
            }
            other => panic!("{other:?}"),
        }
        // 键盘提交导入：Enter 路径→密码→Enter 提交。
        let mut b = App::new(AppConfig::default(), None);
        b.set_config_path(dir.path().join("b.toml"));
        b.set_forwards(ForwardsFile::default(), Some(dir.path().join("forwards.toml")));
        b.open_import_config_modal();
        if let Some(Modal::ImportConfig(m)) = b.modal.as_mut() {
            m.path = path.display().to_string();
        }
        b.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        for c in "secret-export".chars() {
            b.handle_key(ch(c));
        }
        b.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(b.modal, Some(Modal::Confirm(_))), "{:?}", b.modal);
    }

    // ---- v0.3/v0.4 凭证配对、明文验证与认证失败恢复 -------------------------

    fn render_buffer_for_test(app: &mut App, width: u16, height: u16) -> ratatui::buffer::Buffer {
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| crate::ui::draw(f, app)).unwrap();
        terminal.backend().buffer().clone()
    }

    fn render_lines_for_test(app: &mut App, width: u16, height: u16) -> Vec<String> {
        crate::ui::buffer_to_lines(&render_buffer_for_test(app, width, height))
    }

    #[test]
    fn auth_failure_forces_command_clears_only_rejected_slot_and_p_opens_recovery() {
        let mut app = App::new(AppConfig::default(), None);
        let mut host = HostConfig::new("h1", "web", "10.0.0.1");
        host.username = "root".into();
        let mut jump = HostConfig::new("j1", "bastion", "10.0.0.2");
        jump.username = "ops".into();
        let id = app.create_session_record(host);
        {
            let rec = app.record_by_id_mut(id).unwrap();
            rec.jump_host = Some(jump);
            rec.term.feed(b"old terminal history\r\n");
            rec.creds.password = Some(Zeroizing::new("old-target-secret".into()));
            rec.creds.jump_password = Some(Zeroizing::new("jump-keep".into()));
            rec.last_credential_slot =
                Some(crate::session::CredentialSlot::target("h1", "web", CredentialKind::Password));
        }
        app.mode = Mode::Terminal;
        app.focus = Focus::Terminal;
        let plan = app.on_ssh_disconnected(
            id,
            1,
            SshFailure::Auth("目标主机密码被拒：用户 root 的密码被 10.0.0.1 拒绝".into()),
        );
        assert!(plan.is_none());
        let rec = app.record_by_id(id).unwrap();
        assert_eq!(rec.state, SessionState::Failed);
        assert_eq!(rec.auth_failure_kind, Some(AuthRejectKind::Password));
        assert_eq!(rec.auth_failure_slot.as_ref().map(|s| s.role), Some(Role::Target));
        assert!(rec.creds.password.is_none(), "被拒目标密码必须从内存清除");
        assert_eq!(
            rec.creds.jump_password.as_ref().map(|s| s.as_str()),
            Some("jump-keep"),
            "目标失败不得清除跳板机秘密"
        );
        assert_eq!(app.mode, Mode::Command, "认证失败必须强制 Command 模式");
        assert!(!format!("{:?}", rec.creds).contains("old-target-secret"));
        assert_eq!(app.auth_failure_hint().as_deref(), Some("p 重输密码/换凭证 · R 重试"));
        let kb = keymap::key_bar_items(&app);
        assert!(kb.iter().any(|i| i.display == "p/R" && i.label.contains("重输密码")), "{kb:?}");
        let rendered: String = render_lines_for_test(&mut app, 120, 30)
            .join("\n")
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        assert!(rendered.contains("p/R重输密码/换凭证"), "有旧历史时提示栏仍应显示 p 入口：{rendered}");

        let actions = app.handle_key(ch('p'));
        assert!(actions.is_empty(), "失败页 p 不得发送远端字符");
        match app.modal.as_ref() {
            Some(Modal::AuthRecovery(m)) => {
                assert_eq!(m.options(), vec!["重新输入密码/口令…", "更换凭证…", "取消"])
            }
            other => panic!("按 p 应打开认证恢复弹窗：{other:?}"),
        }
        app.handle_key(key(KeyCode::Esc));
        assert!(app.modal.is_none());
        assert_eq!(app.record_by_id(id).unwrap().state, SessionState::Failed, "取消保持 Failed 且不重连");
    }

    #[test]
    fn public_key_rejection_has_no_pure_reenter_option_and_non_auth_has_no_p_entry() {
        let mut app = App::new(AppConfig::default(), None);
        let id = app.create_session_record(HostConfig::new("h1", "web", "h"));
        app.on_ssh_disconnected(id, 1, SshFailure::Auth("目标主机公钥被拒：root@h 拒绝了该密钥".into()));
        let rec = app.record_by_id(id).unwrap();
        assert_eq!(rec.auth_failure_kind, Some(AuthRejectKind::PublicKey));
        app.handle_key(ch('p'));
        match app.modal.as_ref() {
            Some(Modal::AuthRecovery(m)) => {
                assert!(!m.options().iter().any(|o| o.contains("重新输入")), "公钥被拒不提供纯重输");
                assert!(m.options().iter().any(|o| o.contains("更换凭证")));
            }
            other => panic!("{other:?}"),
        }
        app.modal = None;

        let id2 = app.create_session_record(HostConfig::new("h2", "web2", "h2"));
        app.on_ssh_disconnected(id2, 1, SshFailure::ConnectionClosed);
        let rec2 = app.record_by_id(id2).unwrap();
        assert!(rec2.auth_failure_kind.is_none());
        app.active = app.record_index_by_id(id2);
        app.focus = Focus::Terminal;
        let actions = app.handle_key(ch('p'));
        assert!(actions.is_empty());
        assert!(app.modal.is_none(), "非认证失败按 p 不打开恢复弹窗");
    }

    #[test]
    fn auth_failure_change_credential_filters_to_paired_plus_manual_and_esc_cancels() {
        let mut host = HostConfig::new("h1", "web", "10.0.0.1");
        host.username = "root".into();
        host.credential_refs = vec!["cred-a".into(), "cred-b".into()];
        let (mut app, _dir, _cfg) = cred_app(vec![host.clone()]);
        {
            let v = app.vault.as_mut().unwrap();
            v.set("cred-a", Credential::with_password("配对A", "ua", "pw-a"));
            v.set("cred-b", Credential::with_password("配对B", "ub", "pw-b"));
            v.set("cred-unpaired", Credential::with_password("未配对", "uc", "pw-c"));
            v.save().unwrap();
        }
        let id = app.create_session_record(host);
        app.on_ssh_disconnected(
            id,
            1,
            SshFailure::Auth("目标主机密码被拒：用户 ua 的密码被 10.0.0.1 拒绝".into()),
        );
        let slot = app.record_by_id(id).unwrap().auth_failure_slot.clone().unwrap();
        assert!(app.open_auth_change_credential(id, slot));
        match app.modal.as_ref() {
            Some(Modal::LoginCredentialChooser(c)) => {
                let labels: Vec<&str> = c.items.iter().map(|i| i.label.as_str()).collect();
                assert!(labels.iter().any(|l| l.contains("配对A（ua）")), "{labels:?}");
                assert!(labels.iter().any(|l| l.contains("配对B（ub）")), "{labels:?}");
                assert!(labels.iter().any(|l| l.contains("手动输入")), "{labels:?}");
                assert!(!labels.iter().any(|l| l.contains("未配对")), "不得列出未配对凭证：{labels:?}");
            }
            other => panic!("{other:?}"),
        }
        app.handle_key(key(KeyCode::Esc));
        assert!(app.modal.is_none());
        assert_eq!(app.record_by_id(id).unwrap().state, SessionState::Failed);
    }

    #[test]
    fn auth_reentry_secret_replaces_old_and_updates_only_target_secret_when_confirmed() {
        let dir = tempfile::tempdir().unwrap();
        let random_master = format!("m-{}", rand::random::<u64>());
        let random_old = format!("old-{}", rand::random::<u64>());
        let random_new = format!("new-{}", rand::random::<u64>());
        let random_kp = format!("kp-{}", rand::random::<u64>());
        let vault_path = dir.path().join("vault.bin");
        let mut vault = Vault::create(&vault_path, &random_master).unwrap();
        let mut cred = Credential::with_password("生产", "deploy", &random_old);
        cred.key_passphrase = Some(random_kp.clone());
        vault.set("cred-1", cred);
        vault.save().unwrap();
        let vault = Vault::open(&vault_path, &random_master).unwrap();
        let mut host = HostConfig::new("h1", "web", "10.0.0.1");
        host.username = "fallback".into();
        host.credential_refs = vec!["cred-1".into()];
        let mut cfg = AppConfig::default();
        cfg.hosts.push(host.clone());
        let mut app = App::new(cfg, Some(vault));
        app.set_config_path(dir.path().join("config.toml"));
        let id = app.create_session_record(host);
        let slot = crate::session::CredentialSlot::target("h1", "web", CredentialKind::Password);
        {
            let rec = app.record_by_id_mut(id).unwrap();
            rec.jump_host = Some(HostConfig::new("j1", "jump", "10.0.0.2"));
            rec.creds.password = Some(Zeroizing::new(random_old.clone()));
            rec.creds.jump_password = Some(Zeroizing::new("jump-memory-only".into()));
            rec.creds.set_source(crate::session::CredentialSourceMeta {
                slot: slot.clone(),
                credential_id: Some("cred-1".into()),
                credential_name: Some("生产".into()),
                manual: false,
            });
            rec.last_credential_slot = Some(slot.clone());
        }
        app.on_ssh_disconnected(
            id,
            1,
            SshFailure::Auth("目标主机密码被拒：用户 deploy 的密码被 10.0.0.1 拒绝".into()),
        );
        assert!(app.record_by_id(id).unwrap().creds.password.is_none(), "旧错误密码应清除");
        let prompt = app.set_auth_failure_secret(
            id,
            &slot,
            AuthRejectKind::Password,
            Zeroizing::new(random_new.clone()),
        );
        assert_eq!(prompt.as_ref().map(|(id, _)| id.as_str()), Some("cred-1"), "来自库的凭据应询问更新");
        {
            let rec = app.record_by_id(id).unwrap();
            assert_eq!(rec.creds.password.as_ref().map(|s| s.as_str()), Some(random_new.as_str()));
            assert_eq!(
                rec.creds.jump_password.as_ref().map(|s| s.as_str()),
                Some("jump-memory-only"),
                "目标恢复不得改跳板秘密"
            );
            assert!(!format!("{rec:?}").contains(&random_new));
        }
        // 未确认 y 前，库中仍是旧密码。
        let before = Vault::open(&vault_path, &random_master).unwrap();
        assert_eq!(before.password("cred-1"), Some(random_old.as_str()));

        app.update_vault_secret_after_auth_failure(id, &slot).unwrap();
        let after = Vault::open(&vault_path, &random_master).unwrap();
        let updated = after.get("cred-1").unwrap();
        assert_eq!(updated.password.as_deref(), Some(random_new.as_str()));
        assert_eq!(updated.key_passphrase.as_deref(), Some(random_kp.as_str()), "保留另一秘密字段");
        assert_eq!((updated.name.as_str(), updated.username.as_str()), ("生产", "deploy"));
        assert!(!after.password("cred-1").unwrap().contains(&random_old));

        // 纯手动失败（无 credential_id）不弹更新确认。
        let manual_slot = crate::session::CredentialSlot::target("h1", "web", CredentialKind::Password);
        {
            let rec = app.record_by_id_mut(id).unwrap();
            rec.creds.set_source(crate::session::CredentialSourceMeta {
                slot: manual_slot.clone(),
                credential_id: None,
                credential_name: None,
                manual: true,
            });
        }
        let another = format!("manual-{}", rand::random::<u64>());
        assert!(app
            .set_auth_failure_secret(
                id,
                &manual_slot,
                AuthRejectKind::Password,
                Zeroizing::new(another.clone())
            )
            .is_none());

        // 秘密不进入状态栏 / 配置 / 日志 / Debug。
        app.set_status("认证失败：密码被拒", StatusKind::Error);
        app.save_config_if_known().unwrap();
        let cfg_text = std::fs::read_to_string(dir.path().join("config.toml")).unwrap();
        let status_text = app.status.as_ref().map(|s| s.text.clone()).unwrap_or_default();
        assert!(!status_text.contains(&random_new) && !cfg_text.contains(&random_new));
        let raw_vault = std::fs::read(&vault_path).unwrap();
        assert!(!raw_vault.windows(random_new.len()).any(|w| w == random_new.as_bytes()));
    }

    #[test]
    fn plaintext_requires_background_master_verification_and_masks_on_timeout_or_hide() {
        let dir = tempfile::tempdir().unwrap();
        let random_master = format!("master-{}", rand::random::<u64>());
        let random_secret = format!("plain-{}", rand::random::<u64>());
        let random_kp = format!("kp-plain-{}", rand::random::<u64>());
        let vault_path = dir.path().join("vault.bin");
        let mut vault = Vault::create(&vault_path, &random_master).unwrap();
        let mut cred = Credential::with_password("生产", "deploy", &random_secret);
        cred.key_passphrase = Some(random_kp.clone());
        vault.set("cred-1", cred);
        vault.save().unwrap();
        let vault = Vault::open(&vault_path, &random_master).unwrap();
        let cfg_path = dir.path().join("config.toml");
        let mut app = App::new(
            AppConfig { hosts: vec![HostConfig::new("h1", "alpha", "1.1.1.1")], ..Default::default() },
            Some(vault),
        );
        app.set_config_path(cfg_path.clone());
        app.open_credential_manager();
        let initial = render_lines_for_test(&mut app, 120, 30).join("\n");
        assert!(!initial.contains(&random_secret), "默认必须掩码");
        assert!(!initial.contains(&random_kp));
        let initial_compact: String = initial.chars().filter(|c| !c.is_whitespace()).collect();
        assert!(initial_compact.contains("显示密码"));

        app.handle_key(ch('p'));
        assert!(matches!(app.modal, Some(Modal::PlaintextVerify(_))));
        // 错误主密码：输入被掩码并清空，显示中文错误，仍不显示明文。
        let wrong = format!("wrong-{}", rand::random::<u64>());
        for c in wrong.chars() {
            app.handle_key(ch(c));
        }
        app.handle_key(key(KeyCode::Enter));
        match app.modal.as_ref() {
            Some(Modal::PlaintextVerify(v)) => {
                assert!(v.verifying, "Argon2id 校验应在后台进行并显示验证中");
                assert!(v.input.is_empty(), "提交后主密码缓冲应清空");
            }
            other => panic!("{other:?}"),
        }
        for _ in 0..300 {
            let done = app.plaintext_verify_rx.is_none();
            app.poll_plaintext_verify();
            if app.plaintext_verify_rx.is_none() || done {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        match app.modal.as_ref() {
            Some(Modal::PlaintextVerify(v)) => {
                assert!(!v.verifying);
                assert!(v.error.as_deref().unwrap_or("").contains("主密码错误"));
            }
            other => panic!("{other:?}"),
        }
        assert!(!render_lines_for_test(&mut app, 120, 30).join("\n").contains(&random_secret));
        app.handle_key(key(KeyCode::Esc));
        match app.modal.as_ref() {
            Some(Modal::CredentialManager(m)) => {
                assert!(!m.plaintext_verified && !m.plaintext_shown);
                assert!(!m.error.as_deref().unwrap_or("").contains(&random_secret));
                assert!(!m.error.as_deref().unwrap_or("").contains(&random_master));
            }
            other => panic!("{other:?}"),
        }

        // 正确主密码：后台校验成功后显示选中凭证明文；p 可隐藏/再显示。
        app.handle_key(ch('p'));
        for c in random_master.chars() {
            app.handle_key(ch(c));
        }
        app.handle_key(key(KeyCode::Enter));
        for _ in 0..500 {
            app.poll_plaintext_verify();
            if app.plaintext_verify_rx.is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        match app.modal.as_ref() {
            Some(Modal::CredentialManager(m)) => {
                assert!(m.plaintext_verified && m.plaintext_shown);
                assert!(!m.error.as_deref().unwrap_or("").contains(&random_master));
            }
            other => panic!("{other:?}"),
        }
        let revealed = render_lines_for_test(&mut app, 120, 30).join("\n");
        assert!(revealed.contains(&random_secret), "验证成功应显示明文");
        assert!(revealed.contains(&random_kp), "口令同机制显示");

        app.handle_key(ch('p'));
        let hidden = render_lines_for_test(&mut app, 120, 30).join("\n");
        assert!(!hidden.contains(&random_secret) && !hidden.contains(&random_kp), "p 应可隐藏");
        app.handle_key(ch('p'));
        assert!(render_lines_for_test(&mut app, 120, 30).join("\n").contains(&random_secret));

        // 60 秒无键鼠事件：保持弹窗但恢复掩码并退出已验证状态。
        let expired = app.check_plaintext_timeout(Instant::now() + Duration::from_secs(61));
        assert!(expired);
        match app.modal.as_ref() {
            Some(Modal::CredentialManager(m)) => {
                assert!(!m.plaintext_verified && !m.plaintext_shown);
                assert!(m.error.as_deref().unwrap_or("").contains("超时"));
            }
            other => panic!("{other:?}"),
        }
        let masked = render_lines_for_test(&mut app, 120, 30).join("\n");
        assert!(!masked.contains(&random_secret) && !masked.contains(&random_kp));
        // 超时后再次查看必须重新验证主密码。
        app.handle_key(ch('p'));
        assert!(matches!(app.modal, Some(Modal::PlaintextVerify(_))));

        // 关闭弹窗/强制重绘后无残留明文；配置中也没有秘密。
        app.handle_key(key(KeyCode::Esc));
        app.handle_key(key(KeyCode::Esc));
        assert!(app.modal.is_none());
        app.save_config_if_known().unwrap();
        let cfg_text = std::fs::read_to_string(&cfg_path).unwrap();
        assert!(!cfg_text.contains(&random_secret) && !cfg_text.contains(&random_master));
        let status_text = app.status.as_ref().map(|s| s.text.clone()).unwrap_or_default();
        assert!(!status_text.contains(&random_secret) && !status_text.contains(&random_master));
    }

    #[test]
    fn jump_auth_failure_clears_only_jump_secret_and_change_picker_uses_jump_pairs() {
        let mut target = HostConfig::new("target", "web", "10.0.0.1");
        target.username = "tu".into();
        target.proxy_jump = Some("jump".into());
        target.credential_refs = vec!["cred-target".into()];
        let mut jump = HostConfig::new("jump", "bastion", "10.0.0.2");
        jump.username = "ju".into();
        jump.credential_refs = vec!["cred-j1".into(), "cred-j2".into()];
        let (mut app, _dir, _cfg) = cred_app(vec![target.clone(), jump.clone()]);
        {
            let v = app.vault.as_mut().unwrap();
            v.set("cred-target", Credential::with_password("目标", "tu", "tp"));
            v.set("cred-j1", Credential::with_password("跳板一", "j1", "jp1"));
            v.set("cred-j2", Credential::with_password("跳板二", "j2", "jp2"));
            v.save().unwrap();
        }
        let id = app.create_session_record(target);
        {
            let rec = app.record_by_id_mut(id).unwrap();
            rec.jump_host = Some(jump);
            rec.creds.password = Some(Zeroizing::new("target-memory".into()));
            rec.creds.jump_password = Some(Zeroizing::new("jump-old".into()));
            rec.last_credential_slot =
                Some(crate::session::CredentialSlot::jump("jump", "bastion", CredentialKind::Password));
        }
        app.on_ssh_disconnected(
            id,
            1,
            SshFailure::Auth("跳板机密码被拒：用户 ju 的密码被 10.0.0.2 拒绝".into()),
        );
        let rec = app.record_by_id(id).unwrap();
        assert_eq!(rec.auth_failure_slot.as_ref().map(|s| s.role), Some(Role::Jump));
        assert!(rec.creds.jump_password.is_none(), "跳板失败清除跳板旧秘密");
        assert_eq!(
            rec.creds.password.as_ref().map(|s| s.as_str()),
            Some("target-memory"),
            "跳板失败不得清除目标密码"
        );
        let slot = rec.auth_failure_slot.clone().unwrap();
        assert!(app.open_auth_change_credential(id, slot));
        match app.modal.as_ref() {
            Some(Modal::LoginCredentialChooser(c)) => {
                assert!(c.items.iter().any(|i| i.label.contains("跳板一（j1）")));
                assert!(c.items.iter().any(|i| i.label.contains("跳板二（j2）")));
                assert!(!c.items.iter().any(|i| i.label.contains("目标（tu）")), "跳板恢复不得混入目标凭证");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn sidebar_p_with_multiple_pairs_chooses_one_and_preserves_other_pairings() {
        let mut host = HostConfig::new("h1", "alpha", "1.1.1.1");
        host.username = "root".into();
        host.credential_refs = vec!["cred-a".into(), "cred-b".into()];
        let (mut a, _dir, cfg_path) = cred_app(vec![host]);
        {
            let v = a.vault.as_mut().unwrap();
            v.set("cred-a", Credential::with_password("甲", "ua", "pa"));
            v.set("cred-b", Credential::with_password("乙", "ub", "pb"));
            v.save().unwrap();
        }
        a.open_host_password_editor("h1");
        match a.modal.as_ref() {
            Some(Modal::CredentialEditChooser(c)) => {
                assert_eq!(c.items.len(), 2);
                assert!(c.items.iter().any(|i| i.label == "甲（ua）"));
                assert!(c.items.iter().any(|i| i.label == "乙（ub）"));
            }
            other => panic!("多配对 p 应先选择要编辑的凭证：{other:?}"),
        }
        a.handle_key(key(KeyCode::Enter));
        let mut editor = match a.modal.take() {
            Some(Modal::CredentialEditor(e)) => e,
            other => panic!("{other:?}"),
        };
        editor.password = "updated-a".into();
        a.save_credential(editor, &cfg_path).unwrap();
        assert_eq!(a.hosts[0].credential_refs, vec!["cred-a", "cred-b"], "不得破坏其它配对");
        let v = Vault::open(&_dir.path().join("vault.bin"), "master").unwrap();
        assert_eq!(v.password("cred-a"), Some("updated-a"));
        assert_eq!(v.password("cred-b"), Some("pb"));
    }

    // ---- v0.6 批次 3：i3 工作区 / 分屏 / Mod 层 -----------------------------

    fn alt_key(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT)
    }
    fn alt_shift_key(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT | KeyModifiers::SHIFT)
    }

    fn workspace_app_two_hosts() -> App {
        let mut cfg = AppConfig::default();
        cfg.hosts.push(HostConfig::new("h1", "alpha", "10.0.0.1"));
        cfg.hosts.push(HostConfig::new("h2", "beta", "10.0.0.2"));
        App::new(cfg, None)
    }

    #[test]
    fn workspace_mod_dispatch_new_tab_host_picker_cancel_and_move_between_workspaces() {
        let mut app = workspace_app_two_hosts();
        let h1 = app.hosts[0].clone();
        let h2 = app.hosts[1].clone();
        let id1 = app.create_session_record(h1);
        let p1 = app.pane_for_session(id1).unwrap();
        assert_eq!(app.active_workspace().root, Some(app.workspaces.active_workspace().root.unwrap()));

        // Mod+n 打开主机选择器；Esc 取消不建空 Pane/会话。
        let actions = app.handle_key(alt_key('n'));
        assert!(actions.is_empty());
        assert!(matches!(app.modal, Some(Modal::HostPicker(_))));
        app.handle_key(key(KeyCode::Esc));
        assert!(app.modal.is_none());
        assert_eq!(app.sessions.len(), 1);
        assert_eq!(app.active_workspace().leaf_ids(), vec![p1]);

        // Mod+n 确认主机：仅返回 Action::Connect 并记录 NewTab placement，真正的 Session 在 main 流程创建。
        app.handle_key(alt_key('n'));
        let actions = app.handle_key(key(KeyCode::Enter));
        assert!(matches!(actions.as_slice(), [Action::Connect { host_id, .. }] if host_id == "h1"));
        assert_eq!(app.pending_connect_placement, Some(PanePlacement::NewTab));
        app.pending_connect_placement = None;

        // Mod+v 分屏选择器；Esc 不留下空 Pane。
        app.handle_key(alt_key('v'));
        match app.modal.as_ref() {
            Some(Modal::HostPicker(p)) => {
                assert!(
                    matches!(p.placement, PanePlacement::Split { target, orient: Orient::Horizontal } if target == p1)
                );
            }
            other => panic!("{other:?}"),
        }
        app.handle_key(key(KeyCode::Esc));
        assert!(app.modal.is_none());
        assert_eq!(app.active_workspace().leaf_ids().len(), 1);

        // 模拟选择主机后完成分屏连接：原 Pane + 新 Pane 构成二元 Split。
        app.handle_key(alt_key('v'));
        let actions = app.handle_key(key(KeyCode::Enter));
        assert!(matches!(actions.as_slice(), [Action::Connect { .. }]));
        let placement = app.pending_connect_placement.take().unwrap();
        let id2 = app.create_session_record_with_placement(h2.clone(), Some(placement));
        let p2 = app.pane_for_session(id2).unwrap();
        app.workspaces.active_workspace().validate_invariants().unwrap();
        assert_eq!(app.active_workspace().leaf_ids(), vec![p1, p2]);
        assert_eq!(app.focused_pane, Some(p2));

        // Mod+Shift+2 将当前 Pane 移到工作区 2（源工作区不自动回收）。
        app.handle_key(alt_shift_key('2'));
        assert_eq!(app.workspaces.workspace(1).unwrap().leaf_ids(), vec![p1], "只移动焦点 Pane");
        assert_eq!(app.workspaces.workspace(2).unwrap().leaf_ids(), vec![p2]);
        // 切到不存在的工作区会按需创建，切走后空工作区不自动回收。
        app.handle_key(alt_key('3'));
        assert!(app.workspaces.workspace(3).unwrap().is_empty());
        app.handle_key(alt_key('1'));
        assert!(app.workspaces.workspace(3).is_some(), "空工作区不应自动回收");

        // Mod+2 切换工作区并恢复焦点会话；Mod+1 回到源工作区。
        app.handle_key(alt_key('2'));
        assert_eq!(app.workspaces.active, 2);
        assert_eq!(app.focused_pane, Some(p2));
        assert_eq!(app.active_session().map(|r| r.id), Some(id2));
        app.handle_key(alt_key('1'));
        assert_eq!(app.workspaces.active, 1);

        // Mod+Shift+n 打开重命名工作区输入，提交更新名称。
        app.handle_key(alt_shift_key('n'));
        match app.modal.as_ref() {
            Some(Modal::TextInput(t)) => {
                assert!(matches!(t.target, TextTarget::RenameWorkspace { workspace: 1 }));
            }
            other => panic!("{other:?}"),
        }
        app.modal = None;
        app.rename_workspace(1, "dev");
        assert_eq!(app.workspaces.workspace(1).unwrap().display_name(), "1:dev");
    }

    #[test]
    fn split_geometry_directional_focus_resize_zoom_balance_and_layout_switching() {
        let mut app = workspace_app_two_hosts();
        let h1 = app.hosts[0].clone();
        let h2 = app.hosts[1].clone();
        let id1 = app.create_session_record(h1);
        let p1 = app.pane_for_session(id1).unwrap();
        let id2 = app.create_session_record_with_placement(
            h2,
            Some(PanePlacement::Split { target: p1, orient: Orient::Horizontal }),
        );
        let p2 = app.pane_for_session(id2).unwrap();
        let _ = render_lines_for_test(&mut app, 120, 30);
        assert_eq!(app.layout.pane_rects.len(), 2, "左右分屏应有两个 Pane 矩形");
        assert_eq!(app.layout.split_handles.len(), 1);
        let r1 = app.layout.pane_rects[0].1;
        let r2 = app.layout.pane_rects[1].1;
        assert!(r1.x < r2.x, "Horizontal 分屏应左右排列");
        assert_eq!(r1.y, r2.y);
        let rendered_compact: String = render_lines_for_test(&mut app, 120, 30)
            .join("\n")
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        assert!(
            rendered_compact.contains("alpha") && rendered_compact.contains("beta"),
            "分屏渲染应同时显示两个 Pane 标题：{rendered_compact}"
        );

        // 方向性焦点（窗口 Mod 层）：右 Pane → 左 Pane → 右 Pane。
        app.handle_key(alt_key('h'));
        assert_eq!(app.focused_pane, Some(p1));
        assert_eq!(app.active_session().map(|r| r.id), Some(id1));
        app.handle_key(alt_key('l'));
        assert_eq!(app.focused_pane, Some(p2));
        assert_eq!(app.active_session().map(|r| r.id), Some(id2));

        // Mod+0 平衡布局。
        let split = app
            .active_workspace()
            .leaf_container(p2)
            .and_then(|l| app.active_workspace().node(l).and_then(|n| n.parent))
            .unwrap();
        app.active_workspace_mut().set_ratio(split, 0.2);
        app.handle_key(alt_key('0'));
        assert!(matches!(
            app.active_workspace().container(split),
            Some(Container::Split { ratio, .. }) if (*ratio - 0.5).abs() < 1e-6
        ));

        // Mod+r 进入 resize 模式；l 调整 ±5%，Enter 退出。
        app.handle_key(alt_key('r'));
        assert!(app.resize_mode);
        app.handle_key(ch('l'));
        assert!(matches!(
            app.active_workspace().container(split),
            Some(Container::Split { ratio, .. }) if (*ratio - 0.45).abs() < 1e-6
        ));
        app.handle_key(key(KeyCode::Enter));
        assert!(!app.resize_mode);

        // Mod+f 最大化：布局只保留焦点 Pane 且占满终端区。
        app.handle_key(alt_key('f'));
        assert_eq!(app.zoomed_pane, Some(p2));
        let zoom_layout = crate::ui::compute_layout(Rect::new(0, 0, 120, 30), &app);
        assert_eq!(zoom_layout.pane_rects.len(), 1);
        assert_eq!(zoom_layout.pane_rects[0].0, p2);
        assert_eq!(zoom_layout.pane_rects[0].1, zoom_layout.terminal);
        app.handle_key(alt_key('f'));
        assert!(app.zoomed_pane.is_none());

        // Mod+a 聚焦父容器，再按回到 active 子 Pane。
        app.handle_key(alt_key('a'));
        assert!(matches!(app.active_workspace().focus, Some(FocusTarget::Container(c)) if c == split));
        app.handle_key(alt_key('a'));
        assert!(matches!(app.active_workspace().focus, Some(FocusTarget::Pane(_))));

        // Mod+Shift+h 向左交换 Pane 位置。
        app.focus_pane(p2, false);
        let before = app.active_workspace().leaf_ids();
        app.handle_key(alt_shift_key('h'));
        let after = app.active_workspace().leaf_ids();
        assert_eq!(after, vec![before[1], before[0]], "左右交换应改变树中位置");

        // 布局切换：Tabbed / Stacked / Split / 切换方向。
        app.focus_pane(p2, false);
        app.handle_key(alt_key('w'));
        let root_child = app.active_workspace().root_tabs()[0];
        assert!(
            matches!(app.active_workspace().container(root_child), Some(Container::Tabbed { children, .. }) if children.len() == 2)
        );
        app.handle_key(alt_key('s'));
        assert!(matches!(app.active_workspace().container(root_child), Some(Container::Stacked { .. })));
        app.handle_key(alt_shift_key(' '));
        let split_cid = app
            .active_workspace()
            .node(app.active_workspace().leaf_container(p2).unwrap())
            .unwrap()
            .parent
            .unwrap();
        assert!(matches!(
            app.active_workspace().container(split_cid),
            Some(Container::Split { orient: Orient::Horizontal, .. })
        ));
        app.handle_key(alt_key('e'));
        assert!(matches!(
            app.active_workspace().container(split_cid),
            Some(Container::Split { orient: Orient::Vertical, .. })
        ));
        app.workspaces.active_workspace().validate_invariants().unwrap();
    }

    #[test]
    fn mod_priority_clipboard_terminal_interception_and_status_mod_mode() {
        let mut app = workspace_app_two_hosts();
        let id1 = app.create_session_record(app.hosts[0].clone());
        let p1 = app.pane_for_session(id1).unwrap();
        let id2 = app.create_session_record_with_placement(
            app.hosts[1].clone(),
            Some(PanePlacement::Split { target: p1, orient: Orient::Horizontal }),
        );
        let _ = render_lines_for_test(&mut app, 120, 30);
        let p2 = app.pane_for_session(id2).unwrap();
        assert_eq!(app.focused_pane, Some(p2));

        // 终端模式下默认不拦截窗口 Mod：Alt+h 不改焦点（真实连接中会原样发给远端）。
        app.mode = Mode::Terminal;
        let actions = app.handle_key(alt_key('h'));
        assert!(actions.is_empty());
        assert_eq!(app.focused_pane, Some(p2), "Terminal 模式默认窗口 Mod 不应拦截");
        let items = keymap::key_bar_items(&app);
        assert!(items.iter().any(|i| i.display == "Mod:Alt" && i.label.contains("窗口键直通")), "{items:?}");

        // window_mod_in_terminal=true：窗口 Mod 在终端模式也拦截。
        app.config.general.window_mod_in_terminal = true;
        let _ = app.handle_key(alt_key('h'));
        assert_eq!(app.focused_pane, Some(p1));

        // 优先级：Cmd+V 仍为粘贴；Cmd+Shift+V 让位给窗口分屏别名。
        app.effective_window_mod = keymap::WindowMod::Super;
        let actions = app.handle_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::SUPER));
        assert!(matches!(actions.as_slice(), [Action::PasteFromClipboard]), "{actions:?}");
        let actions =
            app.handle_key(KeyEvent::new(KeyCode::Char('V'), KeyModifiers::SUPER | KeyModifiers::SHIFT));
        assert!(actions.is_empty());
        assert!(
            matches!(app.modal, Some(Modal::HostPicker(p)) if matches!(p.placement, PanePlacement::Split { .. }))
        );
        app.modal = None;

        // 状态栏模式和生效 Mod 由 key bar 单一数据源展示。
        app.mode = Mode::Command;
        let items = keymap::key_bar_items(&app);
        assert!(items.iter().any(|i| i.display == "Mod:Super" && i.label.contains("模式:命令")), "{items:?}");
    }

    #[test]
    fn close_pane_and_tab_confirmation_defaults_and_tab_number_mapping_sftp_follow() {
        let mut app = workspace_app_two_hosts();
        let h1 = app.hosts[0].clone();
        let h2 = app.hosts[1].clone();
        let id1 = app.create_session_record(h1);
        let p1 = app.pane_for_session(id1).unwrap();
        let id2 = app.create_session_record_with_placement(
            h2,
            Some(PanePlacement::Split { target: p1, orient: Orient::Horizontal }),
        );
        let p2 = app.pane_for_session(id2).unwrap();
        app.sftp_visible = true;
        app.sftp_runtimes.insert(id1, SftpRuntime::for_test(id1, "/one", Vec::new()));
        app.sftp_runtimes.insert(id2, SftpRuntime::for_test(id2, "/two", Vec::new()));

        // 同一 Tab 两个 Pane：Mod+Shift+q 确认框显示数量，默认只关焦点 Pane。
        app.handle_key(alt_shift_key('q'));
        match app.modal.as_ref() {
            Some(Modal::Confirm(c)) => {
                assert!(c.message.contains("2 个 Pane") && c.message.contains("只关闭焦点 Pane"));
                assert!(
                    matches!(c.action, ConfirmAction::ClosePane { pane, session: Some(sid) } if pane == p2 && sid == id2)
                );
            }
            other => panic!("{other:?}"),
        }
        app.handle_key(key(KeyCode::Esc));

        // 命令模式 w 关闭当前 Tab（含 2 个 Pane，二次确认）。
        let actions = app.handle_key(ch('w'));
        assert!(actions.is_empty());
        match app.modal.as_ref() {
            Some(Modal::Confirm(c)) => match &c.action {
                ConfirmAction::CloseTab { panes, sessions } => {
                    assert_eq!(panes.len(), 2);
                    assert_eq!(sessions.len(), 2);
                }
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        }
        app.modal = None;

        // SFTP 跟随当前焦点 Pane：焦点切换时 active_sftp 切到对应会话 runtime。
        app.focus_pane(p1, false);
        assert_eq!(app.active_sftp().map(|rt| rt.session_id), Some(id1));
        app.focus_pane(p2, false);
        assert_eq!(app.active_sftp().map(|rt| rt.session_id), Some(id2));

        // 命令模式 1/2 选择根 Tabbed 子节点；两 Tab 时映射到对应会话。
        let mut app2 = workspace_app_two_hosts();
        let a1 = app2.create_session_record(app2.hosts[0].clone());
        let a2 = app2.create_session_record(app2.hosts[1].clone());
        let _ = app2.handle_key(ch('1'));
        assert_eq!(app2.active_session().map(|r| r.id), Some(a1));
        let _ = app2.handle_key(ch('2'));
        assert_eq!(app2.active_session().map(|r| r.id), Some(a2));
    }

    #[test]
    fn host_picker_filters_keyboard_and_enter_returns_selected_host_connection() {
        let mut app = workspace_app_two_hosts();
        app.open_host_picker(PanePlacement::NewTab);
        app.handle_key(ch('/'));
        for c in "beta".chars() {
            app.handle_key(ch(c));
        }
        match app.modal.as_ref() {
            Some(Modal::HostPicker(p)) => {
                assert_eq!(app.host_picker_indices(p), vec![1], "过滤后仅保留 beta");
                assert_eq!(p.selected, 1);
            }
            other => panic!("{other:?}"),
        }
        let actions = app.handle_key(key(KeyCode::Enter));
        assert!(matches!(actions.as_slice(), [Action::Connect { host_id, .. }] if host_id == "h2"));
        assert!(app.modal.is_none());
        assert_eq!(app.pending_connect_placement, Some(PanePlacement::NewTab));
    }

    #[test]
    fn mouse_pane_click_split_drag_double_click_and_workspace_chip_switch() {
        let mut app = workspace_app_two_hosts();
        let id1 = app.create_session_record(app.hosts[0].clone());
        let p1 = app.pane_for_session(id1).unwrap();
        let _id2 = app.create_session_record_with_placement(
            app.hosts[1].clone(),
            Some(PanePlacement::Split { target: p1, orient: Orient::Horizontal }),
        );
        let _ = render_lines_for_test(&mut app, 120, 30);
        let r1 = app.layout.pane_rects.iter().find(|(p, _)| *p == p1).unwrap().1;
        let sep = app.layout.split_handles[0].0;
        let split_cid = app.layout.split_handles[0].1;

        // 单击左 Pane 切换焦点，不改变 Command 模式。
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: r1.x + 2,
            row: r1.y + 1,
            modifiers: KeyModifiers::NONE,
        };
        let _ = app.handle_mouse_at(click, Instant::now());
        assert_eq!(app.focused_pane, Some(p1));
        assert_eq!(app.mode, Mode::Command);

        // 拖动分割线实时调整比例。
        let down = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: sep.x,
            row: sep.y,
            modifiers: KeyModifiers::NONE,
        };
        let t0 = Instant::now();
        let _ = app.handle_mouse_at(down, t0);
        let drag = MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: sep.x + 12,
            row: sep.y,
            modifiers: KeyModifiers::NONE,
        };
        let _ = app.handle_mouse_at(drag, t0 + Duration::from_millis(10));
        let up = MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: sep.x + 12,
            row: sep.y,
            modifiers: KeyModifiers::NONE,
        };
        let _ = app.handle_mouse_at(up, t0 + Duration::from_millis(20));
        let ratio = match app.active_workspace().container(split_cid) {
            Some(Container::Split { ratio, .. }) => *ratio,
            other => panic!("{other:?}"),
        };
        assert!(ratio > 0.55, "向右拖动应增大左侧比例：{ratio}");

        // 双击分割线恢复 1:1。
        let _ = render_lines_for_test(&mut app, 120, 30);
        let sep2 = app.layout.split_handles[0].0;
        let down2 = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: sep2.x,
            row: sep2.y,
            modifiers: KeyModifiers::NONE,
        };
        let _ = app.handle_mouse_at(down2, t0 + Duration::from_millis(100));
        let _ = app.handle_mouse_at(
            MouseEvent { kind: MouseEventKind::Up(MouseButton::Left), ..down2 },
            t0 + Duration::from_millis(110),
        );
        let _ = app.handle_mouse_at(down2, t0 + Duration::from_millis(150));
        assert!(matches!(
            app.active_workspace().container(split_cid),
            Some(Container::Split { ratio, .. }) if (*ratio - 0.5).abs() < 1e-6
        ));

        // 工作区栏点击切换到工作区 2（不存在时按需创建）。
        app.switch_workspace(2);
        app.switch_workspace(1);
        let _ = render_lines_for_test(&mut app, 120, 30);
        let chip = app.layout.workspace_chips.iter().find(|(_, id)| *id == 2).unwrap().0;
        let click_ws = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: chip.x,
            row: chip.y,
            modifiers: KeyModifiers::NONE,
        };
        let _ = app.handle_mouse_at(click_ws, Instant::now());
        assert_eq!(app.workspaces.active, 2);
    }
    #[test]
    fn group_manager_crud_color_assignment_and_atomic_persist() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let mut cfg = AppConfig::default();
        cfg.groups.insert("Prod".into(), crate::config::GroupConfig { color: Some("red".into()) });
        let mut h1 = HostConfig::new("h1", "alpha", "10.0.0.1");
        h1.username = "root".into();
        h1.group = "prod".into();
        let mut h2 = HostConfig::new("h2", "beta", "10.0.0.2");
        h2.username = "root".into();
        h2.group = "Staging".into();
        cfg.hosts.push(h1);
        cfg.hosts.push(h2);
        let mut app = App::new(cfg, None);
        app.set_config_path(path.clone());

        // 组列表含空组与主机推导组；名称不区分大小写排序，未分组不在组列表中。
        let rows = app.group_rows();
        let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, vec!["Prod", "Staging"], "{names:?}");
        assert_eq!(rows[0].host_count, 1);
        assert_eq!(rows[0].color.as_deref(), Some("red"));

        // 新建：空名/大小写不敏感重名拒绝，不写坏配置。
        app.open_group_name_editor(None, None);
        let Some(Modal::GroupNameEditor(mut ed)) = app.modal.take() else { panic!() };
        ed.input = "   ".into();
        assert!(app.save_group_name_editor(ed).is_err());
        let Some(Modal::GroupNameEditor(mut ed)) = app.modal.take() else { panic!() };
        ed.input = "prod".into();
        assert!(app.save_group_name_editor(ed).unwrap_err().contains("已存在"));
        let Some(Modal::GroupNameEditor(mut ed)) = app.modal.take() else { panic!() };
        ed.input = "  Canary  ".into();
        // 组名弹窗内颜色字段打开同一颜色选择器（无“跟随分组”，首项无颜色）。
        app.open_group_name_color_picker(ed);
        let Some(Modal::ColorPicker(p)) = app.modal.take() else { panic!() };
        assert!(matches!(p.items[0].value, ColorPickerValue::None));
        assert!(!p.items.iter().any(|i| matches!(i.value, ColorPickerValue::Follow)));
        assert_eq!(p.items.last().unwrap().value, ColorPickerValue::Custom);
        // 取消不改草稿，随后选自定义合法色并保存。
        app.cancel_color_picker(p);
        let Some(Modal::GroupNameEditor(mut ed)) = app.modal.take() else { panic!() };
        ed.color = Some("12abef".into());
        let saved = app.save_group_name_editor(ed).unwrap();
        assert_eq!(saved, "Canary");
        assert_eq!(app.config.groups["Canary"].color.as_deref(), Some("#12ABEF"));

        // 重命名同步所有主机 group 与颜色键。
        app.open_group_name_editor(Some("Prod".into()), None);
        let Some(Modal::GroupNameEditor(mut ed)) = app.modal.take() else { panic!() };
        ed.input = "Production".into();
        app.save_group_name_editor(ed).unwrap();
        assert_eq!(app.hosts[0].group, "Production");
        assert!(!app.config.groups.contains_key("Prod"));
        assert_eq!(app.config.groups["Production"].color.as_deref(), Some("red"));

        // 多选分配：勾选 h1 移入 Canary；未勾选且原属 Canary 的主机置未分组。
        app.assign_hosts_to_group("Canary", &["h1".into()]).unwrap();
        assert_eq!(app.hosts[0].group, "Canary");
        assert_eq!(app.hosts[1].group, "Staging", "未勾选且不在目标组的主机不动");
        app.assign_hosts_to_group("Canary", &[]).unwrap();
        assert_eq!(app.hosts[0].group, "", "取消勾选即移除分组");

        // 颜色清除与非法值拒绝。
        app.set_group_color("Staging", Some("#aabbcc".into())).unwrap();
        assert_eq!(app.config.groups["Staging"].color.as_deref(), Some("#AABBCC"));
        let err = app.set_group_color("Staging", Some("chartreuse".into())).unwrap_err();
        assert!(err.contains("无效"), "{err}");
        app.set_group_color("Staging", None).unwrap();
        assert_eq!(app.config.groups["Staging"].color, None);

        // 删除组：主机置未分组，组配置移除，落盘可重载。
        app.delete_group("Staging").unwrap();
        assert!(app.hosts.iter().all(|h| h.group != "Staging"));
        let loaded = AppConfig::load(&path).unwrap();
        assert!(!loaded.groups.contains_key("Staging"));
        assert!(loaded.groups.contains_key("Canary"));
        assert_eq!(loaded.groups["Canary"].color.as_deref(), Some("#12ABEF"));
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn host_editor_group_chooser_color_picker_three_states_and_15_fields() {
        let mut cfg = AppConfig::default();
        cfg.groups.insert("Prod".into(), crate::config::GroupConfig { color: Some("blue".into()) });
        let mut host = HostConfig::new("h1", "alpha", "10.0.0.1");
        host.username = "root".into();
        cfg.hosts.push(host);
        let mut app = app_with(cfg);
        let editor = HostEditorModal::for_existing(&app.hosts[0], None);

        // 分组选择器：不分组、已有组（带颜色）、新建、管理入口。
        app.open_group_chooser(editor.clone());
        let Some(Modal::GroupChooser(c)) = app.modal.take() else { panic!() };
        assert_eq!(c.items[0].choice, GroupChoice::None);
        assert_eq!(c.items[1].choice, GroupChoice::Existing("Prod".into()));
        assert_eq!(c.items[1].color.as_deref(), Some("blue"));
        assert!(c.items.iter().any(|i| i.choice == GroupChoice::New));
        assert!(c.items.iter().any(|i| i.choice == GroupChoice::Manage));
        app.activate_group_chooser_item(c, 1);
        let Some(Modal::HostEditor(editor)) = app.modal.take() else { panic!() };
        assert_eq!(editor.draft.group, "Prod");

        // 颜色选择器三态 + 调色板 + 自定义。
        app.open_host_color_picker(editor.clone());
        let Some(Modal::ColorPicker(p)) = app.modal.take() else { panic!() };
        assert!(matches!(p.items[0].value, ColorPickerValue::Follow));
        assert!(matches!(p.items[1].value, ColorPickerValue::None));
        assert!(p.items.iter().any(|i| matches!(&i.value, ColorPickerValue::Color(c) if c == "red")));
        assert_eq!(p.items.last().unwrap().value, ColorPickerValue::Custom);
        app.apply_color_picker_choice(p, ColorPickerValue::None).unwrap();
        let Some(Modal::HostEditor(editor_none)) = app.modal.take() else { panic!() };
        assert_eq!(editor_none.draft.color.as_deref(), Some("none"));
        assert_eq!(editor_none.field_value_at(HOST_COLOR_FIELD), "无颜色");

        app.open_host_color_picker(editor_none);
        let Some(Modal::ColorPicker(p)) = app.modal.take() else { panic!() };
        app.apply_color_picker_choice(p, ColorPickerValue::Follow).unwrap();
        let Some(Modal::HostEditor(editor_follow)) = app.modal.take() else { panic!() };
        assert_eq!(editor_follow.draft.color, None);
        assert!(editor_follow.field_value_at(HOST_COLOR_FIELD).contains("跟随分组"));

        app.open_host_color_picker(editor_follow);
        let Some(Modal::ColorPicker(mut p)) = app.modal.take() else { panic!() };
        p.custom_active = true;
        p.custom_input = "nothex".into();
        assert!(app.submit_color_picker_custom(p).is_err());
        let Some(Modal::ColorPicker(mut p)) = app.modal.take() else { panic!() };
        assert!(p.error.is_some());
        p.custom_input = "12abef".into();
        app.submit_color_picker_custom(p).unwrap();
        let Some(Modal::HostEditor(editor_custom)) = app.modal.take() else { panic!() };
        assert_eq!(editor_custom.draft.color.as_deref(), Some("#12ABEF"));
        assert!(editor_custom.draft.validate().is_ok());

        // 15 字段顺序/下标。
        assert_eq!(HOST_FIELDS.len(), 15);
        assert_eq!(HOST_GROUP_FIELD, 11);
        assert_eq!(HOST_COLOR_FIELD, 12);
        assert_eq!(HOST_FIELDS[HOST_COLOR_FIELD], "颜色");
        assert!(HostDraft { color: Some("bad".into()), ..editor_custom.draft.clone() }.validate().is_err());
    }

    #[test]
    fn sidebar_grouped_flat_order_filter_and_all_ungrouped_mode() {
        let mut cfg = AppConfig::default();
        cfg.groups.insert("Beta".into(), crate::config::GroupConfig { color: Some("blue".into()) });
        cfg.groups.insert("Alpha".into(), crate::config::GroupConfig { color: Some("red".into()) });
        let mut h1 = HostConfig::new("h1", "zhost", "10.0.0.1");
        h1.group = "Beta".into();
        let mut h2 = HostConfig::new("h2", "ahost-fav", "10.0.0.2");
        h2.group = "Alpha".into();
        h2.favorite = true;
        let mut h3 = HostConfig::new("h3", "nohost", "10.0.0.3");
        h3.username = "u".into();
        let mut h4 = HostConfig::new("h4", "unfav", "10.0.0.4");
        h4.group = "alpha".into();
        cfg.hosts = vec![h1, h2, h3, h4];
        let app = app_with(cfg);

        let rows = app.sidebar_view_rows();
        let rendered: Vec<String> = rows
            .iter()
            .map(|r| match r {
                SidebarRow::GroupHeader { name, .. } => format!("H:{name}"),
                SidebarRow::Host { index } => format!("I:{}", app.hosts[*index].name),
            })
            .collect();
        // 组按名称不区分大小写排序；组内收藏置顶；未分组最后；未分组标题存在。
        assert_eq!(
            rendered,
            vec!["H:Alpha", "I:ahost-fav", "I:unfav", "H:Beta", "I:zhost", "H:未分组", "I:nohost"],
            "{rendered:?}"
        );
        match &rows[0] {
            SidebarRow::GroupHeader { name, color, count } => {
                assert_eq!(name, "Alpha");
                assert_eq!(color.as_deref(), Some("red"));
                assert_eq!(*count, 2);
            }
            other => panic!("{other:?}"),
        }

        // 过滤只保留匹配主机，空组标题隐藏。
        let mut app = app;
        app.sidebar_filter.query = "zhost".into();
        app.rebuild_visible_hosts();
        let rows = app.sidebar_view_rows();
        assert!(rows.iter().all(|r| !matches!(r, SidebarRow::GroupHeader { name, .. } if name == "Alpha")));
        assert!(rows.iter().any(|r| matches!(r, SidebarRow::Host { index } if *index == 0)));

        // flat 模式完全平铺。
        app.config.general.sidebar_group_mode = "flat".into();
        app.sidebar_filter.query.clear();
        app.rebuild_visible_hosts();
        assert!(app.sidebar_view_rows().iter().all(|r| matches!(r, SidebarRow::Host { .. })));

        // 全部未分组：grouped 模式也不显示“未分组”标题。
        let mut cfg2 = AppConfig::default();
        cfg2.hosts.push(HostConfig::new("a", "a", "h"));
        cfg2.hosts.push(HostConfig::new("b", "b", "h"));
        let app2 = app_with(cfg2);
        assert!(app2.sidebar_view_rows().iter().all(|r| matches!(r, SidebarRow::Host { .. })));
    }

    #[test]
    fn settings_defs_writeback_immediate_apply_and_scoped_reset() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let mut cfg = AppConfig::default();
        let mut h = HostConfig::new("h1", "alpha", "10.0.0.1");
        h.username = "root".into();
        h.group = "Prod".into();
        cfg.hosts.push(h);
        cfg.groups.insert("Prod".into(), crate::config::GroupConfig { color: Some("green".into()) });
        let mut app = App::new(cfg, None);
        app.set_config_path(path.clone());

        // 必须覆盖需求列出的全部设置项，并标注生效时机。
        let all_keys: Vec<&str> =
            (0..SETTING_CATEGORIES.len()).flat_map(|c| setting_defs(c).into_iter().map(|d| d.key)).collect();
        for key in [
            "theme",
            "key_bar",
            "workspace_bar",
            "session_bar",
            "sidebar_group_mode",
            "sidebar_visible",
            "sidebar_width",
            "sftp_visible",
            "term",
            "color_mode",
            "wheel_scroll_lines",
            "bell_enabled",
            "persist_scrollback_lines",
            "restore_workspace",
            "restore_auto_connect",
            "window_mod_key",
            "window_mod_in_terminal",
            "auto_reconnect",
            "keepalive_interval_secs",
            "host_sort",
            "download_dir",
            "show_hidden_files",
        ] {
            assert!(all_keys.contains(&key), "设置面板缺少 {key}：{all_keys:?}");
        }
        for c in 0..SETTING_CATEGORIES.len() {
            assert!(setting_defs(c).iter().all(|d| !d.timing.is_empty()));
        }

        // 即时主题 + 非法值拒绝 + 写回 config.toml（保留 hosts/groups）。
        app.apply_setting_value("theme", "midnight").unwrap();
        assert_eq!(app.config.general.theme, "midnight");
        assert!(app.apply_setting_value("theme", "bogus").is_err());
        assert_eq!(app.config.general.theme, "midnight");
        app.apply_setting_value("workspace_bar", "false").unwrap();
        app.apply_setting_value("sidebar_group_mode", "flat").unwrap();
        app.apply_setting_value("color_mode", "256").unwrap();
        app.apply_setting_value("term", "xterm-256color").unwrap();
        app.apply_setting_value("window_mod_key", "super").unwrap();
        assert_eq!(app.effective_window_mod, keymap::WindowMod::Super);
        app.apply_setting_value("persist_scrollback_lines", "200").unwrap();
        let saved = AppConfig::load(&path).unwrap();
        assert_eq!(saved.general.theme, "midnight");
        assert_eq!(saved.general.sidebar_group_mode, "flat");
        assert_eq!(saved.general.persist_scrollback_lines, 200);
        assert_eq!(saved.hosts, app.hosts);
        assert_eq!(saved.groups, app.config.groups);

        // 恢复当前项：只恢复 theme，不影响同类其它项及其它分类。
        app.reset_settings_scope(0, 0, false).unwrap();
        assert_eq!(app.config.general.theme, "default");
        assert!(!app.config.general.workspace_bar, "当前项恢复不应重置其它项");
        assert_eq!(app.config.general.sidebar_group_mode, "flat");
        assert_eq!(app.config.general.color_mode, "256");

        // 恢复本分类：只恢复「外观/主题」，不动终端分类、主机、分组。
        app.apply_setting_value("sidebar_width", "44").unwrap();
        app.reset_settings_scope(0, 0, true).unwrap();
        assert!(app.config.general.workspace_bar);
        assert_eq!(app.config.general.sidebar_group_mode, "grouped");
        assert_eq!(app.config.general.sidebar_width, 34);
        assert_eq!(app.config.general.color_mode, "256", "其它分类不应被恢复");
        assert_eq!(app.config.general.persist_scrollback_lines, 200);
        assert_eq!(app.hosts[0].group, "Prod");
        assert_eq!(app.config.groups["Prod"].color.as_deref(), Some("green"));

        // 设置弹窗入口与分类切换。
        app.open_settings_modal();
        app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        let Some(Modal::Settings(s)) = app.modal.as_ref() else { panic!() };
        assert_eq!(s.category, 1);
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(app.modal.is_none());
    }

    // ---- 批次 A：认证失败鼠标、嵌套容器交互、工作区关闭与活动标记 ----

    #[test]
    fn auth_failure_placeholder_mouse_p_and_r_match_keyboard_semantics() {
        let mut app = App::new(AppConfig::default(), None);
        let mut host = HostConfig::new("h1", "web", "10.0.0.1");
        host.username = "root".into();
        let id = app.create_session_record(host);
        app.on_ssh_disconnected(
            id,
            1,
            SshFailure::Auth("目标主机密码被拒：用户 root 的密码被 10.0.0.1 拒绝".into()),
        );
        let _ = render_lines_for_test(&mut app, 100, 30);
        let hits = app.layout.placeholder_actions.clone();
        assert_eq!(hits.len(), 2);
        let p_hit = hits.iter().find(|h| h.action == PlaceholderAction::AuthRecovery).unwrap();
        let r_hit = hits.iter().find(|h| h.action == PlaceholderAction::Reconnect).unwrap();

        // 点击 p 行：与命令模式 p 打开同一个 AuthRecovery 弹窗。
        let actions = app.handle_mouse_at(
            mouse_event(MouseEventKind::Down(MouseButton::Left), p_hit.rect.x + 2, p_hit.rect.y),
            Instant::now(),
        );
        assert!(actions.is_empty());
        let mouse_modal = match app.modal.as_ref() {
            Some(Modal::AuthRecovery(modal)) => Some((modal.session_id, modal.kind)),
            other => panic!("点击 p 应打开认证恢复弹窗：{other:?}"),
        };
        app.modal = None;
        let _ = app.handle_key(ch('p'));
        let keyboard_modal = match app.modal.as_ref() {
            Some(Modal::AuthRecovery(modal)) => Some((modal.session_id, modal.kind)),
            other => panic!("键盘 p 应打开认证恢复弹窗：{other:?}"),
        };
        assert_eq!(mouse_modal, keyboard_modal);
        app.modal = None;

        // 点击 R 行：与键盘 R 返回同一个 Reconnect 动作。
        let mouse_actions = app.handle_mouse_at(
            mouse_event(MouseEventKind::Down(MouseButton::Left), r_hit.rect.x + 2, r_hit.rect.y),
            Instant::now(),
        );
        assert!(matches!(mouse_actions.as_slice(), [Action::Reconnect]), "{mouse_actions:?}");
        let key_actions = app.handle_key(ch('R'));
        assert!(matches!(key_actions.as_slice(), [Action::Reconnect]), "{key_actions:?}");

        // 非认证失败页即使显示“按 R 重试”也不生成鼠标占位动作。
        let mut plain = App::new(AppConfig::default(), None);
        let plain_id = plain.create_session_record(HostConfig::new("h2", "plain", "10.0.0.2"));
        plain.record_by_id_mut(plain_id).unwrap().mark_failed(SshFailure::ConnectionClosed);
        let lines = render_lines_for_test(&mut plain, 100, 30);
        assert!(plain.layout.placeholder_actions.is_empty());
        let retry_row = lines
            .iter()
            .position(|line| {
                line.chars().filter(|c| !c.is_whitespace()).collect::<String>().contains("按R重试")
            })
            .unwrap() as u16;
        let actions = plain.handle_mouse_at(
            mouse_event(MouseEventKind::Down(MouseButton::Left), 40, retry_row),
            Instant::now(),
        );
        assert!(actions.is_empty());
        assert!(plain.modal.is_none());
    }

    #[test]
    fn nested_stack_title_click_and_window_child_keys_cycle_with_root_regression() {
        let mut app = App::new(AppConfig::default(), None);
        let (p1, p2, nested) = {
            let ws = app.workspaces.active_workspace_mut();
            let first = ws.insert_tab(PaneRecord::new(PaneId(1), None, "one")).unwrap();
            let second =
                ws.split_pane(first, PaneRecord::new(PaneId(2), None, "two"), Orient::Horizontal).unwrap();
            let nested = ws.node(ws.leaf_container(second).unwrap()).unwrap().parent.unwrap();
            assert!(ws.set_layout(nested, LayoutKind::Tabbed));
            ws.focus = Some(FocusTarget::Pane(first));
            (first, second, nested)
        };
        app.focused_pane = Some(p1);
        app.focus = Focus::Terminal;

        let _ = render_lines_for_test(&mut app, 120, 30);
        let items = app.layout.stack_title_items.clone();
        assert_eq!(items.len(), 2);
        let second_item = items.iter().find(|(_, cid, idx)| *cid == nested && *idx == 1).unwrap().0;
        let actions = app.handle_mouse_at(
            mouse_event(MouseEventKind::Down(MouseButton::Left), second_item.x + 1, second_item.y),
            Instant::now(),
        );
        assert!(actions.is_empty());
        assert_eq!(app.focused_pane, Some(p2));
        assert!(matches!(
            app.active_workspace().container(nested),
            Some(Container::Tabbed { active: 1, .. })
        ));

        // 右键标题子项先切 active，再围绕该 Pane 打开现有 SessionContext 菜单。
        let first_item = items.iter().find(|(_, cid, idx)| *cid == nested && *idx == 0).unwrap().0;
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Right),
            column: first_item.x + 1,
            row: first_item.y,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(app.focused_pane, Some(p1));
        assert!(matches!(app.menu.as_ref(), Some(OpenMenu { kind: MenuKind::SessionContext, .. })));
        assert_eq!(app.menu_target_pane, Some(p1));
        app.close_menu();

        // 新窗口 intent：嵌套 Tabbed 正/反向循环，始终更新 active 与焦点。
        let actions = app.handle_key(alt_key(']'));
        assert!(actions.is_empty());
        assert_eq!(app.focused_pane, Some(p2));
        assert!(matches!(
            app.active_workspace().container(nested),
            Some(Container::Tabbed { active: 1, .. })
        ));
        let _ = app.handle_key(alt_key('['));
        assert_eq!(app.focused_pane, Some(p1));
        assert!(matches!(
            app.active_workspace().container(nested),
            Some(Container::Tabbed { active: 0, .. })
        ));
        let _ = app.handle_key(alt_key('['));
        assert_eq!(app.focused_pane, Some(p2), "反向应回绕到最后一个子项");

        // 根 Tabbed 复用同一 intent；命令模式裸 [ / ] 仍走 NextSession/PrevSession。
        let mut root_app = workspace_app_two_hosts();
        let id1 = root_app.create_session_record(root_app.hosts[0].clone());
        let rp1 = root_app.pane_for_session(id1).unwrap();
        let id2 = root_app.create_session_record(root_app.hosts[1].clone());
        let rp2 = root_app.pane_for_session(id2).unwrap();
        root_app.focus_pane(rp1, false);
        assert_eq!(root_app.active_workspace().root_active_tab(), Some(0));
        let _ = root_app.handle_key(alt_key(']'));
        assert_eq!(root_app.active_workspace().root_active_tab(), Some(1));
        assert_eq!(root_app.focused_pane, Some(rp2));
        assert_eq!(root_app.active_session().map(|rec| rec.id), Some(id2));
        let actions = root_app.handle_key(ch(']'));
        assert!(matches!(actions.as_slice(), [Action::NextSession]), "{actions:?}");
    }

    #[test]
    fn workspace_close_menu_confirmation_empty_active_and_no_auto_reclaim() {
        let mut app = workspace_app_two_hosts();
        let id1 = app.create_session_record(app.hosts[0].clone());
        let p1 = app.pane_for_session(id1).unwrap();
        app.switch_workspace(2);
        let id2 = app.create_session_record(app.hosts[1].clone());
        let p2 = app.pane_for_session(id2).unwrap();
        app.switch_workspace(1);

        let _ = render_lines_for_test(&mut app, 120, 30);
        let chip2 = app.layout.workspace_chips.iter().find(|(_, id)| *id == 2).unwrap().0;
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Right),
            column: chip2.x + 1,
            row: chip2.y,
            modifiers: KeyModifiers::NONE,
        });
        assert!(matches!(app.menu.as_ref(), Some(OpenMenu { kind: MenuKind::WorkspaceContext, .. })));
        assert_eq!(app.menu_target_workspace, Some(2));
        let _ = render_lines_for_test(&mut app, 120, 30);
        let close_item = app.layout.menu_items.iter().find(|(_, idx)| *idx == 1).unwrap().0;
        let actions = app.handle_mouse(mouse_event(
            MouseEventKind::Down(MouseButton::Left),
            close_item.x + 1,
            close_item.y,
        ));
        assert!(actions.is_empty());
        assert!(app.workspaces.workspace(2).is_some());
        match app.modal.as_ref() {
            Some(Modal::Confirm(confirm)) => match &confirm.action {
                ConfirmAction::CloseWorkspace { workspace, panes, sessions } => {
                    assert_eq!(*workspace, 2);
                    assert_eq!(panes, &vec![p2]);
                    assert_eq!(sessions, &vec![id2]);
                    assert!(confirm.message.contains("1 个 Pane") && confirm.message.contains("1 个会话"));
                }
                other => panic!("工作区关闭确认动作不符：{other:?}"),
            },
            other => panic!("关闭非空工作区应先确认：{other:?}"),
        }

        // 取消不变。
        app.handle_key(key(KeyCode::Esc));
        assert!(app.modal.is_none());
        assert!(app.workspaces.workspace(2).is_some());
        assert_eq!(app.workspaces.workspace(2).unwrap().panes.len(), 1);

        // Ctrl+左键是外层终端截走右键时的等价入口。
        let actions = app.handle_mouse_at(
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: chip2.x + 1,
                row: chip2.y,
                modifiers: KeyModifiers::CONTROL,
            },
            Instant::now(),
        );
        assert!(actions.is_empty());
        assert!(matches!(app.menu.as_ref(), Some(OpenMenu { kind: MenuKind::WorkspaceContext, .. })));
        assert_eq!(app.menu_target_workspace, Some(2));
        app.close_menu();

        // 再次请求并确认：返回 ConfirmAction，主循环统一清理路径或同步兜底后移除。
        assert!(app.request_close_workspace(2).is_empty());
        assert!(matches!(app.modal, Some(Modal::Confirm(_))));
        let actions = app.handle_key(key(KeyCode::Enter));
        let confirmed = match actions.as_slice() {
            [Action::ConfirmAction(ConfirmAction::CloseWorkspace { workspace, panes, sessions })] => {
                assert_eq!(*workspace, 2);
                assert_eq!(panes, &vec![p2]);
                assert_eq!(sessions, &vec![id2]);
                true
            }
            _ => false,
        };
        assert!(confirmed, "确认应返回 CloseWorkspace 动作：{actions:?}");
        assert!(app.modal.is_none());

        app.sftp_runtimes.insert(id2, SftpRuntime::for_test(id2, "/home/user", Vec::new()));
        assert!(app.close_workspace_now(2));
        assert!(app.workspaces.workspace(2).is_none());
        assert_eq!(app.workspaces.active, 1);
        assert_eq!(app.focused_pane, Some(p1));
        assert_eq!(app.active_session().map(|rec| rec.id), Some(id1));
        assert!(app.record_by_id(id2).is_none());
        assert!(!app.sftp_runtimes.contains_key(&id2));
        assert!(!app.sftp_resume_cwd.contains_key(&id2));
        assert!(app.status.as_ref().is_some_and(|status| status.text.contains("已关闭")));

        // 空的活动工作区直接关闭并切到相邻现存区；空且非活动工作区不自动回收。
        let mut empty = workspace_app_two_hosts();
        let _ = empty.create_session_record(empty.hosts[0].clone());
        empty.switch_workspace(2);
        assert!(empty.active_workspace().is_empty());
        assert!(empty.request_close_workspace(2).is_empty());
        assert!(empty.modal.is_none(), "空工作区不应弹确认");
        assert!(empty.workspaces.workspace(2).is_none());
        assert_eq!(empty.workspaces.active, 1);

        empty.switch_workspace(3);
        empty.switch_workspace(1);
        assert!(empty.workspaces.workspace(3).is_some(), "空且非活动工作区不得自动回收");
        assert!(empty.request_close_workspace(3).is_empty());
        assert!(empty.workspaces.workspace(3).is_none());
        assert_eq!(empty.workspaces.active, 1);
        assert!(empty.request_close_workspace(1).is_empty());
        assert!(empty.workspaces.workspace(1).is_some(), "至少保留最后一个工作区");
    }

    #[test]
    fn workspace_active_connection_marker_counts_only_connecting_or_live_states() {
        let mut app = workspace_app_two_hosts();
        app.switch_workspace(2);
        let id = app.create_session_record(app.hosts[1].clone());
        for state in [SessionState::Connected, SessionState::Authenticating, SessionState::Reconnecting] {
            app.record_by_id_mut(id).unwrap().state = state;
            assert!(app.workspace_has_active_connection(2), "{state:?} 应显示活动连接标记");
        }
        for state in [SessionState::Pending, SessionState::Disconnected, SessionState::Failed] {
            app.record_by_id_mut(id).unwrap().state = state;
            assert!(!app.workspace_has_active_connection(2), "{state:?} 不应显示活动连接标记");
        }
        app.switch_workspace(1);
        assert!(!app.workspace_has_active_connection(1));
    }

    // ---- 批次 C：弹窗光标、滚轮、选区增强、ZOOM/容器焦点与帮助搜索 ----

    #[test]
    fn input_cursor_editing_handles_utf8_masking_and_master_password_two_stage() {
        assert_eq!(input_char_len("a中b"), 3);
        let mut input = "a中b".to_string();
        let mut cursor = 2;
        backspace_input(&mut input, &mut cursor);
        assert_eq!((input.as_str(), cursor), ("ab", 1));
        insert_input_char(&mut input, &mut cursor, '文');
        assert_eq!((input.as_str(), cursor), ("a文b", 2));
        assert_eq!(input_cursor_for_column("a中b", 0, false), 0);
        assert_eq!(input_cursor_for_column("a中b", 1, false), 1);
        assert_eq!(input_cursor_for_column("a中b", 2, false), 2);
        assert_eq!(input_cursor_for_column("a中b", 3, false), 2);
        assert_eq!(input_cursor_for_column("a中b", 99, false), 3);
        assert_eq!(input_cursor_for_column("密码ab", 2, true), 2);
        assert_eq!(render_input_with_cursor("密码", 1, true), "*▏*");
        assert!(!render_input_with_cursor("密码", 0, true).contains("密"));

        // 掩码渲染与鼠标光标绝不能泄露真实秘密；测试值一次性随机且不打印。
        let secret = format!("{}密", rand::random::<u64>());
        let make_app = app;
        let mut app = make_app();
        let secret_len = input_char_len(&secret);
        app.modal = Some(Modal::MasterPassword(MasterPasswordModal {
            input: secret.clone(),
            cursor: 0,
            error: None,
            confirm: false,
        }));
        let rendered = render_lines_for_test(&mut app, 100, 30).join("\n");
        assert!(!rendered.contains(&secret), "主密码掩码渲染泄漏明文");
        assert!(rendered.contains(INPUT_CURSOR_MARKER), "掩码输入应显示光标标记");
        assert!(rendered.contains('*'), "主密码输入应显示 * 掩码");

        app.handle_key(key(KeyCode::End));
        assert!(matches!(
            app.modal.as_ref(),
            Some(Modal::MasterPassword(m)) if m.cursor == secret_len
        ));
        app.handle_key(key(KeyCode::Left));
        assert!(matches!(
            app.modal.as_ref(),
            Some(Modal::MasterPassword(m)) if m.cursor + 1 == secret_len
        ));
        app.handle_key(key(KeyCode::Home));
        assert!(matches!(app.modal.as_ref(), Some(Modal::MasterPassword(m)) if m.cursor == 0));
        app.handle_key(ch('x'));
        assert!(
            matches!(app.modal.as_ref(), Some(Modal::MasterPassword(m)) if m.cursor == 1 && m.input.starts_with('x'))
        );
        app.handle_key(key(KeyCode::Backspace));
        assert!(
            matches!(app.modal.as_ref(), Some(Modal::MasterPassword(m)) if m.cursor == 0 && m.input == secret)
        );

        // confirm 二阶段流程保持不变：第一次 Enter 只进入确认阶段并清空输入。
        let first = app.handle_key(key(KeyCode::Enter));
        assert!(first.is_empty(), "主密码确认第一段不应提交：{first:?}");
        assert!(
            matches!(app.modal.as_ref(), Some(Modal::MasterPassword(m)) if m.confirm && m.input.is_empty())
        );
        app.handle_key(ch('z'));
        let second = app.handle_key(key(KeyCode::Enter));
        assert!(
            matches!(second.as_slice(), [Action::SubmitMasterPassword { password, confirm: true }] if password == "z"),
            "主密码第二段应提交确认值：{second:?}"
        );

        // TextInput 光标编辑（UTF-8、Home/End/Left/Right/插入/退格）。
        let mut app = make_app();
        app.modal = Some(Modal::TextInput(TextInputModal {
            title: "输入".into(),
            hint: "提示".into(),
            input: "a中b".into(),
            cursor: 0,
            target: TextTarget::SftpMkdir { session: 3 },
            error: None,
        }));
        app.handle_key(key(KeyCode::Right));
        app.handle_key(ch('x'));
        assert!(
            matches!(app.modal.as_ref(), Some(Modal::TextInput(t)) if t.input == "ax中b" && t.cursor == 2)
        );
        app.handle_key(key(KeyCode::Backspace));
        assert!(
            matches!(app.modal.as_ref(), Some(Modal::TextInput(t)) if t.input == "a中b" && t.cursor == 1)
        );
        app.handle_key(key(KeyCode::End));
        assert!(matches!(app.modal.as_ref(), Some(Modal::TextInput(t)) if t.cursor == 3));
        app.handle_key(key(KeyCode::Left));
        assert!(matches!(app.modal.as_ref(), Some(Modal::TextInput(t)) if t.cursor == 2));
        app.handle_key(key(KeyCode::Home));
        assert!(matches!(app.modal.as_ref(), Some(Modal::TextInput(t)) if t.cursor == 0));
    }

    fn modal_wheel_position(modal: &Modal, help_scroll: usize) -> usize {
        match modal {
            Modal::HostPicker(m) => m.selected,
            Modal::Credentials(m) => m.selected,
            Modal::LoginCredentialChooser(m) => m.selected,
            Modal::AuthRecovery(m) => m.selected,
            Modal::HostEditor(m) => m.field,
            Modal::CredentialManager(m) => m.selected,
            Modal::CredentialEditor(m) => m.field,
            Modal::CredentialChooser(m) => m.selected,
            Modal::CredentialEditChooser(m) => m.selected,
            Modal::CredentialPair(m) => m.selected,
            Modal::GroupManager(m) => m.selected,
            Modal::GroupNameEditor(m) => m.field,
            Modal::GroupChooser(m) => m.selected,
            Modal::GroupAssign(m) => m.selected,
            Modal::ColorPicker(m) => m.selected,
            Modal::Settings(m) => m.selected,
            Modal::JumpChooser(m) => m.selected,
            Modal::ProxyAuth(m) => m.field,
            Modal::PortForward(m) => m.selected,
            Modal::PortForwardEditor(m) => m.field,
            Modal::ForwardHostChooser(m) => m.selected,
            Modal::UrlChooser(m) => m.selected,
            Modal::Snippets(m) => m.selected,
            Modal::SnippetEditor(m) => m.field,
            Modal::HostKeyConfirm(m) => m.selected.min(1),
            Modal::ChangeMasterPassword(m) => m.field,
            Modal::ExportConfig(m) => m.field,
            Modal::ImportConfig(m) => m.field,
            Modal::LocalBrowser(m) => m.selected,
            Modal::Help | Modal::QuickHelp => help_scroll,
            _ => usize::MAX,
        }
    }

    #[test]
    fn modal_wheel_coverage_matrix_moves_lists_fields_and_help_without_terminal_scroll() {
        let mut app = app_with_searchable_term(&["one", "two", "three"]);
        app.config.groups.insert("g1".into(), crate::config::GroupConfig::default());
        app.config.groups.insert("g2".into(), crate::config::GroupConfig::default());
        app.config.snippets = vec![Snippet::new("s1", "a"), Snippet::new("s2", "b")];
        app.forwards.rules = vec![PortForwardRule::default(), PortForwardRule::default()];
        app.sessions[0].term.scroll_display(2);
        let terminal_offset = app.sessions[0].term.display_offset();

        let host_editor = || Box::new(HostEditorModal::for_new_host("u"));
        let forward_editor = || {
            Box::new(PortForwardEditorModal {
                draft: ForwardDraft {
                    id: String::new(),
                    name: String::new(),
                    host_id: String::new(),
                    kind: ForwardKind::Local,
                    bind_addr: String::new(),
                    bind_port: String::new(),
                    target_host: String::new(),
                    target_port: String::new(),
                    auto_start: false,
                },
                field: 0,
                editing: false,
                is_new: true,
                error: None,
            })
        };
        let (reply, _rx) = tokio::sync::oneshot::channel();
        let request = CredentialRequest {
            request_id: 1,
            session_id: 1,
            attempt: 1,
            role: Role::Target,
            host_label: "alpha".into(),
            kind: CredentialKind::Password,
            username_hint: None,
            reply,
        };
        let credential_item =
            |id: &str| CredentialItem { id: id.into(), label: id.into(), source: CredentialSource::Manual };
        let pairing_item = |id: &str| PairingItem {
            id: id.into(),
            label: id.into(),
            checked: false,
            valid: true,
            has_password: true,
            has_key_passphrase: false,
        };
        let chooser_item =
            |label: &str| CredentialChooserItem { label: label.into(), choice: CredentialChoice::None };
        let local_entry = |name: &str| LocalEntry {
            name: name.into(),
            path: PathBuf::from(name),
            is_dir: false,
            is_symlink: false,
            size: 0,
        };

        let cases: Vec<(&str, Modal, usize)> = vec![
            (
                "HostPicker",
                Modal::HostPicker(HostPickerModal {
                    placement: PanePlacement::NewTab,
                    selected: 0,
                    filter: FilterState::default(),
                    error: None,
                }),
                1,
            ),
            (
                "Credentials",
                Modal::Credentials(CredentialsModal {
                    title: "c".into(),
                    items: vec![credential_item("a"), credential_item("b")],
                    selected: 0,
                    target: CredentialTarget::ShellPrompt { session: 1 },
                }),
                1,
            ),
            (
                "LoginCredentialChooser",
                Modal::LoginCredentialChooser(LoginCredentialChooserModal {
                    origin: ConnectionOrigin::New { host_id: "h1".into(), placement: PanePlacement::NewTab },
                    host_id: "h1".into(),
                    host_label: "alpha".into(),
                    title: "c".into(),
                    items: vec![
                        LoginCredentialItem {
                            credential_id: Some("a".into()),
                            label: "a".into(),
                            has_password: true,
                            has_key_passphrase: false,
                            current: false,
                        },
                        LoginCredentialItem {
                            credential_id: Some("b".into()),
                            label: "b".into(),
                            has_password: true,
                            has_key_passphrase: false,
                            current: false,
                        },
                    ],
                    selected: 0,
                    include_manual: false,
                }),
                1,
            ),
            (
                "AuthRecovery",
                Modal::AuthRecovery(AuthRecoveryModal {
                    session_id: 1,
                    slot: crate::session::CredentialSlot::target("h1", "alpha", CredentialKind::Password),
                    kind: AuthRejectKind::Password,
                    selected: 0,
                }),
                2,
            ),
            (
                "CredentialManager",
                Modal::CredentialManager(CredentialManagerModal {
                    entries: vec![
                        CredentialRow {
                            id: "a".into(),
                            name: "a".into(),
                            username: "u".into(),
                            has_password: true,
                            has_key_passphrase: false,
                            ref_count: 0,
                        },
                        CredentialRow {
                            id: "b".into(),
                            name: "b".into(),
                            username: "u".into(),
                            has_password: true,
                            has_key_passphrase: false,
                            ref_count: 0,
                        },
                    ],
                    selected: 0,
                    ..Default::default()
                }),
                1,
            ),
            (
                "CredentialChooser",
                Modal::CredentialChooser(CredentialChooserModal {
                    host_editor: host_editor(),
                    items: vec![chooser_item("a"), chooser_item("b")],
                    selected: 0,
                    proxy_mode: false,
                }),
                1,
            ),
            (
                "CredentialEditChooser",
                Modal::CredentialEditChooser(CredentialEditChooserModal {
                    host_id: "h1".into(),
                    host_label: "alpha".into(),
                    items: vec![credential_item("a"), credential_item("b")],
                    selected: 0,
                }),
                1,
            ),
            (
                "CredentialPair",
                Modal::CredentialPair(CredentialPairModal {
                    host_editor: host_editor(),
                    items: vec![pairing_item("a"), pairing_item("b")],
                    selected: 0,
                    error: None,
                }),
                1,
            ),
            (
                "GroupManager",
                Modal::GroupManager(GroupManagerModal { selected: 0, error: None, return_host_editor: None }),
                1,
            ),
            (
                "GroupChooser",
                Modal::GroupChooser(GroupChooserModal {
                    host_editor: host_editor(),
                    items: vec![
                        GroupChooserItem { label: "a".into(), color: None, choice: GroupChoice::None },
                        GroupChooserItem { label: "b".into(), color: None, choice: GroupChoice::None },
                    ],
                    selected: 0,
                }),
                1,
            ),
            (
                "GroupAssign",
                Modal::GroupAssign(GroupAssignModal {
                    group: "g1".into(),
                    selected: 0,
                    checked: vec![false, false],
                    error: None,
                }),
                1,
            ),
            (
                "ColorPicker",
                Modal::ColorPicker(ColorPickerModal {
                    target: ColorPickerTarget::Group("g1".into()),
                    items: vec![
                        ColorPickerItem { label: "a".into(), swatch: None, value: ColorPickerValue::Follow },
                        ColorPickerItem { label: "b".into(), swatch: None, value: ColorPickerValue::None },
                    ],
                    selected: 0,
                    custom_active: false,
                    custom_input: String::new(),
                    error: None,
                }),
                1,
            ),
            (
                "JumpChooser",
                Modal::JumpChooser(JumpChooserModal {
                    host_editor: host_editor(),
                    items: vec![
                        JumpChooserItem { label: "a".into(), host_id: None },
                        JumpChooserItem { label: "b".into(), host_id: Some("h2".into()) },
                    ],
                    selected: 0,
                }),
                1,
            ),
            (
                "HostKeyConfirm",
                Modal::HostKeyConfirm(HostKeyConfirmModal {
                    session_id: 1,
                    attempt: 1,
                    role: Role::Target,
                    host: "h".into(),
                    port: 22,
                    expected: "old".into(),
                    actual: "new".into(),
                    label: "alpha".into(),
                    selected: 0,
                    error: None,
                }),
                1,
            ),
            ("PortForward", Modal::PortForward(PortForwardModal { selected: 0, error: None }), 1),
            (
                "ForwardHostChooser",
                Modal::ForwardHostChooser(ForwardHostChooserModal { editor: forward_editor(), selected: 0 }),
                1,
            ),
            (
                "UrlChooser",
                Modal::UrlChooser(UrlChooserModal {
                    urls: vec!["http://a".into(), "http://b".into()],
                    selected: 0,
                }),
                1,
            ),
            ("Snippets", Modal::Snippets(SnippetsModal { selected: 0, error: None }), 1),
            (
                "LocalBrowser",
                Modal::LocalBrowser(LocalBrowserModal {
                    session: 1,
                    remote_dir: "/".into(),
                    cwd: PathBuf::from("/"),
                    entries: vec![local_entry("a"), local_entry("b")],
                    selected: 0,
                    show_hidden: false,
                    filter: FilterState::default(),
                    path_editing: false,
                    path_input: String::new(),
                    error: None,
                    notice: None,
                    last_click: None,
                }),
                1,
            ),
            ("HostEditor", Modal::HostEditor(HostEditorModal::for_new_host("u")), 14),
            (
                "CredentialEditor",
                Modal::CredentialEditor(CredentialEditorModal {
                    id: None,
                    name: String::new(),
                    username: String::new(),
                    password: String::new(),
                    key_passphrase: String::new(),
                    clear_password: false,
                    clear_key_passphrase: false,
                    field: 0,
                    editing: false,
                    error: None,
                    return_to: CredentialReturn::Close,
                }),
                3,
            ),
            ("PortForwardEditor", Modal::PortForwardEditor(*forward_editor()), 7),
            (
                "SnippetEditor",
                Modal::SnippetEditor(SnippetEditorModal {
                    index: None,
                    name: String::new(),
                    payload: String::new(),
                    send_newline: true,
                    field: 0,
                    editing: false,
                    error: None,
                }),
                2,
            ),
            ("ChangeMasterPassword", Modal::ChangeMasterPassword(ChangeMasterPasswordModal::default()), 2),
            ("ExportConfig", Modal::ExportConfig(ExportConfigModal::new(String::new(), None)), 2),
            ("ImportConfig", Modal::ImportConfig(ImportConfigModal::new()), 1),
            (
                "ProxyAuth",
                Modal::ProxyAuth(ProxyAuthModal {
                    request,
                    username: String::new(),
                    password: String::new(),
                    field: 0,
                    error: None,
                }),
                1,
            ),
            (
                "Settings",
                Modal::Settings(SettingsModal {
                    category: 3,
                    selected: 0,
                    editing: false,
                    input: String::new(),
                    error: None,
                }),
                3,
            ),
            ("Help", Modal::Help, 10),
            ("QuickHelp", Modal::QuickHelp, 10),
        ];

        for (name, modal, max) in cases {
            app.modal = Some(modal);
            app.help_scroll = 0;
            app.help_max_scroll = 10;
            assert!(!app.apply_modal_wheel(WheelDirection::Up, 1), "{name}: 顶部边界应钳制且不报告移动");
            assert_eq!(modal_wheel_position(app.modal.as_ref().unwrap(), app.help_scroll), 0, "{name}");
            assert!(app.apply_modal_wheel(WheelDirection::Down, 1), "{name}: 向下应移动");
            assert_eq!(modal_wheel_position(app.modal.as_ref().unwrap(), app.help_scroll), 1, "{name}");
            if max > 1 {
                assert!(app.apply_modal_wheel(WheelDirection::Down, 100), "{name}: 应移动到末端");
                assert_eq!(
                    modal_wheel_position(app.modal.as_ref().unwrap(), app.help_scroll),
                    max,
                    "{name}: 末端索引"
                );
            } else {
                assert!(!app.apply_modal_wheel(WheelDirection::Down, 100), "{name}: 单步末端应钳制");
            }
            assert!(!app.apply_modal_wheel(WheelDirection::Down, 1), "{name}: 底部边界应钳制");
            assert!(app.apply_modal_wheel(WheelDirection::Up, 100), "{name}: 应回到顶部");
            assert_eq!(modal_wheel_position(app.modal.as_ref().unwrap(), app.help_scroll), 0, "{name}");
            assert_eq!(
                app.sessions[0].term.display_offset(),
                terminal_offset,
                "{name}: 模态滚轮不应滚动底层终端"
            );
        }

        // Settings 编辑中滚轮不移动；无列表/无字段弹窗返回 false。
        app.modal = Some(Modal::Settings(SettingsModal {
            category: 3,
            selected: 1,
            editing: true,
            input: "x".into(),
            error: None,
        }));
        assert!(!app.apply_modal_wheel(WheelDirection::Down, 1));
        assert!(matches!(app.modal.as_ref(), Some(Modal::Settings(s)) if s.selected == 1));
        for modal in [
            Modal::MasterPassword(MasterPasswordModal {
                input: String::new(),
                cursor: 0,
                error: None,
                confirm: false,
            }),
            Modal::Confirm(ConfirmModal { message: "m".into(), action: ConfirmAction::Quit }),
        ] {
            app.modal = Some(modal);
            assert!(!app.apply_modal_wheel(WheelDirection::Down, 1));
        }

        // 实际滚轮事件在模态打开时也不会穿透终端。
        app.modal = Some(Modal::HostPicker(HostPickerModal {
            placement: PanePlacement::NewTab,
            selected: 0,
            filter: FilterState::default(),
            error: None,
        }));
        let t = Instant::now();
        app.sessions[0].term.scroll_display(5);
        let offset = app.sessions[0].term.display_offset();
        let wheel = scroll_event(MouseEventKind::ScrollDown, 5, 5);
        app.handle_mouse_at(wheel, t);
        app.handle_mouse_at(wheel, t + Duration::from_millis(10));
        assert!(app.poll_wheel(t + Duration::from_millis(155)));
        assert!(matches!(app.modal.as_ref(), Some(Modal::HostPicker(p)) if p.selected == 1));
        assert_eq!(app.sessions[0].term.display_offset(), offset, "模态滚轮事件不得穿透终端");
    }

    #[test]
    fn esc_cancels_drag_selection_and_split_drag_without_remote_actions() {
        // 终端拖选中的 Esc：清选区并消费，不退终端模式、不产生远端动作。
        let mut app = app_with_searchable_term(&["line0", "line1", "line2", "line3"]);
        app.mode = Mode::Terminal;
        let _ = render_lines_for_test(&mut app, 100, 24);
        let area = app.terminal_content_rect().unwrap();
        let t = Instant::now();
        let down = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: area.x + 1,
            row: area.y,
            modifiers: KeyModifiers::NONE,
        };
        let drag = MouseEvent { kind: MouseEventKind::Drag(MouseButton::Left), ..down };
        let drag = MouseEvent { column: area.x + 3, row: area.y + 1, ..drag };
        app.handle_mouse_at(down, t);
        app.handle_mouse_at(drag, t + Duration::from_millis(10));
        assert!(app.mouse_anchor.is_some());
        assert!(app.active_session().unwrap().term.selection_text().is_some());
        let actions = app.handle_key(key(KeyCode::Esc));
        assert!(actions.is_empty(), "取消拖选 Esc 不应发给远端：{actions:?}");
        assert_eq!(app.mode, Mode::Terminal, "取消拖选不得退出终端模式");
        assert!(app.mouse_anchor.is_none());
        assert!(app.active_session().unwrap().term.selection_text().is_none());
        assert!(app.status.as_ref().is_some_and(|s| s.text.contains("已取消拖选")));
        // 没有拖动时 Esc 行为保持原样：退出终端模式。
        let actions = app.handle_key(key(KeyCode::Esc));
        assert!(actions.is_empty());
        assert_eq!(app.mode, Mode::Command);

        // 分割拖动中的 Esc：恢复原比例并消费，不退终端模式。
        let mut split_app = workspace_app_two_hosts();
        let id1 = split_app.create_session_record(split_app.hosts[0].clone());
        let p1 = split_app.pane_for_session(id1).unwrap();
        split_app.create_session_record_with_placement(
            split_app.hosts[1].clone(),
            Some(PanePlacement::Split { target: p1, orient: Orient::Horizontal }),
        );
        split_app.mode = Mode::Terminal;
        let _ = render_lines_for_test(&mut split_app, 120, 30);
        let (sep, cid, _) = split_app.layout.split_handles[0];
        let original = match split_app.active_workspace().container(cid) {
            Some(Container::Split { ratio, .. }) => *ratio,
            other => panic!("{other:?}"),
        };
        let t = Instant::now();
        let down = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: sep.x,
            row: sep.y,
            modifiers: KeyModifiers::NONE,
        };
        let drag = MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: sep.x + 12,
            row: sep.y,
            modifiers: KeyModifiers::NONE,
        };
        split_app.handle_mouse_at(down, t);
        split_app.handle_mouse_at(drag, t + Duration::from_millis(10));
        let changed = match split_app.active_workspace().container(cid) {
            Some(Container::Split { ratio, .. }) => *ratio,
            other => panic!("{other:?}"),
        };
        assert!((changed - original).abs() > 0.01, "拖动应改变比例");
        let actions = split_app.handle_key(key(KeyCode::Esc));
        assert!(actions.is_empty(), "取消分割拖动 Esc 不应发给远端：{actions:?}");
        assert_eq!(split_app.mode, Mode::Terminal);
        assert!(split_app.split_drag.is_none());
        assert!(matches!(
            split_app.active_workspace().container(cid),
            Some(Container::Split { ratio, .. }) if (*ratio - original).abs() < 1e-6
        ));
        assert!(split_app.status.as_ref().is_some_and(|s| s.text.contains("已取消调整大小")));
    }

    #[test]
    fn drag_edge_autoscroll_extends_selection_and_stops_inside() {
        let lines: Vec<String> = (0..60).map(|i| format!("row{i:02} alpha beta")).collect();
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let mut app = app_with_searchable_term(&refs);
        app.focus = Focus::Terminal;
        let _ = render_lines_for_test(&mut app, 100, 24);
        let area = app.terminal_content_rect().unwrap();
        assert!(area.y > 0 && area.height > 2);

        let t = Instant::now();
        let down = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: area.x + 2,
            row: area.y,
            modifiers: KeyModifiers::NONE,
        };
        app.handle_mouse_at(down, t);
        // 拖到终端上边缘之外：事件循环 tick 自动向上滚 2 行并重算终点。
        let outside_drag = MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: area.x + 2,
            row: area.y.saturating_sub(1),
            modifiers: KeyModifiers::NONE,
        };
        app.handle_mouse_at(outside_drag, t + Duration::from_millis(10));
        let before = app.active_session().unwrap().term.selection_text().unwrap_or_default();
        let before_len = before.chars().count();
        assert!(app.poll_drag_autoscroll(t + Duration::from_millis(20)));
        assert_eq!(app.active_session().unwrap().term.display_offset(), DRAG_AUTOSCROLL_LINES as usize);
        let after = app.active_session().unwrap().term.selection_text().unwrap_or_default();
        assert!(after.chars().count() > before_len, "边缘自动滚动应扩展选区：{before:?} -> {after:?}");
        assert!(after.contains("row"), "选区应包含滚动后的历史文本");

        // 拖回终端内部后停止自动滚动。
        let inside_drag = MouseEvent { row: area.y + 1, ..outside_drag };
        app.handle_mouse_at(inside_drag, t + Duration::from_millis(30));
        let offset = app.active_session().unwrap().term.display_offset();
        assert!(!app.poll_drag_autoscroll(t + Duration::from_millis(40)));
        assert_eq!(app.active_session().unwrap().term.display_offset(), offset);

        // 已到历史顶部时继续越界滚动应被底层边界钳制，不 panic。
        app.active_session_mut().unwrap().term.scroll_display(100_000);
        let top_offset = app.active_session().unwrap().term.display_offset();
        app.handle_mouse_at(outside_drag, t + Duration::from_millis(50));
        let _ = app.poll_drag_autoscroll(t + Duration::from_millis(60));
        assert_eq!(app.active_session().unwrap().term.display_offset(), top_offset);
    }

    #[test]
    fn lost_up_timeout_and_focus_lost_finish_selection_and_split_drags() {
        let lines: Vec<String> = (0..30).map(|i| format!("line{i:02} text")).collect();
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let mut app = app_with_searchable_term(&refs);
        let _ = render_lines_for_test(&mut app, 100, 24);
        let area = app.terminal_content_rect().unwrap();
        let t = Instant::now();
        let down = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: area.x + 1,
            row: area.y,
            modifiers: KeyModifiers::NONE,
        };
        let drag = MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: area.x + 4,
            row: area.y + 1,
            modifiers: KeyModifiers::NONE,
        };
        app.handle_mouse_at(down, t);
        app.handle_mouse_at(drag, t + Duration::from_millis(10));
        let selected = app.active_session().unwrap().term.selection_text().unwrap_or_default();
        assert!(!selected.is_empty());
        assert!(app.poll_drag_autoscroll(t + Duration::from_millis(10) + MOUSE_DRAG_FALLBACK_TIMEOUT));
        assert!(app.mouse_anchor.is_none(), "超时应清理拖拽状态");
        assert_eq!(
            app.active_session().unwrap().term.selection_text().as_deref(),
            Some(selected.as_str()),
            "超时应保留选区文本"
        );
        assert!(app.status.as_ref().is_some_and(|s| s.text.contains("鼠标拖动超时")));

        // FocusLost：立即结束拖选并保留选区文本。
        app.handle_mouse_at(down, t + Duration::from_secs(3));
        app.handle_mouse_at(drag, t + Duration::from_secs(3) + Duration::from_millis(10));
        let selected = app.active_session().unwrap().term.selection_text().unwrap_or_default();
        let _ = app.handle_event(Event::FocusLost);
        assert!(app.mouse_anchor.is_none());
        assert_eq!(app.active_session().unwrap().term.selection_text().as_deref(), Some(selected.as_str()));

        // 分割拖动：超时和 FocusLost 均恢复拖动前比例。
        let build_split = || {
            let mut a = workspace_app_two_hosts();
            let id = a.create_session_record(a.hosts[0].clone());
            let p = a.pane_for_session(id).unwrap();
            a.create_session_record_with_placement(
                a.hosts[1].clone(),
                Some(PanePlacement::Split { target: p, orient: Orient::Horizontal }),
            );
            let _ = render_lines_for_test(&mut a, 120, 30);
            let (sep, cid, _) = a.layout.split_handles[0];
            let ratio = match a.active_workspace().container(cid) {
                Some(Container::Split { ratio, .. }) => *ratio,
                other => panic!("{other:?}"),
            };
            (a, sep, cid, ratio)
        };
        let (mut timeout_app, sep, cid, original) = build_split();
        let t = Instant::now();
        let down = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: sep.x,
            row: sep.y,
            modifiers: KeyModifiers::NONE,
        };
        let drag = MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: sep.x + 12,
            row: sep.y,
            modifiers: KeyModifiers::NONE,
        };
        timeout_app.handle_mouse_at(down, t);
        timeout_app.handle_mouse_at(drag, t + Duration::from_millis(10));
        assert!(timeout_app.poll_drag_autoscroll(t + Duration::from_millis(10) + MOUSE_DRAG_FALLBACK_TIMEOUT));
        assert!(timeout_app.split_drag.is_none());
        assert!(matches!(
            timeout_app.active_workspace().container(cid),
            Some(Container::Split { ratio, .. }) if (*ratio - original).abs() < 1e-6
        ));
        assert!(timeout_app.status.as_ref().is_some_and(|s| s.text.contains("鼠标拖动超时")));

        let (mut focus_app, sep, cid, original) = build_split();
        let t = Instant::now();
        let down = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: sep.x,
            row: sep.y,
            modifiers: KeyModifiers::NONE,
        };
        let drag = MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: sep.x + 12,
            row: sep.y,
            modifiers: KeyModifiers::NONE,
        };
        focus_app.handle_mouse_at(down, t);
        focus_app.handle_mouse_at(drag, t + Duration::from_millis(10));
        let _ = focus_app.handle_event(Event::FocusLost);
        assert!(focus_app.split_drag.is_none());
        assert!(matches!(
            focus_app.active_workspace().container(cid),
            Some(Container::Split { ratio, .. }) if (*ratio - original).abs() < 1e-6
        ));
    }

    #[test]
    fn middle_click_emits_primary_paste_and_respects_modal_menu_boundaries() {
        struct PrimaryClipboard {
            value: Option<String>,
            calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        }
        impl ClipboardBackend for PrimaryClipboard {
            fn copy(&self, _text: &str) -> Result<(), crate::clipboard::ClipboardError> {
                Ok(())
            }
            fn paste(&self) -> Result<String, crate::clipboard::ClipboardError> {
                Ok(String::new())
            }
            fn paste_primary(&self) -> Result<String, crate::clipboard::ClipboardError> {
                self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(self.value.clone().unwrap_or_default())
            }
        }

        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let make_app = app;
        let mut app = make_app();
        app.clipboard =
            Box::new(PrimaryClipboard { value: Some("primary-payload".into()), calls: calls.clone() });
        app.layout.terminal = Rect::new(0, 0, 80, 20);
        let t = Instant::now();
        let middle = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Middle),
            column: 10,
            row: 5,
            modifiers: KeyModifiers::NONE,
        };
        let actions = app.handle_mouse_at(middle, t);
        assert!(matches!(actions.as_slice(), [Action::PastePrimary]), "{actions:?}");
        assert_eq!(app.focus, Focus::Terminal);
        let err = app.paste_from_primary().unwrap_err();
        assert!(err.contains("没有活动的会话"), "{err}");
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);

        // 空主选区：给出空剪贴板错误。
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut empty = make_app();
        empty.clipboard = Box::new(PrimaryClipboard { value: None, calls: calls.clone() });
        let err = empty.paste_from_primary().unwrap_err();
        assert!(err.contains("剪贴板是空的"), "{err}");
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);

        // 模态框打开时中键不穿透、不触发粘贴。
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut blocked = make_app();
        blocked.clipboard = Box::new(PrimaryClipboard { value: Some("x".into()), calls: calls.clone() });
        blocked.layout.terminal = Rect::new(0, 0, 80, 20);
        blocked.modal = Some(Modal::Confirm(ConfirmModal {
            message: "m".into(),
            action: ConfirmAction::DeleteHost("h1".into()),
        }));
        let actions = blocked.handle_mouse_at(middle, t);
        assert!(actions.is_empty());
        assert!(blocked.modal.is_some());
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);

        // 菜单打开时同样不穿透。
        blocked.modal = None;
        blocked.open_context_menu(MenuKind::HostContext, 5, 5);
        let actions = blocked.handle_mouse_at(middle, t);
        assert!(actions.is_empty());
        assert!(blocked.menu.is_some());
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[test]
    fn connected_terminal_double_click_selects_word_without_connect_action() {
        let mut app = app();
        let id = app.create_session_record(app.hosts[0].clone());
        app.record_by_id_mut(id).unwrap().term.feed("hello /tmp/foo.txt 中文测试\r\n".as_bytes());
        app.record_by_id_mut(id).unwrap().state = SessionState::Connected;
        app.focus = Focus::Terminal;
        let _ = render_lines_for_test(&mut app, 100, 24);
        let area = app.terminal_content_rect().unwrap();
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: area.x,
            row: area.y,
            modifiers: KeyModifiers::NONE,
        };
        let t = Instant::now();
        assert!(app.handle_mouse_at(click, t).is_empty());
        let actions = app.handle_mouse_at(click, t + Duration::from_millis(100));
        assert!(actions.is_empty(), "已连接会话双击选词不得触发占位页连接：{actions:?}");
        assert_eq!(app.active_session().unwrap().term.selection_text().as_deref(), Some("hello"));
        assert!(app.mouse_anchor.is_none());
        assert_eq!(app.sessions.len(), 1, "双击选词不得创建连接/会话");
    }

    #[test]
    fn zoom_badge_status_direction_exit_and_stale_target_cleanup() {
        let mut app = workspace_app_two_hosts();
        let id1 = app.create_session_record(app.hosts[0].clone());
        let p1 = app.pane_for_session(id1).unwrap();
        let id2 = app.create_session_record_with_placement(
            app.hosts[1].clone(),
            Some(PanePlacement::Split { target: p1, orient: Orient::Horizontal }),
        );
        let p2 = app.pane_for_session(id2).unwrap();
        app.focus_pane(p2, false);
        let _ = render_lines_for_test(&mut app, 120, 30);

        app.handle_key(alt_key('f'));
        assert_eq!(app.zoomed_pane, Some(p2));
        let buf = render_buffer_for_test(&mut app, 120, 30);
        let text = crate::ui::buffer_to_lines(&buf).join("\n");
        assert!(text.contains(" ZOOM "), "状态栏/徽标应显示 ZOOM：\n{text}");
        assert_eq!(app.layout.pane_rects.len(), 1, "最大化只渲染一个 Pane");
        assert_eq!(app.layout.pane_rects[0].0, p2);

        // 最大化下方向键先退出缩放并保留当前焦点，不再移动 Pane。
        let actions = app.handle_key(alt_key('h'));
        assert!(actions.is_empty());
        assert!(app.zoomed_pane.is_none());
        assert_eq!(app.focused_pane, Some(p2));
        assert_eq!(app.active_session().map(|r| r.id), Some(id2));
        assert!(app.status.as_ref().is_some_and(|s| s.text.contains("已退出最大化")));
        let text = crate::ui::buffer_to_lines(&render_buffer_for_test(&mut app, 120, 30)).join("\n");
        assert!(!text.contains(" ZOOM "), "退出缩放后不应残留 ZOOM 标记");

        // Mod+f 仍可切换；其他窗口键不清空既有错误状态，切工作区正确清理 zoom。
        app.handle_key(alt_key('f'));
        assert_eq!(app.zoomed_pane, Some(p2));
        app.set_status("保留错误状态", StatusKind::Error);
        app.handle_key(alt_key('n'));
        assert!(matches!(app.modal, Some(Modal::HostPicker(_))));
        assert!(app.status.as_ref().is_some_and(|s| s.text == "保留错误状态"));
        app.handle_key(key(KeyCode::Esc));
        app.set_status("保留错误状态", StatusKind::Error);
        app.handle_key(alt_key('2'));
        assert_eq!(app.workspaces.active, 2);
        assert!(app.zoomed_pane.is_none(), "切换工作区应清理 zoom");
        assert!(app.status.as_ref().is_some_and(|s| s.text == "保留错误状态"));

        // 失效的 zoom 目标自动清理。
        app.zoomed_pane = Some(PaneId(99_999));
        assert!(app.visible_zoom_pane().is_none());
        app.reconcile_active_session_focus();
        assert!(app.zoomed_pane.is_none());
    }

    #[test]
    fn container_focus_highlights_split_and_stacked_title_and_clears_on_leaf() {
        // Split 容器：分割线 glyph/样式与状态栏焦点字段同步变化。
        let mut app = workspace_app_two_hosts();
        let id1 = app.create_session_record(app.hosts[0].clone());
        let p1 = app.pane_for_session(id1).unwrap();
        let id2 = app.create_session_record_with_placement(
            app.hosts[1].clone(),
            Some(PanePlacement::Split { target: p1, orient: Orient::Horizontal }),
        );
        let p2 = app.pane_for_session(id2).unwrap();
        app.focus_pane(p2, false);
        let baseline_buf = render_buffer_for_test(&mut app, 120, 30);
        let (handle_rect, split_cid, _) = app.layout.split_handles[0];
        let baseline_cell = baseline_buf[(handle_rect.x, handle_rect.y)].clone();
        let compact = |text: &str| text.chars().filter(|ch| !ch.is_whitespace()).collect::<String>();
        let baseline_text = crate::ui::buffer_to_lines(&baseline_buf).join("\n");
        assert!(!compact(&baseline_text).contains("终端(容器)"), "非容器焦点不应显示容器标记");

        app.handle_key(alt_key('a'));
        assert!(
            matches!(app.active_workspace().focus, Some(FocusTarget::Container(cid)) if cid == split_cid)
        );
        let focused_buf = render_buffer_for_test(&mut app, 120, 30);
        let focused_cell = focused_buf[(handle_rect.x, handle_rect.y)].clone();
        let focused_text = crate::ui::buffer_to_lines(&focused_buf).join("\n");
        assert!(
            compact(&focused_text).contains("终端(容器)"),
            "渲染缓冲状态栏应显示容器焦点：\n{focused_text}"
        );
        assert_eq!(focused_cell.symbol(), "┃", "Split 容器焦点分割线应使用粗线");
        assert!(focused_cell.modifier.contains(ratatui::style::Modifier::BOLD));
        assert_ne!(baseline_cell.fg, focused_cell.fg, "焦点色应与普通分割线不同");

        // 再按 Mod+a 返回 active 叶子，容器高亮与状态标记消失。
        app.handle_key(alt_key('a'));
        assert!(matches!(app.active_workspace().focus, Some(FocusTarget::Pane(_))));
        let cleared_buf = render_buffer_for_test(&mut app, 120, 30);
        let cleared_cell = cleared_buf[(handle_rect.x, handle_rect.y)].clone();
        let cleared_text = crate::ui::buffer_to_lines(&cleared_buf).join("\n");
        assert_eq!(cleared_cell.symbol(), "│");
        assert!(!cleared_cell.modifier.contains(ratatui::style::Modifier::BOLD));
        assert!(!compact(&cleared_text).contains("终端(容器)"));

        // Tabbed/Stacked 容器：标题条在容器焦点时使用 focus 色/下划线，返回叶子后恢复。
        for kind in [LayoutKind::Tabbed, LayoutKind::Stacked] {
            let mut app = App::new(AppConfig::default(), None);
            let (p1, p2, nested) = {
                let ws = app.workspaces.active_workspace_mut();
                let first = ws.insert_tab(PaneRecord::new(PaneId(1), None, "one")).unwrap();
                let second = ws
                    .split_pane(first, PaneRecord::new(PaneId(2), None, "two"), Orient::Horizontal)
                    .unwrap();
                let nested = ws.node(ws.leaf_container(second).unwrap()).unwrap().parent.unwrap();
                assert!(ws.set_layout(nested, kind));
                ws.focus = Some(FocusTarget::Pane(first));
                (first, second, nested)
            };
            app.focused_pane = Some(p1);
            app.focus = Focus::Terminal;
            let baseline_buf = render_buffer_for_test(&mut app, 120, 30);
            let second_title = app
                .layout
                .stack_title_items
                .iter()
                .find(|(_, cid, idx)| *cid == nested && *idx == 1)
                .map(|(rect, _, _)| *rect)
                .expect("嵌套 Tabbed/Stacked 应有第二个标题项");
            let baseline_cell = baseline_buf[(second_title.x, second_title.y)].clone();

            app.handle_key(alt_key('a'));
            assert!(
                matches!(app.active_workspace().focus, Some(FocusTarget::Container(cid)) if cid == nested)
            );
            let focused_buf = render_buffer_for_test(&mut app, 120, 30);
            let focused_cell = focused_buf[(second_title.x, second_title.y)].clone();
            let focused_text = crate::ui::buffer_to_lines(&focused_buf).join("\n");
            assert!(compact(&focused_text).contains("终端(容器)"), "容器焦点状态栏缺失：\n{focused_text}");
            assert_ne!(baseline_cell.fg, focused_cell.fg, "{kind:?}: 标题条 focus 色应变化");
            assert!(
                focused_cell.modifier.contains(ratatui::style::Modifier::UNDERLINED)
                    || focused_cell.modifier.contains(ratatui::style::Modifier::BOLD),
                "{kind:?}: 容器焦点标题条应有加粗/下划线反馈"
            );

            app.handle_key(alt_key('a'));
            let cleared_buf = render_buffer_for_test(&mut app, 120, 30);
            let cleared_cell = cleared_buf[(second_title.x, second_title.y)].clone();
            let cleared_text = crate::ui::buffer_to_lines(&cleared_buf).join("\n");
            assert_ne!(cleared_cell.fg, focused_cell.fg, "{kind:?}: 返回叶子后标题条焦点色应消失");
            assert!(!compact(&cleared_text).contains("终端(容器)"));
            let _ = p2;
        }
    }

    #[test]
    fn help_search_cycles_wraps_no_match_keeps_scroll_and_clamps() {
        let mut app = app();
        app.handle_key(ch('H'));
        assert!(matches!(app.modal, Some(Modal::Help)));
        let _ = render_buffer_for_test(&mut app, 120, 40);
        assert!(app.help_max_scroll > 0, "完整帮助在 40 行窗口应可滚动");

        app.handle_key(ch('/'));
        for c in "鼠标".chars() {
            app.handle_key(ch(c));
        }
        let actions = app.handle_key(key(KeyCode::Enter));
        assert!(actions.is_empty());
        assert_eq!(app.help_match_index, Some(0));
        let status = app.status.as_ref().map(|s| s.text.clone()).unwrap_or_default();
        let total: usize = status.strip_prefix("匹配 1/").and_then(|v| v.parse().ok()).unwrap_or(0);
        assert!(total >= 2, "鼠标搜索应有多个匹配：{status}");
        assert!(app.help_scroll <= app.help_max_scroll);
        assert!(!app.help_search_active, "Enter 后进入导航态");

        // n 正向循环并回绕。
        for step in 1..=total {
            app.handle_key(ch('n'));
            assert_eq!(app.help_match_index, Some(step % total), "n 应顺序循环并回绕");
        }
        assert_eq!(app.help_match_index, Some(0), "n 到达末尾后应回绕到首个匹配");
        assert!(app.status.as_ref().is_some_and(|s| s.text == format!("匹配 1/{total}")));

        // N 反向循环并回绕。
        app.handle_key(ch('N'));
        assert_eq!(app.help_match_index, Some(total - 1));
        assert!(app.status.as_ref().is_some_and(|s| s.text == format!("匹配 {total}/{total}")));
        for _ in 0..total {
            app.handle_key(ch('N'));
        }
        assert_eq!(app.help_match_index, Some(total - 1), "N 反向循环应再次回到末尾");

        // 搜索定位始终钳制 help_scroll。
        app.help_scroll = app.help_max_scroll + 99;
        app.handle_key(ch('n'));
        assert!(app.help_scroll <= app.help_max_scroll);

        // 无匹配：提示固定文案且不移动滚动位置。
        app.help_scroll = 3.min(app.help_max_scroll);
        let scroll_before = app.help_scroll;
        app.handle_key(ch('/'));
        let missing = format!("no-such-help-{}", rand::random::<u32>());
        for c in missing.chars() {
            app.handle_key(ch(c));
        }
        app.handle_key(key(KeyCode::Enter));
        assert!(matches!(app.modal, Some(Modal::Help)));
        assert!(!app.help_search_active, "无匹配 Enter 后退出输入态并保留帮助");
        assert_eq!(app.help_scroll, scroll_before, "无匹配不得移动滚动位置");
        let expected_status = format!("帮助中未找到 “{missing}”");
        assert_eq!(app.status.as_ref().map(|s| s.text.as_str()), Some(expected_status.as_str()));
        // Enter 已退出搜索输入态，再次 Esc 关闭帮助并清理搜索词。
        app.handle_key(key(KeyCode::Esc));
        assert!(app.modal.is_none());
        assert!(app.help_query.is_empty());
    }

    fn modal_button_center(app: &App, button: ModalButton) -> (u16, u16) {
        let rect = app
            .layout
            .modal
            .as_ref()
            .expect("应有模态框布局")
            .buttons
            .iter()
            .find(|(_, b)| *b == button)
            .map(|(r, _)| *r)
            .expect("模态框应有目标按钮");
        (rect.x + rect.width / 2, rect.y + rect.height / 2)
    }

    fn modal_row_center(app: &App, idx: usize) -> (u16, u16) {
        let rect = app
            .layout
            .modal
            .as_ref()
            .expect("应有模态框布局")
            .rows
            .iter()
            .find(|(_, i)| *i == idx)
            .map(|(r, _)| *r)
            .expect("模态框应有目标行");
        (rect.x + rect.width / 2, rect.y + rect.height / 2)
    }

    fn outside_modal_point(rect: Rect, width: u16, height: u16) -> (u16, u16) {
        for y in 0..height {
            for x in 0..width {
                if !rect.contains(Position::new(x, y)) {
                    return (x, y);
                }
            }
        }
        panic!("测试窗口应至少有一个点位于模态框外");
    }

    fn right_click_inside_modal(app: &mut App) -> Vec<Action> {
        let rect = app.layout.modal.as_ref().expect("应有模态框布局").rect;
        app.handle_mouse_at(
            mouse_event(MouseEventKind::Down(MouseButton::Right), rect.x + 1, rect.y),
            Instant::now(),
        )
    }

    fn click_outside_modal(app: &mut App) -> Vec<Action> {
        let rect = app.layout.modal.as_ref().expect("应有模态框布局").rect;
        let (x, y) = outside_modal_point(rect, 100, 30);
        app.handle_mouse_at(mouse(x, y), Instant::now())
    }

    #[test]
    fn modal_mouse_right_click_uses_esc_for_lists_forms_and_never_confirms() {
        let make_app = app;
        let closing_cases = vec![
            (
                "HostPicker",
                Modal::HostPicker(HostPickerModal {
                    placement: PanePlacement::NewTab,
                    selected: 0,
                    filter: FilterState::default(),
                    error: None,
                }),
            ),
            ("Help", Modal::Help),
            ("Message", Modal::Message { title: "提示".into(), body: "内容".into() }),
            (
                "Settings",
                Modal::Settings(SettingsModal {
                    category: 3,
                    selected: 0,
                    editing: false,
                    input: String::new(),
                    error: None,
                }),
            ),
            (
                "TextInput",
                Modal::TextInput(TextInputModal {
                    title: "输入".into(),
                    hint: "提示".into(),
                    input: "draft".into(),
                    cursor: 5,
                    target: TextTarget::SftpMkdir { session: 1 },
                    error: None,
                }),
            ),
            (
                "Confirm",
                Modal::Confirm(ConfirmModal {
                    message: "确定删除主机？".into(),
                    action: ConfirmAction::DeleteHost("h1".into()),
                }),
            ),
        ];
        for (name, modal) in closing_cases {
            let mut app = app_with_searchable_term(&["row0", "row1"]);
            app.help_query = "draft".into();
            app.help_scroll = 1;
            app.modal = Some(modal);
            let _ = render_buffer_for_test(&mut app, 100, 30);
            let actions = right_click_inside_modal(&mut app);
            assert!(app.modal.is_none(), "{name}: 右键应按 Esc 关闭/取消");
            assert!(
                !actions.iter().any(|a| matches!(a, Action::ConfirmAction(_))),
                "{name}: 右侧取消不得执行确认动作：{actions:?}"
            );
            assert!(
                app.sessions.first().is_some_and(|rec| rec.term.selection_text().is_none()),
                "{name}: 不得穿透到终端选区"
            );
        }

        // 主密码 Esc 被忽略：右键同样忽略，且保留已输入内容。
        let secret = format!("{}密", rand::random::<u64>());
        let mut app = make_app();
        app.modal = Some(Modal::MasterPassword(MasterPasswordModal {
            input: secret.clone(),
            cursor: 2,
            error: None,
            confirm: false,
        }));
        let _ = render_buffer_for_test(&mut app, 100, 30);
        let actions = right_click_inside_modal(&mut app);
        assert!(actions.is_empty());
        assert!(matches!(
            app.modal.as_ref(),
            Some(Modal::MasterPassword(m)) if m.input == secret && m.cursor == 2
        ));

        // 表单处于文本编辑态时，右键复现 Esc 的“先结束编辑、保留已填内容”语义。
        let mut host_editor = HostEditorModal::for_new_host("u");
        host_editor.draft.name = "draft-host".into();
        host_editor.editing = true;
        app.modal = Some(Modal::HostEditor(host_editor));
        let _ = render_buffer_for_test(&mut app, 100, 30);
        let actions = right_click_inside_modal(&mut app);
        assert!(actions.is_empty());
        assert!(matches!(
            app.modal.as_ref(),
            Some(Modal::HostEditor(h)) if !h.editing && h.draft.name == "draft-host"
        ));

        // UpdateVaultPassword 取消语义：右键与 Cancel 按钮一致，仅触发重试、绝不写凭据库。
        let slot = crate::session::CredentialSlot::target("h1", "alpha", CredentialKind::Password);
        let mut update_app = make_app();
        update_app.modal = Some(Modal::Confirm(ConfirmModal {
            message: "是否更新凭据库？".into(),
            action: ConfirmAction::UpdateVaultPassword { session_id: 7, slot: slot.clone() },
        }));
        let _ = render_buffer_for_test(&mut update_app, 100, 30);
        let actions = right_click_inside_modal(&mut update_app);
        assert!(matches!(actions.as_slice(), [Action::RetrySessionNow { session_id: 7 }]), "{actions:?}");
        assert!(update_app.modal.is_none());
        assert!(!actions.iter().any(|a| matches!(a, Action::ConfirmAction(_))));

        update_app.modal = Some(Modal::Confirm(ConfirmModal {
            message: "是否更新凭据库？".into(),
            action: ConfirmAction::UpdateVaultPassword { session_id: 7, slot },
        }));
        let _ = render_buffer_for_test(&mut update_app, 100, 30);
        let (x, y) = modal_button_center(&update_app, ModalButton::Cancel);
        let actions = update_app.handle_mouse_at(mouse(x, y), Instant::now());
        assert!(matches!(actions.as_slice(), [Action::RetrySessionNow { session_id: 7 }]), "{actions:?}");
        assert!(update_app.modal.is_none());
        assert!(!actions.iter().any(|a| matches!(a, Action::ConfirmAction(_))));
    }

    #[test]
    fn modal_outside_click_default_blocks_enabled_closes_and_protected_forms_stay() {
        let make_app = app;
        let mut app = app_with_searchable_term(&["row0", "row1"]);
        app.modal = Some(Modal::HostPicker(HostPickerModal {
            placement: PanePlacement::NewTab,
            selected: 0,
            filter: FilterState::default(),
            error: None,
        }));
        let _ = render_buffer_for_test(&mut app, 100, 30);
        let selected_before = app.selected_host;
        let actions = click_outside_modal(&mut app);
        assert!(actions.is_empty());
        assert!(matches!(app.modal, Some(Modal::HostPicker(_))));
        assert_eq!(app.selected_host, selected_before, "默认 false 时点外不得穿透");
        assert!(app.menu.is_none(), "默认 false 时点外不得打开菜单");

        // 模态布局缺失时同样不穿透、不误关闭。
        app.layout.modal = None;
        app.layout.host_rows = vec![(Rect::new(1, 1, 20, 1), 1)];
        let actions = app.handle_mouse_at(mouse(2, 1), Instant::now());
        assert!(actions.is_empty());
        assert!(matches!(app.modal, Some(Modal::HostPicker(_))));
        assert_eq!(app.selected_host, selected_before);
        let _ = render_buffer_for_test(&mut app, 100, 30);

        // 开启点外关闭后：HostPicker 等非受保护弹窗按 Esc 关闭。
        app.config.general.modal_click_outside_closes = true;
        let actions = click_outside_modal(&mut app);
        assert!(actions.is_empty());
        assert!(app.modal.is_none(), "modal_click_outside_closes=true 应关闭 HostPicker");

        // Confirm 点外等同取消，不应产生 ConfirmAction。
        app.modal = Some(Modal::Confirm(ConfirmModal {
            message: "确定删除主机？".into(),
            action: ConfirmAction::DeleteHost("h1".into()),
        }));
        let _ = render_buffer_for_test(&mut app, 100, 30);
        let actions = click_outside_modal(&mut app);
        assert!(actions.is_empty(), "Confirm 点外只能取消，不得确认：{actions:?}");
        assert!(app.modal.is_none());

        // UpdateVaultPassword 点外也走取消重试语义，不写库。
        app.modal = Some(Modal::Confirm(ConfirmModal {
            message: "是否更新凭据库？".into(),
            action: ConfirmAction::UpdateVaultPassword {
                session_id: 9,
                slot: crate::session::CredentialSlot::target("h1", "alpha", CredentialKind::Password),
            },
        }));
        let _ = render_buffer_for_test(&mut app, 100, 30);
        let actions = click_outside_modal(&mut app);
        assert!(matches!(actions.as_slice(), [Action::RetrySessionNow { session_id: 9 }]), "{actions:?}");
        assert!(app.modal.is_none());

        // 必须保留秘密/表单的弹窗：开启点外关闭也忽略点外点击。
        let secret = format!("{}密", rand::random::<u64>());
        let mut protected_app = make_app();
        protected_app.config.general.modal_click_outside_closes = true;
        protected_app.modal = Some(Modal::MasterPassword(MasterPasswordModal {
            input: secret.clone(),
            cursor: 1,
            error: None,
            confirm: false,
        }));
        let _ = render_buffer_for_test(&mut protected_app, 100, 30);
        let actions = click_outside_modal(&mut protected_app);
        assert!(actions.is_empty());
        assert!(matches!(
            protected_app.modal.as_ref(),
            Some(Modal::MasterPassword(m)) if m.input == secret && m.cursor == 1
        ));

        let (tx, _rx) = tokio::sync::oneshot::channel();
        let request = CredentialRequest {
            request_id: 1,
            session_id: 1,
            attempt: 1,
            role: Role::Target,
            host_label: "alpha".into(),
            kind: CredentialKind::Password,
            username_hint: None,
            reply: tx,
        };
        let protected_cases: Vec<(&str, Modal)> = vec![
            ("Locked", Modal::Locked(LockedModal { input: "x".into(), error: None, resume: None })),
            (
                "PlaintextVerify",
                Modal::PlaintextVerify(PlaintextVerifyModal {
                    target_id: "cred-1".into(),
                    input: Zeroizing::new(String::new()),
                    verifying: false,
                    error: None,
                }),
            ),
            (
                "HostKeyConfirm",
                Modal::HostKeyConfirm(HostKeyConfirmModal {
                    session_id: 1,
                    attempt: 1,
                    role: Role::Target,
                    host: "h1".into(),
                    port: 22,
                    expected: "old".into(),
                    actual: "new".into(),
                    label: "alpha".into(),
                    selected: 0,
                    error: None,
                }),
            ),
            ("ChangeMasterPassword", Modal::ChangeMasterPassword(ChangeMasterPasswordModal::default())),
            ("ExportConfig", Modal::ExportConfig(ExportConfigModal::new(String::new(), None))),
            ("ImportConfig", Modal::ImportConfig(ImportConfigModal::new())),
            (
                "ProxyAuth",
                Modal::ProxyAuth(ProxyAuthModal {
                    request,
                    username: String::new(),
                    password: String::new(),
                    field: 0,
                    error: None,
                }),
            ),
            (
                "CredentialEditor",
                Modal::CredentialEditor(CredentialEditorModal {
                    id: None,
                    name: String::new(),
                    username: String::new(),
                    password: String::new(),
                    key_passphrase: String::new(),
                    clear_password: false,
                    clear_key_passphrase: false,
                    field: 0,
                    editing: true,
                    error: None,
                    return_to: CredentialReturn::Close,
                }),
            ),
            ("HostEditor", Modal::HostEditor(HostEditorModal::for_new_host("u"))),
            (
                "PortForwardEditor",
                Modal::PortForwardEditor(PortForwardEditorModal {
                    draft: ForwardDraft {
                        id: String::new(),
                        name: String::new(),
                        host_id: String::new(),
                        kind: ForwardKind::Local,
                        bind_addr: String::new(),
                        bind_port: String::new(),
                        target_host: String::new(),
                        target_port: String::new(),
                        auto_start: false,
                    },
                    field: 0,
                    editing: true,
                    is_new: true,
                    error: None,
                }),
            ),
            (
                "SnippetEditor",
                Modal::SnippetEditor(SnippetEditorModal {
                    index: None,
                    name: String::new(),
                    payload: String::new(),
                    send_newline: true,
                    field: 0,
                    editing: true,
                    error: None,
                }),
            ),
            (
                "GroupNameEditor",
                Modal::GroupNameEditor(GroupNameEditorModal {
                    original: None,
                    input: String::new(),
                    color: None,
                    field: 0,
                    error: None,
                    return_host_editor: None,
                }),
            ),
            (
                "SecretTextInput",
                Modal::TextInput(TextInputModal {
                    title: "手动输入密码".into(),
                    hint: "输入密码".into(),
                    input: format!("{}密", rand::random::<u64>()),
                    cursor: 0,
                    target: TextTarget::ManualPassword {
                        target: Box::new(CredentialTarget::ShellPrompt { session: 1 }),
                    },
                    error: None,
                }),
            ),
        ];
        for (name, modal) in protected_cases {
            let mut app = make_app();
            app.config.general.modal_click_outside_closes = true;
            app.modal = Some(modal);
            let _ = render_buffer_for_test(&mut app, 100, 30);
            let actions = click_outside_modal(&mut app);
            assert!(actions.is_empty(), "{name}: 受保护弹窗点外不应产生动作");
            assert!(app.modal.is_some(), "{name}: 受保护弹窗不得因点外关闭");
        }
    }

    #[test]
    fn modal_text_input_mouse_click_maps_cursor_widths_and_masks_secrets() {
        let mut app = app();
        app.modal = Some(Modal::TextInput(TextInputModal {
            title: "目录名".into(),
            hint: "输入目录名".into(),
            input: "a中b".into(),
            cursor: 0,
            target: TextTarget::SftpMkdir { session: 1 },
            error: None,
        }));
        let _ = render_buffer_for_test(&mut app, 100, 30);
        let row = app
            .layout
            .modal
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .find(|(_, idx)| *idx == 0)
            .map(|(rect, _)| *rect)
            .expect("TextInput 文本行应记录点击区域");
        let actions = app.handle_mouse_at(mouse(row.x + 2, row.y), Instant::now());
        assert!(actions.is_empty(), "点击输入行不得确认：{actions:?}");
        assert!(matches!(app.modal.as_ref(), Some(Modal::TextInput(t)) if t.cursor == 2));

        // 点击提示行不会确认，也不会改变光标。
        let modal_rect = app.layout.modal.as_ref().unwrap().rect;
        let actions = app.handle_mouse_at(mouse(modal_rect.x + 1, modal_rect.y + 1), Instant::now());
        assert!(actions.is_empty());
        assert!(matches!(app.modal.as_ref(), Some(Modal::TextInput(t)) if t.cursor == 2));

        // 秘密 TextInput：掩码渲染与鼠标定位都不能泄露明文。
        let secret = format!("{}密", rand::random::<u64>());
        app.modal = Some(Modal::TextInput(TextInputModal {
            title: "手动输入密码".into(),
            hint: "输入密码".into(),
            input: secret.clone(),
            cursor: 0,
            target: TextTarget::ManualPassword {
                target: Box::new(CredentialTarget::ShellPrompt { session: 1 }),
            },
            error: None,
        }));
        let rendered = render_lines_for_test(&mut app, 100, 30).join("\n");
        assert!(!rendered.contains(&secret), "秘密 TextInput 渲染泄漏明文");
        assert!(rendered.contains(INPUT_CURSOR_MARKER));
        assert!(rendered.contains('*'));
        let row = app
            .layout
            .modal
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .find(|(_, idx)| *idx == 0)
            .map(|(rect, _)| *rect)
            .unwrap();
        let actions = app.handle_mouse_at(mouse(row.x + 1, row.y), Instant::now());
        assert!(actions.is_empty());
        assert!(matches!(app.modal.as_ref(), Some(Modal::TextInput(t)) if t.cursor == 1));

        // MasterPassword 掩码 + 鼠标定位；点击不会进入确认或提交。
        let master = format!("{}密", rand::random::<u64>());
        let master_len = input_char_len(&master);
        app.modal = Some(Modal::MasterPassword(MasterPasswordModal {
            input: master.clone(),
            cursor: 0,
            error: None,
            confirm: false,
        }));
        let rendered = render_lines_for_test(&mut app, 100, 30).join("\n");
        assert!(!rendered.contains(&master), "主密码渲染泄漏明文");
        assert!(rendered.contains(INPUT_CURSOR_MARKER));
        let row = app
            .layout
            .modal
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .find(|(_, idx)| *idx == 0)
            .map(|(rect, _)| *rect)
            .unwrap();
        let click_col = row.x + master_len as u16 + 5;
        let actions = app.handle_mouse_at(mouse(click_col, row.y), Instant::now());
        assert!(actions.is_empty());
        assert!(matches!(
            app.modal.as_ref(),
            Some(Modal::MasterPassword(m)) if m.cursor == master_len && m.input == master
        ));
    }

    #[test]
    fn settings_row_clicks_select_toggle_cycle_commit_edit_and_switch_category() {
        let mut app = app();
        app.modal = Some(Modal::Settings(SettingsModal {
            category: 3,
            selected: 0,
            editing: false,
            input: String::new(),
            error: None,
        }));
        let _ = render_buffer_for_test(&mut app, 100, 30);

        // Bool：第一次点击未选中行只选中，第二次点击已选中行才切换。
        let hidden_before = app.config.general.show_hidden_files;
        let (x, y) = modal_row_center(&app, 2);
        let actions = app.handle_mouse_at(mouse(x, y), Instant::now());
        assert!(actions.is_empty());
        assert!(matches!(app.modal.as_ref(), Some(Modal::Settings(s)) if s.selected == 2));
        assert_eq!(app.config.general.show_hidden_files, hidden_before, "首次点击只选中");
        let (x, y) = modal_row_center(&app, 2);
        app.handle_mouse_at(mouse(x, y), Instant::now());
        assert_eq!(app.config.general.show_hidden_files, !hidden_before, "再次点击应切换 Bool");
        assert!(matches!(app.modal.as_ref(), Some(Modal::Settings(s)) if s.selected == 2));

        // Choice：点击选中后再点击，按与 Enter 相同的顺序循环。
        let sort_before = app.config.general.host_sort.clone();
        let (x, y) = modal_row_center(&app, 0);
        app.handle_mouse_at(mouse(x, y), Instant::now());
        assert!(matches!(app.modal.as_ref(), Some(Modal::Settings(s)) if s.selected == 0));
        let (x, y) = modal_row_center(&app, 0);
        app.handle_mouse_at(mouse(x, y), Instant::now());
        assert_ne!(app.config.general.host_sort, sort_before, "Choice 行再次点击应循环值");

        // Text：选中后再次点击进入编辑；编辑中点击另一行先提交当前输入并落到目标行。
        let (x, y) = modal_row_center(&app, 1);
        app.handle_mouse_at(mouse(x, y), Instant::now());
        let (x, y) = modal_row_center(&app, 1);
        app.handle_mouse_at(mouse(x, y), Instant::now());
        assert!(matches!(app.modal.as_ref(), Some(Modal::Settings(s)) if s.editing && s.selected == 1));
        let original_dir = app.config.general.download_dir.clone();
        app.handle_key(ch('x'));
        assert!(matches!(
            app.modal.as_ref(),
            Some(Modal::Settings(s)) if s.editing && s.input == format!("{original_dir}x")
        ));
        let (x, y) = modal_row_center(&app, 2);
        app.handle_mouse_at(mouse(x, y), Instant::now());
        assert_eq!(app.config.general.download_dir, format!("{original_dir}x"), "点击另一行应先提交编辑");
        assert!(
            matches!(app.modal.as_ref(), Some(Modal::Settings(s)) if !s.editing && s.selected == 2),
            "提交成功后应选中目标行"
        );

        // Bool 行为项 modal_click_outside_closes 也可通过点击切换并即时生效。
        let (x, y) = modal_row_center(&app, 3);
        app.handle_mouse_at(mouse(x, y), Instant::now());
        assert!(matches!(app.modal.as_ref(), Some(Modal::Settings(s)) if s.selected == 3));
        let (x, y) = modal_row_center(&app, 3);
        app.handle_mouse_at(mouse(x, y), Instant::now());
        assert!(app.config.general.modal_click_outside_closes, "点击 Bool 设置应即时生效");

        // 分类标签点击仍只切换分类并重置选中项。
        let (x, y) = modal_row_center(&app, 1000);
        app.handle_mouse_at(mouse(x, y), Instant::now());
        assert!(matches!(app.modal.as_ref(), Some(Modal::Settings(s)) if s.category == 0 && s.selected == 0));
    }

    #[test]
    fn modal_mouse_buttons_and_rows_coverage_table() {
        // 1) Confirm 左键确认按钮。
        let mut app = app();
        app.modal = Some(Modal::Confirm(ConfirmModal {
            message: "确定删除主机？".into(),
            action: ConfirmAction::DeleteHost("h1".into()),
        }));
        let _ = render_buffer_for_test(&mut app, 100, 30);
        let (x, y) = modal_button_center(&app, ModalButton::Confirm);
        let actions = app.handle_mouse_at(mouse(x, y), Instant::now());
        assert!(
            matches!(actions.as_slice(), [Action::ConfirmAction(ConfirmAction::DeleteHost(id))] if id == "h1"),
            "{actions:?}"
        );

        // 2) HostPicker 取消按钮关闭。
        app.modal = Some(Modal::HostPicker(HostPickerModal {
            placement: PanePlacement::NewTab,
            selected: 0,
            filter: FilterState::default(),
            error: None,
        }));
        let _ = render_buffer_for_test(&mut app, 100, 30);
        let (x, y) = modal_button_center(&app, ModalButton::Cancel);
        assert!(app.handle_mouse_at(mouse(x, y), Instant::now()).is_empty());
        assert!(app.modal.is_none());

        // 3) TextInput 确认按钮产生提交动作，而不是直接写入。
        app.modal = Some(Modal::TextInput(TextInputModal {
            title: "新建目录".into(),
            hint: "目录名".into(),
            input: "dir".into(),
            cursor: 3,
            target: TextTarget::SftpMkdir { session: 1 },
            error: None,
        }));
        let _ = render_buffer_for_test(&mut app, 100, 30);
        let (x, y) = modal_button_center(&app, ModalButton::Confirm);
        let actions = app.handle_mouse_at(mouse(x, y), Instant::now());
        assert!(
            matches!(
                actions.as_slice(),
                [Action::SubmitTextInput { input, target: TextTarget::SftpMkdir { session: 1 } }]
                    if input == "dir"
            ),
            "{actions:?}"
        );

        // 4) Credentials 行点击即选中并确认。
        let item = CredentialItem {
            id: "cred-1".into(),
            label: "生产（root）".into(),
            source: CredentialSource::Vault("cred-1".into()),
        };
        app.modal = Some(Modal::Credentials(CredentialsModal {
            title: "选择凭证".into(),
            items: vec![item],
            selected: 0,
            target: CredentialTarget::ShellPrompt { session: 1 },
        }));
        let _ = render_buffer_for_test(&mut app, 100, 30);
        let (x, y) = modal_row_center(&app, 0);
        let actions = app.handle_mouse_at(mouse(x, y), Instant::now());
        assert!(
            matches!(
                actions.as_slice(),
                [Action::PickCredential { item, target: CredentialTarget::ShellPrompt { session: 1 } }]
                    if item.id == "cred-1"
            ),
            "{actions:?}"
        );

        // 5) UrlChooser 行点击打开对应 URL。
        app.modal = Some(Modal::UrlChooser(UrlChooserModal {
            urls: vec!["http://a.example".into(), "http://b.example".into()],
            selected: 0,
        }));
        let _ = render_buffer_for_test(&mut app, 100, 30);
        let (x, y) = modal_row_center(&app, 0);
        let actions = app.handle_mouse_at(mouse(x, y), Instant::now());
        assert!(
            matches!(actions.as_slice(), [Action::OpenUrl { url }] if url == "http://a.example"),
            "{actions:?}"
        );

        // 6) Help 关闭按钮关闭且复位帮助滚动。
        app.modal = Some(Modal::Help);
        app.help_scroll = 4;
        let _ = render_buffer_for_test(&mut app, 100, 30);
        let (x, y) = modal_button_center(&app, ModalButton::Close);
        assert!(app.handle_mouse_at(mouse(x, y), Instant::now()).is_empty());
        assert!(app.modal.is_none());
        assert_eq!(app.help_scroll, 0);
    }

    #[test]
    fn modal_click_outside_config_defaults_false_and_roundtrips() {
        let default_cfg = AppConfig::default();
        assert!(!default_cfg.general.modal_click_outside_closes);
        let toml_text = toml::to_string(&default_cfg).unwrap();
        assert!(
            !toml_text.contains("modal_click_outside_closes"),
            "默认 false 时按现有风格省略序列化：\n{toml_text}"
        );
        let parsed: AppConfig = toml::from_str("[general]\nmodal_click_outside_closes = true\n").unwrap();
        assert!(parsed.general.modal_click_outside_closes);
        let legacy: AppConfig = toml::from_str("[general]\nsidebar_width = 40\n").unwrap();
        assert!(!legacy.general.modal_click_outside_closes, "旧配置缺少字段时应默认 false");
    }
}
