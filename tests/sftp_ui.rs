//! R5 SFTP / 本地浏览器 / 覆盖确认 / 通用滚动窗口 / 进度与 Esc 取消的界面与鼠标测试。

use std::path::PathBuf;
use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::Terminal;

use windterm_tui::app::{
    Action, App, CredentialChoice, CredentialChooserItem, CredentialChooserModal, CredentialItem,
    CredentialManagerModal, CredentialRow, CredentialSource, CredentialTarget, Focus, ForwardDraft,
    ForwardHostChooserModal, HostEditorModal, JumpChooserItem, JumpChooserModal, LocalBrowserModal, Modal,
    ModalButton, Mode, OverwriteChoice, OverwriteConfirmModal, OverwritePending, PortForwardEditorModal,
    PortForwardModal, SftpEvent, SftpRuntime,
};
use windterm_tui::config::{AppConfig, HostConfig};
use windterm_tui::forward::{ForwardKind, ForwardsFile, PortForwardRule};
use windterm_tui::sftp::SftpEntry;
use windterm_tui::transfer::{BatchOverwrite, TransferDirection, TransferJob, TransferJobKind};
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

fn text(app: &mut App, w: u16, h: u16) -> String {
    lines(&render(app, w, h)).join("\n")
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ch(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
}

fn press(app: &mut App, code: KeyCode) -> Vec<Action> {
    app.handle_key(key(code))
}

fn type_str(app: &mut App, s: &str) -> Vec<Action> {
    let mut out = Vec::new();
    for c in s.chars() {
        out.extend(app.handle_key(ch(c)));
    }
    out
}

fn mouse_event(kind: MouseEventKind, col: u16, row: u16) -> MouseEvent {
    MouseEvent { kind, column: col, row, modifiers: KeyModifiers::NONE }
}

fn click(col: u16, row: u16) -> MouseEvent {
    mouse_event(MouseEventKind::Down(MouseButton::Left), col, row)
}

fn center(rect: ratatui::layout::Rect) -> (u16, u16) {
    (rect.x + rect.width / 2, rect.y + rect.height / 2)
}

fn click_rect(app: &mut App, rect: ratatui::layout::Rect) -> Vec<Action> {
    let (c, r) = center(rect);
    app.handle_mouse(click(c, r))
}

fn modal_button(app: &App, kind: ModalButton) -> ratatui::layout::Rect {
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

fn modal_row(app: &App, idx: usize) -> Option<ratatui::layout::Rect> {
    app.layout.modal.as_ref()?.rows.iter().find(|(_, i)| *i == idx).map(|(r, _)| *r)
}

fn entry(name: &str, dir: bool, size: u64) -> SftpEntry {
    SftpEntry { name: name.into(), path: format!("/home/user/{name}"), is_dir: dir, size, permissions: None }
}

fn app_with_runtime(entries: Vec<SftpEntry>) -> App {
    let mut app = App::new(AppConfig::default(), None);
    app.sftp_visible = true;
    app.sftp_runtimes.insert(7, SftpRuntime::for_test(7, "/home/user", entries));
    app
}

fn browser_app(dir: &std::path::Path) -> App {
    let mut cfg = AppConfig::default();
    cfg.general.download_dir = dir.display().to_string();
    let mut app = App::new(cfg, None);
    app.sftp_runtimes.insert(7, SftpRuntime::for_test(7, "/remote/work", Vec::new()));
    app.open_local_browser(7);
    app
}

fn browser_state(app: &mut App) -> &mut LocalBrowserModal {
    match app.modal.as_mut() {
        Some(Modal::LocalBrowser(lb)) => lb,
        other => panic!("应处于本地浏览器：{other:?}"),
    }
}

// ---- 1. 本地浏览器（导航 / 过滤 / 路径 / 隐藏 / 符号链接 / 鼠标） ----------

#[test]
fn local_browser_navigation_filter_hidden_path_and_symlink() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("sub")).unwrap();
    std::fs::write(dir.path().join("alpha.txt"), b"alpha").unwrap();
    std::fs::write(dir.path().join("beta.log"), b"beta").unwrap();
    std::fs::write(dir.path().join(".hidden"), b"h").unwrap();
    std::fs::write(dir.path().join("sub/inner.txt"), b"inner").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(dir.path().join("alpha.txt"), dir.path().join("link.txt")).unwrap();

    let mut app = browser_app(dir.path());
    {
        let lb = browser_state(&mut app);
        assert_eq!(lb.remote_dir, "/remote/work");
        let names: Vec<&str> = lb.entries.iter().map(|e| e.name.as_str()).collect();
        assert!(names.contains(&"sub") && names.contains(&"alpha.txt") && names.contains(&"beta.log"));
        assert!(!names.contains(&".hidden"), "默认隐藏点文件：{names:?}");
        assert!(!lb.entries.iter().any(|e| e.name == "link.txt" && e.is_dir), "符号链接不当作目录");
    }
    let all = text(&mut app, 120, 30);
    assert!(all.contains("选择本地文件"), "{all}");
    assert!(all.contains("alpha.txt") && all.contains("sub"), "{all}");
    assert!(!all.contains(".hidden"), "{all}");

    // j/k/g/G 在排序后的可见条目间移动（目录在前）。
    let first_dir = browser_state(&mut app).entries[0].is_dir;
    assert!(first_dir);
    press(&mut app, KeyCode::Char('G'));
    let last = browser_state(&mut app).entries.len() - 1;
    assert_eq!(browser_state(&mut app).selected, last);
    press(&mut app, KeyCode::Char('g'));
    assert_eq!(browser_state(&mut app).selected, 0);
    press(&mut app, KeyCode::Down);
    assert_eq!(browser_state(&mut app).selected, 1);
    press(&mut app, KeyCode::Up);
    assert_eq!(browser_state(&mut app).selected, 0);

    // h 切换隐藏文件并保持原选中项（若存在）。
    press(&mut app, KeyCode::Char('h'));
    assert!(browser_state(&mut app).show_hidden);
    assert!(browser_state(&mut app).entries.iter().any(|e| e.name == ".hidden"));
    press(&mut app, KeyCode::Char('h'));
    assert!(!browser_state(&mut app).show_hidden);
    assert!(!browser_state(&mut app).entries.iter().any(|e| e.name == ".hidden"));

    // / 过滤：输入进入过滤框，Enter 确认保留过滤，导航只在可见项间移动。
    press(&mut app, KeyCode::Char('/'));
    assert!(browser_state(&mut app).filter.active);
    type_str(&mut app, "alp");
    let visible: Vec<String> = browser_state(&mut app)
        .filtered_indices()
        .iter()
        .map(|&i| browser_state(&mut app).entries[i].name.clone())
        .collect();
    assert_eq!(visible, vec!["alpha.txt"]);
    press(&mut app, KeyCode::Enter);
    assert!(!browser_state(&mut app).filter.active);
    let filtered = text(&mut app, 120, 30);
    assert!(filtered.contains("过滤: alp (1/4)"), "应显示过滤计数（含符号链接共 4 项）：\n{filtered}");
    assert!(filtered.contains("alpha.txt") && !filtered.contains("beta.log"), "{filtered}");
    // Esc 清除过滤。
    press(&mut app, KeyCode::Char('/'));
    press(&mut app, KeyCode::Esc);
    assert!(browser_state(&mut app).filter.query.is_empty());
    assert!(!browser_state(&mut app).filter.active);

    // p 输入绝对路径进入目录；再 Backspace 返回上级。
    press(&mut app, KeyCode::Char('p'));
    assert!(browser_state(&mut app).path_editing);
    browser_state(&mut app).path_input = dir.path().join("sub").display().to_string();
    press(&mut app, KeyCode::Enter);
    assert_eq!(browser_state(&mut app).cwd, dir.path().join("sub"));
    assert!(browser_state(&mut app).entries.iter().any(|e| e.name == "inner.txt"));
    press(&mut app, KeyCode::Backspace);
    assert_eq!(browser_state(&mut app).cwd, dir.path());
    // 路径输入错误保留提示；Esc 取消编辑。
    press(&mut app, KeyCode::Char('p'));
    browser_state(&mut app).path_input = dir.path().join("no-such").display().to_string();
    press(&mut app, KeyCode::Enter);
    assert!(browser_state(&mut app).error.as_deref().unwrap_or("").contains("路径不存在"));
    assert!(!browser_state(&mut app).path_editing);

    // 符号链接：Enter / Space 均提示不跟随且不产生 Action。
    #[cfg(unix)]
    {
        let pos = browser_state(&mut app).entries.iter().position(|e| e.name == "link.txt").unwrap();
        browser_state(&mut app).selected = pos;
        let actions = press(&mut app, KeyCode::Enter);
        assert!(actions.is_empty(), "{actions:?}");
        assert!(browser_state(&mut app).error.as_deref().unwrap_or("").contains("不跟随符号链接"));
        let actions = press(&mut app, KeyCode::Char(' '));
        assert!(actions.is_empty(), "{actions:?}");
    }

    // 文件 Enter 产生 UploadLocalPath；目录 Enter 进入目录；目录 Space 递归上传。
    let file_pos = browser_state(&mut app).entries.iter().position(|e| e.name == "alpha.txt").unwrap();
    browser_state(&mut app).selected = file_pos;
    let actions = press(&mut app, KeyCode::Enter);
    assert!(matches!(
        actions.as_slice(),
        [Action::UploadLocalPath { session: 7, local }] if local == &dir.path().join("alpha.txt")
    ));
    assert!(app.modal.is_none(), "选择上传文件后浏览器关闭");
    // 重新打开：目录 Space 递归上传（同样关闭浏览器）。
    app.open_local_browser(7);
    press(&mut app, KeyCode::Char('g'));
    assert!(browser_state(&mut app).entries[0].is_dir);
    let dir_path = browser_state(&mut app).entries[0].path.clone();
    let actions = press(&mut app, KeyCode::Char(' '));
    assert!(matches!(
        actions.as_slice(),
        [Action::UploadLocalPath { session: 7, local }] if local == &dir_path
    ));
    assert!(app.modal.is_none());
    // 重新打开：目录 Enter 进入目录。
    app.open_local_browser(7);
    press(&mut app, KeyCode::Char('g'));
    let actions = press(&mut app, KeyCode::Enter);
    assert!(actions.is_empty());
    assert_eq!(browser_state(&mut app).cwd, dir_path);
}

#[test]
fn local_browser_mouse_rows_double_click_path_and_buttons() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("folder")).unwrap();
    std::fs::write(dir.path().join("file.txt"), b"x").unwrap();
    std::fs::write(dir.path().join("zzz.txt"), b"z").unwrap();
    std::fs::write(dir.path().join(".dot"), b"d").unwrap();

    let mut app = browser_app(dir.path());
    app.double_click_window = Duration::from_secs(10);
    let _ = render(&mut app, 120, 30);
    // 第 0 行是路径栏（哨兵 usize::MAX），点击进入路径编辑。
    let path_row = modal_row(&app, usize::MAX).expect("路径栏应记录可点击行");
    let actions = click_rect(&mut app, path_row);
    assert!(actions.is_empty());
    assert!(browser_state(&mut app).path_editing);
    let editing = text(&mut app, 120, 30);
    assert!(editing.contains("路径编辑中") || editing.contains("路径:"), "{editing}");

    // 点击「取消编辑」按钮退出路径编辑。
    let cancel_edit = modal_button(&app, ModalButton::Parent);
    click_rect(&mut app, cancel_edit);
    assert!(!browser_state(&mut app).path_editing);

    // 单击第一行选中；双击目录进入。
    let _ = render(&mut app, 120, 30);
    let first_idx = browser_state(&mut app).selected;
    assert!(browser_state(&mut app).entries[first_idx].is_dir);
    let folder_row = modal_row(&app, first_idx).expect("目录行");
    let actions = click_rect(&mut app, folder_row);
    assert!(actions.is_empty());
    assert_eq!(browser_state(&mut app).selected, first_idx);
    let _ = render(&mut app, 120, 30);
    let folder_row = modal_row(&app, first_idx).expect("目录行");
    let actions = click_rect(&mut app, folder_row);
    assert!(actions.is_empty());
    assert_eq!(browser_state(&mut app).cwd, dir.path().join("folder"));

    // 上级按钮返回。
    let _ = render(&mut app, 120, 30);
    let parent = modal_button(&app, ModalButton::Parent);
    click_rect(&mut app, parent);
    assert_eq!(browser_state(&mut app).cwd, dir.path());

    // 隐藏文件按钮切换。
    let _ = render(&mut app, 120, 30);
    let toggle = modal_button(&app, ModalButton::ToggleHidden);
    click_rect(&mut app, toggle);
    assert!(browser_state(&mut app).show_hidden);
    assert!(browser_state(&mut app).entries.iter().any(|e| e.name == ".dot"));

    // 双击文件产生 UploadLocalPath 并关闭浏览器。
    let _ = render(&mut app, 120, 30);
    let file_pos = browser_state(&mut app).entries.iter().position(|e| e.name == "file.txt").unwrap();
    let row = modal_row(&app, file_pos).expect("文件行");
    click_rect(&mut app, row);
    let _ = render(&mut app, 120, 30);
    let row = modal_row(&app, file_pos).expect("文件行");
    let actions = click_rect(&mut app, row);
    assert!(matches!(
        actions.as_slice(),
        [Action::UploadLocalPath { session: 7, local }] if local == &dir.path().join("file.txt")
    ));
    assert!(app.modal.is_none(), "双击上传后浏览器关闭");

    // 重新打开：空格/点击「上传」按钮上传当前选中项；取消按钮关闭。
    app.open_local_browser(7);
    let _ = render(&mut app, 120, 30);
    let upload = modal_button(&app, ModalButton::Confirm);
    let actions = click_rect(&mut app, upload);
    assert!(matches!(actions.as_slice(), [Action::UploadLocalPath { session: 7, .. }]));
    app.open_local_browser(7);
    let _ = render(&mut app, 120, 30);
    let cancel = modal_button(&app, ModalButton::Cancel);
    let actions = click_rect(&mut app, cancel);
    assert!(actions.is_empty());
    assert!(app.modal.is_none());
}

#[test]
fn local_browser_scrolling_maps_visible_rows_to_original_indices() {
    let dir = tempfile::tempdir().unwrap();
    for i in 0..20 {
        // 文件名补零，按字典序即 00..19。
        std::fs::write(dir.path().join(format!("f{i:02}.txt")), b"x").unwrap();
    }
    let mut app = browser_app(dir.path());
    let _ = render(&mut app, 110, 28);
    let total = browser_state(&mut app).entries.len();
    assert_eq!(total, 20);
    let visible_rows: Vec<usize> = app
        .layout
        .modal
        .as_ref()
        .unwrap()
        .rows
        .iter()
        .map(|(_, i)| *i)
        .filter(|&i| i != usize::MAX)
        .collect();
    assert_eq!(visible_rows, (0..8).collect::<Vec<_>>(), "首次只映射前 8 行可见条目");
    let title = text(&mut app, 110, 28);
    assert!(title.contains("[1/20]"), "标题应显示位置/总数：\n{title}");

    // 移动到末尾：窗口滚动，标题与可见行映射跟随。
    press(&mut app, KeyCode::Char('G'));
    assert_eq!(browser_state(&mut app).selected, 19);
    let _ = render(&mut app, 110, 28);
    let visible_rows: Vec<usize> = app
        .layout
        .modal
        .as_ref()
        .unwrap()
        .rows
        .iter()
        .map(|(_, i)| *i)
        .filter(|&i| i != usize::MAX)
        .collect();
    assert_eq!(visible_rows, (12..20).collect::<Vec<_>>());
    let title = text(&mut app, 110, 28);
    assert!(title.contains("[20/20]"), "{title}");

    // 点击窗口首行映射到原始下标 12。
    let first = modal_row(&app, 12).expect("滚动后首行应是 12");
    let actions = click_rect(&mut app, first);
    assert!(actions.is_empty());
    assert_eq!(browser_state(&mut app).selected, 12, "鼠标应按可见行映射回原始条目");
}

#[test]
fn local_browser_missing_download_dir_falls_back_to_home_with_notice() {
    let mut cfg = AppConfig::default();
    cfg.general.download_dir = "/definitely/not/a/real/wtui-download-dir".into();
    let mut app = App::new(cfg, None);
    app.sftp_runtimes.insert(7, SftpRuntime::for_test(7, "/remote/work", Vec::new()));
    app.open_local_browser(7);
    let lb = browser_state(&mut app);
    assert!(lb.notice.as_deref().unwrap_or("").contains("不存在，已回退到主目录"), "{:?}", lb.notice);
    if let Some(home) = dirs::home_dir() {
        assert_eq!(lb.cwd, home, "缺失下载目录应回退到 HOME");
    }
    let rendered = text(&mut app, 120, 30);
    assert!(rendered.contains("提示："), "UI 应显示回退提示：\n{rendered}");
}

// ---- 2. 覆盖确认弹窗（键盘 / 鼠标 / 切换/关闭取消） ------------------------

fn overwrite_app(msg: &str, files: Vec<String>) -> App {
    let mut app = app_with_runtime(vec![]);
    app.overwrite_pending =
        Some(OverwritePending::Rename { session: 7, old: "/home/user/a".into(), new: "/home/user/b".into() });
    app.modal = Some(Modal::OverwriteConfirm(OverwriteConfirmModal {
        session: 7,
        count: files.len(),
        files,
        message: msg.to_string(),
    }));
    app
}

#[test]
fn overwrite_confirm_keys_and_buttons_render_and_emit_choices() {
    let cases: [(KeyCode, OverwriteChoice, &str); 7] = [
        (KeyCode::Enter, OverwriteChoice::Overwrite, "y"),
        (KeyCode::Char('y'), OverwriteChoice::Overwrite, "y2"),
        (KeyCode::Char('a'), OverwriteChoice::OverwriteAll, "a"),
        (KeyCode::Char('s'), OverwriteChoice::SkipAll, "s"),
        (KeyCode::Char('p'), OverwriteChoice::Skip, "p"),
        (KeyCode::Esc, OverwriteChoice::Cancel, "esc"),
        (KeyCode::Char('n'), OverwriteChoice::Cancel, "n"),
    ];
    for (code, expected, _tag) in cases {
        let mut app =
            overwrite_app("覆盖 3 个已存在文件？", vec!["/a/x".into(), "/a/y".into(), "/a/z".into()]);
        let rendered = text(&mut app, 120, 30);
        assert!(rendered.contains("覆盖 3 个已存在文件？"), "{rendered}");
        assert!(rendered.contains("/a/x") && rendered.contains("/a/z"), "{rendered}");
        let actions = app.handle_key(key(code));
        assert!(
            matches!(actions.as_slice(), [Action::ResolveOverwrite { session: 7, choice }] if *choice == expected),
            "键 {code:?} → {actions:?}"
        );
        assert!(app.modal.is_none(), "选择后弹窗关闭");
    }

    // 鼠标按钮：覆盖 / 全部覆盖 / 跳过 / 全部跳过 / 取消。
    let button_cases = [
        (ModalButton::Confirm, OverwriteChoice::Overwrite),
        (ModalButton::OverwriteAll, OverwriteChoice::OverwriteAll),
        (ModalButton::Skip, OverwriteChoice::Skip),
        (ModalButton::SkipAll, OverwriteChoice::SkipAll),
        (ModalButton::Cancel, OverwriteChoice::Cancel),
    ];
    for (btn, expected) in button_cases {
        let mut app = overwrite_app("覆盖 2 个已存在文件？", vec!["/a/x".into(), "/a/y".into()]);
        let _ = render(&mut app, 120, 30);
        let rect = modal_button(&app, btn);
        let actions = click_rect(&mut app, rect);
        assert!(
            matches!(actions.as_slice(), [Action::ResolveOverwrite { session: 7, choice }] if *choice == expected),
            "按钮 {btn:?} → {actions:?}"
        );
    }
}

#[test]
fn overwrite_confirm_cancelled_on_session_switch_and_close() {
    // 两条会话记录，当前活动 0。
    let mut app = App::new(AppConfig::default(), None);
    let id1 = app.create_session_record(HostConfig::new("h1", "alpha", "1.1.1.1"));
    let id2 = app.create_session_record(HostConfig::new("h2", "beta", "2.2.2.2"));
    app.active = Some(0);
    app.sftp_visible = true;
    app.sftp_runtimes.insert(id1, SftpRuntime::for_test(id1, "/home/a", Vec::new()));
    app.sftp_runtimes.insert(id2, SftpRuntime::for_test(id2, "/home/b", Vec::new()));
    app.overwrite_pending =
        Some(OverwritePending::Rename { session: id1, old: "/home/a/x".into(), new: "/home/a/y".into() });
    app.modal = Some(Modal::OverwriteConfirm(OverwriteConfirmModal {
        session: id1,
        count: 1,
        files: vec!["/home/a/y".into()],
        message: "目标已存在，是否覆盖？".into(),
    }));
    // 切换会话：取消当前确认与该任务，但保留两个 runtime。
    let _ = app.activate_session_index(1);
    assert!(app.modal.is_none(), "切换会话应关闭覆盖确认");
    assert!(app.overwrite_pending.is_none(), "切换会话应清除待确认任务");
    assert!(app.sftp_runtimes.contains_key(&id1) && app.sftp_runtimes.contains_key(&id2));
    assert!(app.status.as_ref().is_some_and(|s| s.text.contains("已取消")), "{:?}", app.status);

    // 关闭会话：取消确认并移除该会话 runtime。
    app.active = Some(0);
    app.overwrite_pending =
        Some(OverwritePending::Rename { session: id1, old: "/home/a/x".into(), new: "/home/a/y".into() });
    app.modal = Some(Modal::OverwriteConfirm(OverwriteConfirmModal {
        session: id1,
        count: 1,
        files: vec!["/home/a/y".into()],
        message: "目标已存在，是否覆盖？".into(),
    }));
    app.remove_session_record(id1);
    assert!(app.modal.is_none());
    assert!(app.overwrite_pending.is_none());
    assert!(!app.sftp_runtimes.contains_key(&id1));
}

// ---- 3. 进度显示 / Esc 取消 / generation / 运行时切换 ---------------------

fn fake_active(
    task_id: u64,
    direction: windterm_tui::transfer::TransferDirection,
) -> windterm_tui::app::ActiveTransfer {
    use std::sync::Arc;
    let (cancel_tx, _cancel_rx) = tokio::sync::watch::channel(false);
    let join = tokio::spawn(async { tokio::time::sleep(Duration::from_secs(60)).await });
    let (_done_tx, done_rx) = tokio::sync::oneshot::channel();
    windterm_tui::app::ActiveTransfer {
        task_id,
        direction,
        file_name: "big.bin".into(),
        done: 512,
        total: 2048,
        file_index: 0,
        file_count: 2,
        cancel_tx,
        join,
        temp: Arc::new(windterm_tui::transfer::TempTracker::default()),
        done_rx: Some(done_rx),
    }
}

#[tokio::test]
async fn sftp_progress_footer_and_esc_cancel_only_when_active_transfer() {
    use windterm_tui::transfer::TransferDirection;
    let mut app = app_with_runtime(vec![entry("big.bin", false, 2048), entry("b.txt", false, 1)]);
    app.focus = Focus::Sftp;
    app.sftp_runtimes.get_mut(&7).unwrap().active = Some(fake_active(9, TransferDirection::Download));
    app.sftp_runtimes.get_mut(&7).unwrap().active.as_mut().unwrap().cancel_tx = {
        let (tx, _rx) = tokio::sync::watch::channel(false);
        tx
    };

    let rendered = text(&mut app, 120, 30);
    assert!(rendered.contains("↓ 下载 big.bin [1/2] 512/2048 字节（25%）"), "缺少进度信息：\n{rendered}");
    assert!(rendered.contains("Esc 取消"), "进度行应提示 Esc 取消：\n{rendered}");
    assert!(rendered.contains("[1/2]"), "标题应包含选中位置/总数：\n{rendered}");

    // SFTP 焦点 + 活动传输：Esc 生成 SftpCancelTransfer，不发送 raw ESC。
    let actions = app.handle_key(key(KeyCode::Esc));
    assert!(
        matches!(actions.as_slice(), [Action::SftpCancelTransfer { session: 7 }]),
        "应取消传输而非发送 ESC：{actions:?}"
    );

    // 无活动传输时 Esc 不再生成取消动作（保持原有 raw ESC 路径）。
    app.sftp_runtimes.get_mut(&7).unwrap().active = None;
    let actions = app.handle_key(key(KeyCode::Esc));
    assert!(!actions.iter().any(|a| matches!(a, Action::SftpCancelTransfer { .. })), "{actions:?}");

    // 终端模式 Esc 行为不变：仅切回命令模式，不取消也不发送。
    app.sftp_runtimes.get_mut(&7).unwrap().active = Some(fake_active(10, TransferDirection::Upload));
    app.mode = Mode::Terminal;
    let actions = app.handle_key(key(KeyCode::Esc));
    assert!(actions.is_empty(), "终端模式 Esc 不取消传输：{actions:?}");
    assert_eq!(app.mode, Mode::Command);
    assert!(app.active_sftp().unwrap().active.is_some());

    // 扫描中 / 等待覆盖确认时的底部文本。
    {
        let rt = app.sftp_runtimes.get_mut(&7).unwrap();
        rt.active = None;
        rt.scanning = true;
        assert_eq!(rt.progress_text().as_deref(), Some("正在扫描传输目标…"));
        rt.scanning = false;
        rt.pending_plan = Some(windterm_tui::app::PreparedTransfer {
            job: windterm_tui::transfer::TransferJob {
                id: 1,
                session_id: 7,
                kind: windterm_tui::transfer::TransferJobKind::Upload {
                    local: PathBuf::from("/tmp/x"),
                    remote_dir: "/home/user".into(),
                },
            },
            plan: windterm_tui::transfer::FilePlan::default(),
            conflicts: vec![],
        });
        let rendered = text(&mut app, 120, 30);
        assert!(rendered.contains("等待覆盖确认"), "等待覆盖确认应有提示：\n{rendered}");
        let rt = app.sftp_runtimes.get_mut(&7).unwrap();
        if let Some(active) = rt.active.take() {
            active.join.abort();
        }
    }
}

#[test]
fn sftp_runtime_generation_drops_stale_events_and_syncs_busy() {
    let mut app = app_with_runtime(vec![entry("old.txt", false, 1)]);
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    {
        let rt = app.sftp_runtimes.get_mut(&7).unwrap();
        rt.generation = 5;
        rt.pending_ops = 1;
        rt.sync_busy();
        assert!(rt.busy);
    }
    // 旧 generation 的列表/失败/操作事件都必须被丢弃，不能覆盖新状态或清 busy。
    let stale_events = vec![
        SftpEvent::Listed {
            session: 7,
            generation: 4,
            cwd: "/stale".into(),
            entries: vec![entry("stale.txt", false, 1)],
            notice: None,
        },
        SftpEvent::ListFailed { session: 7, generation: 4, message: "stale".into() },
        SftpEvent::OperationDone { session: 7, generation: 4, message: "stale".into(), refresh: false },
        SftpEvent::OperationFailed { session: 7, generation: 4, message: "stale".into() },
    ];
    let fut = async {
        for ev in stale_events {
            app.handle_sftp_event(ev, &tx).await;
        }
    };
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(fut);
    let rt = app.active_sftp().unwrap();
    assert_eq!(rt.cwd, "/home/user");
    assert_eq!(rt.entries.len(), 1);
    assert_eq!(rt.entries[0].name, "old.txt");
    assert_eq!(rt.pending_ops, 1, "旧事件不得递减新 generation 的 pending_ops");
    assert!(rt.busy);

    // 当前 generation 的 Listed 正常应用并重置 busy。
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
        app.handle_sftp_event(
            SftpEvent::Listed {
                session: 7,
                generation: 5,
                cwd: "/new".into(),
                entries: vec![entry("new.txt", false, 2)],
                notice: Some("提示".into()),
            },
            &tx,
        )
        .await;
    });
    let rt = app.active_sftp().unwrap();
    assert_eq!(rt.cwd, "/new");
    assert_eq!(rt.entries[0].name, "new.txt");
    assert_eq!(rt.pending_ops, 0);
    assert!(!rt.busy);
    assert_eq!(rt.message.as_deref(), Some("提示"));
}

#[test]
fn switching_sessions_preserves_per_session_sftp_state_and_filter() {
    let mut app = App::new(AppConfig::default(), None);
    let id1 = app.create_session_record(HostConfig::new("h1", "alpha", "1.1.1.1"));
    let id2 = app.create_session_record(HostConfig::new("h2", "beta", "2.2.2.2"));
    app.active = Some(0);
    app.sftp_visible = true;
    let mut rt1 = SftpRuntime::for_test(id1, "/home/a", vec![entry("a1", false, 1), entry("a2", false, 2)]);
    rt1.selected = 1;
    rt1.filter.query = "a".into();
    let rt2 = SftpRuntime::for_test(id2, "/home/b", vec![entry("b1", false, 3)]);
    app.sftp_runtimes.insert(id1, rt1);
    app.sftp_runtimes.insert(id2, rt2);
    assert_eq!(app.active_sftp().unwrap().cwd, "/home/a");

    // 切到会话 2：两套 runtime 都保留，活动运行时切到 b。
    let _ = app.activate_session_index(1);
    assert!(app.sftp_runtimes.contains_key(&id1));
    assert_eq!(app.active_sftp().unwrap().cwd, "/home/b");
    assert_eq!(app.active_sftp().unwrap().entries[0].name, "b1");

    // 在会话 2 做过滤/选择，再切回会话 1：各自状态互不影响。
    app.focus = Focus::Sftp;
    app.handle_key(ch('/'));
    type_str(&mut app, "b");
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(app.sftp_runtimes[&id2].filter.query, "b");
    let _ = app.activate_session_index(0);
    let rt1 = &app.sftp_runtimes[&id1];
    assert_eq!(rt1.cwd, "/home/a");
    assert_eq!(rt1.selected, 1, "切回后保留原选中项");
    assert_eq!(rt1.filter.query, "a", "切回后保留原过滤条件");
    assert_eq!(app.sftp_runtimes[&id2].filter.query, "b", "另一会话过滤状态不受影响");
}

// ---- 4. 通用滚动窗口：凭据管理 / 凭据选择 / 跳板选择 / 转发主机选择 --------

#[test]
fn credential_manager_long_list_scrolls_and_mouse_maps_original_rows() {
    let mut app = App::new(AppConfig::default(), None);
    let entries: Vec<CredentialRow> = (0..25)
        .map(|i| CredentialRow {
            id: format!("id{i:02}"),
            name: format!("cred{i:02}"),
            username: format!("user{i:02}"),
            has_password: i % 2 == 0,
            has_key_passphrase: false,
            ref_count: i % 3,
        })
        .collect();
    app.modal = Some(Modal::CredentialManager(CredentialManagerModal {
        entries,
        selected: 0,
        error: None,
        delete_target: None,
        ..Default::default()
    }));
    let rendered = text(&mut app, 110, 30);
    assert!(rendered.contains("凭证管理 [1/25]"), "{rendered}");
    assert!(rendered.contains("cred00") && rendered.contains("cred07"), "{rendered}");
    assert!(!rendered.contains("cred08"), "窗口外条目不应显示：\n{rendered}");
    let rows: Vec<usize> = app.layout.modal.as_ref().unwrap().rows.iter().map(|(_, i)| *i).collect();
    assert_eq!(rows, (0..8).collect::<Vec<_>>());

    // 向下移动到第 10 项（下标 9）：窗口滚动，只显示对应 8 项。
    for _ in 0..9 {
        app.handle_key(key(KeyCode::Down));
    }
    assert_eq!(app.sftp_runtimes.len(), 0);
    let rendered = text(&mut app, 110, 30);
    assert!(rendered.contains("凭证管理 [10/25]"), "{rendered}");
    let rows: Vec<usize> = app.layout.modal.as_ref().unwrap().rows.iter().map(|(_, i)| *i).collect();
    assert_eq!(rows, (2..10).collect::<Vec<_>>());
    assert!(rendered.contains("cred09") && rendered.contains("cred02"), "{rendered}");
    assert!(!rendered.contains("cred01"), "{rendered}");

    // 点击首可见行（原始下标 2）应选中对应条目。
    let first = modal_row(&app, 2).expect("可见行应映射原始下标 2");
    let actions = click_rect(&mut app, first);
    assert!(actions.is_empty());
    match app.modal.as_ref() {
        Some(Modal::CredentialManager(m)) => assert_eq!(m.selected, 2),
        other => panic!("{other:?}"),
    }

    // G 跳到末尾，窗口偏移收敛到 17..25。
    app.handle_key(ch('G'));
    let rendered = text(&mut app, 110, 30);
    assert!(rendered.contains("凭证管理 [25/25]"), "{rendered}");
    let rows: Vec<usize> = app.layout.modal.as_ref().unwrap().rows.iter().map(|(_, i)| *i).collect();
    assert_eq!(rows, (17..25).collect::<Vec<_>>());
}

#[test]
fn credential_chooser_credentials_and_host_choosers_scroll_long_lists() {
    // 1) 凭据选择（CredentialsModal）25 项。
    let mut app = App::new(AppConfig::default(), None);
    let items: Vec<CredentialItem> = (0..25)
        .map(|i| CredentialItem {
            id: format!("id{i:02}"),
            label: format!("item{i:02}"),
            source: CredentialSource::Manual,
        })
        .collect();
    app.modal = Some(Modal::Credentials(windterm_tui::app::CredentialsModal {
        title: "选择密码".into(),
        items,
        selected: 24,
        target: CredentialTarget::ShellPrompt { session: 1 },
    }));
    let rendered = text(&mut app, 110, 30);
    assert!(rendered.contains("选择密码 [25/25]"), "{rendered}");
    assert!(rendered.contains("item24") && rendered.contains("item17"), "{rendered}");
    assert!(!rendered.contains("item16"), "{rendered}");
    let rows: Vec<usize> = app.layout.modal.as_ref().unwrap().rows.iter().map(|(_, i)| *i).collect();
    assert_eq!(rows, (17..25).collect::<Vec<_>>());
    let first = modal_row(&app, 17).expect("17 可见");
    let actions = click_rect(&mut app, first);
    assert!(matches!(actions.as_slice(), [Action::PickCredential { item, .. }] if item.id == "id17"));

    // 2) 主机编辑器里的凭证选择（CredentialChooserModal）12 项。
    let mut app = App::new(AppConfig::default(), None);
    let host = HostConfig::new("h1", "alpha", "10.0.0.1");
    let editor = HostEditorModal::for_existing(&host, None);
    let chooser_items: Vec<CredentialChooserItem> = (0..12)
        .map(|i| CredentialChooserItem {
            label: format!("choice{i:02}"),
            choice: CredentialChoice::Use(format!("id{i:02}")),
        })
        .collect();
    app.modal = Some(Modal::CredentialChooser(CredentialChooserModal {
        host_editor: Box::new(editor),
        items: chooser_items,
        selected: 11,
        proxy_mode: false,
    }));
    let rendered = text(&mut app, 110, 30);
    assert!(rendered.contains("选择凭证 [12/12]"), "{rendered}");
    assert!(rendered.contains("choice11") && rendered.contains("choice04"), "{rendered}");
    assert!(!rendered.contains("choice03"), "{rendered}");
    let rows: Vec<usize> = app.layout.modal.as_ref().unwrap().rows.iter().map(|(_, i)| *i).collect();
    assert_eq!(rows, (4..12).collect::<Vec<_>>());

    // 3) 跳板机选择（JumpChooserModal）12 项。
    let mut app = App::new(AppConfig::default(), None);
    let editor = HostEditorModal::for_existing(&host, None);
    let jump_items: Vec<JumpChooserItem> = (0..12)
        .map(|i| JumpChooserItem { label: format!("jump{i:02}"), host_id: Some(format!("h{i:02}")) })
        .collect();
    app.modal = Some(Modal::JumpChooser(JumpChooserModal {
        host_editor: Box::new(editor),
        items: jump_items,
        selected: 11,
    }));
    let rendered = text(&mut app, 110, 30);
    assert!(rendered.contains("选择跳板机 [12/12]"), "{rendered}");
    assert!(rendered.contains("jump11") && rendered.contains("jump04"), "{rendered}");
    assert!(!rendered.contains("jump03"), "{rendered}");

    // 4) 端口转发主机选择（ForwardHostChooserModal）12 台主机。
    let mut cfg = AppConfig::default();
    for i in 0..12 {
        cfg.hosts.push(HostConfig::new(format!("h{i:02}"), format!("host{i:02}"), "10.0.0.1"));
    }
    let mut app = App::new(cfg, None);
    let draft = ForwardDraft {
        id: String::new(),
        name: "r".into(),
        host_id: String::new(),
        kind: ForwardKind::Local,
        bind_addr: "127.0.0.1".into(),
        bind_port: "8080".into(),
        target_host: "127.0.0.1".into(),
        target_port: "80".into(),
        auto_start: false,
    };
    let editor = PortForwardEditorModal { draft, field: 1, editing: false, is_new: true, error: None };
    app.modal =
        Some(Modal::ForwardHostChooser(ForwardHostChooserModal { editor: Box::new(editor), selected: 11 }));
    let rendered = text(&mut app, 110, 30);
    assert!(rendered.contains("选择主机 [12/12]"), "{rendered}");
    assert!(rendered.contains("host11") && rendered.contains("host04"), "{rendered}");
    assert!(!rendered.contains("  host03"), "窗口外主机不应显示在弹窗中：\n{rendered}");
    let rows: Vec<usize> = app.layout.modal.as_ref().unwrap().rows.iter().map(|(_, i)| *i).collect();
    assert_eq!(rows, (4..12).collect::<Vec<_>>());
    let first = modal_row(&app, 4).expect("4 可见");
    let actions = click_rect(&mut app, first);
    assert!(actions.is_empty());
    match app.modal.as_ref() {
        Some(Modal::PortForwardEditor(e)) => assert_eq!(e.draft.host_id, "h04"),
        other => panic!("点击可见主机行应回到编辑器并选中 h04：{other:?}"),
    }
}

#[test]
fn sftp_panel_long_list_scrolls_and_mouse_maps_visible_rows() {
    let entries: Vec<SftpEntry> = (0..30)
        .map(|i| SftpEntry {
            name: format!("e{i:02}.bin"),
            path: format!("/home/user/e{i:02}.bin"),
            is_dir: false,
            size: 100,
            permissions: None,
        })
        .collect();
    let mut app = app_with_runtime(entries);
    app.focus = Focus::Sftp;
    let rendered = text(&mut app, 110, 26);
    assert!(rendered.contains("[1/30]"), "标题应显示位置/总数：\n{rendered}");
    let first_rows: Vec<usize> = app.layout.sftp_rows.iter().map(|(_, i)| *i).collect();
    assert_eq!(first_rows, (0..first_rows.len()).collect::<Vec<_>>());

    // 移动到末尾：可见窗口滚动，行映射仍指向原始下标。
    press(&mut app, KeyCode::Char('G'));
    assert_eq!(app.active_sftp().unwrap().selected, 29);
    let rendered = text(&mut app, 110, 26);
    assert!(rendered.contains("[30/30]"), "{rendered}");
    let rows = app.layout.sftp_rows.clone();
    let first_idx = rows[0].1;
    let last_idx = rows.last().unwrap().1;
    assert_eq!(last_idx, 29);
    assert!(first_idx > 0 && first_idx < 29, "窗口应滚动到末尾附近：{first_idx}");
    assert_eq!(rows.len(), 30 - first_idx);
    // 点击窗口首行选中其原始条目。
    let (c, r) = center(rows[0].0);
    let actions = app.handle_mouse(click(c, r));
    assert!(actions.is_empty());
    assert_eq!(app.active_sftp().unwrap().selected, first_idx);
}

#[tokio::test]
async fn transfer_failure_cancel_and_scan_failure_messages_are_retained_in_chinese() {
    let mut app = app_with_runtime(vec![entry("a.bin", false, 10)]);
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    {
        let rt = app.sftp_runtimes.get_mut(&7).unwrap();
        rt.generation = 2;
        rt.batch_policy = Some(BatchOverwrite::OverwriteAll);
        rt.active = Some(fake_active(3, TransferDirection::Upload));
        rt.sync_busy();
    }
    app.handle_sftp_event(
        SftpEvent::TransferFailed {
            session: 7,
            generation: 2,
            task_id: 3,
            message: "上传失败：无权限写入远程目录".into(),
        },
        &tx,
    )
    .await;
    {
        let rt = &app.sftp_runtimes[&7];
        assert_eq!(rt.message.as_deref(), Some("上传失败：无权限写入远程目录"));
        assert!(rt.active.is_none());
        assert!(!rt.busy, "失败后 busy 应复位");
        assert!(rt.batch_policy.is_none(), "队列空时批次覆盖策略应清空");
    }
    assert!(app.status.as_ref().is_some_and(|s| s.text.contains("上传失败：无权限写入远程目录")));
    assert!(matches!(app.status.as_ref().map(|s| s.kind), Some(windterm_tui::app::StatusKind::Error)));

    // 取消消息：中文保留并记录在面板消息与状态栏。
    {
        let rt = app.sftp_runtimes.get_mut(&7).unwrap();
        rt.active = Some(fake_active(4, TransferDirection::Download));
        rt.sync_busy();
    }
    app.handle_sftp_event(
        SftpEvent::TransferCancelled {
            session: 7,
            generation: 2,
            task_id: 4,
            message: "已取消下载：big.bin（完成 0/2 个文件）".into(),
        },
        &tx,
    )
    .await;
    {
        let rt = &app.sftp_runtimes[&7];
        assert_eq!(rt.message.as_deref(), Some("已取消下载：big.bin（完成 0/2 个文件）"));
        assert!(rt.active.is_none() && !rt.busy);
    }
    assert!(app.status.as_ref().is_some_and(|s| s.text.contains("已取消下载")));

    // 预扫描失败：保留可读错误并清空扫描状态。
    {
        let rt = app.sftp_runtimes.get_mut(&7).unwrap();
        rt.scanning = true;
        rt.scan_job = Some(TransferJob {
            id: 9,
            session_id: 7,
            kind: TransferJobKind::Upload {
                local: PathBuf::from("/tmp/nope"),
                remote_dir: "/home/user".into(),
            },
        });
        rt.sync_busy();
    }
    app.handle_sftp_event(
        SftpEvent::ScanFailed {
            session: 7,
            generation: 2,
            job_id: 9,
            message: "读取本地目录 /tmp/nope 失败：没有那个文件或目录".into(),
        },
        &tx,
    )
    .await;
    {
        let rt = &app.sftp_runtimes[&7];
        assert_eq!(rt.message.as_deref(), Some("读取本地目录 /tmp/nope 失败：没有那个文件或目录"));
        assert!(!rt.scanning && rt.scan_job.is_none() && !rt.busy);
    }
    let status = app.status.as_ref().unwrap();
    assert!(status.text.contains("传输失败：读取本地目录 /tmp/nope 失败"));
    assert!(matches!(status.kind, windterm_tui::app::StatusKind::Error));
}

#[test]
fn sidebar_long_host_list_scrolls_and_mouse_maps_visible_rows() {
    let mut cfg = AppConfig::default();
    let mut hosts = Vec::new();
    for i in 0..30 {
        hosts.push(HostConfig::new(format!("h{i:02}"), format!("srv{i:02}"), "10.0.0.1"));
    }
    cfg.hosts = hosts;
    let mut app = App::new(cfg, None);
    app.selected_host = 29;
    let rendered = text(&mut app, 100, 16);
    assert!(rendered.contains("主机 [30/30]"), "侧栏标题应显示位置/总数：\n{rendered}");
    let rows: Vec<usize> = app.layout.host_rows.iter().map(|(_, i)| *i).collect();
    assert_eq!(rows.len(), 11, "侧栏内部高度 11 行");
    assert_eq!(rows, (19..30).collect::<Vec<_>>(), "应显示末尾 11 台主机");
    assert!(rendered.contains("srv29") && rendered.contains("srv19"), "{rendered}");
    assert!(!rendered.contains("srv18"), "窗口外主机不应显示：\n{rendered}");
    // 点击首可见行映射回原始下标 19。
    let (c, r) = center(app.layout.host_rows[0].0);
    let actions = app.handle_mouse(click(c, r));
    assert!(actions.is_empty());
    assert_eq!(app.selected_host, 19);
}

#[test]
fn port_forward_long_list_scrolls_and_maps_visible_rows() {
    let mut app = App::new(AppConfig::default(), None);
    let rules: Vec<PortForwardRule> = (0..15)
        .map(|i| PortForwardRule {
            id: format!("r{i:02}"),
            name: format!("rule{i:02}"),
            host_id: "h1".into(),
            kind: ForwardKind::Local,
            bind_addr: "127.0.0.1".into(),
            bind_port: 8000 + i as u16,
            target_host: "127.0.0.1".into(),
            target_port: 80,
            auto_start: false,
        })
        .collect();
    app.forwards = ForwardsFile { rules };
    app.modal = Some(Modal::PortForward(PortForwardModal { selected: 14, error: None }));
    let rendered = text(&mut app, 110, 30);
    assert!(rendered.contains("端口转发管理 [15/15]"), "{rendered}");
    let rows: Vec<usize> = app.layout.modal.as_ref().unwrap().rows.iter().map(|(_, i)| *i).collect();
    assert_eq!(rows, (7..15).collect::<Vec<_>>());
    assert!(rendered.contains("rule14") && rendered.contains("rule07"), "{rendered}");
    assert!(!rendered.contains("rule06"), "{rendered}");
    let first = modal_row(&app, 7).expect("7 可见");
    let actions = click_rect(&mut app, first);
    assert!(actions.is_empty());
    match app.modal.as_ref() {
        Some(Modal::PortForward(m)) => assert_eq!(m.selected, 7),
        other => panic!("{other:?}"),
    }
}
