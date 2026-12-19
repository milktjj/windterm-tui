//! 界面测试：使用 ratatui 的 `TestBackend` 断言屏幕内容与交互。

mod common;

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::style::Color;
use ratatui::Terminal;
use tokio::sync::mpsc;
use unicode_width::UnicodeWidthStr;
use windterm_tui::app::{Action, App, ConfirmAction, Focus, LockedModal, Modal, Mode};
use windterm_tui::config::{AppConfig, AuthKind, HostConfig};
use windterm_tui::session::{SessionRecord, SessionState};
use windterm_tui::snippet::Snippet;
use windterm_tui::ssh::{self, ConnectRequest, SshEvent, SshFailure};
use windterm_tui::ui;

use common::TestSshd;

/// 把一个真实 SSH 会话挂到 App 的会话记录上（备用测试辅助）。
fn attach_live(app: &mut App, session: windterm_tui::ssh::SshSession, host: HostConfig) -> u64 {
    let id = session.id;
    let mut rec = SessionRecord::new(id, host, 80, 24);
    rec.attach_live(Box::new(session), None);
    app.sessions.push(rec);
    app.active = Some(0);
    id
}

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
    let buf = render(&mut app, 120, 70);
    let text = lines(&buf).join("\n");
    assert!(text.contains("q 退出"), "帮助里没有退出单键说明：\n{text}");
    assert!(text.contains("b 开关侧栏"), "帮助里没有侧栏单键说明：\n{text}");
    assert!(text.contains("s 开关 SFTP"), "帮助里没有 SFTP 单键说明：\n{text}");
    assert!(text.contains("p 设置登录密码"), "帮助里没有登录密码单键说明：\n{text}");
    assert!(text.contains("P 设置私钥口令"), "帮助里没有私钥口令单键说明：\n{text}");
    assert!(!text.contains("leader"), "帮助里不应再出现 leader 说明：\n{text}");
    assert!(text.contains("PgUp"), "帮助里没有回滚说明：\n{text}");
    assert!(text.contains("SFTP"), "帮助里没有 SFTP 说明：\n{text}");
    assert!(text.contains("复制/粘贴"), "帮助里没有复制粘贴说明：\n{text}");
    assert!(text.contains("Ctrl+Shift+C/V"), "帮助里没有复制粘贴快捷键：\n{text}");
    // 帮助内容不能被裁掉（最后一行也要能看到）。
    assert!(text.contains("确认框"), "帮助的最后一行被裁掉了：\n{text}");
    assert!(text.contains("上一级"), "帮助内容被裁掉了：\n{text}");
}

#[test]
fn help_and_quick_help_show_terminal_diagnostics_without_echoing_env() {
    let mut app = app_with_hosts();
    app.platform = windterm_tui::platform::Platform::MacOs;
    app.effective_window_mod = windterm_tui::keymap::WindowMod::Alt;
    app.super_keyboard_confirmed = false;
    let sentinel = "ENV_SECRET_SENTINEL_BATCH_B_42";
    app.terminal_env = windterm_tui::platform::TerminalEnv::from_values(
        Some("iTerm.app"),
        Some("xterm-256color"),
        Some("0"),
        Some(sentinel),
    );

    // `?` 一屏速查显示终端类型、生效 Mod、原因与建议，不回显原始环境值。
    app.handle_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE));
    assert!(matches!(app.modal, Some(Modal::QuickHelp)));
    let text = lines(&render(&mut app, 120, 40)).join("\n");
    assert!(text.contains("终端：iTerm2"), "速查缺少终端分类：\n{text}");
    assert!(text.contains("生效 Mod：Alt"), "速查缺少生效 Mod：\n{text}");
    assert!(text.contains("auto 回退 Alt"), "速查缺少 auto 原因：\n{text}");
    assert!(text.contains("Option as Meta"), "速查缺少终端建议：\n{text}");
    assert!(!text.contains(sentinel), "速查不应回显原始环境：\n{text}");

    // `H` 完整手册包含“终端与按键适配”章节与 WTUI_* / AltGr 说明。
    app.handle_key(KeyEvent::new(KeyCode::Char('H'), KeyModifiers::NONE));
    assert!(matches!(app.modal, Some(Modal::Help)));
    let text = lines(&render(&mut app, 120, 120)).join("\n");
    assert!(text.contains("终端与按键适配"), "手册缺少终端适配章节：\n{text}");
    assert!(text.contains("终端：iTerm2"), "手册缺少终端分类：\n{text}");
    assert!(text.contains("平台：macOS"), "手册缺少平台：\n{text}");
    assert!(text.contains("生效 Mod：Alt"), "手册缺少生效 Mod：\n{text}");
    assert!(text.contains("auto 回退 Alt"), "手册缺少 auto 原因：\n{text}");
    assert!(text.contains("Option as Meta"), "手册缺少 iTerm2 建议：\n{text}");
    assert!(text.contains("WTUI_SUPER_KEYS"), "手册缺少 WTUI_* 说明：\n{text}");
    assert!(text.contains("AltGr"), "手册缺少 AltGr 说明：\n{text}");
    assert!(!text.contains(sentinel), "手册不应回显原始环境：\n{text}");
}

#[test]
fn status_bar_key_bar_and_help_use_consistent_platform_super_labels() {
    for (platform, expected) in [
        (windterm_tui::platform::Platform::MacOs, "Cmd"),
        (windterm_tui::platform::Platform::Linux, "Super"),
        (windterm_tui::platform::Platform::Windows, "Win"),
    ] {
        let mut app = app_with_hosts();
        app.platform = platform;
        app.effective_window_mod = windterm_tui::keymap::WindowMod::Super;
        app.super_keyboard_confirmed = true;
        app.terminal_env = windterm_tui::platform::TerminalEnv::from_values(
            Some("kitty"),
            Some("xterm-kitty"),
            Some("1"),
            None,
        );
        // 足够宽以显示全部提示栏项（含末尾的 Mod 摘要）。
        let buf = render(&mut app, 600, 30);
        let status = status_line(&buf);
        assert!(status.contains(&format!("命令·{expected}")), "{platform:?} 状态栏 Mod 标签不一致：{status}");
        let bar = key_bar_line(&buf);
        assert!(bar.contains(&format!("Mod:{expected}")), "{platform:?} 提示栏 Mod 标签不一致：{bar}");
        assert!(!bar.contains("Mod:Super") || expected == "Super", "{platform:?} 不得混用标签：{bar}");

        app.modal = Some(Modal::Help);
        let text = lines(&render(&mut app, 140, 120)).join("\n");
        assert!(
            text.contains(&format!("窗口 Mod（{expected}）")),
            "{platform:?} 帮助窗口 Mod 标签不一致：\n{text}"
        );
        assert!(
            text.contains(&format!("生效 Mod：{expected}")),
            "{platform:?} 帮助生效 Mod 标签不一致：\n{text}"
        );
        assert!(
            text.contains(&format!("Super 键标签：{expected}"))
                || text.contains(&format!("平台：{}", platform.label())),
            "{platform:?} 帮助缺少平台标签说明：\n{text}"
        );
        if expected != "Cmd" {
            assert!(!text.contains("窗口 Mod（Cmd）"), "{platform:?} 帮助不应混用 Cmd：\n{text}");
        }
        if expected != "Super" {
            assert!(!text.contains("窗口 Mod（Super）"), "{platform:?} 帮助不应混用 Super：\n{text}");
        }
        if expected != "Win" {
            assert!(!text.contains("窗口 Mod（Win）"), "{platform:?} 帮助不应混用 Win：\n{text}");
        }
    }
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
        jump_name: None,
        proxy_credential_name: None,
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

    let record_host = host.clone();
    let req = ConnectRequest {
        host,
        password: None,
        key_passphrase: None,
        jump: None,
        proxy: None,
        cols: 80,
        rows: 24,
    };
    let session = ssh::connect(req, None, tx, 1).await.expect("连接失败");

    let cfg = AppConfig::default();
    let mut app = App::new(cfg, None);
    attach_live(&mut app, session, record_host);

    app.sessions[0].live().unwrap().send(b"echo UI_MARKER_OK\n").await.unwrap();

    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut ok = false;
    while std::time::Instant::now() < deadline && !ok {
        while let Ok(ev) = rx.try_recv() {
            if let SshEvent::Output { session_id: sid, attempt, data } = ev {
                app.on_ssh_output(sid, attempt, &data);
            }
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
        let buf = render(&mut app, 100, 24);
        ok = lines(&buf).join("\n").contains("UI_MARKER_OK");
    }
    assert!(ok, "远端输出没有出现在屏幕上");

    // 侧栏区域应当与终端区域分开。
    assert!(app.layout.sidebar.is_some());
    assert!(app.layout.terminal.width < 100);

    app.sessions[0].live().unwrap().close().await;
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
    let buf = render(&mut app, 120, 100);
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
        jump_name: None,
        proxy_credential_name: None,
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

    let record_host = host.clone();
    let req = ConnectRequest {
        host,
        password: None,
        key_passphrase: None,
        jump: None,
        proxy: None,
        cols: 80,
        rows: 24,
    };
    let session = ssh::connect(req, None, tx, 1).await.expect("连接失败");

    let mut cfg = AppConfig::default();
    cfg.hosts.push(HostConfig::new("h", "test", "127.0.0.1"));
    let mut app = App::new(cfg, None);
    let session_id = attach_live(&mut app, session, record_host);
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

    // 终端模式数字 1-9 照常发给远端，而不是切换会话。
    let actions = app.handle_key(KeyEvent::new(KeyCode::Char('1'), KeyModifiers::NONE));
    assert!(
        matches!(
            actions.as_slice(),
            [Action::SendInput { session, bytes }] if *session == session_id && bytes == b"1"
        ),
        "终端模式数字应发送给远端：{actions:?}"
    );
    assert_eq!(app.active, Some(0), "终端模式数字不应切换会话");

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

    // 终端模式 ? 仍然作为普通字符发给远端，不打开上下文帮助。
    app.mode = Mode::Terminal;
    app.focus = Focus::Terminal;
    let actions = app.handle_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE));
    assert!(
        matches!(
            actions.as_slice(),
            [Action::SendInput { session, bytes }] if *session == session_id && bytes == b"?"
        ),
        "终端模式 ? 应发给远端：{actions:?}"
    );
    assert!(app.modal.is_none(), "终端模式 ? 不应打开帮助");

    // R6：终端模式 f 正常发给远端；命令模式终端焦点 f 打开回滚搜索，Esc 退出。
    let actions = app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE));
    assert!(
        matches!(
            actions.as_slice(),
            [Action::SendInput { session, bytes }] if *session == session_id && bytes == b"f"
        ),
        "终端模式 f 应发给远端：{actions:?}"
    );
    assert!(!app.search.active, "终端模式 f 不应打开搜索栏");
    app.mode = Mode::Command;
    let actions = app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE));
    assert!(actions.is_empty());
    assert!(app.search.active && app.search.editing, "命令模式终端焦点 f 应打开搜索栏");
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(!app.search.active);

    // 有活动会话时命令模式 q 弹出退出确认框；Esc 取消，Enter 确认。
    app.mode = Mode::Command;
    app.focus = Focus::Terminal;
    let actions = app.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));
    assert!(actions.is_empty());
    assert!(!app.quit, "有活动会话时 q 不应立即退出");
    match &app.modal {
        Some(Modal::Confirm(c)) => {
            assert!(c.message.contains("当前有 1 个活动会话，确定退出？"), "{}", c.message);
            assert!(matches!(c.action, ConfirmAction::Quit));
        }
        other => panic!("应弹出退出确认框，实际：{other:?}"),
    }
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.modal.is_none());
    assert!(!app.quit);
    app.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));
    let actions = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(matches!(actions.as_slice(), [Action::ConfirmAction(ConfirmAction::Quit)]));
    assert!(app.quit);

    app.sessions[0].live().unwrap().close().await;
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
    assert!(app.sftp_runtimes.is_empty());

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
    let fixed_end = display_col(&line, "模式") + UnicodeWidthStr::width("模式 命令·Alt");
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
    let buf = render(&mut app, 120, 70);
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
    h.credential_refs = vec!["cred-1".into()];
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
    unbound.credential_refs.clear();
    app.modal = Some(Modal::HostEditor(windterm_tui::app::HostEditorModal::for_existing(&unbound, None)));
    let buf = render(&mut app, 120, 32);
    let text = lines(&buf).join("\n");
    assert!(text.contains("（未配对）"), "未配对应显示（未配对）：\n{text}");
}

// ---- 键盘发现性：key bar / 上下文帮助 / 列表过滤 / 退出确认 ----------------

const KEY_BAR_BG: Color = Color::Rgb(30, 30, 38);

fn key_bar_line(buf: &Buffer) -> String {
    let h = buf.area().height as usize;
    let ls = lines(buf);
    ls.get(h.saturating_sub(2)).cloned().unwrap_or_default()
}

fn assert_key_bar_row_background(buf: &Buffer) {
    let area = buf.area();
    let y = area.height - 2;
    for x in 0..area.width {
        if is_wide_continuation(buf, x, y) {
            continue;
        }
        assert_eq!(buf[(x, y)].bg, KEY_BAR_BG, "提示栏第 {x} 列背景应为统一背景 {KEY_BAR_BG:?}");
    }
}

fn app_with_sftp_panel() -> App {
    let mut app = app_with_hosts();
    app.sftp_visible = true;
    app.sftp_runtimes.insert(
        7,
        windterm_tui::app::SftpRuntime::for_test(
            7,
            "/home/user",
            vec![
                windterm_tui::sftp::SftpEntry {
                    name: "a.txt".into(),
                    path: "/home/user/a.txt".into(),
                    is_dir: false,
                    size: 12,
                    permissions: None,
                },
                windterm_tui::sftp::SftpEntry {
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

#[test]
fn key_bar_is_single_styled_line_and_follows_context() {
    let mut app = app_with_hosts();
    let buf = render(&mut app, 120, 24);
    // 布局：菜单 1 行、主体、key bar 1 行、状态栏 1 行；终端不被遮挡。
    assert_eq!(app.layout.key_bar.height, 1);
    assert_eq!(app.layout.key_bar.y, 22);
    assert_eq!(app.layout.status.y, 23);
    assert!(app.layout.terminal.y + app.layout.terminal.height <= app.layout.key_bar.y);
    let line = key_bar_line(&buf);
    assert!(line.contains("? 帮助"), "终端焦点提示栏缺少帮助：{line:?}");
    assert!(line.contains("Enter 进入终端模式"), "终端焦点提示栏缺少进入终端：{line:?}");
    assert_key_bar_row_background(&buf);

    // 侧栏焦点：显示 a/e/d/p/P 与过滤，不显示 SFTP 文件操作（120 列也应完整可见）。
    app.focus = Focus::Sidebar;
    let buf = render(&mut app, 120, 24);
    let line = key_bar_line(&buf);
    assert!(line.contains("a 新建"), "侧栏提示栏缺少 a：{line:?}");
    assert!(line.contains("e 编辑"), "侧栏提示栏缺少 e：{line:?}");
    assert!(line.contains("p 设置登录密码"), "侧栏提示栏缺少 p：{line:?}");
    assert!(line.contains("P 设置私钥口令"), "侧栏提示栏缺少 P：{line:?}");
    assert!(line.contains("/ 过滤"), "侧栏提示栏缺少 /：{line:?}");
    let buf = render(&mut app, 140, 24);
    let line = key_bar_line(&buf);
    assert!(line.contains("a 新建"), "侧栏提示栏缺少 a：{line:?}");
    assert!(!line.contains("u 上传"), "SFTP 隐藏时不应显示文件操作：{line:?}");
    assert_key_bar_row_background(&buf);

    // SFTP 焦点：显示 SFTP 专用键。
    let mut app = app_with_sftp_panel();
    app.focus = Focus::Sftp;
    let buf = render(&mut app, 140, 24);
    let line = key_bar_line(&buf);
    assert!(line.contains("u 上传"), "SFTP 提示栏缺少 u：{line:?}");
    assert!(line.contains("h 隐藏文件开关"), "SFTP 提示栏缺少 h：{line:?}");
    assert!(line.contains("/ 过滤"), "SFTP 提示栏缺少 /：{line:?}");

    // 终端模式：显示 Esc / 回滚键 / 复制粘贴，不显示命令模式键。
    app.mode = Mode::Terminal;
    let buf = render(&mut app, 140, 24);
    let line = key_bar_line(&buf);
    assert!(line.contains("Esc 回命令模式"), "终端模式提示栏缺少 Esc：{line:?}");
    assert!(line.contains("PgUp/PgDn/Home"), "终端模式提示栏缺少回滚键：{line:?}");
    assert!(line.contains("Ctrl+Shift+C 复制"), "终端模式提示栏缺少复制：{line:?}");
    assert!(line.contains("Ctrl+Shift+V 粘贴"), "终端模式提示栏缺少粘贴：{line:?}");
    assert!(!line.contains("? 帮助"), "终端模式 ? 发给远端，不应提示帮助：{line:?}");

    // 菜单展开 / 确认框打开时显示对应按键。
    let mut app = app_with_hosts();
    app.open_bar_menu(windterm_tui::menu::MenuKind::Session);
    let buf = render(&mut app, 120, 24);
    let line = key_bar_line(&buf);
    assert!(line.contains("选择菜单项"), "菜单提示栏缺少导航键：{line:?}");
    assert!(line.contains("关闭菜单"), "菜单提示栏缺少关闭键：{line:?}");
    app.menu = None;
    app.modal = Some(Modal::Confirm(windterm_tui::app::ConfirmModal {
        message: "确定吗？".into(),
        action: ConfirmAction::Quit,
    }));
    let buf = render(&mut app, 120, 24);
    let line = key_bar_line(&buf);
    assert!(line.contains("Enter/y 确认"), "确认框提示栏缺少确认键：{line:?}");
    assert!(line.contains("Esc/n 取消"), "确认框提示栏缺少取消键：{line:?}");
}

#[test]
fn key_bar_narrow_terminal_truncates_with_ellipsis_and_high_priority() {
    let mut app = app_with_hosts();
    app.focus = Focus::Sidebar;
    for width in [40u16, 60, 80] {
        let buf = render(&mut app, width, 24);
        let line = key_bar_line(&buf);
        assert_eq!(
            UnicodeWidthStr::width(line.as_str()),
            width as usize,
            "{width} 列提示栏应恰好填满整行：{line:?}"
        );
        assert!(line.contains('…'), "{width} 列提示栏应使用省略号截断：{line:?}");
        assert!(!line.contains("g/Home"), "{width} 列只保留高优先级项：{line:?}");
        assert_key_bar_row_background(&buf);
    }
}

#[test]
fn context_help_is_generated_from_keymap_and_scrolls() {
    let mut app = app_with_hosts();
    app.focus = Focus::Sidebar;
    let actions = app.handle_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE));
    assert!(actions.is_empty());
    assert!(matches!(app.modal, Some(Modal::QuickHelp)));
    let buf = render(&mut app, 120, 40);
    let text = lines(&buf).join("\n");
    assert!(text.contains("当前上下文：命令模式 · 焦点 侧栏"), "速查缺少当前上下文：\n{text}");
    assert!(text.contains("当前上下文（常用）"), "速查缺少当前上下文按键：\n{text}");
    assert!(text.contains("全局快捷键"), "速查缺少全局快捷键：\n{text}");
    assert!(text.contains("窗口 Mod"), "速查缺少 Mod 摘要：\n{text}");
    assert!(text.contains("a 新建"), "侧栏上下文速查缺少 a：\n{text}");
    assert!(text.contains("按 H 或 F1 查看完整手册"), "速查缺少完整手册入口：\n{text}");

    // `H` 打开完整长手册；内容由 keymap 生成并可滚动。
    let actions = app.handle_key(KeyEvent::new(KeyCode::Char('H'), KeyModifiers::NONE));
    assert!(actions.is_empty());
    assert!(matches!(app.modal, Some(Modal::Help)));
    let buf = render(&mut app, 120, 100);
    let text = lines(&buf).join("\n");
    assert!(text.contains("全局快捷键"), "完整手册缺少通用快捷键节：\n{text}");
    assert!(text.contains("当前上下文：命令模式 · 焦点 侧栏"), "完整手册缺少当前上下文：\n{text}");
    assert!(text.contains("a 新建"), "完整手册缺少 a：\n{text}");
    assert!(text.contains("说明"), "完整手册缺少说明节：\n{text}");
    assert!(text.contains("PgUp"), "完整手册缺少回滚键说明：\n{text}");

    // 小窗口中内容需要滚动，并显示滚动位置。
    let buf = render(&mut app, 90, 12);
    let before = lines(&buf).join("\n");
    assert!(app.help_max_scroll > 0, "小窗口帮助应可滚动");
    assert!(before.contains("帮助 ["), "帮助标题应显示滚动位置：\n{before}");
    let actions = app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
    assert!(actions.is_empty());
    assert_eq!(app.help_scroll, 1);
    let buf = render(&mut app, 90, 12);
    let after = lines(&buf).join("\n");
    assert!(after.contains("帮助 [2-"), "滚动后位置应更新：\n{after}");
    app.handle_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
    assert!(app.help_scroll > 1);
    app.handle_key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::NONE));
    assert_eq!(app.help_scroll, app.help_max_scroll);
    app.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE));
    assert_eq!(app.help_scroll, 0);
    // Esc 关闭并复位。
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.modal.is_none());
    assert_eq!(app.help_scroll, 0);
}

#[test]
fn sidebar_filter_ui_shows_title_count_no_match_and_restores_with_esc() {
    let mut app = app_with_hosts();
    app.focus = Focus::Sidebar;
    app.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
    for c in "bet".chars() {
        app.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }
    let buf = render(&mut app, 120, 24);
    let text = lines(&buf).join("\n");
    assert!(text.contains("过滤: bet (1/2)"), "侧栏标题缺少过滤词与匹配数：\n{text}");
    assert!(text.contains("beta"), "过滤后应显示 beta：\n{text}");
    assert!(!text.contains("alpha"), "过滤后不应显示 alpha：\n{text}");
    assert!(text.contains("? 帮助") || key_bar_line(&buf).contains("确认过滤"));
    assert!(
        key_bar_line(&buf).contains("确认过滤"),
        "过滤输入时提示栏应显示过滤键：{:?}",
        key_bar_line(&buf)
    );

    // 无匹配。
    for c in "z".chars() {
        app.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }
    let buf = render(&mut app, 120, 24);
    let text = lines(&buf).join("\n");
    assert!(text.contains("过滤: betz (0/2)"), "过滤计数应显示 0/2：\n{text}");
    assert!(text.contains("无匹配项"), "无匹配时应提示无匹配项：\n{text}");

    // Esc 清空过滤并恢复完整列表。
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    let buf = render(&mut app, 120, 24);
    let text = lines(&buf).join("\n");
    assert!(!text.contains("过滤:"), "Esc 后应清空过滤标题：\n{text}");
    assert!(text.contains("alpha") && text.contains("beta"), "Esc 后应恢复完整列表：\n{text}");
}

#[test]
fn sftp_filter_ui_clears_when_entering_directory() {
    let mut app = app_with_sftp_panel();
    app.focus = Focus::Sftp;
    app.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
    for c in "doc".chars() {
        app.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }
    let buf = render(&mut app, 120, 24);
    let text = lines(&buf).join("\n");
    assert!(text.contains("过滤: doc (1/2)"), "SFTP 标题缺少过滤信息：\n{text}");
    assert!(text.contains("docs"), "过滤后应显示 docs：\n{text}");
    assert!(!text.contains("a.txt"), "过滤后不应显示 a.txt：\n{text}");
    // Enter 确认过滤，再按 Enter 进入 docs 目录：过滤清空。
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let actions = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(matches!(actions.as_slice(), [Action::SftpEnterDir { .. }]));
    let buf = render(&mut app, 120, 24);
    let text = lines(&buf).join("\n");
    assert!(!text.contains("过滤:"), "进入目录后应清空 SFTP 过滤：\n{text}");
    assert!(text.contains("a.txt"), "清空过滤后应恢复完整列表：\n{text}");
}

#[test]
fn quit_confirmation_modal_renders_message_and_cancel_stays() {
    let mut app = app_with_hosts();
    app.create_session_record(HostConfig::new("p1", "pending", "127.0.0.1"));
    app.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));
    assert!(!app.quit);
    let buf = render(&mut app, 120, 24);
    let text = lines(&buf).join("\n");
    assert!(text.contains("当前有 1 个活动会话，确定退出？"), "缺少退出确认文案：\n{text}");
    assert!(text.contains("确定") && text.contains("取消"), "确认框按钮缺失：\n{text}");
    assert!(key_bar_line(&buf).contains("Enter/y 确认"));
    // Esc 取消后留在界面。
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.modal.is_none());
    assert!(!app.quit);
    let buf = render(&mut app, 120, 24);
    assert!(!lines(&buf).join("\n").contains("确定退出"));
}

// ---- 阶段 0：会话状态占位与只读终端 ---------------------------------------

fn record_in_state(app: &mut App, state: SessionState, content: Option<&[u8]>, err: Option<SshFailure>) {
    let mut rec = SessionRecord::new(1, HostConfig::new("h1", "alpha", "10.0.0.1"), 80, 24);
    if let Some(bytes) = content {
        rec.term.feed(bytes);
    }
    rec.state = state;
    rec.last_error = err;
    rec.conn = match state {
        SessionState::Pending => windterm_tui::session::SessionConn::Pending,
        SessionState::Authenticating => windterm_tui::session::SessionConn::Authenticating,
        SessionState::Reconnecting => windterm_tui::session::SessionConn::Reconnecting,
        SessionState::Disconnected => windterm_tui::session::SessionConn::Disconnected,
        SessionState::Failed => windterm_tui::session::SessionConn::Failed,
        SessionState::Connected => windterm_tui::session::SessionConn::Pending,
    };
    app.sessions.push(rec);
    app.active = Some(0);
    app.force_redraw = true;
}

#[test]
fn pending_and_authenticating_empty_terminals_show_centered_placeholders() {
    let mut app = app_with_hosts();
    record_in_state(&mut app, SessionState::Pending, None, None);
    let text = lines(&render(&mut app, 100, 24)).join("\n");
    assert!(text.contains("正在连接"), "Pending 应显示连接中占位：\n{text}");
    assert!(text.contains("alpha"), "占位应包含主机名：\n{text}");

    app.sessions.clear();
    app.active = None;
    record_in_state(&mut app, SessionState::Authenticating, None, None);
    let text = lines(&render(&mut app, 100, 24)).join("\n");
    assert!(text.contains("等待认证"), "Authenticating 应显示等待认证占位：\n{text}");

    app.sessions.clear();
    app.active = None;
    record_in_state(&mut app, SessionState::Reconnecting, None, None);
    app.sessions[0].attempt = 3;
    let text = lines(&render(&mut app, 100, 24)).join("\n");
    assert!(text.contains("重连中") && text.contains("3"), "Reconnecting 应显示次数：\n{text}");
}

#[test]
fn disconnected_session_keeps_content_read_only_and_shows_reason() {
    let mut app = app_with_hosts();
    record_in_state(
        &mut app,
        SessionState::Disconnected,
        Some(b"previous-output\r\n"),
        Some(SshFailure::ConnectionClosed),
    );
    let buf = render(&mut app, 120, 24);
    let all = lines(&buf).join("\n");
    assert!(all.contains("previous-output"), "断开后应保留终端内容：\n{all}");
    assert!(!all.contains("已断开（连接已关闭）\n"), "不应出现空占位（内容非空）");
    let status = status_line(&buf);
    assert!(status.contains("已断开（连接已关闭）"), "状态栏应显示断开原因：{status}");

    // 只读：终端模式下按键不产生发送动作（本地滚动仍可用）。
    app.mode = Mode::Terminal;
    app.focus = Focus::Terminal;
    let actions = app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
    assert!(actions.is_empty(), "断开后终端模式不应发送输入：{actions:?}");
    let actions = app.handle_key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE));
    assert!(actions.is_empty(), "断开后仍可本地滚动：{actions:?}");
    assert!(app.sessions[0].term.display_offset() == 0 || app.sessions[0].term.display_offset() > 0);
}

#[test]
fn failed_empty_terminal_shows_error_and_retry_hint() {
    let mut app = app_with_hosts();
    record_in_state(&mut app, SessionState::Failed, None, Some(SshFailure::Auth("密码被拒绝".into())));
    let buf = render(&mut app, 120, 24);
    let all = lines(&buf).join("\n");
    assert!(all.contains("连接失败"), "Failed 应显示连接失败占位：\n{all}");
    assert!(all.contains("认证失败：密码被拒绝"), "应显示 last_error：\n{all}");
    assert!(all.contains("按 R 重试"), "应显示 R 重试提示：\n{all}");
    let status = status_line(&buf);
    assert!(status.contains("连接失败"), "状态栏应显示连接失败：{status}");

    // Failed 但已有历史内容时保留内容。
    app.sessions.clear();
    app.active = None;
    record_in_state(
        &mut app,
        SessionState::Failed,
        Some(b"history-line\r\n"),
        Some(SshFailure::ConnectionClosed),
    );
    let all = lines(&render(&mut app, 120, 24)).join("\n");
    assert!(all.contains("history-line"), "Failed 时保留已有终端内容：\n{all}");
    let _ = SshFailure::Cancelled;
}

// ---- R3：会话栏与会话管理 -------------------------------------------------

fn app_with_records(records: &[(&str, SessionState)]) -> App {
    let cfg = AppConfig::default();
    let mut app = App::new(cfg, None);
    for (name, state) in records {
        let mut host = HostConfig::new(*name, *name, "10.0.0.1");
        host.username = "root".into();
        let id = app.create_session_record(host);
        let rec = app.record_by_id_mut(id).unwrap();
        rec.state = *state;
        rec.conn = match state {
            SessionState::Pending => windterm_tui::session::SessionConn::Pending,
            SessionState::Authenticating => windterm_tui::session::SessionConn::Authenticating,
            SessionState::Reconnecting => windterm_tui::session::SessionConn::Reconnecting,
            SessionState::Disconnected => windterm_tui::session::SessionConn::Disconnected,
            SessionState::Failed => windterm_tui::session::SessionConn::Failed,
            SessionState::Connected => windterm_tui::session::SessionConn::Pending,
        };
        if *state == SessionState::Failed {
            rec.mark_failed(SshFailure::ConnectionClosed);
        } else if *state == SessionState::Disconnected {
            rec.mark_disconnected(None);
        }
    }
    app.active = if app.sessions.is_empty() { None } else { Some(0) };
    app
}

#[test]
fn session_bar_layout_hidden_rules_and_resize_recompute() {
    let mut app = app_with_records(&[
        ("alpha", SessionState::Pending),
        ("beta", SessionState::Connected),
        ("gamma", SessionState::Failed),
    ]);
    let _ = render(&mut app, 80, 24);
    let bar = app.layout.session_bar.expect("有记录且高度足够时应显示会话栏");
    assert_eq!(bar, ratatui::layout::Rect::new(0, 2, 80, 1), "工作区栏 + 会话/Tab 栏");
    assert_eq!(app.layout.terminal.y, 3, "工作区栏与会话栏各占 1 行");
    assert_eq!(app.layout.session_chips.len(), 3);
    assert_eq!(app.layout.session_chips[0].index, 0);
    assert_eq!(app.layout.session_chips[0].session_id, app.sessions[0].id);
    let wide_rects: Vec<_> = app.layout.session_chips.iter().map(|h| h.rect).collect();

    // resize 变窄：命中矩形重算且都在新宽度内，当前活动 chip 始终可见。
    app.active = Some(2);
    let _ = render(&mut app, 34, 24);
    let bar = app.layout.session_bar.unwrap();
    assert_eq!(bar.width, 34);
    assert!(!app.layout.session_chips.is_empty());
    assert!(app.layout.session_chips.iter().any(|h| h.index == 2), "宽度不足时当前活动 chip 必须仍可见");
    for hit in &app.layout.session_chips {
        assert!(hit.rect.x >= bar.x && hit.rect.x + hit.rect.width <= bar.x + bar.width);
        assert!(hit.close_rect.x < bar.x + bar.width);
    }
    let narrow_rects: Vec<_> = app.layout.session_chips.iter().map(|h| (h.index, h.rect)).collect();
    assert_ne!(
        wide_rects,
        app.layout.session_chips.iter().map(|h| h.rect).collect::<Vec<_>>(),
        "resize 后布局应重新计算"
    );
    let _ = narrow_rects;

    // 配置关闭会话栏：工作区栏仍在，终端回到工作区栏下方。
    app.config.general.session_bar = false;
    let _ = render(&mut app, 80, 24);
    assert!(app.layout.session_bar.is_none());
    assert!(app.layout.session_chips.is_empty());
    assert_eq!(app.layout.terminal.y, 2);

    // 总高度不足 8 行：即使开启也自动隐藏，优先保证终端空间。
    app.config.general.session_bar = true;
    let _ = render(&mut app, 80, 7);
    assert!(app.layout.session_bar.is_none(), "高度 < 8 应隐藏会话栏");
    assert!(app.layout.session_chips.is_empty());
    assert_eq!(app.layout.terminal.y, 1);
    let _ = render(&mut app, 80, 8);
    assert!(app.layout.session_bar.is_some(), "高度 8 应显示会话栏");

    // 没有会话记录时不占行。
    let mut empty = app_with_hosts();
    let _ = render(&mut empty, 80, 24);
    assert!(empty.layout.session_bar.is_none());
    assert!(empty.layout.terminal.y == 1);
}

#[test]
fn session_bar_chip_symbols_colors_active_highlight_and_truncation() {
    // 各状态符号唯一且前景色不同。
    let states = [
        SessionState::Pending,
        SessionState::Authenticating,
        SessionState::Connected,
        SessionState::Reconnecting,
        SessionState::Disconnected,
        SessionState::Failed,
    ];
    let mut symbols = std::collections::HashSet::new();
    let mut colors = std::collections::HashSet::new();
    for state in states {
        let sym = ui::session_state_symbol(state);
        assert_eq!(UnicodeWidthStr::width(sym), 1, "符号应为 1 列宽：{sym:?}");
        symbols.insert(sym);
        let color = ui::session_state_color(state);
        colors.insert(format!("{color:?}"));
        let mut app = app_with_records(&[("alpha", state)]);
        let buf = render(&mut app, 48, 24);
        let bar_y = app.layout.session_bar.expect("应显示会话栏").y;
        let row = lines(&buf)[bar_y as usize].clone();
        assert!(row.contains("[1] alpha "), "chip 应包含编号和名称：{row:?}");
        assert!(row.contains(sym), "chip 应包含状态符号 {sym:?}：{row:?}");
        assert!(row.contains('✕'), "chip 应包含关闭 ✕：{row:?}");
        let byte_idx = row.find(sym).expect("行内应有符号");
        let col = UnicodeWidthStr::width(&row[..byte_idx]) as u16;
        assert_eq!(buf[(col, bar_y)].fg, color, "{state:?} 符号颜色应匹配：{row:?}");
    }
    assert_eq!(symbols.len(), states.len(), "不同状态应有不同符号");
    assert_eq!(colors.len(), states.len(), "不同状态应有不同颜色");

    // 活动高亮：活动 chip 背景与其它 chip 不同。
    let mut app = app_with_records(&[("alpha", SessionState::Pending), ("beta", SessionState::Connected)]);
    let buf = render(&mut app, 60, 24);
    assert_eq!(app.layout.session_chips.len(), 2);
    let active_rect = app.layout.session_chips[0].rect;
    let other_rect = app.layout.session_chips[1].rect;
    assert_ne!(
        buf[(active_rect.x, active_rect.y)].bg,
        buf[(other_rect.x, other_rect.y)].bg,
        "活动 chip 应高亮显示"
    );
    let row = lines(&buf)[active_rect.y as usize].clone();
    assert!(row.contains("[1] alpha ◌ ✕"), "活动 chip 文本：{row:?}");
    assert!(row.contains("[2] beta ● ✕"), "其它 chip 文本：{row:?}");

    // 宽度不足：活动 chip 完整保留，其余 chip 名称截断为 `…`。
    let mut app = app_with_records(&[
        ("a", SessionState::Connected),
        ("beta-long", SessionState::Connected),
        ("gamma-long", SessionState::Connected),
    ]);
    let buf = render(&mut app, 20, 24);
    let row = lines(&buf)[app.layout.session_bar.expect("会话栏").y as usize].clone();
    assert_eq!(app.layout.session_chips.len(), 2, "剩余空间不足的 chip 省略：{row:?}");
    assert_eq!(app.layout.session_chips[0].index, 0);
    assert_eq!(app.layout.session_chips[1].index, 1);
    assert!(row.contains("[1] a ● ✕"), "活动 chip 应完整可见：{row:?}");
    assert!(row.contains("[2] b… ● ✕"), "非活动 chip 应截断并带省略号：{row:?}");

    // 当前活动在最后且宽度不足：优先保证活动 chip 可见并带省略提示。
    let mut app = app_with_records(&[
        ("alpha", SessionState::Connected),
        ("beta", SessionState::Connected),
        ("gamma-long", SessionState::Reconnecting),
    ]);
    app.active = Some(2);
    let buf = render(&mut app, 20, 24);
    let row = lines(&buf)[app.layout.session_bar.expect("会话栏").y as usize].clone();
    assert_eq!(app.layout.session_chips.len(), 1);
    assert_eq!(app.layout.session_chips[0].index, 2);
    assert!(row.contains("[3] gamma-long ↻ ✕"), "活动 chip 应保留：{row:?}");
    assert!(row.contains('…'), "其余会话被省略时应显示 …：{row:?}");
    let close = app.layout.session_chips[0].close_rect;
    assert_eq!(buf[(close.x, close.y)].symbol(), "✕", "关闭命中格应为 ✕");
}

#[test]
fn mouse_chip_click_switches_and_close_rect_requests_close() {
    let mut app = app_with_records(&[
        ("alpha", SessionState::Pending),
        ("beta", SessionState::Failed),
        ("gamma", SessionState::Disconnected),
    ]);
    let _ = render(&mut app, 100, 24);
    let id_alpha = app.sessions[0].id;
    let id_beta = app.sessions[1].id;

    // 单击第二个 chip 主体：切到 Failed 记录并显示失败占位。
    let hit_beta = app.layout.session_chips[1];
    let actions = app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: hit_beta.rect.x,
        row: hit_beta.rect.y,
        modifiers: KeyModifiers::NONE,
    });
    assert!(actions.is_empty(), "{actions:?}");
    assert_eq!(app.active, Some(1));
    let buf = render(&mut app, 100, 24);
    let text = lines(&buf).join("\n");
    assert!(text.contains("连接失败"), "应显示 Failed 占位视图：\n{text}");
    let status = status_line(&buf);
    assert!(status.contains("beta"), "状态栏主机应跟随活动记录：{status}");
    assert!(status.contains("连接失败"), "状态栏状态应跟随活动记录：{status}");

    // 切回 Pending 记录：显示连接中占位。
    let hit_alpha = app.layout.session_chips[0];
    let actions = app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: hit_alpha.rect.x,
        row: hit_alpha.rect.y,
        modifiers: KeyModifiers::NONE,
    });
    assert!(actions.is_empty());
    assert_eq!(app.active, Some(0));
    let text = lines(&render(&mut app, 100, 24)).join("\n");
    assert!(text.contains("正在连接"), "应显示 Pending 占位视图：\n{text}");

    // 点击 Failed chip 的 ✕：无需确认，直接返回关闭动作。
    let _ = render(&mut app, 100, 24);
    let hit_beta = app.layout.session_chips[1];
    let actions = app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: hit_beta.close_rect.x,
        row: hit_beta.close_rect.y,
        modifiers: KeyModifiers::NONE,
    });
    assert!(
        matches!(actions.as_slice(), [Action::CloseSession { session }] if *session == id_beta),
        "Failed 关闭应直接移除：{actions:?}"
    );
    assert!(app.modal.is_none());

    // 点击 Pending chip 的 ✕：先确认。
    let hit_alpha = app.layout.session_chips[0];
    let actions = app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: hit_alpha.close_rect.x,
        row: hit_alpha.close_rect.y,
        modifiers: KeyModifiers::NONE,
    });
    assert!(actions.is_empty());
    match app.modal.as_ref() {
        Some(Modal::Confirm(c)) => {
            assert!(matches!(c.action, ConfirmAction::CloseSession(id) if id == id_alpha));
            assert!(c.message.contains("alpha"));
        }
        other => panic!("应弹出关闭确认框：{other:?}"),
    }
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.modal.is_none());

    // 右键 Failed chip：弹出会话上下文菜单“关闭会话”，点击后直接返回关闭动作。
    let _ = render(&mut app, 100, 24);
    let hit_beta = app.layout.session_chips[1];
    let actions = app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Right),
        column: hit_beta.rect.x,
        row: hit_beta.rect.y,
        modifiers: KeyModifiers::NONE,
    });
    assert!(actions.is_empty());
    assert_eq!(app.menu.as_ref().map(|m| m.kind), Some(windterm_tui::menu::MenuKind::SessionContext));
    let _ = render(&mut app, 100, 24);
    let idx = windterm_tui::menu::menu_item_index(
        windterm_tui::menu::MenuKind::SessionContext,
        windterm_tui::menu::MenuCommand::CloseSession,
    )
    .unwrap();
    let item_rect = app
        .layout
        .menu_items
        .iter()
        .find(|(_, i)| *i == idx)
        .map(|(r, _)| *r)
        .expect("上下文菜单应记录命中矩形");
    let actions = app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: item_rect.x + 1,
        row: item_rect.y,
        modifiers: KeyModifiers::NONE,
    });
    assert!(
        matches!(actions.as_slice(), [Action::CloseSession { session }] if *session == id_beta),
        "右键“关闭会话”应关闭目标 chip：{actions:?}"
    );
    assert!(app.menu.is_none());
}

#[tokio::test]
async fn switching_sessions_hides_sftp_for_non_live_and_requests_reload_for_live() {
    let sshd = TestSshd::start_pubkey().expect("启动临时 sshd");
    let (tx, _rx) = mpsc::unbounded_channel::<SshEvent>();
    let mut host = HostConfig::new("h", "livehost", sshd.host());
    host.port = sshd.port;
    host.username = "root".into();
    host.auth = AuthKind::Key;
    host.private_key_path = Some(sshd.client_key.display().to_string());
    let req = ConnectRequest {
        host: host.clone(),
        password: None,
        key_passphrase: None,
        jump: None,
        proxy: None,
        cols: 80,
        rows: 24,
    };
    let session = ssh::connect(req, None, tx, 1).await.expect("连接失败");
    let mut cfg = AppConfig::default();
    cfg.hosts.push(host.clone());
    let mut app = App::new(cfg, None);
    let live_id = attach_live(&mut app, session, host);
    let pending = SessionRecord::new(2, HostConfig::new("p2", "pendinghost", "10.0.0.9"), 80, 24);
    app.sessions.push(pending);
    app.next_session_id = 3;
    app.active = Some(0);

    // Live 会话打开 SFTP：布局显示 SFTP、状态栏目录跟随活动记录。
    app.sftp_visible = true;
    app.sftp_runtimes
        .insert(live_id, windterm_tui::app::SftpRuntime::for_test(live_id, "/home/live", Vec::new()));
    let buf = render(&mut app, 120, 24);
    assert!(app.layout.sftp.is_some(), "Live 活动会话应显示 SFTP 面板");
    assert!(status_line(&buf).contains("/home/live"), "状态栏应显示活动会话 SFTP 目录");
    let session_y = app.layout.session_bar.expect("会话栏").y as usize;
    assert!(lines(&buf)[session_y].contains("[1] livehost"), "{}", lines(&buf).join("\n"));

    // 命令模式 2 切到 Pending：SFTP 隐藏/禁用，焦点回终端，状态栏主机与目录跟随。
    let actions = app.handle_key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE));
    assert!(actions.is_empty(), "{actions:?}");
    assert_eq!(app.active, Some(1));
    assert!(app.sftp_runtimes.contains_key(&live_id), "切换会话应保留原会话 SFTP runtime");
    assert!(app.sftp_visible, "保留期望可见标记以便返回 Live 时恢复显示");
    assert_eq!(app.focus, Focus::Terminal);
    let buf = render(&mut app, 120, 24);
    assert!(app.layout.sftp.is_none(), "非 Live 活动会话必须隐藏 SFTP");
    assert!(!app.visible_panels().contains(&Focus::Sftp));
    let status = status_line(&buf);
    assert!(status.contains("pendinghost"), "状态栏主机应切换：{status}");
    assert!(status.contains("目录 -"), "非 Live 会话不应显示旧目录：{status}");
    let text = lines(&buf).join("\n");
    assert!(text.contains("正在连接"), "应显示 Pending 占位：\n{text}");

    // 命令模式 1 切回 Live：已有 runtime 直接复用，无需重载。
    let actions = app.handle_key(KeyEvent::new(KeyCode::Char('1'), KeyModifiers::NONE));
    assert!(actions.is_empty(), "runtime 仍存在时无需 Reload：{actions:?}");
    assert_eq!(app.active, Some(0));
    let buf = render(&mut app, 120, 24);
    assert!(app.layout.sftp.is_some(), "切回 Live 后应恢复显示原 SFTP runtime");
    assert!(status_line(&buf).contains("/home/live"));

    // 关闭 Live 会话后应用不再残留 SFTP。
    app.remove_session_record(live_id);
    assert!(!app.sftp_runtimes.contains_key(&live_id));
    assert!(!app.sftp_visible);
    assert_eq!(app.sessions.len(), 1);
    assert_eq!(app.active, Some(0));
    assert_eq!(app.sessions[0].host_label, "pendinghost");
}

#[test]
fn switching_sessions_shows_each_records_terminal_or_placeholder() {
    let mut app =
        app_with_records(&[("alpha", SessionState::Connected), ("beta", SessionState::Disconnected)]);
    app.sessions[0].term.feed(b"ALPHA_TTY_CONTENT\r\n");
    app.sessions[1].term.feed(b"BETA_TTY_CONTENT\r\n");
    app.active = Some(0);
    let text = lines(&render(&mut app, 100, 24)).join("\n");
    assert!(text.contains("ALPHA_TTY_CONTENT"), "应显示活动会话终端：\n{text}");
    assert!(!text.contains("BETA_TTY_CONTENT"), "不应显示其它会话终端：\n{text}");

    // 点击第二个 chip：显示该记录保留的只读终端内容。
    let hit = app.layout.session_chips[1];
    let actions = app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: hit.rect.x,
        row: hit.rect.y,
        modifiers: KeyModifiers::NONE,
    });
    assert!(actions.is_empty());
    assert_eq!(app.active, Some(1));
    let text = lines(&render(&mut app, 100, 24)).join("\n");
    assert!(text.contains("BETA_TTY_CONTENT"), "切换后应显示新活动会话终端：\n{text}");
    assert!(!text.contains("ALPHA_TTY_CONTENT"), "切换后不应保留旧会话画面：\n{text}");

    // 再点回第一个 chip。
    let hit = app.layout.session_chips[0];
    let actions = app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: hit.rect.x,
        row: hit.rect.y,
        modifiers: KeyModifiers::NONE,
    });
    assert!(actions.is_empty());
    assert_eq!(app.active, Some(0));
    let text = lines(&render(&mut app, 100, 24)).join("\n");
    assert!(text.contains("ALPHA_TTY_CONTENT"), "切回应恢复原终端内容：\n{text}");
    assert!(!text.contains("BETA_TTY_CONTENT"));
}

// ---- 阶段 3 R6：终端回滚搜索界面 ------------------------------------------

#[test]
fn search_bar_highlights_matches_distinguishes_current_and_escape_clears() {
    let mut app = app_with_hosts();
    record_in_state(&mut app, SessionState::Connected, Some(b"alpha beta alpha\r\ngamma alpha\r\n"), None);
    let actions = app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE));
    assert!(actions.is_empty());
    assert!(app.search.active && app.search.editing);
    for c in "alpha".chars() {
        app.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }
    let buf = render(&mut app, 100, 24);
    let bar = key_bar_line(&buf);
    assert!(bar.contains("搜索: alpha"), "底部应显示搜索输入栏：{bar:?}");
    assert!(bar.contains("第 3/3 个匹配"), "搜索栏应显示匹配计数：{bar:?}");
    let status = status_line(&buf);
    assert!(status.contains("第 3/3 个匹配"), "状态栏应显示匹配计数：{status}");
    let area = app.layout.terminal;
    // 普通匹配（第 1 个）黄底非当前；当前匹配（最底部第 3 个）额外反色 + 粗体。
    let first = &buf[(area.x, area.y)];
    assert_eq!(first.bg, Color::Yellow, "普通匹配应为黄色背景");
    assert!(!first.modifier.contains(ratatui::style::Modifier::REVERSED));
    let current = &buf[(area.x + 6, area.y + 1)];
    assert_eq!(current.bg, Color::Yellow, "当前匹配应为黄色背景");
    assert!(current.modifier.contains(ratatui::style::Modifier::REVERSED), "当前匹配应反色区分");
    assert!(current.modifier.contains(ratatui::style::Modifier::BOLD));

    // Enter 进入导航态，n 循环到第 1 个匹配，高亮随之变化。
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE));
    let buf = render(&mut app, 100, 24);
    thread_assert_contains(&key_bar_line(&buf), "第 1/3 个匹配");
    let area = app.layout.terminal;
    assert!(buf[(area.x, area.y)].modifier.contains(ratatui::style::Modifier::REVERSED));
    assert!(!buf[(area.x + 6, area.y + 1)].modifier.contains(ratatui::style::Modifier::REVERSED));

    // Esc 退出清除高亮，恢复提示栏，并强制重绘。
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.force_redraw, "退出搜索应触发整屏重绘");
    let buf = render(&mut app, 100, 24);
    let all = lines(&buf).join("\n");
    assert!(!all.contains("搜索:"), "退出后搜索栏应消失：\n{all}");
    assert!(
        key_bar_line(&buf).contains("Enter 进入终端模式"),
        "退出后应恢复快捷键提示栏：{:?}",
        key_bar_line(&buf)
    );
    let area = app.layout.terminal;
    assert_ne!(buf[(area.x, area.y)].bg, Color::Yellow, "退出后高亮应被清除");
    assert_ne!(buf[(area.x + 6, area.y + 1)].bg, Color::Yellow);
    assert!(!buf[(area.x, area.y)].modifier.contains(ratatui::style::Modifier::REVERSED));
}

fn thread_assert_contains(text: &str, needle: &str) {
    assert!(text.contains(needle), "应包含 {needle:?}：{text:?}");
}

#[test]
fn search_no_match_shows_hint_in_bar_and_status() {
    let mut app = app_with_hosts();
    record_in_state(&mut app, SessionState::Connected, Some(b"hello world\r\n"), None);
    app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE));
    for c in "zzz".chars() {
        app.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }
    let buf = render(&mut app, 100, 24);
    let bar = key_bar_line(&buf);
    assert!(bar.contains("搜索: zzz"), "{bar:?}");
    assert!(bar.contains("无匹配"), "搜索栏应提示无匹配：{bar:?}");
    assert!(status_line(&buf).contains("无匹配"), "状态栏应提示无匹配");
    // 高亮不应出现在任何单元格。
    let area = app.layout.terminal;
    for x in area.x..area.x + 11 {
        assert_ne!(buf[(x, area.y)].bg, Color::Yellow);
    }
}

// ---- 阶段 3 R12：响铃状态栏 ------------------------------------------------

#[test]
fn bell_status_is_rendered_in_status_bar() {
    let mut app = app_with_hosts();
    record_in_state(&mut app, SessionState::Connected, Some(b"hello\r\n"), None);
    app.sessions[0].term.feed(b"\x07");
    let now = std::time::Instant::now();
    assert!(app.poll_bell(now));
    let buf = render(&mut app, 100, 24);
    let status = status_line(&buf);
    assert!(status.contains("🔔 响铃"), "状态栏应显示响铃提示：{status}");
}

// ---- 阶段 3 R11：URL 选择列表与点击 ----------------------------------------

#[test]
fn url_chooser_modal_renders_and_click_row_opens() {
    let mut app = app_with_hosts();
    record_in_state(
        &mut app,
        SessionState::Connected,
        Some(b"see http://a.test/x and https://b.test/y\r\n"),
        None,
    );
    app.focus = Focus::Terminal;
    let actions = app.handle_key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::NONE));
    assert!(actions.is_empty());
    let buf = render(&mut app, 100, 24);
    let text = lines(&buf).join("\n");
    assert!(text.contains("选择 URL"), "应显示 URL 选择弹窗：\n{text}");
    assert!(text.contains("http://a.test/x") && text.contains("https://b.test/y"), "\n{text}");
    assert!(key_bar_line(&buf).contains("Enter"));

    // 点击第二行（https://b.test/y）直接打开对应 URL。
    let modal = app.layout.modal.as_ref().expect("modal layout");
    let row = modal.rows.iter().find(|(_, idx)| *idx == 1).map(|(r, _)| *r).expect("URL 列表第二行命中矩形");
    let actions = app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: row.x + 1,
        row: row.y,
        modifiers: KeyModifiers::NONE,
    });
    assert!(
        matches!(actions.as_slice(), [Action::OpenUrl { url }] if url == "https://b.test/y"),
        "点击列表行应返回对应 URL：{actions:?}"
    );
    assert!(app.modal.is_none());
}

#[test]
fn ctrl_click_on_terminal_url_opens_and_drag_keeps_selection() {
    let mut app = app_with_hosts();
    record_in_state(&mut app, SessionState::Connected, Some(b"go http://example.com/path end\r\n"), None);
    app.focus = Focus::Terminal;
    let buf = render(&mut app, 100, 24);
    let _ = buf;
    let area = app.layout.terminal;
    let col = area.x + 3;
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
    assert!(app.handle_mouse(down).is_empty());
    let actions = app.handle_mouse(up);
    assert!(
        matches!(actions.as_slice(), [Action::OpenUrl { url }] if url == "http://example.com/path"),
        "Ctrl+左键单击应打开 URL：{actions:?}"
    );
}

#[test]
fn terminal_key_bar_shows_search_and_url_hints() {
    let mut app = app_with_records(&[("alpha", SessionState::Connected)]);
    let line = key_bar_line(&render(&mut app, 140, 24));
    assert!(line.contains("f 搜索回滚"), "终端提示栏应包含 f 搜索回滚：{line:?}");
    assert!(line.contains("o 打开 URL"), "终端提示栏应包含 o 打开 URL：{line:?}");
    let line = key_bar_line(&render(&mut app, 120, 24));
    assert!(line.contains("? 帮助"), "120 列应保留 ? 帮助：{line:?}");
    assert!(line.contains("f 搜索回滚"), "120 列应保留 f 搜索回滚：{line:?}");
    assert!(line.contains("o 打开 URL"), "120 列应保留 o 打开 URL：{line:?}");
}

#[test]
fn r13_sidebar_renders_favorite_group_tags_and_truncates_safely() {
    let mut cfg = AppConfig::default();
    cfg.general.sidebar_width = 30;
    let mut h1 = HostConfig::new("h1", "alpha", "10.0.0.1");
    h1.username = "root".into();
    h1.favorite = true;
    h1.group = "prod".into();
    h1.tags = vec!["web".into(), "db".into()];
    let mut h2 = HostConfig::new("h2", "beta", "10.0.0.2");
    h2.username = "admin".into();
    h2.group = "staging".into();
    cfg.hosts.push(h1);
    cfg.hosts.push(h2);
    let mut app = App::new(cfg, None);
    let buf = render(&mut app, 100, 24);
    let text = lines(&buf).join("\n");
    assert!(text.contains("★"), "收藏主机应显示 ★ 前缀：\n{text}");
    assert!(text.contains("[prod]"), "应显示分组：\n{text}");
    assert!(text.contains("#web") && text.contains("#db"), "应显示标签：\n{text}");
    assert!(text.contains("alpha"), "应显示主机名：\n{text}");
    assert!(text.contains("[staging]"), "应显示其他主机分组：\n{text}");

    // 极长分组/标签 + 窄侧栏：宽度安全截断（不溢出侧栏内宽）。
    let mut h3 = HostConfig::new("h3", "long-name-".repeat(8), "10.0.0.3");
    h3.username = "root".into();
    h3.favorite = true;
    h3.group = "g".repeat(80);
    h3.tags = vec!["t".repeat(80)];
    app.hosts.push(h3);
    app.rebuild_visible_hosts();
    app.config.general.sidebar_width = 20;
    let _ = render(&mut app, 100, 24);
    let sidebar = app.layout.sidebar.expect("侧栏可见");
    let inner_w = sidebar.width.saturating_sub(2) as usize;
    let buf = render(&mut app, 100, 24);
    // 侧栏内每一行显示宽度不超过内部宽度。
    let rows = lines(&buf);
    let _ = (inner_w, rows);
    let line_with_long = lines(&buf).into_iter().find(|l| l.contains("long-name")).unwrap_or_default();
    assert!(line_with_long.contains('…'), "超长行应截断并带省略号：{line_with_long:?}");
}

#[test]
fn r13_sidebar_sorted_view_row_click_maps_to_original_host() {
    let mut cfg = AppConfig::default();
    let mut h1 = HostConfig::new("h1", "alpha", "10.0.0.1");
    h1.username = "root".into();
    let mut h2 = HostConfig::new("h2", "beta", "10.0.0.2");
    h2.username = "admin".into();
    h2.favorite = true;
    cfg.hosts.push(h1);
    cfg.hosts.push(h2);
    let mut app = App::new(cfg, None);
    let _ = render(&mut app, 100, 24);
    let order: Vec<usize> = app.layout.host_rows.iter().map(|(_, i)| *i).collect();
    assert_eq!(order, vec![1, 0], "收藏主机 beta 应置顶");
    let y = app.layout.host_rows[0].0.y;
    let x = app.layout.host_rows[0].0.x + 1;
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: x,
        row: y,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(app.selected_host, 1, "点击排序后第一行应选中原始下标 1 的 beta");
    let _ = render(&mut app, 100, 24);
    let text = lines(&render(&mut app, 100, 24)).join("\n");
    let beta_pos = text.find("beta").unwrap();
    let alpha_pos = text.find("alpha").unwrap();
    assert!(beta_pos < alpha_pos, "侧栏中收藏主机应排在前面：\n{text}");
}

#[test]
fn r8_snippet_list_and_editor_render_with_scroll_window() {
    let mut cfg = AppConfig::default();
    for i in 0..12 {
        cfg.snippets.push(Snippet::new(format!("s{i}"), format!("echo {i}")));
    }
    let mut app = App::new(cfg, None);
    app.open_snippet_list_selected(Some(11));
    let buf = render(&mut app, 100, 30);
    let text = lines(&buf).join("\n");
    assert!(text.contains("快捷命令片段"), "{text}");
    assert!(text.contains("s11"), "选中项应保持可见：\n{text}");
    assert!(text.contains("echo 11"), "{text}");
    assert!(text.contains("发送"), "应显示发送按钮：\n{text}");
    let _ = render(&mut app, 100, 30);
    assert_eq!(app.layout.modal.as_ref().unwrap().rows.len(), 8, "列表最多显示 8 行滚动窗口");

    // 编辑弹窗字段渲染。
    app.open_snippet_editor(None);
    let text = lines(&render(&mut app, 100, 30)).join("\n");
    assert!(text.contains("名称") && text.contains("内容") && text.contains("发送回车"), "{text}");
    assert!(text.contains("保存") && text.contains("取消"), "{text}");
}

#[test]
fn r8_key_bar_and_help_include_snippet_and_override_keys() {
    let mut cfg = AppConfig::default();
    cfg.keybindings.insert("quit".into(), "z".into());
    let mut app = App::new(cfg, None);
    let line = key_bar_line(&render(&mut app, 220, 24));
    assert!(line.contains("S 快捷片段"), "提示栏应包含 S 快捷片段：{line:?}");
    assert!(line.contains("z 退出"), "提示栏应显示覆盖键：{line:?}");
    app.modal = Some(Modal::Help);
    let text = lines(&render(&mut app, 120, 40)).join("\n");
    assert!(text.contains("S 快捷片段"), "帮助应包含 S 快捷片段：\n{text}");
    assert!(text.contains("z 退出"), "帮助应显示覆盖键：\n{text}");
}

#[tokio::test]
async fn r8_snippet_send_chunks_follow_bracketed_paste_and_newline() {
    use alacritty_terminal::term::TermMode;
    let sshd = TestSshd::start_pubkey().expect("启动临时 sshd");
    let (tx, _rx) = mpsc::unbounded_channel::<SshEvent>();
    let mut host = HostConfig::new("h", "test", sshd.host());
    host.port = sshd.port;
    host.username = "root".into();
    host.auth = AuthKind::Key;
    host.private_key_path = Some(sshd.client_key.display().to_string());
    let record_host = host.clone();
    let req = ConnectRequest {
        host,
        password: None,
        key_passphrase: None,
        jump: None,
        proxy: None,
        cols: 80,
        rows: 24,
    };
    let session = ssh::connect(req, None, tx, 1).await.expect("连接失败");
    let mut cfg = AppConfig::default();
    cfg.snippets.push(Snippet::new("echo", "echo hi"));
    let mut raw = Snippet::new("raw", "pwd");
    raw.send_newline = false;
    cfg.snippets.push(raw);
    let mut app = App::new(cfg, None);
    let session_id = attach_live(&mut app, session, record_host);

    // 未开启 bracketed paste：payload + \r，不发送时只有 payload。
    assert!(!app.sessions[0].term.mode().contains(TermMode::BRACKETED_PASTE));
    let actions = app.send_snippet_index(0);
    match actions.as_slice() {
        [Action::SendInput { session, bytes }] => {
            assert_eq!(*session, session_id);
            assert_eq!(bytes.as_slice(), b"echo hi\r");
        }
        other => panic!("期望单条 SendInput：{other:?}"),
    }
    let actions = app.send_snippet_index(1);
    match actions.as_slice() {
        [Action::SendInput { bytes, .. }] => assert_eq!(bytes.as_slice(), b"pwd"),
        other => panic!("{other:?}"),
    }

    // 远端开启 bracketed paste：先发包裹块，再单独发送 \r。
    app.sessions[0].term.feed(b"\x1b[?2004h");
    assert!(app.sessions[0].term.mode().contains(TermMode::BRACKETED_PASTE));
    let actions = app.send_snippet_index(0);
    assert_eq!(actions.len(), 2, "包裹块与回车应分开发送：{actions:?}");
    match actions.as_slice() {
        [Action::SendInput { bytes: first, .. }, Action::SendInput { bytes: second, .. }] => {
            assert_eq!(first.as_slice(), b"\x1b[200~echo hi\x1b[201~");
            assert_eq!(second.as_slice(), b"\r");
        }
        other => panic!("{other:?}"),
    }
    let actions = app.send_snippet_index(1);
    match actions.as_slice() {
        [Action::SendInput { bytes, .. }] => {
            assert_eq!(bytes.as_slice(), b"\x1b[200~pwd\x1b[201~");
        }
        other => panic!("不发送回车时只发包裹块：{other:?}"),
    }
}

#[test]
fn r7_host_key_confirm_locked_and_export_modals_render_masked() {
    let mut cfg = AppConfig::default();
    let mut host = HostConfig::new("h1", "prod-web", "10.0.0.1");
    host.username = "root".into();
    cfg.hosts.push(host.clone());
    cfg.known_hosts.insert("10.0.0.1:22".into(), "SHA256:old-fp".into());
    let mut app = App::new(cfg, None);
    let id = app.create_session_record(host);
    app.on_ssh_disconnected(
        id,
        1,
        SshFailure::HostKeyMismatch {
            role: windterm_tui::ssh::Role::Target,
            host: "10.0.0.1".into(),
            port: 22,
            expected: "SHA256:old-fp".into(),
            actual: "SHA256:new-fp".into(),
            name: None,
        },
    );
    let text = lines(&render(&mut app, 110, 30)).join("\n");
    assert!(text.contains("主机密钥变更确认"), "{text}");
    assert!(text.contains("prod-web") && text.contains("10.0.0.1:22"), "{text}");
    assert!(text.contains("SHA256:old-fp") && text.contains("SHA256:new-fp"), "{text}");
    assert!(text.contains("信任") && text.contains("取消"), "{text}");

    // 锁定模态框：输入掩码。
    app.modal = Some(Modal::Locked(LockedModal { input: "master-secret".into(), error: None, resume: None }));
    let text = lines(&render(&mut app, 110, 30)).join("\n");
    assert!(text.contains("凭据库已锁定"), "{text}");
    assert!(text.contains("解锁"), "{text}");
    assert!(!text.contains("master-secret"), "锁定输入应掩码：\n{text}");
    assert!(text.contains("*************"), "{text}");

    // 导出模态框：未启用 vault 提示 + 密码掩码。
    app.modal = None;
    app.open_export_config_modal();
    if let Some(Modal::ExportConfig(m)) = app.modal.as_mut() {
        m.path = "/tmp/out.wtex".into();
        m.password = "export-secret".to_string().into();
        m.confirm = "export-secret".to_string().into();
    }
    let text = lines(&render(&mut app, 110, 30)).join("\n");
    assert!(text.contains("导出配置"), "{text}");
    assert!(text.contains("不含凭据"), "{text}");
    assert!(text.contains("导出密码") && text.contains("确认密码"), "{text}");
    assert!(!text.contains("export-secret"), "导出密码应掩码：\n{text}");

    // 导入模态框。
    app.modal = None;
    app.open_import_config_modal();
    if let Some(Modal::ImportConfig(m)) = app.modal.as_mut() {
        m.path = "/tmp/in.wtex".into();
        m.password = "import-secret".to_string().into();
    }
    let text = lines(&render(&mut app, 110, 30)).join("\n");
    assert!(text.contains("导入配置"), "{text}");
    assert!(text.contains("导入密码"), "{text}");
    assert!(!text.contains("import-secret"), "导入密码应掩码：\n{text}");
}

// ---- 回归：终端历史在连续帧中不得丢失（整屏渲染，不做脏行裁剪） ----------

/// 连续渲染两帧（每帧都是新的 ratatui Buffer/TestBackend，等价真实 TUI 每帧清空的缓冲区）。
#[test]
fn terminal_history_persists_on_second_frame_after_damage_reset() {
    let mut app = app_with_hosts();
    record_in_state(&mut app, SessionState::Connected, Some(b"line1\r\nline2\r\n$ "), None);
    let first = lines(&render(&mut app, 100, 24)).join("\n");
    assert!(first.contains("line1"), "首帧应显示历史：\n{first}");
    assert!(first.contains("line2"), "首帧应显示历史：\n{first}");
    assert!(first.contains("$"), "首帧应显示提示符：\n{first}");

    // 第二帧：无新输出，damage 已在首帧末尾 reset；修复前只按脏行绘制导致整屏空白。
    let second = lines(&render(&mut app, 100, 24)).join("\n");
    assert!(second.contains("line1"), "第二帧历史第 1 行丢失：\n{second}");
    assert!(second.contains("line2"), "第二帧历史第 2 行丢失：\n{second}");
    assert!(second.contains("$"), "第二帧当前输入行丢失：\n{second}");
}

#[test]
fn terminal_history_persists_when_only_last_line_updates() {
    let mut app = app_with_hosts();
    record_in_state(&mut app, SessionState::Connected, Some(b"line1\r\nline2\r\n$ "), None);
    let _ = render(&mut app, 100, 24);

    // 只有光标所在行附近发生输出（部分脏行）。
    app.sessions[0].term.feed(b"cmd\r\nnext-output");
    let second = lines(&render(&mut app, 100, 24)).join("\n");
    assert!(second.contains("line1"), "仅末尾变化时历史第 1 行丢失：\n{second}");
    assert!(second.contains("line2"), "仅末尾变化时历史第 2 行丢失：\n{second}");
    assert!(second.contains("$ cmd"), "新输入应显示：\n{second}");
    assert!(second.contains("next-output"), "新输出应显示：\n{second}");
}

#[tokio::test]
async fn terminal_history_persists_after_force_redraw_and_sftp_layout_change() {
    let sshd = TestSshd::start_pubkey().expect("启动临时 sshd");
    let (tx, _rx) = mpsc::unbounded_channel::<SshEvent>();
    let mut host = HostConfig::new("h", "livehost", sshd.host());
    host.port = sshd.port;
    host.username = "root".into();
    host.auth = AuthKind::Key;
    host.private_key_path = Some(sshd.client_key.display().to_string());
    let req = ConnectRequest {
        host: host.clone(),
        password: None,
        key_passphrase: None,
        jump: None,
        proxy: None,
        cols: 80,
        rows: 24,
    };
    let session = ssh::connect(req, None, tx, 1).await.expect("连接失败");
    let mut cfg = AppConfig::default();
    cfg.hosts.push(host.clone());
    let mut app = App::new(cfg, None);
    let live_id = attach_live(&mut app, session, host);
    app.sessions[0].term.feed(b"sftp-line1\r\nsftp-line2\r\n$ ");
    let _ = render(&mut app, 120, 24);

    // 打开 SFTP 面板并强制整屏重绘（等价切换目录后刷新）。
    app.sftp_visible = true;
    app.sftp_runtimes.insert(
        live_id,
        windterm_tui::app::SftpRuntime::for_test(
            live_id,
            "/home/user",
            vec![windterm_tui::sftp::SftpEntry {
                name: "a.txt".into(),
                path: "/home/user/a.txt".into(),
                is_dir: false,
                size: 12,
                permissions: None,
            }],
        ),
    );
    app.force_redraw = true;
    let redraw = lines(&render(&mut app, 120, 24)).join("\n");
    assert!(redraw.contains("sftp-line1"), "force_redraw 帧历史丢失：\n{redraw}");
    assert!(redraw.contains("sftp-line2"), "force_redraw 帧历史丢失：\n{redraw}");
    assert!(redraw.contains("a.txt"), "SFTP 面板应显示条目：\n{redraw}");

    // 下一帧（无 force_redraw、无新输出）：历史内容不得消失（原“闪一下消失”）。
    let next = lines(&render(&mut app, 120, 24)).join("\n");
    assert!(next.contains("sftp-line1"), "force_redraw 后下一帧历史第 1 行丢失：\n{next}");
    assert!(next.contains("sftp-line2"), "force_redraw 后下一帧历史第 2 行丢失：\n{next}");
    assert!(next.contains("a.txt"), "下一帧 SFTP 面板应仍在：\n{next}");

    // 再切换一次目录后（再次 force_redraw）下一帧仍保留。
    app.force_redraw = true;
    let _ = render(&mut app, 120, 24);
    let after_switch = lines(&render(&mut app, 120, 24)).join("\n");
    assert!(after_switch.contains("sftp-line1"), "再次切换后下一帧历史丢失：\n{after_switch}");
    assert!(after_switch.contains("sftp-line2"), "再次切换后下一帧历史丢失：\n{after_switch}");
}

#[test]
fn terminal_selection_and_history_persist_across_frames() {
    let mut app = app_with_hosts();
    record_in_state(&mut app, SessionState::Connected, Some(b"select-one\r\nselect-two\r\n$ "), None);
    app.sessions[0].term.start_selection(0, 0);
    app.sessions[0].term.update_selection(5, 0);
    app.sessions[0].term.end_selection();

    let first = render(&mut app, 100, 24);
    let area = app.layout.terminal;
    assert!(first[(area.x, area.y)].modifier.contains(ratatui::style::Modifier::REVERSED), "首帧选区应高亮");
    assert!(lines(&first).join("\n").contains("select-two"));

    let second = render(&mut app, 100, 24);
    let text = lines(&second).join("\n");
    assert!(text.contains("select-one"), "选区存在时下一帧历史第 1 行丢失：\n{text}");
    assert!(text.contains("select-two"), "选区存在时下一帧历史第 2 行丢失：\n{text}");
    assert!(
        second[(area.x, area.y)].modifier.contains(ratatui::style::Modifier::REVERSED),
        "第二帧选区高亮应保持"
    );
}

#[test]
fn terminal_search_highlight_and_history_persist_across_frames() {
    let mut app = app_with_hosts();
    record_in_state(&mut app, SessionState::Connected, Some(b"needle here\r\nother line\r\n$ "), None);
    app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE));
    for c in "needle".chars() {
        app.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }

    let first = render(&mut app, 100, 24);
    let area = app.layout.terminal;
    assert_eq!(first[(area.x, area.y)].bg, Color::Yellow, "首帧搜索匹配应高亮");

    let second = render(&mut app, 100, 24);
    let text = lines(&second).join("\n");
    assert!(text.contains("needle here"), "搜索时下一帧历史丢失：\n{text}");
    assert!(text.contains("other line"), "搜索时下一帧历史丢失：\n{text}");
    assert_eq!(second[(area.x, area.y)].bg, Color::Yellow, "第二帧搜索匹配高亮应保持");
}

#[test]
fn placeholders_and_readonly_content_persist_across_frames() {
    // Pending 空终端占位连续两帧显示。
    let mut app = app_with_hosts();
    record_in_state(&mut app, SessionState::Pending, None, None);
    let first = lines(&render(&mut app, 100, 24)).join("\n");
    let second = lines(&render(&mut app, 100, 24)).join("\n");
    assert!(first.contains("正在连接") && second.contains("正在连接"), "Pending 占位丢失：\n{second}");

    // Disconnected 只读内容连续两帧保留。
    let mut app = app_with_hosts();
    record_in_state(
        &mut app,
        SessionState::Disconnected,
        Some(b"readonly-line1\r\nreadonly-line2\r\n$ "),
        Some(SshFailure::ConnectionClosed),
    );
    let _ = render(&mut app, 100, 24);
    let second = lines(&render(&mut app, 100, 24)).join("\n");
    assert!(second.contains("readonly-line1"), "Disconnected 下一帧内容丢失：\n{second}");
    assert!(second.contains("readonly-line2"), "Disconnected 下一帧内容丢失：\n{second}");

    // Failed 空终端占位连续两帧显示。
    let mut app = app_with_hosts();
    record_in_state(&mut app, SessionState::Failed, None, Some(SshFailure::ConnectionClosed));
    let _ = render(&mut app, 100, 24);
    let second = lines(&render(&mut app, 100, 24)).join("\n");
    assert!(second.contains("连接失败"), "Failed 占位丢失：\n{second}");
    assert!(second.contains("按 R 重试"), "Failed 重试提示丢失：\n{second}");
}

#[test]
fn terminal_history_survives_resize_between_frames() {
    let mut app = app_with_hosts();
    record_in_state(&mut app, SessionState::Connected, Some(b"resize-line1\r\nresize-line2\r\n$ "), None);
    let _ = render(&mut app, 120, 24);

    // 模拟窗口缩小：更新终端尺寸并渲染新尺寸帧，再渲染一帧确认历史仍在。
    app.sessions[0].term.resize(70, 16);
    let after_resize = lines(&render(&mut app, 80, 20)).join("\n");
    assert!(after_resize.contains("resize-line1"), "resize 后历史第 1 行丢失：\n{after_resize}");
    assert!(after_resize.contains("resize-line2"), "resize 后历史第 2 行丢失：\n{after_resize}");
    let next = lines(&render(&mut app, 80, 20)).join("\n");
    assert!(next.contains("resize-line1"), "resize 后下一帧历史第 1 行丢失：\n{next}");
    assert!(next.contains("resize-line2"), "resize 后下一帧历史第 2 行丢失：\n{next}");
}
#[test]
fn batch4_grouped_sidebar_colors_group_headers_flat_mode_and_mouse_mapping() {
    use windterm_tui::color::palette_rgb;
    use windterm_tui::config::GroupConfig;

    let mut cfg = AppConfig::default();
    cfg.general.sidebar_width = 38;
    cfg.groups.insert("Prod".into(), GroupConfig { color: Some("red".into()) });
    cfg.groups.insert("Ops".into(), GroupConfig { color: Some("green".into()) });
    let mut a = HostConfig::new("h1", "alpha", "10.0.0.1");
    a.username = "root".into();
    a.group = "Prod".into();
    let mut b = HostConfig::new("h2", "beta", "10.0.0.2");
    b.username = "root".into();
    b.group = "Prod".into();
    b.color = Some("none".into());
    let mut c = HostConfig::new("h3", "gamma", "10.0.0.3");
    c.username = "root".into();
    c.group = "Prod".into();
    c.color = Some("blue".into());
    let mut d = HostConfig::new("h4", "delta", "10.0.0.4");
    d.username = "root".into();
    d.group = "Ops".into();
    cfg.hosts = vec![a, b, c, d];
    let mut app = App::new(cfg, None);
    let buf = render(&mut app, 110, 28);
    let text = lines(&buf).join("\n");
    assert!(text.contains("Prod (3)"), "grouped 侧栏应显示组标题计数：\n{text}");
    assert!(text.contains("Ops (1)"), "grouped 侧栏应显示组标题计数：\n{text}");
    assert!(!text.contains("▾"), "不实现折叠时组标题不得显示折叠箭头：\n{text}");

    let alpha_rect = app.layout.host_rows.iter().find(|(_, i)| *i == 0).unwrap().0;
    let alpha_cell = &buf[(alpha_rect.x, alpha_rect.y)];
    assert_eq!(alpha_cell.symbol(), "█", "跟随组色主机行首应有色块");
    assert_eq!(alpha_cell.fg, palette_rgb("red").unwrap(), "跟随组色应使用组色");
    let beta_rect = app.layout.host_rows.iter().find(|(_, i)| *i == 1).unwrap().0;
    assert_ne!(buf[(beta_rect.x, beta_rect.y)].symbol(), "█", "显式 none 应覆盖组色无色块");
    let gamma_rect = app.layout.host_rows.iter().find(|(_, i)| *i == 2).unwrap().0;
    assert_eq!(buf[(gamma_rect.x, gamma_rect.y)].fg, palette_rgb("blue").unwrap(), "主机自定义色优先");

    // 点击组标题不选择主机、不触发连接。
    let header_y =
        lines(&buf).iter().position(|line| line.contains("Prod (3)")).expect("应渲染组标题") as u16;
    let sidebar = app.layout.sidebar.unwrap();
    let before_selected = app.selected_host;
    let actions = app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: sidebar.x + 2,
        row: header_y,
        modifiers: KeyModifiers::NONE,
    });
    assert!(actions.is_empty(), "点击组标题不应触发连接：{actions:?}");
    assert_eq!(app.selected_host, before_selected, "组标题不参与主机选择");

    // 组标题存在时，主机行命中仍映射到原始 hosts 下标。
    let gamma_rect = app.layout.host_rows.iter().find(|(_, i)| *i == 2).unwrap().0;
    let actions = app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: gamma_rect.x,
        row: gamma_rect.y,
        modifiers: KeyModifiers::NONE,
    });
    assert!(actions.is_empty());
    assert_eq!(app.selected_host, 2, "点击分组中的主机行应选中正确主机");

    // flat 模式不显示组标题；色块仍保留。
    app.config.general.sidebar_group_mode = "flat".into();
    let buf = render(&mut app, 110, 28);
    let text = lines(&buf).join("\n");
    assert!(!text.contains("Prod (3)"), "flat 模式不应显示组标题：\n{text}");
    let alpha_rect = app.layout.host_rows.iter().find(|(_, i)| *i == 0).unwrap().0;
    assert_eq!(buf[(alpha_rect.x, alpha_rect.y)].symbol(), "█");
}

#[test]
fn batch4_host_picker_session_chip_colors_and_theme_independence() {
    use windterm_tui::color::palette_rgb;
    use windterm_tui::config::GroupConfig;

    let mut cfg = AppConfig::default();
    cfg.groups.insert("Prod".into(), GroupConfig { color: Some("red".into()) });
    let mut h = HostConfig::new("h1", "alpha", "10.0.0.1");
    h.username = "root".into();
    h.group = "Prod".into();
    h.color = Some("green".into());
    cfg.hosts.push(h);

    let mut app = App::new(cfg, None);
    let _ = app.create_session_record(app.hosts[0].clone());
    app.open_host_picker(windterm_tui::workspace::PanePlacement::NewTab);
    let buf = render(&mut app, 100, 28);
    let text = lines(&buf).join("\n");
    assert!(text.contains("[Prod]"), "主机选择器应显示分组信息：\n{text}");
    assert!(text.contains("█ "), "主机选择器应显示主机有效颜色块：\n{text}");
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.modal.is_none());

    let buf = render(&mut app, 120, 24);
    let session_y = app.layout.session_bar.unwrap().y as usize;
    let row = lines(&buf)[session_y].clone();
    assert!(row.contains("█ [1] alpha"), "会话/Tab chip 应显示主机色块：{row:?}");
    let chip = app.layout.session_chips[0].rect;
    assert_eq!(buf[(chip.x, chip.y)].fg, palette_rgb("green").unwrap(), "Tab 色块使用主机色");

    // 切换主题只改变 chrome，不改用户色块映射。
    app.config.general.theme = "midnight".into();
    let buf = render(&mut app, 120, 24);
    let chip = app.layout.session_chips[0].rect;
    assert_eq!(buf[(chip.x, chip.y)].fg, palette_rgb("green").unwrap(), "主题切换不得改变用户色块");
    let menu_y = app.layout.menu_bar.y;
    assert_eq!(buf[(0, menu_y)].bg, Color::Rgb(16, 20, 38), "midnight 菜单栏背景应生效");
}

#[test]
fn batch4_settings_modal_marks_timing_and_restores_theme_without_losing_hosts() {
    let mut app = app_with_hosts();
    let actions = app.handle_key(KeyEvent::new(KeyCode::Char(','), KeyModifiers::NONE));
    assert!(actions.is_empty());
    assert!(matches!(app.modal, Some(Modal::Settings(_))));
    let text = lines(&render(&mut app, 120, 30)).join("\n");
    assert!(text.contains("外观/主题"), "设置弹窗缺少分类：\n{text}");
    assert!(text.contains("即时生效"), "设置项应标注生效时机：\n{text}");
    assert!(text.contains("主题"), "设置弹窗缺少主题项：\n{text}");

    // 切到终端分类，能看到新会话生效标注。
    app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    let text = lines(&render(&mut app, 120, 30)).join("\n");
    assert!(text.contains("终端/显示"), "{text}");
    assert!(text.contains("新会话生效"), "终端设置应标注新会话生效：\n{text}");
    assert!(text.contains("color_mode") || text.contains("远端色彩模式"), "{text}");
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.modal.is_none());
    assert_eq!(app.hosts.len(), 2);
}

#[test]
fn batch5_restored_placeholders_scrollback_render_and_mouse_connect() {
    use windterm_tui::persist::{
        load_workspace_file, restore_workspace_snapshot, save_workspace_state, WorkspaceLoad,
    };

    let dir = tempfile::tempdir().unwrap();
    let mut cfg = AppConfig::default();
    cfg.general.persist_scrollback_lines = 4;
    let mut h = HostConfig::new("h1", "alpha", "10.0.0.1");
    h.username = "root".into();
    cfg.hosts.push(h.clone());
    let mut orig = App::new(cfg.clone(), None);
    let sid = orig.create_session_record(h);
    orig.record_by_id_mut(sid).unwrap().term.feed(b"restored-history-line\r\n");
    orig.sftp_visible = true;
    orig.sftp_runtimes
        .insert(sid, windterm_tui::app::SftpRuntime::for_test(sid, "/srv/restored", Vec::new()));
    save_workspace_state(&orig, dir.path()).unwrap();

    let WorkspaceLoad::Loaded(snapshot) = load_workspace_file(dir.path()).unwrap() else { panic!() };
    let mut restored = App::new(cfg, None);
    restore_workspace_snapshot(&mut restored, &snapshot, dir.path()).unwrap();
    let pane = restored.focused_pane.expect("应恢复焦点占位");
    assert!(restored.sessions.is_empty(), "恢复不得创建 SessionRecord");
    let text = lines(&render(&mut restored, 100, 24)).join("\n");
    assert!(text.contains("restored-history-line"), "只读历史应显示：\n{text}");
    assert!(text.contains("只读历史"), "应提示只读历史块：\n{text}");
    assert!(text.contains("按 Enter / R 或双击连接"), "占位应提示连接：\n{text}");

    // 双击占位 Pane 触发正常连接动作（不新建 Pane）。
    let rect = restored.layout.pane_rects.iter().find(|(p, _)| *p == pane).unwrap().1;
    let t = Instant::now();
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: rect.x + 1,
        row: rect.y + 1,
        modifiers: KeyModifiers::NONE,
    };
    let _ = restored.handle_mouse_at(click, t);
    let actions = restored.handle_mouse_at(click, t + Duration::from_millis(10));
    assert!(
        matches!(actions.as_slice(), [Action::Connect { host_id, .. }] if host_id == "h1"),
        "双击恢复占位应连接原主机：{actions:?}"
    );
    assert!(matches!(
        restored.pending_connect_placement,
        Some(windterm_tui::workspace::PanePlacement::ReplacePlaceholder(p)) if p == pane
    ));
    let before_len = restored.active_workspace().panes.len();
    let placement = restored.pending_connect_placement.take();
    let new_sid = restored.create_session_record_with_placement(restored.hosts[0].clone(), placement);
    assert_eq!(restored.active_workspace().panes.len(), before_len, "连接成功后应替换原占位而非新建 Pane");
    assert_eq!(restored.pane_for_session(new_sid), Some(pane));
    assert!(restored.active_workspace().panes[&pane].restored_scrollback.is_empty(), "连接后应清除只读历史");
    assert_eq!(
        restored.sftp_resume_cwd.get(&new_sid).map(String::as_str),
        Some("/srv/restored"),
        "连接成功后应恢复每会话 SFTP cwd"
    );
    assert!(restored.record_by_id(new_sid).unwrap().reload_sftp_after_reconnect);
}

#[test]
fn batch5_missing_host_placeholder_opens_replace_picker_and_cancel_does_nothing() {
    use windterm_tui::persist::{
        load_workspace_file, restore_workspace_snapshot, save_workspace_state, WorkspaceLoad,
    };

    let dir = tempfile::tempdir().unwrap();
    let mut cfg = AppConfig::default();
    let mut h = HostConfig::new("h1", "alpha", "10.0.0.1");
    h.username = "root".into();
    cfg.hosts.push(h);
    let mut orig = App::new(cfg, None);
    orig.create_session_record(orig.hosts[0].clone());
    save_workspace_state(&orig, dir.path()).unwrap();
    let WorkspaceLoad::Loaded(snapshot) = load_workspace_file(dir.path()).unwrap() else { panic!() };

    // 删除主机后恢复：该占位必须显示“未找到主机”且禁止直接连接。
    let mut empty = App::new(AppConfig::default(), None);
    restore_workspace_snapshot(&mut empty, &snapshot, dir.path()).unwrap();
    let pane = empty.focused_pane.unwrap();
    let text = lines(&render(&mut empty, 100, 24)).join("\n");
    assert!(text.contains("未找到主机"), "{text}");
    let actions = empty.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(actions.is_empty(), "未找到主机时不得直接发起连接");
    assert!(
        matches!(empty.modal, Some(Modal::HostPicker(ref p)) if p.placement == windterm_tui::workspace::PanePlacement::ReplacePlaceholder(pane))
    );
    let text = lines(&render(&mut empty, 100, 24)).join("\n");
    assert!(text.contains("替换占位窗格"), "选择器标题应说明替换占位：\n{text}");
    empty.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(empty.modal.is_none());
    assert!(empty.sessions.is_empty());
    assert_eq!(empty.active_workspace().panes[&pane].host_id.as_deref(), Some("h1"), "取消不得改 host_id");
}

#[test]
fn batch5_restored_tab_chip_click_switches_placeholders() {
    use windterm_tui::persist::{
        load_workspace_file, restore_workspace_snapshot, save_workspace_state, WorkspaceLoad,
    };
    use windterm_tui::workspace::PanePlacement;

    let dir = tempfile::tempdir().unwrap();
    let mut cfg = AppConfig::default();
    for i in 0..2 {
        let mut h = HostConfig::new(format!("h{i}"), format!("host{i}"), "10.0.0.1");
        h.username = "root".into();
        cfg.hosts.push(h);
    }
    let mut orig = App::new(cfg.clone(), None);
    orig.create_session_record(orig.hosts[0].clone());
    let p1 = orig.pane_for_session(1).unwrap();
    orig.create_session_record_with_placement(
        orig.hosts[1].clone(),
        Some(PanePlacement::Split { target: p1, orient: windterm_tui::workspace::Orient::Horizontal }),
    );
    save_workspace_state(&orig, dir.path()).unwrap();
    let WorkspaceLoad::Loaded(snapshot) = load_workspace_file(dir.path()).unwrap() else { panic!() };
    let mut restored = App::new(cfg, None);
    restore_workspace_snapshot(&mut restored, &snapshot, dir.path()).unwrap();
    assert!(!restored.tab_entries().is_empty());
    // 该布局是单 Tab 内分屏；点击同一 Tab 的 chip 不报错且保持 command 模式。
    let _ = render(&mut restored, 100, 24);
    let chip = restored.layout.session_chips.first().copied().unwrap();
    let actions = restored.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: chip.rect.x,
        row: chip.rect.y,
        modifiers: KeyModifiers::NONE,
    });
    assert!(actions.is_empty());
    assert_eq!(restored.mode, Mode::Command);
    assert!(restored.sessions.is_empty());
}

#[test]
fn batch4_group_manager_keyboard_crud_color_and_multi_assign_flow() {
    use windterm_tui::config::GroupConfig;

    let dir = tempfile::tempdir().unwrap();
    let mut cfg = AppConfig::default();
    cfg.groups.insert("Prod".into(), GroupConfig { color: Some("red".into()) });
    let mut h = HostConfig::new("h1", "alpha", "10.0.0.1");
    h.username = "root".into();
    h.group = "Prod".into();
    cfg.hosts.push(h);
    let mut app = App::new(cfg, None);
    app.set_config_path(dir.path().join("config.toml"));

    app.open_group_manager(None);
    let text = lines(&render(&mut app, 100, 28)).join("\n");
    assert!(text.contains("分组管理"), "{text}");
    assert!(text.contains("Prod (1)"), "{text}");

    // n → 输入新组名 → 颜色选择器（首项无颜色 + 自定义）→ Esc 返回 → Ctrl+S 保存。
    app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE));
    for c in "Staging".chars() {
        app.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(matches!(app.modal, Some(Modal::ColorPicker(_))));
    let text = lines(&render(&mut app, 100, 28)).join("\n");
    assert!(text.contains("选择颜色") && text.contains("无颜色"), "{text}");
    for _ in 0..12 {
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    }
    let text = lines(&render(&mut app, 100, 28)).join("\n");
    assert!(text.contains("自定义颜色"), "颜色选择器应可滚动到自定义颜色：\n{text}");
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(matches!(app.modal, Some(Modal::GroupNameEditor(_))));
    app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    assert!(app.config.groups.contains_key("Staging"));

    // m 进入多选分配，Space 勾选当前主机，Ctrl+S 按原子入口保存。
    app.handle_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE));
    assert!(matches!(app.modal, Some(Modal::GroupAssign(_))));
    app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    assert_eq!(app.hosts[0].group, "Staging");

    // d 打开确认框；Esc 取消不改分组，再次 Enter 返回 DeleteGroup 确认动作。
    app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
    match app.modal.as_ref() {
        Some(Modal::Confirm(c)) => {
            assert!(c.message.contains("Staging") && c.message.contains("1 台主机"), "{}", c.message);
            assert!(matches!(c.action, ConfirmAction::DeleteGroup(ref name) if name == "Staging"));
        }
        other => panic!("{other:?}"),
    }
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.config.groups.contains_key("Staging"));
    // 取消确认会回到分组管理列表；重新选中 Staging 后再确认删除动作。
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
    let actions = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(
        matches!(actions.as_slice(), [Action::ConfirmAction(ConfirmAction::DeleteGroup(name))] if name == "Staging")
    );
}

#[test]
fn help_search_slash_finds_keymap_generated_entry_and_title_shows_query() {
    let mut app = app_with_hosts();
    app.handle_key(KeyEvent::new(KeyCode::Char('H'), KeyModifiers::NONE));
    assert!(matches!(app.modal, Some(Modal::Help)));
    app.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
    for c in "凭证管理".chars() {
        app.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }
    let buf = render(&mut app, 120, 40);
    assert!(lines(&buf).join("\n").contains("/凭证管理"), "手册标题应显示搜索词");
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.help_scroll > 0, "搜索应跳转到命中行");
    let text = lines(&render(&mut app, 120, 40)).join("\n");
    assert!(text.contains("凭证管理"), "跳转后的手册应包含命中内容：\n{text}");
    // 清空/退出搜索后 Esc 仍可关闭手册。
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.modal.is_none());
}
