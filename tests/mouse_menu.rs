//! 鼠标菜单 / 右键上下文菜单 / 弹窗可点击控件的界面测试。
//!
//! 全部使用 ratatui 的 `TestBackend` 渲染真实布局，再把合成的 crossterm 鼠标事件
//! 打到布局记录的矩形坐标上，断言产生的 `Action` 与状态变化。

use std::sync::{Arc, Mutex};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::Terminal;
use windterm_tui::app::{
    Action, App, ConfirmAction, ConfirmModal, CredentialItem, CredentialSource, CredentialTarget,
    CredentialsModal, Focus, HostDraft, HostEditorModal, Modal, ModalButton, SftpPanel, StatusKind,
    TextInputModal, TextTarget,
};
use windterm_tui::clipboard::{ClipboardBackend, ClipboardError};
use windterm_tui::config::{AppConfig, HostConfig};
use windterm_tui::menu::{menu_item_index, menu_items, MenuCommand, MenuKind};
use windterm_tui::sftp::SftpEntry;
use windterm_tui::ui;

fn render(app: &mut App, w: u16, h: u16) -> Buffer {
    let backend = TestBackend::new(w, h);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| ui::draw(f, app)).unwrap();
    terminal.backend().buffer().clone()
}

fn lines(buf: &Buffer) -> Vec<String> {
    use unicode_width::UnicodeWidthStr;
    let area = buf.area();
    (0..area.height)
        .map(|y| {
            let mut s = String::new();
            let mut x = 0u16;
            while x < area.width {
                let sym = buf[(x, y)].symbol().to_string();
                let w = UnicodeWidthStr::width(sym.as_str()).max(1) as u16;
                s.push_str(&sym);
                x += w;
            }
            s
        })
        .collect()
}

fn app_with_hosts() -> App {
    let mut cfg = AppConfig::default();
    let mut h1 = HostConfig::new("h1", "alpha", "10.0.0.1");
    h1.username = "root".into();
    let mut h2 = HostConfig::new("h2", "beta", "10.0.0.2");
    h2.username = "admin".into();
    h2.port = 2222;
    cfg.hosts.push(h1);
    cfg.hosts.push(h2);
    App::new(cfg, None)
}

fn app_with_sftp() -> App {
    let mut app = app_with_hosts();
    app.sftp_visible = true;
    app.sftp = Some(SftpPanel {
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
    app
}

fn mouse_event(kind: MouseEventKind, col: u16, row: u16, modifiers: KeyModifiers) -> MouseEvent {
    MouseEvent { kind, column: col, row, modifiers }
}

fn click(col: u16, row: u16) -> MouseEvent {
    mouse_event(MouseEventKind::Down(MouseButton::Left), col, row, KeyModifiers::NONE)
}

fn right_click(col: u16, row: u16) -> MouseEvent {
    mouse_event(MouseEventKind::Down(MouseButton::Right), col, row, KeyModifiers::NONE)
}

fn ctrl_click(col: u16, row: u16) -> MouseEvent {
    mouse_event(MouseEventKind::Down(MouseButton::Left), col, row, KeyModifiers::CONTROL)
}

fn center(rect: ratatui::layout::Rect) -> (u16, u16) {
    (rect.x + rect.width / 2, rect.y + rect.height / 2)
}

fn click_rect(app: &mut App, rect: ratatui::layout::Rect) -> Vec<Action> {
    let (c, r) = center(rect);
    app.handle_mouse(click(c, r))
}

fn bar_rect(app: &App, kind: MenuKind) -> ratatui::layout::Rect {
    app.layout.menu_bar_items.iter().find(|(_, k)| *k == kind).map(|(r, _)| *r).expect("菜单条应包含该菜单")
}

fn menu_item_rect(app: &App, command: MenuCommand) -> ratatui::layout::Rect {
    let kind = app.menu.as_ref().expect("菜单应处于打开状态").kind;
    let idx = menu_item_index(kind, command).expect("菜单里应有该命令");
    app.layout.menu_items.iter().find(|(_, i)| *i == idx).map(|(r, _)| *r).expect("应记录命中矩形")
}

fn open_bar_menu(app: &mut App, kind: MenuKind, w: u16, h: u16) {
    let rect = bar_rect(app, kind);
    let (c, r) = center(rect);
    let actions = app.handle_mouse(click(c, r));
    assert!(actions.is_empty(), "点击菜单条不应直接产生动作：{actions:?}");
    assert_eq!(app.menu.as_ref().map(|m| m.kind), Some(kind));
    let _ = render(app, w, h);
}

fn click_menu_command(app: &mut App, command: MenuCommand) -> Vec<Action> {
    let rect = menu_item_rect(app, command);
    let actions = click_rect(app, rect);
    assert!(app.menu.is_none(), "点击菜单项后菜单应关闭");
    actions
}

fn button_rect(app: &App, kind: ModalButton) -> ratatui::layout::Rect {
    app.layout
        .modal
        .as_ref()
        .expect("应有模态框布局")
        .buttons
        .iter()
        .find(|(_, k)| *k == kind)
        .map(|(r, _)| *r)
        .expect("模态框应包含该按钮")
}

fn row_rect(app: &App, idx: usize) -> ratatui::layout::Rect {
    app.layout
        .modal
        .as_ref()
        .expect("应有模态框布局")
        .rows
        .iter()
        .find(|(_, i)| *i == idx)
        .map(|(r, _)| *r)
        .expect("模态框应包含该行")
}

/// 测试用剪贴板：记录复制过的内容，方便断言，且不触碰真实系统剪贴板。
struct TestClipboard {
    copied: Arc<Mutex<Vec<String>>>,
}

impl ClipboardBackend for TestClipboard {
    fn copy(&self, text: &str) -> Result<(), ClipboardError> {
        self.copied.lock().unwrap().push(text.to_string());
        Ok(())
    }

    fn paste(&self) -> Result<String, ClipboardError> {
        Ok(String::new())
    }
}

fn protocol_target() -> CredentialTarget {
    CredentialTarget::ProtocolAuth { host_id: "h1".into(), reply: None }
}

// ---- 1. 顶部菜单条 + 下拉菜单 ---------------------------------------------

#[test]
fn menu_bar_is_one_row_and_does_not_cover_status_bar() {
    let mut app = app_with_hosts();
    let buf = render(&mut app, 100, 24);
    let text = lines(&buf).join("\n");
    assert!(text.contains("会话"), "菜单条缺少“会话”：\n{text}");
    assert!(text.contains("主机"), "菜单条缺少“主机”：\n{text}");
    assert!(text.contains("视图"), "菜单条缺少“视图”：\n{text}");
    assert!(text.contains("帮助"), "菜单条缺少“帮助”：\n{text}");
    assert_eq!(app.layout.menu_bar.height, 1, "菜单条只占 1 行");
    assert_eq!(app.layout.terminal.y, 1, "终端应位于菜单条下方");
    assert_eq!(app.layout.status.y, 23, "状态栏仍在最底部");
    assert!(text.contains("Ctrl+O"), "状态栏快捷键提示保持不变");
}

#[test]
fn clicking_menu_bar_opens_dropdown_and_item_triggers_action() {
    let mut app = app_with_hosts();
    let _ = render(&mut app, 100, 24);

    open_bar_menu(&mut app, MenuKind::View, 100, 24);
    assert!(app.layout.menu_popup.is_some());
    assert_eq!(
        app.layout.menu_items.len(),
        menu_items(MenuKind::View).len(),
        "下拉菜单每一项都应记录命中矩形"
    );
    let text = lines(&render(&mut app, 100, 24)).join("\n");
    assert!(text.contains("显示/隐藏主机侧栏"), "下拉菜单没有渲染出来：\n{text}");
    assert!(text.contains("显示/隐藏 SFTP"), "下拉菜单没有渲染出来：\n{text}");

    let actions = click_menu_command(&mut app, MenuCommand::ToggleSftp);
    assert_eq!(actions.len(), 1);
    assert!(matches!(actions[0], Action::ToggleSftp), "应触发 ToggleSftp：{actions:?}");
}

#[test]
fn host_menu_new_host_triggers_action() {
    let mut app = app_with_hosts();
    let _ = render(&mut app, 100, 24);
    open_bar_menu(&mut app, MenuKind::Host, 100, 24);
    let text = lines(&render(&mut app, 100, 24)).join("\n");
    assert!(text.contains("新建"), "主机菜单缺少“新建”：\n{text}");
    assert!(text.contains("导入 ~/.ssh/config"), "主机菜单缺少导入项：\n{text}");
    assert!(text.contains("设置登录密码"), "主机菜单缺少设置登录密码：\n{text}");
    assert!(text.contains("设置私钥口令"), "主机菜单缺少设置私钥口令：\n{text}");

    let actions = click_menu_command(&mut app, MenuCommand::NewHost);
    assert_eq!(actions.len(), 1);
    assert!(matches!(actions[0], Action::NewHost), "应触发 NewHost：{actions:?}");
}

#[test]
fn session_menu_actions_and_quit() {
    let mut app = app_with_hosts();
    let _ = render(&mut app, 100, 24);

    open_bar_menu(&mut app, MenuKind::Session, 100, 24);
    let actions = click_menu_command(&mut app, MenuCommand::Reconnect);
    assert!(matches!(actions.as_slice(), [Action::Reconnect]));

    open_bar_menu(&mut app, MenuKind::Session, 100, 24);
    let actions = click_menu_command(&mut app, MenuCommand::Disconnect);
    assert!(matches!(actions.as_slice(), [Action::Disconnect]));

    open_bar_menu(&mut app, MenuKind::Session, 100, 24);
    let actions = click_menu_command(&mut app, MenuCommand::Quit);
    assert!(actions.is_empty());
    assert!(app.quit, "退出菜单项应设置 quit");
}

#[test]
fn view_menu_sidebar_toggle_and_cycle_focus_work_directly() {
    let mut app = app_with_hosts();
    let _ = render(&mut app, 100, 24);
    assert!(app.layout.sidebar.is_some());

    open_bar_menu(&mut app, MenuKind::View, 100, 24);
    let actions = click_menu_command(&mut app, MenuCommand::ToggleSidebar);
    assert!(actions.is_empty());
    assert!(!app.sidebar_visible, "菜单应切换侧栏显示");
    let _ = render(&mut app, 100, 24);
    assert!(app.layout.sidebar.is_none());

    // 侧栏已隐藏：切换焦点不会进入隐藏面板，焦点保持终端。
    app.focus = Focus::Terminal;
    open_bar_menu(&mut app, MenuKind::View, 100, 24);
    let actions = click_menu_command(&mut app, MenuCommand::CycleFocus);
    assert!(actions.is_empty());
    assert_eq!(app.focus, Focus::Terminal, "隐藏的侧栏不应进入焦点循环");

    // 重新显示侧栏后再切换焦点 → 侧栏。
    open_bar_menu(&mut app, MenuKind::View, 100, 24);
    let actions = click_menu_command(&mut app, MenuCommand::ToggleSidebar);
    assert!(actions.is_empty());
    assert!(app.sidebar_visible);
    app.focus = Focus::Terminal;
    open_bar_menu(&mut app, MenuKind::View, 100, 24);
    let actions = click_menu_command(&mut app, MenuCommand::CycleFocus);
    assert!(actions.is_empty());
    assert_eq!(app.focus, Focus::Sidebar, "切换焦点应循环到可见侧栏");
}

#[test]
fn help_menu_opens_help_and_about_modals() {
    let mut app = app_with_hosts();
    let _ = render(&mut app, 100, 24);
    open_bar_menu(&mut app, MenuKind::Help, 100, 24);
    let actions = click_menu_command(&mut app, MenuCommand::ShowHelp);
    assert!(actions.is_empty());
    assert!(matches!(app.modal, Some(Modal::Help)));

    app.modal = None;
    let _ = render(&mut app, 100, 24);
    open_bar_menu(&mut app, MenuKind::Help, 100, 24);
    let actions = click_menu_command(&mut app, MenuCommand::ShowAbout);
    assert!(actions.is_empty());
    assert!(matches!(app.modal, Some(Modal::Message { .. })));
}

#[test]
fn clicking_outside_menu_closes_it_without_triggering_underlying_click() {
    let mut app = app_with_hosts();
    let _ = render(&mut app, 100, 24);
    open_bar_menu(&mut app, MenuKind::View, 100, 24);

    // 点击侧栏主机行（菜单外），应只关闭菜单，不选中主机。
    let host_rect = app.layout.host_rows[1].0;
    let (c, r) = center(host_rect);
    let actions = app.handle_mouse(click(c, r));
    assert!(actions.is_empty());
    assert!(app.menu.is_none(), "点击菜单外应关闭菜单");
    assert_eq!(app.selected_host, 0, "关闭菜单的那次点击不应穿透到主机列表");
}

#[test]
fn clicking_same_menu_title_toggles_menu_closed() {
    let mut app = app_with_hosts();
    let _ = render(&mut app, 100, 24);
    open_bar_menu(&mut app, MenuKind::Help, 100, 24);
    let rect = bar_rect(&app, MenuKind::Help);
    let (c, r) = center(rect);
    let actions = app.handle_mouse(click(c, r));
    assert!(actions.is_empty());
    assert!(app.menu.is_none(), "再次点击当前菜单名应关闭下拉菜单");
}

#[test]
fn esc_closes_menu() {
    let mut app = app_with_hosts();
    let _ = render(&mut app, 100, 24);
    open_bar_menu(&mut app, MenuKind::View, 100, 24);
    let actions = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(actions.is_empty());
    assert!(app.menu.is_none(), "Esc 应关闭菜单");
}

#[test]
fn menu_keyboard_navigation_arrows_enter_and_left_right() {
    let mut app = app_with_hosts();
    let _ = render(&mut app, 100, 24);
    open_bar_menu(&mut app, MenuKind::View, 100, 24);

    // ↓ 选中“显示/隐藏 SFTP”，Enter 执行。
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(app.menu.as_ref().unwrap().selected, 1);
    let actions = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(matches!(actions.as_slice(), [Action::ToggleSftp]), "{actions:?}");
    assert!(app.menu.is_none());

    // ←/→ 在顶部菜单间切换：会话 → 右 → 主机。
    open_bar_menu(&mut app, MenuKind::Session, 100, 24);
    app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    assert_eq!(app.menu.as_ref().unwrap().kind, MenuKind::Host);
    let actions = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(matches!(actions.as_slice(), [Action::NewHost]), "{actions:?}");
}

// ---- 2. 右键上下文菜单 -----------------------------------------------------

#[test]
fn host_row_right_click_opens_context_menu_and_edit_triggers_action() {
    let mut app = app_with_hosts();
    let _ = render(&mut app, 100, 24);
    let host_rect = app.layout.host_rows[1].0;
    let (c, r) = center(host_rect);
    let actions = app.handle_mouse(right_click(c, r));
    assert!(actions.is_empty());
    assert_eq!(app.selected_host, 1, "右键应选中对应主机");
    let menu = app.menu.as_ref().expect("右键应打开上下文菜单");
    assert_eq!(menu.kind, MenuKind::HostContext);
    assert_eq!(menu.anchor, Some((c, r)));
    let _ = render(&mut app, 100, 24);
    let text = lines(&render(&mut app, 100, 24)).join("\n");
    assert!(text.contains("复制地址"), "主机右键菜单缺少复制地址：\n{text}");
    assert!(text.contains("设置登录密码"), "主机右键菜单缺少设置登录密码：\n{text}");

    let actions = click_menu_command(&mut app, MenuCommand::EditHost);
    assert!(matches!(actions.as_slice(), [Action::EditHost]), "{actions:?}");
    assert_eq!(app.selected_host, 1);
}

#[test]
fn host_context_menu_connect_and_delete_trigger_actions() {
    let mut app = app_with_hosts();
    let _ = render(&mut app, 100, 24);

    let host0 = app.layout.host_rows[0].0;
    let (c, r) = center(host0);
    app.handle_mouse(right_click(c, r));
    let _ = render(&mut app, 100, 24);
    let actions = click_menu_command(&mut app, MenuCommand::ConnectHost);
    assert!(matches!(
        actions.as_slice(),
        [Action::Connect { host_id, .. }] if host_id == "h1"
    ));

    let host1 = app.layout.host_rows[1].0;
    let (c, r) = center(host1);
    app.handle_mouse(right_click(c, r));
    let _ = render(&mut app, 100, 24);
    let actions = click_menu_command(&mut app, MenuCommand::DeleteHost);
    assert!(matches!(actions.as_slice(), [Action::DeleteHost]));
    assert_eq!(app.selected_host, 1);
}

#[test]
fn ctrl_left_click_on_host_row_is_equivalent_to_right_click() {
    let mut app = app_with_hosts();
    let _ = render(&mut app, 100, 24);
    let host_rect = app.layout.host_rows[1].0;
    let (c, r) = center(host_rect);

    let actions = app.handle_mouse(ctrl_click(c, r));
    assert!(actions.is_empty());
    assert_eq!(app.selected_host, 1);
    assert_eq!(app.menu.as_ref().map(|m| m.kind), Some(MenuKind::HostContext));

    // 菜单打开时再次 Ctrl+单击同一行不应触发双击连接。
    let _ = render(&mut app, 100, 24);
    let actions = app.handle_mouse(ctrl_click(c, r));
    assert!(actions.is_empty(), "Ctrl+单击不应触发连接：{actions:?}");

    // 重新打开后点击“设置登录密码”触发动作。
    let _ = render(&mut app, 100, 24);
    app.handle_mouse(ctrl_click(c, r));
    let _ = render(&mut app, 100, 24);
    let actions = click_menu_command(&mut app, MenuCommand::SetHostPassword);
    assert!(matches!(actions.as_slice(), [Action::SetHostPassword]), "{actions:?}");
}

#[test]
fn host_context_copy_address_uses_clipboard() {
    let mut app = app_with_hosts();
    let copied = Arc::new(Mutex::new(Vec::new()));
    app.clipboard = Box::new(TestClipboard { copied: copied.clone() });
    let _ = render(&mut app, 100, 24);
    let host_rect = app.layout.host_rows[0].0;
    let (c, r) = center(host_rect);
    app.handle_mouse(right_click(c, r));
    let _ = render(&mut app, 100, 24);
    let actions = click_menu_command(&mut app, MenuCommand::CopyHostAddress);
    assert!(actions.is_empty());
    assert_eq!(copied.lock().unwrap().as_slice(), ["root@10.0.0.1:22"]);
    let status = app.status.as_ref().expect("应有状态栏提示");
    assert_eq!(status.kind, StatusKind::Success);
    assert!(status.text.contains("已复制地址"), "{}", status.text);
}

#[test]
fn sftp_row_right_click_menu_items_trigger_file_actions() {
    let mut app = app_with_sftp();
    let _ = render(&mut app, 100, 24);
    let row0 = app.layout.sftp_rows[0].0;
    let (c, r) = center(row0);

    let actions = app.handle_mouse(right_click(c, r));
    assert!(actions.is_empty());
    assert_eq!(app.focus, Focus::Sftp);
    assert_eq!(app.sftp.as_ref().unwrap().selected, 0);
    assert_eq!(app.menu.as_ref().map(|m| m.kind), Some(MenuKind::SftpContext));
    let _ = render(&mut app, 100, 24);
    let text = lines(&render(&mut app, 100, 24)).join("\n");
    assert!(text.contains("上传（输入路径）"), "SFTP 右键菜单缺少上传：\n{text}");
    assert!(text.contains("隐藏文件开关"), "SFTP 右键菜单缺少隐藏文件开关：\n{text}");

    let actions = click_menu_command(&mut app, MenuCommand::SftpDownload);
    assert!(matches!(
        actions.as_slice(),
        [Action::SftpDownload { session: 7, remote }] if remote == "/home/user/a.txt"
    ));

    let _ = render(&mut app, 100, 24);
    app.handle_mouse(right_click(c, r));
    let _ = render(&mut app, 100, 24);
    let actions = click_menu_command(&mut app, MenuCommand::SftpUpload);
    assert!(matches!(actions.as_slice(), [Action::SftpUpload { session: 7 }]));

    let _ = render(&mut app, 100, 24);
    app.handle_mouse(right_click(c, r));
    let _ = render(&mut app, 100, 24);
    let actions = click_menu_command(&mut app, MenuCommand::SftpRename);
    assert!(matches!(actions.as_slice(), [Action::SftpRename { session: 7 }]));

    let _ = render(&mut app, 100, 24);
    app.handle_mouse(right_click(c, r));
    let _ = render(&mut app, 100, 24);
    let actions = click_menu_command(&mut app, MenuCommand::SftpRemove);
    assert!(matches!(actions.as_slice(), [Action::SftpRemove { session: 7 }]));

    let _ = render(&mut app, 100, 24);
    app.handle_mouse(right_click(c, r));
    let _ = render(&mut app, 100, 24);
    let actions = click_menu_command(&mut app, MenuCommand::SftpMkdir);
    assert!(matches!(actions.as_slice(), [Action::SftpMkdir { session: 7 }]));

    let _ = render(&mut app, 100, 24);
    app.handle_mouse(right_click(c, r));
    let _ = render(&mut app, 100, 24);
    let actions = click_menu_command(&mut app, MenuCommand::SftpRefresh);
    assert!(matches!(actions.as_slice(), [Action::SftpRefresh { session: 7 }]));
}

#[test]
fn sftp_row_right_click_selects_row_and_toggles_hidden_files() {
    let mut app = app_with_sftp();
    let _ = render(&mut app, 100, 24);
    let row1 = app.layout.sftp_rows[1].0;
    let (c, r) = center(row1);
    app.handle_mouse(right_click(c, r));
    assert_eq!(app.sftp.as_ref().unwrap().selected, 1, "右键应选中第二行");
    let _ = render(&mut app, 100, 24);
    let actions = click_menu_command(&mut app, MenuCommand::SftpToggleHidden);
    assert!(app.sftp.as_ref().unwrap().show_hidden, "应切换 show_hidden");
    assert!(matches!(actions.as_slice(), [Action::SftpRefresh { session: 7 }]));
}

// ---- 3. 模态框里的可点击控件 ----------------------------------------------

#[test]
fn confirm_modal_ok_and_cancel_buttons_are_clickable() {
    let mut app = app_with_hosts();
    app.modal = Some(Modal::Confirm(ConfirmModal {
        message: "确定要删除主机 “alpha” 吗？".into(),
        action: ConfirmAction::DeleteHost("h1".into()),
    }));
    let _ = render(&mut app, 100, 24);
    let text = lines(&render(&mut app, 100, 24)).join("\n");
    assert!(text.contains("确定"), "确认框缺少确定按钮：\n{text}");
    assert!(text.contains("取消"), "确认框缺少取消按钮：\n{text}");
    let rect = button_rect(&app, ModalButton::Confirm);
    let actions = click_rect(&mut app, rect);
    assert!(app.modal.is_none(), "点击确定后确认框应关闭");
    assert!(matches!(
        actions.as_slice(),
        [Action::ConfirmAction(ConfirmAction::DeleteHost(id))] if id == "h1"
    ));

    // 取消按钮：关闭且不产生动作。
    app.modal = Some(Modal::Confirm(ConfirmModal {
        message: "确定吗？".into(),
        action: ConfirmAction::DeleteHost("h1".into()),
    }));
    let _ = render(&mut app, 100, 24);
    let rect = button_rect(&app, ModalButton::Cancel);
    let actions = click_rect(&mut app, rect);
    assert!(actions.is_empty(), "取消不应产生动作：{actions:?}");
    assert!(app.modal.is_none(), "点击取消后确认框应关闭");
}

#[test]
fn credentials_modal_row_click_selects_and_confirms() {
    let mut app = app_with_hosts();
    let items = vec![
        CredentialItem {
            id: "cred1".into(),
            label: "root@test".into(),
            source: CredentialSource::Vault("cred1".into()),
        },
        CredentialItem {
            id: "__manual__".into(),
            label: "手动输入密码…".into(),
            source: CredentialSource::Manual,
        },
    ];

    app.modal = Some(Modal::Credentials(CredentialsModal {
        title: "选择密码".into(),
        items: items.clone(),
        selected: 0,
        target: protocol_target(),
    }));
    let _ = render(&mut app, 100, 24);
    assert_eq!(app.layout.modal.as_ref().unwrap().rows.len(), 2, "两个凭据行都应可点");
    let row1 = row_rect(&app, 1);
    let actions = click_rect(&mut app, row1);
    assert!(app.modal.is_none(), "点击凭据行后应关闭并确认");
    assert_eq!(actions.len(), 1);
    match &actions[0] {
        Action::PickCredential { item, .. } => {
            assert_eq!(item.source, CredentialSource::Manual, "点击“手动输入密码…”行");
        }
        other => panic!("期望 PickCredential，实际：{other:?}"),
    }

    // 点击已保存凭据行。
    app.modal = Some(Modal::Credentials(CredentialsModal {
        title: "选择密码".into(),
        items: items.clone(),
        selected: 1,
        target: protocol_target(),
    }));
    let _ = render(&mut app, 100, 24);
    let row0 = row_rect(&app, 0);
    let actions = click_rect(&mut app, row0);
    assert!(app.modal.is_none());
    match &actions[0] {
        Action::PickCredential { item, .. } => {
            assert_eq!(item.source, CredentialSource::Vault("cred1".into()));
            assert_eq!(item.label, "root@test");
        }
        other => panic!("期望 PickCredential，实际：{other:?}"),
    }

    // 取消按钮。
    app.modal = Some(Modal::Credentials(CredentialsModal {
        title: "选择密码".into(),
        items,
        selected: 0,
        target: protocol_target(),
    }));
    let _ = render(&mut app, 100, 24);
    let cancel = button_rect(&app, ModalButton::Cancel);
    let actions = click_rect(&mut app, cancel);
    assert!(app.modal.is_none());
    assert!(matches!(actions.as_slice(), [Action::CancelCredential { .. }]), "{actions:?}");
}

#[test]
fn host_editor_modal_rows_and_save_cancel_buttons_are_clickable() {
    let mut app = app_with_hosts();
    let mut host = HostConfig::new("h1", "alpha", "10.0.0.1");
    host.username = "root".into();
    app.modal = Some(Modal::HostEditor(HostEditorModal {
        draft: HostDraft::from_host(&host),
        field: 0,
        editing: true,
        is_new: false,
        error: None,
    }));
    let _ = render(&mut app, 100, 24);
    assert_eq!(app.layout.modal.as_ref().unwrap().rows.len(), 7, "7 个字段行都应可点");
    let field_user = row_rect(&app, 3);
    let actions = click_rect(&mut app, field_user);
    assert!(actions.is_empty());
    match app.modal.as_ref() {
        Some(Modal::HostEditor(h)) => {
            assert_eq!(h.field, 3, "点击第 4 行应选中用户名字段");
            assert!(!h.editing, "点击字段行应退出文本编辑状态");
        }
        other => panic!("应仍停留在主机编辑框：{other:?}"),
    }

    let _ = render(&mut app, 100, 24);
    let save = button_rect(&app, ModalButton::Confirm);
    let actions = click_rect(&mut app, save);
    assert!(app.modal.is_none(), "点击保存后编辑框应关闭");
    match actions.as_slice() {
        [Action::SaveHost { draft, is_new }] => {
            assert_eq!(draft.username, "root");
            assert_eq!(draft.name, "alpha");
            assert!(!*is_new);
        }
        other => panic!("期望 SaveHost，实际：{other:?}"),
    }

    // 取消按钮：关闭且不产生动作。
    app.modal = Some(Modal::HostEditor(HostEditorModal {
        draft: HostDraft::from_host(&host),
        field: 2,
        editing: false,
        is_new: false,
        error: None,
    }));
    let _ = render(&mut app, 100, 24);
    let cancel = button_rect(&app, ModalButton::Cancel);
    let actions = click_rect(&mut app, cancel);
    assert!(actions.is_empty());
    assert!(app.modal.is_none());
}

#[test]
fn text_input_and_help_modals_have_clickable_buttons() {
    let mut app = app_with_hosts();
    app.modal = Some(Modal::TextInput(TextInputModal {
        title: "新建目录".into(),
        hint: "输入新目录名".into(),
        input: "mydir".into(),
        target: TextTarget::SftpMkdir { session: 3 },
        error: None,
    }));
    let _ = render(&mut app, 100, 24);
    let ok = button_rect(&app, ModalButton::Confirm);
    let actions = click_rect(&mut app, ok);
    assert!(app.modal.is_none());
    assert!(matches!(
        actions.as_slice(),
        [Action::SubmitTextInput { input, target: TextTarget::SftpMkdir { session: 3 } }]
            if input == "mydir"
    ));

    app.modal = Some(Modal::TextInput(TextInputModal {
        title: "新建目录".into(),
        hint: "输入新目录名".into(),
        input: "mydir".into(),
        target: TextTarget::SftpMkdir { session: 3 },
        error: None,
    }));
    let _ = render(&mut app, 100, 24);
    let cancel = button_rect(&app, ModalButton::Cancel);
    let actions = click_rect(&mut app, cancel);
    assert!(actions.is_empty());
    assert!(app.modal.is_none());

    app.modal = Some(Modal::Help);
    let _ = render(&mut app, 120, 40);
    let close = button_rect(&app, ModalButton::Close);
    let actions = click_rect(&mut app, close);
    assert!(actions.is_empty());
    assert!(app.modal.is_none(), "点击帮助弹窗的关闭按钮应关闭");
}

#[test]
fn clicks_outside_modal_do_not_leak_to_underlying_ui() {
    let mut app = app_with_hosts();
    app.modal = Some(Modal::Confirm(ConfirmModal {
        message: "确定吗？".into(),
        action: ConfirmAction::DeleteHost("h1".into()),
    }));
    let _ = render(&mut app, 100, 24);
    let host_rect = app.layout.host_rows[1].0;
    let (c, r) = center(host_rect);
    let actions = app.handle_mouse(click(c, r));
    assert!(actions.is_empty());
    assert_eq!(app.selected_host, 0, "弹窗打开时点击不应穿透到主机列表");
    assert!(app.modal.is_some(), "点击弹窗外不应关闭弹窗");
}

// ---- 4. resize 后的命中测试 -------------------------------------------------

#[test]
fn menu_hit_rects_follow_terminal_resize() {
    let mut app = app_with_hosts();
    let _ = render(&mut app, 100, 24);
    open_bar_menu(&mut app, MenuKind::View, 100, 24);

    // 缩小终端并重新渲染：菜单位置应按新尺寸重新计算。
    let _ = render(&mut app, 60, 16);
    let popup = app.layout.menu_popup.expect("菜单应仍然展开");
    assert!(popup.x + popup.width <= 60, "弹层超出新宽度：{popup:?}");
    assert!(popup.y + popup.height <= 16, "弹层超出新高度：{popup:?}");
    let actions = click_menu_command(&mut app, MenuCommand::ToggleSftp);
    assert!(matches!(actions.as_slice(), [Action::ToggleSftp]));
}

#[test]
fn modal_button_rects_follow_terminal_resize() {
    let mut app = app_with_hosts();
    app.modal = Some(Modal::Confirm(ConfirmModal {
        message: "确定吗？".into(),
        action: ConfirmAction::DeleteHost("h1".into()),
    }));
    let _ = render(&mut app, 100, 24);
    let _ = render(&mut app, 60, 16);
    let ml = app.layout.modal.as_ref().expect("模态框布局应已更新");
    assert!(ml.rect.x + ml.rect.width <= 60, "模态框超出新宽度：{:?}", ml.rect);
    assert!(ml.rect.y + ml.rect.height <= 16, "模态框超出新高度：{:?}", ml.rect);
    let ok = button_rect(&app, ModalButton::Confirm);
    let actions = click_rect(&mut app, ok);
    assert!(matches!(actions.as_slice(), [Action::ConfirmAction(_)]), "{actions:?}");
    assert!(app.modal.is_none());
}

// ---- 5. 原有鼠标行为回归 ----------------------------------------------------

#[test]
fn existing_host_click_and_double_click_still_work_with_menu_bar() {
    let mut app = app_with_hosts();
    let _ = render(&mut app, 100, 24);
    let host_rect = app.layout.host_rows[0].0;
    let (c, r) = center(host_rect);

    // 单击选中，不产生动作。
    let actions = app.handle_mouse(click(c, r));
    assert!(actions.is_empty());
    assert_eq!(app.selected_host, 0);

    // 双击连接。
    let actions = app.handle_mouse(click(c, r));
    assert!(matches!(
        actions.as_slice(),
        [Action::Connect { host_id, .. }] if host_id == "h1"
    ));
}

#[test]
fn terminal_mouse_wheel_and_drag_are_not_intercepted_by_menu_features() {
    let mut app = app_with_hosts();
    let _ = render(&mut app, 100, 24);
    let term = app.layout.terminal;
    let (c, r) = center(term);

    // 滚轮仍命中终端区域。
    let actions = app.handle_mouse(mouse_event(MouseEventKind::ScrollUp, c, r, KeyModifiers::NONE));
    assert!(matches!(actions.as_slice(), [Action::None]), "{actions:?}");

    // 终端按下/拖动/抬起流程不 panic，且不会打开菜单。
    app.handle_mouse(click(c, r));
    app.handle_mouse(mouse_event(MouseEventKind::Drag(MouseButton::Left), c + 2, r, KeyModifiers::NONE));
    app.handle_mouse(mouse_event(MouseEventKind::Up(MouseButton::Left), c + 2, r, KeyModifiers::NONE));
    assert!(app.menu.is_none());
    assert!(app.mouse_anchor.is_none());
}

#[test]
fn host_and_sftp_context_menus_have_expected_item_count() {
    assert_eq!(menu_items(MenuKind::HostContext).len(), 6);
    assert_eq!(menu_items(MenuKind::SftpContext).len(), 7);
    assert_eq!(menu_items(MenuKind::Session).len(), 3);
    assert_eq!(menu_items(MenuKind::Host).len(), 6);
    assert_eq!(menu_items(MenuKind::View).len(), 3);
    assert_eq!(menu_items(MenuKind::Help).len(), 2);
}

#[test]
fn host_editor_mouse_save_validates_and_keeps_modal_on_error() {
    let mut app = app_with_hosts();
    let mut m = HostEditorModal::for_new_host("root");
    m.draft.host = String::new();
    m.editing = false;
    app.modal = Some(Modal::HostEditor(m));
    let _ = render(&mut app, 100, 24);
    let save = button_rect(&app, ModalButton::Confirm);
    let actions = click_rect(&mut app, save);
    assert!(actions.is_empty(), "校验失败不应产生 SaveHost：{actions:?}");
    match app.modal.as_ref() {
        Some(Modal::HostEditor(h)) => {
            assert!(h.error.as_deref().unwrap_or("").contains("主机"), "{:?}", h.error);
            assert!(!h.editing);
        }
        other => panic!("校验失败应保留主机编辑框：{other:?}"),
    }
    let text = lines(&render(&mut app, 100, 24)).join("\n");
    assert!(text.contains("错误"), "屏幕应显示校验错误：\n{text}");

    // 修正后再次点击保存可成功。
    if let Some(Modal::HostEditor(h)) = app.modal.as_mut() {
        h.draft.host = "10.0.0.9".into();
    }
    let _ = render(&mut app, 100, 24);
    let save = button_rect(&app, ModalButton::Confirm);
    let actions = click_rect(&mut app, save);
    assert!(matches!(actions.as_slice(), [Action::SaveHost { .. }]), "{actions:?}");
    assert!(app.modal.is_none());
}
