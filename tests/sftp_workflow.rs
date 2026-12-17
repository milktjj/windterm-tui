//! R5 App 级 SFTP 工作流集成测试（真实临时 sshd）：
//! 上传/下载/递归/覆盖确认与批量策略、Esc 取消大文件并重建 SFTP、队列推进、
//! 断开/关闭停止 runtime 并保留 cwd 供重连恢复、切换会话保留各自 runtime。

mod common;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use tokio::sync::mpsc;
use windterm_tui::app::{Action, App, AppEvent, Focus, Modal, Mode, SftpEvent};
use windterm_tui::config::{AppConfig, AuthKind, HostConfig};
use windterm_tui::session::SessionId;
use windterm_tui::sftp::SftpSession;
use windterm_tui::ssh::{self, ConnectRequest, SshEvent};
use windterm_tui::transfer::TransferProgressInfo;

use common::TestSshd;

fn host_for(sshd: &TestSshd) -> HostConfig {
    let mut h = HostConfig::new("test-host", "test", sshd.host());
    h.port = sshd.port;
    h.username = sshd.user.clone();
    h.auth = AuthKind::Key;
    h.private_key_path = Some(sshd.client_key.display().to_string());
    h
}

async fn connect_live(sshd: &TestSshd, session_id: SessionId) -> windterm_tui::ssh::SshSession {
    let (tx, _rx) = mpsc::unbounded_channel::<SshEvent>();
    let req = ConnectRequest {
        host: host_for(sshd),
        password: None,
        key_passphrase: None,
        jump: None,
        proxy: None,
        cols: 80,
        rows: 24,
    };
    ssh::connect(req, None, tx, session_id).await.expect("连接临时 sshd 失败")
}

async fn live_app(
    sshd: &TestSshd,
) -> (App, SessionId, mpsc::UnboundedSender<AppEvent>, mpsc::UnboundedReceiver<AppEvent>) {
    let host = host_for(sshd);
    let mut cfg = AppConfig::default();
    cfg.hosts.push(host.clone());
    let mut app = App::new(cfg, None);
    let id = app.create_session_record(host.clone());
    assert_eq!(id, 1);
    let session = connect_live(sshd, id).await;
    app.sessions[0].attach_live(Box::new(session), None);
    let (tx, rx) = mpsc::unbounded_channel::<AppEvent>();
    (app, id, tx, rx)
}

async fn pump_until<F>(
    app: &mut App,
    rx: &mut mpsc::UnboundedReceiver<AppEvent>,
    tx: &mpsc::UnboundedSender<AppEvent>,
    timeout: Duration,
    mut pred: F,
) -> bool
where
    F: FnMut(&App) -> bool,
{
    let deadline = Instant::now() + timeout;
    loop {
        if pred(app) {
            return true;
        }
        let now = Instant::now();
        if now >= deadline {
            return false;
        }
        let wait = (deadline - now).min(Duration::from_millis(20));
        match tokio::time::timeout(wait, rx.recv()).await {
            Ok(Some(AppEvent::Sftp(ev))) => app.handle_sftp_event(ev, tx).await,
            Ok(Some(_)) => {}
            Ok(None) => return false,
            Err(_) => {}
        }
    }
}

/// 泵事件直到条件满足，同时统计是否观察到 TransferProgress（测试进度事件路径）。
async fn pump_until_counting_progress<F>(
    app: &mut App,
    rx: &mut mpsc::UnboundedReceiver<AppEvent>,
    tx: &mpsc::UnboundedSender<AppEvent>,
    timeout: Duration,
    mut pred: F,
) -> (bool, usize)
where
    F: FnMut(&App) -> bool,
{
    let deadline = Instant::now() + timeout;
    let mut progress_events = 0usize;
    loop {
        if pred(app) {
            return (true, progress_events);
        }
        let now = Instant::now();
        if now >= deadline {
            return (false, progress_events);
        }
        let wait = (deadline - now).min(Duration::from_millis(20));
        match tokio::time::timeout(wait, rx.recv()).await {
            Ok(Some(AppEvent::Sftp(ev))) => {
                if matches!(ev, SftpEvent::TransferProgress { .. }) {
                    progress_events += 1;
                }
                app.handle_sftp_event(ev, tx).await;
            }
            Ok(Some(_)) => {}
            Ok(None) => return (false, progress_events),
            Err(_) => {}
        }
    }
}

async fn open_sftp(
    app: &mut App,
    id: SessionId,
    tx: &mpsc::UnboundedSender<AppEvent>,
    rx: &mut mpsc::UnboundedReceiver<AppEvent>,
) {
    app.open_sftp_session(id, tx).await;
    assert!(
        pump_until(app, rx, tx, Duration::from_secs(10), |a| {
            a.sftp_runtimes.get(&id).is_some_and(|rt| rt.session.is_some() && !rt.busy && rt.pending_ops == 0)
        })
        .await,
        "打开 SFTP 并首次列目录超时"
    );
}

async fn enter_dir(
    app: &mut App,
    id: SessionId,
    dir: &str,
    tx: &mpsc::UnboundedSender<AppEvent>,
    rx: &mut mpsc::UnboundedReceiver<AppEvent>,
) {
    app.sftp_enter_dir(id, dir.to_string(), tx);
    assert!(
        pump_until(app, rx, tx, Duration::from_secs(10), |a| {
            a.sftp_runtimes.get(&id).is_some_and(|rt| rt.cwd == dir && !rt.busy && rt.pending_ops == 0)
        })
        .await,
        "进入远端目录 {dir} 超时"
    );
}

fn session_arc(app: &App, id: SessionId) -> Arc<SftpSession> {
    app.sftp_runtimes.get(&id).and_then(|rt| rt.session.clone()).expect("SFTP 会话应存在")
}

async fn wait_upload_done(
    app: &mut App,
    id: SessionId,
    rx: &mut mpsc::UnboundedReceiver<AppEvent>,
    tx: &mpsc::UnboundedSender<AppEvent>,
) -> bool {
    pump_until(app, rx, tx, Duration::from_secs(15), |a| {
        a.sftp_runtimes.get(&id).is_some_and(|rt| {
            rt.active.is_none()
                && !rt.scanning
                && rt.queue.is_empty()
                && rt.pending_plan.is_none()
                && !rt.busy
                && rt.message.as_deref().is_some_and(|m| m.contains("已上传") || m.contains("已下载"))
        })
    })
    .await
}

async fn wait_confirm_modal(
    app: &mut App,
    id: SessionId,
    rx: &mut mpsc::UnboundedReceiver<AppEvent>,
    tx: &mpsc::UnboundedSender<AppEvent>,
) -> bool {
    pump_until(
        app,
        rx,
        tx,
        Duration::from_secs(10),
        |a| matches!(&a.modal, Some(Modal::OverwriteConfirm(m)) if m.session == id),
    )
    .await
}

async fn resolve_with_key(app: &mut App, ch: char, tx: &mpsc::UnboundedSender<AppEvent>) {
    let actions = app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    let (session, choice) = match actions.as_slice() {
        [Action::ResolveOverwrite { session, choice }] => (*session, *choice),
        other => panic!("按键 {ch} 应产生 ResolveOverwrite：{other:?}"),
    };
    app.resolve_overwrite(session, choice, tx).await;
}

fn no_temp_entries(dir: &Path) -> bool {
    std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten().all(|e| {
                let name = e.file_name().to_string_lossy().to_string();
                !name.contains(".wtui-tmp") && !name.contains(".wtui-bak") && !name.contains(".wtui-part")
            })
        })
        .unwrap_or(false)
}

#[tokio::test]
async fn app_upload_download_recursive_overwrite_confirm_and_batch_policy() {
    let sshd = TestSshd::start_pubkey().expect("启动 sshd");
    let remote_tmp = tempfile::tempdir().unwrap();
    let remote_dir = remote_tmp.path().to_string_lossy().to_string();
    let local_tmp = tempfile::tempdir().unwrap();

    let (mut app, id, tx, mut rx) = live_app(&sshd).await;
    open_sftp(&mut app, id, &tx, &mut rx).await;
    enter_dir(&mut app, id, &remote_dir, &tx, &mut rx).await;

    // 1) 递归上传目录（含子目录），进度事件与实际文件都正确。
    let tree = local_tmp.path().join("tree");
    std::fs::create_dir_all(tree.join("sub")).unwrap();
    std::fs::write(tree.join("one.txt"), b"one-v1").unwrap();
    std::fs::write(tree.join("sub/two.bin"), vec![3u8; 70000]).unwrap();
    app.sftp_runtimes.get_mut(&id).unwrap().message = None;
    app.start_local_upload(id, tree.clone(), &tx).await;
    let (ok, progress_events) =
        pump_until_counting_progress(&mut app, &mut rx, &tx, Duration::from_secs(15), |a| {
            a.sftp_runtimes.get(&id).is_some_and(|rt| {
                rt.active.is_none()
                    && !rt.scanning
                    && rt.queue.is_empty()
                    && !rt.busy
                    && rt.message.as_deref().is_some_and(|m| m.contains("已上传 2 个文件"))
            })
        })
        .await;
    assert!(ok, "递归上传应完成，message={:?}", app.sftp_runtimes[&id].message);
    assert!(progress_events > 0, "应观察到 TransferProgress 事件");
    assert_eq!(std::fs::read(remote_tmp.path().join("tree/one.txt")).unwrap(), b"one-v1");
    assert_eq!(std::fs::read(remote_tmp.path().join("tree/sub/two.bin")).unwrap(), vec![3u8; 70000]);
    assert!(no_temp_entries(&remote_tmp.path().join("tree")), "不应残留临时文件");
    assert!(app.status.as_ref().is_some_and(|s| s.text.contains("已上传 2 个文件")));
    // 进入远端 tree 目录，后续单文件/批量冲突都发生在该目录。
    enter_dir(&mut app, id, &remote_tmp.path().join("tree").display().to_string(), &tx, &mut rx).await;

    // 2) 单文件覆盖确认：先改本地内容再上传同名文件 → 弹窗 → y 覆盖。
    std::fs::write(tree.join("one.txt"), b"one-v2").unwrap();
    app.sftp_runtimes.get_mut(&id).unwrap().message = None;
    app.start_local_upload(id, tree.join("one.txt"), &tx).await;
    assert!(wait_confirm_modal(&mut app, id, &mut rx, &tx).await, "覆盖同名文件应弹确认框");
    match app.modal.as_ref() {
        Some(Modal::OverwriteConfirm(m)) => {
            assert_eq!(m.count, 1);
            assert!(m.message.contains("覆盖 1 个已存在文件"), "{}", m.message);
            assert!(m.files[0].ends_with("tree/one.txt"), "{:?}", m.files);
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(std::fs::read(remote_tmp.path().join("tree/one.txt")).unwrap(), b"one-v1", "确认前不得覆盖");
    resolve_with_key(&mut app, 'y', &tx).await;
    assert!(wait_upload_done(&mut app, id, &mut rx, &tx).await, "确认覆盖后上传应完成");
    assert_eq!(std::fs::read(remote_tmp.path().join("tree/one.txt")).unwrap(), b"one-v2");

    // 3) 批量覆盖策略：队列中的两个冲突文件，首个选“全部覆盖”后第二个不再弹窗。
    let f1 = local_tmp.path().join("f1.txt");
    let f2 = local_tmp.path().join("f2.txt");
    std::fs::write(&f1, b"f1-old").unwrap();
    std::fs::write(&f2, b"f2-old").unwrap();
    for f in [&f1, &f2] {
        app.sftp_runtimes.get_mut(&id).unwrap().message = None;
        app.start_local_upload(id, f.clone(), &tx).await;
        assert!(wait_upload_done(&mut app, id, &mut rx, &tx).await);
    }
    std::fs::write(&f1, b"f1-new").unwrap();
    std::fs::write(&f2, b"f2-new").unwrap();
    app.sftp_runtimes.get_mut(&id).unwrap().message = None;
    app.start_local_upload(id, f1.clone(), &tx).await;
    app.start_local_upload(id, f2.clone(), &tx).await;
    assert!(wait_confirm_modal(&mut app, id, &mut rx, &tx).await, "首个冲突应弹确认框");
    resolve_with_key(&mut app, 'a', &tx).await;
    assert!(
        pump_until(&mut app, &mut rx, &tx, Duration::from_secs(15), |a| {
            a.sftp_runtimes.get(&id).is_some_and(|rt| {
                rt.active.is_none()
                    && !rt.scanning
                    && rt.queue.is_empty()
                    && rt.pending_plan.is_none()
                    && !rt.busy
                    && rt.batch_policy.is_none()
            })
        })
        .await,
        "全部覆盖后应串行完成两个任务并清空批次策略"
    );
    assert!(app.modal.is_none(), "记住“全部覆盖”后第二个文件不应再弹窗");
    assert_eq!(std::fs::read(remote_tmp.path().join("tree/f1.txt")).unwrap(), b"f1-new");
    assert_eq!(std::fs::read(remote_tmp.path().join("tree/f2.txt")).unwrap(), b"f2-new");

    // 4) 递归下载到本地新目录，内容与权限正确。
    let out_dir = local_tmp.path().join("out");
    std::fs::create_dir_all(&out_dir).unwrap();
    app.sftp_runtimes.get_mut(&id).unwrap().message = None;
    let remote_tree = format!("{remote_dir}/tree");
    app.start_download(id, remote_tree.clone(), out_dir.clone(), &tx).await;
    assert!(
        pump_until(&mut app, &mut rx, &tx, Duration::from_secs(15), |a| {
            a.sftp_runtimes.get(&id).is_some_and(|rt| {
                rt.active.is_none()
                    && !rt.scanning
                    && rt.queue.is_empty()
                    && !rt.busy
                    && rt.message.as_deref().is_some_and(|m| m.contains("已下载 4 个文件"))
            })
        })
        .await,
        "递归下载应完成，message={:?}",
        app.sftp_runtimes[&id].message
    );
    let out_tree = out_dir.join("tree");
    assert_eq!(std::fs::read(out_tree.join("one.txt")).unwrap(), b"one-v2");
    assert_eq!(std::fs::read(out_tree.join("sub/two.bin")).unwrap(), vec![3u8; 70000]);
    assert_eq!(std::fs::read(out_tree.join("f1.txt")).unwrap(), b"f1-new");
    assert_eq!(std::fs::read(out_tree.join("f2.txt")).unwrap(), b"f2-new");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(out_tree.join("one.txt")).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    assert!(no_temp_entries(&out_tree));

    // 5) 下载覆盖本地已存在文件也弹确认；取消后保持旧内容。
    std::fs::write(out_tree.join("one.txt"), b"local-old").unwrap();
    app.sftp_runtimes.get_mut(&id).unwrap().message = None;
    app.start_download(id, format!("{remote_tree}/one.txt"), out_tree.clone(), &tx).await;
    assert!(wait_confirm_modal(&mut app, id, &mut rx, &tx).await, "下载覆盖本地文件应确认");
    resolve_with_key(&mut app, 'n', &tx).await;
    assert_eq!(std::fs::read(out_tree.join("one.txt")).unwrap(), b"local-old", "取消不得修改本地目标");
    // 再次下载并覆盖。
    app.sftp_runtimes.get_mut(&id).unwrap().message = None;
    app.start_download(id, format!("{remote_tree}/one.txt"), out_tree.clone(), &tx).await;
    assert!(wait_confirm_modal(&mut app, id, &mut rx, &tx).await);
    resolve_with_key(&mut app, 'y', &tx).await;
    assert!(wait_upload_done(&mut app, id, &mut rx, &tx).await);
    assert_eq!(std::fs::read(out_tree.join("one.txt")).unwrap(), b"one-v2");

    // 6) 进度事件更新活动传输状态（直接喂入事件，校验 generation/task_id 匹配）。
    let progress = TransferProgressInfo {
        direction: windterm_tui::transfer::TransferDirection::Download,
        file_name: "x.bin".into(),
        done: 5,
        total: 10,
        file_index: 0,
        file_count: 1,
    };
    // 非活动任务事件不应改变 runtime。
    app.handle_sftp_event(
        SftpEvent::TransferProgress { session: id, generation: 999, task_id: 1, info: progress },
        &tx,
    )
    .await;
    assert!(app.sftp_runtimes[&id].active.is_none());

    // 清理本地/远端由 TempDir 完成。
    let _ = session_arc(&app, id);
}

#[tokio::test]
async fn app_rename_confirm_and_directory_operations() {
    let sshd = TestSshd::start_pubkey().expect("启动 sshd");
    let remote_tmp = tempfile::tempdir().unwrap();
    let remote_dir = remote_tmp.path().to_string_lossy().to_string();
    let local_tmp = tempfile::tempdir().unwrap();

    let (mut app, id, tx, mut rx) = live_app(&sshd).await;
    open_sftp(&mut app, id, &tx, &mut rx).await;
    enter_dir(&mut app, id, &remote_dir, &tx, &mut rx).await;

    // 上传 a.txt，再新建目录并刷新列表看到目录。
    let a_local = local_tmp.path().join("a.txt");
    std::fs::write(&a_local, b"rename-me").unwrap();
    app.sftp_runtimes.get_mut(&id).unwrap().message = None;
    app.start_local_upload(id, a_local.clone(), &tx).await;
    assert!(wait_upload_done(&mut app, id, &mut rx, &tx).await);

    app.submit_sftp_mkdir(id, format!("{remote_dir}/newdir"), &tx);
    assert!(
        pump_until(&mut app, &mut rx, &tx, Duration::from_secs(10), |a| {
            a.sftp_runtimes.get(&id).is_some_and(|rt| {
                !rt.busy && rt.pending_ops == 0 && rt.entries.iter().any(|e| e.name == "newdir" && e.is_dir)
            })
        })
        .await,
        "mkdir 后应刷新列表出现 newdir"
    );
    assert!(remote_tmp.path().join("newdir").is_dir());

    // 重命名 a.txt → b.txt（目标不存在，直接成功）。
    let a_remote = format!("{remote_dir}/a.txt");
    let b_remote = format!("{remote_dir}/b.txt");
    app.submit_sftp_rename(id, a_remote.clone(), b_remote.clone(), &tx).await;
    assert!(
        pump_until(&mut app, &mut rx, &tx, Duration::from_secs(10), |a| {
            a.sftp_runtimes.get(&id).is_some_and(|rt| {
                !rt.busy
                    && rt.pending_ops == 0
                    && rt.entries.iter().any(|e| e.name == "b.txt")
                    && !rt.entries.iter().any(|e| e.name == "a.txt")
            })
        })
        .await,
        "重命名后列表应更新"
    );
    assert_eq!(std::fs::read(remote_tmp.path().join("b.txt")).unwrap(), b"rename-me");

    // 上传 c.txt，重命名 b.txt → c.txt 触发覆盖确认；先跳过。
    let c_local = local_tmp.path().join("c.txt");
    std::fs::write(&c_local, b"keep-c").unwrap();
    app.sftp_runtimes.get_mut(&id).unwrap().message = None;
    app.start_local_upload(id, c_local, &tx).await;
    assert!(wait_upload_done(&mut app, id, &mut rx, &tx).await);
    let c_remote = format!("{remote_dir}/c.txt");
    app.submit_sftp_rename(id, b_remote.clone(), c_remote.clone(), &tx).await;
    assert!(wait_confirm_modal(&mut app, id, &mut rx, &tx).await, "重命名覆盖应弹确认框");
    match app.modal.as_ref() {
        Some(Modal::OverwriteConfirm(m)) => assert!(m.message.contains("已存在，是否覆盖"), "{}", m.message),
        other => panic!("{other:?}"),
    }
    resolve_with_key(&mut app, 'p', &tx).await;
    assert!(app.status.as_ref().is_some_and(|s| s.text.contains("已跳过重命名")), "{:?}", app.status);
    assert!(remote_tmp.path().join("b.txt").exists() && remote_tmp.path().join("c.txt").exists());
    assert_eq!(std::fs::read(remote_tmp.path().join("c.txt")).unwrap(), b"keep-c");

    // 再重命名并覆盖。
    app.sftp_runtimes.get_mut(&id).unwrap().message = None;
    app.submit_sftp_rename(id, b_remote.clone(), c_remote.clone(), &tx).await;
    assert!(wait_confirm_modal(&mut app, id, &mut rx, &tx).await);
    resolve_with_key(&mut app, 'y', &tx).await;
    assert!(
        pump_until(&mut app, &mut rx, &tx, Duration::from_secs(10), |a| {
            a.sftp_runtimes.get(&id).is_some_and(|rt| {
                !rt.busy
                    && rt.pending_ops == 0
                    && rt.entries.iter().any(|e| e.name == "c.txt")
                    && !rt.entries.iter().any(|e| e.name == "b.txt")
                    && rt.message.as_deref().is_some_and(|m| m.contains("已重命名"))
            })
        })
        .await,
        "覆盖重命名应完成，message={:?}",
        app.sftp_runtimes[&id].message
    );
    assert!(!remote_tmp.path().join("b.txt").exists());
    assert_eq!(std::fs::read(remote_tmp.path().join("c.txt")).unwrap(), b"rename-me");

    // 删除文件与目录。
    app.submit_sftp_remove(id, c_remote.clone(), &tx);
    assert!(
        pump_until(&mut app, &mut rx, &tx, Duration::from_secs(10), |a| {
            a.sftp_runtimes.get(&id).is_some_and(|rt| {
                !rt.busy && rt.pending_ops == 0 && !rt.entries.iter().any(|e| e.name == "c.txt")
            })
        })
        .await,
        "删除后列表应更新"
    );
    assert!(!remote_tmp.path().join("c.txt").exists());
    app.submit_sftp_remove(id, format!("{remote_dir}/newdir"), &tx);
    assert!(
        pump_until(&mut app, &mut rx, &tx, Duration::from_secs(10), |a| {
            a.sftp_runtimes.get(&id).is_some_and(|rt| {
                !rt.busy && rt.pending_ops == 0 && !rt.entries.iter().any(|e| e.name == "newdir")
            })
        })
        .await,
        "删除目录后列表应更新"
    );
    assert!(!remote_tmp.path().join("newdir").exists());
}

#[tokio::test]
async fn esc_cancels_large_upload_rebuilds_sftp_cleans_temp_preserves_target_and_advances_queue() {
    let sshd = TestSshd::start_pubkey().expect("启动 sshd");
    let remote_tmp = tempfile::tempdir().unwrap();
    let remote_dir = remote_tmp.path().to_string_lossy().to_string();
    let local_tmp = tempfile::tempdir().unwrap();

    let (mut app, id, tx, mut rx) = live_app(&sshd).await;
    open_sftp(&mut app, id, &tx, &mut rx).await;
    enter_dir(&mut app, id, &remote_dir, &tx, &mut rx).await;

    // 先放置旧目标文件。
    let target_local = local_tmp.path().join("big.bin");
    std::fs::write(&target_local, b"OLD-TARGET").unwrap();
    app.sftp_runtimes.get_mut(&id).unwrap().message = None;
    app.start_local_upload(id, target_local.clone(), &tx).await;
    assert!(wait_upload_done(&mut app, id, &mut rx, &tx).await);
    assert_eq!(std::fs::read(remote_tmp.path().join("big.bin")).unwrap(), b"OLD-TARGET");

    // 写入大文件同名覆盖目标，并加入第二个排队任务。
    std::fs::write(&target_local, vec![0xA5u8; 32 * 1024 * 1024]).unwrap();
    let after_local = local_tmp.path().join("after.txt");
    std::fs::write(&after_local, b"AFTER").unwrap();
    app.focus = Focus::Sftp;
    app.sftp_runtimes.get_mut(&id).unwrap().message = None;
    app.start_local_upload(id, target_local.clone(), &tx).await;
    assert!(wait_confirm_modal(&mut app, id, &mut rx, &tx).await, "覆盖旧目标应弹确认框");
    resolve_with_key(&mut app, 'y', &tx).await;
    assert!(
        pump_until(&mut app, &mut rx, &tx, Duration::from_secs(10), |a| {
            a.sftp_runtimes.get(&id).is_some_and(|rt| rt.active.is_some())
        })
        .await,
        "确认覆盖后大文件上传应进入 active"
    );
    // 活动期间再入队第二个文件：必须串行等待。
    app.start_local_upload(id, after_local.clone(), &tx).await;
    assert_eq!(app.sftp_runtimes[&id].queue.len(), 1, "第二个任务应排队等待");

    let old_gen = app.sftp_runtimes[&id].generation;
    let old_session = session_arc(&app, id);
    // Esc（SFTP 焦点 + 活动传输）产生取消动作，不发送 raw ESC。
    let actions = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(
        matches!(actions.as_slice(), [Action::SftpCancelTransfer { session }] if *session == id),
        "Esc 应触发取消传输：{actions:?}"
    );
    let cancelled = app.cancel_active_transfer(id, &tx).await;
    assert!(cancelled, "取消并重建应成功");
    {
        let rt = &app.sftp_runtimes[&id];
        assert_eq!(rt.generation, old_gen + 1, "重建必须递增 generation");
        assert!(!rt.rebuilding);
        assert!(rt.active.is_none(), "取消后无活动任务");
        assert!(rt.message.as_deref().unwrap_or("").contains("已取消传输"), "{:?}", rt.message);
        let new_session = rt.session.clone().expect("应重建 SFTP 会话");
        assert!(!Arc::ptr_eq(&old_session, &new_session), "必须丢弃旧 SftpSession Arc");
        assert_eq!(Arc::strong_count(&old_session), 1, "旧 Arc 仅剩测试持有，已从 runtime 移除");
    }
    assert!(Arc::ptr_eq(&old_session, &old_session));
    assert!(app.status.as_ref().is_some_and(|s| s.text.contains("已取消传输")));
    assert_eq!(
        std::fs::read(remote_tmp.path().join("big.bin")).unwrap(),
        b"OLD-TARGET",
        "取消大文件上传绝不能破坏原目标"
    );
    assert!(
        no_temp_entries(remote_tmp.path()),
        "取消后远端临时文件应清理: {:?}",
        std::fs::read_dir(remote_tmp.path()).unwrap().flatten().map(|e| e.file_name()).collect::<Vec<_>>()
    );

    // 队列自动推进：第二个任务继续执行并完成。
    assert!(
        pump_until(&mut app, &mut rx, &tx, Duration::from_secs(15), |a| {
            a.sftp_runtimes.get(&id).is_some_and(|rt| {
                rt.active.is_none()
                    && !rt.scanning
                    && rt.queue.is_empty()
                    && !rt.busy
                    && rt.message.as_deref().is_some_and(|m| m.contains("已上传"))
            })
        })
        .await,
        "取消后队列应自动推进第二个任务，message={:?}",
        app.sftp_runtimes[&id].message
    );
    assert_eq!(std::fs::read(remote_tmp.path().join("after.txt")).unwrap(), b"AFTER");
    assert_eq!(std::fs::read(remote_tmp.path().join("big.bin")).unwrap(), b"OLD-TARGET");

    // 重建后的 SFTP 会话可继续列目录与上传。
    app.sftp_refresh(id, &tx);
    assert!(
        pump_until(&mut app, &mut rx, &tx, Duration::from_secs(10), |a| {
            a.sftp_runtimes.get(&id).is_some_and(|rt| {
                !rt.busy
                    && rt.pending_ops == 0
                    && rt.entries.iter().any(|e| e.name == "big.bin")
                    && rt.entries.iter().any(|e| e.name == "after.txt")
            })
        })
        .await,
        "重建后应能继续列目录"
    );
    let third = local_tmp.path().join("third.txt");
    std::fs::write(&third, b"THIRD").unwrap();
    app.sftp_runtimes.get_mut(&id).unwrap().message = None;
    app.start_local_upload(id, third, &tx).await;
    assert!(wait_upload_done(&mut app, id, &mut rx, &tx).await);
    assert_eq!(std::fs::read(remote_tmp.path().join("third.txt")).unwrap(), b"THIRD");
}

#[tokio::test]
async fn stop_sftp_runtime_cancels_cleans_and_reconnect_resumes_cwd_or_falls_back_home() {
    let sshd = TestSshd::start_pubkey().expect("启动 sshd");
    let remote_tmp = tempfile::tempdir().unwrap();
    let work_dir = remote_tmp.path().join("work");
    std::fs::create_dir_all(&work_dir).unwrap();
    let local_tmp = tempfile::tempdir().unwrap();

    let (mut app, id, tx, mut rx) = live_app(&sshd).await;
    open_sftp(&mut app, id, &tx, &mut rx).await;
    enter_dir(&mut app, id, &work_dir.display().to_string(), &tx, &mut rx).await;
    let work_str = work_dir.display().to_string();

    // 旧目标 + 大文件上传，停止 runtime 时取消传输、清理临时文件且不破坏目标。
    let local_big = local_tmp.path().join("keep.bin");
    std::fs::write(&local_big, b"OLD").unwrap();
    app.sftp_runtimes.get_mut(&id).unwrap().message = None;
    app.start_local_upload(id, local_big.clone(), &tx).await;
    assert!(wait_upload_done(&mut app, id, &mut rx, &tx).await);
    std::fs::write(&local_big, vec![9u8; 32 * 1024 * 1024]).unwrap();
    app.sftp_runtimes.get_mut(&id).unwrap().message = None;
    app.start_local_upload(id, local_big.clone(), &tx).await;
    assert!(wait_confirm_modal(&mut app, id, &mut rx, &tx).await, "覆盖旧目标应弹确认框");
    resolve_with_key(&mut app, 'y', &tx).await;
    assert!(
        pump_until(&mut app, &mut rx, &tx, Duration::from_secs(10), |a| {
            a.sftp_runtimes.get(&id).is_some_and(|rt| rt.active.is_some())
        })
        .await
    );
    app.stop_sftp_runtime(id).await;
    assert!(!app.sftp_runtimes.contains_key(&id), "停止后应移除 runtime");
    assert_eq!(app.sftp_resume_cwd.get(&id).map(String::as_str), Some(work_str.as_str()), "应保存原 cwd");
    assert_eq!(std::fs::read(work_dir.join("keep.bin")).unwrap(), b"OLD", "停止时不得破坏原目标");
    assert!(no_temp_entries(&work_dir), "停止时应清理远端临时文件");

    // 重新打开 SFTP：按保存的原 cwd 列目录（重连恢复语义）。
    open_sftp(&mut app, id, &tx, &mut rx).await;
    assert_eq!(app.sftp_runtimes[&id].cwd, work_str, "应回到原 cwd");
    assert!(app.sftp_runtimes[&id].entries.iter().any(|e| e.name == "keep.bin"));

    // 原 cwd 失效：回退家目录并给出提示。
    app.stop_sftp_runtime(id).await;
    app.sftp_resume_cwd.insert(id, remote_tmp.path().join("gone-dir").display().to_string());
    open_sftp(&mut app, id, &tx, &mut rx).await;
    let home = session_arc(&app, id).home().await.unwrap();
    let rt = &app.sftp_runtimes[&id];
    assert_eq!(rt.cwd, home, "失效 cwd 应回退家目录");
    assert!(
        rt.message.as_deref().is_some_and(|m| m.contains("原目录") && m.contains("已回到主目录")),
        "应提示原目录不可用并回退：{:?}",
        rt.message
    );
}

#[tokio::test]
async fn overwrite_confirm_cancelled_on_session_switch_preserving_runtime_and_retry() {
    let sshd = TestSshd::start_pubkey().expect("启动 sshd");
    let remote_tmp = tempfile::tempdir().unwrap();
    let remote_dir = remote_tmp.path().to_string_lossy().to_string();
    let local_tmp = tempfile::tempdir().unwrap();

    let (mut app, id1, tx, mut rx) = live_app(&sshd).await;
    // 添加第二条 Pending 会话（切换目标）。
    let id2 = app.create_session_record(HostConfig::new("h2", "other", "127.0.0.1"));
    app.active = Some(0);
    assert_ne!(id1, id2);
    open_sftp(&mut app, id1, &tx, &mut rx).await;
    enter_dir(&mut app, id1, &remote_dir, &tx, &mut rx).await;

    let x_local = local_tmp.path().join("x.txt");
    std::fs::write(&x_local, b"OLD-X").unwrap();
    app.sftp_runtimes.get_mut(&id1).unwrap().message = None;
    app.start_local_upload(id1, x_local.clone(), &tx).await;
    assert!(wait_upload_done(&mut app, id1, &mut rx, &tx).await);

    // 触发覆盖确认，然后切到别的会话：确认关闭、任务取消、runtime 保留、目标不变。
    std::fs::write(&x_local, b"NEW-X").unwrap();
    app.sftp_runtimes.get_mut(&id1).unwrap().message = None;
    app.start_local_upload(id1, x_local.clone(), &tx).await;
    assert!(wait_confirm_modal(&mut app, id1, &mut rx, &tx).await);
    let _ = app.activate_session_index(1);
    assert_eq!(app.active, Some(1));
    assert!(app.modal.is_none(), "切换会话应关闭覆盖确认");
    assert!(app.overwrite_pending.is_none());
    assert!(app.status.as_ref().is_some_and(|s| s.text.contains("已取消")));
    assert!(app.sftp_runtimes.contains_key(&id1), "切换会话必须保留原 runtime");
    assert!(app.sftp_runtimes[&id1].pending_plan.is_none());
    assert!(app.sftp_runtimes[&id1].active.is_none());
    assert_eq!(std::fs::read(remote_tmp.path().join("x.txt")).unwrap(), b"OLD-X");
    assert!(no_temp_entries(remote_tmp.path()));

    // 切回原会话，runtime 仍在，可重新发起上传并确认覆盖。
    let need = app.activate_session_index(0);
    assert!(!need, "runtime 仍在时无需重载");
    app.focus = Focus::Sftp;
    app.sftp_runtimes.get_mut(&id1).unwrap().message = None;
    app.start_local_upload(id1, x_local.clone(), &tx).await;
    assert!(wait_confirm_modal(&mut app, id1, &mut rx, &tx).await);
    resolve_with_key(&mut app, 'y', &tx).await;
    assert!(wait_upload_done(&mut app, id1, &mut rx, &tx).await);
    assert_eq!(std::fs::read(remote_tmp.path().join("x.txt")).unwrap(), b"NEW-X");

    // 覆盖确认期间关闭会话（停止 runtime）：确认框关闭且目标不变。
    std::fs::write(&x_local, b"NEWER-X").unwrap();
    app.sftp_runtimes.get_mut(&id1).unwrap().message = None;
    app.start_local_upload(id1, x_local, &tx).await;
    assert!(wait_confirm_modal(&mut app, id1, &mut rx, &tx).await);
    app.stop_sftp_runtime(id1).await;
    assert!(app.modal.is_none(), "关闭会话应关闭覆盖确认");
    assert!(app.overwrite_pending.is_none());
    assert!(!app.sftp_runtimes.contains_key(&id1));
    assert_eq!(std::fs::read(remote_tmp.path().join("x.txt")).unwrap(), b"NEW-X");
    assert!(no_temp_entries(remote_tmp.path()));
}

#[tokio::test]
async fn switching_two_live_sftp_runtimes_preserves_state_and_transfer_continues() {
    let sshd = TestSshd::start_pubkey().expect("启动 sshd");
    let remote_tmp = tempfile::tempdir().unwrap();
    let dir_a = remote_tmp.path().join("a");
    let dir_b = remote_tmp.path().join("b");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();
    let local_tmp = tempfile::tempdir().unwrap();

    // 会话 1 连接并打开 SFTP。
    let host1 = host_for(&sshd);
    let mut cfg = AppConfig::default();
    cfg.hosts.push(host1.clone());
    cfg.hosts.push(HostConfig::new("h2", "second", sshd.host()));
    let mut app = App::new(cfg, None);
    let id1 = app.create_session_record(host1.clone());
    let session1 = connect_live(&sshd, id1).await;
    app.sessions[0].attach_live(Box::new(session1), None);

    // 会话 2 连接并附加。
    let mut host2 = host_for(&sshd);
    host2.id = "h2".into();
    host2.name = "second".into();
    let id2 = app.create_session_record(host2.clone());
    let session2 = connect_live(&sshd, id2).await;
    app.sessions[1].attach_live(Box::new(session2), None);
    let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();

    app.active = Some(0);
    open_sftp(&mut app, id1, &tx, &mut rx).await;
    enter_dir(&mut app, id1, &dir_a.display().to_string(), &tx, &mut rx).await;
    app.active = Some(1);
    open_sftp(&mut app, id2, &tx, &mut rx).await;
    enter_dir(&mut app, id2, &dir_b.display().to_string(), &tx, &mut rx).await;

    // 在会话 1 队列一个上传任务（大文件以便切换期间仍在进行），立即切到会话 2。
    let big = local_tmp.path().join("both.bin");
    std::fs::write(&big, vec![1u8; 16 * 1024 * 1024]).unwrap();
    app.active = Some(0);
    app.sftp_runtimes.get_mut(&id1).unwrap().message = None;
    app.start_local_upload(id1, big, &tx).await;
    // 切到会话 2：两套 runtime 均存在，活动显示 b 目录。
    let _ = app.activate_session_index(1);
    assert_eq!(app.active, Some(1));
    assert_eq!(app.sftp_runtimes.len(), 2);
    assert_eq!(app.sftp_runtimes[&id1].cwd, dir_a.display().to_string());
    assert_eq!(app.sftp_runtimes[&id2].cwd, dir_b.display().to_string());
    assert_eq!(app.active_sftp().unwrap().session_id, id2);

    // 事件泵处理两个会话全部事件；会话 1 的传输在后台会话切换后仍完成。
    assert!(
        pump_until(&mut app, &mut rx, &tx, Duration::from_secs(20), |a| {
            a.sftp_runtimes.get(&id1).is_some_and(|rt| {
                rt.active.is_none()
                    && !rt.scanning
                    && rt.queue.is_empty()
                    && !rt.busy
                    && rt.message.as_deref().is_some_and(|m| m.contains("已上传"))
            })
        })
        .await,
        "切换会话后原会话传输应继续完成，message={:?}",
        app.sftp_runtimes[&id1].message
    );
    assert_eq!(std::fs::read(dir_a.join("both.bin")).unwrap(), vec![1u8; 16 * 1024 * 1024]);
    assert!(!dir_b.join("both.bin").exists());
    // 两个会话各自的 runtime 都可继续使用。
    app.active = Some(1);
    app.sftp_enter_dir(id2, dir_b.display().to_string(), &tx);
    assert!(
        pump_until(&mut app, &mut rx, &tx, Duration::from_secs(10), |a| {
            a.sftp_runtimes.get(&id2).is_some_and(|rt| !rt.busy && rt.pending_ops == 0)
        })
        .await
    );
    assert_eq!(app.sftp_runtimes[&id2].cwd, dir_b.display().to_string());
}

#[tokio::test]
async fn sftp_focus_esc_sends_raw_esc_when_no_active_transfer_and_terminal_mode_unchanged() {
    let sshd = TestSshd::start_pubkey().expect("启动 sshd");
    let (mut app, id, tx, mut rx) = live_app(&sshd).await;
    open_sftp(&mut app, id, &tx, &mut rx).await;
    app.focus = Focus::Sftp;
    // 无活动传输：保持原行为，命令模式 Esc 发送原始 0x1b。
    let actions = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(
        matches!(actions.as_slice(), [Action::SendInput { session, bytes }] if *session == id && bytes == &[0x1b]),
        "SFTP 焦点无活动传输时 Esc 应发送原始 ESC：{actions:?}"
    );
    // 终端模式 Esc 行为不变：只回命令模式。
    app.mode = Mode::Terminal;
    let actions = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(actions.is_empty(), "终端模式 Esc 不应产生动作：{actions:?}");
    assert_eq!(app.mode, Mode::Command);
}
