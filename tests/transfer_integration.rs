//! R5 传输引擎集成测试：递归、原子替换、覆盖策略、取消不破坏原目标、重建后继续使用。

mod common;

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, watch};
use windterm_tui::config::{AuthKind, HostConfig};
use windterm_tui::sftp::SftpSession;
use windterm_tui::ssh::{self, ConnectRequest, SshEvent};
use windterm_tui::transfer::{
    self, TempLocation, TempTracker, TransferOptions, TransferOutcome, TransferProgressInfo,
};

use common::TestSshd;

fn host_for(sshd: &TestSshd) -> HostConfig {
    let mut h = HostConfig::new("test-host", "test", sshd.host());
    h.port = sshd.port;
    h.username = sshd.user.clone();
    h.auth = AuthKind::Key;
    h.private_key_path = Some(sshd.client_key.display().to_string());
    h
}

async fn connect(sshd: &TestSshd) -> windterm_tui::ssh::SshSession {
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
    ssh::connect(req, None, tx, 1).await.expect("连接测试 sshd 失败")
}

async fn open_sftp(sshd: &TestSshd) -> (windterm_tui::ssh::SshSession, Arc<SftpSession>) {
    let session = connect(sshd).await;
    let raw = ssh::open_sftp(&session.handle).await.expect("打开 SFTP 失败");
    (session, Arc::new(SftpSession::from_inner(raw)))
}

async fn run_plan(
    sftp: &SftpSession,
    plan: &transfer::FilePlan,
    options: TransferOptions,
    cancel: watch::Receiver<bool>,
    progress: Option<transfer::ProgressCallback>,
    temp: Arc<TempTracker>,
) -> TransferOutcome {
    transfer::execute_plan(sftp, plan, options, cancel, progress, temp).await
}

#[tokio::test]
async fn recursive_upload_download_atomic_replace_and_policy() {
    let sshd = TestSshd::start_pubkey().expect("启动 sshd");
    let (_ssh, sftp) = open_sftp(&sshd).await;
    let remote_tmp = tempfile::tempdir().unwrap();
    let remote_root = remote_tmp.path().display().to_string();

    // 本地树：文件 + 子目录 + 符号链接（应被跳过）
    let local_dir = tempfile::tempdir().unwrap();
    let src = local_dir.path().join("tree");
    std::fs::create_dir_all(src.join("sub/deep")).unwrap();
    std::fs::write(src.join("a.txt"), b"alpha").unwrap();
    std::fs::write(src.join("sub/b.txt"), b"bravo!").unwrap();
    std::fs::write(src.join("sub/deep/c.bin"), vec![7u8; 70000]).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(src.join("a.txt"), src.join("link.txt")).unwrap();

    let plan = transfer::plan_upload(&src, &remote_root).expect("规划上传");
    assert_eq!(plan.skipped_symlinks, 1);
    assert_eq!(plan.file_count(), 3);
    assert!(transfer::scan_conflicts(&sftp, &plan).await.unwrap().is_empty());
    let (_tx, rx) = watch::channel(false);
    let outcome =
        run_plan(&sftp, &plan, TransferOptions::default(), rx, None, Arc::new(TempTracker::default())).await;
    assert!(matches!(&outcome, TransferOutcome::Done { skipped: 0, .. }), "{outcome:?}");

    // 远端树存在且无临时文件残留、符号链接未上传
    let remote_tree = format!("{remote_root}/tree");
    let entries = sftp.list(&remote_tree, true).await.unwrap();
    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert!(names.contains(&"a.txt") && names.contains(&"sub"), "{names:?}");
    assert!(!names.contains(&"link.txt"), "符号链接不应上传");
    let sub = sftp.list(&format!("{remote_tree}/sub/deep"), true).await.unwrap();
    assert_eq!(sub.len(), 1);
    assert_eq!(sub[0].name, "c.bin");
    assert_eq!(sub[0].size, 70000);
    assert!(entries.iter().all(|e| !e.name.contains(".wtui-")), "不应残留临时文件：{names:?}");

    // 下载到本地新目录（含远端符号链接，应跳过）
    let _ = sftp.inner().symlink(format!("{remote_tree}/a.txt"), format!("{remote_tree}/remote-link")).await;
    let download_root = local_dir.path().join("out");
    std::fs::create_dir_all(&download_root).unwrap();
    let plan = transfer::plan_download(&sftp, &remote_tree, &download_root).await.expect("规划下载");
    assert!(plan.skipped_symlinks >= 1, "远端符号链接应跳过");
    assert_eq!(plan.file_count(), 3);
    let (_tx, rx) = watch::channel(false);
    let outcome =
        run_plan(&sftp, &plan, TransferOptions::default(), rx, None, Arc::new(TempTracker::default())).await;
    assert!(matches!(&outcome, TransferOutcome::Done { skipped: 0, .. }), "{outcome:?}");
    let out_tree = download_root.join("tree");
    assert_eq!(std::fs::read(out_tree.join("a.txt")).unwrap(), b"alpha");
    assert_eq!(std::fs::read(out_tree.join("sub/b.txt")).unwrap(), b"bravo!");
    assert_eq!(std::fs::read(out_tree.join("sub/deep/c.bin")).unwrap(), vec![7u8; 70000]);
    assert!(!out_tree.join("remote-link").exists(), "远端符号链接不应下载");
    // 新文件权限 0600（linux）
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(out_tree.join("a.txt")).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    // 覆盖已存在目标：上传新内容 → 原目标被原子替换，无临时文件残留
    std::fs::write(src.join("a.txt"), b"alpha-v2").unwrap();
    let plan = transfer::plan_upload(&src.join("a.txt"), &remote_tree).unwrap();
    let conflicts = transfer::scan_conflicts(&sftp, &plan).await.unwrap();
    assert_eq!(conflicts, vec![format!("{remote_tree}/a.txt")]);
    // skip_existing 策略：跳过冲突，目标保持旧内容
    let (_tx, rx) = watch::channel(false);
    let outcome = run_plan(
        &sftp,
        &plan,
        TransferOptions { skip_existing: true },
        rx,
        None,
        Arc::new(TempTracker::default()),
    )
    .await;
    assert!(matches!(&outcome, TransferOutcome::Done { skipped: 1, .. }), "{outcome:?}");
    let (_tx, rx) = watch::channel(false);
    let plan_dl =
        transfer::plan_download(&sftp, &format!("{remote_tree}/a.txt"), &download_root).await.unwrap();
    let out =
        run_plan(&sftp, &plan_dl, TransferOptions::default(), rx, None, Arc::new(TempTracker::default()))
            .await;
    assert!(matches!(out, TransferOutcome::Done { .. }));
    assert_eq!(std::fs::read(download_root.join("a.txt")).unwrap(), b"alpha", "跳过策略不应覆盖");

    // 覆盖：沿用已存在本地目标权限（0644）且内容更新
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(download_root.join("a.txt"), std::fs::Permissions::from_mode(0o644))
            .unwrap();
    }
    let (_tx, rx) = watch::channel(false);
    let outcome =
        run_plan(&sftp, &plan, TransferOptions::default(), rx, None, Arc::new(TempTracker::default())).await;
    assert!(matches!(outcome, TransferOutcome::Done { .. }));
    let entries = sftp.list(&remote_tree, true).await.unwrap();
    assert!(entries.iter().all(|e| !e.name.contains(".wtui-")), "上传后不应残留临时文件");
    let (_tx, rx) = watch::channel(false);
    let outcome =
        run_plan(&sftp, &plan_dl, TransferOptions::default(), rx, None, Arc::new(TempTracker::default()))
            .await;
    assert!(matches!(outcome, TransferOutcome::Done { .. }));
    assert_eq!(std::fs::read(download_root.join("a.txt")).unwrap(), b"alpha-v2");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(download_root.join("a.txt")).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o644, "已存在目标应沿用其权限");
    }
    assert!(
        std::fs::read_dir(&download_root)
            .unwrap()
            .flatten()
            .all(|e| !e.file_name().to_string_lossy().contains(".wtui-part")),
        "下载后不应残留临时文件"
    );

    // 远端临时目录由 TempDir 自动清理。
}

#[tokio::test]
async fn cancel_large_upload_preserves_target_and_rebuild_works() {
    let sshd = TestSshd::start_pubkey().expect("启动 sshd");
    let (ssh_session, sftp) = open_sftp(&sshd).await;
    let remote_tmp = tempfile::tempdir().unwrap();
    let remote_root = remote_tmp.path().display().to_string();
    let remote_target = format!("{remote_root}/big.bin");

    // 先创建原目标文件（旧内容）
    let old_local = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(old_local.path(), b"OLD-CONTENT").unwrap();
    transfer::compat_upload_file(&sftp, old_local.path(), &remote_target, None).await.unwrap();
    assert_eq!(sftp.inner().read(&remote_target).await.unwrap(), b"OLD-CONTENT");

    // 构造大文件（4 MiB）并取消
    let local_dir = tempfile::tempdir().unwrap();
    let big = local_dir.path().join("big.bin");
    std::fs::write(&big, vec![0x5au8; 4 * 1024 * 1024]).unwrap();
    let plan = transfer::plan_upload(&big, &remote_root).unwrap();

    let (cancel_tx, cancel_rx) = watch::channel(false);
    let temp = Arc::new(TempTracker::default());
    let progress_tx = cancel_tx.clone();
    let seen = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let seen2 = seen.clone();
    let progress: transfer::ProgressCallback = Arc::new(move |info: TransferProgressInfo| {
        if info.done >= transfer::CHUNK_SIZE as u64 && !seen2.swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            let _ = progress_tx.send(true);
        }
    });
    let outcome = transfer::execute_plan(
        &sftp,
        &plan,
        TransferOptions::default(),
        cancel_rx,
        Some(progress),
        temp.clone(),
    )
    .await;
    assert!(outcome.is_cancelled(), "应被取消：{outcome:?}");
    assert!(seen.load(std::sync::atomic::Ordering::SeqCst), "应已收到部分进度");

    // 原目标未被破坏
    assert_eq!(sftp.inner().read(&remote_target).await.unwrap(), b"OLD-CONTENT", "取消绝不能破坏原目标");

    // 模拟协调者：丢弃旧会话、重建 SFTP，并清理残留临时文件
    let cleanup = outcome.cleanup_remote();
    let tracked = temp.current();
    let old_arc = sftp;
    let raw_new = ssh::open_sftp(&ssh_session.handle).await.expect("重建 SFTP 失败");
    let new_sftp = Arc::new(SftpSession::from_inner(raw_new));
    if let Some(TempLocation::Remote(path)) = tracked {
        let _ = new_sftp.inner().remove_file(&path).await;
    }
    for path in cleanup {
        let _ = new_sftp.inner().remove_file(&path).await;
    }
    drop(old_arc);

    // 清理后目录只有原目标；新会话可继续列目录与上传
    let entries = new_sftp.list(&remote_root, true).await.unwrap();
    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, vec!["big.bin"], "取消后应只保留原目标，无临时文件：{names:?}");

    let small = local_dir.path().join("small.txt");
    std::fs::write(&small, b"after-rebuild").unwrap();
    let plan2 = transfer::plan_upload(&small, &remote_root).unwrap();
    let (_tx, rx) = watch::channel(false);
    let outcome = transfer::execute_plan(
        &new_sftp,
        &plan2,
        TransferOptions::default(),
        rx,
        None,
        Arc::new(TempTracker::default()),
    )
    .await;
    assert!(matches!(outcome, TransferOutcome::Done { .. }), "重建后应可继续传输：{outcome:?}");
    assert_eq!(new_sftp.inner().read(&format!("{remote_root}/small.txt")).await.unwrap(), b"after-rebuild");

    let _ = new_sftp.inner().remove_file(&format!("{remote_root}/small.txt")).await;
    let _ = new_sftp.inner().remove_file(&remote_target).await;
    let _ = new_sftp.inner().remove_dir(&remote_root).await;
    ssh_session.close().await;
}

#[tokio::test]
async fn cancel_large_download_preserves_local_target_and_cleans_temp() {
    let sshd = TestSshd::start_pubkey().expect("启动 sshd");
    let (ssh_session, sftp) = open_sftp(&sshd).await;
    let remote_tmp = tempfile::tempdir().unwrap();
    let remote_root = remote_tmp.path().display().to_string();
    let remote_big = format!("{remote_root}/big.bin");
    let local_dir = tempfile::tempdir().unwrap();
    let big = local_dir.path().join("source-big.bin");
    std::fs::write(&big, vec![0x33u8; 4 * 1024 * 1024]).unwrap();
    transfer::compat_upload_file(&sftp, &big, &remote_big, None).await.unwrap();

    let out_dir = local_dir.path().join("out");
    std::fs::create_dir_all(&out_dir).unwrap();
    let target = out_dir.join("big.bin");
    std::fs::write(&target, b"LOCAL-OLD").unwrap();

    let plan = transfer::plan_download(&sftp, &remote_big, &out_dir).await.unwrap();
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let temp = Arc::new(TempTracker::default());
    let progress_tx = cancel_tx.clone();
    let fired = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let fired2 = fired.clone();
    let progress: transfer::ProgressCallback = Arc::new(move |info: TransferProgressInfo| {
        if info.done >= transfer::CHUNK_SIZE as u64 && !fired2.swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            let _ = progress_tx.send(true);
        }
    });
    let outcome = transfer::execute_plan(
        &sftp,
        &plan,
        TransferOptions::default(),
        cancel_rx,
        Some(progress),
        temp.clone(),
    )
    .await;
    assert!(outcome.is_cancelled(), "{outcome:?}");
    assert!(fired.load(std::sync::atomic::Ordering::SeqCst));
    assert_eq!(std::fs::read(&target).unwrap(), b"LOCAL-OLD", "取消下载不得破坏本地原目标");
    assert!(
        std::fs::read_dir(&out_dir).unwrap().flatten().all(|e| {
            let n = e.file_name().to_string_lossy().to_string();
            n == "big.bin" && !n.contains(".wtui-part")
        }),
        "下载取消应删除本地临时文件"
    );
    // 旧会话仍可继续列目录
    let entries = sftp.list(&remote_root, false).await.unwrap();
    assert!(entries.iter().any(|e| e.name == "big.bin"));
    let _ = sftp.inner().remove_file(&remote_big).await;
    ssh_session.close().await;
}

#[tokio::test]
async fn remote_rename_replace_overwrites_existing_and_cleans_backup() {
    let sshd = TestSshd::start_pubkey().expect("启动 sshd");
    let (ssh_session, sftp) = open_sftp(&sshd).await;
    let remote_tmp = tempfile::tempdir().unwrap();
    let root = remote_tmp.path().display().to_string();
    let a = format!("{root}/a.txt");
    let b = format!("{root}/b.txt");
    sftp.inner().write(&a, b"AAA").await.unwrap();
    sftp.inner().write(&b, b"BBB").await.unwrap();
    assert!(sftp.exists(&b).await.unwrap());
    sftp.rename_replace(&a, &b).await.expect("覆盖重命名失败");
    assert_eq!(sftp.inner().read(&b).await.unwrap(), b"AAA");
    let entries = sftp.list(&root, true).await.unwrap();
    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, vec!["b.txt"], "不应残留备份/旧文件：{names:?}");
    ssh_session.close().await;
}

#[tokio::test]
async fn plan_upload_missing_path_returns_chinese_error() {
    let err = transfer::plan_upload(std::path::Path::new("/nonexistent/wtui-xyz"), "/r").unwrap_err();
    assert!(err.contains("无法读取本地路径"), "{err}");
    // 清理上面的无用断言引用
    let _ = Duration::from_secs(1);
}
