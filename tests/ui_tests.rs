//! 界面测试：使用 ratatui 的 `TestBackend` 断言屏幕内容与交互。

mod common;

use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::Terminal;
use tokio::sync::mpsc;
use windterm_tui::app::{Action, App, Focus, Modal};
use windterm_tui::config::{AppConfig, AuthKind, HostConfig};
use windterm_tui::ssh::{self, ConnectRequest, SshEvent};
use windterm_tui::ui;

use common::TestSshd;

/// 渲染一帧并返回缓冲区。
fn render(app: &mut App, w: u16, h: u16) -> Buffer {
    let backend = TestBackend::new(w, h);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| ui::draw(f, app)).unwrap();
    terminal.backend().buffer().clone()
}

/// 把缓冲区转成文本行。
///
/// 宽字符（中文等）在缓冲区里占两列：第一个格子放字符，第二个格子是占位空格。
/// 这里按显示宽度跳过占位格，从而还原出真实的文本。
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

#[test]
fn sidebar_shows_host_name_and_target() {
    let mut app = app_with_hosts();
    let buf = render(&mut app, 100, 24);
    let text = lines(&buf).join("\n");
    assert!(text.contains("alpha"), "侧栏没有显示主机名：\n{text}");
    assert!(text.contains("root@10.0.0.1:22"), "侧栏没有显示 user@host:port：\n{text}");
    assert!(text.contains("beta"), "侧栏没有显示主机名：\n{text}");
    assert!(text.contains("admin@10.0.0.2:2222"), "侧栏没有显示 user@host:port：\n{text}");
}

#[test]
fn status_bar_shows_host_and_shortcut_hint() {
    let mut app = app_with_hosts();
    let buf = render(&mut app, 120, 24);
    let text = lines(&buf).join("\n");
    assert!(text.contains("主机"), "状态栏缺少主机信息：\n{text}");
    assert!(text.contains("Ctrl+O"), "状态栏缺少快捷键提示：\n{text}");
    assert!(text.contains("离线"), "状态栏缺少连接状态：\n{text}");
}

#[test]
fn status_bar_shows_configured_leader() {
    let mut cfg = AppConfig::default();
    cfg.general.leader = "ctrl+space".to_string();
    let mut app = App::new(cfg, None);
    let buf = render(&mut app, 120, 24);
    let text = lines(&buf).join("\n");
    assert!(text.contains("Ctrl+Space"), "状态栏没有显示配置里的 leader：\n{text}");
}

#[test]
fn double_click_on_host_row_triggers_connect() {
    let mut app = app_with_hosts();
    // 先渲染一次，让布局与主机行位置确定下来。
    let _ = render(&mut app, 100, 24);
    let rect = app.layout.host_rows[0].0;
    let (col, row) = (rect.x + 1, rect.y);

    let down = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: col,
        row,
        modifiers: KeyModifiers::NONE,
    };

    // 第一次点击：只选中，不连接。
    let actions = app.handle_mouse(down);
    assert!(actions.is_empty(), "单击不应触发连接：{actions:?}");
    assert_eq!(app.selected_host, 0);

    // 第二次点击（500ms 内）：双击，触发连接。
    let actions = app.handle_mouse(down);
    assert_eq!(actions.len(), 1, "双击应触发一个动作：{actions:?}");
    match &actions[0] {
        Action::Connect { host_id, .. } => assert_eq!(host_id, "h1"),
        other => panic!("期望 Connect，实际：{other:?}"),
    }
}

#[test]
fn click_outside_host_list_does_not_connect() {
    let mut app = app_with_hosts();
    let _ = render(&mut app, 100, 24);
    let down = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 5,
        row: 5,
        modifiers: KeyModifiers::NONE,
    };
    app.handle_mouse(down);
    let actions = app.handle_mouse(down);
    assert!(actions.is_empty(), "终端区域双击不应连接：{actions:?}");
}

#[test]
fn help_modal_renders_shortcut_list() {
    let mut app = app_with_hosts();
    app.modal = Some(Modal::Help);
    let buf = render(&mut app, 120, 40);
    let text = lines(&buf).join("\n");
    assert!(text.contains("Ctrl+O"), "帮助里没有 leader 键说明：\n{text}");
    assert!(text.contains("PgUp"), "帮助里没有回滚说明：\n{text}");
    assert!(text.contains("SFTP"), "帮助里没有 SFTP 说明：\n{text}");
    assert!(text.contains("Cmd+C"), "帮助里没有 macOS 复制说明：\n{text}");
    // 帮助内容不能被裁掉（最后一行也要能看到）。
    assert!(text.contains("上一级"), "帮助的最后一行被裁掉了：\n{text}");
}

#[test]
fn host_editor_modal_renders_fields() {
    let mut app = app_with_hosts();
    let draft = windterm_tui::app::HostDraft::from_host(&app.hosts[0].clone());
    app.modal = Some(Modal::HostEditor(windterm_tui::app::HostEditorModal {
        draft,
        field: 0,
        editing: false,
        is_new: false,
        error: None,
    }));
    let buf = render(&mut app, 120, 40);
    let text = lines(&buf).join("\n");
    assert!(text.contains("名称"), "缺少字段名：\n{text}");
    assert!(text.contains("主机"), "缺少字段名：\n{text}");
    assert!(text.contains("私钥路径"), "缺少字段名：\n{text}");
}

#[tokio::test]
async fn remote_output_is_drawn_on_screen() {
    let sshd = TestSshd::start_pubkey().expect("启动临时 sshd");
    let (tx, mut rx) = mpsc::unbounded_channel::<SshEvent>();

    let mut host = HostConfig::new("h", "test", sshd.host());
    host.port = sshd.port;
    host.username = "root".into();
    host.auth = AuthKind::Key;
    host.private_key_path = Some(sshd.client_key.display().to_string());

    let req = ConnectRequest { host, password: None, key_passphrase: None, cols: 80, rows: 24 };
    let session = ssh::connect(req, None, tx, 1).await.expect("连接失败");

    let cfg = AppConfig::default();
    let mut app = App::new(cfg, None);
    let session_id = session.id;
    app.sessions.push(session);
    app.active = Some(0);

    app.sessions[0].send(b"echo UI_MARKER_OK\n").await.unwrap();

    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut ok = false;
    while std::time::Instant::now() < deadline && !ok {
        while let Ok(SshEvent::Output { data, .. }) = rx.try_recv() {
            app.on_ssh_output(session_id, &data);
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
        let buf = render(&mut app, 100, 24);
        ok = lines(&buf).join("\n").contains("UI_MARKER_OK");
    }
    assert!(ok, "远端输出没有出现在屏幕上");

    // 侧栏区域应当与终端区域分开。
    assert!(app.layout.sidebar.is_some());
    assert!(app.layout.terminal.width < 100);

    app.sessions[0].close().await;
}

#[test]
fn sidebar_can_be_folded() {
    let mut app = app_with_hosts();
    let _ = render(&mut app, 100, 24);
    assert!(app.layout.sidebar.is_some());
    app.handle_key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL));
    app.handle_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE));
    let _ = render(&mut app, 100, 24);
    assert!(app.layout.sidebar.is_none(), "侧栏应当被折叠");
}

#[test]
fn focus_switches_between_terminal_and_sidebar() {
    let mut app = app_with_hosts();
    app.focus = Focus::Sidebar;
    let actions = app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert!(actions.is_empty());
    assert_eq!(app.selected_host, 1);
    let actions = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(matches!(actions[0], Action::Connect { .. }));
}
