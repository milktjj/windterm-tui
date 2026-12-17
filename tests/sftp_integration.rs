//! SFTP 集成测试：复用同一条 SSH 连接做文件操作。

mod common;

use std::time::Duration;

use tokio::sync::mpsc;
use windterm_tui::config::{AuthKind, HostConfig};
use windterm_tui::sftp::SftpClient;
use windterm_tui::ssh::{self, ConnectRequest, SshEvent};

use common::TestSshd;

fn host_for(sshd: &TestSshd) -> HostConfig {
    let mut h = HostConfig::new("test-host", "test", sshd.host());
    h.port = sshd.port;
    h.username = sshd.user.clone();
    h.auth = AuthKind::Key;
    h.private_key_path = Some(sshd.client_key.display().to_string());
    h
}

#[tokio::test]
async fn sftp_upload_download_mkdir_rename_remove() {
    let sshd = TestSshd::start_pubkey().expect("启动临时 sshd");
    let (tx, _rx) = mpsc::unbounded_channel::<SshEvent>();

    let req = ConnectRequest {
        host: host_for(&sshd),
        password: None,
        key_passphrase: None,
        jump: None,
        proxy: None,
        cols: 80,
        rows: 24,
    };
    let session = ssh::connect(req, None, tx, 1).await.expect("连接失败");

    // 复用同一条 SSH 连接打开 SFTP 子系统。
    let sftp_session = ssh::open_sftp(&session.handle).await.expect("打开 SFTP 失败");
    let client = SftpClient::start(sftp_session);

    // 1. 家目录
    let home = client.home().await.expect("获取家目录失败");
    assert!(home.starts_with('/'), "家目录应为绝对路径：{home}");

    // 2. 列目录
    let entries = client.list(&home, false).await.expect("列目录失败");
    assert!(entries.iter().all(|e| !e.name.starts_with('.')), "隐藏文件应被过滤");

    // 3. 新建目录
    let dir = format!("{home}/wtui-sftp-test-dir");
    client.mkdir(&dir).await.expect("新建目录失败");
    let entries = client.list(&home, false).await.expect("列目录失败");
    assert!(
        entries.iter().any(|e| e.name == "wtui-sftp-test-dir" && e.is_dir),
        "新建的目录没有出现在列表中：{entries:?}"
    );

    // 4. 上传文件并校验内容
    let local = tempfile::NamedTempFile::new().expect("创建本地临时文件");
    let payload = "wtui-sftp-payload-\u{4e2d}\u{6587}";
    std::fs::write(local.path(), payload).unwrap();
    let remote_file = format!("{dir}/upload.txt");
    client.upload(local.path(), &remote_file, None).await.expect("上传失败");

    // 5. 下载并逐字节比对
    let download_dir = tempfile::tempdir().unwrap();
    let local_copy = download_dir.path().join("download.txt");
    client.download(&remote_file, &local_copy, None).await.expect("下载失败");
    let got = std::fs::read(&local_copy).expect("读取下载文件失败");
    assert_eq!(got, payload.as_bytes(), "下载内容与上传内容不一致");

    // 6. 列目录能看到上传的文件，且大小正确
    let entries = client.list(&dir, false).await.expect("列目录失败");
    let uploaded = entries.iter().find(|e| e.name == "upload.txt").expect("找不到上传的文件");
    assert_eq!(uploaded.size, payload.len() as u64, "文件大小不正确");

    // 7. 重命名
    let renamed = format!("{dir}/renamed.txt");
    client.rename(&remote_file, &renamed).await.expect("重命名失败");
    let entries = client.list(&dir, false).await.expect("列目录失败");
    assert!(entries.iter().any(|e| e.name == "renamed.txt"), "重命名失败：{entries:?}");

    // 8. 删除
    client.remove(&renamed).await.expect("删除失败");
    let entries = client.list(&dir, false).await.expect("列目录失败");
    assert!(!entries.iter().any(|e| e.name == "renamed.txt"), "删除失败：{entries:?}");

    // 9. 删除目录
    client.remove(&dir).await.expect("删除目录失败");

    session.close().await;
    // 给后台任务一点时间收尾。
    tokio::time::sleep(Duration::from_millis(100)).await;
}

#[tokio::test]
async fn sftp_hidden_files_toggle() {
    let sshd = TestSshd::start_pubkey().expect("启动临时 sshd");
    let (tx, _rx) = mpsc::unbounded_channel::<SshEvent>();

    let req = ConnectRequest {
        host: host_for(&sshd),
        password: None,
        key_passphrase: None,
        jump: None,
        proxy: None,
        cols: 80,
        rows: 24,
    };
    let session = ssh::connect(req, None, tx, 1).await.expect("连接失败");
    let sftp_session = ssh::open_sftp(&session.handle).await.expect("打开 SFTP 失败");
    let client = SftpClient::start(sftp_session);

    let home = client.home().await.unwrap();
    // 在家目录里放一个隐藏文件。
    let hidden = format!("{home}/.wtui-hidden");
    client.write_text(&hidden, "x").await.ok();

    let visible = client.list(&home, false).await.unwrap();
    assert!(!visible.iter().any(|e| e.name == ".wtui-hidden"), "隐藏文件不应出现");
    let all = client.list(&home, true).await.unwrap();
    assert!(all.iter().any(|e| e.name == ".wtui-hidden"), "显示隐藏文件时应当出现");

    let _ = client.remove(&hidden).await;
    session.close().await;
}
