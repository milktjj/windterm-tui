//! 菜单定义：顶部菜单条与右键上下文菜单。
//!
//! 这里只描述菜单的结构（标题、菜单项文案、命令），不涉及绘制与状态；
//! 命中测试用的矩形由 [`crate::ui::compute_layout`] 计算，命令到 `Action`
//! 的映射在 [`crate::app::App`] 中完成。

/// 菜单种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuKind {
    /// 顶部菜单条：会话。
    Session,
    /// 顶部菜单条：主机。
    Host,
    /// 顶部菜单条：视图。
    View,
    /// 顶部菜单条：帮助。
    Help,
    /// 顶部菜单条：端口转发（R4）。
    Forward,
    /// 主机列表项的右键上下文菜单。
    HostContext,
    /// SFTP 文件列表项的右键上下文菜单。
    SftpContext,
    /// 会话栏 chip 的右键上下文菜单。
    SessionContext,
    /// 工作区栏 chip 的右键上下文菜单。
    WorkspaceContext,
}

/// 菜单项命令。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuCommand {
    // 会话
    Reconnect,
    Disconnect,
    CloseSession,
    ClosePane,
    CloseTab,
    SplitVertical,
    SplitHorizontal,
    ToggleSplit,
    LayoutTabbed,
    LayoutStacked,
    ToggleFullscreen,
    FocusParent,
    Balance,
    MoveLeft,
    MoveRight,
    MoveUp,
    MoveDown,
    RenameWorkspace,
    CloseWorkspace,
    Quit,
    ManageSnippets,
    // 主机
    NewHost,
    EditHost,
    DeleteHost,
    ImportSshConfig,
    ManageCredentials,
    ManageGroups,
    SetHostPassword,
    SetHostKeyPassphrase,
    ChangeMasterPassword,
    ExportConfig,
    ImportConfig,
    ConnectHost,
    CopyHostAddress,
    // 视图
    ToggleSidebar,
    ToggleSftp,
    CycleFocus,
    SearchScrollback,
    Settings,
    // 帮助
    ShowHelp,
    ShowAbout,
    // 转发
    ManageForwards,
    StartAllForwards,
    StopAllForwards,
    // SFTP
    SftpDownload,
    SftpUpload,
    SftpRename,
    SftpRemove,
    SftpMkdir,
    SftpRefresh,
    SftpToggleHidden,
}

/// 菜单项定义。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MenuItemDef {
    pub label: &'static str,
    pub command: MenuCommand,
}

/// 顶部菜单条里的菜单顺序。
pub const BAR_MENUS: [MenuKind; 5] =
    [MenuKind::Session, MenuKind::Host, MenuKind::View, MenuKind::Help, MenuKind::Forward];

const SESSION_ITEMS: &[MenuItemDef] = &[
    MenuItemDef { label: "重连", command: MenuCommand::Reconnect },
    MenuItemDef { label: "断开", command: MenuCommand::Disconnect },
    MenuItemDef { label: "关闭会话", command: MenuCommand::CloseSession },
    MenuItemDef { label: "退出", command: MenuCommand::Quit },
    MenuItemDef { label: "快捷命令片段…", command: MenuCommand::ManageSnippets },
];

const SESSION_CONTEXT_ITEMS: &[MenuItemDef] = &[
    MenuItemDef { label: "左右分屏", command: MenuCommand::SplitVertical },
    MenuItemDef { label: "上下分屏", command: MenuCommand::SplitHorizontal },
    MenuItemDef { label: "切换分割方向", command: MenuCommand::ToggleSplit },
    MenuItemDef { label: "Tab 布局", command: MenuCommand::LayoutTabbed },
    MenuItemDef { label: "堆叠布局", command: MenuCommand::LayoutStacked },
    MenuItemDef { label: "最大化/全屏", command: MenuCommand::ToggleFullscreen },
    MenuItemDef { label: "聚焦父容器", command: MenuCommand::FocusParent },
    MenuItemDef { label: "平衡布局", command: MenuCommand::Balance },
    MenuItemDef { label: "向左移动/交换", command: MenuCommand::MoveLeft },
    MenuItemDef { label: "向右移动/交换", command: MenuCommand::MoveRight },
    MenuItemDef { label: "向上移动/交换", command: MenuCommand::MoveUp },
    MenuItemDef { label: "向下移动/交换", command: MenuCommand::MoveDown },
    MenuItemDef { label: "关闭当前 Pane", command: MenuCommand::ClosePane },
    MenuItemDef { label: "关闭会话", command: MenuCommand::CloseSession },
    MenuItemDef { label: "关闭 Tab", command: MenuCommand::CloseTab },
];

const WORKSPACE_CONTEXT_ITEMS: &[MenuItemDef] = &[
    MenuItemDef { label: "重命名工作区", command: MenuCommand::RenameWorkspace },
    MenuItemDef { label: "关闭工作区", command: MenuCommand::CloseWorkspace },
];

const HOST_ITEMS: &[MenuItemDef] = &[
    MenuItemDef { label: "新建", command: MenuCommand::NewHost },
    MenuItemDef { label: "编辑", command: MenuCommand::EditHost },
    MenuItemDef { label: "删除", command: MenuCommand::DeleteHost },
    MenuItemDef { label: "导入 ~/.ssh/config", command: MenuCommand::ImportSshConfig },
    MenuItemDef { label: "凭证管理…", command: MenuCommand::ManageCredentials },
    MenuItemDef { label: "分组管理…", command: MenuCommand::ManageGroups },
    MenuItemDef { label: "设置登录密码", command: MenuCommand::SetHostPassword },
    MenuItemDef { label: "设置私钥口令", command: MenuCommand::SetHostKeyPassphrase },
    MenuItemDef { label: "修改主密码…", command: MenuCommand::ChangeMasterPassword },
    MenuItemDef { label: "导出配置…", command: MenuCommand::ExportConfig },
    MenuItemDef { label: "导入配置…", command: MenuCommand::ImportConfig },
];

const VIEW_ITEMS: &[MenuItemDef] = &[
    MenuItemDef { label: "显示/隐藏主机侧栏", command: MenuCommand::ToggleSidebar },
    MenuItemDef { label: "显示/隐藏 SFTP", command: MenuCommand::ToggleSftp },
    MenuItemDef { label: "切换焦点", command: MenuCommand::CycleFocus },
    MenuItemDef { label: "搜索回滚", command: MenuCommand::SearchScrollback },
    MenuItemDef { label: "设置…", command: MenuCommand::Settings },
];

const HELP_ITEMS: &[MenuItemDef] = &[
    MenuItemDef { label: "帮助/按键说明", command: MenuCommand::ShowHelp },
    MenuItemDef { label: "关于", command: MenuCommand::ShowAbout },
];

const FORWARD_ITEMS: &[MenuItemDef] = &[
    MenuItemDef { label: "端口转发管理…", command: MenuCommand::ManageForwards },
    MenuItemDef { label: "全部启动", command: MenuCommand::StartAllForwards },
    MenuItemDef { label: "全部停止", command: MenuCommand::StopAllForwards },
];

const HOST_CONTEXT_ITEMS: &[MenuItemDef] = &[
    MenuItemDef { label: "连接", command: MenuCommand::ConnectHost },
    MenuItemDef { label: "编辑", command: MenuCommand::EditHost },
    MenuItemDef { label: "删除", command: MenuCommand::DeleteHost },
    MenuItemDef { label: "设置登录密码", command: MenuCommand::SetHostPassword },
    MenuItemDef { label: "设置私钥口令", command: MenuCommand::SetHostKeyPassphrase },
    MenuItemDef { label: "复制地址", command: MenuCommand::CopyHostAddress },
];

const SFTP_CONTEXT_ITEMS: &[MenuItemDef] = &[
    MenuItemDef { label: "下载", command: MenuCommand::SftpDownload },
    MenuItemDef { label: "上传（本地文件…）", command: MenuCommand::SftpUpload },
    MenuItemDef { label: "重命名", command: MenuCommand::SftpRename },
    MenuItemDef { label: "删除（确认）", command: MenuCommand::SftpRemove },
    MenuItemDef { label: "新建目录", command: MenuCommand::SftpMkdir },
    MenuItemDef { label: "刷新", command: MenuCommand::SftpRefresh },
    MenuItemDef { label: "隐藏文件开关", command: MenuCommand::SftpToggleHidden },
];

/// 顶部菜单条上显示的菜单名。
pub fn menu_label(kind: MenuKind) -> &'static str {
    match kind {
        MenuKind::Session => "会话",
        MenuKind::Host => "主机",
        MenuKind::View => "视图",
        MenuKind::Help => "帮助",
        MenuKind::Forward => "转发",
        MenuKind::HostContext => "主机",
        MenuKind::SftpContext => "SFTP",
        MenuKind::SessionContext => "会话",
        MenuKind::WorkspaceContext => "工作区",
    }
}

/// 某个菜单包含的菜单项。
pub fn menu_items(kind: MenuKind) -> &'static [MenuItemDef] {
    match kind {
        MenuKind::Session => SESSION_ITEMS,
        MenuKind::Host => HOST_ITEMS,
        MenuKind::HostContext => HOST_CONTEXT_ITEMS,
        MenuKind::View => VIEW_ITEMS,
        MenuKind::Help => HELP_ITEMS,
        MenuKind::Forward => FORWARD_ITEMS,
        MenuKind::SftpContext => SFTP_CONTEXT_ITEMS,
        MenuKind::SessionContext => SESSION_CONTEXT_ITEMS,
        MenuKind::WorkspaceContext => WORKSPACE_CONTEXT_ITEMS,
    }
}

/// 按命令查找菜单项下标（供测试与命中测试使用）。
pub fn menu_item_index(kind: MenuKind, command: MenuCommand) -> Option<usize> {
    menu_items(kind).iter().position(|it| it.command == command)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_menu_has_items() {
        for kind in [
            MenuKind::Session,
            MenuKind::Host,
            MenuKind::View,
            MenuKind::Help,
            MenuKind::Forward,
            MenuKind::HostContext,
            MenuKind::SftpContext,
            MenuKind::SessionContext,
            MenuKind::WorkspaceContext,
        ] {
            assert!(!menu_items(kind).is_empty(), "{kind:?} 不应为空");
        }
    }

    #[test]
    fn top_menus_cover_required_commands() {
        assert!(menu_item_index(MenuKind::Session, MenuCommand::Reconnect).is_some());
        assert!(menu_item_index(MenuKind::Session, MenuCommand::Disconnect).is_some());
        assert!(menu_item_index(MenuKind::Session, MenuCommand::CloseSession).is_some());
        assert!(menu_item_index(MenuKind::Session, MenuCommand::Quit).is_some());
        assert!(menu_item_index(MenuKind::Host, MenuCommand::NewHost).is_some());
        assert!(menu_item_index(MenuKind::Host, MenuCommand::ImportSshConfig).is_some());
        assert!(menu_item_index(MenuKind::Host, MenuCommand::ManageCredentials).is_some());
        assert!(menu_item_index(MenuKind::Host, MenuCommand::SetHostPassword).is_some());
        assert!(menu_item_index(MenuKind::Host, MenuCommand::SetHostKeyPassphrase).is_some());
        assert!(menu_item_index(MenuKind::View, MenuCommand::ToggleSidebar).is_some());
        assert!(menu_item_index(MenuKind::View, MenuCommand::ToggleSftp).is_some());
        assert!(menu_item_index(MenuKind::View, MenuCommand::CycleFocus).is_some());
        assert!(menu_item_index(MenuKind::View, MenuCommand::SearchScrollback).is_some());
        assert!(menu_item_index(MenuKind::Help, MenuCommand::ShowHelp).is_some());
        assert!(menu_item_index(MenuKind::Forward, MenuCommand::ManageForwards).is_some());
        assert!(menu_item_index(MenuKind::Forward, MenuCommand::StartAllForwards).is_some());
        assert!(menu_item_index(MenuKind::Forward, MenuCommand::StopAllForwards).is_some());
    }

    #[test]
    fn context_menus_cover_required_commands() {
        assert!(menu_item_index(MenuKind::HostContext, MenuCommand::ConnectHost).is_some());
        assert!(menu_item_index(MenuKind::HostContext, MenuCommand::CopyHostAddress).is_some());
        assert!(menu_item_index(MenuKind::HostContext, MenuCommand::EditHost).is_some());
        assert!(menu_item_index(MenuKind::HostContext, MenuCommand::SetHostPassword).is_some());
        assert!(menu_item_index(MenuKind::HostContext, MenuCommand::SetHostKeyPassphrase).is_some());
        assert!(menu_item_index(MenuKind::SftpContext, MenuCommand::SftpDownload).is_some());
        assert!(menu_item_index(MenuKind::SftpContext, MenuCommand::SftpUpload).is_some());
        assert!(menu_item_index(MenuKind::SftpContext, MenuCommand::SftpRename).is_some());
        assert!(menu_item_index(MenuKind::SftpContext, MenuCommand::SftpRemove).is_some());
        assert!(menu_item_index(MenuKind::SftpContext, MenuCommand::SftpMkdir).is_some());
        assert!(menu_item_index(MenuKind::SftpContext, MenuCommand::SftpRefresh).is_some());
        assert!(menu_item_index(MenuKind::SftpContext, MenuCommand::SftpToggleHidden).is_some());
        assert!(menu_item_index(MenuKind::SessionContext, MenuCommand::CloseSession).is_some());
        assert!(menu_item_index(MenuKind::WorkspaceContext, MenuCommand::CloseWorkspace).is_some());
        assert!(menu_item_index(MenuKind::WorkspaceContext, MenuCommand::RenameWorkspace).is_some());
    }
}
