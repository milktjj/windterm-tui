//! 界面测试：使用 ratatui 的 `TestBackend` 断言屏幕内容与交互。

mod common;

use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::style::Color;
use ratatui::Terminal;
use tokio::sync::mpsc;
use unicode_width::UnicodeWidthStr;
use windterm_tui::app::{Action, App, Focus, Modal, Mode};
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

const STATUS_BG: Color = Color::Rgb(24, 24, 24);

/// 宽字符占位格（ratatui 会 reset 它），跳过它检查真正承载样式的单元格。
fn is_wide_continuation(buf: &Buffer, x: u16, y: u16) -> bool {
    x > 0 && UnicodeWidthStr::width(buf[(x - 1, y)].symbol()) == 2
}

/// 状态栏整行背景必须是统一的深色底（固定字段的彩色标签底除外），不能出现未绘制的 Reset 缺口。
fn assert_status_row_background(buf: &Buffer) {
    let area = buf.area();
    let y = area.height - 1;
    let badge_bgs = [Color::Cyan, Color::Green, Color::Magenta, Color::Yellow, Color::LightBlue];
    for x in 0..area.width {
        if is_wide_continuation(buf, x, y) {
            continue;
        }
        let bg = buf[(x, y)].bg;
        assert!(
            bg == STATUS_BG || badge_bgs.contains(&bg),
            "状态栏第 {x} 列背景应为统一背景 {STATUS_BG:?} 或固定字段标签色，实际 {bg:?}"
        );
    }
}

/// 状态栏最后一行文本（按显示宽度还原）。
fn status_line(buf: &Buffer) -> String {
    lines(buf).last().cloned().unwrap_or_default()
}

/// 字符串在状态行中从第几列开始（按显示宽度）。
fn display_col(line: &str, needle: &str) -> usize {
    let idx = line.find(needle).unwrap_or_else(|| panic!("状态行找不到 `{needle}`：{line}"));
    UnicodeWidthStr::width(&line[..idx])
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
    assert!(text.contains("?=帮助"), "状态栏缺少单键快捷键提示：\n{text}");
    assert!(text.contains("b=侧栏"), "状态栏缺少侧栏单键提示：\n{text}");
    assert!(text.contains("离线"), "状态栏缺少连接状态：\n{text}");
}

#[test]
fn legacy_leader_config_still_loads_and_shows_single_key_hint() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "[general]\nleader = \"ctrl+space\"\nsidebar_visible = true\n").unwrap();
    let cfg = AppConfig::load(&path).expect("旧配置带 leader 字段仍应能加载");
    let mut app = App::new(cfg, None);
    let buf = render(&mut app, 120, 24);
    let text = lines(&buf).join("\n");
    assert!(text.contains("?=帮助"), "状态栏应显示新的单键提示：\n{text}");
    assert!(!text.contains("leader"), "界面上不应再出现 leader 提示：\n{text}");
    assert!(app.status.is_none(), "旧配置里的 leader 字段不应产生错误提示");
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
    assert!(text.contains("q 退出"), "帮助里没有退出单键说明：\n{text}");
    assert!(text.contains("b 开关侧栏"), "帮助里没有侧栏单键说明：\n{text}");
    assert!(text.contains("s 开关 SFTP"), "帮助里没有 SFTP 单键说明：\n{text}");
    assert!(text.contains("p 设置登录密码"), "帮助里没有登录密码单键说明：\n{text}");
    assert!(text.contains("P 设置私钥口令"), "帮助里没有私钥口令单键说明：\n{text}");
    assert!(!text.contains("leader"), "帮助里不应再出现 leader 说明：\n{text}");
    assert!(text.contains("PgUp"), "帮助里没有回滚说明：\n{text}");
    assert!(text.contains("SFTP"), "帮助里没有 SFTP 说明：\n{text}");
    assert!(text.contains("Cmd+C"), "帮助里没有 macOS 复制说明：\n{text}");
    // 帮助内容不能被裁掉（最后一行也要能看到）。
    assert!(text.contains("确认框"), "帮助的最后一行被裁掉了：\n{text}");
    assert!(text.contains("上一级"), "帮助内容被裁掉了：\n{text}");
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
        credential_name: None,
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
    app.handle_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
    let _ = render(&mut app, 100, 24);
    assert!(app.layout.sidebar.is_none(), "侧栏应当被折叠");
    app.handle_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
    let _ = render(&mut app, 100, 24);
    assert!(app.layout.sidebar.is_some(), "再按 b 应重新显示侧栏");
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

#[test]
fn status_bar_shows_mode_and_focus() {
    let mut app = app_with_hosts();
    let buf = render(&mut app, 120, 24);
    let status_line = lines(&buf).last().cloned().unwrap_or_default();
    assert!(status_line.contains("模式"), "状态栏缺少模式：{status_line}");
    assert!(status_line.contains("命令"), "默认应显示命令模式：{status_line}");
    assert!(status_line.contains("焦点"), "状态栏缺少焦点：{status_line}");
    assert!(status_line.contains("终端"), "状态栏缺少焦点面板：{status_line}");

    app.focus = Focus::Sidebar;
    app.mode = Mode::Terminal;
    let buf = render(&mut app, 120, 24);
    let all = lines(&buf).join("\n");
    let status_line = lines(&buf).last().cloned().unwrap_or_default();
    assert!(status_line.contains("侧栏"), "状态栏焦点应更新为侧栏：{status_line}");
    assert!(status_line.contains("终端"), "状态栏模式应显示终端：{status_line}");
    assert!(all.contains("▶ 主机"), "当前焦点面板标题应有 ▶ 标记：\n{all}");
}

#[test]
fn help_modal_documents_vim_modes_and_raw_esc() {
    let mut app = app_with_hosts();
    app.modal = Some(Modal::Help);
    let buf = render(&mut app, 120, 40);
    let text = lines(&buf).join("\n");
    assert!(text.contains("命令"), "帮助缺少命令模式说明：\n{text}");
    assert!(text.contains("终端"), "帮助缺少终端模式说明：\n{text}");
    assert!(text.contains("0x1b"), "帮助缺少如何发送原始 ESC 的说明：\n{text}");
    assert!(text.contains("[ / ]"), "帮助缺少会话切换键说明：\n{text}");
    assert!(text.contains("Tab / Shift+Tab"), "帮助缺少焦点循环说明：\n{text}");
    assert!(text.contains("上一级"), "帮助的最后一行被裁掉了：\n{text}");
}

#[test]
fn host_editor_error_is_rendered() {
    let mut app = app_with_hosts();
    let draft = windterm_tui::app::HostDraft::from_host(&app.hosts[0].clone());
    app.modal = Some(Modal::HostEditor(windterm_tui::app::HostEditorModal {
        draft,
        field: 1,
        editing: false,
        is_new: false,
        error: Some("主机地址不能为空".into()),
        credential_name: None,
    }));
    let buf = render(&mut app, 120, 40);
    let text = lines(&buf).join("\n");
    assert!(text.contains("错误"), "主机编辑弹窗应显示错误行：\n{text}");
    assert!(text.contains("主机地址不能为空"), "主机编辑弹窗应显示具体错误：\n{text}");
}

#[tokio::test]
async fn vim_modes_with_live_session_send_expected_bytes() {
    let sshd = TestSshd::start_pubkey().expect("启动临时 sshd");
    let (tx, _rx) = mpsc::unbounded_channel::<SshEvent>();

    let mut host = HostConfig::new("h", "test", sshd.host());
    host.port = sshd.port;
    host.username = "root".into();
    host.auth = AuthKind::Key;
    host.private_key_path = Some(sshd.client_key.display().to_string());

    let req = ConnectRequest { host, password: None, key_passphrase: None, cols: 80, rows: 24 };
    let session = ssh::connect(req, None, tx, 1).await.expect("连接失败");
    let session_id = session.id;

    let mut cfg = AppConfig::default();
    cfg.hosts.push(HostConfig::new("h", "test", "127.0.0.1"));
    let mut app = App::new(cfg, None);
    app.sessions.push(session);
    app.active = Some(0);
    app.focus = Focus::Terminal;
    assert_eq!(app.mode, Mode::Command);

    // 命令模式 Esc：发送原始 0x1b 给远端。
    let actions = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    match actions.as_slice() {
        [Action::SendInput { session, bytes }] => {
            assert_eq!(*session, session_id);
            assert_eq!(bytes.as_slice(), &[0x1b]);
        }
        other => panic!("命令模式 Esc 应发送 0x1b：{other:?}"),
    }

    // i 进入终端模式；普通键编码发送。
    let actions = app.handle_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE));
    assert!(actions.is_empty());
    assert_eq!(app.mode, Mode::Terminal);
    let actions = app.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
    assert!(matches!(
        actions.as_slice(),
        [Action::SendInput { session, bytes }] if *session == session_id && bytes == b"x"
    ));

    // 终端模式 Tab 不切换焦点，而是作为真实 Tab 发给远端。
    app.focus = Focus::Sidebar;
    app.sidebar_visible = true;
    let actions = app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    assert!(matches!(
        actions.as_slice(),
        [Action::SendInput { session, bytes }] if *session == session_id && bytes == b"\t"
    ));
    assert_eq!(app.focus, Focus::Sidebar, "终端模式 Tab 不应移动焦点");

    // 终端模式 [ 作为字符发给远端，而不是切换会话。
    let actions = app.handle_key(KeyEvent::new(KeyCode::Char('['), KeyModifiers::NONE));
    assert!(matches!(
        actions.as_slice(),
        [Action::SendInput { session, bytes }] if *session == session_id && bytes == b"["
    ));

    // 终端模式 Esc：只退回命令模式，不发给远端。
    let actions = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(actions.is_empty(), "终端模式 Esc 不应发送：{actions:?}");
    assert_eq!(app.mode, Mode::Command);

    // 终端模式 Ctrl+O 不再被拦截为 leader，而是作为 0x0f 发给远端。
    app.mode = Mode::Terminal;
    let actions = app.handle_key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL));
    assert!(
        matches!(
            actions.as_slice(),
            [Action::SendInput { session, bytes }] if *session == session_id && bytes == &[0x0f]
        ),
        "终端模式 Ctrl+O 应发送 0x0f：{actions:?}"
    );
    assert!(app.sidebar_visible, "终端模式 Ctrl+O 不应切换侧栏");
    assert_eq!(app.mode, Mode::Terminal);

    app.mode = Mode::Command;
    app.focus = Focus::Terminal;
    // 命令模式 Ctrl+O 被忽略，不进入任何 pending 状态。
    let actions = app.handle_key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL));
    assert!(actions.is_empty(), "命令模式 Ctrl+O 不应产生动作：{actions:?}");
    assert!(app.sidebar_visible);
    // 命令模式单键 b 开关侧栏。
    let actions = app.handle_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
    assert!(actions.is_empty());
    assert!(!app.sidebar_visible, "命令模式 b 应折叠侧栏");
    app.handle_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
    assert!(app.sidebar_visible, "再按 b 应恢复侧栏");

    // 命令模式、终端焦点下 PgUp/PgDn 直接发给远端（真实按键序列）。
    let actions = app.handle_key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE));
    assert!(
        matches!(
            actions.as_slice(),
            [Action::SendInput { session, bytes }] if *session == session_id && bytes == b"\x1b[5~"
        ),
        "命令模式 PgUp 应发送 ESC[5~：{actions:?}"
    );
    let actions = app.handle_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
    assert!(
        matches!(
            actions.as_slice(),
            [Action::SendInput { session, bytes }] if *session == session_id && bytes == b"\x1b[6~"
        ),
        "命令模式 PgDn 应发送 ESC[6~：{actions:?}"
    );
    assert_eq!(app.sessions[0].term.display_offset(), 0, "命令模式 PgUp/PgDn 不应触发本地回滚");

    // 命令模式、终端焦点下 j/k/g/G 本地回滚。
    app.mode = Mode::Command;
    app.focus = Focus::Terminal;
    let mut data = Vec::new();
    for i in 0..100 {
        data.extend_from_slice(format!("line{i}\r\n").as_bytes());
    }
    app.sessions[0].term.feed(&data);
    assert_eq!(app.sessions[0].term.display_offset(), 0);

    // 终端模式下 PgUp/PgDn 仍默认是本地回滚键（不发给远端），与命令模式终端焦点的行为区分。
    app.mode = Mode::Terminal;
    let actions = app.handle_key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE));
    assert!(actions.is_empty(), "终端模式 PgUp 应本地消费：{actions:?}");
    assert!(app.sessions[0].term.display_offset() > 0, "终端模式 PgUp 应向上回滚");
    app.sessions[0].term.scroll_to_bottom();
    app.mode = Mode::Command;
    app.handle_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE));
    assert!(app.sessions[0].term.display_offset() > 0, "命令模式 k 应向上回滚");
    let after_k = app.sessions[0].term.display_offset();
    app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
    assert_eq!(app.sessions[0].term.display_offset(), after_k - 1, "命令模式 j 应向下回滚一行");
    app.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE));
    assert!(app.sessions[0].term.display_offset() > 0, "命令模式 g 应到回滚顶部");
    app.handle_key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::NONE));
    assert_eq!(app.sessions[0].term.display_offset(), 0, "命令模式 G 应回到最新输出");

    app.sessions[0].close().await;
}

#[test]
fn status_bar_keeps_fixed_fields_and_hint_with_long_status() {
    let mut app = app_with_hosts();
    app.set_status(
        "这是一条非常非常长的状态消息，用来验证状态文本会按宽度截断而不会挤掉右侧的快捷键提示或覆盖左侧字段",
        windterm_tui::app::StatusKind::Info,
    );
    // 120 列：状态消息太长，右提示退化为紧凑 `?=帮助`，状态文本截断。
    let buf = render(&mut app, 120, 24);
    let status_line = lines(&buf).last().cloned().unwrap_or_default();
    assert!(status_line.contains("主机"), "固定字段主机被覆盖：{status_line}");
    assert!(status_line.contains("状态"), "固定字段状态被覆盖：{status_line}");
    assert!(status_line.contains("目录"), "固定字段目录被覆盖：{status_line}");
    assert!(status_line.contains("焦点"), "固定字段焦点被覆盖：{status_line}");
    assert!(status_line.contains("模式"), "固定字段模式被覆盖：{status_line}");
    assert!(status_line.contains("?=帮助"), "右侧快捷键提示被挤掉：{status_line}");
    assert!(status_line.contains("这是一条"), "状态消息应显示开头：{status_line}");
    assert!(status_line.contains('…'), "超长状态消息应被截断并带省略号：{status_line}");
    assert!(!status_line.contains("覆盖左侧字段"), "状态文本不应完整溢出覆盖提示：{status_line}");

    // 宽度足够放下完整状态与完整提示时：两者都完整显示。
    let buf = render(&mut app, 240, 24);
    let wide = lines(&buf).last().cloned().unwrap_or_default();
    assert!(wide.contains("主机") && wide.contains("模式"), "宽窗口固定字段应保留：{wide}");
    assert!(wide.contains("?=帮助") && wide.contains("q=退出"), "宽窗口应保留完整右提示：{wide}");
    assert!(wide.contains("这是一条") && wide.contains("覆盖左侧字段"), "宽窗口状态应完整显示：{wide}");
}

#[test]
fn status_bar_restores_hint_after_status_expires() {
    let mut app = app_with_hosts();
    app.set_status("已保存", windterm_tui::app::StatusKind::Success);
    let buf = render(&mut app, 120, 24);
    let with_status = lines(&buf).last().cloned().unwrap_or_default();
    assert!(with_status.contains("已保存"), "状态消息应显示：{with_status}");
    assert!(with_status.contains("q=退出"), "有状态时仍应保留右提示：{with_status}");

    let at = app.status.as_ref().unwrap().at;
    assert!(app.expire_status(at + windterm_tui::app::STATUS_TTL));
    assert!(app.status.is_none());
    let buf = render(&mut app, 120, 24);
    let after = lines(&buf).last().cloned().unwrap_or_default();
    assert!(!after.contains("已保存"), "过期后状态消息应消失：{after}");
    assert!(after.contains("?=帮助") && after.contains("q=退出"), "过期后右侧提示应保留：{after}");
}

#[test]
fn sftp_hint_when_unconnected_expires_and_restores_bar() {
    let mut app = app_with_hosts();
    let actions = app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE));
    assert!(matches!(actions.as_slice(), [Action::ToggleSftp]));
    app.set_sftp_needs_connection();
    assert!(!app.sftp_visible);
    assert!(app.sftp.is_none());

    let buf = render(&mut app, 160, 24);
    let line = lines(&buf).last().cloned().unwrap_or_default();
    assert!(line.contains("请先连接到一个主机"), "未连接按 s 应提示先连接主机：{line}");
    assert!(
        line.contains("主机") && line.contains("焦点") && line.contains("模式"),
        "固定字段应保留：{line}"
    );
    assert!(line.contains("q=退出"), "提示存在时右提示仍保留：{line}");

    let at = app.status.as_ref().unwrap().at;
    // 存活期内仍在。
    assert!(!app.expire_status(at + Duration::from_secs(1)));
    let buf = render(&mut app, 160, 24);
    assert!(lines(&buf).last().unwrap().contains("请先连接到一个主机"));

    // 过期后消失，状态栏恢复原样。
    assert!(app.expire_status(at + windterm_tui::app::STATUS_TTL));
    let buf = render(&mut app, 160, 24);
    let after = lines(&buf).last().cloned().unwrap_or_default();
    assert!(!after.contains("请先连接到一个主机"), "过期后提示应消失：{after}");
    assert!(after.contains("?=帮助") && after.contains("q=退出"), "过期后右提示应完整显示：{after}");
}

#[test]
fn narrow_status_bar_omits_hint_without_panicking() {
    let mut app = app_with_hosts();
    app.set_status("正在连接 10.0.0.1 ...", windterm_tui::app::StatusKind::Info);
    let buf = render(&mut app, 80, 24);
    let line = lines(&buf).last().cloned().unwrap_or_default();
    assert!(line.contains("主机"), "窄窗口固定字段仍应显示：{line}");
    assert!(!line.contains("q=退出"), "窄窗口应沿用原逻辑省略右提示：{line}");
}

#[test]
fn status_bar_row_has_unified_background_and_right_aligned_hint() {
    let mut app = app_with_hosts();
    let buf = render(&mut app, 120, 24);
    let line = status_line(&buf);
    assert_eq!(UnicodeWidthStr::width(line.as_str()), 120, "状态栏应恰好填满整行：{line:?}");
    assert!(line.ends_with("q=退出 "), "完整右提示应顶到最右：{line:?}");
    assert_status_row_background(&buf);
    // 右提示区域必须拥有与整条状态栏相同的背景，不能出现未绘制方块。
    let hint = " ?=帮助  b=侧栏  s=SFTP  q=退出 ";
    let hint_w = UnicodeWidthStr::width(hint) as u16;
    let y = buf.area().height - 1;
    for x in (buf.area().width - hint_w)..buf.area().width {
        if is_wide_continuation(&buf, x, y) {
            continue;
        }
        assert_eq!(buf[(x, y)].bg, STATUS_BG, "右提示第 {x} 列应保留状态栏背景");
    }
    // 提示与固定字段之间是连续的填充空格，同样是统一背景。
    let fixed_end = display_col(&line, "模式") + UnicodeWidthStr::width("模式 命令");
    let hint_start = 120 - hint_w as usize;
    assert!(hint_start > fixed_end, "固定字段与右提示应分开：{line:?}");
    for x in fixed_end..hint_start {
        assert_eq!(buf[(x as u16, y)].symbol(), " ", "固定字段与右提示之间应以空格填充（列 {x}）");
        assert_eq!(buf[(x as u16, y)].bg, STATUS_BG, "填充列 {x} 应保持统一背景");
    }
}

#[test]
fn status_bar_without_status_fills_whole_row_with_background() {
    let mut app = app_with_hosts();
    assert!(app.status.is_none());
    let buf = render(&mut app, 120, 24);
    let line = status_line(&buf);
    assert_eq!(UnicodeWidthStr::width(line.as_str()), 120, "无状态消息也应填满整行：{line:?}");
    assert!(line.contains("主机") && line.contains("模式"), "固定字段缺失：{line:?}");
    assert!(line.contains("q=退出") && line.contains("?=帮助"), "无状态消息时右提示应完整：{line:?}");
    assert_eq!(buf[(119, 23)].bg, STATUS_BG, "最右单元格应为统一背景");
    assert_status_row_background(&buf);
}

#[test]
fn status_bar_long_status_stays_on_one_line_without_overlapping_hint() {
    let mut app = app_with_hosts();
    app.set_status(
        "这是一条非常非常长的状态消息，用来验证状态文本会按宽度截断而不会挤掉右侧的快捷键提示或覆盖左侧字段",
        windterm_tui::app::StatusKind::Info,
    );
    let buf = render(&mut app, 120, 24);
    let line = status_line(&buf);
    assert_eq!(UnicodeWidthStr::width(line.as_str()), 120, "长消息也应恰好填满一行：{line:?}");
    assert!(line.contains("主机") && line.contains("模式"), "固定字段应保留：{line:?}");
    assert!(line.contains("这是一条") && line.contains('…'), "状态消息应按宽度截断并带省略号：{line:?}");
    assert!(!line.contains("覆盖左侧字段"), "状态消息不应完整溢出：{line:?}");
    assert!(line.ends_with("?=帮助 "), "右提示应保留并右对齐（紧凑模式）：{line:?}");
    let compact = " ?=帮助 ";
    let compact_w = UnicodeWidthStr::width(compact);
    let hint_start = 120 - compact_w;
    let msg_col = display_col(&line, "这是一条");
    let ellipsis_col = display_col(&line, "…");
    assert!(msg_col > display_col(&line, "模式"), "状态消息不应覆盖固定字段：{line:?}");
    assert!(ellipsis_col < hint_start, "状态消息结束列应早于右提示起始列：{line:?}");
    assert_status_row_background(&buf);
    let y = buf.area().height - 1;
    for x in (hint_start as u16)..120 {
        if is_wide_continuation(&buf, x, y) {
            continue;
        }
        assert_eq!(buf[(x, y)].bg, STATUS_BG, "紧凑右提示第 {x} 列应为统一背景");
    }
}

#[test]
fn narrow_status_bar_omits_hint_but_keeps_whole_row_background() {
    for width in [80u16, 90u16] {
        let mut app = app_with_hosts();
        app.set_status("正在连接 10.0.0.1 ...", windterm_tui::app::StatusKind::Info);
        let buf = render(&mut app, width, 24);
        let line = status_line(&buf);
        assert_eq!(
            UnicodeWidthStr::width(line.as_str()),
            width as usize,
            "{width} 列状态栏应填满整行：{line:?}"
        );
        assert!(line.contains("主机"), "{width} 列固定字段仍应显示：{line:?}");
        assert!(!line.contains("?=帮助") && !line.contains("q=退出"), "{width} 列应省略右提示：{line:?}");
        assert_eq!(buf[(width - 1, 23)].bg, STATUS_BG, "{width} 列最右单元格应为统一背景");
        assert_status_row_background(&buf);
    }
}

#[test]
fn status_bar_handles_cjk_messages_and_tiny_widths_without_panicking() {
    let mut app = app_with_hosts();
    app.set_status(
        "中文宽字符状态消息：目录 /远程/路径/很长的中文名称，用于检查 CJK 显示宽度与截断边界",
        windterm_tui::app::StatusKind::Error,
    );
    let buf = render(&mut app, 100, 24);
    let line = status_line(&buf);
    assert_eq!(UnicodeWidthStr::width(line.as_str()), 100, "CJK 状态栏应恰好 100 列：{line:?}");
    assert!(line.contains('…'), "长 CJK 消息应截断加省略号：{line:?}");
    assert_status_row_background(&buf);

    // 宽度 0 / 极小宽度不得 panic。
    for width in [0u16, 1, 2, 3, 5, 10, 40, 90, 91] {
        let mut app = app_with_hosts();
        app.set_status("中文状态", windterm_tui::app::StatusKind::Info);
        let buf = render(&mut app, width, 24);
        if width >= 10 {
            assert_eq!(
                UnicodeWidthStr::width(status_line(&buf).as_str()),
                width as usize,
                "{width} 列状态栏应恰好填满整行"
            );
        }
    }
}

#[test]
fn help_modal_documents_credentials_management_and_masks() {
    let mut app = app_with_hosts();
    app.modal = Some(Modal::Help);
    let buf = render(&mut app, 120, 40);
    let text = lines(&buf).join("\n");
    assert!(text.contains("C 凭证管理"), "帮助缺少凭证管理单键：\n{text}");
    assert!(text.contains("p 设置登录密码"), "帮助缺少 p 说明：\n{text}");
    assert!(text.contains("P 设置私钥口令"), "帮助缺少 P 说明：\n{text}");
    assert!(text.contains("凭证管理：n 新建"), "帮助缺少凭证管理操作说明：\n{text}");
    assert!(text.contains("确认框"), "帮助最后一行仍应可见：\n{text}");
}

#[test]
fn sidebar_and_editor_use_credential_username_and_name() {
    use windterm_tui::vault::{Credential, Vault};
    let dir = tempfile::tempdir().unwrap();
    let mut vault = Vault::create(&dir.path().join("vault.bin"), "master").unwrap();
    vault.set("cred-1", Credential::with_password("生产机", "deploy", "pw"));
    let mut cfg = AppConfig::default();
    let mut h = HostConfig::new("h1", "alpha", "10.0.0.1");
    h.username = "stale".into();
    h.credential_ref = Some("cred-1".into());
    cfg.hosts.push(h);
    let mut app = App::new(cfg, Some(vault));
    let buf = render(&mut app, 120, 24);
    let text = lines(&buf).join("\n");
    assert!(text.contains("deploy@10.0.0.1:22"), "侧栏应按凭证用户名展示：\n{text}");
    assert!(!text.contains("stale@10.0.0.1"), "不应再显示过期的 host.username：\n{text}");

    // 主机编辑器渲染「凭证」字段并显示已绑定凭证名。
    let host = app.hosts[0].clone();
    app.modal = Some(Modal::HostEditor(windterm_tui::app::HostEditorModal::for_existing(
        &host,
        Some("生产机".into()),
    )));
    let buf = render(&mut app, 120, 32);
    let text = lines(&buf).join("\n");
    assert!(text.contains("凭证"), "主机编辑器缺少凭证字段：\n{text}");
    assert!(text.contains("生产机"), "主机编辑器应显示绑定凭证名：\n{text}");

    // 未绑定显示（无）。
    let mut unbound = host;
    unbound.credential_ref = None;
    app.modal = Some(Modal::HostEditor(windterm_tui::app::HostEditorModal::for_existing(&unbound, None)));
    let buf = render(&mut app, 120, 32);
    let text = lines(&buf).join("\n");
    assert!(text.contains("（无）"), "未绑定应显示（无）：\n{text}");
}
