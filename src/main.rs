//! windterm-tui 入口。
//!
//! 负责：命令行参数 → 配置/凭据加载 → 终端初始化 → 事件循环 → 动作执行。

use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use clap::Parser;
use crossterm::event::{DisableMouseCapture, EnableMouseCapture};
use crossterm::execute;
use crossterm::terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::Rect;
use ratatui::Terminal;
use tokio::sync::mpsc;

use windterm_tui::app::{
    Action, App, AppEvent, ConfirmAction, CredentialSource, CredentialTarget, HostEditorModal, Modal,
    SftpEvent, SftpPanel, StatusKind, TextInputModal, TextTarget,
};
use windterm_tui::config::AppConfig;
use windterm_tui::forward::ForwardsFile;
use windterm_tui::prompt;
use windterm_tui::session::{SessionCreds, SessionId, SessionState};
use windterm_tui::sftp::SftpClient;
use windterm_tui::ssh::{
    self, CancelHandle, ConnectOptions, ConnectRequest, CredentialAnswer, CredentialKind, CredentialRequest,
    Role, SshEvent,
};
use windterm_tui::ui;
use windterm_tui::vault::Vault;
use zeroize::Zeroizing;

/// 类 WindTerm 的 TUI SSH 客户端。
#[derive(Parser, Debug)]
#[command(name = "wtui", version, about, long_about = None)]
struct Cli {
    /// 使用指定的配置文件（默认 ~/.config/windterm-tui/config.toml）。
    #[arg(long, value_name = "PATH")]
    config: Option<PathBuf>,

    /// 使用指定的凭据库文件（默认 ~/.config/windterm-tui/vault.bin）。
    #[arg(long, value_name = "PATH")]
    vault: Option<PathBuf>,

    /// 不使用凭据库，也不提示主密码。
    #[arg(long)]
    no_vault: bool,

    /// 打开调试日志（写到 stderr）。
    #[arg(long)]
    verbose: bool,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    if cli.verbose {
        env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    }

    let paths = windterm_tui::resolve_paths(cli.config.as_deref(), cli.vault.as_deref())?;
    let cfg_path = paths.config.clone();
    let vault_file = paths.vault.clone();
    let _ = (&paths.config_root, &paths.forwards);

    let config = AppConfig::load(&cfg_path)?;
    let vault = unlock_vault(&vault_file, cli.no_vault)?;
    let forwards = match ForwardsFile::load(&paths.forwards) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("{e}");
            ForwardsFile::default()
        }
    };

    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    runtime.block_on(run(config, vault, cfg_path, paths.forwards, forwards))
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
) -> Result<()> {
    let mut app = App::new(config, vault);
    app.set_config_path(cfg_path.clone());
    app.set_forwards(forwards, Some(forwards_path));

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

    // 读取终端输入的独立线程。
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

    // 初始化终端。
    let mut stdout = std::io::stdout();
    enable_raw_mode()?;
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;
    terminal.hide_cursor()?;
    // 用真实终端尺寸初始化，避免第一帧尺寸不同步。
    if let Ok((w, h)) = crossterm::terminal::size() {
        app.term_size = (w, h);
    }

    let result = event_loop(&mut terminal, &mut app, &mut app_rx, &ssh_tx, &app_tx, &cfg_path).await;
    // 退出程序：停止全部转发监听并 best-effort 取消远端转发。
    app.stop_all_forwards().await;

    // 恢复终端。
    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen, DisableMouseCapture)?;
    terminal.show_cursor()?;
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
) -> Result<()> {
    loop {
        // 1. 等待事件（最多 60ms 一轮，保证界面刷新）。
        tokio::select! {
            ev = app_rx.recv() => {
                let Some(ev) = ev else { break };
                let actions = match ev {
                    AppEvent::Input(e) => app.handle_event(e),
                    AppEvent::Ssh(e) => handle_ssh_event(app, e, app_tx).await,
                    AppEvent::Sftp(e) => handle_sftp_event(app, e),
                    AppEvent::ReconnectDue { session_id, attempt } => {
                        handle_reconnect_due(app, session_id, attempt, ssh_tx);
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
        app.expire_status(Instant::now());
        app.show_next_credential_request();

        // 2. 检测远端 shell 里的密码提示。
        if app.modal.is_none() && app.detect_password_prompt() {
            if let Some(session) = app.active_session().map(|r| r.id) {
                app.open_credential_picker(CredentialTarget::ShellPrompt { session }, "选择密码（远端提示）");
            }
        }

        // 3. 同步终端尺寸。
        sync_terminal_size(app).await;

        // 4. 绘制。
        terminal.draw(|f| ui::draw(f, app))?;

        if app.quit {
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
                if reload_sftp && app.active_session().is_some_and(|r| r.id == session_id) {
                    open_sftp_for_active(app).await;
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

/// 处理 SFTP 后台事件。
fn handle_sftp_event(app: &mut App, ev: SftpEvent) -> Vec<Action> {
    match ev {
        SftpEvent::Home { session, path } => {
            if let Some(p) = app.sftp.as_mut() {
                if p.session == session {
                    p.cwd = path;
                }
            }
            app.clear_sftp_filter();
            Vec::new()
        }
        SftpEvent::Listed { session, entries } => {
            if let Some(p) = app.sftp.as_mut() {
                if p.session == session {
                    p.entries = entries;
                    p.selected = 0;
                    p.busy = false;
                    p.message = None;
                }
            }
            // 进入目录 / 刷新完成后清空 SFTP 过滤。
            app.clear_sftp_filter();
            Vec::new()
        }
        SftpEvent::Progress { session, done, total } => {
            if let Some(p) = app.sftp.as_mut() {
                if p.session == session {
                    let pct = done.checked_mul(100).and_then(|d| d.checked_div(total)).unwrap_or(0);
                    p.message = Some(format!("进度 {done}/{total} 字节（{pct}%）"));
                }
            }
            Vec::new()
        }
        SftpEvent::Done { session, message } => {
            if let Some(p) = app.sftp.as_mut() {
                if p.session == session {
                    p.message = Some(message.clone());
                    p.busy = false;
                }
            }
            app.set_status(message, StatusKind::Success);
            Vec::new()
        }
        SftpEvent::Failed { session, message } => {
            if let Some(p) = app.sftp.as_mut() {
                if p.session == session {
                    p.message = Some(message.clone());
                    p.busy = false;
                }
            }
            app.set_status(message, StatusKind::Error);
            Vec::new()
        }
    }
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
    let mut changed: Vec<SessionId> = Vec::new();
    for rec in &mut app.sessions {
        if rec.term.size() != (cols, rows) {
            rec.term.resize(cols, rows);
            if rec.is_connected() {
                changed.push(rec.id);
            }
        }
    }
    for id in changed {
        if let Some(rec) = app.record_by_id(id) {
            if let Some(live) = rec.live() {
                let _ = live.resize(cols, rows).await;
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
        Action::Disconnect => {
            disconnect_active(app).await;
        }
        Action::CloseSession { session } => {
            close_session_by_id(app, session).await;
        }
        Action::Reconnect => {
            reconnect_active(app, ssh_tx).await;
        }
        Action::NextSession => {
            switch_active_session(app, 1).await;
        }
        Action::PrevSession => {
            switch_active_session(app, -1).await;
        }
        Action::ReloadSftpForActive => {
            if app.sftp_visible && app.active_sftp_allowed() {
                open_sftp_for_active(app).await;
            }
        }
        Action::ToggleSftp => {
            toggle_sftp(app).await;
        }
        Action::NewHost => {
            app.modal = Some(Modal::HostEditor(HostEditorModal::for_new_host(whoami())));
        }
        Action::EditHost => {
            if let Some(h) = app.hosts.get(app.selected_host).cloned() {
                let credential_name = app.host_credential(&h).map(|c| c.name.clone());
                app.modal = Some(Modal::HostEditor(HostEditorModal::for_existing(&h, credential_name)));
            }
        }
        Action::DeleteHost => {
            if let Some(h) = app.hosts.get(app.selected_host).cloned() {
                app.modal = Some(Modal::Confirm(windterm_tui::app::ConfirmModal {
                    message: format!("确定要删除主机 “{}” 吗？", h.name),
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
        Action::SubmitMasterPassword { .. } => {
            app.set_status("主密码只能在启动时输入", StatusKind::Error);
        }
        Action::PickCredential { item, target } => match item.source {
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
                            CredentialKind::Password | CredentialKind::ProxyPassword => c.password.clone(),
                            CredentialKind::KeyPassphrase => c.key_passphrase.clone(),
                        };
                        (secret, username)
                    })
                    .unwrap_or((None, None));
                let answer = secret.map(|s| CredentialAnswer { username, secret: Zeroizing::new(s) });
                app.apply_credential(target, answer).await;
            }
        },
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
            submit_text_input(app, input, target, app_tx, cfg_path).await;
        }
        Action::ConfirmAction(action) => {
            confirm_action(app, action, app_tx).await;
        }
        Action::SftpEnterDir { session, path } => {
            app.clear_sftp_filter();
            let dir = if path == ".." {
                windterm_tui::sftp::remote_parent(&current_dir(app, session))
            } else {
                path
            };
            sftp_list(app, app_tx, session, dir);
        }
        Action::SftpRefresh { session } => {
            app.clear_sftp_filter();
            let dir = current_dir(app, session);
            sftp_list(app, app_tx, session, dir);
        }
        Action::SftpUpload { session } => {
            app.modal = Some(Modal::TextInput(TextInputModal {
                title: "上传文件".into(),
                hint: "输入本地文件路径（支持 ~）".into(),
                input: String::new(),
                target: TextTarget::SftpUploadPath { session },
                error: None,
            }));
        }
        Action::SftpDownload { session, remote } => {
            let remote = if remote.is_empty() {
                match app.sftp.as_ref().and_then(|p| p.entries.get(p.selected)) {
                    Some(e) => e.path.clone(),
                    None => return,
                }
            } else {
                remote
            };
            let dir = app.config.general.download_dir.clone();
            let name = windterm_tui::sftp::remote_file_name(&remote).to_string();
            let local = windterm_tui::sftp::join_remote(&dir, &name);
            sftp_download(app, app_tx, session, remote, local);
        }
        Action::SftpMkdir { session } => {
            app.modal = Some(Modal::TextInput(TextInputModal {
                title: "新建目录".into(),
                hint: "输入新目录名".into(),
                input: String::new(),
                target: TextTarget::SftpMkdir { session },
                error: None,
            }));
        }
        Action::SftpRename { session } => {
            let path = match app.sftp.as_ref().and_then(|p| p.entries.get(p.selected)) {
                Some(e) => e.path.clone(),
                None => return,
            };
            app.modal = Some(Modal::TextInput(TextInputModal {
                title: "重命名".into(),
                hint: "输入新的名称".into(),
                input: windterm_tui::sftp::remote_file_name(&path).to_string(),
                target: TextTarget::SftpRename { session, path },
                error: None,
            }));
        }
        Action::SftpRemove { session } => {
            let path = match app.sftp.as_ref().and_then(|p| p.entries.get(p.selected)) {
                Some(e) => e.path.clone(),
                None => return,
            };
            app.modal = Some(Modal::Confirm(windterm_tui::app::ConfirmModal {
                message: format!("确定要删除 {path} 吗？"),
                action: ConfirmAction::DeleteRemote { session, path },
            }));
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
    }
}

/// 当前 SFTP 目录。
fn current_dir(app: &App, session: SessionId) -> String {
    app.sftp
        .as_ref()
        .filter(|p| p.session == session)
        .map(|p| p.cwd.clone())
        .unwrap_or_else(|| ".".to_string())
}

/// 提交文本输入。
async fn submit_text_input(
    app: &mut App,
    input: String,
    target: TextTarget,
    app_tx: &mpsc::UnboundedSender<AppEvent>,
    cfg_path: &std::path::Path,
) {
    match target {
        TextTarget::ManualPassword { target } => {
            let answer = if input.is_empty() {
                None
            } else {
                Some(CredentialAnswer { username: None, secret: Zeroizing::new(input) })
            };
            app.apply_credential(*target, answer).await;
        }
        TextTarget::SetHostKeyPassphrase { host_id } => {
            let _ = app.save_key_passphrase(&host_id, input, cfg_path);
        }
        TextTarget::SftpMkdir { session } => {
            let dir = current_dir(app, session);
            let path = windterm_tui::sftp::join_remote(&dir, &input);
            sftp_mkdir(app, app_tx, session, path);
        }
        TextTarget::SftpRename { session, path } => {
            let dir = windterm_tui::sftp::remote_parent(&path);
            let new_path = windterm_tui::sftp::join_remote(&dir, &input);
            sftp_rename(app, app_tx, session, path, new_path);
        }
        TextTarget::SftpDownloadPath { session, remote } => {
            sftp_download(app, app_tx, session, remote, input);
        }
        TextTarget::SftpUploadPath { session } => {
            let dir = current_dir(app, session);
            let name = std::path::Path::new(&input)
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "upload.bin".to_string());
            let remote = windterm_tui::sftp::join_remote(&dir, &name);
            sftp_upload(app, app_tx, session, input, remote);
        }
    }
}

/// 执行确认动作。
async fn confirm_action(app: &mut App, action: ConfirmAction, app_tx: &mpsc::UnboundedSender<AppEvent>) {
    match action {
        ConfirmAction::DeleteHost(id) => {
            app.hosts.retain(|h| h.id != id);
            if app.selected_host >= app.hosts.len() {
                app.selected_host = app.hosts.len().saturating_sub(1);
            }
            app.set_status("主机已删除", StatusKind::Success);
        }
        ConfirmAction::DeleteRemote { session, path } => {
            sftp_remove(app, app_tx, session, path);
        }
        ConfirmAction::DisconnectSession(id) => {
            app.remove_session_record(id);
        }
        ConfirmAction::CloseSession(id) => {
            close_session_by_id(app, id).await;
        }
        ConfirmAction::Quit => {
            app.quit = true;
        }
    }
}

/// 发起连接：立即创建 Pending 记录并后台连接。
fn do_connect(
    app: &mut App,
    host_id: &str,
    password: Option<String>,
    ssh_tx: &mpsc::UnboundedSender<SshEvent>,
) {
    let Some(host_cfg) = app.hosts.iter().find(|h| h.id == host_id).cloned() else {
        app.set_status("找不到该主机", StatusKind::Error);
        return;
    };
    // 校验并解析跳板机（不存在 / 自引用 / 循环 / 多跳都给出中文错误）。
    let jump_cfg = match windterm_tui::config::resolve_proxy_jump(&app.hosts, &host_cfg) {
        Ok(j) => j,
        Err(msg) => {
            app.set_status(msg, StatusKind::Error);
            return;
        }
    };
    // 有跳板机时忽略目标 proxy_url，并在状态栏警告。
    let ignored_target_proxy = jump_cfg.is_some() && !host_cfg.proxy_url.trim().is_empty();
    if ignored_target_proxy {
        log::warn!("使用跳板机时忽略目标主机的 proxy_url 设置");
    }
    // 绑定凭证的用户名（非空时）优先于 host.username；私钥口令优先取绑定凭证里的。
    let host = app.prepare_host_for_connect(&host_cfg);
    let key_passphrase = app.key_passphrase_for_host(&host_cfg);
    let prepared_jump = jump_cfg.map(|j| {
        let prepared = app.prepare_host_for_connect(&j);
        (prepared, app.key_passphrase_for_host(&j))
    });
    let session_id = app.create_session_record(host.clone());
    if let Some(rec) = app.record_by_id_mut(session_id) {
        rec.creds.key_passphrase = key_passphrase.map(Zeroizing::new);
        if let Some(pw) = password {
            rec.creds.password = Some(Zeroizing::new(pw));
        }
        if let Some((jump_host, jump_kp)) = prepared_jump {
            rec.jump_host = Some(jump_host);
            rec.creds.jump_key_passphrase = jump_kp.map(Zeroizing::new);
        }
    }
    let via = match app.record_by_id(session_id).and_then(|r| r.jump_host.as_ref()) {
        Some(j) if ignored_target_proxy => {
            format!("{}（经跳板机 {}；已忽略目标代理设置）", host.target(), j.display_name())
        }
        Some(j) => format!("{}（经跳板机 {}）", host.target(), j.display_name()),
        None => host.target(),
    };
    app.set_status(format!("正在连接 {via} ..."), StatusKind::Info);
    let (creds, jump_host) =
        app.record_by_id(session_id).map(|r| (r.creds.clone(), r.jump_host.clone())).unwrap_or_default();
    spawn_connect_task(app, session_id, 1, host, jump_host, creds, ssh_tx);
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
    {
        let rec = &mut app.sessions[idx];
        if let Some(cancel) = &rec.connect_cancel {
            cancel.cancel();
        }
        if let Some(task) = rec.cancel.take() {
            task.abort();
        }
        rec.reload_sftp_after_reconnect = false;
        rec.mark_disconnected(None);
    }
    app.drop_credential_requests_for(id);
    app.clear_sftp_for_session(id);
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
    app.stop_forwards_for_session(id, false).await;
    app.remove_session_record(id);
    app.set_status("会话已关闭", StatusKind::Info);
}

/// `[` / `]` 循环切换活动会话，并在需要时重载该会话的 SFTP 面板。
async fn switch_active_session(app: &mut App, delta: isize) {
    if app.sessions.is_empty() {
        return;
    }
    let len = app.sessions.len();
    let cur = app.active.unwrap_or(0) as isize;
    let next = (cur + delta).rem_euclid(len as isize) as usize;
    let need_sftp = app.activate_session_index(next);
    if need_sftp {
        open_sftp_for_active(app).await;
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
    let had_sftp = app.sftp.as_ref().is_some_and(|p| p.session == id) && app.sftp_visible;
    app.drop_credential_requests_for(id);
    app.clear_sftp_for_session(id);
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

/// 打开 / 关闭 SFTP 面板（仅活动会话 Live 可用）。
async fn toggle_sftp(app: &mut App) {
    if !app.active_sftp_allowed() {
        app.set_status("当前会话未连接，无法打开 SFTP", StatusKind::Info);
        return;
    }
    if app.sftp_visible {
        app.sftp_visible = false;
        app.sftp = None;
        app.sftp_client = None;
        app.clear_sftp_filter();
        app.ensure_focus_visible();
        app.force_redraw = true;
        return;
    }
    open_sftp_for_active(app).await;
}

/// 为当前活动且 Live 的会话打开 SFTP 面板。
async fn open_sftp_for_active(app: &mut App) {
    let Some(idx) = app.active else {
        app.set_sftp_needs_connection();
        return;
    };
    let Some(rec) = app.sessions.get(idx) else {
        app.set_sftp_needs_connection();
        return;
    };
    if !rec.is_connected() {
        app.set_status("会话未连接，无法打开 SFTP", StatusKind::Info);
        return;
    }
    let session_id = rec.id;
    if app.sftp.as_ref().is_some_and(|p| p.session == session_id) {
        app.sftp_visible = true;
        app.force_redraw = true;
        return;
    }
    let Some(handle) = app.sessions[idx].live().map(|l| l.handle.clone()) else {
        app.set_sftp_needs_connection();
        return;
    };
    match ssh::open_sftp(&handle).await {
        Ok(session) => {
            let client = SftpClient::start(session);
            app.sftp_client = Some(client);
            app.sftp_visible = true;
            app.clear_sftp_filter();
            app.sftp = Some(SftpPanel {
                session: session_id,
                cwd: String::new(),
                entries: Vec::new(),
                selected: 0,
                show_hidden: app.config.general.show_hidden_files,
                busy: true,
                message: Some("正在连接 SFTP…".into()),
            });
            app.force_redraw = true;
        }
        Err(e) => {
            app.set_status(format!("打开 SFTP 失败: {e}"), StatusKind::Error);
        }
    }
}

/// 列出远程目录。
fn sftp_list(app: &mut App, app_tx: &mpsc::UnboundedSender<AppEvent>, session: SessionId, path: String) {
    let Some(client) = app.sftp_client.clone() else { return };
    let show_hidden = app.sftp.as_ref().map(|p| p.show_hidden).unwrap_or(false);
    let tx = app_tx.clone();
    tokio::spawn(async move {
        let res = client.list(&path, show_hidden).await;
        let _ = tx.send(AppEvent::Sftp(match res {
            Ok(entries) => SftpEvent::Listed { session, entries },
            Err(e) => SftpEvent::Failed { session, message: e },
        }));
    });
}

/// 上传。
fn sftp_upload(
    app: &mut App,
    app_tx: &mpsc::UnboundedSender<AppEvent>,
    session: SessionId,
    local: String,
    remote: String,
) {
    let Some(client) = app.sftp_client.clone() else { return };
    let local_path = windterm_tui::ssh::expand_tilde(&local);
    let tx = app_tx.clone();
    let (ptx, mut prx) = mpsc::unbounded_channel::<(u64, u64)>();
    let ptx2 = tx.clone();
    tokio::spawn(async move {
        while let Some((done, total)) = prx.recv().await {
            let _ = ptx2.send(AppEvent::Sftp(SftpEvent::Progress { session, done, total }));
        }
    });
    tokio::spawn(async move {
        let res = client.upload(&local_path, &remote, Some(ptx)).await;
        let _ = tx.send(AppEvent::Sftp(match res {
            Ok(msg) => SftpEvent::Done { session, message: msg },
            Err(e) => SftpEvent::Failed { session, message: e },
        }));
    });
}

/// 下载。
fn sftp_download(
    app: &mut App,
    app_tx: &mpsc::UnboundedSender<AppEvent>,
    session: SessionId,
    remote: String,
    local: String,
) {
    let Some(client) = app.sftp_client.clone() else { return };
    let local_path = windterm_tui::ssh::expand_tilde(&local);
    let tx = app_tx.clone();
    let (ptx, mut prx) = mpsc::unbounded_channel::<(u64, u64)>();
    let ptx2 = tx.clone();
    tokio::spawn(async move {
        while let Some((done, total)) = prx.recv().await {
            let _ = ptx2.send(AppEvent::Sftp(SftpEvent::Progress { session, done, total }));
        }
    });
    tokio::spawn(async move {
        let res = client.download(&remote, &local_path, Some(ptx)).await;
        let _ = tx.send(AppEvent::Sftp(match res {
            Ok(msg) => SftpEvent::Done { session, message: msg },
            Err(e) => SftpEvent::Failed { session, message: e },
        }));
    });
}

/// 新建目录。
fn sftp_mkdir(app: &mut App, app_tx: &mpsc::UnboundedSender<AppEvent>, session: SessionId, path: String) {
    let Some(client) = app.sftp_client.clone() else { return };
    let tx = app_tx.clone();
    tokio::spawn(async move {
        let res = client.mkdir(&path).await;
        let _ = tx.send(AppEvent::Sftp(match res {
            Ok(msg) => SftpEvent::Done { session, message: msg },
            Err(e) => SftpEvent::Failed { session, message: e },
        }));
    });
}

/// 重命名。
fn sftp_rename(
    app: &mut App,
    app_tx: &mpsc::UnboundedSender<AppEvent>,
    session: SessionId,
    old: String,
    new: String,
) {
    let Some(client) = app.sftp_client.clone() else { return };
    let tx = app_tx.clone();
    tokio::spawn(async move {
        let res = client.rename(&old, &new).await;
        let _ = tx.send(AppEvent::Sftp(match res {
            Ok(msg) => SftpEvent::Done { session, message: msg },
            Err(e) => SftpEvent::Failed { session, message: e },
        }));
    });
}

/// 删除。
fn sftp_remove(app: &mut App, app_tx: &mpsc::UnboundedSender<AppEvent>, session: SessionId, path: String) {
    let Some(client) = app.sftp_client.clone() else { return };
    let tx = app_tx.clone();
    tokio::spawn(async move {
        let res = client.remove(&path).await;
        let _ = tx.send(AppEvent::Sftp(match res {
            Ok(msg) => SftpEvent::Done { session, message: msg },
            Err(e) => SftpEvent::Failed { session, message: e },
        }));
    });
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
    async fn disconnect_keeps_record_with_readonly_state() {
        let (mut app, id) = app_with_pending();
        app.record_by_id_mut(id).unwrap().term.feed(b"keep-me\r\n");
        disconnect_active(&mut app).await;
        let rec = app.record_by_id(id).unwrap();
        assert_eq!(rec.state, SessionState::Disconnected);
        assert!(rec.user_closed);
        assert!(rec.term.visible_lines().iter().any(|l| l.contains("keep-me")));
        assert!(matches!(rec.conn, windterm_tui::session::SessionConn::Disconnected));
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
        host.credential_ref = Some(cred_id);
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
    async fn do_connect_does_not_auto_load_vault_password_for_reconnect() {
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
        host.credential_ref = Some(cred_id);
        let mut cfg = AppConfig::default();
        cfg.hosts.push(host);
        let mut app = App::new(cfg, Some(vault));
        let (tx, _rx) = mpsc::unbounded_channel::<SshEvent>();
        do_connect(&mut app, "h1", None, &tx);
        let rec = app.sessions.first().expect("应创建 Pending 记录");
        assert_eq!(rec.host.username, "pwuser", "凭证用户名仍应生效");
        assert!(rec.creds.password.is_none(), "初始/自动重连不得静默加载未选择过的 vault 密码");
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
        app.sftp = Some(SftpPanel {
            session: id1,
            cwd: "/home".into(),
            entries: Vec::new(),
            selected: 0,
            show_hidden: false,
            busy: false,
            message: None,
        });
        close_session_by_id(&mut app, id1).await;
        assert!(cancel.is_cancelled(), "关闭应取消底层流");
        let res = tokio::time::timeout(Duration::from_secs(1), task).await.expect("任务应被 abort");
        assert!(res.unwrap_err().is_cancelled());
        assert!(app.record_by_id(id1).is_none());
        assert_eq!(app.sessions.len(), 1);
        assert_eq!(app.sessions[0].id, id2);
        assert_eq!(app.active, Some(0), "active 应 clamp 到剩余记录");
        assert!(app.sftp.is_none() && app.sftp_client.is_none() && !app.sftp_visible);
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
        assert_eq!(app.active, Some(2));
        switch_active_session(&mut app, 1).await;
        assert_eq!(app.active, Some(0));
        switch_active_session(&mut app, -1).await;
        assert_eq!(app.active, Some(2));
        switch_active_session(&mut app, -1).await;
        assert_eq!(app.active, Some(1));
    }
}
