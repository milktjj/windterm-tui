//! windterm-tui 入口。
//!
//! 负责：命令行参数 → 配置/凭据加载 → 终端初始化 → 事件循环 → 动作执行。

use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use clap::Parser;
use crossterm::cursor::Show;
use crossterm::event::{
    DisableMouseCapture, EnableMouseCapture, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags,
    PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, supports_keyboard_enhancement, EnterAlternateScreen,
    LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::Rect;
use ratatui::Terminal;
use tokio::sync::mpsc;

use windterm_tui::app::{
    Action, App, AppEvent, ConfirmAction, CredentialSource, CredentialTarget, HostEditorModal, Modal,
    SftpEvent, StatusKind, TextInputModal, TextTarget,
};
use windterm_tui::cli::{self, Cli};
use windterm_tui::config::AppConfig;
use windterm_tui::forward::ForwardsFile;
use windterm_tui::prompt;
use windterm_tui::session::{SessionCreds, SessionId, SessionState};
use windterm_tui::ssh::{
    self, CancelHandle, ConnectOptions, ConnectRequest, CredentialAnswer, CredentialKind, CredentialRequest,
    Role, SshEvent,
};
use windterm_tui::ui;
use windterm_tui::vault::Vault;
use zeroize::Zeroizing;

/// kitty 渐进增强协议：消除转义歧义并把所有键上报为 CSI-u，以接收 Super 组合修饰。
const KEYBOARD_ENHANCEMENT_FLAGS: KeyboardEnhancementFlags =
    KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
        .union(KeyboardEnhancementFlags::REPORT_ALL_KEYS_AS_ESCAPE_CODES);

fn explicit_keyboard_protocol_env() -> bool {
    std::env::var("WTUI_KEYBOARD_PROTOCOL")
        .ok()
        .is_some_and(|value| matches!(value.trim().to_ascii_lowercase().as_str(), "kitty" | "kitty-enhanced"))
}

/// 仅在终端环境明确指向支持 kitty 协议的终端时发起探测，避免在普通终端/PTY 上等待查询超时。
fn terminal_env_suggests_keyboard_protocol(
    term: Option<&str>,
    term_program: Option<&str>,
    marker_present: bool,
) -> bool {
    if marker_present {
        return true;
    }
    [term, term_program].into_iter().flatten().any(|value| {
        let value = value.to_ascii_lowercase();
        value.contains("kitty")
            || value.contains("wezterm")
            || value.contains("ghostty")
            || value.contains("foot")
    })
}

fn current_terminal_env_suggests_keyboard_protocol() -> bool {
    let markers =
        ["KITTY_WINDOW_ID", "WEZTERM_EXECUTABLE", "WEZTERM_PANE", "GHOSTTY_RESOURCES_DIR", "FOOT_PID"];
    let marker_present = markers.iter().any(|key| std::env::var_os(key).is_some());
    let term = std::env::var("TERM").ok();
    let term_program = std::env::var("TERM_PROGRAM").ok();
    terminal_env_suggests_keyboard_protocol(term.as_deref(), term_program.as_deref(), marker_present)
}

fn should_attempt_keyboard_enhancement(probe_confirmed: bool, explicit_protocol: bool) -> bool {
    probe_confirmed || explicit_protocol
}

/// 向流写入一次 kitty 键盘协议 push；返回是否成功。测试中可用 `Vec<u8>` 覆盖成功/失败分支。
fn push_keyboard_enhancement<W: std::io::Write>(out: &mut W) -> bool {
    execute!(out, PushKeyboardEnhancementFlags(KEYBOARD_ENHANCEMENT_FLAGS)).is_ok()
}

/// 终端恢复命令序列：若已启用增强协议，必须先于离开 alternate screen 弹出协议栈。
fn write_terminal_restore_commands<W: std::io::Write>(
    out: &mut W,
    keyboard_protocol_pushed: bool,
) -> std::io::Result<()> {
    if keyboard_protocol_pushed {
        execute!(out, PopKeyboardEnhancementFlags)?;
    }
    execute!(out, LeaveAlternateScreen, DisableMouseCapture)
}

/// 正常退出与 panic 展开时的终端清场保护。
///
/// 只有实际 push 成功后才 pop；离开 alternate screen 之前先归还协议栈。
struct TerminalCleanupGuard {
    keyboard_protocol_pushed: bool,
    armed: bool,
}

impl TerminalCleanupGuard {
    fn new() -> Self {
        Self { keyboard_protocol_pushed: false, armed: true }
    }

    fn mark_keyboard_protocol_pushed(&mut self) {
        self.keyboard_protocol_pushed = true;
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TerminalCleanupGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        best_effort_restore_terminal(self.keyboard_protocol_pushed);
    }
}

fn best_effort_restore_terminal(keyboard_protocol_pushed: bool) {
    let mut stdout = std::io::stdout();
    let _ = write_terminal_restore_commands(&mut stdout, keyboard_protocol_pushed);
    let _ = execute!(stdout, Show);
    let _ = disable_raw_mode();
}

fn restore_terminal(
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    keyboard_protocol_pushed: bool,
) -> Result<()> {
    disable_raw_mode()?;
    write_terminal_restore_commands(terminal.backend_mut(), keyboard_protocol_pushed)?;
    terminal.show_cursor()?;
    Ok(())
}

fn main() -> std::process::ExitCode {
    let mut cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(e) => {
            use clap::error::ErrorKind;
            return match e.kind() {
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion => {
                    let _ = e.print();
                    std::process::ExitCode::SUCCESS
                }
                _ => {
                    eprintln!("wtui: 命令行参数错误：{}", e.to_string().trim());
                    std::process::ExitCode::from(cli::EXIT_LOCAL_ERROR)
                }
            };
        }
    };
    if cli.verbose {
        env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    }
    if let Some(command) = cli.command.take() {
        let code = cli::execute(&cli, command);
        return std::process::ExitCode::from(code);
    }
    match run_tui(&cli) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Error: {e:?}");
            std::process::ExitCode::FAILURE
        }
    }
}

/// 无子命令：运行现有 TUI。
fn run_tui(cli: &Cli) -> Result<()> {
    let paths = windterm_tui::resolve_paths(cli.config.as_deref(), cli.vault.as_deref())?;
    // GUI 在整个运行期长期持有配置目录写锁；冲突时中文报错退出。
    let _config_lock = windterm_tui::fsutil::ConfigRootLock::acquire(&paths.config_root)
        .map_err(|e| anyhow::anyhow!(e.to_string()))?;
    let cfg_path = paths.config.clone();
    let vault_file = paths.vault.clone();

    let config = AppConfig::load(&cfg_path)?;
    let vault = unlock_vault(&vault_file, cli.no_vault)?;
    let forwards = match ForwardsFile::load(&paths.forwards) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("{e}");
            ForwardsFile::default()
        }
    };

    let config_root = paths.config_root.clone();
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    runtime.block_on(run(config, vault, cfg_path, paths.forwards, forwards, config_root))
}

/// 解锁（或创建）凭据库。
fn unlock_vault(path: &std::path::Path, no_vault: bool) -> Result<Option<Vault>> {
    if no_vault {
        return Ok(None);
    }
    if Vault::exists(path) {
        for _ in 0..3 {
            match prompt::read_secret("主密码: ")? {
                Some(pw) => match Vault::open(path, &pw) {
                    Ok(v) => return Ok(Some(v)),
                    Err(e) => eprintln!("{e}"),
                },
                None => {
                    eprintln!("已跳过凭据库：本次不会使用已保存的密码。");
                    return Ok(None);
                }
            }
        }
        bail!("主密码错误次数过多，退出。");
    }
    match prompt::read_secret("设置主密码（直接回车表示不使用凭据库）: ")? {
        Some(pw) => Ok(Some(Vault::create(path, &pw)?)),
        None => {
            eprintln!("未启用凭据库：只能使用私钥认证或手动输入密码。");
            Ok(None)
        }
    }
}

/// 主循环。
async fn run(
    config: AppConfig,
    vault: Option<Vault>,
    cfg_path: PathBuf,
    forwards_path: PathBuf,
    forwards: ForwardsFile,
    config_root: PathBuf,
) -> Result<()> {
    let restore_workspace = config.general.restore_workspace != "off";
    let mut app = App::new(config, vault);
    app.set_config_path(cfg_path.clone());
    app.set_forwards(forwards, Some(forwards_path));

    // 启动直接恢复布局（不弹询问）；损坏文件已在加载时备份为 workspace.json.bak。
    if restore_workspace {
        match windterm_tui::persist::load_workspace_file(&config_root) {
            Ok(windterm_tui::persist::WorkspaceLoad::Missing) => {}
            Ok(windterm_tui::persist::WorkspaceLoad::Loaded(snapshot)) => {
                match windterm_tui::persist::restore_workspace_snapshot(&mut app, &snapshot, &config_root) {
                    Ok(n) if n > 0 => app.set_status(
                        format!("已恢复工作区：{n} 个待连接窗格（Enter/R 连接）"),
                        StatusKind::Info,
                    ),
                    Ok(_) => {}
                    Err(e) => app.set_status(format!("恢复工作区失败：{e}"), StatusKind::Error),
                }
            }
            Ok(windterm_tui::persist::WorkspaceLoad::Invalid { backup, reason }) => {
                app.set_status(
                    format!("工作区文件损坏（{reason}），已备份到 {} 并从头开始", backup.display()),
                    StatusKind::Error,
                );
            }
            Err(e) => app.set_status(format!("读取工作区文件失败：{e}"), StatusKind::Error),
        }
    }

    let (app_tx, mut app_rx) = mpsc::unbounded_channel::<AppEvent>();
    let (ssh_tx, mut ssh_rx) = mpsc::unbounded_channel::<SshEvent>();

    // 转发 SSH 事件。
    {
        let tx = app_tx.clone();
        tokio::spawn(async move {
            while let Some(ev) = ssh_rx.recv().await {
                if tx.send(AppEvent::Ssh(ev)).is_err() {
                    break;
                }
            }
        });
    }

    // 外部 SIGINT/SIGTERM：投递正常退出事件，确保工作区保存。
    #[cfg(unix)]
    {
        let signal_tx = app_tx.clone();
        tokio::spawn(async move {
            use tokio::signal::unix::{signal, SignalKind};
            let mut sigint = signal(SignalKind::interrupt()).ok();
            let mut sigterm = signal(SignalKind::terminate()).ok();
            tokio::select! {
                _ = async { match sigint.as_mut() { Some(s) => { s.recv().await; }, None => std::future::pending::<()>().await } } => {}
                _ = async { match sigterm.as_mut() { Some(s) => { s.recv().await; }, None => std::future::pending::<()>().await } } => {}
            }
            let _ = signal_tx.send(AppEvent::QuitSignal);
        });
    }

    // 恢复后可选安全自动连接（密码类仍由用户显式触发）；默认关闭。
    if app.config.general.restore_auto_connect {
        auto_connect_restored_panes(&mut app, &ssh_tx);
    }

    // 初始化终端；键盘协议探测必须在事件读取线程启动前完成，避免消费探测响应。
    let mut stdout = std::io::stdout();
    enable_raw_mode()?;
    let mut terminal_cleanup = TerminalCleanupGuard::new();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;
    terminal.hide_cursor()?;
    // 用真实终端尺寸初始化，避免第一帧尺寸不同步。
    if let Ok((w, h)) = crossterm::terminal::size() {
        app.term_size = (w, h);
    }

    // 仅在明确支持 kitty 协议的终端环境探测；普通终端不等待查询超时，直接安全回退 Alt。
    let explicit_protocol = explicit_keyboard_protocol_env();
    let should_probe = !explicit_protocol && current_terminal_env_suggests_keyboard_protocol();
    let probe_confirmed = should_probe && matches!(supports_keyboard_enhancement(), Ok(true));
    let should_push = should_attempt_keyboard_enhancement(probe_confirmed, explicit_protocol);
    let keyboard_protocol_pushed = should_push && push_keyboard_enhancement(terminal.backend_mut());
    if keyboard_protocol_pushed {
        terminal_cleanup.mark_keyboard_protocol_pushed();
    }
    app.set_keyboard_protocol_enabled((probe_confirmed || explicit_protocol) && keyboard_protocol_pushed);

    // 协议启用后再启动输入读取线程；crossterm 0.29 才能解析 CSI-u/Super 事件。
    {
        let tx = app_tx.clone();
        std::thread::spawn(move || {
            while let Ok(ev) = crossterm::event::read() {
                if tx.send(AppEvent::Input(ev)).is_err() {
                    break;
                }
            }
        });
    }

    let result =
        event_loop(&mut terminal, &mut app, &mut app_rx, &ssh_tx, &app_tx, &cfg_path, &config_root).await;
    // 正常退出/信号退出：无论本轮是否有待防抖改动，都保存最后一份工作区与回滚文本。
    if restore_workspace && result.is_ok() {
        if let Err(e) = windterm_tui::persist::save_workspace_state(&app, &config_root) {
            log::warn!("保存工作区失败：{e}");
        }
    }
    // 退出程序：停止全部转发监听并 best-effort 取消远端转发。
    app.stop_all_forwards().await;

    // 恢复终端：先归还键盘协议栈，再离开 alternate screen；失败时 guard 仍会补做清理。
    let restore_result = restore_terminal(&mut terminal, keyboard_protocol_pushed);
    if restore_result.is_ok() {
        terminal_cleanup.disarm();
    }
    restore_result?;
    result
}

/// 事件循环。
async fn event_loop(
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    app: &mut App,
    app_rx: &mut mpsc::UnboundedReceiver<AppEvent>,
    ssh_tx: &mpsc::UnboundedSender<SshEvent>,
    app_tx: &mpsc::UnboundedSender<AppEvent>,
    cfg_path: &std::path::Path,
    config_root: &std::path::Path,
) -> Result<()> {
    let persist_enabled = app.config.general.restore_workspace != "off";
    let mut last_snapshot = windterm_tui::persist::snapshot_from_app(app);
    let mut persist_dirty_since: Option<Instant> = None;
    loop {
        // 1. 等待事件（最多 60ms 一轮，保证界面刷新）。
        tokio::select! {
            ev = app_rx.recv() => {
                let Some(ev) = ev else { break };
                let actions = match ev {
                    AppEvent::Input(e) => app.handle_event(e),
                    AppEvent::Ssh(e) => handle_ssh_event(app, e, app_tx).await,
                    AppEvent::Sftp(e) => handle_sftp_event(app, e, app_tx).await,
                    AppEvent::ReconnectDue { session_id, attempt } => {
                        handle_reconnect_due(app, session_id, attempt, ssh_tx);
                        Vec::new()
                    }
                    AppEvent::AuthRetryNow { session_id } => {
                        retry_session_with_current_creds(app, session_id, ssh_tx);
                        Vec::new()
                    }
                    AppEvent::UrlOpenResult { url, result } => {
                        app.on_url_open_result(&url, result);
                        Vec::new()
                    }
                    AppEvent::QuitSignal => {
                        app.quit = true;
                        Vec::new()
                    }
                };
                for action in actions {
                    exec_action(app, action, ssh_tx, app_tx, cfg_path).await;
                }
            }
            _ = tokio::time::sleep(Duration::from_millis(60)) => {}
        }

        // 1.5 清理过期的临时状态消息（无需输入也会自动消失并重绘）。
        let now = Instant::now();
        app.expire_status(now);
        // R12：静默窗口到点后应用累计滚轮批次；每帧消费响铃标志。
        app.poll_wheel(now);
        app.poll_drag_autoscroll(now);
        app.poll_bell(now);
        app.check_auto_lock();
        app.poll_plaintext_verify();
        app.check_plaintext_timeout(now);
        app.show_next_credential_request();
        app.show_next_hostkey_confirm();

        // 2. 检测远端 shell 里的密码提示。
        if app.modal.is_none() && app.detect_password_prompt() {
            if let Some(session) = app.active_session().map(|r| r.id) {
                app.open_credential_picker(CredentialTarget::ShellPrompt { session }, "选择密码（远端提示）");
            }
        }

        // 3. 同步终端尺寸。
        sync_terminal_size(app).await;

        // 3.5 结构变化 ~500ms 防抖保存（崩溃保留上次成功写入的快照）。
        if persist_enabled {
            let current = windterm_tui::persist::snapshot_from_app(app);
            if current != last_snapshot {
                last_snapshot = current;
                persist_dirty_since = Some(Instant::now());
            }
            if persist_dirty_since.is_some_and(|since| {
                since.elapsed() >= Duration::from_millis(windterm_tui::persist::WORKSPACE_DEBOUNCE_MS)
            }) {
                if let Err(e) = windterm_tui::persist::save_workspace_state(app, config_root) {
                    app.set_status(format!("保存工作区失败：{e}"), StatusKind::Error);
                }
                persist_dirty_since = None;
            }
        }

        // 4. 绘制。
        terminal.draw(|f| ui::draw(f, app))?;

        if app.quit {
            app.clear_plaintext_render_state();
            break;
        }
    }
    Ok(())
}

/// 处理 SSH 后台事件。
async fn handle_ssh_event(
    app: &mut App,
    ev: SshEvent,
    app_tx: &mpsc::UnboundedSender<AppEvent>,
) -> Vec<Action> {
    match ev {
        SshEvent::HostKeyAccepted { session_id, attempt, role, host, port, fingerprint, verdict } => {
            if let Some(result) =
                app.on_host_key_accepted(session_id, attempt, role, &host, port, &fingerprint, verdict)
            {
                match result {
                    Ok(msg) => app.set_status(msg, StatusKind::Success),
                    Err(e) => app.set_status(e, StatusKind::Error),
                }
            }
            Vec::new()
        }
        SshEvent::Ready { session_id, attempt, session } => {
            let ready = app.on_ssh_ready(session_id, attempt, session);
            if ready {
                on_session_reconnected_hooks(app);
                app.restart_forwards_after_connect(session_id).await;
                let reload_sftp = app.take_reload_sftp_request(session_id);
                if reload_sftp && app.sftp_visible && app.active_session().is_some_and(|r| r.id == session_id)
                {
                    app.open_sftp_session(session_id, app_tx).await;
                }
            }
            Vec::new()
        }
        SshEvent::Output { session_id, attempt, data } => {
            app.on_ssh_output(session_id, attempt, &data);
            Vec::new()
        }
        SshEvent::CredentialRequest {
            request_id,
            session_id,
            attempt,
            role,
            host_label,
            kind,
            username_hint,
            reply,
        } => {
            app.enqueue_credential_request(CredentialRequest {
                request_id,
                session_id,
                attempt,
                role,
                host_label,
                kind,
                username_hint,
                reply,
            });
            Vec::new()
        }
        SshEvent::Disconnected { session_id, attempt, reason } => {
            let plan = app.on_ssh_disconnected(session_id, attempt, reason);
            // 会话断开：停止旧 SFTP runtime 并清理临时文件/传播取消；保留 cwd 供重连后恢复。
            app.stop_sftp_runtime(session_id).await;
            // 会话断开：停止关联转发；重连前在运行的规则保留待恢复标记。
            app.stop_forwards_for_session(session_id, true).await;
            if let Some(plan) = plan {
                let handle = spawn_reconnect_timer(plan.delay, plan.session_id, plan.attempt, app_tx);
                if let Some(rec) = app.record_by_id_mut(plan.session_id) {
                    rec.cancel = Some(handle.abort_handle());
                }
            }
            Vec::new()
        }
    }
}

/// 创建可取消的自动重连延迟定时任务；到点发送 `AppEvent::ReconnectDue`。
fn spawn_reconnect_timer(
    delay: Duration,
    session_id: SessionId,
    attempt: u32,
    app_tx: &mpsc::UnboundedSender<AppEvent>,
) -> tokio::task::JoinHandle<()> {
    let tx = app_tx.clone();
    tokio::spawn(async move {
        tokio::time::sleep(delay).await;
        let _ = tx.send(AppEvent::ReconnectDue { session_id, attempt });
    })
}

/// 自动重连延迟到点：确认记录仍处于 Reconnecting 且 attempt 未变后发起新连接尝试。
fn handle_reconnect_due(
    app: &mut App,
    session_id: SessionId,
    attempt: u32,
    ssh_tx: &mpsc::UnboundedSender<SshEvent>,
) {
    let Some(rec) = app.record_by_id_mut(session_id) else { return };
    if rec.state != SessionState::Reconnecting || rec.attempt != attempt || rec.user_closed {
        return;
    }
    rec.cancel = None;
    rec.begin_auto_reconnect_connect();
    let host = rec.host.clone();
    let jump_host = rec.jump_host.clone();
    let creds = rec.creds.clone();
    app.set_status(format!("正在重连 {} ...（第 {} 次）", host.target(), attempt), StatusKind::Info);
    spawn_connect_task(app, session_id, attempt, host, jump_host, creds, ssh_tx);
}

/// 重连成功后的扩展钩子（R4 端口转发 `auto_start` 重启在此接入）。
fn on_session_reconnected_hooks(_app: &mut App) {
    // 阶段 1 尚无转发引擎；保留与 R2 约定的重连恢复钩子。
}

/// 处理 SFTP 后台事件（交给 App 做 generation 校验、队列推进与状态更新）。
async fn handle_sftp_event(
    app: &mut App,
    ev: SftpEvent,
    app_tx: &mpsc::UnboundedSender<AppEvent>,
) -> Vec<Action> {
    app.handle_sftp_event(ev, app_tx).await;
    Vec::new()
}

/// 同步终端尺寸并通知远端。
async fn sync_terminal_size(app: &mut App) {
    // 以真实终端尺寸为准（PTY / 终端窗口变化都会反映在这里）。
    if let Ok((w, h)) = crossterm::terminal::size() {
        app.term_size = (w, h);
    }
    let (w, h) = app.term_size;
    if w == 0 || h == 0 {
        return;
    }
    let layout = ui::compute_layout(Rect::new(0, 0, w, h), app);
    let cols = layout.terminal.width;
    let rows = layout.terminal.height;
    if cols == 0 || rows == 0 {
        return;
    }
    let multi = layout.pane_rects.len() > 1;
    let pane_sizes: std::collections::HashMap<SessionId, (u16, u16)> = app
        .sessions
        .iter()
        .filter_map(|rec| {
            let pane = app.pane_for_session(rec.id)?;
            let rect = layout.pane_rects.iter().find(|(p, _)| *p == pane).map(|(_, r)| *r)?;
            let size = if multi {
                (rect.width.saturating_sub(2).max(2), rect.height.saturating_sub(2).max(1))
            } else {
                (cols, rows)
            };
            Some((rec.id, size))
        })
        .collect();
    let mut changed: Vec<(SessionId, u16, u16)> = Vec::new();
    for rec in &mut app.sessions {
        let (c, r) = pane_sizes.get(&rec.id).copied().unwrap_or((cols, rows));
        if rec.term.size() != (c, r) {
            rec.term.resize(c, r);
            if rec.is_connected() {
                changed.push((rec.id, c, r));
            }
        }
    }
    for (id, c, r) in changed {
        if let Some(rec) = app.record_by_id(id) {
            if let Some(live) = rec.live() {
                let _ = live.resize(c, r).await;
            }
        }
    }
}

/// 执行动作。
async fn exec_action(
    app: &mut App,
    action: Action,
    ssh_tx: &mpsc::UnboundedSender<SshEvent>,
    app_tx: &mpsc::UnboundedSender<AppEvent>,
    cfg_path: &std::path::Path,
) {
    match action {
        Action::None | Action::ResizeAll { .. } => {}
        Action::SendInput { session, bytes } => {
            if let Some(rec) = app.record_by_id(session) {
                if rec.is_connected() {
                    if let Some(live) = rec.live() {
                        let _ = live.send(&bytes).await;
                    }
                }
            }
        }
        Action::Connect { host_id, password } => {
            do_connect(app, &host_id, password, ssh_tx);
        }
        Action::ConfirmLoginCredential { origin, credential_id } => {
            start_connect_flow(app, origin, credential_id, None, ssh_tx);
        }
        Action::RetrySessionNow { session_id } => {
            retry_session_with_current_creds(app, session_id, ssh_tx);
        }
        Action::ClosePane { pane, session } => {
            if let Some(session) = session {
                close_session_by_id(app, session).await;
            }
            if app.workspace_id_for_pane(pane).is_some() {
                app.remove_pane_record(pane);
            }
        }
        Action::CloseTab { panes, sessions } => {
            close_tab_now(app, panes, sessions).await;
        }
        Action::Disconnect => {
            disconnect_active(app).await;
        }
        Action::CloseSession { session } => {
            close_session_by_id(app, session).await;
        }
        Action::Reconnect => {
            reconnect_active(app, ssh_tx).await;
        }
        Action::ReconnectTrusted { session } => {
            if let Some(rec) = app.record_by_id(session) {
                if rec.state == SessionState::Pending {
                    let host = rec.host.clone();
                    let jump_host = rec.jump_host.clone();
                    let creds = rec.creds.clone();
                    let attempt = rec.attempt;
                    spawn_connect_task(app, session, attempt, host, jump_host, creds, ssh_tx);
                }
            }
        }
        Action::NextSession => {
            switch_active_session(app, 1, app_tx).await;
        }
        Action::PrevSession => {
            switch_active_session(app, -1, app_tx).await;
        }
        Action::ReloadSftpForActive => {
            if app.sftp_visible && app.active_sftp_allowed() {
                if let Some(id) = app.active_session().map(|r| r.id) {
                    app.open_sftp_session(id, app_tx).await;
                }
            }
        }
        Action::ToggleSftp => {
            toggle_sftp(app, app_tx).await;
        }
        Action::NewHost => {
            app.modal = Some(Modal::HostEditor(HostEditorModal::for_new_host(whoami())));
        }
        Action::EditHost => {
            if let Some(h) = app.hosts.get(app.selected_host).cloned() {
                let credential_name = app.credential_summary_for_host(&h);
                app.modal = Some(Modal::HostEditor(HostEditorModal::for_existing(&h, credential_name)));
            }
        }
        Action::DeleteHost => {
            if let Some(h) = app.hosts.get(app.selected_host).cloned() {
                let forward_count = app.forwards_referencing_host(&h.id);
                let message = if forward_count > 0 {
                    format!(
                        "确定要删除主机 “{}” 吗？将一并删除 {forward_count} 条引用该主机的转发规则。",
                        h.display_name()
                    )
                } else {
                    format!("确定要删除主机 “{}” 吗？", h.display_name())
                };
                app.modal = Some(Modal::Confirm(windterm_tui::app::ConfirmModal {
                    message,
                    action: ConfirmAction::DeleteHost(h.id),
                }));
            }
        }
        Action::SaveHost { draft, is_new } => {
            let _ = app.save_host(draft, is_new, cfg_path);
        }
        Action::ImportSshConfig => {
            import_ssh_config(app, cfg_path);
        }
        Action::ManageCredentials => {
            app.open_credential_manager();
        }
        Action::SetHostPassword => {
            if let Some(h) = app.hosts.get(app.selected_host).cloned() {
                app.open_host_password_editor(&h.id);
            }
        }
        Action::SetHostKeyPassphrase => {
            if let Some(h) = app.hosts.get(app.selected_host).cloned() {
                app.modal = Some(Modal::TextInput(TextInputModal {
                    title: "设置私钥口令".into(),
                    hint: "输入该主机私钥的口令（加密保存到凭据库）".into(),
                    input: String::new(),
                    cursor: 0,
                    target: TextTarget::SetHostKeyPassphrase { host_id: h.id },
                    error: None,
                }));
            }
        }
        Action::SaveCredential { editor } => {
            let _ = app.save_credential(*editor, cfg_path);
        }
        Action::DeleteCredential { id } => {
            let _ = app.delete_credential(&id);
        }
        Action::SaveSnippet { editor } => {
            let _ = app.save_snippet(*editor, cfg_path);
        }
        Action::DeleteSnippet { index } => {
            let _ = app.delete_snippet(index, cfg_path);
        }
        Action::SubmitMasterPassword { .. } => {
            app.set_status("主密码只能在启动时输入", StatusKind::Error);
        }
        Action::PickCredential { item, target } => {
            app.note_credential_source(&target, &item.source);
            match item.source {
                CredentialSource::Manual => {
                    let kind = App::credential_kind_for_target(&target);
                    let (title, hint) = match kind {
                        CredentialKind::Password => ("手动输入密码", "输入密码后回车"),
                        CredentialKind::KeyPassphrase => ("手动输入私钥口令", "输入私钥口令后回车"),
                        CredentialKind::ProxyPassword => ("手动输入代理密码", "输入代理密码后回车"),
                    };
                    app.modal = Some(Modal::TextInput(TextInputModal {
                        title: title.into(),
                        hint: hint.into(),
                        input: String::new(),
                        cursor: 0,
                        target: TextTarget::ManualPassword { target: Box::new(target) },
                        error: None,
                    }));
                }
                CredentialSource::Vault(id) => {
                    let kind = App::credential_kind_for_target(&target);
                    let (secret, username) = app
                        .vault
                        .as_ref()
                        .and_then(|v| v.get(&id))
                        .map(|c| {
                            let username = if c.username.trim().is_empty() {
                                None
                            } else {
                                Some(c.username.trim().to_string())
                            };
                            let secret = match kind {
                                CredentialKind::Password | CredentialKind::ProxyPassword => {
                                    c.password.clone()
                                }
                                CredentialKind::KeyPassphrase => c.key_passphrase.clone(),
                            };
                            (secret, username)
                        })
                        .unwrap_or((None, None));
                    let answer = secret.map(|s| CredentialAnswer { username, secret: Zeroizing::new(s) });
                    app.apply_credential(target, answer).await;
                }
            }
        }
        Action::CancelCredential { target } => {
            if let CredentialTarget::ProtocolAuth { request } = target {
                request.answer(None);
            }
            app.set_status("已取消凭据选择", StatusKind::Info);
        }
        Action::SubmitProxyAuth { request, username, password } => {
            // 代理认证仅保存在 SessionCreds 内存（不写配置），供本次会话/重试使用。
            let answer = CredentialAnswer {
                username: Some(username).filter(|u| !u.trim().is_empty()),
                secret: Zeroizing::new(password),
            };
            app.apply_credential(CredentialTarget::ProtocolAuth { request }, Some(answer)).await;
        }
        Action::SubmitTextInput { input, target } => {
            submit_text_input(app, input, target, ssh_tx, app_tx, cfg_path).await;
        }
        Action::ConfirmAction(action) => {
            confirm_action(app, action, app_tx).await;
        }
        Action::SftpEnterDir { session, path } => {
            app.sftp_enter_dir(session, path, app_tx);
        }
        Action::SftpRefresh { session } => {
            app.sftp_refresh(session, app_tx);
        }
        Action::SftpUpload { session } => {
            app.open_local_browser(session);
        }
        Action::SftpDownload { session, remote } => {
            let remote = if remote.is_empty() {
                match app.sftp_runtimes.get(&session).and_then(|rt| rt.entries.get(rt.selected)) {
                    Some(e) => e.path.clone(),
                    None => return,
                }
            } else {
                remote
            };
            let (dir, notice) = app.resolve_download_dir();
            if let Some(n) = notice {
                app.set_status(n, StatusKind::Info);
            }
            app.start_download(session, remote, dir, app_tx).await;
        }
        Action::SftpMkdir { session } => {
            app.modal = Some(Modal::TextInput(TextInputModal {
                title: "新建目录".into(),
                hint: "输入新目录名".into(),
                input: String::new(),
                cursor: 0,
                target: TextTarget::SftpMkdir { session },
                error: None,
            }));
        }
        Action::SftpRename { session } => {
            let path = match app.sftp_runtimes.get(&session).and_then(|rt| rt.entries.get(rt.selected)) {
                Some(e) => e.path.clone(),
                None => return,
            };
            app.modal = Some(Modal::TextInput(TextInputModal {
                title: "重命名".into(),
                hint: "输入新的名称".into(),
                input: windterm_tui::sftp::remote_file_name(&path).to_string(),
                cursor: windterm_tui::sftp::remote_file_name(&path).chars().count(),
                target: TextTarget::SftpRename { session, path },
                error: None,
            }));
        }
        Action::SftpRemove { session } => {
            let path = match app.sftp_runtimes.get(&session).and_then(|rt| rt.entries.get(rt.selected)) {
                Some(e) => e.path.clone(),
                None => return,
            };
            app.modal = Some(Modal::Confirm(windterm_tui::app::ConfirmModal {
                message: format!("确定要删除 {path} 吗？"),
                action: ConfirmAction::DeleteRemote { session, path },
            }));
        }
        Action::UploadLocalPath { session, local } => {
            app.start_local_upload(session, local, app_tx).await;
        }
        Action::ResolveOverwrite { session, choice } => {
            app.resolve_overwrite(session, choice, app_tx).await;
        }
        Action::SftpCancelTransfer { session } => {
            app.cancel_active_transfer(session, app_tx).await;
        }
        Action::ForwardStart { rule_id } => {
            app.start_forward_rule(&rule_id, None).await;
        }
        Action::ForwardStop { rule_id } => {
            app.stop_forward_rule(&rule_id, true).await;
            app.set_status("端口转发已停止", StatusKind::Info);
        }
        Action::ForwardToggle { rule_id } => {
            let active = app.forward_running.contains_key(&rule_id)
                || app.forward_runtime_status(&rule_id).is_active();
            if active {
                app.stop_forward_rule(&rule_id, true).await;
                app.set_status("端口转发已停止", StatusKind::Info);
            } else {
                app.start_forward_rule(&rule_id, None).await;
            }
        }
        Action::ForwardStartAll => {
            let ids: Vec<String> = app.forwards.rules.iter().map(|r| r.id.clone()).collect();
            for id in ids {
                if !app.forward_running.contains_key(&id) {
                    app.start_forward_rule(&id, None).await;
                }
            }
        }
        Action::ForwardStopAll => {
            app.stop_all_running_forwards(true).await;
            app.set_status("已停止全部端口转发", StatusKind::Info);
        }
        Action::SaveForwardRule { rule, is_new } => {
            if app.forward_running.contains_key(&rule.id) {
                app.stop_forward_rule(&rule.id, true).await;
            }
            match app.apply_forward_rule(rule, is_new) {
                Ok(()) => {
                    app.set_status("转发规则已保存", StatusKind::Success);
                    app.open_forward_manager();
                }
                Err(e) => {
                    app.set_status(e, StatusKind::Error);
                }
            }
        }
        Action::DeleteForwardRule { rule_id } => {
            if app.forward_running.contains_key(&rule_id) {
                app.stop_forward_rule(&rule_id, true).await;
            }
            match app.remove_forward_rule(&rule_id) {
                Ok(()) => {
                    app.set_status("转发规则已删除", StatusKind::Success);
                    if let Some(modal) = app.modal.as_mut() {
                        if let Some(m) = match modal {
                            Modal::PortForward(m) => Some(m),
                            _ => None,
                        } {
                            m.selected = m.selected.min(app.forwards.rules.len().saturating_sub(1));
                        }
                    }
                }
                Err(e) => app.set_status(e, StatusKind::Error),
            }
        }
        Action::CopySelection => match app.copy_selection() {
            Ok(text) => {
                let n = text.chars().count();
                app.set_status(format!("已复制 {n} 个字符到剪贴板"), StatusKind::Success);
            }
            Err(e) => app.set_status(format!("复制失败：{e}"), StatusKind::Error),
        },
        Action::PasteFromClipboard => match app.paste_from_clipboard() {
            Ok(Some((session, bytes))) => {
                if let Some(rec) = app.record_by_id(session) {
                    if let Some(live) = rec.live() {
                        let _ = live.send(&bytes).await;
                    }
                }
                let n = bytes.len();
                app.set_status(format!("已粘贴 {n} 个字节到远端"), StatusKind::Success);
            }
            Ok(None) => app.set_status("没有活动的会话", StatusKind::Error),
            Err(e) => app.set_status(format!("粘贴失败：{e}"), StatusKind::Error),
        },
        Action::PastePrimary => match app.paste_from_primary() {
            Ok(Some((session, bytes))) => {
                if let Some(rec) = app.record_by_id(session) {
                    if let Some(live) = rec.live() {
                        let _ = live.send(&bytes).await;
                    }
                }
                let n = bytes.len();
                app.set_status(format!("已粘贴 {n} 个字节到远端（主选区）"), StatusKind::Success);
            }
            Ok(None) => app.set_status("没有活动的会话", StatusKind::Error),
            Err(e) => app.set_status(format!("粘贴失败：{e}"), StatusKind::Error),
        },
        Action::OpenUrl { url } => {
            // R11：外部 opener 异步启动 + 有界等待 ≤2s，不阻塞 UI 事件循环。
            let tx = app_tx.clone();
            let task_url = url.clone();
            tokio::spawn(async move {
                let result = windterm_tui::url::open_url(&task_url).await;
                let _ = tx.send(AppEvent::UrlOpenResult { url: task_url, result });
            });
        }
    }
}

/// 提交文本输入。
async fn submit_text_input(
    app: &mut App,
    input: String,
    target: TextTarget,
    ssh_tx: &mpsc::UnboundedSender<SshEvent>,
    app_tx: &mpsc::UnboundedSender<AppEvent>,
    cfg_path: &std::path::Path,
) {
    match target {
        TextTarget::ManualPassword { target } => {
            if input.is_empty() {
                if let Some(Modal::TextInput(t)) = app.modal.as_mut() {
                    t.error = Some("请输入密码/口令".to_string());
                }
                return;
            }
            app.note_credential_source(&target, &CredentialSource::Manual);
            let answer = Some(CredentialAnswer { username: None, secret: Zeroizing::new(input) });
            app.apply_credential(*target, answer).await;
        }
        TextTarget::PreConnectSecret { origin, credential_id, role: _, kind, .. } => {
            if input.is_empty() {
                if let Some(Modal::TextInput(t)) = app.modal.as_mut() {
                    t.error = Some(format!("请输入{}", kind.label()));
                }
                return;
            }
            start_connect_flow(app, origin, credential_id, Some((kind, Zeroizing::new(input))), ssh_tx);
        }
        TextTarget::AuthFailureSecret { session_id, slot, kind, credential_kind: _ } => {
            if input.trim().is_empty() {
                if let Some(Modal::TextInput(t)) = app.modal.as_mut() {
                    t.error = Some(format!("请输入{}", kind.label()));
                }
                return;
            }
            let prompt = app.set_auth_failure_secret(session_id, &slot, kind, Zeroizing::new(input));
            match prompt {
                Some((_, name)) => {
                    app.modal = Some(Modal::Confirm(windterm_tui::app::ConfirmModal {
                        message: format!(
                            "是否同时更新凭据库中凭证 “{name}” 的{}？(y/N 默认 N；y 才写库)
不更新时仅本次重连使用新值。",
                            if kind == windterm_tui::ssh::AuthRejectKind::KeyPassphrase {
                                "私钥口令"
                            } else {
                                "密码"
                            }
                        ),
                        action: ConfirmAction::UpdateVaultPassword { session_id, slot },
                    }));
                    app.force_redraw = true;
                }
                None => {
                    app.modal = None;
                    retry_session_with_current_creds(app, session_id, ssh_tx);
                }
            }
        }
        TextTarget::SetHostKeyPassphrase { host_id } => {
            let _ = app.save_key_passphrase(&host_id, input, cfg_path);
        }
        TextTarget::SftpMkdir { session } => {
            let dir = app
                .sftp_runtimes
                .get(&session)
                .map(|rt| rt.cwd.clone())
                .filter(|c| !c.is_empty())
                .unwrap_or_else(|| ".".to_string());
            let path = windterm_tui::sftp::join_remote(&dir, &input);
            app.submit_sftp_mkdir(session, path, app_tx);
        }
        TextTarget::SftpRename { session, path } => {
            let dir = windterm_tui::sftp::remote_parent(&path);
            let new_path = windterm_tui::sftp::join_remote(&dir, &input);
            app.submit_sftp_rename(session, path, new_path, app_tx).await;
        }
        TextTarget::SftpDownloadPath { session, remote } => {
            let expanded = windterm_tui::ssh::expand_tilde(&input);
            let dir = if expanded.is_dir() {
                expanded
            } else {
                expanded.parent().map(|p| p.to_path_buf()).unwrap_or(expanded)
            };
            app.start_download(session, remote, dir, app_tx).await;
        }
        TextTarget::SftpUploadPath { session } => {
            let local = windterm_tui::ssh::expand_tilde(&input);
            app.start_local_upload(session, local, app_tx).await;
        }
        TextTarget::RenameWorkspace { workspace } => {
            app.rename_workspace(workspace, &input);
        }
    }
}

/// 关闭整个 Tab：先关闭关联会话（含 SFTP/转发清理），再清理任何占位 Pane。
async fn close_tab_now(app: &mut App, panes: Vec<windterm_tui::workspace::PaneId>, sessions: Vec<SessionId>) {
    for session in sessions {
        close_session_by_id(app, session).await;
    }
    for pane in panes {
        if app.workspace_id_for_pane(pane).is_some() {
            app.remove_pane_record(pane);
        }
    }
    app.set_status("Tab 已关闭", StatusKind::Info);
}

/// 执行确认动作。
async fn confirm_action(app: &mut App, action: ConfirmAction, app_tx: &mpsc::UnboundedSender<AppEvent>) {
    match action {
        ConfirmAction::DeleteHost(id) => {
            let rule_ids: Vec<String> =
                app.forwards.rules.iter().filter(|r| r.host_id == id).map(|r| r.id.clone()).collect();
            for rule_id in &rule_ids {
                if app.forward_running.contains_key(rule_id) {
                    app.stop_forward_rule(rule_id, true).await;
                }
            }
            match app.delete_host(&id) {
                Ok(removed) if removed > 0 => {
                    app.set_status(format!("主机已删除（并删除 {removed} 条转发规则）"), StatusKind::Success);
                }
                Ok(_) => app.set_status("主机已删除", StatusKind::Success),
                Err(e) => app.set_status(format!("删除主机失败：{e}"), StatusKind::Error),
            }
        }
        ConfirmAction::DeleteRemote { session, path } => {
            app.submit_sftp_remove(session, path, app_tx);
        }
        ConfirmAction::DisconnectSession(id) => {
            app.stop_sftp_runtime(id).await;
            app.remove_session_record(id);
        }
        ConfirmAction::CloseSession(id) => {
            close_session_by_id(app, id).await;
        }
        ConfirmAction::Quit => {
            app.quit = true;
        }
        ConfirmAction::ConfirmExportConfig => {
            let _ = app.confirm_pending_export();
        }
        ConfirmAction::ConfirmImportConfig => {
            let _ = app.confirm_pending_import();
        }
        ConfirmAction::ClosePane { pane, session } => {
            if let Some(session) = session {
                close_session_by_id(app, session).await;
            }
            if app.workspace_id_for_pane(pane).is_some() {
                app.remove_pane_record(pane);
            }
        }
        ConfirmAction::CloseTab { panes, sessions } => {
            close_tab_now(app, panes, sessions).await;
        }
        ConfirmAction::CloseWorkspace { workspace, panes: _, sessions } => {
            for session in &sessions {
                close_session_by_id(app, *session).await;
            }
            // close_session_by_id 会保留 SFTP 恢复 cwd，且移除记录后按 workspace 再查已为空；
            // 这里按原始会话列表完成工作区级兜底清理后再移除工作区。
            for session in sessions {
                app.cancel_overwrite_for_session(session);
                app.drop_credential_requests_for(session);
                app.sftp_runtimes.remove(&session);
                app.sftp_resume_cwd.remove(&session);
            }
            app.close_workspace_now(workspace);
        }
        ConfirmAction::DeleteGroup(name) => match app.delete_group(&name) {
            Ok(()) => {}
            Err(e) => app.set_status(format!("删除分组失败：{e}"), StatusKind::Error),
        },
        ConfirmAction::ResetSetting { category, index, whole_category } => {
            if let Err(e) = app.reset_settings_scope(category, index, whole_category) {
                app.set_status(format!("恢复默认设置失败：{e}"), StatusKind::Error);
            }
        }
        ConfirmAction::UpdateVaultPassword { session_id, slot } => {
            match app.update_vault_secret_after_auth_failure(session_id, &slot) {
                Ok(()) => app.set_status("凭据库已更新，正在使用新密码重试", StatusKind::Success),
                Err(e) => app.set_status(
                    format!("更新凭据库失败：{e}（将仅使用本次内存密码重试）"),
                    StatusKind::Error,
                ),
            }
            let _ = app_tx.send(AppEvent::AuthRetryNow { session_id });
        }
    }
}

/// 发起连接：按 §11.3 在创建 SessionRecord 之前解析目标配对凭证。
fn do_connect(
    app: &mut App,
    host_id: &str,
    password: Option<String>,
    ssh_tx: &mpsc::UnboundedSender<SshEvent>,
) {
    if password.is_some() {
        // 兼容显式密码入口（测试/旧调用）：直接创建会话，不静默读取其它秘密。
        let Some(host_cfg) = app.hosts.iter().find(|h| h.id == host_id).cloned() else {
            app.set_status("找不到该主机", StatusKind::Error);
            return;
        };
        let jump_cfg = match windterm_tui::config::resolve_proxy_jump(&app.hosts, &host_cfg) {
            Ok(j) => j,
            Err(msg) => {
                app.set_status(msg, StatusKind::Error);
                return;
            }
        };
        let host = app.prepare_host_for_connect(&host_cfg);
        let prepared_jump = jump_cfg.map(|j| app.prepare_host_for_connect(&j));
        let creds = SessionCreds {
            password: password.map(Zeroizing::new),
            key_passphrase: app.key_passphrase_for_host(&host_cfg).map(Zeroizing::new),
            ..Default::default()
        };
        let placement = app.pending_connect_placement.take();
        let session_id = app.create_session_record_with_placement(host.clone(), placement);
        if let Some(rec) = app.record_by_id_mut(session_id) {
            rec.creds = creds.clone();
            rec.jump_host = prepared_jump;
        }
        spawn_connect_task(
            app,
            session_id,
            1,
            host,
            app.record_by_id(session_id).and_then(|r| r.jump_host.clone()),
            creds,
            ssh_tx,
        );
        return;
    }
    let placement =
        app.pending_connect_placement.take().unwrap_or(windterm_tui::workspace::PanePlacement::NewTab);
    let origin = windterm_tui::app::ConnectionOrigin::New { host_id: host_id.to_string(), placement };
    start_connect_flow(app, origin, None, None, ssh_tx);
}

/// 恢复后按 `restore_auto_connect` 仅自动连接安全公钥主机；密码/交互类保持占位等待用户。
fn auto_connect_restored_panes(app: &mut App, ssh_tx: &mpsc::UnboundedSender<SshEvent>) {
    let candidates: Vec<(windterm_tui::workspace::PaneId, String)> = app
        .workspaces
        .workspaces
        .values()
        .flat_map(|ws| ws.panes.values())
        .filter(|pane| pane.session_id.is_none())
        .filter_map(|pane| {
            let host_id = pane.host_id.as_deref()?;
            let host = app.hosts.iter().find(|h| h.id == host_id)?;
            windterm_tui::persist::safe_for_restore_auto_connect(&app.config, host)
                .then(|| (pane.id, host.id.clone()))
        })
        .collect();
    for (pane, host_id) in candidates {
        app.pending_connect_placement =
            Some(windterm_tui::workspace::PanePlacement::ReplacePlaceholder(pane));
        do_connect(app, &host_id, None, ssh_tx);
    }
}

/// 启动连接前解析流程：可弹多配对选择/缺失秘密输入；取消时不创建 SessionRecord。
fn start_connect_flow(
    app: &mut App,
    origin: windterm_tui::app::ConnectionOrigin,
    credential_id: Option<String>,
    manual_secret: Option<(CredentialKind, Zeroizing<String>)>,
    ssh_tx: &mpsc::UnboundedSender<SshEvent>,
) {
    let origin = match origin {
        windterm_tui::app::ConnectionOrigin::Recovery { session_id, slot } => {
            start_recovery_flow(app, session_id, slot, credential_id, manual_secret, ssh_tx);
            return;
        }
        other => other,
    };
    let host_id = match &origin {
        windterm_tui::app::ConnectionOrigin::New { host_id, .. } => host_id.clone(),
        windterm_tui::app::ConnectionOrigin::RetrySession { session_id } => {
            let Some(rec) = app.record_by_id(*session_id) else {
                app.set_status("会话已关闭，无法重试", StatusKind::Error);
                return;
            };
            rec.host_id.clone()
        }
        windterm_tui::app::ConnectionOrigin::Recovery { slot, .. } => slot.host_id.clone(),
    };
    let Some(host_cfg) = app.hosts.iter().find(|h| h.id == host_id).cloned() else {
        app.set_status("找不到该主机", StatusKind::Error);
        return;
    };
    let jump_cfg = match windterm_tui::config::resolve_proxy_jump(&app.hosts, &host_cfg) {
        Ok(j) => j,
        Err(msg) => {
            app.set_status(msg, StatusKind::Error);
            return;
        }
    };
    let ignored_target_proxy = jump_cfg.is_some() && !host_cfg.proxy_url.trim().is_empty();
    if ignored_target_proxy {
        log::warn!("使用跳板机时忽略目标主机的 proxy_url 设置");
    }

    let pairs = app.valid_paired_credentials_for_host(&host_cfg);
    let mut selected_pair: Option<(String, windterm_tui::vault::Credential)> = None;
    if let Some(id) = credential_id.as_deref() {
        if let Some((_, cred)) = pairs.iter().find(|(pid, _)| pid == id) {
            selected_pair = Some((id.to_string(), cred.clone()));
        } else if let Some(cred) = app.vault.as_ref().and_then(|v| v.get(id)).cloned() {
            // 未配对主机的“更换凭证/手动选择”只用于本次，不改主机配对。
            selected_pair = Some((id.to_string(), cred));
        }
    } else if pairs.len() == 1 {
        selected_pair = Some(pairs[0].clone());
    } else if pairs.len() > 1 {
        let title = format!("选择登录凭证（{}）", host_cfg.display_name());
        app.open_login_credential_chooser(origin, Role::Target, &title, false, None);
        return;
    }

    if let Some((_, cred)) = selected_pair.as_ref() {
        let missing = App::missing_secret_for_host(&host_cfg, cred);
        if let Some(kind) = missing {
            let already_manual = manual_secret.as_ref().is_some_and(|(k, _)| *k == kind);
            if !already_manual {
                let title = match kind {
                    CredentialKind::KeyPassphrase => format!("输入私钥口令（{}）", host_cfg.display_name()),
                    _ => format!("输入密码（{}）", host_cfg.display_name()),
                };
                app.modal = Some(Modal::TextInput(TextInputModal {
                    title,
                    hint: format!("配对凭证 “{}” 缺少{}；仅本次连接使用，不保存", cred.name, kind.label()),
                    input: String::new(),
                    cursor: 0,
                    target: TextTarget::PreConnectSecret {
                        origin,
                        credential_id: selected_pair.as_ref().map(|(id, _)| id.clone()),
                        host_id: host_cfg.id.clone(),
                        host_label: host_cfg.display_name(),
                        role: Role::Target,
                        kind,
                    },
                    error: None,
                }));
                app.force_redraw = true;
                return;
            }
        }
    }

    // 准备目标用户名与凭据（秘密只进入 Zeroizing 内存）。
    let mut host = host_cfg.clone();
    let mut creds = SessionCreds::default();
    let mut selected_name: Option<String> = None;
    if let Some((cred_id, cred)) = selected_pair.as_ref() {
        let user = cred.username.trim();
        if !user.is_empty() {
            host.username = user.to_string();
        }
        selected_name = Some(cred.name.clone());
        let target_kind = match host_cfg.auth {
            windterm_tui::config::AuthKind::Password => CredentialKind::Password,
            _ if cred.key_passphrase.as_deref().is_some_and(|p| !p.is_empty()) => {
                CredentialKind::KeyPassphrase
            }
            _ => CredentialKind::Password,
        };
        let manual = manual_secret.as_ref().filter(|(k, _)| *k == target_kind || cred.password.is_none());
        let slot = windterm_tui::session::CredentialSlot::target(
            host_cfg.id.clone(),
            host_cfg.display_name(),
            target_kind,
        );
        creds.set_source(windterm_tui::session::CredentialSourceMeta {
            slot,
            credential_id: Some(cred_id.clone()),
            credential_name: Some(cred.name.clone()),
            manual: manual.is_some(),
        });
        if let Some((kind, secret)) = manual {
            creds.set_slot_secret(Role::Target, *kind, secret.clone());
        } else {
            if let Some(pw) = cred.password.as_deref().filter(|p| !p.is_empty()) {
                creds.password = Some(Zeroizing::new(pw.to_string()));
            }
            if let Some(kp) = cred.key_passphrase.as_deref().filter(|p| !p.is_empty()) {
                creds.key_passphrase = Some(Zeroizing::new(kp.to_string()));
            }
        }
    } else if let Some((kind, secret)) = manual_secret.as_ref() {
        // 0 配对 + 手动输入（恢复流程）：只用于本次连接。
        creds.set_slot_secret(Role::Target, *kind, secret.clone());
        creds.set_source(windterm_tui::session::CredentialSourceMeta {
            slot: windterm_tui::session::CredentialSlot::target(
                host_cfg.id.clone(),
                host_cfg.display_name(),
                *kind,
            ),
            credential_id: None,
            credential_name: None,
            manual: true,
        });
    }
    if creds.key_passphrase.is_none() {
        creds.key_passphrase = app.key_passphrase_for_host(&host_cfg).map(Zeroizing::new);
    }

    // 跳板机独立配对：恰好 1 个有效配对且有秘密时预装；多配对留给协议层按跳板机配对弹窗。
    let prepared_jump = jump_cfg.map(|j| {
        let jpairs = app.valid_paired_credentials_for_host(&j);
        // 多配对时不得随机用首个配对凭证的用户名；选择后在协议层按所选凭证覆盖。
        let mut prepared = if jpairs.len() == 1 { app.prepare_host_for_connect(&j) } else { j.clone() };
        if jpairs.len() == 1 {
            let (jid, jcred) = &jpairs[0];
            let user = jcred.username.trim();
            if !user.is_empty() {
                prepared.username = user.to_string();
            }
            let kind = match j.auth {
                windterm_tui::config::AuthKind::Password => CredentialKind::Password,
                _ if jcred.key_passphrase.as_deref().is_some_and(|p| !p.is_empty()) => {
                    CredentialKind::KeyPassphrase
                }
                _ => CredentialKind::Password,
            };
            creds.set_source(windterm_tui::session::CredentialSourceMeta {
                slot: windterm_tui::session::CredentialSlot::jump(j.id.clone(), j.display_name(), kind),
                credential_id: Some(jid.clone()),
                credential_name: Some(jcred.name.clone()),
                manual: false,
            });
            if let Some(pw) = jcred.password.as_deref().filter(|p| !p.is_empty()) {
                creds.jump_password = Some(Zeroizing::new(pw.to_string()));
            }
            if let Some(kp) = jcred.key_passphrase.as_deref().filter(|p| !p.is_empty()) {
                creds.jump_key_passphrase = Some(Zeroizing::new(kp.to_string()));
            }
        }
        if creds.jump_key_passphrase.is_none() {
            creds.jump_key_passphrase = app.key_passphrase_for_host(&j).map(Zeroizing::new);
        }
        (prepared, j)
    });

    let via = match prepared_jump.as_ref() {
        Some((j, _)) if ignored_target_proxy => {
            format!("{}（经跳板机 {}；已忽略目标代理设置）", host.target(), j.display_name())
        }
        Some((j, _)) => format!("{}（经跳板机 {}）", host.target(), j.display_name()),
        None => host.target(),
    };
    let is_retry_session = matches!(origin, windterm_tui::app::ConnectionOrigin::RetrySession { .. });
    let status = match (is_retry_session, selected_name.as_deref()) {
        (true, Some(name)) => {
            format!("正在重试 {via}；将使用配对凭证 “{name}” 重试；按 p 可重新输入/更新密码")
        }
        (false, Some(name)) => format!("正在连接 {via}（凭证：{name}）..."),
        (_, None) => format!("正在连接 {via} ..."),
    };

    match origin {
        windterm_tui::app::ConnectionOrigin::New { placement, .. } => {
            let session_id = app.create_session_record_with_placement(host.clone(), Some(placement));
            if let Some(rec) = app.record_by_id_mut(session_id) {
                rec.creds = creds.clone();
                rec.jump_host = prepared_jump.as_ref().map(|(j, _)| j.clone());
            }
            app.set_status(status, StatusKind::Info);
            spawn_connect_task(
                app,
                session_id,
                1,
                host,
                prepared_jump.as_ref().map(|(j, _)| j.clone()),
                creds,
                ssh_tx,
            );
        }
        windterm_tui::app::ConnectionOrigin::Recovery { .. } => {
            // 已在函数入口处理。
        }
        windterm_tui::app::ConnectionOrigin::RetrySession { session_id } => {
            let Some(idx) = app.record_index_by_id(session_id) else {
                app.set_status("会话已关闭，无法重试", StatusKind::Error);
                return;
            };
            app.drop_credential_requests_for(session_id);
            app.set_status(status, StatusKind::Info);
            let (cols, rows) = app.sessions[idx].term.size();
            let (attempt, jump_snapshot) = {
                let rec = &mut app.sessions[idx];
                rec.host = host.clone();
                rec.jump_host = prepared_jump.as_ref().map(|(j, _)| j.clone());
                rec.creds = creds.clone();
                rec.start_new_attempt(cols.max(20), rows.max(5));
                (rec.attempt, rec.jump_host.clone())
            };
            // 失败页/命令模式恢复：确保旧 SFTP/转发残留清理（同步部分；异步资源在事件循环外层优雅停止）。
            app.clear_sftp_for_session(session_id);
            app.force_redraw = true;
            spawn_connect_task(app, session_id, attempt, host, jump_snapshot, creds, ssh_tx);
        }
    }
}

/// 认证失败后的“更换凭证/重输缺失秘密”：只改失败那一跳，其它跳凭据保持。
fn start_recovery_flow(
    app: &mut App,
    session_id: SessionId,
    slot: windterm_tui::session::CredentialSlot,
    credential_id: Option<String>,
    manual_secret: Option<(CredentialKind, Zeroizing<String>)>,
    ssh_tx: &mpsc::UnboundedSender<SshEvent>,
) {
    let Some(_idx) = app.record_index_by_id(session_id) else {
        app.set_status("会话已关闭，无法重试", StatusKind::Error);
        return;
    };
    let Some(host_cfg) = app.host_for_slot(session_id, &slot) else {
        app.set_status("找不到目标主机", StatusKind::Error);
        return;
    };
    let selected_cred = credential_id
        .as_deref()
        .and_then(|id| app.vault.as_ref().and_then(|v| v.get(id)).cloned().map(|c| (id.to_string(), c)));
    if credential_id.is_none() && manual_secret.is_none() {
        // 用户选择了“手动输入…”：只弹该跳缺失秘密输入，不列其它未配对凭证。
        let kind = match slot.kind {
            CredentialKind::KeyPassphrase => CredentialKind::KeyPassphrase,
            _ => CredentialKind::Password,
        };
        app.modal = Some(Modal::TextInput(TextInputModal {
            title: format!("输入{}（{}）", kind.label(), slot.host_label),
            hint: "输入后将仅用于本次重试，不修改主机配对或凭据库".to_string(),
            input: String::new(),
            cursor: 0,
            target: TextTarget::PreConnectSecret {
                origin: windterm_tui::app::ConnectionOrigin::Recovery { session_id, slot: slot.clone() },
                credential_id: None,
                host_id: slot.host_id.clone(),
                host_label: slot.host_label.clone(),
                role: slot.role,
                kind,
            },
            error: None,
        }));
        app.force_redraw = true;
        return;
    }
    if let Some((id, cred)) = selected_cred.as_ref() {
        if let Some(missing) = App::missing_secret_for_host(&host_cfg, cred) {
            let already_manual = manual_secret.as_ref().is_some_and(|(k, _)| *k == missing);
            if !already_manual {
                app.modal = Some(Modal::TextInput(TextInputModal {
                    title: format!("输入{}（{}）", missing.label(), slot.host_label),
                    hint: format!(
                        "凭证 “{}” 缺少{}；仅本次重试使用，不展示未配对凭证",
                        cred.name,
                        missing.label()
                    ),
                    input: String::new(),
                    cursor: 0,
                    target: TextTarget::PreConnectSecret {
                        origin: windterm_tui::app::ConnectionOrigin::Recovery {
                            session_id,
                            slot: slot.clone(),
                        },
                        credential_id: Some(id.clone()),
                        host_id: slot.host_id.clone(),
                        host_label: slot.host_label.clone(),
                        role: slot.role,
                        kind: missing,
                    },
                    error: None,
                }));
                app.force_redraw = true;
                return;
            }
        }
    }

    let mut selected_name = None;
    {
        let Some(rec) = app.record_by_id_mut(session_id) else { return };
        // 仅清失败跳的旧秘密；另一跳保持不变。
        rec.creds.clear_hop(slot.role);
        if let Some((id, cred)) = selected_cred.as_ref() {
            selected_name = Some(cred.name.clone());
            let user = cred.username.trim();
            if slot.role == Role::Jump {
                if let Some(jh) = rec.jump_host.as_mut() {
                    if !user.is_empty() {
                        jh.username = user.to_string();
                    }
                }
            } else if !user.is_empty() {
                rec.host.username = user.to_string();
            }
            let mut meta_kind = slot.kind;
            if let Some(pw) = cred.password.as_deref().filter(|p| !p.is_empty()) {
                rec.creds.set_slot_secret(
                    slot.role,
                    CredentialKind::Password,
                    Zeroizing::new(pw.to_string()),
                );
                meta_kind = CredentialKind::Password;
            }
            if let Some(kp) = cred.key_passphrase.as_deref().filter(|p| !p.is_empty()) {
                rec.creds.set_slot_secret(
                    slot.role,
                    CredentialKind::KeyPassphrase,
                    Zeroizing::new(kp.to_string()),
                );
                if cred.password.as_deref().is_none_or(|p| p.is_empty()) {
                    meta_kind = CredentialKind::KeyPassphrase;
                }
            }
            if let Some((kind, secret)) = manual_secret.as_ref() {
                rec.creds.set_slot_secret(slot.role, *kind, secret.clone());
                meta_kind = *kind;
            }
            rec.creds.set_source(windterm_tui::session::CredentialSourceMeta {
                slot: windterm_tui::session::CredentialSlot { kind: meta_kind, ..slot.clone() },
                credential_id: Some(id.clone()),
                credential_name: Some(cred.name.clone()),
                manual: manual_secret.is_some(),
            });
        } else if let Some((kind, secret)) = manual_secret.as_ref() {
            rec.creds.set_slot_secret(slot.role, *kind, secret.clone());
            rec.creds.set_source(windterm_tui::session::CredentialSourceMeta {
                slot: windterm_tui::session::CredentialSlot { kind: *kind, ..slot.clone() },
                credential_id: None,
                credential_name: None,
                manual: true,
            });
        }
    }
    let status = match selected_name.as_deref() {
        Some(name) => format!("正在使用凭证 “{name}” 重试（{}）...", slot.host_label),
        None => format!("正在使用手动输入的秘密重试（{}）...", slot.host_label),
    };
    retry_session_with_current_creds_and_status(app, session_id, status, ssh_tx);
}

/// 同会话开启新 attempt（保持 host/jump/creds；清空终端/错误/自动重连计数/SFTP 残留）。
fn retry_session_with_current_creds_and_status(
    app: &mut App,
    session_id: SessionId,
    status: String,
    ssh_tx: &mpsc::UnboundedSender<SshEvent>,
) {
    let Some(idx) = app.record_index_by_id(session_id) else { return };
    if matches!(app.sessions[idx].state, SessionState::Pending | SessionState::Authenticating) {
        return;
    }
    app.drop_credential_requests_for(session_id);
    app.clear_sftp_for_session(session_id);
    app.forward_pending_restart.retain(|rule_id| {
        app.forwards
            .rules
            .iter()
            .find(|r| r.id == *rule_id)
            .is_some_and(|r| r.host_id != app.sessions[idx].host_id)
    });
    let (cols, rows) = app.sessions[idx].term.size();
    let (host, jump_host, creds, attempt) = {
        let rec = &mut app.sessions[idx];
        rec.start_new_attempt(cols.max(20), rows.max(5));
        (rec.host.clone(), rec.jump_host.clone(), rec.creds.clone(), rec.attempt)
    };
    app.set_status(status, StatusKind::Info);
    app.force_redraw = true;
    spawn_connect_task(app, session_id, attempt, host, jump_host, creds, ssh_tx);
}

/// 认证失败恢复确认完成后，使用当前内存凭据重试。
fn retry_session_with_current_creds(
    app: &mut App,
    session_id: SessionId,
    ssh_tx: &mpsc::UnboundedSender<SshEvent>,
) {
    let target = app.record_by_id(session_id).map(|r| r.host.target()).unwrap_or_else(|| "会话".to_string());
    retry_session_with_current_creds_and_status(
        app,
        session_id,
        format!(
            "正在重试 {target}（认证恢复，第 {} 次）...",
            app.record_by_id(session_id).map(|r| r.attempt + 1).unwrap_or(1)
        ),
        ssh_tx,
    );
}

/// 为已有会话记录启动一次连接尝试（首次或重连）。
fn spawn_connect_task(
    app: &mut App,
    session_id: SessionId,
    attempt: u32,
    host: windterm_tui::config::HostConfig,
    jump_host: Option<windterm_tui::config::HostConfig>,
    creds: SessionCreds,
    ssh_tx: &mpsc::UnboundedSender<SshEvent>,
) {
    let known = app.config.known_hosts.get(&host.known_hosts_key()).cloned();
    // 代理按跳选择：有 ProxyJump 时仅跳板机使用代理（跳板 host proxy_url > general.ssh_proxy），
    // 目标 proxy_url 被忽略；无跳板机时目标 host proxy_url > general.ssh_proxy。
    let target_proxy = if jump_host.is_some() { None } else { app.proxy_connect_plan(&host, &creds) };
    let jump = jump_host.map(|j| {
        let known_fingerprint = app.config.known_hosts.get(&j.known_hosts_key()).cloned();
        let proxy = app.proxy_connect_plan(&j, &creds);
        ssh::JumpConnect {
            host: j,
            password: creds.jump_password.clone(),
            key_passphrase: creds.jump_key_passphrase.clone(),
            known_fingerprint,
            proxy,
        }
    });
    let timeout_secs = app.config.general.connect_timeout_secs.max(1);
    let (cols, rows) = app
        .record_by_id(session_id)
        .map(|r| r.term.size())
        .unwrap_or((app.term_size.0.max(20), app.term_size.1.max(5)));
    let cancel = CancelHandle::new();
    if let Some(rec) = app.record_by_id_mut(session_id) {
        rec.connect_cancel = Some(cancel.clone());
    }
    let req = ConnectRequest {
        host,
        password: creds.password.clone(),
        key_passphrase: creds.key_passphrase.clone(),
        jump,
        proxy: target_proxy,
        cols: cols.max(20),
        rows: rows.max(5),
    };
    let opts = ConnectOptions {
        session_id,
        attempt,
        role: Role::Target,
        known_fingerprint: known,
        connect_timeout: Duration::from_secs(timeout_secs),
        keepalive_interval_secs: app.config.general.keepalive_interval_secs,
        keepalive_max_misses: app.config.general.keepalive_max_misses,
        events: ssh_tx.clone(),
        cancel: Some(cancel),
    };
    let tx = ssh_tx.clone();
    let registry = app.forward_registry.clone();
    let task = tokio::spawn(async move {
        match ssh::connect_with_options_in_registry(req, opts, Some(registry)).await {
            Ok(session) => {
                let _ = tx.send(SshEvent::Ready { session_id, attempt, session: Box::new(session) });
            }
            Err(_) => {
                // connect_with_options 已保证发送一次 Disconnected。
            }
        }
    });
    if let Some(rec) = app.record_by_id_mut(session_id) {
        rec.cancel = Some(task.abort_handle());
    }
}

/// 主动 `X` 断开：置 user_closed → 有界 ≤2s 关闭 → 取消任务/流 → Disconnected（保留记录与终端内容）。
async fn disconnect_active(app: &mut App) {
    let Some(idx) = app.active else { return };
    let Some(rec) = app.sessions.get(idx) else { return };
    let id = rec.id;
    if !rec.state.is_active_for_quit() {
        return;
    }
    {
        let rec = &mut app.sessions[idx];
        rec.user_closed = true;
    }
    {
        let rec = &mut app.sessions[idx];
        if let Some(live) = rec.live() {
            let _ = tokio::time::timeout(Duration::from_secs(2), live.close()).await;
            live.cancel_transport();
        }
    }
    let had_sftp = app.sftp_visible && app.sftp_runtimes.contains_key(&id);
    {
        let rec = &mut app.sessions[idx];
        if let Some(cancel) = &rec.connect_cancel {
            cancel.cancel();
        }
        if let Some(task) = rec.cancel.take() {
            task.abort();
        }
        rec.reload_sftp_after_reconnect = had_sftp;
        rec.mark_disconnected(None);
    }
    app.drop_credential_requests_for(id);
    app.stop_sftp_runtime(id).await;
    app.stop_forwards_for_session(id, true).await;
    app.force_redraw = true;
    app.set_status("已断开连接", StatusKind::Info);
}

/// 关闭指定会话：取消任务、有界关闭传输、移除记录并清理凭据/SFTP/active。
async fn close_session_by_id(app: &mut App, id: SessionId) {
    let Some(idx) = app.record_index_by_id(id) else { return };
    {
        let rec = &mut app.sessions[idx];
        rec.user_closed = true;
        if let Some(cancel) = &rec.connect_cancel {
            cancel.cancel();
        }
        if let Some(task) = rec.cancel.take() {
            task.abort();
        }
        if let Some(live) = rec.live() {
            let _ = tokio::time::timeout(Duration::from_secs(2), live.close()).await;
            live.cancel_transport();
        }
    }
    app.stop_sftp_runtime(id).await;
    app.stop_forwards_for_session(id, false).await;
    app.remove_session_record(id);
    app.set_status("会话已关闭", StatusKind::Info);
}

/// `[` / `]` 循环切换当前工作区 Tab（含恢复的待连接占位），并在需要时重载 SFTP。
async fn switch_active_session(app: &mut App, delta: isize, app_tx: &mpsc::UnboundedSender<AppEvent>) {
    let tabs = app.tab_entries();
    if !tabs.is_empty() && app.active_workspace().root.is_some() {
        if tabs.len() <= 1 {
            return;
        }
        let cur = app.active_workspace().root_active_tab().unwrap_or(0) as isize;
        let next = (cur + delta).rem_euclid(tabs.len() as isize) as usize;
        let _ = app.activate_tab_index(next);
    } else {
        let indices = app.tab_session_indices();
        if indices.is_empty() {
            return;
        }
        let cur_pos =
            app.active.and_then(|active| indices.iter().position(|i| *i == active)).unwrap_or(0) as isize;
        let next_pos = (cur_pos + delta).rem_euclid(indices.len() as isize) as usize;
        let _ = app.activate_session_index(indices[next_pos]);
    }
    let need_sftp = app.sftp_visible
        && app.active_session().is_some_and(|r| r.is_connected())
        && app.active_session().is_some_and(|r| !app.sftp_runtimes.contains_key(&r.id));
    if need_sftp {
        if let Some(id) = app.active_session().map(|r| r.id) {
            app.open_sftp_session(id, app_tx).await;
        }
    }
}

/// `R` 手动重连：对 Live 先关闭，再以同一 SessionId、attempt+1 新建尝试（清空终端）。
async fn reconnect_active(app: &mut App, ssh_tx: &mpsc::UnboundedSender<SshEvent>) {
    let Some(idx) = app.active else { return };
    let Some(rec) = app.sessions.get(idx) else { return };
    let id = rec.id;
    if rec.state == SessionState::Pending || rec.state == SessionState::Authenticating {
        return; // 正在连接/等待认证中，避免重叠尝试
    }
    if rec.auth_failure_kind.is_some() {
        // 认证失败后的 R：清除被拒旧秘密，按 §11.3 重新解析（单配对自动/多配对重选/未配对全列）。
        if let Some(rec) = app.record_by_id_mut(id) {
            if let Some(slot) = rec.auth_failure_slot.clone() {
                rec.creds.clear_hop(slot.role);
            } else {
                rec.creds.clear_hop(Role::Target);
            }
        }
        app.drop_credential_requests_for(id);
        app.modal = None;
        start_connect_flow(
            app,
            windterm_tui::app::ConnectionOrigin::RetrySession { session_id: id },
            None,
            None,
            ssh_tx,
        );
        return;
    }
    {
        let rec = &mut app.sessions[idx];
        rec.user_closed = false;
        if let Some(cancel) = &rec.connect_cancel {
            cancel.cancel();
        }
        if let Some(live) = rec.live() {
            let _ = tokio::time::timeout(Duration::from_secs(2), live.close()).await;
            live.cancel_transport();
        }
        if let Some(task) = rec.cancel.take() {
            task.abort();
        }
    }
    let had_sftp = app.sftp_visible && app.sftp_runtimes.contains_key(&id);
    app.drop_credential_requests_for(id);
    app.stop_sftp_runtime(id).await;
    app.stop_forwards_for_session(id, true).await;
    let (cols, rows) = app.term_size;
    let (host, jump_host, creds, attempt) = {
        let rec = &mut app.sessions[idx];
        rec.start_new_attempt(cols.max(20), rows.max(5));
        rec.reload_sftp_after_reconnect = had_sftp;
        (rec.host.clone(), rec.jump_host.clone(), rec.creds.clone(), rec.attempt)
    };
    app.set_status(format!("正在重连 {} ...", host.target()), StatusKind::Info);
    spawn_connect_task(app, id, attempt, host, jump_host, creds, ssh_tx);
}

/// 打开 / 关闭 SFTP 面板（仅活动会话 Live 可用；每会话独立 runtime）。
async fn toggle_sftp(app: &mut App, app_tx: &mpsc::UnboundedSender<AppEvent>) {
    if !app.active_sftp_allowed() {
        app.set_status("当前会话未连接，无法打开 SFTP", StatusKind::Info);
        return;
    }
    if app.sftp_visible {
        // 隐藏面板：保留该会话 runtime（切换回来或再次按 s 可直接复用）。
        app.sftp_visible = false;
        app.ensure_focus_visible();
        app.force_redraw = true;
        return;
    }
    let Some(id) = app.active_session().map(|r| r.id) else {
        app.set_sftp_needs_connection();
        return;
    };
    if app.sftp_runtimes.get(&id).is_some_and(|rt| rt.session.is_some()) {
        app.sftp_visible = true;
        app.ensure_focus_visible();
        app.force_redraw = true;
        return;
    }
    app.open_sftp_session(id, app_tx).await;
}

/// 导入 `~/.ssh/config`（成功后保存配置）。
fn import_ssh_config(app: &mut App, cfg_path: &std::path::Path) {
    let Some(path) = windterm_tui::ssh_config::default_path() else {
        app.set_status("找不到 ~/.ssh/config", StatusKind::Error);
        return;
    };
    import_ssh_config_from(app, &path, cfg_path);
}

/// 从指定路径导入 ssh config 并保存配置（便于测试注入路径，不触碰真实用户目录）。
fn import_ssh_config_from(app: &mut App, path: &std::path::Path, cfg_path: &std::path::Path) {
    match windterm_tui::ssh_config::parse_file(path) {
        Ok(entries) => {
            let before = app.hosts.len();
            let summary = windterm_tui::ssh_config::import_entries(&entries, &mut app.hosts);
            if summary.added == 0
                && summary.updated == 0
                && summary.created_jumps.is_empty()
                && summary.skipped.is_empty()
                && app.hosts.len() == before
            {
                app.set_status("~/.ssh/config 里没有可导入的主机", StatusKind::Info);
                return;
            }
            let changed = app.hosts.len() != before || summary.updated > 0;
            let line = summary.summary_line();
            if changed {
                match app.save_config(cfg_path) {
                    Ok(()) => {
                        let kind = if summary.added == 0 && summary.updated == 0 {
                            StatusKind::Info
                        } else {
                            StatusKind::Success
                        };
                        app.set_status(line, kind);
                    }
                    Err(e) => app.set_status(e, StatusKind::Error),
                }
            } else {
                app.set_status(line, StatusKind::Info);
            }
        }
        Err(e) => app.set_status(format!("读取 ~/.ssh/config 失败: {e}"), StatusKind::Error),
    }
}

/// 当前用户名。
fn whoami() -> String {
    std::env::var("USER").or_else(|_| std::env::var("LOGNAME")).unwrap_or_else(|_| "root".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windterm_tui::app::Mode;
    use windterm_tui::config::HostConfig;
    use windterm_tui::session::SessionState;
    use windterm_tui::ssh::SshFailure;

    fn app_with_pending() -> (App, SessionId) {
        let mut cfg = AppConfig::default();
        let host = HostConfig::new("h1", "alpha", "127.0.0.1");
        cfg.hosts.push(host.clone());
        let mut app = App::new(cfg, None);
        let id = app.create_session_record(host);
        (app, id)
    }

    #[test]
    fn keyboard_protocol_probe_env_and_attempt_logic_are_conservative() {
        struct FailingWriter;
        impl std::io::Write for FailingWriter {
            fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::new(std::io::ErrorKind::BrokenPipe, "test writer closed"))
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        assert!(!terminal_env_suggests_keyboard_protocol(Some("xterm-256color"), None, false));
        assert!(!terminal_env_suggests_keyboard_protocol(None, Some("iTerm.app"), false));
        assert!(terminal_env_suggests_keyboard_protocol(Some("xterm-kitty"), None, false));
        assert!(terminal_env_suggests_keyboard_protocol(Some("xterm-256color"), Some("WezTerm"), false));
        assert!(terminal_env_suggests_keyboard_protocol(Some("foot"), None, false));
        assert!(terminal_env_suggests_keyboard_protocol(None, None, true));

        assert!(!should_attempt_keyboard_enhancement(false, false));
        assert!(should_attempt_keyboard_enhancement(true, false));
        assert!(should_attempt_keyboard_enhancement(false, true));
        assert!(should_attempt_keyboard_enhancement(true, true));

        // 探测失败且未显式标记时不写入任何协议序列，auto 保持 Alt 回退。
        let mut output = Vec::new();
        let pushed =
            should_attempt_keyboard_enhancement(false, false) && push_keyboard_enhancement(&mut output);
        assert!(!pushed);
        assert!(output.is_empty());
        assert!(!push_keyboard_enhancement(&mut FailingWriter), "push 写入失败必须安全返回 false");
    }

    #[test]
    fn keyboard_protocol_push_and_restore_sequence_use_expected_flags_and_order() {
        let expected_flags = KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
            .union(KeyboardEnhancementFlags::REPORT_ALL_KEYS_AS_ESCAPE_CODES);
        assert_eq!(KEYBOARD_ENHANCEMENT_FLAGS, expected_flags);

        let mut expected_push = Vec::new();
        execute!(&mut expected_push, PushKeyboardEnhancementFlags(KEYBOARD_ENHANCEMENT_FLAGS)).unwrap();
        let mut actual_push = Vec::new();
        assert!(push_keyboard_enhancement(&mut actual_push));
        assert_eq!(actual_push, expected_push);

        let mut expected_pop = Vec::new();
        execute!(&mut expected_pop, PopKeyboardEnhancementFlags).unwrap();
        let mut expected_leave = Vec::new();
        execute!(&mut expected_leave, LeaveAlternateScreen, DisableMouseCapture).unwrap();
        let mut expected_with_pop = expected_pop.clone();
        expected_with_pop.extend_from_slice(&expected_leave);

        let mut actual_with_pop = Vec::new();
        write_terminal_restore_commands(&mut actual_with_pop, true).unwrap();
        assert_eq!(actual_with_pop, expected_with_pop, "先 Pop 键盘协议再离开 alternate screen");

        let mut actual_without_pop = Vec::new();
        write_terminal_restore_commands(&mut actual_without_pop, false).unwrap();
        assert_eq!(actual_without_pop, expected_leave, "未 push 时不得发 Pop");
    }

    #[test]
    fn terminal_cleanup_guard_only_runs_while_armed() {
        let mut guard = TerminalCleanupGuard::new();
        assert!(guard.armed);
        assert!(!guard.keyboard_protocol_pushed);
        guard.mark_keyboard_protocol_pushed();
        assert!(guard.keyboard_protocol_pushed);
        guard.disarm();
        drop(guard);
    }

    #[tokio::test]
    async fn close_session_removes_pending_record_and_cleans_up() {
        let (mut app, id) = app_with_pending();
        assert_eq!(app.sessions.len(), 1);
        assert_eq!(app.active, Some(0));
        close_session_by_id(&mut app, id).await;
        assert!(app.record_by_id(id).is_none());
        assert!(app.sessions.is_empty());
        assert_eq!(app.active, None);
        assert!(app.status.as_ref().is_some_and(|s| s.text.contains("会话已关闭")));
    }

    #[tokio::test]
    async fn confirm_close_workspace_stops_sessions_cleans_sftp_and_switches() {
        let mut app = App::new(AppConfig::default(), None);
        let id1 = app.create_session_record(HostConfig::new("h1", "alpha", "10.0.0.1"));
        let p1 = app.pane_for_session(id1).unwrap();

        app.workspaces.switch(2);
        let id2 = app.create_session_record(HostConfig::new("h2", "beta", "10.0.0.2"));
        let p2 = app.pane_for_session(id2).unwrap();
        app.sftp_runtimes
            .insert(id2, windterm_tui::app::SftpRuntime::for_test(id2, "/home/user", Vec::new()));

        let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
        confirm_action(
            &mut app,
            ConfirmAction::CloseWorkspace { workspace: 2, panes: vec![p2], sessions: vec![id2] },
            &tx,
        )
        .await;

        assert!(app.workspaces.workspace(2).is_none());
        assert_eq!(app.workspaces.active, 1);
        assert_eq!(app.focused_pane, Some(p1));
        assert_eq!(app.active_session().map(|rec| rec.id), Some(id1));
        assert!(app.record_by_id(id2).is_none());
        assert!(!app.sftp_runtimes.contains_key(&id2));
        assert!(!app.sftp_resume_cwd.contains_key(&id2));
    }

    #[tokio::test]
    async fn disconnect_keeps_record_with_readonly_state() {
        let (mut app, id) = app_with_pending();
        app.record_by_id_mut(id).unwrap().term.feed(b"keep-me\r\n");
        app.sftp_visible = true;
        app.sftp_runtimes.insert(id, windterm_tui::app::SftpRuntime::for_test(id, "/home/user", Vec::new()));
        disconnect_active(&mut app).await;
        let rec = app.record_by_id(id).unwrap();
        assert_eq!(rec.state, SessionState::Disconnected);
        assert!(rec.user_closed);
        assert!(rec.reload_sftp_after_reconnect, "断开前 SFTP 打开时应标记重连后恢复");
        assert!(rec.term.visible_lines().iter().any(|l| l.contains("keep-me")));
        assert!(matches!(rec.conn, windterm_tui::session::SessionConn::Disconnected));
        assert!(!app.sftp_runtimes.contains_key(&id), "断开应停止旧 SFTP runtime");
        assert_eq!(app.sftp_resume_cwd.get(&id).map(String::as_str), Some("/home/user"));
        assert!(app.status.as_ref().is_some_and(|s| s.text.contains("已断开")));
    }

    #[tokio::test]
    async fn reconnect_resets_attempt_and_term_for_failed_record() {
        let (mut app, id) = app_with_pending();
        {
            let rec = app.record_by_id_mut(id).unwrap();
            rec.term.feed(b"old-output\r\n");
            rec.mark_failed(SshFailure::ConnectionClosed);
        }
        let (tx, _rx) = mpsc::unbounded_channel::<SshEvent>();
        reconnect_active(&mut app, &tx).await;
        let rec = app.record_by_id(id).unwrap();
        assert_eq!(rec.attempt, 2, "手动重连应新建 attempt");
        assert_eq!(rec.state, SessionState::Pending);
        assert!(rec.last_error.is_none());
        assert!(rec.term.is_empty(), "重连应清空旧终端内容");
        assert!(app.status.as_ref().is_some_and(|s| s.text.contains("正在重连")));
        // 清理后台连接任务（不等待真实网络结果）。
        app.remove_session_record(id);
    }

    #[tokio::test]
    async fn do_connect_stores_vault_key_passphrase_in_session_creds_for_reconnect() {
        use windterm_tui::vault::{Credential, Vault};
        let dir = tempfile::tempdir().unwrap();
        let vpath = dir.path().join("vault.bin");
        let mut vault = Vault::create(&vpath, "master").unwrap();
        let mut cred = Credential::named("keyhost", "keyuser");
        cred.key_passphrase = Some("kp-secret".into());
        let cred_id = vault.add_credential(cred);
        vault.save().unwrap();
        let vault = Vault::open(&vpath, "master").unwrap();

        let mut host = HostConfig::new("h1", "alpha", "127.0.0.1");
        host.port = 1;
        host.username = "wrong".into();
        host.auth = windterm_tui::config::AuthKind::Key;
        host.private_key_path = Some("/tmp/fake-encrypted-key".into());
        host.credential_refs = vec![cred_id];
        let mut cfg = AppConfig::default();
        cfg.hosts.push(host);
        let mut app = App::new(cfg, Some(vault));
        let (tx, _rx) = mpsc::unbounded_channel::<SshEvent>();
        do_connect(&mut app, "h1", None, &tx);
        let rec = app.sessions.first().expect("do_connect 应立即创建 Pending 记录");
        assert_eq!(rec.state, SessionState::Pending);
        assert_eq!(rec.host.username, "keyuser", "凭证用户名应覆盖主机用户名");
        assert_eq!(
            rec.creds.key_passphrase.as_ref().map(|s| s.as_str()),
            Some("kp-secret"),
            "vault 取用的私钥口令应存入 SessionCreds"
        );
        assert!(!format!("{rec:?}").contains("kp-secret"), "Debug 不应泄露口令");
        let id = rec.id;
        app.remove_session_record(id);
    }

    #[test]
    fn import_ssh_config_persists_to_explicit_config_path() {
        let dir = tempfile::tempdir().unwrap();
        let ssh_cfg = dir.path().join("ssh_config");
        std::fs::write(&ssh_cfg, "Host imported\n  HostName 192.0.2.10\n  Port 2222\n  User alice\n")
            .unwrap();
        let cfg_path = dir.path().join("config.toml");
        let mut app = App::new(AppConfig::default(), None);
        import_ssh_config_from(&mut app, &ssh_cfg, &cfg_path);
        assert_eq!(app.hosts.len(), 1);
        assert_eq!(app.hosts[0].name, "imported");
        let saved = AppConfig::load(&cfg_path).unwrap();
        assert_eq!(saved.hosts.len(), 1, "导入后应写入显式配置路径");
        assert_eq!(saved.hosts[0].host, "192.0.2.10");
        assert_eq!(saved.hosts[0].port, 2222);
        assert_eq!(saved.hosts[0].username, "alice");
    }

    #[test]
    fn import_ssh_config_with_jump_creates_jump_entry_and_saves() {
        let dir = tempfile::tempdir().unwrap();
        let ssh_cfg = dir.path().join("ssh_config");
        std::fs::write(
            &ssh_cfg,
            "Host jump\n  HostName 10.9.0.1\n  Port 2200\n  User ops\n             Host web db\n  HostName 10.9.0.2\n  User deploy\n  ProxyJump jump\n             Host wild *.example.com\n  HostName 10.9.0.3\n  ProxyJump ops@10.9.0.1:2200\n             Host bad\n  HostName 10.9.0.4\n  ProxyJump a,b\n             Host pc\n  HostName 10.9.0.5\n  ProxyCommand nc %h %p\n",
        )
        .unwrap();
        let cfg_path = dir.path().join("config.toml");
        let mut app = App::new(AppConfig::default(), None);
        import_ssh_config_from(&mut app, &ssh_cfg, &cfg_path);
        // web/db 共享跳板机；wild 也引用同一跳板机；bad/pc 被跳过。
        let names: Vec<&str> = app.hosts.iter().map(|h| h.name.as_str()).collect();
        assert!(
            names.contains(&"jump")
                && names.contains(&"web")
                && names.contains(&"db")
                && names.contains(&"wild"),
            "names={names:?} status={:?}",
            app.status.as_ref().map(|s| s.text.clone())
        );
        assert!(!names.contains(&"bad") && !names.contains(&"pc"));
        let web = app.hosts.iter().find(|h| h.name == "web").unwrap();
        let db = app.hosts.iter().find(|h| h.name == "db").unwrap();
        let jump_id = web.proxy_jump.as_deref().expect("web 应有跳板机");
        assert_eq!(db.proxy_jump.as_deref(), Some(jump_id));
        let jump = app.hosts.iter().find(|h| h.id == jump_id).unwrap();
        assert_eq!((jump.host.as_str(), jump.port, jump.username.as_str()), ("10.9.0.1", 2200, "ops"));
        let status = app.status.as_ref().unwrap().text.clone();
        assert!(status.contains("跳过"), "{status}");
        // 导入后保存配置。
        let saved = AppConfig::load(&cfg_path).unwrap();
        assert_eq!(saved.hosts.len(), app.hosts.len());
        assert!(saved.hosts.iter().any(|h| h.proxy_jump.as_deref() == Some(jump_id)));
    }

    #[tokio::test]
    async fn do_connect_warns_when_target_proxy_url_is_ignored_with_jump() {
        let mut cfg = AppConfig::default();
        let mut jump = HostConfig::new("jump", "jumphost", "127.0.0.1");
        jump.port = 1;
        jump.username = "root".into();
        let mut target = HostConfig::new("target", "target", "127.0.0.1");
        target.port = 1;
        target.username = "root".into();
        target.proxy_jump = Some("jump".into());
        target.proxy_url = "http://127.0.0.1:9999".into();
        cfg.hosts.push(target);
        cfg.hosts.push(jump);
        let mut app = App::new(cfg, None);
        let (tx, _rx) = mpsc::unbounded_channel::<SshEvent>();
        do_connect(&mut app, "target", None, &tx);
        let status = app.status.as_ref().map(|s| s.text.clone()).unwrap_or_default();
        assert!(status.contains("忽略") && status.contains("代理"), "{status}");
        let rec = app.sessions.first().expect("应创建会话记录");
        assert!(rec.jump_host.is_some(), "应保存跳板机快照");
        let id = rec.id;
        app.remove_session_record(id);
    }

    #[tokio::test]
    async fn auto_reconnect_timer_sends_due_event_and_can_be_aborted() {
        let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();
        let handle = spawn_reconnect_timer(Duration::from_millis(10), 42, 3, &tx);
        let ev = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .expect("定时任务应触发")
            .expect("事件通道应打开");
        match ev {
            AppEvent::ReconnectDue { session_id, attempt } => {
                assert_eq!((session_id, attempt), (42, 3));
            }
            other => panic!("期望 ReconnectDue：{other:?}"),
        }
        handle.await.unwrap();

        // 取消：立即 abort 后不再发送到点事件。
        let handle2 = spawn_reconnect_timer(Duration::from_secs(30), 43, 4, &tx);
        handle2.abort();
        let err =
            tokio::time::timeout(Duration::from_secs(1), handle2).await.expect("应快速结束").unwrap_err();
        assert!(err.is_cancelled());
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(rx.try_recv().is_err(), "已取消的延迟任务不应再发送事件");
    }

    #[tokio::test]
    async fn reconnect_due_starts_new_attempt_and_resets_state() {
        let mut cfg = AppConfig::default();
        cfg.general.auto_reconnect = true;
        cfg.general.auto_reconnect_max_attempts = 1;
        let mut app = App::new(cfg, None);
        let mut host = HostConfig::new("h1", "alpha", "127.0.0.1");
        host.port = 1;
        host.username = "root".into();
        app.hosts.push(host.clone());
        let id = app.create_session_record(host);
        app.record_by_id_mut(id).unwrap().term.feed(b"old\r\n");
        let plan = app.on_ssh_disconnected(id, 1, SshFailure::ConnectionClosed).expect("应计划重连");
        assert_eq!(plan.attempt, 2);
        let (tx, _rx) = mpsc::unbounded_channel::<SshEvent>();
        // attempt 不匹配的延迟事件应被忽略。
        handle_reconnect_due(&mut app, id, 99, &tx);
        assert_eq!(app.record_by_id(id).unwrap().state, SessionState::Reconnecting);
        handle_reconnect_due(&mut app, id, 2, &tx);
        let rec = app.record_by_id(id).unwrap();
        assert_eq!(rec.state, SessionState::Pending, "延迟到点后应进入新的连接尝试");
        assert_eq!(rec.attempt, 2);
        assert!(rec.term.is_empty());
        assert!(app.status.as_ref().unwrap().text.contains("正在重连"));
        app.remove_session_record(id);
    }

    #[tokio::test]
    async fn disconnect_and_manual_reconnect_cancel_timer_and_reset_auto_counter() {
        let mut cfg = AppConfig::default();
        cfg.general.auto_reconnect = true;
        cfg.general.auto_reconnect_max_attempts = 2;
        let mut app = App::new(cfg, None);
        let mut host = HostConfig::new("h1", "alpha", "127.0.0.1");
        host.port = 1;
        host.username = "root".into();
        app.hosts.push(host.clone());
        let id = app.create_session_record(host);
        let plan = app.on_ssh_disconnected(id, 1, SshFailure::ConnectionClosed).unwrap();
        assert_eq!(plan.attempt, 2);
        assert_eq!(app.record_by_id(id).unwrap().auto_reconnect_attempts, 1);
        // X 主动断开：取消定时任务、置 user_closed，不进入自动重连。
        let timer = tokio::spawn(async { tokio::time::sleep(Duration::from_secs(30)).await });
        app.record_by_id_mut(id).unwrap().cancel = Some(timer.abort_handle());
        disconnect_active(&mut app).await;
        assert!(timer.await.unwrap_err().is_cancelled(), "X 应取消延迟重连任务");
        let rec = app.record_by_id(id).unwrap();
        assert_eq!(rec.state, SessionState::Disconnected);
        assert!(rec.user_closed);

        // R 手动重连：重置自动计数，attempt+1，清空终端。
        {
            let rec = app.record_by_id_mut(id).unwrap();
            rec.auto_reconnect_attempts = 2;
            rec.term.feed(b"old\r\n");
        }
        let (tx, _rx) = mpsc::unbounded_channel::<SshEvent>();
        reconnect_active(&mut app, &tx).await;
        let rec = app.record_by_id(id).unwrap();
        assert_eq!(rec.state, SessionState::Pending);
        assert_eq!(rec.auto_reconnect_attempts, 0, "手动 R 应重置自动重连计数");
        assert_eq!(rec.attempt, 3, "手动 R 在当前 attempt=2 基础上 +1");
        assert!(rec.term.is_empty());
        app.remove_session_record(id);
    }

    #[tokio::test]
    async fn do_connect_auto_uses_single_paired_vault_password() {
        use windterm_tui::vault::{Credential, Vault};
        let dir = tempfile::tempdir().unwrap();
        let vpath = dir.path().join("vault.bin");
        let mut vault = Vault::create(&vpath, "master").unwrap();
        let cred_id = vault.add_credential(Credential::with_password("pwcred", "pwuser", "vault-pw"));
        vault.save().unwrap();
        let vault = Vault::open(&vpath, "master").unwrap();
        let mut host = HostConfig::new("h1", "alpha", "127.0.0.1");
        host.port = 1;
        host.username = "wrong".into();
        host.credential_refs = vec![cred_id.clone()];
        let mut cfg = AppConfig::default();
        cfg.hosts.push(host);
        let mut app = App::new(cfg, Some(vault));
        let (tx, _rx) = mpsc::unbounded_channel::<SshEvent>();
        do_connect(&mut app, "h1", None, &tx);
        let rec = app.sessions.first().expect("应创建 Pending 记录");
        assert_eq!(rec.host.username, "pwuser", "凭证用户名应生效");
        assert_eq!(
            rec.creds.password.as_ref().map(|s| s.as_str()),
            Some("vault-pw"),
            "恰好 1 个有效配对凭证时应自动使用其密码"
        );
        assert_eq!(
            rec.creds.credential_id_for(Role::Target, CredentialKind::Password),
            Some(cred_id.as_str()),
            "槽位元数据只记录来源 id，不记录秘密"
        );
        let id = rec.id;
        app.remove_session_record(id);
    }

    #[tokio::test]
    async fn close_session_by_id_aborts_tasks_cleans_sftp_and_clamps_active() {
        let (mut app, id1) = app_with_pending();
        let host2 = HostConfig::new("h2", "beta", "127.0.0.1");
        let id2 = app.create_session_record(host2);
        app.active = Some(0);
        let cancel = CancelHandle::new();
        let task = tokio::spawn(async { tokio::time::sleep(Duration::from_secs(30)).await });
        {
            let rec = app.record_by_id_mut(id1).unwrap();
            rec.cancel = Some(task.abort_handle());
            rec.connect_cancel = Some(cancel.clone());
        }
        app.sftp_visible = true;
        app.focus = windterm_tui::app::Focus::Sftp;
        app.sftp_runtimes.insert(id1, windterm_tui::app::SftpRuntime::for_test(id1, "/home", Vec::new()));
        close_session_by_id(&mut app, id1).await;
        assert!(cancel.is_cancelled(), "关闭应取消底层流");
        let res = tokio::time::timeout(Duration::from_secs(1), task).await.expect("任务应被 abort");
        assert!(res.unwrap_err().is_cancelled());
        assert!(app.record_by_id(id1).is_none());
        assert_eq!(app.sessions.len(), 1);
        assert_eq!(app.sessions[0].id, id2);
        assert_eq!(app.active, Some(0), "active 应 clamp 到剩余记录");
        assert!(!app.sftp_runtimes.contains_key(&id1) && !app.sftp_visible);
        assert_eq!(app.sftp_resume_cwd.get(&id1).map(String::as_str), Some("/home"));
        assert_eq!(app.focus, windterm_tui::app::Focus::Terminal);
        assert!(app.status.as_ref().is_some_and(|s| s.text.contains("会话已关闭")));
    }

    #[tokio::test]
    async fn confirm_close_session_action_removes_record() {
        let (mut app, id) = app_with_pending();
        let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
        confirm_action(&mut app, ConfirmAction::CloseSession(id), &tx).await;
        assert!(app.record_by_id(id).is_none());
        assert!(app.sessions.is_empty());
        assert_eq!(app.active, None);
        assert!(app.status.as_ref().is_some_and(|s| s.text.contains("会话已关闭")));
    }

    #[tokio::test]
    async fn switch_active_session_cycles_and_wraps() {
        let mut cfg = AppConfig::default();
        let mut app = App::new(cfg.clone(), None);
        for name in ["a", "b", "c"] {
            let h = HostConfig::new(name, name, "127.0.0.1");
            cfg.hosts.push(h.clone());
            app.create_session_record(h);
        }
        let (app_tx, _app_rx) = mpsc::unbounded_channel::<AppEvent>();
        assert_eq!(app.active, Some(2));
        switch_active_session(&mut app, 1, &app_tx).await;
        assert_eq!(app.active, Some(0));
        switch_active_session(&mut app, -1, &app_tx).await;
        assert_eq!(app.active, Some(2));
        switch_active_session(&mut app, -1, &app_tx).await;
        assert_eq!(app.active, Some(1));
    }
    #[tokio::test]
    async fn toggle_sftp_hides_panel_but_keeps_runtime_for_session() {
        let mut app = App::new(AppConfig::default(), None);
        let id = 7;
        app.sftp_visible = true;
        app.sftp_runtimes.insert(id, windterm_tui::app::SftpRuntime::for_test(id, "/home/user", Vec::new()));
        let (app_tx, _app_rx) = mpsc::unbounded_channel::<AppEvent>();
        toggle_sftp(&mut app, &app_tx).await;
        assert!(!app.sftp_visible, "再次切换应隐藏 SFTP 面板");
        assert!(app.sftp_runtimes.contains_key(&id), "隐藏面板不应销毁 runtime/传输");
    }

    #[tokio::test]
    async fn exec_action_sftp_upload_opens_local_browser_and_download_queues_selected_file() {
        use windterm_tui::app::SftpRuntime;
        use windterm_tui::sftp::SftpEntry;
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = AppConfig::default();
        cfg.general.download_dir = dir.path().display().to_string();
        let mut app = App::new(cfg, None);
        app.sftp_runtimes.insert(
            7,
            SftpRuntime::for_test(
                7,
                "/home/u",
                vec![SftpEntry {
                    name: "a.txt".into(),
                    path: "/home/u/a.txt".into(),
                    is_dir: false,
                    size: 1,
                    permissions: None,
                }],
            ),
        );
        let (ssh_tx, _ssh_rx) = mpsc::unbounded_channel::<SshEvent>();
        let (app_tx, _app_rx) = mpsc::unbounded_channel::<AppEvent>();
        let cfg_path = dir.path().join("config.toml");

        exec_action(&mut app, Action::SftpUpload { session: 7 }, &ssh_tx, &app_tx, &cfg_path).await;
        match app.modal.as_ref() {
            Some(Modal::LocalBrowser(lb)) => {
                assert_eq!(lb.session, 7);
                assert_eq!(lb.remote_dir, "/home/u");
                assert_eq!(lb.cwd, dir.path());
            }
            other => panic!("SftpUpload 应打开本地浏览器：{other:?}"),
        }
        app.modal = None;

        exec_action(
            &mut app,
            Action::SftpDownload { session: 7, remote: String::new() },
            &ssh_tx,
            &app_tx,
            &cfg_path,
        )
        .await;
        let rt = &app.sftp_runtimes[&7];
        assert_eq!(rt.queue.len(), 1, "下载任务应进入队列");
        match &rt.queue[0].kind {
            windterm_tui::transfer::TransferJobKind::Download { remote, local_dir } => {
                assert_eq!(remote, "/home/u/a.txt", "remote 为空时应下载当前选中条目");
                assert_eq!(local_dir, dir.path(), "下载目录应来自 config.general.download_dir");
            }
            other => panic!("期望下载任务：{other:?}"),
        }
    }

    // ---- v0.3/v0.4 配对登录与认证失败恢复（主流程） -----------------------

    fn vault_app(
        hosts: Vec<windterm_tui::config::HostConfig>,
        creds: Vec<(&str, windterm_tui::vault::Credential)>,
    ) -> (App, tempfile::TempDir, PathBuf, String) {
        let dir = tempfile::tempdir().unwrap();
        let master = format!("master-{}", rand::random::<u64>());
        let vpath = dir.path().join("vault.bin");
        let mut vault = Vault::create(&vpath, &master).unwrap();
        for (id, cred) in creds {
            vault.set(id, cred);
        }
        vault.save().unwrap();
        let vault = Vault::open(&vpath, &master).unwrap();
        let cfg = AppConfig { hosts, ..Default::default() };
        let app = App::new(cfg, Some(vault));
        let cfg_path = dir.path().join("config.toml");
        (app, dir, cfg_path, master)
    }

    #[tokio::test]
    async fn preconnect_single_pair_auto_and_missing_secret_prompt_without_session() {
        use windterm_tui::vault::Credential;
        let secret = format!("auto-{}", rand::random::<u64>());
        let mut host = HostConfig::new("h1", "web", "127.0.0.1");
        host.port = 1;
        host.username = "fallback".into();
        host.credential_refs = vec!["cred-1".into()];
        let mut missing = HostConfig::new("h2", "missing", "127.0.0.1");
        missing.port = 1;
        missing.username = "fallback".into();
        missing.credential_refs = vec!["cred-nopw".into()];
        let (mut app, _dir, _cfg, _master) = vault_app(
            vec![host, missing],
            vec![
                ("cred-1", Credential::with_password("生产", "deploy", &secret)),
                ("cred-nopw", Credential::named("无密码", "ops")),
            ],
        );
        let (tx, _rx) = mpsc::unbounded_channel::<SshEvent>();
        do_connect(&mut app, "h1", None, &tx);
        let rec = app.sessions.first().expect("单配对应立即创建 Pending 会话");
        assert_eq!(rec.state, SessionState::Pending);
        assert_eq!(rec.host.username, "deploy", "单配对自动使用凭证用户名");
        assert_eq!(rec.creds.password.as_ref().map(|s| s.as_str()), Some(secret.as_str()));
        assert_eq!(rec.creds.credential_id_for(Role::Target, CredentialKind::Password), Some("cred-1"));
        let status = app.status.as_ref().unwrap().text.clone();
        assert!(status.contains("凭证：生产") && !status.contains(&secret), "{status}");
        let id = rec.id;
        app.remove_session_record(id);

        // 单配对但缺密码：仅弹该缺失项手动输入，不创建会话；空输入拒绝，Esc 取消。
        do_connect(&mut app, "h2", None, &tx);
        assert!(app.sessions.is_empty(), "缺秘密预输入前不得创建 Pending 会话");
        match app.modal.as_ref() {
            Some(Modal::TextInput(t)) => {
                assert!(matches!(t.target, TextTarget::PreConnectSecret { .. }));
                assert!(!t.title.contains("选择凭证"));
            }
            other => panic!("{other:?}"),
        }
        app.handle_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Enter,
            crossterm::event::KeyModifiers::NONE,
        ));
        assert!(matches!(app.modal, Some(Modal::TextInput(_))), "空输入应保持弹窗并拒绝");
        assert!(app.sessions.is_empty());
        app.handle_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Esc,
            crossterm::event::KeyModifiers::NONE,
        ));
        assert!(app.modal.is_none());
        assert!(app.sessions.is_empty());
    }

    #[tokio::test]
    async fn preconnect_multi_pair_chooser_lists_only_pairs_and_cancel_creates_nothing() {
        use windterm_tui::vault::Credential;
        let s1 = format!("a-{}", rand::random::<u64>());
        let s2 = format!("b-{}", rand::random::<u64>());
        let mut host = HostConfig::new("h1", "web", "127.0.0.1");
        host.port = 1;
        host.credential_refs = vec!["cred-a".into(), "cred-b".into()];
        let (mut app, _dir, cfg_path, _master) = vault_app(
            vec![host],
            vec![
                ("cred-a", Credential::with_password("配对A", "ua", &s1)),
                ("cred-b", Credential::with_password("配对B", "ub", &s2)),
                ("cred-unpaired", Credential::with_password("未配对", "uc", "unused")),
            ],
        );
        let (tx, _rx) = mpsc::unbounded_channel::<SshEvent>();
        let (app_tx, _app_rx) = mpsc::unbounded_channel::<AppEvent>();
        do_connect(&mut app, "h1", None, &tx);
        assert!(app.sessions.is_empty(), "多配对在确认前不得创建 Pending/空会话");
        match app.modal.as_ref() {
            Some(Modal::LoginCredentialChooser(c)) => {
                assert!(c.title.contains("web"));
                assert_eq!(c.items.len(), 2, "仅列配对凭证，不列手动/未配对");
                assert!(c.items.iter().any(|i| i.label.contains("配对A（ua）")));
                assert!(c.items.iter().any(|i| i.label.contains("配对B（ub）")));
                assert!(!c.items.iter().any(|i| i.label.contains("未配对")));
            }
            other => panic!("{other:?}"),
        }
        // Esc 取消：不建记录、不建 Pending。
        app.handle_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Esc,
            crossterm::event::KeyModifiers::NONE,
        ));
        assert!(app.modal.is_none());
        assert!(app.sessions.is_empty());

        // 重新打开并选择第二个配对凭证 → 按所选凭证用户名/密码登录。
        do_connect(&mut app, "h1", None, &tx);
        app.handle_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Down,
            crossterm::event::KeyModifiers::NONE,
        ));
        let actions = app.handle_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Enter,
            crossterm::event::KeyModifiers::NONE,
        ));
        let (origin, cred_id) = match actions.as_slice() {
            [Action::ConfirmLoginCredential { origin, credential_id }] => {
                (origin.clone(), credential_id.clone())
            }
            other => panic!("{other:?}"),
        };
        assert_eq!(cred_id.as_deref(), Some("cred-b"));
        exec_action(
            &mut app,
            Action::ConfirmLoginCredential { origin, credential_id: cred_id },
            &tx,
            &app_tx,
            &cfg_path,
        )
        .await;
        let rec = app.sessions.first().expect("选择后创建会话");
        assert_eq!(rec.state, SessionState::Pending);
        assert_eq!(rec.host.username, "ub");
        assert_eq!(rec.creds.password.as_ref().map(|s| s.as_str()), Some(s2.as_str()));
        app.remove_session_record(rec.id);
    }

    #[tokio::test]
    async fn jump_pairing_is_independent_and_jump_multi_picker_filters_only_jump_pairs() {
        use windterm_tui::vault::Credential;
        let target_pw = format!("t-{}", rand::random::<u64>());
        let jump_pw1 = format!("j1-{}", rand::random::<u64>());
        let jump_pw2 = format!("j2-{}", rand::random::<u64>());
        let mut target = HostConfig::new("target", "target", "127.0.0.1");
        target.port = 1;
        target.username = "fallback-t".into();
        target.proxy_jump = Some("jump".into());
        target.credential_refs = vec!["cred-target".into()];
        let mut jump = HostConfig::new("jump", "bastion", "127.0.0.1");
        jump.port = 1;
        jump.username = "fallback-j".into();
        jump.credential_refs = vec!["cred-j1".into(), "cred-j2".into()];
        let (mut app, _dir, _cfg, _master) = vault_app(
            vec![target, jump],
            vec![
                ("cred-target", Credential::with_password("目标凭证", "tuser", &target_pw)),
                ("cred-j1", Credential::with_password("跳板一", "juser1", &jump_pw1)),
                ("cred-j2", Credential::with_password("跳板二", "juser2", &jump_pw2)),
                ("cred-unpaired", Credential::with_password("未配对", "other", "unused")),
            ],
        );
        let (tx, _rx) = mpsc::unbounded_channel::<SshEvent>();
        do_connect(&mut app, "target", None, &tx);
        let rec = app.sessions.first().expect("目标单配对自动连接，跳板多配对稍后选择");
        assert_eq!(rec.host.username, "tuser");
        assert_eq!(rec.creds.password.as_ref().map(|s| s.as_str()), Some(target_pw.as_str()));
        assert!(rec.creds.jump_password.is_none(), "跳板多配对不应静默选择");
        let jump_host = rec.jump_host.clone().unwrap();
        assert_eq!(jump_host.username, "fallback-j");
        let session_id = rec.id;
        let (reply, _reply_rx) = tokio::sync::oneshot::channel();
        app.enqueue_credential_request(CredentialRequest {
            request_id: 99,
            session_id,
            attempt: 1,
            role: Role::Jump,
            host_label: "跳板机 bastion".into(),
            kind: CredentialKind::Password,
            username_hint: Some("fallback-j".into()),
            reply,
        });
        match app.modal.as_ref() {
            Some(Modal::Credentials(c)) => {
                assert!(c.title.contains("bastion"), "{}", c.title);
                let labels: Vec<&str> = c.items.iter().map(|i| i.label.as_str()).collect();
                assert!(labels.iter().any(|l| l.contains("跳板一（juser1）")), "{labels:?}");
                assert!(labels.iter().any(|l| l.contains("跳板二（juser2）")), "{labels:?}");
                assert!(!labels.iter().any(|l| l.contains("目标凭证") || l.contains("未配对")), "{labels:?}");
                assert_eq!(*labels.last().unwrap(), "手动输入密码…");
            }
            other => panic!("{other:?}"),
        }
        // 取消跳板选择：走统一取消清理，不留下 Pending。
        app.handle_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Esc,
            crossterm::event::KeyModifiers::NONE,
        ));
        app.on_ssh_disconnected(session_id, 1, SshFailure::Cancelled);
        assert_ne!(app.record_by_id(session_id).unwrap().state, SessionState::Pending);
    }

    #[tokio::test]
    async fn auth_failure_reenter_n_does_not_update_vault_y_updates_only_secret_and_reconnects() {
        use windterm_tui::vault::Credential;
        let old = format!("old-{}", rand::random::<u64>());
        let new1 = format!("new1-{}", rand::random::<u64>());
        let new2 = format!("new2-{}", rand::random::<u64>());
        let mut host = HostConfig::new("h1", "web", "127.0.0.1");
        host.port = 1;
        host.username = "fallback".into();
        host.credential_refs = vec!["cred-1".into()];
        let (mut app, _dir, cfg_path, master) = vault_app(
            vec![host.clone()],
            vec![("cred-1", Credential::with_password("生产", "deploy", &old))],
        );
        let (tx, _ssh_rx) = mpsc::unbounded_channel::<SshEvent>();
        let (app_tx, mut app_rx) = mpsc::unbounded_channel::<AppEvent>();
        let id = app.create_session_record(host);
        let slot = windterm_tui::session::CredentialSlot::target("h1", "web", CredentialKind::Password);
        {
            let rec = app.record_by_id_mut(id).unwrap();
            rec.creds.password = Some(Zeroizing::new(old.clone()));
            rec.creds.set_source(windterm_tui::session::CredentialSourceMeta {
                slot: slot.clone(),
                credential_id: Some("cred-1".into()),
                credential_name: Some("生产".into()),
                manual: false,
            });
            rec.last_credential_slot = Some(slot.clone());
        }
        app.active = Some(0);
        app.mode = Mode::Terminal;
        app.on_ssh_disconnected(
            id,
            1,
            SshFailure::Auth("目标主机密码被拒：用户 deploy 的密码被 127.0.0.1 拒绝".into()),
        );
        assert_eq!(app.mode, Mode::Command);
        assert!(app.record_by_id(id).unwrap().auth_failure_kind.is_some());

        // 失败页 p → 重新输入 → 输入随机一次性新密码。
        app.handle_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('p'),
            crossterm::event::KeyModifiers::NONE,
        ));
        assert!(matches!(app.modal, Some(Modal::AuthRecovery(_))));
        app.handle_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Enter,
            crossterm::event::KeyModifiers::NONE,
        ));
        assert!(matches!(app.modal, Some(Modal::TextInput(_))));
        for c in new1.chars() {
            app.handle_key(crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char(c),
                crossterm::event::KeyModifiers::NONE,
            ));
        }
        let actions = app.handle_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Enter,
            crossterm::event::KeyModifiers::NONE,
        ));
        for action in actions {
            exec_action(&mut app, action, &tx, &app_tx, &cfg_path).await;
        }
        assert!(matches!(app.modal, Some(Modal::Confirm(_))));
        assert_eq!(
            Vault::open(&dir_vault_path(&_dir), &master).unwrap().password("cred-1"),
            Some(old.as_str()),
            "y 之前不得写库"
        );
        // 默认 N：Enter 不写库，仅以内存新密码重试同一会话。
        let actions = app.handle_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Enter,
            crossterm::event::KeyModifiers::NONE,
        ));
        for action in actions {
            exec_action(&mut app, action, &tx, &app_tx, &cfg_path).await;
        }
        let rec = app.record_by_id(id).unwrap();
        assert_eq!(rec.state, SessionState::Pending);
        assert_eq!(rec.attempt, 2, "同一会话新 attempt");
        assert!(rec.term.is_empty(), "恢复重试应清空旧终端");
        assert_eq!(rec.creds.password.as_ref().map(|s| s.as_str()), Some(new1.as_str()));
        assert_eq!(rec.auto_reconnect_attempts, 0);
        assert_eq!(
            Vault::open(&dir_vault_path(&_dir), &master).unwrap().password("cred-1"),
            Some(old.as_str()),
            "N 不更新凭据库"
        );

        // 再次失败并输入 new2 → 明确选择 y → 更新凭据库对应密码后重连。
        app.on_ssh_disconnected(
            id,
            2,
            SshFailure::Auth("目标主机密码被拒：用户 deploy 的密码被 127.0.0.1 拒绝".into()),
        );
        app.active = Some(app.record_index_by_id(id).unwrap());
        app.handle_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('p'),
            crossterm::event::KeyModifiers::NONE,
        ));
        app.handle_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Enter,
            crossterm::event::KeyModifiers::NONE,
        ));
        for c in new2.chars() {
            app.handle_key(crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char(c),
                crossterm::event::KeyModifiers::NONE,
            ));
        }
        let actions = app.handle_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Enter,
            crossterm::event::KeyModifiers::NONE,
        ));
        for action in actions {
            exec_action(&mut app, action, &tx, &app_tx, &cfg_path).await;
        }
        let actions = app.handle_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('y'),
            crossterm::event::KeyModifiers::NONE,
        ));
        for action in actions {
            exec_action(&mut app, action, &tx, &app_tx, &cfg_path).await;
        }
        let after = Vault::open(&dir_vault_path(&_dir), &master).unwrap();
        assert_eq!(after.password("cred-1"), Some(new2.as_str()), "y 才更新库");
        assert_eq!(after.username("cred-1"), Some("deploy"));
        assert_eq!(after.get("cred-1").unwrap().name, "生产");
        let ev = tokio::time::timeout(Duration::from_secs(1), app_rx.recv())
            .await
            .expect("应发送 AuthRetryNow")
            .unwrap();
        assert!(matches!(ev, AppEvent::AuthRetryNow { session_id } if session_id == id));
        retry_session_with_current_creds(&mut app, id, &tx);
        let rec = app.record_by_id(id).unwrap();
        assert_eq!(rec.state, SessionState::Pending);
        assert_eq!(rec.attempt, 3);
        assert_eq!(rec.creds.password.as_ref().map(|s| s.as_str()), Some(new2.as_str()));
        app.remove_session_record(id);
    }

    fn dir_vault_path(dir: &tempfile::TempDir) -> PathBuf {
        dir.path().join("vault.bin")
    }

    #[tokio::test]
    async fn reconnect_after_auth_failure_reresolves_single_multi_and_zero_pairs() {
        use windterm_tui::vault::Credential;
        // 单配对 R：清旧秘密后从库重新取更新值，并明确提示使用配对凭证。
        let old = format!("old-{}", rand::random::<u64>());
        let updated = format!("updated-{}", rand::random::<u64>());
        let mut host = HostConfig::new("h1", "web", "127.0.0.1");
        host.port = 1;
        host.username = "fallback".into();
        host.credential_refs = vec!["cred-1".into()];
        let (mut app, dir, _cfg, _master) = vault_app(
            vec![host.clone()],
            vec![("cred-1", Credential::with_password("生产", "deploy", &old))],
        );
        let (tx, _rx) = mpsc::unbounded_channel::<SshEvent>();
        let id = app.create_session_record(host);
        {
            let rec = app.record_by_id_mut(id).unwrap();
            rec.creds.password = Some(Zeroizing::new(old.clone()));
            rec.last_credential_slot =
                Some(windterm_tui::session::CredentialSlot::target("h1", "web", CredentialKind::Password));
        }
        app.active = Some(0);
        app.on_ssh_disconnected(
            id,
            1,
            SshFailure::Auth("目标主机密码被拒：用户 deploy 的密码被 127.0.0.1 拒绝".into()),
        );
        // 模拟用户/库中密码已更新。
        {
            let v = app.vault.as_mut().unwrap();
            let mut c = v.get("cred-1").unwrap().clone();
            c.password = Some(updated.clone());
            v.set("cred-1", c);
            v.save().unwrap();
        }
        reconnect_active(&mut app, &tx).await;
        let rec = app.record_by_id(id).unwrap();
        assert_eq!(rec.state, SessionState::Pending);
        assert_eq!(rec.attempt, 2);
        assert_eq!(rec.creds.password.as_ref().map(|s| s.as_str()), Some(updated.as_str()));
        assert!(app.status.as_ref().unwrap().text.contains("将使用配对凭证"));
        app.remove_session_record(id);

        // 多配对 R：重新弹仅含配对凭证的选择框；取消保持 Failed。
        let mut mh = HostConfig::new("h2", "multi", "127.0.0.1");
        mh.port = 1;
        mh.credential_refs = vec!["c1".into(), "c2".into()];
        let (mut app2, _dir2, _cfg2, _m2) = vault_app(
            vec![mh.clone()],
            vec![
                ("c1", Credential::with_password("一", "u1", "p1")),
                ("c2", Credential::with_password("二", "u2", "p2")),
                ("c3", Credential::with_password("未配对", "u3", "p3")),
            ],
        );
        let (tx2, _rx2) = mpsc::unbounded_channel::<SshEvent>();
        let id2 = app2.create_session_record(mh);
        app2.active = Some(0);
        app2.on_ssh_disconnected(
            id2,
            1,
            SshFailure::Auth("目标主机密码被拒：用户 u1 的密码被 127.0.0.1 拒绝".into()),
        );
        reconnect_active(&mut app2, &tx2).await;
        assert_eq!(app2.record_by_id(id2).unwrap().state, SessionState::Failed);
        match app2.modal.as_ref() {
            Some(Modal::LoginCredentialChooser(c)) => {
                assert_eq!(c.items.len(), 2, "只列配对凭证");
                assert!(c.items.iter().all(|i| i.label != "未配对（u3）"));
            }
            other => panic!("{other:?}"),
        }
        app2.handle_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Esc,
            crossterm::event::KeyModifiers::NONE,
        ));
        assert_eq!(app2.record_by_id(id2).unwrap().state, SessionState::Failed);
        assert_eq!(app2.record_by_id(id2).unwrap().attempt, 1);
        let _ = dir;

        // 0 配对 R：走完整列表交互（此处确认进入 Pending 且不带旧密码）。
        let mut zh = HostConfig::new("h3", "zero", "127.0.0.1");
        zh.port = 1;
        zh.username = "root".into();
        let (mut app3, _dir3, _cfg3, _m3) = vault_app(vec![zh.clone()], vec![]);
        let (tx3, _rx3) = mpsc::unbounded_channel::<SshEvent>();
        let id3 = app3.create_session_record(zh);
        app3.active = Some(0);
        app3.on_ssh_disconnected(
            id3,
            1,
            SshFailure::Auth("目标主机密码被拒：用户 root 的密码被 127.0.0.1 拒绝".into()),
        );
        reconnect_active(&mut app3, &tx3).await;
        let rec3 = app3.record_by_id(id3).unwrap();
        assert_eq!(rec3.state, SessionState::Pending);
        assert_eq!(rec3.attempt, 2);
        assert!(rec3.creds.password.is_none());
    }
    #[tokio::test]
    async fn restore_auto_connect_only_auto_attaches_safe_key_placeholders() {
        use windterm_tui::persist::{
            load_workspace_file, restore_workspace_snapshot, save_workspace_state, WorkspaceLoad,
        };

        let dir = tempfile::tempdir().unwrap();
        let mut cfg = AppConfig::default();
        let mut key = HostConfig::new("key", "keyhost", "127.0.0.1");
        key.port = 1;
        key.username = "root".into();
        key.auth = windterm_tui::config::AuthKind::Key;
        key.private_key_path = Some("/nonexistent/wtui-test-key".into());
        let mut pw = HostConfig::new("pw", "pw-host", "127.0.0.1");
        pw.port = 1;
        pw.username = "root".into();
        cfg.hosts.push(key.clone());
        cfg.hosts.push(pw.clone());
        let mut orig = App::new(cfg.clone(), None);
        orig.create_session_record(key.clone());
        let pw_pane_host = orig.create_session_record(pw.clone());
        let pw_pane = orig.pane_for_session(pw_pane_host).unwrap();
        save_workspace_state(&orig, dir.path()).unwrap();
        let WorkspaceLoad::Loaded(snapshot) = load_workspace_file(dir.path()).unwrap() else { panic!() };

        let mut app = App::new(cfg, None);
        restore_workspace_snapshot(&mut app, &snapshot, dir.path()).unwrap();
        let (tx, _rx) = mpsc::unbounded_channel::<SshEvent>();
        auto_connect_restored_panes(&mut app, &tx);
        assert_eq!(app.sessions.len(), 1, "仅安全公钥占位自动连接");
        assert_eq!(app.sessions[0].host_id, "key");
        let key_pane = app.pane_for_session(app.sessions[0].id).unwrap();
        assert!(app.active_workspace().panes[&key_pane].session_id.is_some());
        assert!(app.active_workspace().panes[&pw_pane].session_id.is_none(), "密码主机仍为待连接占位");
        let id = app.sessions[0].id;
        app.remove_session_record(id);
    }

    #[tokio::test]
    async fn switch_active_session_cycles_restored_placeholder_tabs() {
        use windterm_tui::persist::{
            load_workspace_file, restore_workspace_snapshot, save_workspace_state, WorkspaceLoad,
        };

        let dir = tempfile::tempdir().unwrap();
        let mut cfg = AppConfig::default();
        for i in 0..2 {
            let mut h = HostConfig::new(format!("h{i}"), format!("host{i}"), "127.0.0.1");
            h.port = 1;
            h.username = "root".into();
            cfg.hosts.push(h);
        }
        let mut orig = App::new(cfg.clone(), None);
        let id1 = orig.create_session_record(orig.hosts[0].clone());
        let p1 = orig.pane_for_session(id1).unwrap();
        let id2 = orig.create_session_record(orig.hosts[1].clone());
        let p2 = orig.pane_for_session(id2).unwrap();
        save_workspace_state(&orig, dir.path()).unwrap();
        let WorkspaceLoad::Loaded(snapshot) = load_workspace_file(dir.path()).unwrap() else { panic!() };
        let mut app = App::new(cfg, None);
        restore_workspace_snapshot(&mut app, &snapshot, dir.path()).unwrap();
        assert_eq!(app.tab_entries().len(), 2);
        assert_eq!(app.active_workspace().root_active_tab(), Some(1));
        let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
        switch_active_session(&mut app, 1, &tx).await;
        assert_eq!(app.active_workspace().root_active_tab(), Some(0));
        assert_eq!(app.focused_pane, Some(p1));
        assert!(app.sessions.is_empty(), "切换待连接占位不得创建会话");
        switch_active_session(&mut app, -1, &tx).await;
        assert_eq!(app.active_workspace().root_active_tab(), Some(1));
        assert_eq!(app.focused_pane, Some(p2));
    }
}
