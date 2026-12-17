//! SFTP 文件浏览器底层：会话包装、目录操作、路径工具与兼容用 `SftpClient`。
//!
//! R5 起 `SftpSession` 由 `Arc` 持有并以 `&self` 并发调用；上传/下载/取消/原子替换
//! 由 [`crate::transfer`] 实现。`SftpClient` 保留给既有调用方/集成测试（内部同样
//! 走临时文件 + 原子替换）。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use russh_sftp::client::SftpSession as RawSftpSession;
use russh_sftp::protocol::OpenFlags;
use tokio::sync::mpsc;

use crate::transfer::{self, ProgressCallback, TransferProgressInfo};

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

/// SFTP 会话包装（方法均为 `&self`，可放进 `Arc` 并发调用）。
pub struct SftpSession {
    inner: RawSftpSession,
}

impl std::fmt::Debug for SftpSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SftpSession")
    }
}

impl SftpSession {
    /// 包装 russh-sftp 会话。
    pub fn from_inner(inner: RawSftpSession) -> Self {
        Self { inner }
    }

    /// 访问底层 russh-sftp 会话（transfer 模块使用）。
    pub fn inner(&self) -> &RawSftpSession {
        &self.inner
    }

    /// 查询家目录。
    pub async fn home(&self) -> SftpResult<String> {
        match self.inner.canonicalize(".").await {
            Ok(p) => Ok(p.to_string()),
            Err(e) => Err(format!("无法获取远程家目录: {e}")),
        }
    }

    /// 列出目录（目录在前、其余按名称排序；可按隐藏文件过滤）。
    pub async fn list(&self, path: &str, show_hidden: bool) -> SftpResult<Vec<SftpEntry>> {
        list_dir(&self.inner, path, show_hidden).await
    }

    /// 新建目录。
    pub async fn mkdir(&self, path: &str) -> SftpResult<String> {
        self.inner.create_dir(path).await.map_err(|e| format!("新建目录失败: {e}"))?;
        Ok(format!("已创建目录 {path}"))
    }

    /// 删除（先尝试文件，再尝试目录）。
    pub async fn remove(&self, path: &str) -> SftpResult<String> {
        if self.inner.remove_file(path).await.is_ok() {
            return Ok(format!("已删除 {path}"));
        }
        self.inner.remove_dir(path).await.map_err(|e| format!("删除失败: {e}"))?;
        Ok(format!("已删除目录 {path}"))
    }

    /// 重命名（不覆盖已有目标；覆盖流程由 [`Self::rename_replace`] 处理）。
    pub async fn rename(&self, old: &str, new: &str) -> SftpResult<String> {
        self.inner.rename(old, new).await.map_err(|e| format!("重命名失败: {e}"))?;
        Ok(format!("已重命名为 {new}"))
    }

    /// 目标路径是否已存在。
    pub async fn exists(&self, path: &str) -> Result<bool, String> {
        match self.inner.symlink_metadata(path).await {
            Ok(_) => Ok(true),
            Err(russh_sftp::client::error::Error::Status(s))
                if s.status_code == russh_sftp::protocol::StatusCode::NoSuchFile =>
            {
                Ok(false)
            }
            Err(e) => Err(format!("查询远端路径失败: {e}")),
        }
    }

    /// 原子重命名替换（`posix_rename` 优先；不支持时备份-替换-删备份，失败回滚）。
    pub async fn rename_replace(&self, old: &str, new: &str) -> Result<(), String> {
        transfer::remote_rename_replace(&self.inner, old, new).await
    }

    /// 创建目录（递归/忽略已存在；供递归上传逐级建目录）。
    pub async fn mkdir_all(&self, path: &str) -> Result<(), String> {
        transfer::remote_ensure_dir(&self.inner, path).await
    }
}

/// 旧版串行 SFTP 客户端（`Arc<SftpSession>` 异步实现；保留方法签名兼容既有测试）。
#[derive(Debug, Clone)]
pub struct SftpClient {
    session: Arc<SftpSession>,
}

impl SftpClient {
    /// 由底层 russh-sftp 会话创建客户端。
    pub fn start(session: RawSftpSession) -> Self {
        Self { session: Arc::new(SftpSession::from_inner(session)) }
    }

    /// 由包装会话创建客户端。
    pub fn from_session(session: Arc<SftpSession>) -> Self {
        Self { session }
    }

    /// 访问底层包装会话。
    pub fn session(&self) -> &Arc<SftpSession> {
        &self.session
    }

    /// 列出目录。
    pub async fn list(&self, path: &str, show_hidden: bool) -> SftpResult<Vec<SftpEntry>> {
        self.session.list(path, show_hidden).await
    }

    /// 查询家目录。
    pub async fn home(&self) -> SftpResult<String> {
        self.session.home().await
    }

    /// 上传本地文件（临时文件 + 原子替换）。
    pub async fn upload(
        &self,
        local: &Path,
        remote: &str,
        progress: Option<mpsc::UnboundedSender<(u64, u64)>>,
    ) -> SftpResult<String> {
        let cb: Option<ProgressCallback> = progress.map(|tx| {
            Arc::new(move |info: TransferProgressInfo| {
                let _ = tx.send((info.done, info.total));
            }) as ProgressCallback
        });
        transfer::compat_upload_file(&self.session, local, remote, cb).await
    }

    /// 下载远程文件（本地临时文件 + 原子替换）。
    pub async fn download(
        &self,
        remote: &str,
        local: &Path,
        progress: Option<mpsc::UnboundedSender<(u64, u64)>>,
    ) -> SftpResult<String> {
        let cb: Option<ProgressCallback> = progress.map(|tx| {
            Arc::new(move |info: TransferProgressInfo| {
                let _ = tx.send((info.done, info.total));
            }) as ProgressCallback
        });
        transfer::compat_download_file(&self.session, remote, local, cb).await
    }

    /// 写入一段文本。
    pub async fn write_text(&self, path: &str, content: &str) -> SftpResult<String> {
        let mut tmp = tempfile::NamedTempFile::new().map_err(|e| format!("创建临时文件失败: {e}"))?;
        use std::io::Write;
        tmp.write_all(content.as_bytes()).map_err(|e| format!("写临时文件失败: {e}"))?;
        tmp.flush().ok();
        self.upload(tmp.path(), path, None).await
    }

    /// 新建目录。
    pub async fn mkdir(&self, path: &str) -> SftpResult<String> {
        self.session.mkdir(path).await
    }

    /// 重命名。
    pub async fn rename(&self, old: &str, new: &str) -> SftpResult<String> {
        self.session.rename(old, new).await
    }

    /// 删除。
    pub async fn remove(&self, path: &str) -> SftpResult<String> {
        self.session.remove(path).await
    }

    /// 关闭（兼容空操作；会话随 Arc drop 释放）。
    pub fn quit(&self) {}
}

/// 归一化远程路径：`..` 上一级，`.` 当前级。
pub fn normalize_remote(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    let absolute = path.starts_with('/');
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|p| *p != "..") {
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

async fn list_dir(session: &RawSftpSession, path: &str, show_hidden: bool) -> SftpResult<Vec<SftpEntry>> {
    let rd = session.read_dir(path).await.map_err(|e| format!("列目录失败: {e}"))?;
    let mut entries: Vec<SftpEntry> = Vec::new();
    for item in rd {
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
    entries.sort_by(|a, b| {
        b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(entries)
}

/// 供测试/兼容：以远端临时文件原子上传本地字节（不经过 UI）。
pub async fn write_remote_atomic(session: &SftpSession, path: &str, bytes: &[u8]) -> SftpResult<()> {
    let tmp_local = tempfile::NamedTempFile::new().map_err(|e| format!("创建临时文件失败: {e}"))?;
    tokio::fs::write(tmp_local.path(), bytes).await.map_err(|e| format!("写入临时文件失败: {e}"))?;
    let mut local_file =
        tokio::fs::File::open(tmp_local.path()).await.map_err(|e| format!("打开临时文件失败: {e}"))?;
    let tmp_remote = transfer::remote_temp_path(path);
    let mut remote_file = session
        .inner()
        .open_with_flags(&tmp_remote, OpenFlags::CREATE | OpenFlags::WRITE | OpenFlags::TRUNCATE)
        .await
        .map_err(|e| format!("上传失败: {e}"))?;
    tokio::io::copy(&mut local_file, &mut remote_file).await.map_err(|e| format!("上传失败: {e}"))?;
    let _ = remote_file.close().await;
    transfer::remote_replace_file(session.inner(), &tmp_remote, path).await
}

/// 兼容辅助：本地路径展开 `~`。
pub fn expand_local_path(path: &str) -> PathBuf {
    crate::ssh::expand_tilde(path)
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
