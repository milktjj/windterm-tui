//! SFTP 文件浏览器。
//!
//! 与 shell 复用同一条 SSH 连接（在同一会话上另开一个 `sftp` 子系统通道）。
//!
//! 后台任务持有 `SftpSession`，UI 通过命令通道下发操作并接收结果，
//! 这样 UI 线程不会被网络 I/O 阻塞。

use std::path::{Path, PathBuf};

use russh_sftp::client::SftpSession;
use tokio::sync::{mpsc, oneshot};

/// 远程目录条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SftpEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    /// Unix 权限（如果服务端提供）。
    pub permissions: Option<u32>,
}

/// 操作结果。
pub type SftpResult<T> = Result<T, String>;

/// 发送给 SFTP 后台任务的命令。
#[derive(Debug)]
pub enum SftpCommand {
    /// 列出目录。
    List {
        path: String,
        show_hidden: bool,
        reply: oneshot::Sender<SftpResult<Vec<SftpEntry>>>,
    },
    /// 查询家目录。
    Home { reply: oneshot::Sender<SftpResult<String>> },
    /// 上传本地文件。
    Upload {
        local: PathBuf,
        remote: String,
        progress: Option<mpsc::UnboundedSender<(u64, u64)>>,
        reply: oneshot::Sender<SftpResult<String>>,
    },
    /// 下载远程文件。
    Download {
        remote: String,
        local: PathBuf,
        progress: Option<mpsc::UnboundedSender<(u64, u64)>>,
        reply: oneshot::Sender<SftpResult<String>>,
    },
    /// 新建目录。
    Mkdir { path: String, reply: oneshot::Sender<SftpResult<String>> },
    /// 重命名。
    Rename {
        old: String,
        new: String,
        reply: oneshot::Sender<SftpResult<String>>,
    },
    /// 删除（文件或目录）。
    Remove { path: String, reply: oneshot::Sender<SftpResult<String>> },
    /// 退出后台任务。
    Quit,
}

/// SFTP 客户端句柄（UI 侧）。
#[derive(Debug, Clone)]
pub struct SftpClient {
    tx: mpsc::UnboundedSender<SftpCommand>,
}

impl SftpClient {
    /// 启动后台任务。
    pub fn start(session: SftpSession) -> Self {
        let (tx, mut rx) = mpsc::unbounded_channel::<SftpCommand>();
        tokio::spawn(async move {
            while let Some(cmd) = rx.recv().await {
                match cmd {
                    SftpCommand::Quit => break,
                    SftpCommand::Home { reply } => {
                        let _ = reply.send(home_dir(&session).await);
                    }
                    SftpCommand::List { path, show_hidden, reply } => {
                        let _ = reply.send(list_dir(&session, &path, show_hidden).await);
                    }
                    SftpCommand::Upload { local, remote, progress, reply } => {
                        let _ = reply.send(upload(&session, &local, &remote, progress).await);
                    }
                    SftpCommand::Download { remote, local, progress, reply } => {
                        let _ = reply.send(download(&session, &remote, &local, progress).await);
                    }
                    SftpCommand::Mkdir { path, reply } => {
                        let _ = reply.send(mkdir(&session, &path).await);
                    }
                    SftpCommand::Rename { old, new, reply } => {
                        let _ = reply.send(rename(&session, &old, &new).await);
                    }
                    SftpCommand::Remove { path, reply } => {
                        let _ = reply.send(remove(&session, &path).await);
                    }
                }
            }
        });
        Self { tx }
    }

    /// 列出目录。
    pub async fn list(&self, path: &str, show_hidden: bool) -> SftpResult<Vec<SftpEntry>> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(SftpCommand::List { path: path.to_string(), show_hidden, reply: tx })
            .map_err(|_| "SFTP 后台任务已退出".to_string())?;
        rx.await.map_err(|_| "SFTP 后台任务已退出".to_string())?
    }

    /// 查询家目录。
    pub async fn home(&self) -> SftpResult<String> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(SftpCommand::Home { reply: tx })
            .map_err(|_| "SFTP 后台任务已退出".to_string())?;
        rx.await.map_err(|_| "SFTP 后台任务已退出".to_string())?
    }

    /// 上传本地文件。
    pub async fn upload(
        &self,
        local: &Path,
        remote: &str,
        progress: Option<mpsc::UnboundedSender<(u64, u64)>>,
    ) -> SftpResult<String> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(SftpCommand::Upload {
                local: local.to_path_buf(),
                remote: remote.to_string(),
                progress,
                reply: tx,
            })
            .map_err(|_| "SFTP 后台任务已退出".to_string())?;
        rx.await.map_err(|_| "SFTP 后台任务已退出".to_string())?
    }

    /// 下载远程文件。
    pub async fn download(
        &self,
        remote: &str,
        local: &Path,
        progress: Option<mpsc::UnboundedSender<(u64, u64)>>,
    ) -> SftpResult<String> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(SftpCommand::Download {
                remote: remote.to_string(),
                local: local.to_path_buf(),
                progress,
                reply: tx,
            })
            .map_err(|_| "SFTP 后台任务已退出".to_string())?;
        rx.await.map_err(|_| "SFTP 后台任务已退出".to_string())?
    }

    /// 写入一段文本（内部使用 upload 的等价实现）。
    pub async fn write_text(&self, path: &str, content: &str) -> SftpResult<String> {
        let mut tmp = tempfile::NamedTempFile::new().map_err(|e| format!("创建临时文件失败: {e}"))?;
        use std::io::Write;
        tmp.write_all(content.as_bytes())
            .map_err(|e| format!("写临时文件失败: {e}"))?;
        tmp.flush().ok();
        self.upload(tmp.path(), path, None).await
    }

    /// 新建目录。
    pub async fn mkdir(&self, path: &str) -> SftpResult<String> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(SftpCommand::Mkdir { path: path.to_string(), reply: tx })
            .map_err(|_| "SFTP 后台任务已退出".to_string())?;
        rx.await.map_err(|_| "SFTP 后台任务已退出".to_string())?
    }

    /// 重命名。
    pub async fn rename(&self, old: &str, new: &str) -> SftpResult<String> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(SftpCommand::Rename { old: old.to_string(), new: new.to_string(), reply: tx })
            .map_err(|_| "SFTP 后台任务已退出".to_string())?;
        rx.await.map_err(|_| "SFTP 后台任务已退出".to_string())?
    }

    /// 删除。
    pub async fn remove(&self, path: &str) -> SftpResult<String> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(SftpCommand::Remove { path: path.to_string(), reply: tx })
            .map_err(|_| "SFTP 后台任务已退出".to_string())?;
        rx.await.map_err(|_| "SFTP 后台任务已退出".to_string())?
    }

    /// 关闭后台任务。
    pub fn quit(&self) {
        let _ = self.tx.send(SftpCommand::Quit);
    }
}

/// 归一化远程路径：`..` 上一级，`.` 当前级。
pub fn normalize_remote(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    let absolute = path.starts_with('/');
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.last().map_or(false, |p| *p != "..") {
                    parts.pop();
                } else if !absolute {
                    parts.push("..");
                }
            }
            p => parts.push(p),
        }
    }
    let joined = parts.join("/");
    if absolute {
        format!("/{joined}")
    } else if joined.is_empty() {
        ".".to_string()
    } else {
        joined
    }
}

/// 拼接远程路径。
pub fn join_remote(dir: &str, name: &str) -> String {
    if dir.ends_with('/') {
        format!("{dir}{name}")
    } else {
        format!("{dir}/{name}")
    }
}

/// 取远程路径的文件名。
pub fn remote_file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// 父目录。
pub fn remote_parent(path: &str) -> String {
    match path.rsplit_once('/') {
        Some(("", _)) => "/".to_string(),
        Some((parent, _)) => parent.to_string(),
        None => "/".to_string(),
    }
}

async fn home_dir(session: &SftpSession) -> SftpResult<String> {
    match session.canonicalize(".").await {
        Ok(p) => Ok(p.to_string()),
        Err(e) => Err(format!("无法获取远程家目录: {e}")),
    }
}

async fn list_dir(session: &SftpSession, path: &str, show_hidden: bool) -> SftpResult<Vec<SftpEntry>> {
    let mut rd = session.read_dir(path).await.map_err(|e| format!("列目录失败: {e}"))?;
    let mut entries: Vec<SftpEntry> = Vec::new();
    while let Some(item) = rd.next() {
        let name = item.file_name().to_string();
        if !show_hidden && name.starts_with('.') {
            continue;
        }
        let is_dir = item.file_type().is_dir();
        let size = item.metadata().size.unwrap_or(0);
        let permissions = item.metadata().permissions;
        let full = join_remote(path, &name);
        entries.push(SftpEntry { name, path: full, is_dir, size, permissions });
    }
    // 目录在前，其余按名称排序。
    entries.sort_by(|a, b| {
        b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(entries)
}

async fn upload(
    session: &SftpSession,
    local: &Path,
    remote: &str,
    progress: Option<mpsc::UnboundedSender<(u64, u64)>>,
) -> SftpResult<String> {
    let data = tokio::fs::read(local)
        .await
        .map_err(|e| format!("读取本地文件失败: {e}"))?;
    let total = data.len() as u64;
    if let Some(p) = &progress {
        let _ = p.send((0, total));
    }
    session
        .write(remote, &data)
        .await
        .map_err(|e| format!("上传失败: {e}"))?;
    if let Some(p) = &progress {
        let _ = p.send((total, total));
    }
    Ok(format!("已上传 {} ({} 字节)", remote_file_name(remote), total))
}

async fn download(
    session: &SftpSession,
    remote: &str,
    local: &Path,
    progress: Option<mpsc::UnboundedSender<(u64, u64)>>,
) -> SftpResult<String> {
    let data = session
        .read(remote)
        .await
        .map_err(|e| format!("下载失败: {e}"))?;
    let total = data.len() as u64;
    if let Some(p) = &progress {
        let _ = p.send((0, total));
    }
    if let Some(parent) = local.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| format!("创建本地目录失败: {e}"))?;
    }
    tokio::fs::write(local, &data)
        .await
        .map_err(|e| format!("写入本地文件失败: {e}"))?;
    if let Some(p) = &progress {
        let _ = p.send((total, total));
    }
    Ok(format!("已下载到 {}", local.display()))
}

async fn mkdir(session: &SftpSession, path: &str) -> SftpResult<String> {
    session
        .create_dir(path)
        .await
        .map_err(|e| format!("新建目录失败: {e}"))?;
    Ok(format!("已创建目录 {path}"))
}

async fn rename(session: &SftpSession, old: &str, new: &str) -> SftpResult<String> {
    session
        .rename(old, new)
        .await
        .map_err(|e| format!("重命名失败: {e}"))?;
    Ok(format!("已重命名为 {new}"))
}

async fn remove(session: &SftpSession, path: &str) -> SftpResult<String> {
    // 先尝试删文件，再尝试删目录。
    if session.remove_file(path).await.is_ok() {
        return Ok(format!("已删除 {path}"));
    }
    session
        .remove_dir(path)
        .await
        .map_err(|e| format!("删除失败: {e}"))?;
    Ok(format!("已删除目录 {path}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_handles_parent_and_current() {
        assert_eq!(normalize_remote("/a/b/../c"), "/a/c");
        assert_eq!(normalize_remote("/a/./b"), "/a/b");
        assert_eq!(normalize_remote("/.."), "/");
        assert_eq!(normalize_remote("a/b/../.."), ".");
        assert_eq!(normalize_remote("/"), "/");
    }

    #[test]
    fn join_remote_avoids_double_slash() {
        assert_eq!(join_remote("/tmp", "x"), "/tmp/x");
        assert_eq!(join_remote("/tmp/", "x"), "/tmp/x");
    }

    #[test]
    fn remote_path_helpers() {
        assert_eq!(remote_file_name("/a/b/c.txt"), "c.txt");
        assert_eq!(remote_parent("/a/b/c.txt"), "/a/b");
        assert_eq!(remote_parent("/c.txt"), "/");
    }
}
