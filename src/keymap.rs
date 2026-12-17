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

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::app::{App, Focus, Modal, Mode};
use crate::keybind::KeySpec;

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
}

/// 绑定动作标识。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Intent {
    // 全局命令模式
    Help,
    Quit,
    ToggleSidebar,
    ToggleSftp,
    Reconnect,
    Disconnect,
    ImportSshConfig,
    ManageCredentials,
    PrevSession,
    NextSession,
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
    /// 判断按键事件是否命中该绑定。
    pub fn matches(&self, event: &KeyEvent) -> bool {
        self.keys.iter().any(|spec| spec_matches(spec, event))
    }
}

/// 精确匹配：命令模式字母区分大小写，并忽略 Shift（与既有按键处理一致）；
/// 带 Ctrl/Alt/Super 的组合要求修饰键一致。
fn spec_matches(spec: &KeySpec, event: &KeyEvent) -> bool {
    if spec.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER) {
        // 组合键精确匹配（主键字符不区分大小写）。
        let code_ok = match (spec.code, event.code) {
            (KeyCode::Char(a), KeyCode::Char(b)) => a.eq_ignore_ascii_case(&b),
            (a, b) => a == b,
        };
        if !code_ok {
            return false;
        }
        let mask = KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT | KeyModifiers::SUPER;
        (event.modifiers & mask) == (spec.modifiers & mask)
    } else {
        if event.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER) {
            return false;
        }
        spec.code == event.code
    }
}

const fn plain(code: KeyCode) -> KeySpec {
    KeySpec { code, modifiers: KeyModifiers::NONE }
}

const fn ch(c: char) -> KeySpec {
    KeySpec { code: KeyCode::Char(c), modifiers: KeyModifiers::NONE }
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
    app.active_session().is_some_and(|s| s.alive)
}

fn has_any_session(app: &App) -> bool {
    app.active.is_some()
}

fn focus_terminal(app: &App) -> bool {
    app.focus == Focus::Terminal
}

fn sidebar_focused(app: &App) -> bool {
    app.focus == Focus::Sidebar && app.sidebar_visible
}

fn sftp_focused(app: &App) -> bool {
    app.focus == Focus::Sftp && app.sftp_visible && app.sftp.is_some()
}

fn not_sftp_focus(app: &App) -> bool {
    !(app.focus == Focus::Sftp && app.sftp_visible && app.sftp.is_some())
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
    bind(&[ch('q')], "q", Intent::Quit, "退出", always, always, 1, false),
    bind(&[ch('b')], "b", Intent::ToggleSidebar, "开关侧栏", always, always, 1, false),
    bind(&[ch('s')], "s", Intent::ToggleSftp, "开关 SFTP", always, always, 1, false),
    bind(&[ch('R')], "R", Intent::Reconnect, "重连", always, has_active_session, 2, false),
    bind(&[ch('X')], "X", Intent::Disconnect, "断开", always, has_active_session, 2, false),
    bind(&[ch('I')], "I", Intent::ImportSshConfig, "导入 ~/.ssh/config", always, always, 2, false),
    bind(&[ch('C')], "C", Intent::ManageCredentials, "凭证管理", always, always, 2, false),
    bind(&[ch('[')], "[", Intent::PrevSession, "上一个会话", always, has_any_session, 2, false),
    bind(&[ch(']')], "]", Intent::NextSession, "下一个会话", always, has_any_session, 2, false),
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
        &[combo(KeyCode::Char('c'), CTRL_SHIFT), combo(KeyCode::Char('c'), KeyModifiers::SUPER)],
        "Ctrl+Shift+C",
        Intent::Copy,
        "复制",
        always,
        always,
        2,
        false,
    ),
    bind(
        &[combo(KeyCode::Char('v'), CTRL_SHIFT), combo(KeyCode::Char('v'), KeyModifiers::SUPER)],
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
            out.extend(
                GLOBAL_COMMAND.iter().filter(|b| !(b.display == "h" && b.intent == Intent::CycleFocusPrev)),
            );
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
    }
}

/// 当前界面状态对应的按键提示上下文。
pub fn context_for(app: &App) -> Context {
    if let Some(modal) = &app.modal {
        return match modal {
            Modal::Help => Context::ModalHelp,
            Modal::Confirm(_) => Context::ModalConfirm,
            Modal::HostEditor(_) | Modal::CredentialEditor(_) => Context::ModalEditor,
            Modal::CredentialManager(_) => Context::ModalCredManager,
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
    pub display: &'static str,
    pub label: &'static str,
    pub enabled: bool,
    pub priority: u8,
}

/// 提示栏当前可见绑定（按绑定表顺序，`hidden` 和 `shown == false` 不显示）。
pub fn key_bar_items(app: &App) -> Vec<KeyBarItem> {
    bindings_for(context_for(app))
        .into_iter()
        .filter(|b| !b.hidden && (b.shown)(app))
        .map(|b| KeyBarItem {
            display: b.display,
            label: b.label,
            enabled: (b.enabled)(app),
            priority: b.priority,
        })
        .collect()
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
    let narrow = width <= 80;
    let filtered: Vec<KeyBarItem> =
        if narrow { all.iter().filter(|it| it.priority <= 1).cloned().collect() } else { all.clone() };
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

fn format_binding(b: &Binding) -> String {
    format!("{} {}", b.display, b.label)
}

/// 把若干绑定按显示宽度打包成若干行。
fn pack_bindings(out: &mut Vec<HelpLine>, title: &str, bindings: &[&Binding], width: usize) {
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
    "Tab / Shift+Tab、h/l、←/→ 切换焦点；[ / ] 上一个/下一个会话；焦点面板标题带 ▶。",
    "回滚：终端模式 PgUp/PgDn/Home 本地回滚（可配置）；终端焦点模式 j/k 按行、g/G 顶/底。",
    "命令模式终端焦点 PgUp/PgDn 原样发给远端；Home/End 本地回滚到顶/底。",
    "过滤：命令模式侧栏/SFTP 焦点按 / 过滤列表；Enter 确认保留结果，Esc 清空退出；终端焦点不支持过滤。",
    "鼠标：顶部菜单条单击展开；右键或 Ctrl+单击主机/SFTP 行；终端拖选与滚轮；弹窗按钮/行可点击。",
    "确认框：删除主机 / 删除文件 / 断开连接 / 有活动会话时退出均有确认；Enter/y 确认，Esc/n 取消。",
    "凭证管理：C 打开；凭证管理：n 新建 e/Enter 编辑 d 删除 Esc 关闭；密码均以 * 掩码。",
    "主机编辑 Esc 先结束字段编辑，再按取消；macOS 可用 Cmd+C/V 复制粘贴（Ctrl+Shift+C/V 亦可）。",
];

/// 根据当前焦点/模式生成上下文帮助内容。
///
/// 分节显示：全局快捷键、当前上下文键位、其他面板/模式键位以及手册式说明。
pub fn help_lines(app: &App, width: usize) -> Vec<HelpLine> {
    let width = width.max(16);
    let mut out: Vec<HelpLine> = Vec::new();

    pack_bindings(
        &mut out,
        "全局快捷键（命令模式单键，任意焦点，无需前缀键）",
        &GLOBAL_COMMAND.iter().collect::<Vec<_>>(),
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
    let current_bindings: Vec<&Binding> = match ctx {
        Context::CommandTerminal => COMMAND_TERMINAL_EXTRA.iter().collect(),
        Context::CommandSidebar => COMMAND_SIDEBAR.iter().collect(),
        Context::CommandSftp => COMMAND_SFTP.iter().collect(),
        Context::TerminalMode => TERMINAL_MODE.iter().collect(),
        Context::FilterInput => FILTER_INPUT.iter().collect(),
        _ => Vec::new(),
    };
    pack_bindings(&mut out, ctx_title, &current_bindings, width);

    let other_sections: [(Context, &str, &[Binding]); 5] = [
        (Context::CommandTerminal, "终端焦点（命令模式）", COMMAND_TERMINAL_EXTRA),
        (Context::CommandSidebar, "侧栏（命令模式）", COMMAND_SIDEBAR),
        (Context::CommandSftp, "SFTP（命令模式）", COMMAND_SFTP),
        (Context::TerminalMode, "终端模式", TERMINAL_MODE),
        (Context::FilterInput, "过滤输入（按 / 后）", FILTER_INPUT),
    ];
    for (section_ctx, title, table) in other_sections {
        if section_ctx == ctx {
            continue;
        }
        let refs: Vec<&Binding> = table.iter().collect();
        pack_bindings(&mut out, title, &refs, width);
    }

    out.push(HelpLine { text: "说明".to_string(), style: HelpStyle::Header });
    for text in MANUAL_LINES {
        for part in wrap_text(text, width, "  ") {
            out.push(HelpLine { text: format!("  {part}"), style: HelpStyle::Normal });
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
    use std::collections::HashSet;

    fn app() -> App {
        let mut cfg = AppConfig::default();
        cfg.hosts.push(HostConfig::new("h1", "alpha", "10.0.0.1"));
        cfg.hosts.push(HostConfig::new("h2", "beta", "10.0.0.2"));
        App::new(cfg, None)
    }

    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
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
        ] {
            let mut seen = HashSet::new();
            for b in bindings_for(ctx) {
                for spec in b.keys {
                    let is_combo = spec
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER);
                    let code = if is_combo {
                        match spec.code {
                            KeyCode::Char(c) => format!("{}", c.to_ascii_lowercase()),
                            other => format!("{other:?}"),
                        }
                    } else {
                        match spec.code {
                            KeyCode::Char(c) => format!("{c}"),
                            other => format!("{other:?}"),
                        }
                    };
                    let ident = format!("{:?}:{code}", spec.modifiers);
                    assert!(
                        seen.insert(ident.clone()),
                        "{ctx:?} 上下文存在重复按键 {ident}（绑定 {} {} / {} {}）",
                        b.display,
                        b.label,
                        b.intent as u8,
                        b.intent as u8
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
        let layout = build_key_bar(&a, 400);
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
                a.sftp = Some(crate::app::SftpPanel {
                    session: 1,
                    cwd: "/".into(),
                    entries: Vec::new(),
                    selected: 0,
                    show_hidden: false,
                    busy: false,
                    message: None,
                });
            }
            if ctx == Context::TerminalMode {
                a.mode = Mode::Terminal;
            }
            let help = help_lines(&a, 90).into_iter().map(|l| l.text).collect::<Vec<_>>().join("\n");
            for b in bindings_for(ctx) {
                if b.hidden {
                    continue;
                }
                let item = format_binding(b);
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
}
