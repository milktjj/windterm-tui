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
    CredentialsModal, Focus, HostDraft, HostEditorModal, Modal, ModalButton, ProxyAuthModal, SftpRuntime,
    StatusKind, TextInputModal, TextTarget,
};
use windterm_tui::clipboard::{ClipboardBackend, ClipboardError};
use windterm_tui::config::{AppConfig, HostConfig};
use windterm_tui::menu::{menu_item_index, menu_items, MenuCommand, MenuKind};
use windterm_tui::sftp::SftpEntry;
use windterm_tui::snippet::Snippet;
use windterm_tui::ssh::SshFailure;
use windterm_tui::ssh::{CredentialKind, CredentialRequest, Role};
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
    app.sftp_runtimes.insert(
        7,
        SftpRuntime::for_test(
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
        ),
    );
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
    let (tx, _rx) = tokio::sync::oneshot::channel();
    CredentialTarget::ProtocolAuth {
        request: CredentialRequest {
            request_id: 1,
            session_id: 1,
            attempt: 1,
            role: Role::Target,
            host_label: "alpha".into(),
            kind: CredentialKind::Password,
            username_hint: None,
            reply: tx,
        },
    }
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
    assert!(text.contains("?=帮助"), "状态栏应显示单键快捷键提示");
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
    assert_eq!(app.active_sftp().unwrap().selected, 0);
    assert_eq!(app.menu.as_ref().map(|m| m.kind), Some(MenuKind::SftpContext));
    let _ = render(&mut app, 100, 24);
    let text = lines(&render(&mut app, 100, 24)).join("\n");
    assert!(text.contains("上传（本地文件…）"), "SFTP 右键菜单缺少上传：\n{text}");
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
    assert_eq!(app.active_sftp().unwrap().selected, 1, "右键应选中第二行");
    let _ = render(&mut app, 100, 24);
    let actions = click_menu_command(&mut app, MenuCommand::SftpToggleHidden);
    assert!(app.active_sftp().unwrap().show_hidden, "应切换 show_hidden");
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
        credential_name: None,
        jump_name: None,
        proxy_credential_name: None,
    }));
    let _ = render(&mut app, 100, 24);
    assert_eq!(app.layout.modal.as_ref().unwrap().rows.len(), 15, "15 个字段行都应可点");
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
        credential_name: None,
        jump_name: None,
        proxy_credential_name: None,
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
        cursor: "mydir".chars().count(),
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
        cursor: "mydir".chars().count(),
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
    assert_eq!(menu_items(MenuKind::Session).len(), 5);
    assert_eq!(menu_items(MenuKind::SessionContext).len(), 15);
    assert_eq!(menu_items(MenuKind::Host).len(), 11);
    assert_eq!(menu_items(MenuKind::View).len(), 5);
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

// ---- 6. 命名凭证管理 / 编辑器 / 选择器（键盘 + 鼠标） ---------------------

fn app_with_vault_creds() -> (App, tempfile::TempDir) {
    use windterm_tui::vault::{Credential, Vault};
    let dir = tempfile::tempdir().unwrap();
    let vpath = dir.path().join("vault.bin");
    let mut vault = Vault::create(&vpath, "master").unwrap();
    vault.set("cred-1", Credential::with_password("生产", "deploy", "pw-1"));
    let mut c2 = Credential::with_password("备用", "ops", "pw-2");
    c2.key_passphrase = Some("kp-2".into());
    vault.set("cred-2", c2);
    vault.save().unwrap();
    let mut cfg = AppConfig::default();
    let mut h1 = HostConfig::new("h1", "alpha", "10.0.0.1");
    h1.username = "deploy".into();
    h1.credential_refs = vec!["cred-1".into()];
    cfg.hosts.push(h1);
    (App::new(cfg, Some(vault)), dir)
}

#[test]
fn credential_manager_mouse_click_rows_buttons_and_delete_policy() {
    let (mut app, _dir) = app_with_vault_creds();
    app.open_credential_manager();
    let _ = render(&mut app, 100, 24);
    let text = lines(&render(&mut app, 100, 24)).join("\n");
    for needle in ["凭证管理", "生产", "deploy", "已存***", "引用:1", "备用", "ops", "引用:0"] {
        assert!(text.contains(needle), "凭证管理弹窗缺少 `{needle}`：\n{text}");
    }
    assert!(!text.contains("pw-1") && !text.contains("pw-2"), "不应显示密码明文：\n{text}");
    assert_eq!(app.layout.modal.as_ref().unwrap().rows.len(), 2, "两条凭证行都应可点");

    // 点击第 2 行选中备用（未被引用）。
    let row1 = row_rect(&app, 1);
    let actions = click_rect(&mut app, row1);
    assert!(actions.is_empty());
    match app.modal.as_ref() {
        Some(Modal::CredentialManager(m)) => assert_eq!(m.selected, 1),
        other => panic!("{other:?}"),
    }

    // 点击「删除」→ 进入删除确认；点击「取消」→ 回到列表。
    let _ = render(&mut app, 100, 24);
    let del = button_rect(&app, ModalButton::Delete);
    let actions = click_rect(&mut app, del);
    assert!(actions.is_empty());
    let _ = render(&mut app, 100, 24);
    match app.modal.as_ref() {
        Some(Modal::CredentialManager(m)) => assert_eq!(m.delete_target.as_deref(), Some("cred-2")),
        other => panic!("{other:?}"),
    }
    let text = lines(&render(&mut app, 100, 24)).join("\n");
    assert!(text.contains("确定要删除凭证"), "应显示删除确认：\n{text}");
    let cancel = button_rect(&app, ModalButton::Cancel);
    let actions = click_rect(&mut app, cancel);
    assert!(actions.is_empty());
    match app.modal.as_ref() {
        Some(Modal::CredentialManager(m)) => {
            assert!(m.delete_target.is_none());
            assert!(m.error.is_none());
        }
        other => panic!("取消删除后应回到凭证管理列表：{other:?}"),
    }

    // 点击被引用的生产（第 1 行）→ 删除被阻止并显示引用数。
    let _ = render(&mut app, 100, 24);
    let row0 = row_rect(&app, 0);
    click_rect(&mut app, row0);
    let _ = render(&mut app, 100, 24);
    let del = button_rect(&app, ModalButton::Delete);
    let actions = click_rect(&mut app, del);
    assert!(actions.is_empty());
    match app.modal.as_ref() {
        Some(Modal::CredentialManager(m)) => {
            assert!(m.delete_target.is_none(), "被引用凭证不应进入删除确认");
            assert!(m.error.as_deref().unwrap_or("").contains("1 台主机引用"), "{:?}", m.error);
        }
        other => panic!("{other:?}"),
    }
    let text = lines(&render(&mut app, 100, 24)).join("\n");
    assert!(text.contains("无法删除"), "应显示阻止删除提示：\n{text}");

    // 删除未被引用的备用：确认按钮产生 DeleteCredential。
    let _ = render(&mut app, 100, 24);
    let row1 = row_rect(&app, 1);
    click_rect(&mut app, row1);
    let _ = render(&mut app, 100, 24);
    let del = button_rect(&app, ModalButton::Delete);
    click_rect(&mut app, del);
    let _ = render(&mut app, 100, 24);
    let ok = button_rect(&app, ModalButton::Confirm);
    let actions = click_rect(&mut app, ok);
    assert!(matches!(
        actions.as_slice(),
        [Action::DeleteCredential { id }] if id == "cred-2"
    ));
    assert!(app.modal.is_none(), "确认删除后模态框交给主循环处理");

    // 点击「新建」打开凭证编辑框；点击「取消」回到凭证管理列表。
    app.open_credential_manager();
    let _ = render(&mut app, 100, 24);
    let new_btn = button_rect(&app, ModalButton::New);
    let actions = click_rect(&mut app, new_btn);
    assert!(actions.is_empty());
    assert!(matches!(app.modal, Some(Modal::CredentialEditor(_))));
    let _ = render(&mut app, 100, 24);
    let cancel = button_rect(&app, ModalButton::Cancel);
    let actions = click_rect(&mut app, cancel);
    assert!(actions.is_empty());
    assert!(matches!(app.modal, Some(Modal::CredentialManager(_))), "取消编辑应回到凭证管理");
}

#[test]
fn credential_editor_mouse_pwd_mask_validation_and_save() {
    use windterm_tui::vault::Vault;
    let (mut app, dir) = app_with_vault_creds();
    let cfg_path = dir.path().join("config.toml");
    app.open_credential_manager();
    let _ = render(&mut app, 100, 24);
    let new_btn = button_rect(&app, ModalButton::New);
    click_rect(&mut app, new_btn);
    let _ = render(&mut app, 100, 24);
    assert_eq!(app.layout.modal.as_ref().unwrap().rows.len(), 4, "新建时 4 个字段行可点");
    let text = lines(&render(&mut app, 100, 24)).join("\n");
    for needle in ["新建凭证", "名称", "用户名", "密码", "私钥口令"] {
        assert!(text.contains(needle), "新建凭证弹窗缺少 `{needle}`：\n{text}");
    }

    // 点击密码行选中字段，Enter 进入编辑，输入明文密码后屏幕必须是掩码。
    let pwd_row = row_rect(&app, 2);
    click_rect(&mut app, pwd_row);
    match app.modal.as_ref() {
        Some(Modal::CredentialEditor(e)) => {
            assert_eq!(e.field, 2);
            assert!(!e.editing);
        }
        other => panic!("{other:?}"),
    }
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    for c in "MOUSEPW123".chars() {
        app.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }
    let text = lines(&render(&mut app, 100, 24)).join("\n");
    assert!(!text.contains("MOUSEPW123"), "密码绝不能明文显示：\n{text}");
    assert!(text.contains("**********"), "密码应显示为 * 掩码：\n{text}");

    // 直接点击保存：名称/用户名为空，校验失败保留弹窗并显示中文错误。
    let save = button_rect(&app, ModalButton::Confirm);
    let actions = click_rect(&mut app, save);
    assert!(actions.is_empty());
    match app.modal.as_ref() {
        Some(Modal::CredentialEditor(e)) => {
            assert!(e.error.as_deref().unwrap_or("").contains("凭证名称不能为空"), "{:?}", e.error);
            assert_eq!(e.field, 2);
        }
        other => panic!("校验失败应保留编辑框：{other:?}"),
    }
    let text = lines(&render(&mut app, 100, 24)).join("\n");
    assert!(text.contains("错误") && text.contains("凭证名称不能为空"), "{text}");

    // 填好名称/用户名后点击保存。
    if let Some(Modal::CredentialEditor(e)) = app.modal.as_mut() {
        e.name = "新凭证".into();
        e.username = "admin".into();
        e.editing = false;
    }
    let _ = render(&mut app, 100, 24);
    let save = button_rect(&app, ModalButton::Confirm);
    let actions = click_rect(&mut app, save);
    let editor = match actions.into_iter().next() {
        Some(Action::SaveCredential { editor }) => *editor,
        other => panic!("期望 SaveCredential：{other:?}"),
    };
    let id = app.save_credential(editor, &cfg_path).unwrap();
    let v = Vault::open(&dir.path().join("vault.bin"), "master").unwrap();
    assert_eq!(v.password(&id), Some("MOUSEPW123"));
    assert_eq!(v.username(&id), Some("admin"));
    assert!(app.status.as_ref().unwrap().text.find("MOUSEPW123").is_none());

    // 编辑已有凭证：显示 6 个字段（含清除开关），并渲染掩码占位提示。
    app.open_credential_manager();
    let _ = render(&mut app, 100, 24);
    let row0 = row_rect(&app, 0);
    click_rect(&mut app, row0);
    let _ = render(&mut app, 100, 24);
    let edit = button_rect(&app, ModalButton::Edit);
    click_rect(&mut app, edit);
    let _ = render(&mut app, 100, 24);
    assert_eq!(app.layout.modal.as_ref().unwrap().rows.len(), 6, "编辑时含清除开关共 6 行");
    let text = lines(&render(&mut app, 100, 24)).join("\n");
    assert!(text.contains("清除已存密码"), "{text}");
    assert!(text.contains("清除已存口令"), "{text}");
    assert!(text.contains("留空保持原密码"), "{text}");
    assert!(!text.contains("pw-1"), "编辑框不应显示旧密码：\n{text}");
}

#[test]
fn host_editor_credential_row_click_opens_chooser_and_mouse_selects() {
    let (mut app, _dir) = app_with_vault_creds();
    let host = HostConfig::new("new", "web", "10.0.0.9");
    app.modal = Some(Modal::HostEditor(HostEditorModal::for_existing(&host, None)));
    let _ = render(&mut app, 100, 24);
    assert_eq!(app.layout.modal.as_ref().unwrap().rows.len(), 15, "15 个字段行可点");
    let cred_row = row_rect(&app, 7);
    let actions = click_rect(&mut app, cred_row);
    assert!(actions.is_empty());
    assert!(matches!(app.modal, Some(Modal::CredentialPair(_))), "点击凭证行应打开多选配对弹窗");
    let text = lines(&render(&mut app, 100, 24)).join("\n");
    assert!(text.contains("生产（deploy）"), "配对弹窗缺少凭证：\n{text}");
    assert!(text.contains("新建凭证"), "配对弹窗缺少新建按钮：\n{text}");
    assert!(text.contains("清空配对"), "配对弹窗缺少清空按钮：\n{text}");
    assert_eq!(app.layout.modal.as_ref().unwrap().rows.len(), 2, "2 条凭证行可勾选");

    // 鼠标点击第一条凭证勾选，再点击“确定”回到主机编辑器并同步用户名/摘要。
    let row0 = row_rect(&app, 0);
    let actions = click_rect(&mut app, row0);
    assert!(actions.is_empty());
    let _ = render(&mut app, 100, 24);
    let confirm = button_rect(&app, ModalButton::Confirm);
    click_rect(&mut app, confirm);
    match app.modal.as_ref() {
        Some(Modal::HostEditor(h)) => {
            assert_eq!(h.draft.credential_refs.as_slice(), ["cred-1"]);
            assert_eq!(h.draft.username, "deploy");
            assert_eq!(h.credential_name.as_deref(), Some("生产（deploy）"));
            assert_eq!(h.field_value_at(7), "生产（deploy）");
        }
        other => panic!("确认配对后应回到主机编辑器：{other:?}"),
    }

    // 再次打开配对弹窗：点击“新建凭证”按钮 → 内联新建凭证编辑框。
    let _ = render(&mut app, 100, 24);
    let cred_row = row_rect(&app, 7);
    click_rect(&mut app, cred_row);
    let _ = render(&mut app, 100, 24);
    let new_btn = button_rect(&app, ModalButton::New);
    click_rect(&mut app, new_btn);
    match app.modal.as_ref() {
        Some(Modal::CredentialEditor(e)) => {
            assert!(matches!(e.return_to, windterm_tui::app::CredentialReturn::HostPairing(_)));
            assert_eq!(e.username, "deploy", "内联新建预填主机当前用户名");
        }
        other => panic!("{other:?}"),
    }

    // 打开选择列表点击取消：回到主机编辑器而不是关闭。
    if let Some(Modal::CredentialEditor(e)) = app.modal.as_mut() {
        e.return_to = windterm_tui::app::CredentialReturn::Manager;
    }
    app.modal = Some(Modal::HostEditor(HostEditorModal::for_existing(&host, None)));
    let _ = render(&mut app, 100, 24);
    let cred_row = row_rect(&app, 7);
    click_rect(&mut app, cred_row);
    let _ = render(&mut app, 100, 24);
    let cancel = button_rect(&app, ModalButton::Cancel);
    let actions = click_rect(&mut app, cancel);
    assert!(actions.is_empty());
    assert!(matches!(app.modal, Some(Modal::HostEditor(_))));
}

#[test]
fn top_host_menu_has_manage_credentials_item() {
    let mut app = app_with_hosts();
    let _ = render(&mut app, 100, 24);
    open_bar_menu(&mut app, MenuKind::Host, 100, 24);
    let text = lines(&render(&mut app, 100, 24)).join("\n");
    assert!(text.contains("凭证管理…"), "主机菜单缺少凭证管理入口：\n{text}");
    let actions = click_menu_command(&mut app, MenuCommand::ManageCredentials);
    assert!(matches!(actions.as_slice(), [Action::ManageCredentials]), "{actions:?}");
}

#[test]
fn password_text_input_modals_render_masked() {
    let mut app = app_with_hosts();
    app.modal = Some(Modal::TextInput(TextInputModal {
        title: "手动输入密码".into(),
        hint: "输入密码后回车".into(),
        input: "manual-secret".into(),
        cursor: "manual-secret".chars().count(),
        target: TextTarget::ManualPassword { target: Box::new(protocol_target()) },
        error: None,
    }));
    let text = lines(&render(&mut app, 100, 24)).join("\n");
    assert!(!text.contains("manual-secret"), "手动密码输入框必须掩码：\n{text}");
    assert!(text.contains(&"*".repeat("manual-secret".len())), "应显示 * 掩码：\n{text}");

    app.modal = Some(Modal::TextInput(TextInputModal {
        title: "设置私钥口令".into(),
        hint: "输入口令".into(),
        input: "kp-secret".into(),
        cursor: "kp-secret".chars().count(),
        target: TextTarget::SetHostKeyPassphrase { host_id: "h1".into() },
        error: None,
    }));
    let text = lines(&render(&mut app, 100, 24)).join("\n");
    assert!(!text.contains("kp-secret"), "私钥口令输入框必须掩码：\n{text}");
    assert!(text.contains(&"*".repeat("kp-secret".len())), "{text}");

    // 证据弹窗：名称（用户名）展示与新增按钮。
    let items = vec![
        CredentialItem {
            id: "cred-1".into(),
            label: "生产（deploy）".into(),
            source: CredentialSource::Vault("cred-1".into()),
        },
        CredentialItem {
            id: "__manual__".into(),
            label: "手动输入密码…".into(),
            source: CredentialSource::Manual,
        },
    ];
    app.modal = Some(Modal::Credentials(CredentialsModal {
        title: "选择密码".into(),
        items,
        selected: 0,
        target: protocol_target(),
    }));
    let text = lines(&render(&mut app, 100, 24)).join("\n");
    assert!(text.contains("生产（deploy）"), "{text}");
    assert!(text.contains("手动输入密码…"), "{text}");
}

// ---- 过滤后的鼠标命中映射 ------------------------------------------------

fn press(app: &mut App, code: KeyCode) {
    app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
}

fn filter_sidebar_to(app: &mut App, query: &str) {
    press(app, KeyCode::Char('/'));
    for c in query.chars() {
        press(app, KeyCode::Char(c));
    }
    press(app, KeyCode::Enter);
}

#[test]
fn filtered_sidebar_mouse_rows_map_to_original_hosts() {
    let mut app = app_with_hosts();
    app.focus = Focus::Sidebar;
    filter_sidebar_to(&mut app, "beta");
    let _ = render(&mut app, 100, 24);
    assert_eq!(app.layout.host_rows.len(), 1, "过滤后只应记录可见行");
    assert_eq!(app.layout.host_rows[0].1, 1, "命中矩形应映射回原始下标 beta");
    let rect = app.layout.host_rows[0].0;
    let (c, r) = center(rect);
    // 单击选中过滤后的 beta。
    app.last_click = None;
    let actions = app.handle_mouse(click(c, r));
    assert!(actions.is_empty());
    assert_eq!(app.selected_host, 1);
    // 双击连接 beta。
    let actions = app.handle_mouse(click(c, r));
    assert!(
        matches!(
            actions.as_slice(),
            [Action::Connect { host_id, .. }] if host_id == "h2"
        ),
        "双击过滤后的行应连接 beta：{actions:?}"
    );

    // 右键上下文菜单也映射到 beta。
    let mut app = app_with_hosts();
    app.focus = Focus::Sidebar;
    filter_sidebar_to(&mut app, "beta");
    let _ = render(&mut app, 100, 24);
    let rect = app.layout.host_rows[0].0;
    let (c, r) = center(rect);
    let actions = app.handle_mouse(right_click(c, r));
    assert!(actions.is_empty());
    assert_eq!(app.menu.as_ref().map(|m| m.kind), Some(MenuKind::HostContext));
    assert_eq!(app.selected_host, 1);
}

#[test]
fn filtered_sftp_mouse_rows_map_to_original_entries() {
    let mut app = app_with_sftp();
    app.focus = Focus::Sftp;
    press(&mut app, KeyCode::Char('/'));
    for c in "doc".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    press(&mut app, KeyCode::Enter);
    let _ = render(&mut app, 100, 24);
    assert_eq!(app.layout.sftp_rows.len(), 1);
    assert_eq!(app.layout.sftp_rows[0].1, 1, "应映射回 docs 原始下标");
    let rect = app.layout.sftp_rows[0].0;
    let (c, r) = center(rect);
    let actions = app.handle_mouse(click(c, r));
    assert!(actions.is_empty());
    assert_eq!(app.active_sftp().unwrap().selected, 1);
    let actions = app.handle_mouse(right_click(c, r));
    assert!(actions.is_empty());
    assert_eq!(app.menu.as_ref().map(|m| m.kind), Some(MenuKind::SftpContext));
    assert_eq!(app.active_sftp().unwrap().selected, 1);
}

#[test]
fn quit_confirmation_buttons_are_clickable() {
    let mut app = app_with_hosts();
    app.create_session_record(HostConfig::new("p1", "pending", "127.0.0.1"));
    app.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));
    assert!(matches!(app.modal, Some(Modal::Confirm(_))));
    let _ = render(&mut app, 100, 24);
    let cancel = button_rect(&app, ModalButton::Cancel);
    let actions = click_rect(&mut app, cancel);
    assert!(actions.is_empty());
    assert!(!app.quit, "取消不应退出");
    assert!(app.modal.is_none(), "取消后应关闭确认框回到界面");

    app.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));
    let _ = render(&mut app, 100, 24);
    let ok = button_rect(&app, ModalButton::Confirm);
    let actions = click_rect(&mut app, ok);
    assert!(matches!(actions.as_slice(), [Action::ConfirmAction(ConfirmAction::Quit)]));
    assert!(app.quit, "点击确定按钮应确认退出");
}

#[test]
fn host_editor_jump_row_click_opens_chooser_and_mouse_selects() {
    let mut app = app_with_hosts();
    let host = HostConfig::new("new", "web", "10.0.0.9");
    app.modal = Some(Modal::HostEditor(HostEditorModal::for_new_host("root")));
    if let Some(Modal::HostEditor(h)) = app.modal.as_mut() {
        h.draft = HostDraft::from_host(&host);
        h.is_new = true;
        h.editing = false;
    }
    let _ = render(&mut app, 100, 24);
    let jump_row = row_rect(&app, 8);
    let actions = click_rect(&mut app, jump_row);
    assert!(actions.is_empty());
    assert!(matches!(app.modal, Some(Modal::JumpChooser(_))), "点击跳板机行应打开选择列表");
    let text = lines(&render(&mut app, 100, 24)).join("\n");
    assert!(text.contains("无（直连）"), "选择列表缺少无：\n{text}");
    assert!(text.contains("beta"), "选择列表缺少已有主机：\n{text}");
    // 行 0 = 无，行 1 = alpha(h1)，行 2 = beta(h2)。
    let row2 = row_rect(&app, 2);
    let actions = click_rect(&mut app, row2);
    assert!(actions.is_empty());
    match app.modal.as_ref() {
        Some(Modal::HostEditor(h)) => {
            assert_eq!(h.draft.proxy_jump.as_deref(), Some("h2"));
            assert_eq!(h.jump_name.as_deref(), Some("beta"));
            assert_eq!(h.field_value_at(8), "beta");
        }
        other => panic!("点击跳板机行应回到主机编辑器：{other:?}"),
    }
}

#[test]
fn proxy_auth_modal_masks_password_and_buttons_work() {
    let mut app = app_with_hosts();
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    app.modal = Some(Modal::ProxyAuth(ProxyAuthModal {
        request: CredentialRequest {
            request_id: 1,
            session_id: 1,
            attempt: 1,
            role: Role::Proxy,
            host_label: "代理 127.0.0.1:8080".into(),
            kind: CredentialKind::ProxyPassword,
            username_hint: Some("pxuser".into()),
            reply: tx,
        },
        username: "pxuser".into(),
        password: "pxpass".into(),
        field: 1,
        error: None,
    }));
    let buf = render(&mut app, 100, 24);
    let text = lines(&buf).join("\n");
    assert!(text.contains("代理认证"), "{text}");
    assert!(text.contains("127.0.0.1:8080"), "{text}");
    assert!(text.contains("pxuser"), "{text}");
    assert!(text.contains("******"), "密码应掩码显示：{text}");
    assert!(!text.contains("pxpass"), "不得显示明文密码：{text}");
    // 点击用户名字段行选中字段 0。
    let user_row = row_rect(&app, 0);
    let actions = click_rect(&mut app, user_row);
    assert!(actions.is_empty());
    match app.modal.as_ref() {
        Some(Modal::ProxyAuth(p)) => assert_eq!(p.field, 0),
        other => panic!("{other:?}"),
    }
    // 点击确定提交。
    let _ = render(&mut app, 100, 24);
    let ok = button_rect(&app, ModalButton::Confirm);
    let actions = click_rect(&mut app, ok);
    match actions.as_slice() {
        [Action::SubmitProxyAuth { username, password, .. }] => {
            assert_eq!(username, "pxuser");
            assert_eq!(password, "pxpass");
        }
        other => panic!("期望 SubmitProxyAuth：{other:?}"),
    }
    assert!(app.modal.is_none());

    // 取消按钮应答 None。
    let (tx, mut rx2) = tokio::sync::oneshot::channel();
    app.modal = Some(Modal::ProxyAuth(ProxyAuthModal {
        request: CredentialRequest {
            request_id: 2,
            session_id: 1,
            attempt: 1,
            role: Role::Proxy,
            host_label: "代理 p:80".into(),
            kind: CredentialKind::ProxyPassword,
            username_hint: None,
            reply: tx,
        },
        username: String::new(),
        password: String::new(),
        field: 0,
        error: None,
    }));
    let _ = render(&mut app, 100, 24);
    let cancel = button_rect(&app, ModalButton::Cancel);
    let actions = click_rect(&mut app, cancel);
    match actions.into_iter().next() {
        Some(Action::CancelCredential { target: CredentialTarget::ProtocolAuth { request } }) => {
            request.answer(None);
        }
        other => panic!("期望 CancelCredential：{other:?}"),
    }
    assert!(matches!(rx2.try_recv(), Ok(None)));
    let _ = rx.try_recv();
}

#[test]
fn r8_snippet_list_and_editor_are_clickable() {
    let mut cfg = AppConfig::default();
    cfg.snippets.push(Snippet::new("ls", "ls -la"));
    let mut second = Snippet::new("pwd", "pwd");
    second.send_newline = false;
    cfg.snippets.push(second);
    let mut app = App::new(cfg, None);
    app.open_snippet_list();
    let buf = render(&mut app, 100, 30);
    let text = lines(&buf).join("\n");
    assert!(text.contains("快捷命令片段"), "{text}");
    assert!(text.contains("ls -la") && text.contains("pwd"), "{text}");
    assert_eq!(app.layout.modal.as_ref().unwrap().rows.len(), 2, "两个片段行都应可点");

    // 点击第二行选中。
    let r1 = row_rect(&app, 1);
    let actions = click_rect(&mut app, r1);
    assert!(actions.is_empty());
    match app.modal.as_ref() {
        Some(Modal::Snippets(m)) => assert_eq!(m.selected, 1),
        other => panic!("{other:?}"),
    }
    // 点击「新建」打开编辑弹窗。
    let new_btn = button_rect(&app, ModalButton::New);
    let actions = click_rect(&mut app, new_btn);
    assert!(actions.is_empty());
    match app.modal.as_ref() {
        Some(Modal::SnippetEditor(e)) => {
            assert!(e.index.is_none());
            assert!(e.editing);
        }
        other => panic!("应打开片段编辑弹窗：{other:?}"),
    }
    let _ = render(&mut app, 100, 30);
    assert_eq!(app.layout.modal.as_ref().unwrap().rows.len(), 3, "名称/内容/发送回车三行");
    // 点击「发送回车」字段行切换开关。
    let r2 = row_rect(&app, 2);
    let _ = click_rect(&mut app, r2);
    match app.modal.as_ref() {
        Some(Modal::SnippetEditor(e)) => {
            assert_eq!(e.field, 2);
            assert!(!e.send_newline, "点击发送回车行应切换为否");
        }
        other => panic!("{other:?}"),
    }
    // 输入名称后点击保存按钮产生 SaveSnippet 动作（验证按钮可点）。
    match app.modal.as_mut() {
        Some(Modal::SnippetEditor(e)) => {
            e.name = "who".into();
            e.payload = "whoami".into();
        }
        _ => panic!("missing editor"),
    }
    let _ = render(&mut app, 100, 30);
    let save_btn = button_rect(&app, ModalButton::Confirm);
    let actions = click_rect(&mut app, save_btn);
    assert!(
        matches!(actions.as_slice(), [Action::SaveSnippet { editor }] if editor.name == "who" && !editor.send_newline),
        "{actions:?}"
    );

    // 列表：编辑现有片段产生编辑框；删除产生 DeleteSnippet；关闭按钮关闭。
    app.open_snippet_list_selected(Some(1));
    let _ = render(&mut app, 100, 30);
    let edit_btn = button_rect(&app, ModalButton::Edit);
    let _ = click_rect(&mut app, edit_btn);
    match app.modal.as_ref() {
        Some(Modal::SnippetEditor(e)) => {
            assert_eq!(e.index, Some(1));
            assert_eq!(e.name, "pwd");
        }
        other => panic!("{other:?}"),
    }
    let _ = render(&mut app, 100, 30);
    let cancel_btn = button_rect(&app, ModalButton::Cancel);
    let _ = click_rect(&mut app, cancel_btn);
    assert!(matches!(app.modal, Some(Modal::Snippets(_))), "取消编辑应返回列表");
    let _ = render(&mut app, 100, 30);
    let del_btn = button_rect(&app, ModalButton::Delete);
    let actions = click_rect(&mut app, del_btn);
    assert!(matches!(actions.as_slice(), [Action::DeleteSnippet { index: 1 }]), "{actions:?}");
    let _ = render(&mut app, 100, 30);
    let close_btn = button_rect(&app, ModalButton::Close);
    let _ = click_rect(&mut app, close_btn);
    assert!(app.modal.is_none(), "关闭按钮应关闭列表");

    // 列表发送按钮：无活动会话时提示并保留列表。
    app.open_snippet_list();
    let _ = render(&mut app, 100, 30);
    let send_btn = button_rect(&app, ModalButton::Confirm);
    let actions = click_rect(&mut app, send_btn);
    assert!(actions.is_empty());
    assert!(matches!(app.modal, Some(Modal::Snippets(_))));
    assert!(app.status.as_ref().is_some_and(|s| s.text.contains("请先连接到一个主机")), "{:?}", app.status);
}

#[test]
fn r8_session_menu_snippet_item_opens_list() {
    let mut app = App::new(AppConfig::default(), None);
    let _ = render(&mut app, 100, 30);
    open_bar_menu(&mut app, MenuKind::Session, 100, 30);
    let actions = click_menu_command(&mut app, MenuCommand::ManageSnippets);
    assert!(actions.is_empty());
    assert!(matches!(app.modal, Some(Modal::Snippets(_))), "{:?}", app.modal);
}

#[test]
fn r7_host_key_confirm_and_export_modals_clickable() {
    // 主机密钥确认框：点击「信任」产生重连动作。
    let mut cfg = AppConfig::default();
    let host = HostConfig::new("h1", "prod", "10.0.0.1");
    cfg.hosts.push(host.clone());
    cfg.known_hosts.insert("10.0.0.1:22".into(), "SHA256:old".into());
    let mut app = App::new(cfg, None);
    let id = app.create_session_record(host);
    app.on_ssh_disconnected(
        id,
        1,
        SshFailure::HostKeyMismatch {
            role: windterm_tui::ssh::Role::Target,
            host: "10.0.0.1".into(),
            port: 22,
            expected: "SHA256:old".into(),
            actual: "SHA256:new".into(),
            name: None,
        },
    );
    let _ = render(&mut app, 100, 30);
    let trust = button_rect(&app, ModalButton::Confirm);
    let actions = click_rect(&mut app, trust);
    assert!(
        matches!(actions.as_slice(), [Action::ReconnectTrusted { session }] if *session == id),
        "{actions:?}"
    );
    assert!(app.modal.is_none());
    assert_eq!(app.config.known_hosts.get("10.0.0.1:22").map(String::as_str), Some("SHA256:new"));

    // 导出模态框：可点击字段行和导出按钮。
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out.wtex");
    let mut b = App::new(AppConfig::default(), None);
    b.set_config_path(dir.path().join("config.toml"));
    b.open_export_config_modal();
    let _ = render(&mut b, 100, 30);
    assert_eq!(b.layout.modal.as_ref().unwrap().rows.len(), 3, "路径/导出密码/确认密码三行");
    let r2 = row_rect(&b, 2);
    let _ = click_rect(&mut b, r2);
    match b.modal.as_ref() {
        Some(Modal::ExportConfig(m)) => assert_eq!(m.field, 2),
        other => panic!("{other:?}"),
    }
    match b.modal.as_mut() {
        Some(Modal::ExportConfig(m)) => {
            m.path = out.display().to_string();
            m.password = "pw".to_string().into();
            m.confirm = "pw".to_string().into();
        }
        _ => panic!("missing export modal"),
    }
    let _ = render(&mut b, 100, 30);
    let export_btn = button_rect(&b, ModalButton::Confirm);
    let actions = click_rect(&mut b, export_btn);
    assert!(actions.is_empty());
    assert!(b.modal.is_none());
    assert!(out.exists(), "点击导出按钮应写出导出文件");

    // Host 菜单包含修改主密码 / 导出 / 导入入口。
    assert!(menu_item_index(MenuKind::Host, MenuCommand::ChangeMasterPassword).is_some());
    assert!(menu_item_index(MenuKind::Host, MenuCommand::ExportConfig).is_some());
    assert!(menu_item_index(MenuKind::Host, MenuCommand::ImportConfig).is_some());
    b.open_import_config_modal();
    assert!(matches!(b.modal, Some(Modal::ImportConfig(_))));
}
