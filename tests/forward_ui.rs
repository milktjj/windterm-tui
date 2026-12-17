//! R4 端口转发管理界面测试（菜单 / 列表 / 编辑表单 / 主机选择 / 鼠标 / 键提示）。

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::Terminal;
use unicode_width::UnicodeWidthStr;
use windterm_tui::app::{Action, App, ForwardDraft, ForwardStatus, Modal, ModalButton, FORWARD_FIELDS};
use windterm_tui::config::{AppConfig, HostConfig};
use windterm_tui::forward::{ForwardKind, ForwardsFile, PortForwardRule};
use windterm_tui::keymap;
use windterm_tui::menu::{menu_item_index, menu_items, MenuCommand, MenuKind};
use windterm_tui::ui;

fn render(app: &mut App, w: u16, h: u16) -> Buffer {
    let backend = TestBackend::new(w, h);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| ui::draw(f, app)).unwrap();
    terminal.backend().buffer().clone()
}

fn lines(buf: &Buffer) -> Vec<String> {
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

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn chr(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
}

fn app_with_rules() -> App {
    let mut cfg = AppConfig::default();
    let mut h1 = HostConfig::new("h1", "alpha", "10.0.0.1");
    h1.username = "root".into();
    let mut h2 = HostConfig::new("h2", "beta", "10.0.0.2");
    h2.username = "root".into();
    cfg.hosts.push(h1);
    cfg.hosts.push(h2);
    let mut app = App::new(cfg, None);
    let rules = ForwardsFile {
        rules: vec![
            PortForwardRule {
                id: "f-1".into(),
                name: "web".into(),
                host_id: "h1".into(),
                kind: ForwardKind::Local,
                bind_addr: "127.0.0.1".into(),
                bind_port: 8080,
                target_host: "10.0.0.5".into(),
                target_port: 80,
                auto_start: false,
            },
            PortForwardRule {
                id: "f-2".into(),
                name: "proxy".into(),
                host_id: "h2".into(),
                kind: ForwardKind::Dynamic,
                bind_addr: "127.0.0.1".into(),
                bind_port: 1080,
                target_host: String::new(),
                target_port: 0,
                auto_start: true,
            },
        ],
    };
    app.set_forwards(rules, None);
    app
}

fn click(col: u16, row: u16) -> MouseEvent {
    MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: col,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

fn center(r: ratatui::layout::Rect) -> (u16, u16) {
    (r.x + r.width / 2, r.y + r.height / 2)
}

fn click_rect(app: &mut App, r: ratatui::layout::Rect) -> Vec<Action> {
    let (c, row) = center(r);
    app.handle_mouse(click(c, row))
}

fn click_button(app: &mut App, b: ModalButton) -> Vec<Action> {
    let r = modal_button_rect(app, b);
    click_rect(app, r)
}

fn click_row(app: &mut App, idx: usize) -> Vec<Action> {
    let r = modal_row_rect(app, idx);
    click_rect(app, r)
}

fn click_menu_cmd(app: &mut App, cmd: MenuCommand) -> Vec<Action> {
    let r = menu_cmd_rect(app, cmd);
    click_rect(app, r)
}

fn menu_cmd_rect(app: &App, cmd: MenuCommand) -> ratatui::layout::Rect {
    let kind = app.menu.as_ref().unwrap().kind;
    let idx = menu_item_index(kind, cmd).unwrap();
    app.layout.menu_items.iter().find(|(_, i)| *i == idx).map(|(r, _)| *r).unwrap()
}

fn open_forward_menu(app: &mut App) {
    let _ = render(app, 120, 30);
    let rect = app
        .layout
        .menu_bar_items
        .iter()
        .find(|(_, k)| *k == MenuKind::Forward)
        .map(|(r, _)| *r)
        .expect("菜单条应包含「转发」");
    let (c, r) = center(rect);
    app.handle_mouse(click(c, r));
    assert_eq!(app.menu.as_ref().map(|m| m.kind), Some(MenuKind::Forward));
    let _ = render(app, 120, 30);
}

fn modal_button_rect(app: &App, b: ModalButton) -> ratatui::layout::Rect {
    app.layout.modal.as_ref().unwrap().buttons.iter().find(|(_, k)| *k == b).map(|(r, _)| *r).unwrap()
}

fn modal_row_rect(app: &App, idx: usize) -> ratatui::layout::Rect {
    app.layout.modal.as_ref().unwrap().rows.iter().find(|(_, i)| *i == idx).map(|(r, _)| *r).unwrap()
}

#[test]
fn forward_menu_exists_with_labeled_items_and_actions() {
    let mut app = app_with_rules();
    let _ = render(&mut app, 120, 30);
    let text = lines(&render(&mut app, 120, 30)).join("\n");
    assert!(text.contains("转发"), "顶部菜单条应有「转发」：\n{text}");
    let items = menu_items(MenuKind::Forward);
    let labels: Vec<&str> = items.iter().map(|i| i.label).collect();
    assert!(labels.contains(&"端口转发管理…"));
    assert!(labels.contains(&"全部启动"));
    assert!(labels.contains(&"全部停止"));

    open_forward_menu(&mut app);
    let actions = click_menu_cmd(&mut app, MenuCommand::StartAllForwards);
    assert!(matches!(actions.as_slice(), [Action::ForwardStartAll]), "{actions:?}");

    open_forward_menu(&mut app);
    let actions = click_menu_cmd(&mut app, MenuCommand::StopAllForwards);
    assert!(matches!(actions.as_slice(), [Action::ForwardStopAll]), "{actions:?}");

    open_forward_menu(&mut app);
    let actions = click_menu_cmd(&mut app, MenuCommand::ManageForwards);
    assert!(actions.is_empty());
    assert!(matches!(app.modal, Some(Modal::PortForward(_))));
}

#[test]
fn forward_modal_lists_rules_statuses_and_keyboard_toggle() {
    let mut app = app_with_rules();
    app.forward_runtime_entry_mut("f-1").status = ForwardStatus::Running;
    app.forward_runtime_entry_mut("f-1").actual_port = Some(8080);
    app.forward_runtime_entry_mut("f-2").status = ForwardStatus::Error("端口已被占用".into());
    app.open_forward_manager();
    let buf = render(&mut app, 120, 30);
    let text = lines(&buf).join("\n");
    assert!(text.contains("web") && text.contains("本地"), "{text}");
    assert!(text.contains("127.0.0.1:8080→10.0.0.5:80"), "{text}");
    assert!(text.contains("alpha"), "应显示主机：{text}");
    assert!(text.contains("运行中 ( :8080 )") || text.contains("运行中 (:8080)"), "{text}");
    assert!(text.contains("proxy") && text.contains("动态 SOCKS5"), "{text}");
    assert!(text.contains("错误：端口已被占用"), "{text}");

    // Enter 触发当前选中规则的切换动作；Space 同样。
    let actions = app.handle_key(key(KeyCode::Enter));
    assert!(matches!(actions.as_slice(), [Action::ForwardToggle { rule_id }] if rule_id == "f-1"));
    assert!(matches!(app.modal, Some(Modal::PortForward(_))));
    let actions = app.handle_key(chr(' '));
    assert!(matches!(actions.as_slice(), [Action::ForwardToggle { rule_id }] if rule_id == "f-1"));
    // j 选中下一条
    app.handle_key(chr('j'));
    let actions = app.handle_key(key(KeyCode::Enter));
    assert!(matches!(actions.as_slice(), [Action::ForwardToggle { rule_id }] if rule_id == "f-2"));
    // d 删除当前规则
    let actions = app.handle_key(chr('d'));
    assert!(matches!(actions.as_slice(), [Action::DeleteForwardRule { rule_id }] if rule_id == "f-2"));
    // Esc 关闭
    app.handle_key(key(KeyCode::Esc));
    assert!(app.modal.is_none());
}

#[test]
fn forward_modal_mouse_buttons_and_rows() {
    let mut app = app_with_rules();
    app.open_forward_manager();
    let _ = render(&mut app, 120, 30);

    // 行点击选中第二行
    let actions = click_row(&mut app, 1);
    assert!(actions.is_empty());
    assert!(matches!(&app.modal, Some(Modal::PortForward(m)) if m.selected == 1));

    // 启停按钮 → ForwardToggle f-2
    let actions = click_button(&mut app, ModalButton::Toggle);
    assert!(matches!(actions.as_slice(), [Action::ForwardToggle { rule_id }] if rule_id == "f-2"));
    let _ = render(&mut app, 120, 30);

    // 编辑按钮打开编辑器
    let actions = click_button(&mut app, ModalButton::Edit);
    assert!(actions.is_empty());
    assert!(matches!(app.modal, Some(Modal::PortForwardEditor(_))));

    // 取消按钮回到列表
    let _ = render(&mut app, 120, 30);
    let _ = click_button(&mut app, ModalButton::Cancel);
    let _ = render(&mut app, 120, 30);
    assert!(matches!(app.modal, Some(Modal::PortForward(_))));

    // 新建按钮打开空白编辑器
    let _ = click_button(&mut app, ModalButton::New);
    match &app.modal {
        Some(Modal::PortForwardEditor(e)) => {
            assert!(e.is_new);
            assert!(e.draft.id.starts_with("f-"));
            assert_eq!(e.draft.host_id, "h1", "默认选中第一台主机");
        }
        other => panic!("应打开新建编辑器：{other:?}"),
    }
}

#[test]
fn forward_editor_fields_validation_type_cycle_and_host_chooser() {
    let mut app = app_with_rules();
    app.open_forward_manager();
    app.handle_key(chr('a'));
    let _ = render(&mut app, 120, 30);
    let text = lines(&render(&mut app, 120, 30)).join("\n");
    assert!(text.contains("新建转发规则"), "{text}");
    for name in FORWARD_FIELDS {
        assert!(text.contains(name), "编辑表单缺少字段 {name}：\n{text}");
    }
    // 新建时默认在名称字段编辑中：输入名称 → Enter 结束
    for c in "ssh-web".chars() {
        app.handle_key(chr(c));
    }
    app.handle_key(key(KeyCode::Enter));

    // 校验失败：端口为空
    let actions = app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    assert!(actions.is_empty(), "校验失败不应保存：{actions:?}");
    match &app.modal {
        Some(Modal::PortForwardEditor(e)) => {
            let err = e.error.as_deref().unwrap_or("");
            assert!(err.contains("绑定端口"), "中文错误：{err}");
        }
        other => panic!("应停留在编辑器：{other:?}"),
    }

    // 补齐合法字段后保存
    {
        let Some(Modal::PortForwardEditor(e)) = app.modal.as_mut() else { panic!() };
        e.error = None;
        e.editing = false;
        e.draft.bind_port = "9090".into();
        e.draft.target_host = "127.0.0.1".into();
        e.draft.target_port = "22".into();
        e.draft.name = "ssh-web".into();
    }
    // 类型循环：Local → Remote → Dynamic → Local
    app.handle_key(key(KeyCode::Down)); // 主机字段 index 1
    let _ = render(&mut app, 120, 30);
    app.handle_key(key(KeyCode::Enter));
    assert!(matches!(app.modal, Some(Modal::ForwardHostChooser(_))), "主机字段 Enter 应打开选择列表");
    let _ = render(&mut app, 120, 30);
    // 选择第二台主机（Down + Enter）
    app.handle_key(key(KeyCode::Down));
    app.handle_key(key(KeyCode::Enter));
    match &app.modal {
        Some(Modal::PortForwardEditor(e)) => assert_eq!(e.draft.host_id, "h2"),
        other => panic!("应返回编辑器：{other:?}"),
    }
    {
        let Some(Modal::PortForwardEditor(e)) = app.modal.as_mut() else { panic!() };
        e.field = 2;
    }
    app.handle_key(key(KeyCode::Enter));
    match &app.modal {
        Some(Modal::PortForwardEditor(e)) => assert_eq!(e.draft.kind, ForwardKind::Remote),
        _ => panic!(),
    }
    // 自动启动开关
    {
        let Some(Modal::PortForwardEditor(e)) = app.modal.as_mut() else { panic!() };
        e.field = 7;
        e.editing = false;
    }
    app.handle_key(key(KeyCode::Enter));
    match &app.modal {
        Some(Modal::PortForwardEditor(e)) => assert!(e.draft.auto_start),
        _ => panic!(),
    }
    // 绑定地址字段编辑
    {
        let Some(Modal::PortForwardEditor(e)) = app.modal.as_mut() else { panic!() };
        e.field = 3;
        e.editing = false;
    }
    app.handle_key(key(KeyCode::Enter));
    for _ in 0..9 {
        app.handle_key(key(KeyCode::Backspace));
    }
    for c in "0.0.0.0".chars() {
        app.handle_key(chr(c));
    }
    app.handle_key(key(KeyCode::Enter));
    // Ctrl+S 保存并产生带校验后的规则动作
    let actions = app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    assert!(
        matches!(actions.as_slice(), [Action::SaveForwardRule { rule, is_new: true }] if rule.bind_port == 9090 && rule.id != "f-1")
    );
    let Some(Action::SaveForwardRule { rule, is_new }) = actions.into_iter().next() else { panic!() };
    assert_eq!(rule.kind, ForwardKind::Remote);
    assert_eq!(rule.host_id, "h2");
    assert_eq!(rule.bind_addr, "0.0.0.0");
    assert!(rule.auto_start);
    assert!(rule.name == "ssh-web" || rule.name.is_empty());
    let _ = is_new;
}

#[test]
fn forward_editor_validation_errors_are_chinese_and_dynamic_skips_target() {
    let app = app_with_rules();
    let mut draft = ForwardDraft {
        id: "f-new".into(),
        name: "dyn".into(),
        host_id: "h1".into(),
        kind: ForwardKind::Dynamic,
        bind_addr: "127.0.0.1".into(),
        bind_port: "1080".into(),
        target_host: String::new(),
        target_port: String::new(),
        auto_start: false,
    };
    let mut editor = windterm_tui::app::PortForwardEditorModal {
        draft: draft.clone(),
        field: 0,
        editing: false,
        is_new: true,
        error: None,
    };
    // Dynamic 无需 target
    let rule = app.validate_forward_editor(&editor).expect("Dynamic 不需要 target");
    assert_eq!(rule.target_host, "");
    assert_eq!(rule.target_port, 0);

    // 端口越界
    draft.kind = ForwardKind::Local;
    draft.bind_port = "70000".into();
    editor.draft = draft.clone();
    assert!(app.validate_forward_editor(&editor).unwrap_err().contains("1-65535"));
    draft.bind_port = "0".into();
    editor.draft = draft.clone();
    assert!(app.validate_forward_editor(&editor).unwrap_err().contains("1-65535"));
    draft.bind_port = "8080".into();
    draft.target_host.clear();
    editor.draft = draft.clone();
    assert!(app.validate_forward_editor(&editor).unwrap_err().contains("目标地址"));
    draft.target_host = "10.0.0.1".into();
    draft.target_port = "0".into();
    editor.draft = draft.clone();
    assert!(app.validate_forward_editor(&editor).unwrap_err().contains("目标端口"));
    draft.target_port = "22".into();
    draft.bind_addr.clear();
    editor.draft = draft.clone();
    assert!(app.validate_forward_editor(&editor).unwrap_err().contains("绑定地址"));
    draft.bind_addr = "127.0.0.1".into();
    draft.host_id = "missing".into();
    editor.draft = draft.clone();
    assert!(app.validate_forward_editor(&editor).unwrap_err().contains("主机不存在"));
    // 重复 id
    draft.host_id = "h1".into();
    draft.id = "f-1".into();
    editor.draft = draft.clone();
    assert!(app.validate_forward_editor(&editor).unwrap_err().contains("重复"));
}

#[test]
fn forward_editor_mouse_click_selects_opens_host_chooser_and_save_button() {
    let mut app = app_with_rules();
    app.open_forward_manager();
    app.handle_key(chr('e')); // 编辑第一行
    let _ = render(&mut app, 120, 30);
    assert!(matches!(app.modal, Some(Modal::PortForwardEditor(_))));
    // 点击主机字段行 → 打开主机选择
    let _ = click_row(&mut app, 1);
    assert!(matches!(app.modal, Some(Modal::ForwardHostChooser(_))));
    let _ = render(&mut app, 120, 30);
    // 点击第二台主机行 → 选中并返回编辑器
    let _ = click_row(&mut app, 1);
    match &app.modal {
        Some(Modal::PortForwardEditor(e)) => assert_eq!(e.draft.host_id, "h2"),
        other => panic!("{other:?}"),
    }
    let _ = render(&mut app, 120, 30);
    // 点击保存按钮 → SaveForwardRule（editing=false 时）
    let actions = click_button(&mut app, ModalButton::Confirm);
    assert!(matches!(actions.as_slice(), [Action::SaveForwardRule { is_new: false, .. }]), "{actions:?}");
}

#[test]
fn forward_editor_saves_to_forwards_toml_and_manager_shows_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("forwards.toml");
    let mut app = app_with_rules();
    app.set_forwards(app.forwards.clone(), Some(path.clone()));
    let rule = PortForwardRule {
        id: "f-3".into(),
        name: "new-rule".into(),
        host_id: "h1".into(),
        kind: ForwardKind::Local,
        bind_addr: "127.0.0.1".into(),
        bind_port: 7000,
        target_host: "127.0.0.1".into(),
        target_port: 22,
        auto_start: true,
    };
    app.apply_forward_rule(rule.clone(), true).unwrap();
    let loaded = ForwardsFile::load(&path).unwrap();
    assert_eq!(loaded.rules.len(), 3);
    assert_eq!(loaded.rules[2], rule);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    }
    app.open_forward_manager();
    let text = lines(&render(&mut app, 120, 30)).join("\n");
    assert!(text.contains("new-rule"), "{text}");
    // 删除规则并写回
    app.remove_forward_rule("f-3").unwrap();
    assert_eq!(ForwardsFile::load(&path).unwrap().rules.len(), 2);
}

#[test]
fn forward_modal_keys_are_in_keymap_keybar_and_help() {
    let mut app = app_with_rules();
    app.open_forward_manager();
    let bar = keymap::build_key_bar(&app, 300).text();
    assert!(bar.contains("Enter/Space 启动/停止"), "提示栏：{bar}");
    assert!(bar.contains("a 新建规则"), "提示栏：{bar}");
    assert!(bar.contains("d 删除规则"), "提示栏：{bar}");
    let help = keymap::help_lines(&app, 100).into_iter().map(|l| l.text).collect::<Vec<_>>().join("\n");
    assert!(help.contains("端口转发管理弹窗"), "帮助缺少转发小节：\n{help}");
    assert!(help.contains("Ctrl+S 保存"), "帮助缺少编辑保存：\n{help}");

    app.handle_key(chr('a'));
    let bar = keymap::build_key_bar(&app, 300).text();
    assert!(bar.contains("编辑/选择/切换"), "{bar}");
    assert!(bar.contains("Ctrl+S 保存"), "{bar}");
}
