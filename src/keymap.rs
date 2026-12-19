//! 单一按键绑定表（数据驱动）。
//!
//! 所有命令模式 / 焦点 / 终端模式 / 过滤输入 / 菜单 / 模态框的按键提示都来自这里：
//! 底部动态快捷键提示栏（key bar）与 `?` 上下文帮助都由同一张表生成，避免提示与
//! 实现漂移。
//!
//! 每条绑定包含：
//! * `display`：界面里显示的键名（如 `a`、`Enter`、`Ctrl+S`、`?`）；
//! * `keys`：匹配的实际按键（可多个别名，如 `j/↓`）；
//! * `intent`：动作标识；
//! * `label`：中文提示文字；
//! * `shown` / `enabled`：根据 [`App`] 状态决定是否显示、当前是否可用（不可用时提示栏略暗）；
//! * `priority`：窄终端（≤80 列）时只保留高优先级项；
//! * `hidden`：永不显示在提示栏/帮助中的内部绑定（仍可参与按键路由）。
//!
//! 字母按键**区分大小写**：`p` 与 `P`、`a` 与 `A` 是不同绑定；命令模式忽略
//! `Ctrl` / `Alt` / `Cmd` 修饰组合（与既有行为一致）。

use std::collections::{BTreeMap, HashSet};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::app::{App, Focus, Modal, Mode};
use crate::keybind::{KeyChord, KeySpec};
use crate::keys::ALTGR_NOTE;
use crate::platform::{Platform, TerminalEnv, TerminalKind};

/// 按键上下文。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Context {
    /// 命令模式、焦点在终端。
    CommandTerminal,
    /// 命令模式、焦点在侧栏主机列表。
    CommandSidebar,
    /// 命令模式、焦点在 SFTP 面板。
    CommandSftp,
    /// 终端输入模式。
    TerminalMode,
    /// 过滤输入状态（`/` 之后）。
    FilterInput,
    /// 下拉菜单 / 右键上下文菜单展开。
    Menu,
    /// 帮助弹窗。
    ModalHelp,
    /// 确认框。
    ModalConfirm,
    /// 文本编辑类弹窗（主机编辑 / 凭证编辑）。
    ModalEditor,
    /// 列表选择类弹窗（凭证选择 / 密码提示 / 文本输入）。
    ModalList,
    /// 凭证管理弹窗。
    ModalCredManager,
    /// 端口转发管理列表弹窗。
    ModalForward,
    /// 端口转发规则编辑弹窗。
    ModalForwardEditor,
    /// 端口转发主机选择弹窗。
    ModalForwardHost,
    /// 覆盖确认弹窗。
    ModalOverwrite,
    /// 本地浏览器弹窗。
    ModalLocalBrowser,
    /// 窗口 Mod 层（跨模式）。
    WindowMod,
}

/// 绑定动作标识。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Intent {
    // 全局命令模式
    Help,
    ManualHelp,
    Settings,
    Quit,
    ToggleSidebar,
    ToggleSftp,
    Reconnect,
    Disconnect,
    CloseSession,
    ImportSshConfig,
    ManageCredentials,
    PrevSession,
    NextSession,
    SelectSession,
    SendRawEsc,
    CycleFocusNext,
    CycleFocusPrev,
    EnterTerminalMode,
    StartFilter,
    // 命令模式终端焦点
    ScrollLineDown,
    ScrollLineUp,
    ScrollTop,
    ScrollBottom,
    SendPageUp,
    SendPageDown,
    SearchScrollback,
    OpenUrl,
    SendSnippet,
    // 侧栏 / SFTP 列表
    ListPrev,
    ListNext,
    ListFirst,
    ListLast,
    SidebarActivate,
    NewHost,
    EditHost,
    DeleteHost,
    SetHostPassword,
    SetHostKeyPassphrase,
    SftpActivate,
    SftpUpload,
    SftpDownload,
    SftpMkdir,
    SftpRename,
    SftpRemove,
    SftpToggleHidden,
    SftpRefresh,
    SftpParent,
    // 终端模式
    ExitTerminalMode,
    Scrollback,
    ScrollbackLine,
    Copy,
    Paste,
    // 过滤输入
    FilterConfirm,
    FilterCancel,
    FilterBackspace,
    FilterLeft,
    FilterRight,
    FilterUp,
    FilterDown,
    FilterHome,
    FilterEnd,
    FilterClear,
    // 菜单 / 弹窗（提示栏与帮助使用）
    MenuUp,
    MenuDown,
    MenuLeft,
    MenuRight,
    MenuConfirm,
    MenuCancel,
    ModalUp,
    ModalDown,
    ModalConfirm,
    ModalCancel,
    ModalClose,
    ModalSave,
    ModalEdit,
    ModalNew,
    ModalDelete,
    HelpPageUp,
    HelpPageDown,
    HelpTop,
    HelpBottom,
    // 窗口 Mod 层（i3 / 工作区 / 分屏）
    WindowFocusLeft,
    WindowFocusRight,
    WindowFocusUp,
    WindowFocusDown,
    WindowWorkspace1,
    WindowWorkspace2,
    WindowWorkspace3,
    WindowWorkspace4,
    WindowWorkspace5,
    WindowWorkspace6,
    WindowWorkspace7,
    WindowWorkspace8,
    WindowWorkspace9,
    WindowMoveToWorkspace1,
    WindowMoveToWorkspace2,
    WindowMoveToWorkspace3,
    WindowMoveToWorkspace4,
    WindowMoveToWorkspace5,
    WindowMoveToWorkspace6,
    WindowMoveToWorkspace7,
    WindowMoveToWorkspace8,
    WindowMoveToWorkspace9,
    WindowSplitVertical,
    WindowSplitHorizontal,
    WindowToggleSplit,
    WindowLayoutTabbed,
    WindowLayoutStacked,
    WindowLayoutSplit,
    WindowToggleFullscreen,
    WindowResizeMode,
    WindowMoveLeft,
    WindowMoveRight,
    WindowMoveUp,
    WindowMoveDown,
    WindowBalance,
    WindowFocusParent,
    WindowClosePane,
    WindowNewTab,
    WindowRenameWorkspace,
    WindowPrevChild,
    WindowNextChild,
}

/// 一条按键绑定。
pub struct Binding {
    /// 实际匹配的按键列表。
    pub keys: &'static [KeySpec],
    /// 界面显示的键名。
    pub display: &'static str,
    /// 动作标识。
    pub intent: Intent,
    /// 中文说明。
    pub label: &'static str,
    /// 是否在提示栏显示（仍可响应按键）。
    pub shown: fn(&App) -> bool,
    /// 当前是否可用（false 时提示栏略暗显示）。
    pub enabled: fn(&App) -> bool,
    /// 窄终端优先级（1 最高）。
    pub priority: u8,
    /// 永不在提示栏 / 帮助里显示。
    pub hidden: bool,
}

impl Binding {
    /// 判断按键事件是否命中该绑定（使用 `keybind::KeySpec` 的唯一匹配器）。
    pub fn matches(&self, event: &KeyEvent) -> bool {
        self.keys.iter().any(|spec| spec.matches(event))
    }

    /// 该绑定对应的稳定英文 intent 名（仅命令模式 intents）。
    pub fn intent_id(&self) -> Option<IntentId> {
        self.intent.intent_id()
    }
}

/// 稳定英文 intent 名（供自定义按键绑定使用；覆盖所有命令模式 intent）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum IntentId {
    Help,
    ManualHelp,
    Settings,
    Quit,
    ToggleSidebar,
    ToggleSftp,
    Reconnect,
    Disconnect,
    CloseSession,
    ImportSshConfig,
    ManageCredentials,
    PrevSession,
    NextSession,
    SelectSession,
    SendRawEsc,
    CycleFocusNext,
    CycleFocusPrev,
    EnterTerminalMode,
    StartFilter,
    ScrollLineDown,
    ScrollLineUp,
    ScrollTop,
    ScrollBottom,
    SendPageUp,
    SendPageDown,
    SearchScrollback,
    OpenUrl,
    SendSnippet,
    ListPrev,
    ListNext,
    ListFirst,
    ListLast,
    SidebarActivate,
    NewHost,
    EditHost,
    DeleteHost,
    SetHostPassword,
    SetHostKeyPassphrase,
    SftpActivate,
    SftpUpload,
    SftpDownload,
    SftpMkdir,
    SftpRename,
    SftpRemove,
    SftpToggleHidden,
    SftpRefresh,
    SftpParent,
    // 窗口 Mod intents（可通过 [keybindings] 覆盖修饰键组合）
    WindowFocusLeft,
    WindowFocusRight,
    WindowFocusUp,
    WindowFocusDown,
    WindowWorkspace1,
    WindowWorkspace2,
    WindowWorkspace3,
    WindowWorkspace4,
    WindowWorkspace5,
    WindowWorkspace6,
    WindowWorkspace7,
    WindowWorkspace8,
    WindowWorkspace9,
    WindowMoveToWorkspace1,
    WindowMoveToWorkspace2,
    WindowMoveToWorkspace3,
    WindowMoveToWorkspace4,
    WindowMoveToWorkspace5,
    WindowMoveToWorkspace6,
    WindowMoveToWorkspace7,
    WindowMoveToWorkspace8,
    WindowMoveToWorkspace9,
    WindowSplitVertical,
    WindowSplitHorizontal,
    WindowToggleSplit,
    WindowLayoutTabbed,
    WindowLayoutStacked,
    WindowLayoutSplit,
    WindowToggleFullscreen,
    WindowResizeMode,
    WindowMoveLeft,
    WindowMoveRight,
    WindowMoveUp,
    WindowMoveDown,
    WindowBalance,
    WindowFocusParent,
    WindowClosePane,
    WindowNewTab,
    WindowRenameWorkspace,
    WindowPrevChild,
    WindowNextChild,
}

impl IntentId {
    /// 全部稳定英文名（顺序固定）。
    pub const ALL: &'static [IntentId] = &[
        IntentId::Help,
        IntentId::ManualHelp,
        IntentId::Settings,
        IntentId::Quit,
        IntentId::ToggleSidebar,
        IntentId::ToggleSftp,
        IntentId::Reconnect,
        IntentId::Disconnect,
        IntentId::CloseSession,
        IntentId::ImportSshConfig,
        IntentId::ManageCredentials,
        IntentId::PrevSession,
        IntentId::NextSession,
        IntentId::SelectSession,
        IntentId::SendRawEsc,
        IntentId::CycleFocusNext,
        IntentId::CycleFocusPrev,
        IntentId::EnterTerminalMode,
        IntentId::StartFilter,
        IntentId::ScrollLineDown,
        IntentId::ScrollLineUp,
        IntentId::ScrollTop,
        IntentId::ScrollBottom,
        IntentId::SendPageUp,
        IntentId::SendPageDown,
        IntentId::SearchScrollback,
        IntentId::OpenUrl,
        IntentId::SendSnippet,
        IntentId::ListPrev,
        IntentId::ListNext,
        IntentId::ListFirst,
        IntentId::ListLast,
        IntentId::SidebarActivate,
        IntentId::NewHost,
        IntentId::EditHost,
        IntentId::DeleteHost,
        IntentId::SetHostPassword,
        IntentId::SetHostKeyPassphrase,
        IntentId::SftpActivate,
        IntentId::SftpUpload,
        IntentId::SftpDownload,
        IntentId::SftpMkdir,
        IntentId::SftpRename,
        IntentId::SftpRemove,
        IntentId::SftpToggleHidden,
        IntentId::SftpRefresh,
        IntentId::SftpParent,
        IntentId::WindowFocusLeft,
        IntentId::WindowFocusRight,
        IntentId::WindowFocusUp,
        IntentId::WindowFocusDown,
        IntentId::WindowWorkspace1,
        IntentId::WindowWorkspace2,
        IntentId::WindowWorkspace3,
        IntentId::WindowWorkspace4,
        IntentId::WindowWorkspace5,
        IntentId::WindowWorkspace6,
        IntentId::WindowWorkspace7,
        IntentId::WindowWorkspace8,
        IntentId::WindowWorkspace9,
        IntentId::WindowMoveToWorkspace1,
        IntentId::WindowMoveToWorkspace2,
        IntentId::WindowMoveToWorkspace3,
        IntentId::WindowMoveToWorkspace4,
        IntentId::WindowMoveToWorkspace5,
        IntentId::WindowMoveToWorkspace6,
        IntentId::WindowMoveToWorkspace7,
        IntentId::WindowMoveToWorkspace8,
        IntentId::WindowMoveToWorkspace9,
        IntentId::WindowSplitVertical,
        IntentId::WindowSplitHorizontal,
        IntentId::WindowToggleSplit,
        IntentId::WindowLayoutTabbed,
        IntentId::WindowLayoutStacked,
        IntentId::WindowLayoutSplit,
        IntentId::WindowToggleFullscreen,
        IntentId::WindowResizeMode,
        IntentId::WindowMoveLeft,
        IntentId::WindowMoveRight,
        IntentId::WindowMoveUp,
        IntentId::WindowMoveDown,
        IntentId::WindowBalance,
        IntentId::WindowFocusParent,
        IntentId::WindowClosePane,
        IntentId::WindowNewTab,
        IntentId::WindowRenameWorkspace,
        IntentId::WindowPrevChild,
        IntentId::WindowNextChild,
    ];

    /// 稳定的英文名（snake_case）。
    pub fn as_str(self) -> &'static str {
        match self {
            IntentId::Help => "help",
            IntentId::ManualHelp => "manual_help",
            IntentId::Settings => "settings",
            IntentId::Quit => "quit",
            IntentId::ToggleSidebar => "toggle_sidebar",
            IntentId::ToggleSftp => "toggle_sftp",
            IntentId::Reconnect => "reconnect",
            IntentId::Disconnect => "disconnect",
            IntentId::CloseSession => "close_session",
            IntentId::ImportSshConfig => "import_ssh_config",
            IntentId::ManageCredentials => "manage_credentials",
            IntentId::PrevSession => "prev_session",
            IntentId::NextSession => "next_session",
            IntentId::SelectSession => "select_session",
            IntentId::SendRawEsc => "send_raw_esc",
            IntentId::CycleFocusNext => "cycle_focus_next",
            IntentId::CycleFocusPrev => "cycle_focus_prev",
            IntentId::EnterTerminalMode => "enter_terminal_mode",
            IntentId::StartFilter => "start_filter",
            IntentId::ScrollLineDown => "scroll_line_down",
            IntentId::ScrollLineUp => "scroll_line_up",
            IntentId::ScrollTop => "scroll_top",
            IntentId::ScrollBottom => "scroll_bottom",
            IntentId::SendPageUp => "send_page_up",
            IntentId::SendPageDown => "send_page_down",
            IntentId::SearchScrollback => "search_scrollback",
            IntentId::OpenUrl => "open_url",
            IntentId::SendSnippet => "send_snippet",
            IntentId::ListPrev => "list_prev",
            IntentId::ListNext => "list_next",
            IntentId::ListFirst => "list_first",
            IntentId::ListLast => "list_last",
            IntentId::SidebarActivate => "sidebar_activate",
            IntentId::NewHost => "new_host",
            IntentId::EditHost => "edit_host",
            IntentId::DeleteHost => "delete_host",
            IntentId::SetHostPassword => "set_host_password",
            IntentId::SetHostKeyPassphrase => "set_host_key_passphrase",
            IntentId::SftpActivate => "sftp_activate",
            IntentId::SftpUpload => "sftp_upload",
            IntentId::SftpDownload => "sftp_download",
            IntentId::SftpMkdir => "sftp_mkdir",
            IntentId::SftpRename => "sftp_rename",
            IntentId::SftpRemove => "sftp_remove",
            IntentId::SftpToggleHidden => "sftp_toggle_hidden",
            IntentId::SftpRefresh => "sftp_refresh",
            IntentId::SftpParent => "sftp_parent",
            IntentId::WindowFocusLeft => "focus_left",
            IntentId::WindowFocusRight => "focus_right",
            IntentId::WindowFocusUp => "focus_up",
            IntentId::WindowFocusDown => "focus_down",
            IntentId::WindowWorkspace1 => "workspace_1",
            IntentId::WindowWorkspace2 => "workspace_2",
            IntentId::WindowWorkspace3 => "workspace_3",
            IntentId::WindowWorkspace4 => "workspace_4",
            IntentId::WindowWorkspace5 => "workspace_5",
            IntentId::WindowWorkspace6 => "workspace_6",
            IntentId::WindowWorkspace7 => "workspace_7",
            IntentId::WindowWorkspace8 => "workspace_8",
            IntentId::WindowWorkspace9 => "workspace_9",
            IntentId::WindowMoveToWorkspace1 => "move_workspace_1",
            IntentId::WindowMoveToWorkspace2 => "move_workspace_2",
            IntentId::WindowMoveToWorkspace3 => "move_workspace_3",
            IntentId::WindowMoveToWorkspace4 => "move_workspace_4",
            IntentId::WindowMoveToWorkspace5 => "move_workspace_5",
            IntentId::WindowMoveToWorkspace6 => "move_workspace_6",
            IntentId::WindowMoveToWorkspace7 => "move_workspace_7",
            IntentId::WindowMoveToWorkspace8 => "move_workspace_8",
            IntentId::WindowMoveToWorkspace9 => "move_workspace_9",
            IntentId::WindowSplitVertical => "split_vertical",
            IntentId::WindowSplitHorizontal => "split_horizontal",
            IntentId::WindowToggleSplit => "toggle_split",
            IntentId::WindowLayoutTabbed => "layout_tabbed",
            IntentId::WindowLayoutStacked => "layout_stacked",
            IntentId::WindowLayoutSplit => "layout_split",
            IntentId::WindowToggleFullscreen => "toggle_fullscreen",
            IntentId::WindowResizeMode => "resize_mode",
            IntentId::WindowMoveLeft => "move_left",
            IntentId::WindowMoveRight => "move_right",
            IntentId::WindowMoveUp => "move_up",
            IntentId::WindowMoveDown => "move_down",
            IntentId::WindowBalance => "balance",
            IntentId::WindowFocusParent => "focus_parent",
            IntentId::WindowClosePane => "close_pane",
            IntentId::WindowNewTab => "new_tab",
            IntentId::WindowRenameWorkspace => "rename_workspace",
            IntentId::WindowPrevChild => "prev_child",
            IntentId::WindowNextChild => "next_child",
        }
    }

    /// 解析稳定英文名（仅命令模式 intent；模态/菜单/终端模式 intent 不可覆盖）。
    ///
    /// 同时接受若干简短别名（`set_password` / `set_key_passphrase` / `focus_next` /
    /// `focus_prev` / `enter_terminal` / `filter`），均映射到对应稳定 intent。
    pub fn parse(name: &str) -> Option<Self> {
        let trimmed = name.trim();
        if let Some(id) = Self::ALL.iter().copied().find(|id| id.as_str() == trimmed) {
            return Some(id);
        }
        Some(match trimmed {
            "set_password" => IntentId::SetHostPassword,
            "set_key_passphrase" => IntentId::SetHostKeyPassphrase,
            "focus_next" => IntentId::CycleFocusNext,
            "focus_prev" => IntentId::CycleFocusPrev,
            "enter_terminal" => IntentId::EnterTerminalMode,
            "filter" => IntentId::StartFilter,
            _ => return None,
        })
    }
}

impl Intent {
    /// 命令模式 intent 对应的稳定 id；模态/菜单/终端模式 intent 返回 `None`。
    pub fn intent_id(self) -> Option<IntentId> {
        Some(match self {
            Intent::Help => IntentId::Help,
            Intent::ManualHelp => IntentId::ManualHelp,
            Intent::Settings => IntentId::Settings,
            Intent::Quit => IntentId::Quit,
            Intent::ToggleSidebar => IntentId::ToggleSidebar,
            Intent::ToggleSftp => IntentId::ToggleSftp,
            Intent::Reconnect => IntentId::Reconnect,
            Intent::Disconnect => IntentId::Disconnect,
            Intent::CloseSession => IntentId::CloseSession,
            Intent::ImportSshConfig => IntentId::ImportSshConfig,
            Intent::ManageCredentials => IntentId::ManageCredentials,
            Intent::PrevSession => IntentId::PrevSession,
            Intent::NextSession => IntentId::NextSession,
            Intent::SelectSession => IntentId::SelectSession,
            Intent::SendRawEsc => IntentId::SendRawEsc,
            Intent::CycleFocusNext => IntentId::CycleFocusNext,
            Intent::CycleFocusPrev => IntentId::CycleFocusPrev,
            Intent::EnterTerminalMode => IntentId::EnterTerminalMode,
            Intent::StartFilter => IntentId::StartFilter,
            Intent::ScrollLineDown => IntentId::ScrollLineDown,
            Intent::ScrollLineUp => IntentId::ScrollLineUp,
            Intent::ScrollTop => IntentId::ScrollTop,
            Intent::ScrollBottom => IntentId::ScrollBottom,
            Intent::SendPageUp => IntentId::SendPageUp,
            Intent::SendPageDown => IntentId::SendPageDown,
            Intent::SearchScrollback => IntentId::SearchScrollback,
            Intent::OpenUrl => IntentId::OpenUrl,
            Intent::SendSnippet => IntentId::SendSnippet,
            Intent::ListPrev => IntentId::ListPrev,
            Intent::ListNext => IntentId::ListNext,
            Intent::ListFirst => IntentId::ListFirst,
            Intent::ListLast => IntentId::ListLast,
            Intent::SidebarActivate => IntentId::SidebarActivate,
            Intent::NewHost => IntentId::NewHost,
            Intent::EditHost => IntentId::EditHost,
            Intent::DeleteHost => IntentId::DeleteHost,
            Intent::SetHostPassword => IntentId::SetHostPassword,
            Intent::SetHostKeyPassphrase => IntentId::SetHostKeyPassphrase,
            Intent::SftpActivate => IntentId::SftpActivate,
            Intent::SftpUpload => IntentId::SftpUpload,
            Intent::SftpDownload => IntentId::SftpDownload,
            Intent::SftpMkdir => IntentId::SftpMkdir,
            Intent::SftpRename => IntentId::SftpRename,
            Intent::SftpRemove => IntentId::SftpRemove,
            Intent::SftpToggleHidden => IntentId::SftpToggleHidden,
            Intent::SftpRefresh => IntentId::SftpRefresh,
            Intent::SftpParent => IntentId::SftpParent,
            Intent::WindowFocusLeft => IntentId::WindowFocusLeft,
            Intent::WindowFocusRight => IntentId::WindowFocusRight,
            Intent::WindowFocusUp => IntentId::WindowFocusUp,
            Intent::WindowFocusDown => IntentId::WindowFocusDown,
            Intent::WindowWorkspace1 => IntentId::WindowWorkspace1,
            Intent::WindowWorkspace2 => IntentId::WindowWorkspace2,
            Intent::WindowWorkspace3 => IntentId::WindowWorkspace3,
            Intent::WindowWorkspace4 => IntentId::WindowWorkspace4,
            Intent::WindowWorkspace5 => IntentId::WindowWorkspace5,
            Intent::WindowWorkspace6 => IntentId::WindowWorkspace6,
            Intent::WindowWorkspace7 => IntentId::WindowWorkspace7,
            Intent::WindowWorkspace8 => IntentId::WindowWorkspace8,
            Intent::WindowWorkspace9 => IntentId::WindowWorkspace9,
            Intent::WindowMoveToWorkspace1 => IntentId::WindowMoveToWorkspace1,
            Intent::WindowMoveToWorkspace2 => IntentId::WindowMoveToWorkspace2,
            Intent::WindowMoveToWorkspace3 => IntentId::WindowMoveToWorkspace3,
            Intent::WindowMoveToWorkspace4 => IntentId::WindowMoveToWorkspace4,
            Intent::WindowMoveToWorkspace5 => IntentId::WindowMoveToWorkspace5,
            Intent::WindowMoveToWorkspace6 => IntentId::WindowMoveToWorkspace6,
            Intent::WindowMoveToWorkspace7 => IntentId::WindowMoveToWorkspace7,
            Intent::WindowMoveToWorkspace8 => IntentId::WindowMoveToWorkspace8,
            Intent::WindowMoveToWorkspace9 => IntentId::WindowMoveToWorkspace9,
            Intent::WindowSplitVertical => IntentId::WindowSplitVertical,
            Intent::WindowSplitHorizontal => IntentId::WindowSplitHorizontal,
            Intent::WindowToggleSplit => IntentId::WindowToggleSplit,
            Intent::WindowLayoutTabbed => IntentId::WindowLayoutTabbed,
            Intent::WindowLayoutStacked => IntentId::WindowLayoutStacked,
            Intent::WindowLayoutSplit => IntentId::WindowLayoutSplit,
            Intent::WindowToggleFullscreen => IntentId::WindowToggleFullscreen,
            Intent::WindowResizeMode => IntentId::WindowResizeMode,
            Intent::WindowMoveLeft => IntentId::WindowMoveLeft,
            Intent::WindowMoveRight => IntentId::WindowMoveRight,
            Intent::WindowMoveUp => IntentId::WindowMoveUp,
            Intent::WindowMoveDown => IntentId::WindowMoveDown,
            Intent::WindowBalance => IntentId::WindowBalance,
            Intent::WindowFocusParent => IntentId::WindowFocusParent,
            Intent::WindowClosePane => IntentId::WindowClosePane,
            Intent::WindowNewTab => IntentId::WindowNewTab,
            Intent::WindowRenameWorkspace => IntentId::WindowRenameWorkspace,
            Intent::WindowPrevChild => IntentId::WindowPrevChild,
            Intent::WindowNextChild => IntentId::WindowNextChild,
            _ => return None,
        })
    }
}

/// 自定义按键覆盖表：intent → 规范按键组合。
pub type KeyOverrides = BTreeMap<IntentId, KeyChord>;

/// 解析后的绑定（拥有 `String` 的 display/label，供提示栏与帮助共用）。
#[derive(Debug, Clone)]
pub struct ResolvedBinding {
    pub intent: Intent,
    pub intent_id: Option<IntentId>,
    pub keys: Vec<KeySpec>,
    pub display: String,
    pub label: String,
    pub shown: fn(&App) -> bool,
    pub enabled: fn(&App) -> bool,
    pub priority: u8,
    pub hidden: bool,
}

impl ResolvedBinding {
    /// 判断按键事件是否命中该绑定（统一匹配器）。
    pub fn matches(&self, event: &KeyEvent) -> bool {
        self.keys.iter().any(|spec| spec.matches(event))
    }
}

/// 把静态绑定与覆盖表解析为 [`ResolvedBinding`]。
///
/// 默认 overrides 为空时输出与静态表完全一致；被覆盖的绑定用单个 override 键替换
/// 其全部默认别名，display 更新为 override 键名。
pub fn resolve_binding(b: &Binding, overrides: &KeyOverrides) -> ResolvedBinding {
    resolve_binding_for(b, overrides, Platform::current())
}

/// 按显式平台解析单条绑定（用于可注入平台标签的界面/帮助测试）。
pub fn resolve_binding_for(b: &Binding, overrides: &KeyOverrides, platform: Platform) -> ResolvedBinding {
    let override_chord = b.intent.intent_id().and_then(|id| overrides.get(&id).copied());
    let (keys, display) = match override_chord {
        Some(chord) => (vec![chord.to_spec()], chord.display_for(platform)),
        None => (b.keys.to_vec(), b.display.to_string()),
    };
    ResolvedBinding {
        intent: b.intent,
        intent_id: b.intent.intent_id(),
        keys,
        display,
        label: b.label.to_string(),
        shown: b.shown,
        enabled: b.enabled,
        priority: b.priority,
        hidden: b.hidden,
    }
}

/// 解析某上下文下的全部绑定（已应用覆盖）。
pub fn resolve_bindings(context: Context, overrides: &KeyOverrides) -> Vec<ResolvedBinding> {
    resolve_bindings_for(context, overrides, Platform::current())
}

/// 按显式平台解析某上下文下的全部绑定。
pub fn resolve_bindings_for(
    context: Context,
    overrides: &KeyOverrides,
    platform: Platform,
) -> Vec<ResolvedBinding> {
    bindings_for(context).into_iter().map(|b| resolve_binding_for(b, overrides, platform)).collect()
}

/// 解析任意静态绑定表（帮助里按小节展示全局/其它上下文时使用）。
pub fn resolve_table(bindings: &[Binding], overrides: &KeyOverrides) -> Vec<ResolvedBinding> {
    resolve_table_for(bindings, overrides, Platform::current())
}

/// 按显式平台解析任意静态绑定表。
pub fn resolve_table_for(
    bindings: &[Binding],
    overrides: &KeyOverrides,
    platform: Platform,
) -> Vec<ResolvedBinding> {
    bindings.iter().map(|b| resolve_binding_for(b, overrides, platform)).collect()
}

/// 生效的窗口修饰键层。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowMod {
    Alt,
    Super,
    CtrlAlt,
    CtrlShift,
}

impl WindowMod {
    pub fn modifiers(self) -> KeyModifiers {
        match self {
            WindowMod::Alt => KeyModifiers::ALT,
            WindowMod::Super => KeyModifiers::SUPER,
            WindowMod::CtrlAlt => KeyModifiers::CONTROL | KeyModifiers::ALT,
            WindowMod::CtrlShift => KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        }
    }

    /// 按当前平台显示 Mod 标签（Super 在 macOS 显示 Cmd、Linux 显示 Super、Windows 显示 Win）。
    pub fn label(self) -> &'static str {
        self.label_for(Platform::current())
    }

    /// 按显式平台显示 Mod 标签。
    pub fn label_for(self, platform: Platform) -> &'static str {
        match self {
            WindowMod::Alt => "Alt",
            WindowMod::Super => platform.super_key_label(),
            WindowMod::CtrlAlt => "Ctrl+Alt",
            WindowMod::CtrlShift => "Ctrl+Shift",
        }
    }
}

/// 从配置值计算实际生效的窗口 Mod。
///
/// `auto` 只有在调用方已确认外层终端启用增强键盘协议并允许 Super 送达时才使用 Super；
/// 无法确认时一律安全回退 Alt，绝不通过“事件丢失”猜测。
pub fn effective_window_mod(config_value: &str, super_confirmed: bool) -> WindowMod {
    match config_value.trim().to_ascii_lowercase().replace(' ', "").as_str() {
        "super" => WindowMod::Super,
        "alt" => WindowMod::Alt,
        "ctrl+alt" => WindowMod::CtrlAlt,
        "ctrl+shift" => WindowMod::CtrlShift,
        _ => {
            if super_confirmed {
                WindowMod::Super
            } else {
                WindowMod::Alt
            }
        }
    }
}

/// 能力判定（纯函数）：环境变量显式覆盖 > 实际已成功启用的增强键盘协议。
///
/// * `WTUI_SUPER_KEYS=1/0` 永远优先；
/// * `WTUI_KEYBOARD_PROTOCOL=kitty|kitty-enhanced` 是显式能力标记；
/// * 否则只有调用方确认本次启动已成功启用增强协议时才允许 `auto` 选 Super。
pub fn resolve_super_keyboard_support(
    protocol_enabled: bool,
    env_super: Option<&str>,
    env_protocol: Option<&str>,
) -> bool {
    match env_super.map(str::trim) {
        Some("1") => return true,
        Some("0") => return false,
        _ => {}
    }
    match env_protocol.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("kitty") | Some("kitty-enhanced") => true,
        _ => protocol_enabled,
    }
}

/// 当前 Super 能力依据（用于状态/帮助提示）。
pub fn super_keyboard_support_source(
    protocol_enabled: bool,
    env_super: Option<&str>,
    env_protocol: Option<&str>,
) -> &'static str {
    match env_super.map(str::trim) {
        Some("1") => return "WTUI_SUPER_KEYS=1 环境覆盖",
        Some("0") => return "WTUI_SUPER_KEYS=0 环境覆盖",
        _ => {}
    }
    match env_protocol.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("kitty") | Some("kitty-enhanced") => return "WTUI_KEYBOARD_PROTOCOL 显式标记",
        _ => {}
    }
    if protocol_enabled {
        "增强键盘协议已启用"
    } else {
        "增强键盘协议未启用/不可用"
    }
}

/// 能力探测：保留无参入口（仅 env 显式覆盖）；运行时使用 [`detect_super_keyboard_support_for`]。
pub fn detect_super_keyboard_support() -> bool {
    detect_super_keyboard_support_for(false)
}

/// 结合本次启动实际启用状态与显式环境覆盖，判断是否允许 `auto` 选 Super。
pub fn detect_super_keyboard_support_for(protocol_enabled: bool) -> bool {
    let env_super = std::env::var("WTUI_SUPER_KEYS").ok();
    let env_protocol = std::env::var("WTUI_KEYBOARD_PROTOCOL").ok();
    resolve_super_keyboard_support(protocol_enabled, env_super.as_deref(), env_protocol.as_deref())
}

/// 当前 Super 能力依据的运行时版本（读取环境变量后委托纯函数）。
pub fn detect_super_keyboard_support_source(protocol_enabled: bool) -> &'static str {
    let env_super = std::env::var("WTUI_SUPER_KEYS").ok();
    let env_protocol = std::env::var("WTUI_KEYBOARD_PROTOCOL").ok();
    super_keyboard_support_source(protocol_enabled, env_super.as_deref(), env_protocol.as_deref())
}

/// 状态栏/帮助中使用的键盘协议与 auto Mod 说明。
pub fn keyboard_protocol_summary(app: &App) -> String {
    let source = detect_super_keyboard_support_source(app.keyboard_protocol_enabled);
    let state = if app.keyboard_protocol_enabled { "已启用" } else { "未启用" };
    let configured = app.config.general.window_mod_key.trim().to_ascii_lowercase().replace(' ', "");
    let selection = if configured == "auto" {
        match app.effective_window_mod {
            WindowMod::Super => format!("auto→{}", WindowMod::Super.label_for(app.platform)),
            WindowMod::Alt => format!("auto→{}", WindowMod::Alt.label_for(app.platform)),
            other => return format!("键盘协议:{state}（{source}）· 显式 {}", other.label_for(app.platform)),
        }
    } else {
        format!("显式 {}", app.effective_window_mod.label_for(app.platform))
    };
    format!("键盘协议:{state}（{source}）· {selection}")
}

/// 终端与按键适配诊断（只读；用于 `?` 速查与 `H` 完整手册）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalDiagnostics {
    pub terminal: TerminalKind,
    pub platform: Platform,
    pub configured_mod: String,
    pub effective_mod: WindowMod,
    pub super_confirmed: bool,
    pub reason: String,
    pub advice: Vec<String>,
}

impl TerminalDiagnostics {
    /// 稳定摘要行（不包含任何原始环境变量或秘密）。
    pub fn summary_line(&self) -> String {
        format!(
            "终端：{} · 平台：{} · 生效 Mod：{} · 原因：{}",
            self.terminal.label(),
            self.platform.label(),
            self.effective_mod.label_for(self.platform),
            self.reason
        )
    }

    /// 把诊断压成纯文本（测试与日志安全核对用；不读取秘密）。
    pub fn plain_text(&self) -> String {
        let mut out = self.summary_line();
        for advice in &self.advice {
            out.push('\n');
            out.push_str("建议：");
            out.push_str(advice);
        }
        out
    }
}

/// 构造终端适配诊断。`effective_mod` 由调用方通过 [`effective_window_mod`] 计算后注入，
/// 生产路径使用现有 `detect_super_keyboard_support` 的结果，测试可完全注入布尔值。
pub fn build_terminal_diagnostics(
    env: &TerminalEnv,
    configured_mod: &str,
    super_confirmed: bool,
    effective_mod: WindowMod,
    platform: Platform,
) -> TerminalDiagnostics {
    let terminal = env.classify();
    let normalized = configured_mod.trim().to_ascii_lowercase().replace(' ', "");
    let auto = !matches!(normalized.as_str(), "super" | "alt" | "ctrl+alt" | "ctrl+shift");
    let reason = if auto {
        if effective_mod == WindowMod::Super {
            format!("auto 选择 {}：已确认增强键盘协议或显式 WTUI 标记", effective_mod.label_for(platform))
        } else {
            format!("auto 回退 {}：未确认增强键盘协议，不靠事件丢失猜测", effective_mod.label_for(platform))
        }
    } else {
        format!("显式配置 window_mod_key={normalized}")
    };

    let mut advice: Vec<String> = Vec::new();
    if !platform.is_release_supported() {
        advice.push("Windows 不在 v0.6 发行范围；Win 标签仅用于可编译的键名抽象，运行时未验证。".to_string());
    }
    advice.push(match terminal {
        TerminalKind::AppleTerminal => {
            "Apple Terminal 常占用 macOS Cmd 组合，auto 回退 Alt 属预期；需要 Super 时在终端设置或 window_mod_key 中显式选择，Alt 组合请在终端设置开启“将 Option 作为 Meta 发送”。".to_string()
        }
        TerminalKind::Iterm2 => {
            "iTerm2 常将 Cmd 留给终端菜单，auto 回退 Alt 属预期；请在 iTerm2 键盘配置中确认映射与“Option as Meta”，或在 wtui 设置中显式选择 window_mod_key。".to_string()
        }
        TerminalKind::Kitty => {
            "kitty：请确认键盘协议/增强按键上报已启用；确认后可在启动 wtui 前设 WTUI_SUPER_KEYS=1 让 auto 选择 Super。".to_string()
        }
        TerminalKind::WezTerm => {
            "WezTerm：请确认键盘协议与修饰键透传已启用；确认后可在启动 wtui 前设 WTUI_SUPER_KEYS=1 让 auto 选择 Super。".to_string()
        }
        TerminalKind::Ghostty => {
            "Ghostty：请确认键盘协议与修饰键透传已启用；确认后可在启动 wtui 前设 WTUI_SUPER_KEYS=1 让 auto 选择 Super。".to_string()
        }
        TerminalKind::Tmux => {
            "tmux 作为外层包装可能拦截或改写修饰键；需确认 tmux 与外层终端都支持并透传扩展键（较新 tmux 可了解 set -g extended-keys on）。WTUI_* 只影响 wtui 探测，不会修改 tmux 配置。".to_string()
        }
        TerminalKind::Screen => {
            "screen 作为外层包装可能限制扩展修饰键透传；请确认所用版本能力，或尽量在外层终端直接运行 wtui。".to_string()
        }
        TerminalKind::Generic => {
            "未能识别具体终端；Super 可能被桌面或终端占用，auto 未确认时回退 Alt 属预期。请检查终端键盘设置，或按需显式设置 window_mod_key。".to_string()
        }
        TerminalKind::Unknown => {
            "未读取到 TERM_PROGRAM/TERM；auto 无法确认键盘协议时回退 Alt。可按需设置 window_mod_key，或在确认终端支持后设 WTUI_SUPER_KEYS=1。".to_string()
        }
    });
    if effective_mod == WindowMod::CtrlAlt {
        advice.push(
            "Ctrl+Alt 窗口 Mod 与欧洲键位 AltGr 冲突：可打印 AltGr 字符优先按文本发送，但 Ctrl+Alt+h/j/k/l 等窗口键仍会拦截；建议改用 Alt 或 Super。".to_string(),
        );
    }
    if effective_mod == WindowMod::CtrlShift {
        advice.push(
            "Ctrl+Shift 模式保留 Ctrl+Shift+C/V 给复制/粘贴，分屏改用无冲突的 Ctrl+Alt+Shift+v/b。"
                .to_string(),
        );
    }

    TerminalDiagnostics {
        terminal,
        platform,
        configured_mod: normalized,
        effective_mod,
        super_confirmed,
        reason,
        advice,
    }
}

pub struct WindowBindingDef {
    code: KeyCode,
    shift: bool,
    alias: Option<(KeyCode, bool)>,
    intent: Intent,
    label: &'static str,
    priority: u8,
}

const fn wdef(
    code: KeyCode,
    shift: bool,
    alias: Option<(KeyCode, bool)>,
    intent: Intent,
    label: &'static str,
    priority: u8,
) -> WindowBindingDef {
    WindowBindingDef { code, shift, alias, intent, label, priority }
}

const WC_H: KeyCode = KeyCode::Char('h');
const WC_J: KeyCode = KeyCode::Char('j');
const WC_K: KeyCode = KeyCode::Char('k');
const WC_L: KeyCode = KeyCode::Char('l');

/// 窗口 Mod 静态键位表（默认键使用当前生效的窗口 Mod）。
pub static WINDOW_BINDINGS: &[WindowBindingDef] = &[
    wdef(WC_H, false, None, Intent::WindowFocusLeft, "焦点左移", 1),
    wdef(WC_J, false, None, Intent::WindowFocusDown, "焦点下移", 1),
    wdef(WC_K, false, None, Intent::WindowFocusUp, "焦点上移", 1),
    wdef(WC_L, false, None, Intent::WindowFocusRight, "焦点右移", 1),
    wdef(KeyCode::Char('['), false, None, Intent::WindowPrevChild, "上一个容器子项", 2),
    wdef(KeyCode::Char(']'), false, None, Intent::WindowNextChild, "下一个容器子项", 2),
    wdef(KeyCode::Char('1'), false, None, Intent::WindowWorkspace1, "工作区 1", 2),
    wdef(KeyCode::Char('2'), false, None, Intent::WindowWorkspace2, "工作区 2", 2),
    wdef(KeyCode::Char('3'), false, None, Intent::WindowWorkspace3, "工作区 3", 2),
    wdef(KeyCode::Char('4'), false, None, Intent::WindowWorkspace4, "工作区 4", 2),
    wdef(KeyCode::Char('5'), false, None, Intent::WindowWorkspace5, "工作区 5", 2),
    wdef(KeyCode::Char('6'), false, None, Intent::WindowWorkspace6, "工作区 6", 2),
    wdef(KeyCode::Char('7'), false, None, Intent::WindowWorkspace7, "工作区 7", 2),
    wdef(KeyCode::Char('8'), false, None, Intent::WindowWorkspace8, "工作区 8", 2),
    wdef(KeyCode::Char('9'), false, None, Intent::WindowWorkspace9, "工作区 9", 2),
    wdef(KeyCode::Char('1'), true, None, Intent::WindowMoveToWorkspace1, "移动容器到工作区 1", 3),
    wdef(KeyCode::Char('2'), true, None, Intent::WindowMoveToWorkspace2, "移动容器到工作区 2", 3),
    wdef(KeyCode::Char('3'), true, None, Intent::WindowMoveToWorkspace3, "移动容器到工作区 3", 3),
    wdef(KeyCode::Char('4'), true, None, Intent::WindowMoveToWorkspace4, "移动容器到工作区 4", 3),
    wdef(KeyCode::Char('5'), true, None, Intent::WindowMoveToWorkspace5, "移动容器到工作区 5", 3),
    wdef(KeyCode::Char('6'), true, None, Intent::WindowMoveToWorkspace6, "移动容器到工作区 6", 3),
    wdef(KeyCode::Char('7'), true, None, Intent::WindowMoveToWorkspace7, "移动容器到工作区 7", 3),
    wdef(KeyCode::Char('8'), true, None, Intent::WindowMoveToWorkspace8, "移动容器到工作区 8", 3),
    wdef(KeyCode::Char('9'), true, None, Intent::WindowMoveToWorkspace9, "移动容器到工作区 9", 3),
    wdef(
        KeyCode::Char('v'),
        false,
        Some((KeyCode::Char('v'), true)),
        Intent::WindowSplitVertical,
        "左右分屏",
        2,
    ),
    wdef(
        KeyCode::Char('b'),
        false,
        Some((KeyCode::Char('b'), true)),
        Intent::WindowSplitHorizontal,
        "上下分屏",
        2,
    ),
    wdef(KeyCode::Char('e'), false, None, Intent::WindowToggleSplit, "切换分割方向", 3),
    wdef(KeyCode::Char('w'), false, None, Intent::WindowLayoutTabbed, "Tab 布局", 3),
    wdef(KeyCode::Char('s'), false, None, Intent::WindowLayoutStacked, "堆叠布局", 3),
    wdef(KeyCode::Char(' '), true, None, Intent::WindowLayoutSplit, "切回分割布局", 3),
    wdef(KeyCode::Char('f'), false, None, Intent::WindowToggleFullscreen, "最大化/全屏", 2),
    wdef(KeyCode::Char('r'), false, None, Intent::WindowResizeMode, "调整大小模式", 2),
    wdef(WC_H, true, None, Intent::WindowMoveLeft, "向左移动/交换", 3),
    wdef(WC_J, true, None, Intent::WindowMoveDown, "向下移动/交换", 3),
    wdef(WC_K, true, None, Intent::WindowMoveUp, "向上移动/交换", 3),
    wdef(WC_L, true, None, Intent::WindowMoveRight, "向右移动/交换", 3),
    wdef(KeyCode::Char('0'), false, None, Intent::WindowBalance, "平衡布局", 3),
    wdef(KeyCode::Char('a'), false, None, Intent::WindowFocusParent, "聚焦父容器", 3),
    wdef(
        KeyCode::Char('q'),
        true,
        Some((KeyCode::Char('x'), true)),
        Intent::WindowClosePane,
        "关闭当前窗格",
        1,
    ),
    wdef(KeyCode::Char('n'), false, None, Intent::WindowNewTab, "新建 Tab", 1),
    wdef(KeyCode::Char('n'), true, None, Intent::WindowRenameWorkspace, "重命名工作区", 3),
];

fn window_code_label(code: KeyCode, platform: Platform) -> String {
    match code {
        // 窗口键位沿用紧凑的小写字母显示（如 Mod+Shift+v），空格/非字符键使用统一键名。
        KeyCode::Char(' ') => "Space".to_string(),
        KeyCode::Char(c) => c.to_string(),
        other => crate::keybind::KeySpec::plain(other).label_for(platform),
    }
}

fn window_spec_display(spec: &KeySpec, platform: Platform) -> String {
    let mut parts: Vec<String> = Vec::new();
    if spec.modifiers.contains(KeyModifiers::CONTROL) {
        parts.push("Ctrl".to_string());
    }
    if spec.modifiers.contains(KeyModifiers::ALT) {
        parts.push("Alt".to_string());
    }
    if spec.modifiers.contains(KeyModifiers::SUPER) {
        parts.push(platform.super_key_label().to_string());
    }
    if spec.modifiers.contains(KeyModifiers::SHIFT) {
        parts.push("Shift".to_string());
    }
    parts.push(window_code_label(spec.code, platform));
    parts.join("+")
}

/// 分屏键位按当前 WindowMod 避让保留的剪贴板快捷键：
/// * Alt / Ctrl+Alt：直接使用 `Mod+v/b`；
/// * Super：`Super+v` 被 `Super/Cmd+V` 粘贴抢占，分屏统一改为 `Mod+Shift+v/b`
///   （避免同一动作在不同 Mod 下混用主键/别名）；
/// * Ctrl+Shift：`Ctrl+Shift+v/b` 被粘贴抢占，改用 `Ctrl+Alt+Shift+v/b` 无冲突替代。
fn split_specs(window_mod: WindowMod, def: &WindowBindingDef) -> Vec<KeySpec> {
    let Some((alias_code, alias_shift)) = def.alias else {
        return Vec::new();
    };
    match window_mod {
        WindowMod::Super => {
            let mut mods = KeyModifiers::SUPER;
            if alias_shift {
                mods |= KeyModifiers::SHIFT;
            }
            vec![KeySpec { code: alias_code, modifiers: mods }]
        }
        WindowMod::CtrlShift => vec![KeySpec {
            code: def.code,
            modifiers: KeyModifiers::CONTROL | KeyModifiers::SHIFT | KeyModifiers::ALT,
        }],
        WindowMod::Alt | WindowMod::CtrlAlt => {
            vec![KeySpec { code: def.code, modifiers: window_mod.modifiers() }]
        }
    }
}

fn window_specs(window_mod: WindowMod, def: &WindowBindingDef) -> Vec<KeySpec> {
    if matches!(def.intent, Intent::WindowSplitVertical | Intent::WindowSplitHorizontal) {
        return split_specs(window_mod, def);
    }
    let mut mods = window_mod.modifiers();
    if def.shift {
        mods |= KeyModifiers::SHIFT;
    }
    let mut specs = vec![KeySpec { code: def.code, modifiers: mods }];
    if let Some((alias, alias_shift)) = def.alias {
        let mut am = window_mod.modifiers();
        if alias_shift {
            am |= KeyModifiers::SHIFT;
        }
        specs.push(KeySpec { code: alias, modifiers: am });
    }
    specs
}

/// 解析当前生效窗口 Mod 下的全部窗口绑定（应用 `[keybindings]` 覆盖）。
pub fn window_bindings(window_mod: WindowMod, overrides: &KeyOverrides) -> Vec<ResolvedBinding> {
    window_bindings_for(window_mod, overrides, Platform::current())
}

/// 按显式平台解析当前生效窗口 Mod 下的全部窗口绑定。
pub fn window_bindings_for(
    window_mod: WindowMod,
    overrides: &KeyOverrides,
    platform: Platform,
) -> Vec<ResolvedBinding> {
    WINDOW_BINDINGS
        .iter()
        .map(|def| {
            let id = def.intent.intent_id();
            let override_chord = id.and_then(|id| overrides.get(&id).copied());
            let (keys, display) = match override_chord {
                Some(chord) => (vec![chord.to_spec()], chord.display_for(platform)),
                None => {
                    let specs = window_specs(window_mod, def);
                    let display = specs.first().map(|s| window_spec_display(s, platform)).unwrap_or_default();
                    (specs, display)
                }
            };
            ResolvedBinding {
                intent: def.intent,
                intent_id: id,
                keys,
                display,
                label: def.label.to_string(),
                shown: always,
                enabled: always,
                priority: def.priority,
                hidden: false,
            }
        })
        .collect()
}

/// 查找命中的窗口 Mod 动作（优先于命令/SFTP/侧栏单键）。
pub fn window_intent_for_key(
    key: &KeyEvent,
    window_mod: WindowMod,
    overrides: &KeyOverrides,
) -> Option<Intent> {
    window_bindings_for(window_mod, overrides, Platform::current())
        .into_iter()
        .find(|binding| binding.matches(key))
        .map(|binding| binding.intent)
}

/// 返回该按键是否属于全局保留的剪贴板快捷键（Ctrl+Shift+C/V 或 Super+C/V）。
///
/// `Super+Shift+v/b` 不在此列：它们是 Super 模式下避开 Cmd+V 的分屏别名；
/// `Super+Shift+C` 也暂不保留（当前剪贴板层只匹配无 Shift 的 Super+C/V）。
/// 若后续批次 A/C 把 `Cmd+Shift+C/V` 加入剪贴板层，需同步更新此处与分屏绑定。
fn reserved_clipboard_action(spec: &KeySpec) -> Option<&'static str> {
    let modifiers = spec.modifiers
        & (KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT | KeyModifiers::SUPER);
    let letter = match spec.code {
        KeyCode::Char(c) if c.is_ascii_alphabetic() => c.to_ascii_lowercase(),
        _ => return None,
    };
    const CTRL_SHIFT: KeyModifiers = KeyModifiers::CONTROL.union(KeyModifiers::SHIFT);
    if letter == 'c' && modifiers == CTRL_SHIFT {
        return Some("复制");
    }
    if letter == 'v' && modifiers == CTRL_SHIFT {
        return Some("粘贴");
    }
    if letter == 'c' && modifiers == KeyModifiers::SUPER {
        return Some("复制");
    }
    if letter == 'v' && modifiers == KeyModifiers::SUPER {
        return Some("粘贴");
    }
    None
}

fn window_spec_conflict_message(window_mod: WindowMod, intent: IntentId, spec: &KeySpec) -> Option<String> {
    let platform = Platform::current();
    let key_display = window_spec_display(spec, platform);
    if let Some(action) = reserved_clipboard_action(spec) {
        return Some(format!(
            "窗口按键冲突（{}）：{} 的 {} 被保留的剪贴板{}快捷键抢占",
            window_mod.label_for(platform),
            intent.as_str(),
            key_display,
            action
        ));
    }
    if spec.code == KeyCode::Esc {
        return Some(format!(
            "窗口按键冲突（{}）：{} 绑定 Esc，但终端模式 Esc 固定切回命令模式；请改用其它按键",
            window_mod.label_for(platform),
            intent.as_str()
        ));
    }
    None
}

/// 检测窗口层按键冲突（覆盖与默认/另一覆盖撞键）。
pub fn find_window_conflicts(window_mod: WindowMod, overrides: &KeyOverrides) -> Vec<KeyConflict> {
    let entries = WINDOW_BINDINGS
        .iter()
        .map(|def| {
            let id = def.intent.intent_id();
            let override_chord = id.and_then(|id| overrides.get(&id).copied());
            let (specs, is_override) = match override_chord {
                Some(chord) => (vec![chord.to_spec()], true),
                None => (window_specs(window_mod, def), false),
            };
            (def, id, specs, is_override)
        })
        .collect::<Vec<_>>();
    let mut out = Vec::new();
    // 保留快捷键/终端保留键冲突：即使不与其他窗口绑定相撞也必须拒绝或警告。
    for (_def, id, specs, _is_override) in &entries {
        let Some(intent) = id else { continue };
        for spec in specs {
            if let Some(message) = window_spec_conflict_message(window_mod, *intent, spec) {
                out.push(KeyConflict {
                    context: Context::WindowMod,
                    intent: *intent,
                    other_intent: None,
                    message,
                });
            }
        }
    }
    for i in 0..entries.len() {
        for j in (i + 1)..entries.len() {
            let (ad, aid, aspecs, aov) = &entries[i];
            let (bd, bid, bspecs, bov) = &entries[j];
            if !aov && !bov {
                continue;
            }
            if ad.intent == bd.intent {
                continue;
            }
            let hit = aspecs.iter().any(|a| bspecs.iter().any(|b| specs_conflict(a, b)));
            if !hit {
                continue;
            }
            let (_ov_def, ov_id, ov_specs, other_def, other_id, other_ov) =
                if *aov { (ad, *aid, aspecs, bd, *bid, *bov) } else { (bd, *bid, bspecs, ad, *aid, *aov) };
            let Some(intent) = ov_id else { continue };
            let key_display = ov_specs.first().map(|s| s.label()).unwrap_or_default();
            let message = if other_ov {
                format!(
                    "窗口按键冲突（{}）：{} 覆盖为 {} 与 {} 冲突",
                    window_mod.label(),
                    intent.as_str(),
                    key_display,
                    other_id.map(|i| i.as_str()).unwrap_or("其它覆盖")
                )
            } else {
                format!(
                    "窗口按键冲突（{}）：{} 覆盖为 {} 与默认绑定 {}（{}）冲突",
                    window_mod.label(),
                    intent.as_str(),
                    key_display,
                    other_def.label,
                    other_id.map(|i| i.as_str()).unwrap_or("")
                )
            };
            out.push(KeyConflict { context: Context::WindowMod, intent, other_intent: other_id, message });
        }
    }
    out
}

/// 同上下文内按键冲突描述。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyConflict {
    pub context: Context,
    /// 覆盖的 intent。
    pub intent: IntentId,
    /// 冲突对象：另一覆盖 intent，或 `None` 表示未覆盖的默认绑定。
    pub other_intent: Option<IntentId>,
    pub message: String,
}

fn letter_char(code: KeyCode) -> Option<char> {
    match code {
        KeyCode::Char(c) if c.is_ascii_alphabetic() => Some(c),
        _ => None,
    }
}

fn spec_is_upper(spec: &KeySpec) -> bool {
    match spec.code {
        KeyCode::Char(c) => c.is_ascii_uppercase() || spec.modifiers.contains(KeyModifiers::SHIFT),
        _ => false,
    }
}

/// 判断两个按键配置是否会匹配到同一个按键事件（按统一匹配语义，忽略 Shift 位差异）。
fn specs_conflict(a: &KeySpec, b: &KeySpec) -> bool {
    let non_shift = |m: KeyModifiers| (KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER) & m;
    if non_shift(a.modifiers) != non_shift(b.modifiers) {
        return false;
    }
    match (letter_char(a.code), letter_char(b.code)) {
        (Some(ac), Some(bc)) => {
            if !ac.eq_ignore_ascii_case(&bc) {
                return false;
            }
            spec_is_upper(a) == spec_is_upper(b)
        }
        (Some(_), None) | (None, Some(_)) => false,
        (None, None) => a.code == b.code,
    }
}

/// 检测某一上下文中覆盖与默认绑定 / 其它覆盖的撞键。
pub fn find_binding_conflicts(context: Context, overrides: &KeyOverrides) -> Vec<KeyConflict> {
    let bindings = bindings_for(context);
    struct Entry<'a> {
        binding: &'a Binding,
        intent_id: Option<IntentId>,
        specs: Vec<KeySpec>,
        is_override: bool,
    }
    let entries: Vec<Entry> = bindings
        .iter()
        .map(|b| {
            let id = b.intent.intent_id();
            let chord = id.and_then(|id| overrides.get(&id).copied());
            match chord {
                Some(chord) => {
                    Entry { binding: b, intent_id: id, specs: vec![chord.to_spec()], is_override: true }
                }
                None => Entry { binding: b, intent_id: id, specs: b.keys.to_vec(), is_override: false },
            }
        })
        .collect();

    let mut conflicts = Vec::new();
    // 全局剪贴板快捷键在命令模式单键之前处理；任何覆盖到这些组合的条目都不可达。
    for entry in &entries {
        if !entry.is_override {
            continue;
        }
        let Some(intent) = entry.intent_id else { continue };
        for spec in &entry.specs {
            if let Some(action) = reserved_clipboard_action(spec) {
                let key_display = spec.label();
                conflicts.push(KeyConflict {
                    context,
                    intent,
                    other_intent: None,
                    message: format!(
                        "按键冲突（{context:?}）：{} 覆盖为 {} 与保留的剪贴板{}快捷键冲突",
                        intent.as_str(),
                        key_display,
                        action
                    ),
                });
            }
        }
    }
    for i in 0..entries.len() {
        for j in (i + 1)..entries.len() {
            let a = &entries[i];
            let b = &entries[j];
            if !a.is_override && !b.is_override {
                continue;
            }
            if a.binding.intent == b.binding.intent {
                continue;
            }
            let hit = a.specs.iter().any(|sa| b.specs.iter().any(|sb| specs_conflict(sa, sb)));
            if hit {
                let (ov, other) = if a.is_override { (a, b) } else { (b, a) };
                let Some(intent) = ov.intent_id else { continue };
                let other_intent = if other.is_override { other.intent_id } else { None };
                let key_display = ov.specs.first().map(|s| s.label()).unwrap_or_default();
                let message = if let Some(other_id) = other_intent {
                    format!(
                        "按键冲突（{context:?}）：{} 覆盖为 {} 与 {} 冲突",
                        intent.as_str(),
                        key_display,
                        other_id.as_str()
                    )
                } else {
                    format!(
                        "按键冲突（{context:?}）：{} 覆盖为 {} 与默认绑定 {}（{}）冲突",
                        intent.as_str(),
                        key_display,
                        other.binding.display,
                        other.binding.label
                    )
                };
                conflicts.push(KeyConflict { context, intent, other_intent, message });
            }
        }
    }
    conflicts
}

/// 检测所有命令模式上下文中的覆盖冲突（去重）。
pub fn validate_overrides(overrides: &KeyOverrides) -> Vec<KeyConflict> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut push_unique = |conflict: KeyConflict, seen: &mut HashSet<String>| {
        // 剪贴板保留键与上下文/窗口 Mod 无关，跨三个命令焦点和四种 Mod 只报告一次。
        let key = if conflict.message.contains("保留的剪贴板") {
            format!("reserved|{:?}|{:?}", conflict.intent, conflict.other_intent)
        } else {
            format!("{:?}|{:?}|{:?}", conflict.context, conflict.intent, conflict.other_intent)
        };
        if seen.insert(key) {
            out.push(conflict);
        }
    };
    for ctx in [Context::CommandTerminal, Context::CommandSidebar, Context::CommandSftp] {
        for conflict in find_binding_conflicts(ctx, overrides) {
            push_unique(conflict, &mut seen);
        }
    }
    for wm in [WindowMod::Alt, WindowMod::Super, WindowMod::CtrlAlt, WindowMod::CtrlShift] {
        for conflict in find_window_conflicts(wm, overrides) {
            push_unique(conflict, &mut seen);
        }
    }
    out
}

/// 解析 `config.toml` 的 `[keybindings]`（intent 名 → 键名）为 [`KeyOverrides`]。
///
/// 非法键名、未知/不可覆盖 intent 以及冲突条目（同上下文 override 与默认绑定或另一
/// override 冲突）会被忽略并返回中文错误列表，其余合法条目继续生效。
pub fn parse_keybindings(raw: &BTreeMap<String, String>) -> (KeyOverrides, Vec<String>) {
    let mut overrides = KeyOverrides::new();
    let mut errors = Vec::new();
    for (name, key) in raw {
        let Some(id) = IntentId::parse(name) else {
            errors.push(format!("按键绑定无效：未知或不可覆盖的 intent “{name}”（已忽略）"));
            continue;
        };
        let chord = match KeyChord::parse(key) {
            Ok(chord) => chord,
            Err(e) => {
                errors.push(format!("按键绑定 {name} 无效：{e}（已忽略）"));
                continue;
            }
        };
        overrides.insert(id, chord);
        let conflicts: Vec<KeyConflict> = validate_overrides(&overrides)
            .into_iter()
            .filter(|c| c.intent == id || c.other_intent == Some(id))
            .collect();
        if !conflicts.is_empty() {
            overrides.remove(&id);
            for c in conflicts {
                errors.push(format!("按键绑定 {name} = {key} 已忽略：{}", c.message));
            }
        }
    }
    (overrides, errors)
}

const fn plain(code: KeyCode) -> KeySpec {
    KeySpec { code, modifiers: KeyModifiers::NONE }
}

const fn ch(c: char) -> KeySpec {
    let upper = (c as u32) >= 65 && (c as u32) <= 90;
    KeySpec {
        code: KeyCode::Char(c),
        modifiers: if upper { KeyModifiers::SHIFT } else { KeyModifiers::NONE },
    }
}

const fn combo(code: KeyCode, modifiers: KeyModifiers) -> KeySpec {
    KeySpec { code, modifiers }
}

const CTRL_SHIFT: KeyModifiers = KeyModifiers::CONTROL.union(KeyModifiers::SHIFT);

#[allow(clippy::too_many_arguments)]
const fn bind(
    keys: &'static [KeySpec],
    display: &'static str,
    intent: Intent,
    label: &'static str,
    shown: fn(&App) -> bool,
    enabled: fn(&App) -> bool,
    priority: u8,
    hidden: bool,
) -> Binding {
    Binding { keys, display, intent, label, shown, enabled, priority, hidden }
}

// ---- shown / enabled 谓词 --------------------------------------------------

fn always(_: &App) -> bool {
    true
}

fn has_active_session(app: &App) -> bool {
    app.active_session().is_some_and(|s| s.is_connected())
}

fn has_disconnectable_session(app: &App) -> bool {
    app.active_session().is_some_and(|s| s.state.is_active_for_quit())
}

fn has_reconnectable_session(app: &App) -> bool {
    app.active_session().is_some_and(|s| {
        matches!(
            s.state,
            crate::session::SessionState::Connected
                | crate::session::SessionState::Failed
                | crate::session::SessionState::Disconnected
        )
    })
}

fn has_any_session(app: &App) -> bool {
    app.active.is_some()
}

fn sftp_usable(app: &App) -> bool {
    app.active_sftp_allowed()
}

fn focus_terminal(app: &App) -> bool {
    app.focus == Focus::Terminal
}

fn sidebar_focused(app: &App) -> bool {
    app.focus == Focus::Sidebar && app.sidebar_visible
}

fn sftp_focused(app: &App) -> bool {
    app.focus == Focus::Sftp && app.sftp_visible && app.active_sftp().is_some()
}

fn not_sftp_focus(app: &App) -> bool {
    !(app.focus == Focus::Sftp && app.sftp_visible && app.active_sftp().is_some())
}

fn has_visible_hosts(app: &App) -> bool {
    !app.filtered_host_indices().is_empty()
}

fn has_visible_selected_host(app: &App) -> bool {
    app.visible_selected_host().is_some()
}

fn has_visible_sftp(app: &App) -> bool {
    !app.filtered_sftp_indices().is_empty()
}

fn has_visible_selected_sftp(app: &App) -> bool {
    app.visible_selected_sftp().is_some()
}

fn has_scrollback_keys(app: &App) -> bool {
    !app.scrollback_keys.is_empty()
}

fn has_line_scroll_keys(app: &App) -> bool {
    !app.scroll_line_keys.is_empty()
}

// ---- 绑定表 ---------------------------------------------------------------

/// 命令模式全局单键（任意焦点可用）。`h` 在 SFTP 焦点下被 SFTP 绑定覆盖。
pub static GLOBAL_COMMAND: &[Binding] = &[
    bind(&[ch('?')], "?", Intent::Help, "帮助", always, always, 1, false),
    // f/o 在提示栏中紧跟 `?`，避免新增窗口/设置提示把搜索与 URL 挤到截断区。
    bind(&[ch('f')], "f", Intent::SearchScrollback, "搜索回滚", focus_terminal, has_any_session, 2, false),
    bind(&[ch('o')], "o", Intent::OpenUrl, "打开 URL", always, has_any_session, 2, false),
    bind(&[ch('H'), plain(KeyCode::F(1))], "H/F1", Intent::ManualHelp, "完整手册", always, always, 3, false),
    bind(&[ch(',')], ",", Intent::Settings, "设置", always, always, 2, false),
    bind(&[ch('S')], "S", Intent::SendSnippet, "快捷片段", always, always, 2, false),
    bind(&[ch('q')], "q", Intent::Quit, "退出", always, always, 1, false),
    bind(&[ch('b')], "b", Intent::ToggleSidebar, "开关侧栏", always, always, 1, false),
    bind(&[ch('s')], "s", Intent::ToggleSftp, "开关 SFTP", always, sftp_usable, 1, false),
    bind(&[ch('R')], "R", Intent::Reconnect, "重连", always, has_reconnectable_session, 2, false),
    bind(&[ch('X')], "X", Intent::Disconnect, "断开", always, has_disconnectable_session, 2, false),
    bind(&[ch('w')], "w", Intent::CloseSession, "关闭会话", always, has_any_session, 2, false),
    bind(&[ch('I')], "I", Intent::ImportSshConfig, "导入 ~/.ssh/config", always, always, 2, false),
    bind(&[ch('C')], "C", Intent::ManageCredentials, "凭证管理", always, always, 2, false),
    bind(&[ch('[')], "[", Intent::PrevSession, "上一个会话", always, has_any_session, 2, false),
    bind(&[ch(']')], "]", Intent::NextSession, "下一个会话", always, has_any_session, 2, false),
    bind(
        &[ch('1'), ch('2'), ch('3'), ch('4'), ch('5'), ch('6'), ch('7'), ch('8'), ch('9')],
        "1-9",
        Intent::SelectSession,
        "切换会话",
        always,
        has_any_session,
        2,
        false,
    ),
    bind(
        &[plain(KeyCode::Esc)],
        "Esc",
        Intent::SendRawEsc,
        "发送原始 ESC",
        always,
        has_active_session,
        2,
        false,
    ),
    bind(&[plain(KeyCode::Tab)], "Tab", Intent::CycleFocusNext, "下一个焦点", always, always, 1, false),
    bind(
        &[plain(KeyCode::BackTab)],
        "Shift+Tab",
        Intent::CycleFocusPrev,
        "上一个焦点",
        always,
        always,
        2,
        false,
    ),
    bind(
        &[ch('l'), plain(KeyCode::Right)],
        "l/→",
        Intent::CycleFocusNext,
        "下一个焦点",
        always,
        always,
        2,
        false,
    ),
    bind(&[ch('h')], "h", Intent::CycleFocusPrev, "上一个焦点", not_sftp_focus, always, 2, false),
    bind(&[plain(KeyCode::Left)], "←", Intent::CycleFocusPrev, "上一个焦点", always, always, 3, false),
    bind(&[ch('i')], "i", Intent::EnterTerminalMode, "进入终端模式", always, always, 1, false),
];

/// 命令模式、焦点在终端时的专属按键。
pub static COMMAND_TERMINAL_EXTRA: &[Binding] = &[
    bind(&[ch('n')], "n", Intent::WindowNewTab, "新 Tab", focus_terminal, always, 1, false),
    bind(
        &[plain(KeyCode::Enter)],
        "Enter",
        Intent::EnterTerminalMode,
        "进入终端模式",
        focus_terminal,
        always,
        1,
        false,
    ),
    bind(
        &[ch('j'), plain(KeyCode::Down)],
        "j/↓",
        Intent::ScrollLineDown,
        "向下回滚",
        focus_terminal,
        has_any_session,
        2,
        false,
    ),
    bind(
        &[ch('k'), plain(KeyCode::Up)],
        "k/↑",
        Intent::ScrollLineUp,
        "向上回滚",
        focus_terminal,
        has_any_session,
        2,
        false,
    ),
    bind(
        &[ch('g'), plain(KeyCode::Home)],
        "g/Home",
        Intent::ScrollTop,
        "顶部",
        focus_terminal,
        has_any_session,
        3,
        false,
    ),
    bind(
        &[ch('G'), plain(KeyCode::End)],
        "G/End",
        Intent::ScrollBottom,
        "底部",
        focus_terminal,
        has_any_session,
        3,
        false,
    ),
    bind(
        &[plain(KeyCode::PageUp)],
        "PgUp",
        Intent::SendPageUp,
        "发给远端",
        focus_terminal,
        has_active_session,
        2,
        false,
    ),
    bind(
        &[plain(KeyCode::PageDown)],
        "PgDn",
        Intent::SendPageDown,
        "发给远端",
        focus_terminal,
        has_active_session,
        2,
        false,
    ),
    // 终端焦点不支持过滤：绑定保留用于产生状态栏提示，但不在提示栏/帮助显示。
    bind(&[ch('/')], "/", Intent::StartFilter, "过滤", focus_terminal, always, 3, true),
];

/// 命令模式、焦点在侧栏。
pub static COMMAND_SIDEBAR: &[Binding] = &[
    bind(&[ch('n')], "n", Intent::WindowNewTab, "新 Tab", sidebar_focused, always, 1, false),
    bind(&[ch('a')], "a", Intent::NewHost, "新建", sidebar_focused, always, 1, false),
    bind(&[ch('e')], "e", Intent::EditHost, "编辑", sidebar_focused, has_visible_selected_host, 2, false),
    bind(&[ch('d')], "d", Intent::DeleteHost, "删除", sidebar_focused, has_visible_selected_host, 2, false),
    bind(
        &[ch('p')],
        "p",
        Intent::SetHostPassword,
        "设置登录密码",
        sidebar_focused,
        has_visible_selected_host,
        2,
        false,
    ),
    bind(
        &[ch('P')],
        "P",
        Intent::SetHostKeyPassphrase,
        "设置私钥口令",
        sidebar_focused,
        has_visible_selected_host,
        2,
        false,
    ),
    bind(
        &[plain(KeyCode::Enter)],
        "Enter",
        Intent::SidebarActivate,
        "连接",
        sidebar_focused,
        has_visible_selected_host,
        1,
        false,
    ),
    bind(&[ch('/')], "/", Intent::StartFilter, "过滤", sidebar_focused, always, 1, false),
    bind(
        &[ch('j'), plain(KeyCode::Down)],
        "j/↓",
        Intent::ListNext,
        "下移",
        sidebar_focused,
        has_visible_hosts,
        1,
        false,
    ),
    bind(
        &[ch('k'), plain(KeyCode::Up)],
        "k/↑",
        Intent::ListPrev,
        "上移",
        sidebar_focused,
        has_visible_hosts,
        1,
        false,
    ),
    bind(
        &[ch('g'), plain(KeyCode::Home)],
        "g/Home",
        Intent::ListFirst,
        "首个",
        sidebar_focused,
        has_visible_hosts,
        3,
        false,
    ),
    bind(
        &[ch('G'), plain(KeyCode::End)],
        "G/End",
        Intent::ListLast,
        "末个",
        sidebar_focused,
        has_visible_hosts,
        3,
        false,
    ),
];

/// 命令模式、焦点在 SFTP。
pub static COMMAND_SFTP: &[Binding] = &[
    bind(
        &[plain(KeyCode::Enter)],
        "Enter",
        Intent::SftpActivate,
        "进入/下载",
        sftp_focused,
        has_visible_selected_sftp,
        1,
        false,
    ),
    bind(
        &[ch('j'), plain(KeyCode::Down)],
        "j/↓",
        Intent::ListNext,
        "下移",
        sftp_focused,
        has_visible_sftp,
        1,
        false,
    ),
    bind(
        &[ch('k'), plain(KeyCode::Up)],
        "k/↑",
        Intent::ListPrev,
        "上移",
        sftp_focused,
        has_visible_sftp,
        1,
        false,
    ),
    bind(&[ch('u')], "u", Intent::SftpUpload, "上传", sftp_focused, always, 2, false),
    bind(&[ch('d')], "d", Intent::SftpDownload, "下载", sftp_focused, has_visible_selected_sftp, 2, false),
    bind(&[ch('n')], "n", Intent::SftpMkdir, "新建", sftp_focused, always, 2, false),
    bind(&[ch('r')], "r", Intent::SftpRename, "重命名", sftp_focused, has_visible_selected_sftp, 2, false),
    bind(&[ch('x')], "x", Intent::SftpRemove, "删除", sftp_focused, has_visible_selected_sftp, 2, false),
    bind(&[ch('h')], "h", Intent::SftpToggleHidden, "隐藏文件开关", sftp_focused, always, 2, false),
    bind(&[ch('f')], "f", Intent::SftpRefresh, "刷新", sftp_focused, always, 2, false),
    bind(
        &[ch('.'), plain(KeyCode::Backspace)],
        "./Bksp",
        Intent::SftpParent,
        "上一级",
        sftp_focused,
        always,
        2,
        false,
    ),
    bind(&[ch('/')], "/", Intent::StartFilter, "过滤", sftp_focused, always, 1, false),
    bind(
        &[ch('g'), plain(KeyCode::Home)],
        "g/Home",
        Intent::ListFirst,
        "首个",
        sftp_focused,
        has_visible_sftp,
        3,
        false,
    ),
    bind(
        &[ch('G'), plain(KeyCode::End)],
        "G/End",
        Intent::ListLast,
        "末个",
        sftp_focused,
        has_visible_sftp,
        3,
        false,
    ),
];

/// 终端输入模式的关键键（提示栏 / 帮助使用；实际输入由事件处理编码发给远端）。
pub static TERMINAL_MODE: &[Binding] = &[
    bind(&[plain(KeyCode::Esc)], "Esc", Intent::ExitTerminalMode, "回命令模式", always, always, 1, false),
    bind(
        &[plain(KeyCode::PageUp), plain(KeyCode::PageDown), plain(KeyCode::Home)],
        "PgUp/PgDn/Home",
        Intent::Scrollback,
        "本地回滚",
        always,
        has_scrollback_keys,
        1,
        false,
    ),
    bind(
        &[combo(KeyCode::Up, KeyModifiers::ALT), combo(KeyCode::Down, KeyModifiers::ALT)],
        "Alt+↑/↓",
        Intent::ScrollbackLine,
        "按行回滚",
        always,
        has_line_scroll_keys,
        2,
        false,
    ),
    bind(
        &[
            combo(KeyCode::Char('C'), CTRL_SHIFT),
            combo(KeyCode::Char('c'), KeyModifiers::SUPER),
            combo(KeyCode::Char('C'), KeyModifiers::SUPER),
        ],
        "Ctrl+Shift+C",
        Intent::Copy,
        "复制",
        always,
        always,
        2,
        false,
    ),
    bind(
        &[
            combo(KeyCode::Char('V'), CTRL_SHIFT),
            combo(KeyCode::Char('v'), KeyModifiers::SUPER),
            combo(KeyCode::Char('V'), KeyModifiers::SUPER),
        ],
        "Ctrl+Shift+V",
        Intent::Paste,
        "粘贴",
        always,
        always,
        2,
        false,
    ),
];

/// 过滤输入状态（`/` 之后）。
pub static FILTER_INPUT: &[Binding] = &[
    bind(&[plain(KeyCode::Enter)], "Enter", Intent::FilterConfirm, "确认过滤", always, always, 1, false),
    bind(&[plain(KeyCode::Esc)], "Esc", Intent::FilterCancel, "清空并退出", always, always, 1, false),
    bind(&[plain(KeyCode::Backspace)], "Bksp", Intent::FilterBackspace, "删除字符", always, always, 2, false),
    bind(
        &[plain(KeyCode::Left), plain(KeyCode::Right)],
        "←/→",
        Intent::FilterLeft,
        "移动光标",
        always,
        always,
        2,
        false,
    ),
    bind(
        &[plain(KeyCode::Up), plain(KeyCode::Down)],
        "↑/↓",
        Intent::FilterUp,
        "选择条目",
        always,
        always,
        2,
        false,
    ),
    bind(
        &[plain(KeyCode::Home), plain(KeyCode::End)],
        "Home/End",
        Intent::FilterHome,
        "行首/行尾",
        always,
        always,
        3,
        false,
    ),
    bind(
        &[combo(KeyCode::Char('u'), KeyModifiers::CONTROL)],
        "Ctrl+U",
        Intent::FilterClear,
        "清空过滤",
        always,
        always,
        2,
        false,
    ),
];

/// 菜单展开时的按键。
pub static MENU: &[Binding] = &[
    bind(
        &[plain(KeyCode::Up), plain(KeyCode::Down)],
        "↑/↓",
        Intent::MenuUp,
        "选择菜单项",
        always,
        always,
        1,
        false,
    ),
    bind(
        &[plain(KeyCode::Left), plain(KeyCode::Right)],
        "←/→",
        Intent::MenuLeft,
        "切换菜单",
        always,
        always,
        2,
        false,
    ),
    bind(&[plain(KeyCode::Enter)], "Enter", Intent::MenuConfirm, "执行", always, always, 1, false),
    bind(&[plain(KeyCode::Esc)], "Esc", Intent::MenuCancel, "关闭菜单", always, always, 1, false),
];

/// 帮助弹窗按键。
pub static MODAL_HELP: &[Binding] = &[
    bind(&[ch('j'), plain(KeyCode::Down)], "j/↓", Intent::HelpPageDown, "向下滚动", always, always, 1, false),
    bind(&[ch('k'), plain(KeyCode::Up)], "k/↑", Intent::HelpPageUp, "向上滚动", always, always, 1, false),
    bind(
        &[plain(KeyCode::PageDown), plain(KeyCode::PageUp)],
        "PgDn/PgUp",
        Intent::HelpPageDown,
        "翻页",
        always,
        always,
        2,
        false,
    ),
    bind(&[ch('g'), ch('G')], "g/G", Intent::HelpTop, "顶/底", always, always, 2, false),
    bind(
        &[plain(KeyCode::Esc), plain(KeyCode::Enter), ch('q')],
        "Esc/Enter/q",
        Intent::ModalClose,
        "关闭",
        always,
        always,
        1,
        false,
    ),
];

/// 确认框按键。
pub static MODAL_CONFIRM: &[Binding] = &[
    bind(
        &[plain(KeyCode::Enter), ch('y')],
        "Enter/y",
        Intent::ModalConfirm,
        "确认",
        always,
        always,
        1,
        false,
    ),
    bind(&[plain(KeyCode::Esc), ch('n')], "Esc/n", Intent::ModalCancel, "取消", always, always, 1, false),
];

/// 编辑类弹窗（主机编辑 / 凭证编辑）按键。
pub static MODAL_EDITOR: &[Binding] = &[
    bind(
        &[plain(KeyCode::Up), plain(KeyCode::Down), plain(KeyCode::Tab)],
        "↑/↓/Tab",
        Intent::ModalUp,
        "选择字段",
        always,
        always,
        1,
        false,
    ),
    bind(&[plain(KeyCode::Enter)], "Enter", Intent::ModalEdit, "编辑/切换", always, always, 1, false),
    bind(
        &[combo(KeyCode::Char('s'), KeyModifiers::CONTROL)],
        "Ctrl+S",
        Intent::ModalSave,
        "保存",
        always,
        always,
        1,
        false,
    ),
    bind(&[plain(KeyCode::Esc)], "Esc", Intent::ModalClose, "取消/返回", always, always, 1, false),
];

/// 列表 / 文本输入类弹窗按键。
pub static MODAL_LIST: &[Binding] = &[
    bind(
        &[plain(KeyCode::Up), plain(KeyCode::Down)],
        "↑/↓",
        Intent::ModalUp,
        "选择",
        always,
        always,
        1,
        false,
    ),
    bind(&[plain(KeyCode::Enter)], "Enter", Intent::ModalConfirm, "确认", always, always, 1, false),
    bind(&[plain(KeyCode::Esc)], "Esc", Intent::ModalCancel, "取消/关闭", always, always, 1, false),
];

/// 凭证管理弹窗按键。
pub static MODAL_CRED_MANAGER: &[Binding] = &[
    bind(
        &[plain(KeyCode::Up), plain(KeyCode::Down), ch('j'), ch('k')],
        "↑/↓",
        Intent::ModalUp,
        "选择",
        always,
        always,
        1,
        false,
    ),
    bind(&[plain(KeyCode::Enter), ch('e')], "Enter/e", Intent::ModalEdit, "编辑", always, always, 1, false),
    bind(&[ch('n')], "n", Intent::ModalNew, "新建", always, always, 2, false),
    bind(&[ch('d')], "d", Intent::ModalDelete, "删除", always, always, 2, false),
    bind(&[plain(KeyCode::Esc)], "Esc", Intent::ModalClose, "关闭", always, always, 1, false),
];

/// 端口转发管理列表按键（R4）。
pub static MODAL_FORWARD: &[Binding] = &[
    bind(
        &[plain(KeyCode::Up), plain(KeyCode::Down), ch('j'), ch('k')],
        "↑/↓",
        Intent::ModalUp,
        "选择规则",
        always,
        always,
        1,
        false,
    ),
    bind(
        &[plain(KeyCode::Enter), ch(' ')],
        "Enter/Space",
        Intent::ModalConfirm,
        "启动/停止",
        always,
        always,
        1,
        false,
    ),
    bind(&[ch('a')], "a", Intent::ModalNew, "新建规则", always, always, 2, false),
    bind(&[ch('e')], "e", Intent::ModalEdit, "编辑规则", always, always, 2, false),
    bind(&[ch('d')], "d", Intent::ModalDelete, "删除规则", always, always, 2, false),
    bind(&[plain(KeyCode::Esc), ch('q')], "Esc/q", Intent::ModalClose, "关闭", always, always, 1, false),
];

/// 端口转发规则编辑弹窗按键。
pub static MODAL_FORWARD_EDITOR: &[Binding] = &[
    bind(
        &[plain(KeyCode::Up), plain(KeyCode::Down), plain(KeyCode::Tab)],
        "↑/↓/Tab",
        Intent::ModalUp,
        "选择字段",
        always,
        always,
        1,
        false,
    ),
    bind(&[plain(KeyCode::Enter)], "Enter", Intent::ModalEdit, "编辑/选择/切换", always, always, 1, false),
    bind(
        &[combo(KeyCode::Char('s'), KeyModifiers::CONTROL)],
        "Ctrl+S",
        Intent::ModalSave,
        "保存",
        always,
        always,
        1,
        false,
    ),
    bind(&[plain(KeyCode::Esc)], "Esc", Intent::ModalClose, "返回列表", always, always, 1, false),
];

/// 端口转发主机选择弹窗按键。
pub static MODAL_FORWARD_HOST: &[Binding] = &[
    bind(
        &[plain(KeyCode::Up), plain(KeyCode::Down), ch('j'), ch('k')],
        "↑/↓",
        Intent::ModalUp,
        "选择主机",
        always,
        always,
        1,
        false,
    ),
    bind(&[plain(KeyCode::Enter)], "Enter", Intent::ModalConfirm, "确认主机", always, always, 1, false),
    bind(&[plain(KeyCode::Esc)], "Esc", Intent::ModalCancel, "返回编辑", always, always, 1, false),
];

/// 覆盖确认弹窗按键（R5）。
pub static MODAL_OVERWRITE: &[Binding] = &[
    bind(
        &[plain(KeyCode::Enter), ch('y')],
        "Enter/y",
        Intent::ModalConfirm,
        "覆盖当前",
        always,
        always,
        1,
        false,
    ),
    bind(&[ch('a')], "a", Intent::ModalEdit, "全部覆盖", always, always, 1, false),
    bind(&[ch('s')], "s", Intent::ModalEdit, "全部跳过", always, always, 2, false),
    bind(&[ch('p')], "p", Intent::ModalEdit, "跳过", always, always, 3, false),
    bind(&[plain(KeyCode::Esc), ch('n')], "Esc/n", Intent::ModalCancel, "取消", always, always, 1, false),
];

/// 本地浏览器弹窗按键（R5）。
pub static MODAL_LOCAL_BROWSER: &[Binding] = &[
    bind(&[ch('j'), plain(KeyCode::Down)], "j/↓", Intent::ModalDown, "下移", always, always, 1, false),
    bind(&[ch('k'), plain(KeyCode::Up)], "k/↑", Intent::ModalUp, "上移", always, always, 1, false),
    bind(&[ch('g'), plain(KeyCode::Home)], "g/Home", Intent::ModalUp, "首个", always, always, 2, false),
    bind(&[ch('G'), plain(KeyCode::End)], "G/End", Intent::ModalDown, "末个", always, always, 2, false),
    bind(
        &[plain(KeyCode::Enter)],
        "Enter",
        Intent::ModalConfirm,
        "进入目录/选择文件",
        always,
        always,
        1,
        false,
    ),
    bind(&[ch(' ')], "Space", Intent::ModalEdit, "选中上传（含目录）", always, always, 1, false),
    bind(
        &[plain(KeyCode::Backspace), ch('.')],
        "Bksp/.",
        Intent::ModalCancel,
        "上级目录",
        always,
        always,
        2,
        false,
    ),
    bind(&[ch('h')], "h", Intent::ModalEdit, "隐藏文件开关", always, always, 2, false),
    bind(&[ch('/')], "/", Intent::ModalEdit, "过滤", always, always, 2, false),
    bind(&[ch('p')], "p", Intent::ModalEdit, "路径输入", always, always, 2, false),
    bind(&[plain(KeyCode::Esc)], "Esc", Intent::ModalClose, "关闭", always, always, 1, false),
];

/// 某个上下文包含的所有绑定（已解决覆盖关系，顺序固定）。
///
/// 命令模式焦点上下文：焦点专属绑定在前，全局绑定在后（SFTP 焦点下全局 `h`
/// 被 SFTP 的隐藏文件开关覆盖）。
pub fn bindings_for(ctx: Context) -> Vec<&'static Binding> {
    match ctx {
        Context::CommandTerminal => {
            let mut out: Vec<&'static Binding> = COMMAND_TERMINAL_EXTRA.iter().collect();
            out.extend(GLOBAL_COMMAND.iter());
            out
        }
        Context::CommandSidebar => {
            let mut out: Vec<&'static Binding> = COMMAND_SIDEBAR.iter().collect();
            out.extend(GLOBAL_COMMAND.iter());
            out
        }
        Context::CommandSftp => {
            let mut out: Vec<&'static Binding> = COMMAND_SFTP.iter().collect();
            // SFTP 焦点下：全局 `h` 被隐藏文件开关覆盖，全局 `f`（仅终端焦点显示）被刷新覆盖。
            out.extend(GLOBAL_COMMAND.iter().filter(|b| {
                !(b.display == "h" && b.intent == Intent::CycleFocusPrev)
                    && b.intent != Intent::SearchScrollback
            }));
            out
        }
        Context::TerminalMode => TERMINAL_MODE.iter().collect(),
        Context::FilterInput => FILTER_INPUT.iter().collect(),
        Context::Menu => MENU.iter().collect(),
        Context::ModalHelp => MODAL_HELP.iter().collect(),
        Context::ModalConfirm => MODAL_CONFIRM.iter().collect(),
        Context::ModalEditor => MODAL_EDITOR.iter().collect(),
        Context::ModalList => MODAL_LIST.iter().collect(),
        Context::ModalCredManager => MODAL_CRED_MANAGER.iter().collect(),
        Context::ModalForward => MODAL_FORWARD.iter().collect(),
        Context::ModalForwardEditor => MODAL_FORWARD_EDITOR.iter().collect(),
        Context::ModalForwardHost => MODAL_FORWARD_HOST.iter().collect(),
        Context::ModalOverwrite => MODAL_OVERWRITE.iter().collect(),
        Context::ModalLocalBrowser => MODAL_LOCAL_BROWSER.iter().collect(),
        Context::WindowMod => Vec::new(),
    }
}

/// 当前界面状态对应的按键提示上下文。
pub fn context_for(app: &App) -> Context {
    if let Some(modal) = &app.modal {
        return match modal {
            Modal::Help => Context::ModalHelp,
            Modal::Confirm(_) | Modal::HostKeyConfirm(_) => Context::ModalConfirm,
            Modal::Locked(_) => Context::ModalList,
            Modal::HostEditor(_)
            | Modal::CredentialEditor(_)
            | Modal::ChangeMasterPassword(_)
            | Modal::ExportConfig(_)
            | Modal::ImportConfig(_) => Context::ModalEditor,
            Modal::CredentialManager(_) => Context::ModalCredManager,
            Modal::PortForward(_) => Context::ModalForward,
            Modal::PortForwardEditor(_) => Context::ModalForwardEditor,
            Modal::ForwardHostChooser(_) => Context::ModalForwardHost,
            Modal::OverwriteConfirm(_) => Context::ModalOverwrite,
            Modal::LocalBrowser(_) => Context::ModalLocalBrowser,
            _ => Context::ModalList,
        };
    }
    if app.menu.is_some() {
        return Context::Menu;
    }
    if app.active_filter_panel().is_some() {
        return Context::FilterInput;
    }
    if app.mode == Mode::Terminal {
        return Context::TerminalMode;
    }
    match app.focus {
        Focus::Terminal => Context::CommandTerminal,
        Focus::Sidebar => Context::CommandSidebar,
        Focus::Sftp => Context::CommandSftp,
    }
}

/// 帮助内容所依据的上下文（忽略当前打开的帮助弹窗本身）。
pub fn help_context(app: &App) -> Context {
    if app.active_filter_panel().is_some() {
        return Context::FilterInput;
    }
    if app.mode == Mode::Terminal {
        return Context::TerminalMode;
    }
    match app.focus {
        Focus::Terminal => Context::CommandTerminal,
        Focus::Sidebar => Context::CommandSidebar,
        Focus::Sftp => Context::CommandSftp,
    }
}

/// 提示栏里的一条可见绑定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyBarItem {
    pub display: String,
    pub label: String,
    pub enabled: bool,
    pub priority: u8,
}

/// 提示栏当前可见绑定（按绑定表顺序，`hidden` 和 `shown == false` 不显示）。
pub fn key_bar_items(app: &App) -> Vec<KeyBarItem> {
    let mut items = Vec::new();
    if let Some((_, _, kind)) = app.active_auth_failure() {
        items.push(KeyBarItem {
            display: "p/R".to_string(),
            label: if kind.can_reenter_secret() {
                "重输密码/换凭证 · 重试".to_string()
            } else {
                "更换凭证/检查私钥 · 重试".to_string()
            },
            enabled: true,
            priority: 1,
        });
    }
    items.extend(
        resolve_bindings_for(context_for(app), &app.key_overrides, app.platform)
            .into_iter()
            .filter(|b| !b.hidden && (b.shown)(app))
            .map(|b| KeyBarItem {
                display: b.display,
                label: b.label,
                enabled: (b.enabled)(app),
                priority: b.priority,
            }),
    );
    let intercept = if app.mode == crate::app::Mode::Terminal {
        if app.config.general.window_mod_in_terminal {
            "窗口键拦截"
        } else {
            "窗口键直通"
        }
    } else {
        "窗口键拦截"
    };
    let window_refs = window_bindings(app.effective_window_mod, &app.key_overrides);
    let prev_child = window_refs.iter().find(|b| b.intent == Intent::WindowPrevChild);
    let next_child = window_refs.iter().find(|b| b.intent == Intent::WindowNextChild);
    if let (Some(prev), Some(next)) = (prev_child, next_child) {
        items.push(KeyBarItem {
            display: format!("{}/{}", prev.display, next.display),
            label: "容器子项".to_string(),
            enabled: true,
            priority: 2,
        });
    }
    items.push(KeyBarItem {
        display: format!("Mod:{}", app.effective_window_mod.label_for(app.platform)),
        label: format!("模式:{} · {} · {intercept}", app.mode.label(), keyboard_protocol_summary(app)),
        enabled: true,
        priority: 3,
    });
    items
}

/// 提示栏的一段文本及其是否可用（不可用略暗）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyBarSegment {
    pub text: String,
    pub enabled: bool,
}

/// 提示栏排版结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeyBarLayout {
    pub segments: Vec<KeyBarSegment>,
    pub truncated: bool,
}

impl KeyBarLayout {
    /// 拼接为纯文本（测试 / 文档用）。
    pub fn text(&self) -> String {
        self.segments.iter().map(|s| s.text.as_str()).collect()
    }
}

fn display_width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

/// 按显示宽度截断字符串；被截断时末尾追加 `…`，结果宽度不超过 `max_width`。
pub fn truncate_to_width(text: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    if display_width(text) <= max_width {
        return text.to_string();
    }
    if max_width == 1 {
        return "…".to_string();
    }
    let budget = max_width - 1;
    let mut out = String::new();
    let mut used = 0usize;
    for c in text.chars() {
        let w = UnicodeWidthChar::width(c).unwrap_or(0);
        if used + w > budget {
            break;
        }
        out.push(c);
        used += w;
    }
    out.push('…');
    out
}

/// 为给定宽度生成提示栏分段（单一整行绘制使用）。
///
/// * 宽度 ≤ 80 列时只保留 `priority == 1` 的高优先级项，并在仍有更多项时追加 `…`；
/// * 任意宽度下总宽度超出时按 Unicode 显示宽度截断并追加 `…`。
pub fn build_key_bar(app: &App, width: usize) -> KeyBarLayout {
    let mut layout = KeyBarLayout::default();
    if width == 0 {
        return layout;
    }
    let all = key_bar_items(app);
    // 窄终端：≤80 列只保留高优先级（1）；81–120 列保留优先级 1–2（隐藏 g/G/End 等低优先级项），
    // 更宽时显示全部。
    let max_priority: u8 = if width <= 80 {
        1
    } else if width <= 140 {
        2
    } else {
        u8::MAX
    };
    let filtered: Vec<KeyBarItem> = all.iter().filter(|it| it.priority <= max_priority).cloned().collect();
    let omitted_low_priority = filtered.len() < all.len();

    let mut used = 0usize;
    let mut first = true;
    let mut truncated = false;
    for item in &filtered {
        let sep = if first { "" } else { "  " };
        let sep_w = display_width(sep);
        let text = format!("{} {}", item.display, item.label);
        let text_w = display_width(&text);
        if used + sep_w + text_w <= width {
            if !sep.is_empty() {
                layout.segments.push(KeyBarSegment { text: sep.to_string(), enabled: true });
                used += sep_w;
            }
            layout.segments.push(KeyBarSegment { text, enabled: item.enabled });
            used += text_w;
            first = false;
        } else {
            // 剩余空间不够完整显示该项：截断并加省略号。
            if used + sep_w < width {
                if !sep.is_empty() {
                    layout.segments.push(KeyBarSegment { text: sep.to_string(), enabled: true });
                    used += sep_w;
                }
                let rem = width - used;
                let clipped = truncate_to_width(&text, rem);
                let clipped_w = display_width(&clipped);
                layout.segments.push(KeyBarSegment { text: clipped, enabled: item.enabled });
                used += clipped_w;
            } else if used < width {
                layout.segments.push(KeyBarSegment { text: "…".to_string(), enabled: true });
                used += 1;
            }
            truncated = true;
            break;
        }
    }
    if !truncated && omitted_low_priority && used < width {
        if used + 2 <= width {
            layout.segments.push(KeyBarSegment { text: " …".to_string(), enabled: true });
        } else if used < width {
            layout.segments.push(KeyBarSegment { text: "…".to_string(), enabled: true });
        }
        truncated = true;
    }
    layout.truncated = truncated;
    layout
}

/// 帮助行样式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelpStyle {
    Header,
    Normal,
    Dim,
}

/// 一行帮助文本。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelpLine {
    pub text: String,
    pub style: HelpStyle,
}

fn format_binding(b: &ResolvedBinding) -> String {
    format!("{} {}", b.display, b.label)
}

/// 把若干绑定按显示宽度打包成若干行。
fn pack_bindings(out: &mut Vec<HelpLine>, title: &str, bindings: &[ResolvedBinding], width: usize) {
    let width = width.max(16);
    out.push(HelpLine { text: title.to_string(), style: HelpStyle::Header });
    let mut line = String::new();
    let mut used = 0usize;
    for b in bindings.iter().filter(|b| !b.hidden) {
        let item = format_binding(b);
        let w = display_width(&item);
        if used == 0 {
            if w <= width {
                line = item;
                used = w;
            } else {
                for part in wrap_text(&item, width, "  ") {
                    out.push(HelpLine { text: format!("  {part}"), style: HelpStyle::Normal });
                }
            }
        } else if used + 2 + w <= width {
            line.push_str("  ");
            line.push_str(&item);
            used += 2 + w;
        } else {
            out.push(HelpLine { text: format!("  {line}"), style: HelpStyle::Normal });
            line = item;
            used = w;
        }
    }
    if !line.is_empty() {
        out.push(HelpLine { text: format!("  {line}"), style: HelpStyle::Normal });
    }
}

/// 按显示宽度折行（保留首行缩进，续行使用相同缩进）。
fn wrap_text(text: &str, width: usize, indent: &str) -> Vec<String> {
    let width = width.max(8);
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut used = 0usize;
    let indent_w = display_width(indent);
    for ch in text.chars() {
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        let limit = if lines.is_empty() { width } else { width.saturating_sub(indent_w) };
        if used + w > limit && !current.is_empty() {
            lines.push(current);
            current = String::new();
            used = 0;
        }
        current.push(ch);
        used += w;
    }
    if !current.is_empty() {
        lines.push(current);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

/// 手工说明文字（每条应当较短，在常见宽度下不折行）。
const MANUAL_LINES: &[&str] = &[
    "默认启动在「命令」模式：按键只操作界面，不发给远端；i 或终端焦点 Enter 进入「终端」模式。",
    "终端模式按键发给远端；Esc 回命令模式；再按一次命令模式 Esc 发送原始 ESC 字节 0x1b。",
    "Tab / Shift+Tab、h/l、←/→ 切换焦点；[ / ] 循环会话，1-9 切到第 N 条；窗口 Mod+[ / ] 循环当前/嵌套 Tabbed/Stacked 子项；w 关闭活动会话（活动/连接中先确认）。",
    "确认框：删除主机 / 删除文件 / 断开连接 / 有活动会话时退出均有确认；Enter/y 确认，Esc/n 取消。",
    "凭证管理：C 打开；凭证管理：n 新建 e/Enter 编辑 d 删除 Esc 关闭；密码均以 * 掩码。",
    "复制/粘贴：Ctrl+Shift+C/V 在命令/终端模式均可用；平台 Super 键组合在终端传递时也可用（标签与限制见“终端与按键适配”）。",
    "Mod+a 聚焦父容器：第一次进入父容器，第二次返回其 active 叶子（Pane ↔ 父容器往返）；方向键/点击仍可进入其它子窗格，逐级祖先循环未在 v0.6 实现。",
    "回滚：终端模式 PgUp/PgDn/Home 本地回滚（可配置）；终端焦点模式 j/k 按行、g/G 顶/底。",
    "命令模式终端焦点 PgUp/PgDn 原样发给远端；Home/End 本地回滚到顶/底。",
    "过滤：命令模式侧栏/SFTP 焦点按 / 过滤列表；Enter 确认保留结果，Esc 清空退出；终端焦点不支持过滤。",
    "鼠标：顶部菜单条单击展开；主机/SFTP 行右键或 Ctrl+单击；终端拖选、双击选词、中键粘贴、边缘自动滚动；弹窗左键按钮/行、右键按 Esc 取消、点外默认不穿透（general.modal_click_outside_closes=true 可取消）；远端鼠标转发 v0.6 不支持。",
    "端口转发：顶部菜单「转发」→ 端口转发管理…（也可全部启动/全部停止）；规则存于 forwards.toml。",
    "端口转发管理：a 新建 e 编辑 d 删除 Enter/Space 启停 Esc 关闭；规则绑定当前活动或该主机第一条已连接会话。",
    "转发规则编辑：↑/↓ 选字段，Enter 编辑/选择/切换，Ctrl+S 保存，Esc 返回；主机列表回车选择。",
    "SFTP 上传（u）打开本地浏览器：j/k/g/G 导航，Enter 进入目录或选文件，Space 选中当前文件/目录递归上传，Bksp/. 上级，h 隐藏文件，/ 过滤，p 输入绝对/~ 路径。",
    "SFTP 传输进度显示在面板底部：方向、文件名、字节进度/百分比与「Esc 取消」；SFTP 焦点且有活动传输时 Esc 取消（不发送 ESC）。",
    "覆盖确认：Enter/y 覆盖当前，a 全部覆盖（本批记住），s 全部跳过（本批记住），p/跳过按钮跳过，Esc/n 取消；重命名覆盖同样确认。",
    "回滚搜索：命令模式终端焦点按 f（菜单「视图→搜索回滚」）打开底部搜索栏；输入实时增量搜索并从最新匹配定位，Enter 进入导航态，n/N 循环下/上一个，Esc 退出并清除高亮（保留滚动位置）；SFTP 焦点 f 仍为刷新。",
    "URL：命令模式按 o（任意焦点）打开当前视口 URL（多个弹出列表选择）；命令模式终端区域 Ctrl+左键单击 URL 打开（拖动仍为选择文本）；识别 http/https/ssh/sftp/mailto，自动清理尾部标点，失败时复制到剪贴板并提示原因。",
    "快捷片段：命令模式按 S（或会话菜单「快捷命令片段…」）打开列表；a 新建 e 编辑 d 删除 Enter 发送到当前已连接会话；内容存于 config.toml 的 [[snippets]]。",
    "自定义按键：config.toml 的 [keybindings] 用稳定英文 intent 名映射到单键（如 quit = \"z\"）；支持无修饰或 Super/Ctrl/Alt/Shift 任意组合，未知/冲突/保留快捷键条目忽略并在状态栏提示；提示栏与帮助显示覆盖后的键。",
    "自动锁定：general.vault_auto_lock_secs>0 时，任意键/鼠标/文本输入刷新计时；超时清空内存凭据并要求输入主密码解锁（活 SSH 会话保持，凭据请求排队待解锁后显示）；--no-vault 不启用。",
];

/// 完整手册《鼠标操作》小节（H 完整手册使用）。
const MOUSE_HELP_LINES: &[&str] = &[
    "顶部菜单条：左键单击展开；点击菜单条/弹层外关闭，不穿透到底层控件。",
    "主机/SFTP 行：右键或 Ctrl+单击打开上下文菜单；双击主机行连接。",
    "终端选区：左键拖选；双击选词（Unicode 字母数字/中文与 _ . / : - ~ @ 连续字符，空格/其它符号分隔）；中键粘贴（Linux 主选区优先并回退普通剪贴板，macOS pbpaste）。",
    "拖选到终端上/下边缘自动滚动（每 tick 2 行）；Esc 取消拖选或分割拖动（分割比例恢复）；鼠标 Up 丢失或终端失焦时结束拖动，拖选保留文本、分割拖动恢复原比例。",
    "右键在模态框内等价 Esc（永不确认）；弹窗按钮/行左键点击；点击模态框外默认不关闭也不穿透，general.modal_click_outside_closes=true 时对非受保护弹窗按 Esc 取消（Confirm 仅取消，不执行动作）。",
    "滚轮：终端回滚、侧栏/SFTP 列表、弹窗列表与表单字段、Help/QuickHelp 按行滚动；模态打开时滚轮不穿透终端。",
    "最大化：Mod+f 切换 ZOOM（状态栏 ZOOM 与右上角徽标）；最大化下方向键先退出缩放并保留当前焦点。",
    "容器焦点：Mod+a 聚焦父容器时状态栏显示“终端(容器)”，Split 分割线用 focus 色粗线、Tabbed/Stacked 标题条用 focus 色高亮。",
    "远端鼠标转发：v0.6 不支持向远端程序转发鼠标事件；鼠标始终用于本地选择/滚动/界面操作。",
];

/// 帮助搜索与冲突诊断的说明行。
const HELP_DIAGNOSTIC_LINES: &[&str] = &[
    "帮助搜索：完整手册按 / 输入查询；Enter/n 循环下一匹配（末尾回绕首个），N 反向；有匹配提示“匹配 k/n”，无匹配提示“帮助中未找到 …”且不移动。",
    "QuickHelp 在上下文/全局/窗口键表被截断时会在末尾提示“仅显示常用项，完整见 H 或 F1”。",
    "按键冲突诊断：下列小节汇总当前覆盖与默认绑定/其它覆盖的冲突；无冲突时显示“未检测到按键冲突”。",
];

/// 把终端探测与适配建议加入帮助（`?` 用 compact，`H` 完整展示）。
fn push_terminal_adaptation_lines(out: &mut Vec<HelpLine>, app: &App, width: usize, compact: bool) {
    let diag = app.terminal_diagnostics();
    out.push(HelpLine { text: "终端与按键适配".to_string(), style: HelpStyle::Header });
    for part in wrap_text(&diag.summary_line(), width, "  ") {
        out.push(HelpLine { text: format!("  {part}"), style: HelpStyle::Dim });
    }
    if compact {
        if let Some(advice) = diag.advice.first() {
            for part in wrap_text(&format!("建议：{advice}"), width, "  ") {
                out.push(HelpLine { text: format!("  {part}"), style: HelpStyle::Normal });
            }
        }
        return;
    }
    for advice in &diag.advice {
        for part in wrap_text(&format!("建议：{advice}"), width, "  ") {
            out.push(HelpLine { text: format!("  {part}"), style: HelpStyle::Normal });
        }
    }
    for part in wrap_text(
        "WTUI_SUPER_KEYS=1/0 与 WTUI_KEYBOARD_PROTOCOL=kitty|kitty-enhanced 仅用于确认探测，不会自动启用终端协议；Super 标签随平台显示为 Cmd/Super/Win。",
        width,
        "  ",
    ) {
        out.push(HelpLine { text: format!("  {part}"), style: HelpStyle::Dim });
    }
    for part in wrap_text(ALTGR_NOTE, width, "  ") {
        out.push(HelpLine { text: format!("  {part}"), style: HelpStyle::Dim });
    }
}

/// 截断速查绑定列表；返回是否发生截断（供末尾提示）。
fn truncate_quick_bindings(refs: &mut Vec<ResolvedBinding>, cap: usize) -> bool {
    let truncated = refs.len() > cap;
    refs.truncate(cap);
    truncated
}

/// `?` 一屏上下文速查（由同一 keymap 数据源生成）。
pub fn quick_help_lines(app: &App, width: usize) -> Vec<HelpLine> {
    quick_help_lines_with_caps(app, width, 12, 10, 10)
}

/// 可指定各绑定表截断上限的 QuickHelp 生成器（默认值为常用上限；便于测试截断提示）。
fn quick_help_lines_with_caps(
    app: &App,
    width: usize,
    current_cap: usize,
    global_cap: usize,
    window_cap: usize,
) -> Vec<HelpLine> {
    let width = width.max(16);
    let mut out = Vec::new();
    let focus = match app.focus {
        Focus::Terminal => "终端",
        Focus::Sidebar => "侧栏",
        Focus::Sftp => "SFTP",
    };
    let ws = app.active_workspace().display_name();
    let panes = app.active_workspace().visible_leaf_ids().len();
    let context_line = format!(
        "当前上下文：{}模式 · 焦点 {} · 工作区 {} · 分屏 {} 个可见 Pane",
        app.mode.label(),
        focus,
        ws,
        panes
    );
    out.push(HelpLine { text: context_line, style: HelpStyle::Header });
    let intercept = if app.mode == crate::app::Mode::Terminal {
        if app.config.general.window_mod_in_terminal {
            "拦截"
        } else {
            "直通远端"
        }
    } else {
        "拦截"
    };
    out.push(HelpLine {
        text: format!(
            "  生效 Mod：{} · Terminal 窗口键：{}（window_mod_in_terminal={}）",
            app.effective_window_mod.label_for(app.platform),
            intercept,
            app.config.general.window_mod_in_terminal
        ),
        style: HelpStyle::Dim,
    });
    out.push(HelpLine { text: format!("  {}", keyboard_protocol_summary(app)), style: HelpStyle::Dim });
    let diag = app.terminal_diagnostics();
    out.push(HelpLine {
        text: format!(
            "  终端：{} · Super 键标签：{} · {}",
            diag.terminal.label(),
            app.platform.super_key_label(),
            diag.reason
        ),
        style: HelpStyle::Dim,
    });
    if let Some(advice) = diag.advice.first() {
        for part in wrap_text(&format!("建议：{advice}"), width, "  ") {
            out.push(HelpLine { text: format!("  {part}"), style: HelpStyle::Normal });
        }
    }
    out.push(HelpLine { text: String::new(), style: HelpStyle::Normal });
    out.push(HelpLine { text: "鼠标操作（要点）".to_string(), style: HelpStyle::Header });
    for text in [
        "  顶部菜单条单击展开、点击外关闭；主机/SFTP 行右键或 Ctrl+单击打开菜单。",
        "  终端：拖选 / 双击选词 / 中键粘贴 / 拖到上下边缘自动滚动；Esc 取消拖选或分割拖动。",
        "  滚轮：终端、侧栏/SFTP、弹窗列表与表单字段、Help/QuickHelp；模态打开时不穿透终端。",
        "  弹窗：左键按钮/行；右键按 Esc 取消；点外默认不穿透（modal_click_outside_closes=true 时取消非受保护弹窗）。",
        "  Mod+f 最大化显示 ZOOM；容器焦点高亮分割线/标题条；远端鼠标转发 v0.6 不支持。",
    ] {
        for part in wrap_text(text, width, "  ") {
            out.push(HelpLine { text: part, style: HelpStyle::Normal });
        }
    }
    out.push(HelpLine { text: String::new(), style: HelpStyle::Normal });

    let mut current: Vec<ResolvedBinding> =
        resolve_bindings_for(help_context(app), &app.key_overrides, app.platform)
            .into_iter()
            .filter(|b| !b.hidden && (b.shown)(app))
            .collect();
    current.sort_by_key(|b| b.priority);
    let mut quick_truncated = truncate_quick_bindings(&mut current, current_cap);
    pack_bindings(&mut out, "当前上下文（常用）", &current, width);

    let mut global = resolve_table_for(GLOBAL_COMMAND, &app.key_overrides, app.platform);
    global.retain(|b| !b.hidden && b.priority <= 2);
    quick_truncated |= truncate_quick_bindings(&mut global, global_cap);
    pack_bindings(&mut out, "全局快捷键", &global, width);

    let mut window = window_bindings_for(app.effective_window_mod, &app.key_overrides, app.platform);
    window.retain(|b| b.priority <= 2);
    quick_truncated |= truncate_quick_bindings(&mut window, window_cap);
    pack_bindings(
        &mut out,
        &format!("窗口 Mod（{}）", app.effective_window_mod.label_for(app.platform)),
        &window,
        width,
    );
    if quick_truncated {
        out.push(HelpLine {
            text: "  （仅显示常用项，完整见 H 或 F1）".to_string(), style: HelpStyle::Dim
        });
    }
    out.push(HelpLine {
        text: "  按 H 或 F1 查看完整手册；Esc/Enter 关闭".to_string(),
        style: HelpStyle::Dim,
    });
    out
}

/// 根据当前焦点/模式生成上下文帮助内容。
///
/// 分节显示：全局快捷键、当前上下文键位、其他面板/模式键位以及手册式说明。
pub fn help_lines(app: &App, width: usize) -> Vec<HelpLine> {
    let width = width.max(16);
    let mut out: Vec<HelpLine> = Vec::new();

    pack_bindings(
        &mut out,
        "全局快捷键（命令模式单键，任意焦点，无需前缀键）",
        &resolve_table_for(GLOBAL_COMMAND, &app.key_overrides, app.platform),
        width,
    );

    let ctx = help_context(app);
    let ctx_title = match ctx {
        Context::CommandTerminal => "当前上下文：命令模式 · 焦点 终端",
        Context::CommandSidebar => "当前上下文：命令模式 · 焦点 侧栏",
        Context::CommandSftp => "当前上下文：命令模式 · 焦点 SFTP",
        Context::TerminalMode => "当前上下文：终端模式",
        Context::FilterInput => "当前上下文：过滤输入",
        _ => "当前上下文",
    };
    let current_bindings: Vec<ResolvedBinding> = match ctx {
        Context::CommandTerminal => {
            resolve_table_for(COMMAND_TERMINAL_EXTRA, &app.key_overrides, app.platform)
        }
        Context::CommandSidebar => resolve_table_for(COMMAND_SIDEBAR, &app.key_overrides, app.platform),
        Context::CommandSftp => resolve_table_for(COMMAND_SFTP, &app.key_overrides, app.platform),
        Context::TerminalMode => resolve_table_for(TERMINAL_MODE, &app.key_overrides, app.platform),
        Context::FilterInput => resolve_table_for(FILTER_INPUT, &app.key_overrides, app.platform),
        _ => Vec::new(),
    };
    pack_bindings(&mut out, ctx_title, &current_bindings, width);

    let other_sections: [(Context, &str, &[Binding]); 10] = [
        (Context::CommandTerminal, "终端焦点（命令模式）", COMMAND_TERMINAL_EXTRA),
        (Context::CommandSidebar, "侧栏（命令模式）", COMMAND_SIDEBAR),
        (Context::CommandSftp, "SFTP（命令模式）", COMMAND_SFTP),
        (Context::TerminalMode, "终端模式", TERMINAL_MODE),
        (Context::FilterInput, "过滤输入（按 / 后）", FILTER_INPUT),
        (Context::ModalForward, "端口转发管理弹窗", MODAL_FORWARD),
        (Context::ModalForwardEditor, "端口转发规则编辑弹窗", MODAL_FORWARD_EDITOR),
        (Context::ModalForwardHost, "端口转发主机选择弹窗", MODAL_FORWARD_HOST),
        (Context::ModalOverwrite, "覆盖确认弹窗", MODAL_OVERWRITE),
        (Context::ModalLocalBrowser, "本地浏览器弹窗", MODAL_LOCAL_BROWSER),
    ];
    for (section_ctx, title, table) in other_sections {
        if section_ctx == ctx {
            continue;
        }
        let refs = resolve_table_for(table, &app.key_overrides, app.platform);
        pack_bindings(&mut out, title, &refs, width);
    }

    let window_refs = window_bindings_for(app.effective_window_mod, &app.key_overrides, app.platform);
    pack_bindings(
        &mut out,
        &format!("窗口 Mod（{}）", app.effective_window_mod.label_for(app.platform)),
        &window_refs,
        width,
    );
    let intercept = if app.mode == crate::app::Mode::Terminal {
        if app.config.general.window_mod_in_terminal {
            "拦截"
        } else {
            "直通远端"
        }
    } else {
        "拦截"
    };
    out.push(HelpLine {
        text: format!(
            "  当前模式：{}；生效 Mod：{}；Terminal 窗口键：{}（window_mod_in_terminal={}）",
            app.mode.label(),
            app.effective_window_mod.label_for(app.platform),
            intercept,
            app.config.general.window_mod_in_terminal
        ),
        style: HelpStyle::Dim,
    });
    out.push(HelpLine { text: format!("  {}", keyboard_protocol_summary(app)), style: HelpStyle::Dim });

    push_terminal_adaptation_lines(&mut out, app, width, false);

    // 手册式核心说明保持紧跟终端诊断，保证既有帮助首屏内容（复制/粘贴、
    // 凭证管理、确认框等）不因新增诊断/鼠标章节被挤出首屏；新增章节随后滚动查看。
    out.push(HelpLine { text: "说明".to_string(), style: HelpStyle::Header });
    for text in MANUAL_LINES {
        for part in wrap_text(text, width, "  ") {
            out.push(HelpLine { text: format!("  {part}"), style: HelpStyle::Normal });
        }
    }

    out.push(HelpLine { text: "鼠标操作".to_string(), style: HelpStyle::Header });
    for text in MOUSE_HELP_LINES {
        for part in wrap_text(text, width, "  ") {
            out.push(HelpLine { text: format!("  {part}"), style: HelpStyle::Normal });
        }
    }

    out.push(HelpLine { text: "帮助与冲突诊断".to_string(), style: HelpStyle::Header });
    for text in HELP_DIAGNOSTIC_LINES {
        for part in wrap_text(text, width, "  ") {
            out.push(HelpLine { text: format!("  {part}"), style: HelpStyle::Normal });
        }
    }
    let conflicts = validate_overrides(&app.key_overrides);
    out.push(HelpLine { text: "按键冲突诊断".to_string(), style: HelpStyle::Header });
    if conflicts.is_empty() {
        out.push(HelpLine { text: "  未检测到按键冲突".to_string(), style: HelpStyle::Dim });
    } else {
        for conflict in conflicts {
            for part in wrap_text(&format!("  {}", conflict.message), width, "  ") {
                out.push(HelpLine { text: part, style: HelpStyle::Normal });
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{App, Focus, Mode};
    use crate::config::{AppConfig, HostConfig};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn app() -> App {
        let mut cfg = AppConfig::default();
        cfg.hosts.push(HostConfig::new("h1", "alpha", "10.0.0.1"));
        cfg.hosts.push(HostConfig::new("h2", "beta", "10.0.0.2"));
        App::new(cfg, None)
    }

    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    fn ev(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    fn mod_event(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    #[test]
    fn keymap_contexts_have_no_duplicate_key_conflicts() {
        for ctx in [
            Context::CommandTerminal,
            Context::CommandSidebar,
            Context::CommandSftp,
            Context::TerminalMode,
            Context::FilterInput,
            Context::Menu,
            Context::ModalHelp,
            Context::ModalConfirm,
            Context::ModalEditor,
            Context::ModalList,
            Context::ModalCredManager,
            Context::ModalForward,
            Context::ModalForwardEditor,
            Context::ModalForwardHost,
            Context::ModalOverwrite,
            Context::ModalLocalBrowser,
        ] {
            let bindings = bindings_for(ctx);
            for i in 0..bindings.len() {
                for j in (i + 1)..bindings.len() {
                    let a = bindings[i];
                    let b = bindings[j];
                    if a.intent == b.intent {
                        continue;
                    }
                    let hit = a.keys.iter().any(|sa| b.keys.iter().any(|sb| specs_conflict(sa, sb)));
                    assert!(
                        !hit,
                        "{ctx:?} 上下文存在语义重复按键（绑定 {} {} / {} {}）",
                        a.display, a.label, b.display, b.label
                    );
                }
            }
        }
    }

    #[test]
    fn key_bar_order_matches_binding_table() {
        let mut a = app();
        a.focus = Focus::Sidebar;
        a.sidebar_visible = true;
        let expected: Vec<String> = bindings_for(Context::CommandSidebar)
            .into_iter()
            .filter(|b| !b.hidden && (b.shown)(&a))
            .map(|b| format!("{} {}", b.display, b.label))
            .collect();
        let layout = build_key_bar(&a, 600);
        assert!(!layout.truncated, "宽终端不应截断提示栏");
        let text = layout.text();
        let mut last_pos = 0usize;
        for item in &expected {
            let pos = text.find(item.as_str()).unwrap_or_else(|| panic!("提示栏缺少 {item}: {text}"));
            assert!(pos >= last_pos, "提示栏顺序应与绑定表一致：{expected:?} vs {text}");
            last_pos = pos + item.len();
        }
    }

    #[test]
    fn hidden_bindings_are_not_in_key_bar_or_help() {
        let mut a = app();
        a.focus = Focus::Terminal;
        let text = build_key_bar(&a, 200).text();
        assert!(!text.contains("/ 过滤"), "终端焦点不显示过滤键：{text}");
        let help = help_lines(&a, 90).into_iter().map(|l| l.text).collect::<Vec<_>>().join("\n");
        let current_section = help.split("侧栏（命令模式）").next().unwrap_or_default().to_string();
        assert!(!current_section.contains("/ 过滤"), "终端上下文的隐藏绑定不应出现在帮助：{help}");
    }

    #[test]
    fn help_covers_all_non_hidden_bindings() {
        for ctx in [
            Context::CommandTerminal,
            Context::CommandSidebar,
            Context::CommandSftp,
            Context::TerminalMode,
            Context::FilterInput,
        ] {
            let mut a = app();
            a.focus = match ctx {
                Context::CommandTerminal => Focus::Terminal,
                Context::CommandSidebar => Focus::Sidebar,
                Context::CommandSftp => Focus::Sftp,
                _ => Focus::Terminal,
            };
            if ctx == Context::CommandSftp {
                a.sftp_visible = true;
                a.sftp_runtimes.insert(1, crate::app::SftpRuntime::for_test(1, "/", Vec::new()));
            }
            if ctx == Context::TerminalMode {
                a.mode = Mode::Terminal;
            }
            let help = help_lines(&a, 90).into_iter().map(|l| l.text).collect::<Vec<_>>().join("\n");
            for b in bindings_for(ctx) {
                if b.hidden {
                    continue;
                }
                let resolved = resolve_binding(b, &a.key_overrides);
                let item = format_binding(&resolved);
                assert!(help.contains(&item), "{ctx:?} 帮助缺少绑定 `{item}`：\n{help}");
            }
        }
    }

    #[test]
    fn key_bar_narrow_width_truncates_with_ellipsis() {
        let mut a = app();
        a.focus = Focus::Sidebar;
        a.sidebar_visible = true;
        for width in [40usize, 60, 80] {
            let layout = build_key_bar(&a, width);
            let text = layout.text();
            assert!(display_width(&text) <= width, "{width} 列提示栏超出宽度：{text:?}");
            assert!(layout.truncated, "{width} 列应标记截断：{text:?}");
            assert!(text.contains('…'), "{width} 列截断应带省略号：{text:?}");
            // 窄终端不显示低优先级项。
            assert!(!text.contains("g/Home"), "{width} 列不应显示低优先级项：{text:?}");
        }
        let tiny = build_key_bar(&a, 1);
        assert!(display_width(&tiny.text()) <= 1);
    }

    #[test]
    fn key_bar_enabled_predicate_dims_without_session() {
        let a = app();
        let items = key_bar_items(&a);
        let reconnect = items.iter().find(|it| it.display == "R").expect("R 应在提示栏");
        assert!(!reconnect.enabled, "无活动会话时 R 应标记为不可用/略暗");
        let layout = build_key_bar(&a, 400);
        let seg = layout.segments.iter().find(|s| s.text.starts_with("R ")).expect("R 段");
        assert!(!seg.enabled);
    }

    #[test]
    fn keymap_distinguishes_case_sensitive_letters() {
        let lower = bindings_for(Context::CommandSidebar)
            .into_iter()
            .find(|b| b.intent == Intent::SetHostPassword)
            .unwrap();
        let upper = bindings_for(Context::CommandSidebar)
            .into_iter()
            .find(|b| b.intent == Intent::SetHostKeyPassphrase)
            .unwrap();
        assert!(lower.matches(&key(KeyCode::Char('p'), KeyModifiers::NONE)));
        assert!(!lower.matches(&key(KeyCode::Char('P'), KeyModifiers::NONE)));
        assert!(upper.matches(&key(KeyCode::Char('P'), KeyModifiers::NONE)));
        assert!(!upper.matches(&key(KeyCode::Char('p'), KeyModifiers::NONE)));
    }

    #[test]
    fn intent_ids_are_unique_stable_and_cover_command_bindings() {
        let mut names = HashSet::new();
        for id in IntentId::ALL {
            assert!(names.insert(id.as_str()), "重复 intent 名：{}", id.as_str());
            assert_eq!(IntentId::parse(id.as_str()), Some(*id));
            assert!(
                id.as_str().chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'),
                "intent 名应为 snake_case：{}",
                id.as_str()
            );
        }
        for table in [GLOBAL_COMMAND, COMMAND_TERMINAL_EXTRA, COMMAND_SIDEBAR, COMMAND_SFTP] {
            for b in table {
                assert!(b.intent_id().is_some(), "命令模式绑定缺少 IntentId：{:?}", b.intent);
            }
        }
        assert_eq!(IntentId::parse("modal_close"), None, "模态/菜单/终端 intent 不允许覆盖");
        assert_eq!(IntentId::parse("no_such_intent"), None);
    }

    #[test]
    fn resolve_bindings_default_matches_static_tables() {
        let empty = KeyOverrides::new();
        for ctx in [Context::CommandTerminal, Context::CommandSidebar, Context::CommandSftp] {
            let resolved = resolve_bindings(ctx, &empty);
            let statics = bindings_for(ctx);
            assert_eq!(resolved.len(), statics.len());
            for (r, b) in resolved.iter().zip(statics.iter()) {
                assert_eq!(r.intent, b.intent);
                assert_eq!(r.keys, b.keys.to_vec());
                assert_eq!(r.display, b.display);
                assert_eq!(r.label, b.label);
                assert_eq!(r.priority, b.priority);
                assert_eq!(r.hidden, b.hidden);
            }
        }
    }

    #[test]
    fn overrides_replace_all_aliases_in_keybar_help_and_matching() {
        let mut a = app();
        a.focus = Focus::Terminal;
        let chord = KeyChord::parse("m").unwrap();
        let mut ov = KeyOverrides::new();
        ov.insert(IntentId::ScrollLineDown, chord);
        a.key_overrides = ov.clone();

        let resolved = resolve_bindings(Context::CommandTerminal, &ov);
        let b = resolved.iter().find(|b| b.intent == Intent::ScrollLineDown).unwrap();
        assert_eq!(b.keys, vec![chord.to_spec()], "多别名绑定应被单键替换全部默认别名");
        assert_eq!(b.display, "m");
        assert_eq!(b.label, "向下回滚");
        assert!(b.matches(&ev(KeyCode::Char('m'), KeyModifiers::NONE)));
        assert!(!b.matches(&ev(KeyCode::Char('j'), KeyModifiers::NONE)));
        assert!(!b.matches(&ev(KeyCode::Down, KeyModifiers::NONE)));

        let items = key_bar_items(&a);
        assert!(items.iter().any(|i| i.display == "m" && i.label == "向下回滚"), "{items:?}");
        assert!(!items.iter().any(|i| i.display == "j/↓" && i.label == "向下回滚"));
        let help = help_lines(&a, 100).into_iter().map(|l| l.text).collect::<Vec<_>>().join("\n");
        assert!(help.contains("m 向下回滚"), "帮助应使用解析后的覆盖绑定：\n{help}");
        assert!(validate_overrides(&ov).is_empty(), "m 未与默认绑定冲突");
    }

    #[test]
    fn override_conflicts_detected_against_defaults_and_other_overrides() {
        // Help 覆盖为 r：在 SFTP 上下文与默认 SftpRename(r) 撞键。
        let mut ov = KeyOverrides::new();
        ov.insert(IntentId::Help, KeyChord::parse("r").unwrap());
        let conflicts = find_binding_conflicts(Context::CommandSftp, &ov);
        assert!(
            conflicts.iter().any(|c| c.intent == IntentId::Help
                && c.other_intent.is_none()
                && c.message.contains("重命名")),
            "{conflicts:?}"
        );
        assert!(find_binding_conflicts(Context::CommandTerminal, &ov).is_empty(), "终端上下文 r 未占用");
        assert!(validate_overrides(&ov).iter().any(|c| c.context == Context::CommandSftp));

        // 两个 override 撞键。
        let mut ov2 = KeyOverrides::new();
        ov2.insert(IntentId::Help, KeyChord::parse("x").unwrap());
        ov2.insert(IntentId::Quit, KeyChord::parse("x").unwrap());
        let c = find_binding_conflicts(Context::CommandTerminal, &ov2);
        assert!(c.iter().any(|c| c.other_intent.is_some()), "{c:?}");

        // 覆盖回自己的默认键不算冲突。
        let mut ov3 = KeyOverrides::new();
        ov3.insert(IntentId::Help, KeyChord::parse("?").unwrap());
        assert!(validate_overrides(&ov3).is_empty());

        // 大小写敏感：Quit 改成大写 R 与默认 Reconnect(R) 冲突；小写 r 在终端上下文不冲突。
        let mut ov4 = KeyOverrides::new();
        ov4.insert(IntentId::Quit, KeyChord::parse("R").unwrap());
        assert!(!validate_overrides(&ov4).is_empty());
        let mut ov5 = KeyOverrides::new();
        ov5.insert(IntentId::Quit, KeyChord::parse("r").unwrap());
        assert!(!validate_overrides(&ov5).iter().any(|c| c.context == Context::CommandTerminal));
    }

    #[test]
    fn static_uppercase_bindings_use_canonical_chords_and_clipboard_matches_both_forms() {
        let reconnect = GLOBAL_COMMAND.iter().find(|b| b.intent == Intent::Reconnect).unwrap();
        assert_eq!(reconnect.keys, &[crate::keybind::KeySpec::parse("R").unwrap()]);
        assert_eq!(reconnect.keys, &[crate::keybind::KeySpec::upper('R')]);
        assert!(reconnect.matches(&ev(KeyCode::Char('R'), KeyModifiers::NONE)));
        assert!(reconnect.matches(&ev(KeyCode::Char('r'), KeyModifiers::SHIFT)));
        assert!(!reconnect.matches(&ev(KeyCode::Char('r'), KeyModifiers::NONE)));

        let copy = TERMINAL_MODE.iter().find(|b| b.intent == Intent::Copy).unwrap();
        assert!(copy.matches(&ev(KeyCode::Char('C'), KeyModifiers::CONTROL | KeyModifiers::SHIFT)));
        assert!(copy.matches(&ev(KeyCode::Char('c'), KeyModifiers::CONTROL | KeyModifiers::SHIFT)));
        assert!(!copy.matches(&ev(KeyCode::Char('c'), KeyModifiers::CONTROL)));
        assert!(copy.matches(&ev(KeyCode::Char('c'), KeyModifiers::SUPER)));
    }

    #[test]
    fn digit_session_binding_is_in_keybar_help_and_matches_1_to_9() {
        let mut a = app();
        a.create_session_record(HostConfig::new("h1", "alpha", "10.0.0.1"));
        let binding = GLOBAL_COMMAND.iter().find(|b| b.intent == Intent::SelectSession).expect("1-9 绑定");
        assert_eq!(binding.display, "1-9");
        for d in '1'..='9' {
            assert!(binding.matches(&ev(KeyCode::Char(d), KeyModifiers::NONE)), "应匹配数字 {d}");
        }
        assert!(!binding.matches(&ev(KeyCode::Char('0'), KeyModifiers::NONE)));
        let items = key_bar_items(&a);
        let item = items
            .iter()
            .find(|i| i.display == "1-9")
            .unwrap_or_else(|| panic!("提示栏应包含 1-9：{items:?}"));
        assert_eq!(item.label, "切换会话");
        assert!(item.enabled, "有活动会话时 1-9 应可用");
        let help = help_lines(&a, 120).into_iter().map(|l| l.text).collect::<Vec<_>>().join("\n");
        assert!(help.contains("1-9 切换会话"), "帮助应列出 1-9 切换会话：\n{help}");
        // 无会话时仍展示但标记不可用。
        let empty = app();
        let items = key_bar_items(&empty);
        assert!(items.iter().any(|i| i.display == "1-9" && !i.enabled));
    }
    #[test]
    fn r8_parse_keybindings_valid_invalid_conflicts_and_aliases() {
        let mut raw = BTreeMap::new();
        raw.insert("quit".to_string(), "z".to_string());
        raw.insert("set_password".to_string(), "Y".to_string());
        raw.insert("focus_next".to_string(), "N".to_string());
        let (ov, errs) = parse_keybindings(&raw);
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(ov.get(&IntentId::Quit), Some(&KeyChord::parse("z").unwrap()));
        assert_eq!(ov.get(&IntentId::SetHostPassword), Some(&KeyChord::parse("Y").unwrap()));
        assert_eq!(ov.get(&IntentId::CycleFocusNext), Some(&KeyChord::parse("N").unwrap()));

        // 非法键名（带修饰键）。
        let mut raw = BTreeMap::new();
        raw.insert("help".to_string(), "hyper+q".to_string());
        let (ov, errs) = parse_keybindings(&raw);
        assert!(ov.is_empty() && errs.len() == 1);
        assert!(errs[0].contains("help") && errs[0].contains("无效"), "{errs:?}");

        // 未知 / 不可覆盖 intent。
        let mut raw = BTreeMap::new();
        raw.insert("nope".to_string(), "z".to_string());
        raw.insert("modal_close".to_string(), "x".to_string());
        let (ov, errs) = parse_keybindings(&raw);
        assert!(ov.is_empty());
        assert!(errs.iter().any(|e| e.contains("nope") && e.contains("未知或不可覆盖")), "{errs:?}");
        assert!(errs.iter().any(|e| e.contains("modal_close")), "{errs:?}");

        // 与默认绑定冲突：help = r 在 SFTP 上下文撞重命名。
        let mut raw = BTreeMap::new();
        raw.insert("help".to_string(), "r".to_string());
        let (ov, errs) = parse_keybindings(&raw);
        assert!(ov.is_empty(), "冲突条目应被忽略");
        assert!(
            errs.iter().any(|e| e.contains("help") && e.contains("冲突") && e.contains("重命名")),
            "{errs:?}"
        );

        // 与另一 override 冲突：BTreeMap 中 help 先于 quit，help=z 生效，quit=z 被拒绝。
        let mut raw = BTreeMap::new();
        raw.insert("help".to_string(), "z".to_string());
        raw.insert("quit".to_string(), "z".to_string());
        let (ov, errs) = parse_keybindings(&raw);
        assert_eq!(ov.get(&IntentId::Help), Some(&KeyChord::parse("z").unwrap()));
        assert_eq!(ov.get(&IntentId::Quit), None);
        assert!(errs.iter().any(|e| e.contains("quit") && e.contains("冲突")), "{errs:?}");

        // 其余合法条目继续生效：一个非法条目不影响另一个。
        let mut raw = BTreeMap::new();
        raw.insert("help".to_string(), "hyper+q".to_string());
        raw.insert("quit".to_string(), "z".to_string());
        let (ov, errs) = parse_keybindings(&raw);
        assert_eq!(ov.len(), 1);
        assert_eq!(ov.get(&IntentId::Quit), Some(&KeyChord::parse("z").unwrap()));
        assert_eq!(errs.len(), 1);
    }

    #[test]
    fn window_mod_auto_is_conservative_and_explicit_values_work() {
        assert_eq!(effective_window_mod("auto", false), WindowMod::Alt);
        assert_eq!(effective_window_mod("auto", true), WindowMod::Super);
        assert_eq!(effective_window_mod("super", false), WindowMod::Super);
        assert_eq!(effective_window_mod("alt", true), WindowMod::Alt);
        assert_eq!(effective_window_mod("ctrl+alt", false), WindowMod::CtrlAlt);
        assert_eq!(effective_window_mod("ctrl+shift", false), WindowMod::CtrlShift);
        assert_eq!(WindowMod::CtrlAlt.modifiers(), KeyModifiers::CONTROL | KeyModifiers::ALT);
    }

    #[test]
    fn auto_mod_uses_enabled_protocol_and_env_overrides_with_safe_fallback() {
        // (a) 无协议、无 env：安全回退 Alt。
        assert!(!resolve_super_keyboard_support(false, None, None));
        assert_eq!(
            effective_window_mod("auto", resolve_super_keyboard_support(false, None, None)),
            WindowMod::Alt
        );
        // (b)/(d) 协议实际启用成功才选 Super；启用失败/不可用仍回退 Alt。
        assert!(resolve_super_keyboard_support(true, None, None));
        assert_eq!(
            effective_window_mod("auto", resolve_super_keyboard_support(true, None, None)),
            WindowMod::Super
        );
        // (c) env 显式覆盖优先于实际协议状态。
        assert!(resolve_super_keyboard_support(false, Some("1"), None));
        assert!(!resolve_super_keyboard_support(true, Some("0"), None));
        assert!(resolve_super_keyboard_support(false, None, Some("kitty")));
        assert!(resolve_super_keyboard_support(false, None, Some("kitty-enhanced")));
        assert!(!resolve_super_keyboard_support(false, None, Some("xterm")));
        assert!(
            !resolve_super_keyboard_support(false, Some("0"), Some("kitty")),
            "WTUI_SUPER_KEYS=0 应优先于协议显式标记"
        );
        assert_eq!(super_keyboard_support_source(true, None, None), "增强键盘协议已启用");
        assert_eq!(super_keyboard_support_source(false, None, None), "增强键盘协议未启用/不可用");
        assert_eq!(super_keyboard_support_source(true, Some("0"), None), "WTUI_SUPER_KEYS=0 环境覆盖");
    }

    #[test]
    fn window_shift_digit_bindings_accept_legacy_symbols_for_alt_ctrlalt_and_super() {
        let empty = KeyOverrides::new();
        let pairs = [
            ('!', '1'),
            ('@', '2'),
            ('#', '3'),
            ('$', '4'),
            ('%', '5'),
            ('^', '6'),
            ('&', '7'),
            ('*', '8'),
            ('(', '9'),
        ];
        for wm in [WindowMod::Alt, WindowMod::CtrlAlt, WindowMod::Super] {
            let base = wm.modifiers();
            for (symbol, digit) in pairs {
                let expected = match digit {
                    '1' => Intent::WindowMoveToWorkspace1,
                    '2' => Intent::WindowMoveToWorkspace2,
                    '3' => Intent::WindowMoveToWorkspace3,
                    '4' => Intent::WindowMoveToWorkspace4,
                    '5' => Intent::WindowMoveToWorkspace5,
                    '6' => Intent::WindowMoveToWorkspace6,
                    '7' => Intent::WindowMoveToWorkspace7,
                    '8' => Intent::WindowMoveToWorkspace8,
                    '9' => Intent::WindowMoveToWorkspace9,
                    _ => unreachable!(),
                };
                assert_eq!(
                    window_intent_for_key(
                        &mod_event(KeyCode::Char(digit), base | KeyModifiers::SHIFT),
                        wm,
                        &empty
                    ),
                    Some(expected),
                    "{wm:?} CSI-u Shift+{digit}"
                );
                assert_eq!(
                    window_intent_for_key(
                        &mod_event(KeyCode::Char(symbol), base | KeyModifiers::SHIFT),
                        wm,
                        &empty
                    ),
                    Some(expected),
                    "{wm:?} legacy {symbol}+SHIFT"
                );
                assert_eq!(
                    window_intent_for_key(&mod_event(KeyCode::Char(symbol), base), wm, &empty),
                    None,
                    "{wm:?} 无 SHIFT 的 {symbol} 不应移动工作区"
                );
                assert_eq!(
                    window_intent_for_key(&mod_event(KeyCode::Char(digit), base), wm, &empty)
                        .map(|i| i != expected),
                    Some(true),
                    "{wm:?} 无 SHIFT 的 {digit} 应保留切换工作区语义"
                );
            }
        }
    }

    #[test]
    fn child_switch_bindings_are_in_quick_help_full_help_and_key_bar() {
        let mut a = app();
        a.effective_window_mod = WindowMod::Alt;
        a.config.general.window_mod_key = "alt".to_string();
        let empty = KeyOverrides::new();

        assert_eq!(
            window_intent_for_key(&mod_event(KeyCode::Char('['), KeyModifiers::ALT), WindowMod::Alt, &empty),
            Some(Intent::WindowPrevChild)
        );
        assert_eq!(
            window_intent_for_key(&mod_event(KeyCode::Char(']'), KeyModifiers::ALT), WindowMod::Alt, &empty),
            Some(Intent::WindowNextChild)
        );

        let quick =
            quick_help_lines(&a, 120).into_iter().map(|line| line.text).collect::<Vec<_>>().join("\n");
        assert!(quick.contains("Alt+[ 上一个容器子项"), "quick help 缺少上一个子项：\n{quick}");
        assert!(quick.contains("Alt+] 下一个容器子项"), "quick help 缺少下一个子项：\n{quick}");

        let help = help_lines(&a, 120).into_iter().map(|line| line.text).collect::<Vec<_>>().join("\n");
        assert!(help.contains("Alt+[ 上一个容器子项"), "完整帮助缺少上一个子项：\n{help}");
        assert!(help.contains("Alt+] 下一个容器子项"), "完整帮助缺少下一个子项：\n{help}");
        assert!(
            help.contains("窗口 Mod+[ / ] 循环当前/嵌套 Tabbed/Stacked 子项"),
            "手册说明缺少容器切换：\n{help}"
        );

        let items = key_bar_items(&a);
        assert!(
            items
                .iter()
                .any(|item| item.display == "Alt+[/Alt+]" && item.label == "容器子项" && item.enabled),
            "状态栏键位提示缺少容器子项切换：{items:?}"
        );
    }

    #[test]
    fn window_bindings_cover_required_keys_and_override_with_full_modifiers() {
        let empty = KeyOverrides::new();
        let alt = window_bindings(WindowMod::Alt, &empty);
        assert!(alt
            .iter()
            .any(|b| b.intent == Intent::WindowFocusLeft
                && b.matches(&ev(KeyCode::Char('h'), KeyModifiers::ALT))));
        assert!(alt.iter().any(|b| b.intent == Intent::WindowSplitVertical
            && b.matches(&ev(KeyCode::Char('v'), KeyModifiers::ALT))
            && !b.matches(&ev(KeyCode::Char('V'), KeyModifiers::ALT | KeyModifiers::SHIFT))));
        assert!(alt.iter().any(|b| b.intent == Intent::WindowClosePane
            && b.matches(&ev(KeyCode::Char('q'), KeyModifiers::ALT | KeyModifiers::SHIFT))));
        assert!(!alt
            .iter()
            .any(|b| b.intent == Intent::WindowClosePane
                && b.matches(&ev(KeyCode::Char('c'), KeyModifiers::ALT))));
        assert_eq!(
            window_intent_for_key(&ev(KeyCode::Char('1'), KeyModifiers::ALT), WindowMod::Alt, &empty),
            Some(Intent::WindowWorkspace1)
        );
        assert_eq!(
            window_intent_for_key(
                &ev(KeyCode::Char('1'), KeyModifiers::ALT | KeyModifiers::SHIFT),
                WindowMod::Alt,
                &empty
            ),
            Some(Intent::WindowMoveToWorkspace1)
        );
        // 显式 Super 模式下 Super+v/b 让位给粘贴，仅保留 Shift 别名。
        let sup = window_bindings(WindowMod::Super, &empty);
        assert!(sup.iter().any(|b| b.intent == Intent::WindowSplitVertical
            && b.matches(&ev(KeyCode::Char('V'), KeyModifiers::SUPER | KeyModifiers::SHIFT))
            && !b.matches(&ev(KeyCode::Char('v'), KeyModifiers::SUPER))));
        assert!(sup.iter().any(|b| b.intent == Intent::WindowLayoutSplit
            && b.matches(&ev(KeyCode::Char(' '), KeyModifiers::SUPER | KeyModifiers::SHIFT))));

        let mut ov = KeyOverrides::new();
        ov.insert(IntentId::WindowFocusLeft, KeyChord::parse("ctrl+alt+h").unwrap());
        let resolved = window_bindings(WindowMod::Alt, &ov);
        let b = resolved.iter().find(|b| b.intent == Intent::WindowFocusLeft).unwrap();
        assert_eq!(b.keys, vec![KeySpec::parse("ctrl+alt+h").unwrap()]);
        assert!(b.display.contains("Ctrl+Alt+H") || b.display.contains("Ctrl+Alt+h"));
        assert_eq!(
            window_intent_for_key(
                &ev(KeyCode::Char('h'), KeyModifiers::CONTROL | KeyModifiers::ALT),
                WindowMod::Alt,
                &ov
            ),
            Some(Intent::WindowFocusLeft)
        );
    }

    #[test]
    fn window_override_conflicts_are_reported() {
        let mut ov = KeyOverrides::new();
        ov.insert(IntentId::WindowFocusLeft, KeyChord::parse("alt+j").unwrap());
        let conflicts = validate_overrides(&ov);
        assert!(
            conflicts
                .iter()
                .any(|c| c.context == Context::WindowMod && c.intent == IntentId::WindowFocusLeft),
            "{conflicts:?}"
        );
        let mut raw = BTreeMap::new();
        raw.insert("focus_left".to_string(), "super+alt+j".to_string());
        raw.insert("focus_right".to_string(), "super+alt+j".to_string());
        let (ov, errs) = parse_keybindings(&raw);
        assert_eq!(ov.len(), 1, "后一个冲突覆盖应被拒绝");
        assert!(errs.iter().any(|e| e.contains("冲突")), "{errs:?}");
    }

    #[test]
    fn window_split_aliases_only_exist_for_conflict_modes_and_ctrlshift_has_safe_alias() {
        let empty = KeyOverrides::new();
        let alt = window_bindings_for(WindowMod::Alt, &empty, Platform::Linux);
        let alt_split = alt.iter().find(|b| b.intent == Intent::WindowSplitVertical).unwrap();
        assert_eq!(alt_split.keys, vec![KeySpec::parse("alt+v").unwrap()]);
        assert_eq!(alt_split.display, "Alt+v");

        let ctrl_alt = window_bindings_for(WindowMod::CtrlAlt, &empty, Platform::Linux);
        let ca_split = ctrl_alt.iter().find(|b| b.intent == Intent::WindowSplitVertical).unwrap();
        assert_eq!(ca_split.keys, vec![KeySpec::parse("ctrl+alt+v").unwrap()]);

        let sup = window_bindings_for(WindowMod::Super, &empty, Platform::MacOs);
        let sup_split = sup.iter().find(|b| b.intent == Intent::WindowSplitVertical).unwrap();
        assert_eq!(sup_split.keys.len(), 1, "Super+v 被 Cmd+V 抢占，不应仍作为分屏主键");
        assert!(sup_split.matches(&ev(KeyCode::Char('V'), KeyModifiers::SUPER | KeyModifiers::SHIFT)));
        assert!(!sup_split.matches(&ev(KeyCode::Char('v'), KeyModifiers::SUPER)));
        assert_eq!(sup_split.display, "Cmd+Shift+v");
        let sup_h = sup.iter().find(|b| b.intent == Intent::WindowSplitHorizontal).unwrap();
        assert!(sup_h.matches(&ev(KeyCode::Char('B'), KeyModifiers::SUPER | KeyModifiers::SHIFT)));
        // Mod+Shift+space 切回 Split 不受分屏别名调整影响。
        assert!(sup
            .iter()
            .find(|b| b.intent == Intent::WindowLayoutSplit)
            .unwrap()
            .matches(&ev(KeyCode::Char(' '), KeyModifiers::SUPER | KeyModifiers::SHIFT)));

        let ctrl_shift = window_bindings_for(WindowMod::CtrlShift, &empty, Platform::Linux);
        let cs_split = ctrl_shift.iter().find(|b| b.intent == Intent::WindowSplitVertical).unwrap();
        assert_eq!(
            cs_split.keys,
            vec![KeySpec {
                code: KeyCode::Char('v'),
                modifiers: KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT,
            }],
            "Ctrl+Shift 模式应改用无冲突替代键位"
        );
        assert!(cs_split.matches(&ev(
            KeyCode::Char('v'),
            KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT
        )));
        assert!(!cs_split.matches(&ev(KeyCode::Char('v'), KeyModifiers::CONTROL | KeyModifiers::SHIFT)));
        assert_eq!(cs_split.display, "Ctrl+Alt+Shift+v");
        let cs_h = ctrl_shift.iter().find(|b| b.intent == Intent::WindowSplitHorizontal).unwrap();
        assert!(cs_h.matches(&ev(
            KeyCode::Char('b'),
            KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT
        )));
        assert!(ctrl_shift
            .iter()
            .find(|b| b.intent == Intent::WindowLayoutSplit)
            .unwrap()
            .matches(&ev(KeyCode::Char(' '), KeyModifiers::CONTROL | KeyModifiers::SHIFT)));
        assert!(validate_overrides(&empty).is_empty(), "默认绑定不应包含保留剪贴板快捷键冲突");
    }

    #[test]
    fn reserved_clipboard_and_esc_window_overrides_are_rejected() {
        for (chord, expected) in
            [("ctrl+shift+c", "复制"), ("ctrl+shift+v", "粘贴"), ("super+c", "复制"), ("super+v", "粘贴")]
        {
            let mut ov = KeyOverrides::new();
            ov.insert(IntentId::WindowFocusLeft, KeyChord::parse(chord).unwrap());
            let conflicts = find_window_conflicts(WindowMod::Alt, &ov);
            assert!(
                conflicts.iter().any(|c| c.intent == IntentId::WindowFocusLeft
                    && c.message.contains("保留的剪贴板")
                    && c.message.contains(expected)),
                "{chord}: {conflicts:?}"
            );
        }

        let mut ov = KeyOverrides::new();
        ov.insert(IntentId::WindowSplitVertical, KeyChord::parse("ctrl+shift+v").unwrap());
        let conflicts = find_window_conflicts(WindowMod::CtrlShift, &ov);
        assert!(conflicts.iter().any(|c| c.message.contains("保留的剪贴板粘贴")), "{conflicts:?}");

        let mut ov = KeyOverrides::new();
        ov.insert(IntentId::WindowFocusLeft, KeyChord::parse("esc").unwrap());
        let conflicts = find_window_conflicts(WindowMod::Alt, &ov);
        assert!(
            conflicts.iter().any(|c| c.intent == IntentId::WindowFocusLeft
                && c.message.contains("Esc")
                && c.message.contains("终端模式")),
            "{conflicts:?}"
        );

        let mut raw = BTreeMap::new();
        raw.insert("focus_left".to_string(), "esc".to_string());
        raw.insert("split_vertical".to_string(), "ctrl+shift+v".to_string());
        let (ov, errs) = parse_keybindings(&raw);
        assert!(ov.is_empty(), "保留键冲突的覆盖应被忽略：{ov:?}");
        assert!(errs.iter().any(|e| e.contains("focus_left") && e.contains("Esc")), "{errs:?}");
        assert!(errs.iter().any(|e| e.contains("split_vertical") && e.contains("剪贴板粘贴")), "{errs:?}");
    }

    #[test]
    fn command_mode_overrides_cannot_shadow_reserved_clipboard_shortcuts() {
        let mut ov = KeyOverrides::new();
        ov.insert(IntentId::Help, KeyChord::parse("ctrl+shift+v").unwrap());
        let conflicts = find_binding_conflicts(Context::CommandTerminal, &ov);
        assert!(
            conflicts.iter().any(|c| c.intent == IntentId::Help && c.message.contains("保留的剪贴板粘贴")),
            "{conflicts:?}"
        );
        assert_eq!(
            validate_overrides(&ov)
                .iter()
                .filter(|c| c.intent == IntentId::Help && c.message.contains("保留的剪贴板"))
                .count(),
            1,
            "跨命令焦点只应报告一次保留快捷键冲突"
        );

        let mut raw = BTreeMap::new();
        raw.insert("help".to_string(), "super+c".to_string());
        raw.insert("quit".to_string(), "z".to_string());
        let (ov, errs) = parse_keybindings(&raw);
        assert_eq!(ov.len(), 1, "仅合法 quit 生效：{ov:?}");
        assert!(ov.contains_key(&IntentId::Quit));
        assert!(!ov.contains_key(&IntentId::Help));
        assert!(errs.iter().any(|e| e.contains("help") && e.contains("保留的剪贴板复制")), "{errs:?}");
    }

    #[test]
    fn terminal_diagnostics_cover_auto_reasons_advice_and_never_echo_env() {
        let iterm =
            crate::platform::TerminalEnv::from_values(Some("iTerm.app"), Some("xterm-256color"), None, None);
        let fallback = effective_window_mod("auto", false);
        let diag = build_terminal_diagnostics(&iterm, "auto", false, fallback, Platform::MacOs);
        assert_eq!(diag.terminal, TerminalKind::Iterm2);
        assert_eq!(diag.effective_mod, WindowMod::Alt);
        assert!(diag.reason.contains("auto 回退 Alt"), "{}", diag.reason);
        assert!(diag.advice.iter().any(|a| a.contains("Option as Meta")), "{:?}", diag.advice);
        assert!(diag.plain_text().contains("终端：iTerm2"));
        assert!(diag.plain_text().contains("平台：macOS"));

        let kitty = crate::platform::TerminalEnv::from_values(Some("kitty"), Some("xterm-kitty"), None, None);
        let confirmed = build_terminal_diagnostics(
            &kitty,
            "auto",
            true,
            effective_window_mod("auto", true),
            Platform::Linux,
        );
        assert_eq!(confirmed.effective_mod, WindowMod::Super);
        assert!(confirmed.reason.contains("auto 选择 Super"), "{}", confirmed.reason);
        assert!(confirmed.advice.iter().any(|a| a.contains("WTUI_SUPER_KEYS=1")), "{:?}", confirmed.advice);

        let tmux = crate::platform::TerminalEnv::from_values(None, Some("tmux-256color"), None, None);
        let tmux_diag = build_terminal_diagnostics(&tmux, "alt", false, WindowMod::Alt, Platform::Linux);
        assert_eq!(tmux_diag.terminal, TerminalKind::Tmux);
        assert!(tmux_diag.reason.contains("显式配置 window_mod_key=alt"), "{}", tmux_diag.reason);
        assert!(tmux_diag.advice.iter().any(|a| a.contains("extended-keys")), "{:?}", tmux_diag.advice);

        let ctrl_alt =
            build_terminal_diagnostics(&iterm, "ctrl+alt", false, WindowMod::CtrlAlt, Platform::MacOs);
        assert!(ctrl_alt.advice.iter().any(|a| a.contains("AltGr")), "{:?}", ctrl_alt.advice);
        let ctrl_shift =
            build_terminal_diagnostics(&iterm, "ctrl+shift", false, WindowMod::CtrlShift, Platform::Linux);
        assert!(
            ctrl_shift.advice.iter().any(|a| a.contains("Ctrl+Alt+Shift+v/b")),
            "{:?}",
            ctrl_shift.advice
        );

        // 诊断只输出分类与固定建议，绝不回显原始环境值（即使其中含敏感标记）。
        let sentinel = "ENV_SENTINEL_MUST_NOT_APPEAR_9f3d";
        let env = crate::platform::TerminalEnv::from_values(
            Some(sentinel),
            Some(sentinel),
            Some("0"),
            Some(sentinel),
        );
        let safe = build_terminal_diagnostics(&env, "auto", false, WindowMod::Alt, Platform::Linux);
        assert!(!safe.plain_text().contains(sentinel), "诊断不应回显环境原文：{}", safe.plain_text());
    }

    #[test]
    fn platform_labels_stay_consistent_across_keybar_help_and_quickhelp() {
        for (platform, expected) in
            [(Platform::MacOs, "Cmd"), (Platform::Linux, "Super"), (Platform::Windows, "Win")]
        {
            let mut a = app();
            a.platform = platform;
            a.effective_window_mod = WindowMod::Super;
            a.terminal_env = crate::platform::TerminalEnv::from_values(
                Some("iTerm.app"),
                Some("xterm-256color"),
                None,
                None,
            );
            a.super_keyboard_confirmed = false;
            let items = key_bar_items(&a);
            assert!(items.iter().any(|i| i.display == format!("Mod:{expected}")), "{platform:?}: {items:?}");
            let help = help_lines(&a, 120).into_iter().map(|l| l.text).collect::<Vec<_>>().join("\n");
            assert!(help.contains(&format!("窗口 Mod（{expected}）")), "{platform:?}:\n{help}");
            assert!(help.contains("终端与按键适配"), "{platform:?}:\n{help}");
            assert!(help.contains("终端：iTerm2"), "{platform:?}:\n{help}");
            assert!(help.contains("WTUI_SUPER_KEYS"), "{platform:?}:\n{help}");
            let quick = quick_help_lines(&a, 120).into_iter().map(|l| l.text).collect::<Vec<_>>().join("\n");
            assert!(quick.contains(&format!("生效 Mod：{expected}")), "{platform:?}:\n{quick}");
            assert!(quick.contains("终端：iTerm2"), "{platform:?}:\n{quick}");
            assert!(quick.contains(&format!("Super 键标签：{expected}")), "{platform:?}:\n{quick}");
            assert!(!quick.contains("Mod:Super") || expected == "Super", "不得混用标签：\n{quick}");
        }

        // 默认窗口键与覆盖键都必须使用同一平台标签。
        let mut a = app();
        a.platform = Platform::MacOs;
        a.effective_window_mod = WindowMod::Super;
        a.key_overrides.insert(IntentId::WindowFocusLeft, KeyChord::parse("super+h").unwrap());
        let help = help_lines(&a, 140).into_iter().map(|l| l.text).collect::<Vec<_>>().join("\n");
        assert!(help.contains("Cmd+H 焦点左移"), "覆盖键应显示 Cmd：\n{help}");
        assert!(!help.contains("Super+H"), "同一界面不应混用 Super+H：\n{help}");
    }

    #[test]
    fn help_has_mouse_section_search_notes_and_conflict_diagnostics() {
        let mut a = app();
        let sid = a.create_session_record(a.hosts[0].clone());
        a.active = a.record_index_by_id(sid);
        a.focus = Focus::Terminal;
        let help = help_lines(&a, 400).into_iter().map(|l| l.text).collect::<Vec<_>>().join("\n");
        for needle in [
            "鼠标操作",
            "顶部菜单条",
            "主机/SFTP 行",
            "终端选区",
            "双击选词",
            "中键粘贴",
            "拖选到终端上/下边缘自动滚动",
            "Esc 取消拖选或分割拖动",
            "滚轮",
            "弹窗列表与表单字段",
            "Help/QuickHelp",
            "右键在模态框内等价 Esc",
            "modal_click_outside_closes=true",
            "Mod+f 切换 ZOOM",
            "容器焦点",
            "远端鼠标转发",
            "帮助搜索",
            "Enter/n 循环下一匹配",
            "QuickHelp",
            "按键冲突诊断",
            "未检测到按键冲突",
        ] {
            assert!(help.contains(needle), "完整帮助缺少“{needle}”：\n{help}");
        }
        assert!(validate_overrides(&a.key_overrides).is_empty(), "默认绑定不应有冲突");

        // 注入一个与默认窗口键冲突的覆盖：帮助应列出同一份冲突摘要，且不打印秘密。
        a.key_overrides.insert(IntentId::WindowFocusLeft, KeyChord::parse("alt+j").unwrap());
        let conflicts = validate_overrides(&a.key_overrides);
        assert!(!conflicts.is_empty(), "alt+j 应与默认窗口焦点键冲突");
        let help = help_lines(&a, 400).into_iter().map(|l| l.text).collect::<Vec<_>>().join("\n");
        assert!(help.contains("按键冲突诊断"), "{help}");
        assert!(
            !help.lines().any(|line| line.trim() == "未检测到按键冲突"),
            "存在冲突时不应输出“未检测到按键冲突”诊断行：\n{help}"
        );
        assert!(help.contains(&conflicts[0].message), "帮助应使用当前冲突摘要：\n{help}");
        assert!(help.contains("focus_left"), "{help}");
    }

    #[test]
    fn quick_help_mouse_points_and_truncation_notice_cover_all_tables() {
        let mut a = app();
        let sid = a.create_session_record(a.hosts[0].clone());
        a.active = a.record_index_by_id(sid);
        a.focus = Focus::Terminal;
        let quick = quick_help_lines(&a, 400).into_iter().map(|l| l.text).collect::<Vec<_>>().join("\n");
        for needle in [
            "鼠标操作（要点）",
            "顶部菜单条",
            "主机/SFTP 行",
            "中键粘贴",
            "拖到上下边缘自动滚动",
            "Esc 取消拖选或分割拖动",
            "滚轮",
            "表单字段",
            "modal_click_outside_closes=true",
            "Mod+f 最大化显示 ZOOM",
            "容器焦点高亮",
            "远端鼠标转发 v0.6 不支持",
        ] {
            assert!(quick.contains(needle), "QuickHelp 缺少“{needle}”：\n{quick}");
        }

        // 三张绑定表都未截断时不显示提示。
        let full = quick_help_lines_with_caps(&a, 400, usize::MAX, usize::MAX, usize::MAX)
            .into_iter()
            .map(|l| l.text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!full.contains("仅显示常用项"), "未截断时不应出现截断提示：\n{full}");

        // 任一表被截断时都应在末尾追加提示；当前上下文/全局/窗口表分别覆盖。
        for (current, global, window) in [
            (0usize, usize::MAX, usize::MAX),
            (usize::MAX, 0usize, usize::MAX),
            (usize::MAX, usize::MAX, 0usize),
        ] {
            let truncated = quick_help_lines_with_caps(&a, 400, current, global, window)
                .into_iter()
                .map(|l| l.text)
                .collect::<Vec<_>>()
                .join("\n");
            assert!(
                truncated.contains("仅显示常用项，完整见 H 或 F1"),
                "caps=({current},{global},{window}) 截断时必须提示：\n{truncated}"
            );
        }
    }
}
