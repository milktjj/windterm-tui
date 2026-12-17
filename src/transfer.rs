//! 传输引擎（R5）：分块上传/下载、取消与所有权、原子临时文件、递归目录与覆盖策略。
//!
//! 所有函数不依赖 UI；App 通过 `tokio::spawn` 驱动 [`execute_plan`]，取消信号使用
//! `watch::Receiver<bool>`，在每个 32 KiB 块的读/写 `select!` 中捕获。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use russh_sftp::client::SftpSession as RawSftpSession;
use russh_sftp::protocol::OpenFlags;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::watch;

use crate::session::SessionId;
use crate::sftp::{join_remote, remote_file_name, remote_parent, SftpResult, SftpSession};

/// 传输分块大小（32 KiB）。
pub const CHUNK_SIZE: usize = 32 * 1024;
/// 递归目录最大深度。
pub const MAX_DEPTH: usize = 32;
/// 取消/失败后关闭文件句柄的限时。
pub const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);

/// 传输方向。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TransferDirection {
    #[default]
    Upload,
    Download,
}

impl TransferDirection {
    pub fn label(self) -> &'static str {
        match self {
            TransferDirection::Upload => "上传",
            TransferDirection::Download => "下载",
        }
    }

    pub fn arrow(self) -> &'static str {
        match self {
            TransferDirection::Upload => "↑",
            TransferDirection::Download => "↓",
        }
    }
}

/// 批量覆盖策略（同一批队列内记住用户选择）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchOverwrite {
    /// 逐个询问。
    Ask,
    /// 全部覆盖。
    OverwriteAll,
    /// 全部跳过已存在文件。
    SkipAll,
}

/// 一个待传输文件的本地/远端映射。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilePair {
    pub local: PathBuf,
    pub remote: String,
    pub size: u64,
}

/// 递归扫描得到的传输计划。
#[derive(Debug, Clone, Default)]
pub struct FilePlan {
    pub direction: TransferDirectionKind,
    /// 需要创建的本地目录（下载）。
    pub dirs_local: Vec<PathBuf>,
    /// 需要创建的远端目录（上传，父目录在前）。
    pub dirs_remote: Vec<String>,
    pub files: Vec<FilePair>,
    /// 被跳过的符号链接数量。
    pub skipped_symlinks: usize,
}

/// 默认方向占位（Default 用）；实际使用时总是显式设置。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TransferDirectionKind {
    #[default]
    Upload,
    Download,
}

impl FilePlan {
    pub fn direction(&self) -> TransferDirection {
        match self.direction {
            TransferDirectionKind::Upload => TransferDirection::Upload,
            TransferDirectionKind::Download => TransferDirection::Download,
        }
    }

    pub fn set_direction(&mut self, d: TransferDirection) {
        self.direction = match d {
            TransferDirection::Upload => TransferDirectionKind::Upload,
            TransferDirection::Download => TransferDirectionKind::Download,
        };
    }

    pub fn total_bytes(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }

    pub fn file_count(&self) -> usize {
        self.files.len()
    }
}

/// 传输请求种类。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferJobKind {
    Upload { local: PathBuf, remote_dir: String },
    Download { remote: String, local_dir: PathBuf },
}

/// 队列中的一个传输任务。
#[derive(Debug, Clone)]
pub struct TransferJob {
    pub id: u64,
    pub session_id: SessionId,
    pub kind: TransferJobKind,
}

impl TransferJob {
    pub fn direction(&self) -> TransferDirection {
        match self.kind {
            TransferJobKind::Upload { .. } => TransferDirection::Upload,
            TransferJobKind::Download { .. } => TransferDirection::Download,
        }
    }

    pub fn display_name(&self) -> String {
        match &self.kind {
            TransferJobKind::Upload { local, .. } => local
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| local.display().to_string()),
            TransferJobKind::Download { remote, .. } => remote_file_name(remote).to_string(),
        }
    }
}

/// 传输执行选项。
#[derive(Debug, Clone, Copy, Default)]
pub struct TransferOptions {
    /// 跳过已存在的目标文件（不覆盖）。
    pub skip_existing: bool,
}

/// 当前临时文件位置（供取消/强制 abort 后协调者清理）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TempLocation {
    Remote(String),
    Local(PathBuf),
}

/// 任务共享的临时文件追踪器。
#[derive(Debug, Default)]
pub struct TempTracker {
    inner: StdMutex<Option<TempLocation>>,
}

impl TempTracker {
    pub fn set(&self, loc: TempLocation) {
        *self.inner.lock().unwrap() = Some(loc);
    }

    pub fn clear(&self) {
        *self.inner.lock().unwrap() = None;
    }

    pub fn current(&self) -> Option<TempLocation> {
        self.inner.lock().unwrap().clone()
    }

    pub fn take(&self) -> Option<TempLocation> {
        self.inner.lock().unwrap().take()
    }
}

/// 进度信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferProgressInfo {
    pub direction: TransferDirection,
    pub file_name: String,
    pub done: u64,
    pub total: u64,
    pub file_index: usize,
    pub file_count: usize,
}

/// 进度回调（可克隆线程安全）。
pub type ProgressCallback = Arc<dyn Fn(TransferProgressInfo) + Send + Sync>;

/// 传输任务最终结果。
#[derive(Debug, Clone)]
pub enum TransferOutcome {
    Done {
        message: String,
        skipped: usize,
    },
    Cancelled {
        message: String,
        /// 旧会话上可能尚未删除的远端临时文件（由协调者重建后清理）。
        cleanup_remote: Vec<String>,
    },
    Failed {
        message: String,
        cleanup_remote: Vec<String>,
    },
}

impl TransferOutcome {
    pub fn is_cancelled(&self) -> bool {
        matches!(self, TransferOutcome::Cancelled { .. })
    }

    pub fn cleanup_remote(&self) -> Vec<String> {
        match self {
            TransferOutcome::Cancelled { cleanup_remote, .. }
            | TransferOutcome::Failed { cleanup_remote, .. } => cleanup_remote.clone(),
            TransferOutcome::Done { .. } => Vec::new(),
        }
    }
}

fn random_suffix() -> String {
    format!("{:08x}", rand::random::<u32>())
}

/// 远端上传临时路径：同目录 `.<name>.wtui-tmp.<rand>`。
pub fn remote_temp_path(target: &str) -> String {
    let name = remote_file_name(target);
    let dir = remote_parent(target);
    let tmp = format!(".{name}.wtui-tmp.{}", random_suffix());
    if dir == "/" {
        format!("/{tmp}")
    } else if dir == "." {
        tmp
    } else {
        join_remote(&dir, &tmp)
    }
}

/// 远端备份临时路径：同目录 `.<name>.wtui-bak.<rand>`。
pub fn remote_backup_path(target: &str) -> String {
    let name = remote_file_name(target);
    let dir = remote_parent(target);
    let bak = format!(".{name}.wtui-bak.{}", random_suffix());
    if dir == "/" {
        format!("/{bak}")
    } else if dir == "." {
        bak
    } else {
        join_remote(&dir, &bak)
    }
}

/// 本地下载临时路径：同目录 `.<name>.wtui-part.<rand>`。
pub fn local_temp_path(target: &Path) -> PathBuf {
    let name = target.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "file".into());
    let parent = target.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    parent.join(format!(".{name}.wtui-part.{}", random_suffix()))
}

// ---- 规划（递归扫描） --------------------------------------------------------

fn local_entry_name(path: &Path) -> String {
    path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "item".into())
}

/// 规划上传（同步扫描本地；不跟随符号链接；深度上限 32）。
pub fn plan_upload(local_root: &Path, remote_dir: &str) -> Result<FilePlan, String> {
    let meta = std::fs::symlink_metadata(local_root)
        .map_err(|e| format!("无法读取本地路径 {}：{e}", local_root.display()))?;
    if meta.file_type().is_symlink() {
        return Err(format!("不跟随符号链接：{}", local_root.display()));
    }
    let mut plan = FilePlan { direction: TransferDirectionKind::Upload, ..Default::default() };
    if meta.is_file() {
        let name = local_entry_name(local_root);
        plan.files.push(FilePair {
            local: local_root.to_path_buf(),
            remote: join_remote(remote_dir, &name),
            size: meta.len(),
        });
        return Ok(plan);
    }
    if !meta.is_dir() {
        return Err(format!("不支持的本地文件类型：{}", local_root.display()));
    }
    let root_name = local_entry_name(local_root);
    let root_remote = join_remote(remote_dir, &root_name);
    plan.dirs_remote.push(root_remote.clone());
    walk_local(local_root, &root_remote, 0, &mut plan)?;
    Ok(plan)
}

fn walk_local(dir: &Path, remote: &str, depth: usize, plan: &mut FilePlan) -> Result<(), String> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .map_err(|e| format!("读取本地目录 {} 失败：{e}", dir.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("读取本地目录 {} 失败：{e}", dir.display()))?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let meta = std::fs::symlink_metadata(&path)
            .map_err(|e| format!("读取本地文件 {} 失败：{e}", path.display()))?;
        let name = entry.file_name().to_string_lossy().to_string();
        if meta.file_type().is_symlink() {
            plan.skipped_symlinks += 1;
            continue;
        }
        if meta.is_dir() {
            if depth + 1 > MAX_DEPTH {
                return Err(format!("目录层级超过上限 {MAX_DEPTH} 层"));
            }
            let sub_remote = join_remote(remote, &name);
            plan.dirs_remote.push(sub_remote.clone());
            walk_local(&path, &sub_remote, depth + 1, plan)?;
        } else if meta.is_file() {
            plan.files.push(FilePair { local: path, remote: join_remote(remote, &name), size: meta.len() });
        }
    }
    Ok(())
}

/// 规划下载（异步扫描远端；跳过 `FileType::Symlink`；深度上限 32）。
pub async fn plan_download(
    session: &SftpSession,
    remote: &str,
    local_dir: &Path,
) -> Result<FilePlan, String> {
    let meta = session
        .inner()
        .symlink_metadata(remote)
        .await
        .map_err(|e| format!("无法读取远端路径 {remote}：{e}"))?;
    let ft = meta.file_type();
    if ft.is_symlink() {
        return Err(format!("不跟随符号链接：{remote}"));
    }
    let mut plan = FilePlan { direction: TransferDirectionKind::Download, ..Default::default() };
    let name = remote_file_name(remote);
    let name = if name.is_empty() { "item" } else { name };
    if ft.is_file() {
        plan.files.push(FilePair {
            local: local_dir.join(name),
            remote: remote.to_string(),
            size: meta.size.unwrap_or(0),
        });
        return Ok(plan);
    }
    if !ft.is_dir() {
        return Err(format!("不支持的远端文件类型：{remote}"));
    }
    let root_local = local_dir.join(name);
    plan.dirs_local.push(root_local.clone());
    walk_remote(session, remote, &root_local, 0, &mut plan).await?;
    Ok(plan)
}

async fn walk_remote(
    session: &SftpSession,
    dir: &str,
    local_dir: &Path,
    depth: usize,
    plan: &mut FilePlan,
) -> Result<(), String> {
    let rd = session.inner().read_dir(dir).await.map_err(|e| format!("读取远端目录 {dir} 失败：{e}"))?;
    let mut items: Vec<_> = rd.collect();
    items.sort_by_key(|e| e.file_name().to_string());
    for item in items {
        let name = item.file_name().to_string();
        let child_remote = join_remote(dir, &name);
        let ft = item.file_type();
        if ft.is_symlink() {
            plan.skipped_symlinks += 1;
            continue;
        }
        if ft.is_dir() {
            if depth + 1 > MAX_DEPTH {
                return Err(format!("目录层级超过上限 {MAX_DEPTH} 层"));
            }
            let child_local = local_dir.join(&name);
            plan.dirs_local.push(child_local.clone());
            // 递归需要 Box::pin 打破 async 递归类型。
            Box::pin(walk_remote(session, &child_remote, &child_local, depth + 1, plan)).await?;
        } else if ft.is_file() {
            let size = item.metadata().size.unwrap_or(0);
            plan.files.push(FilePair { local: local_dir.join(&name), remote: child_remote, size });
        }
    }
    Ok(())
}

/// 预扫描冲突（已存在的目标文件路径）。
pub async fn scan_conflicts(session: &SftpSession, plan: &FilePlan) -> Result<Vec<String>, String> {
    let mut conflicts = Vec::new();
    match plan.direction() {
        TransferDirection::Upload => {
            for file in &plan.files {
                if session.exists(&file.remote).await? {
                    conflicts.push(file.remote.clone());
                }
            }
        }
        TransferDirection::Download => {
            for file in &plan.files {
                if tokio::fs::symlink_metadata(&file.local).await.is_ok() {
                    conflicts.push(file.local.display().to_string());
                }
            }
        }
    }
    Ok(conflicts)
}

// ---- 原子临时文件与替换 ------------------------------------------------------

/// 远端确保目录存在（已存在且为目录视为成功）。
pub async fn remote_ensure_dir(session: &RawSftpSession, path: &str) -> Result<(), String> {
    if path.is_empty() || path == "/" || path == "." {
        return Ok(());
    }
    if let Ok(meta) = session.symlink_metadata(path).await {
        if meta.file_type().is_dir() {
            return Ok(());
        }
        return Err(format!("远端路径已存在且不是目录：{path}"));
    }
    match session.create_dir(path).await {
        Ok(_) => Ok(()),
        Err(e) => match session.symlink_metadata(path).await {
            Ok(meta) if meta.file_type().is_dir() => Ok(()),
            _ => Err(format!("创建远端目录 {path} 失败：{e}")),
        },
    }
}

/// 备份-替换-删备份的回退重命名（目标存在时先备份，失败回滚）。
async fn replace_with_backup(session: &RawSftpSession, src: &str, dst: &str) -> Result<(), String> {
    let target_exists = session.symlink_metadata(dst).await.is_ok();
    if !target_exists {
        session.rename(src, dst).await.map_err(|e| format!("重命名到 {dst} 失败：{e}"))?;
        return Ok(());
    }
    let backup = remote_backup_path(dst);
    session.rename(dst, &backup).await.map_err(|e| format!("备份已有目标 {dst} 失败：{e}"))?;
    match session.rename(src, dst).await {
        Ok(_) => {
            let _ = session.remove_file(&backup).await;
            Ok(())
        }
        Err(e) => {
            let rollback = session.rename(&backup, dst).await;
            match rollback {
                Ok(_) => Err(format!("替换 {dst} 失败：{e}")),
                Err(e2) => Err(format!("替换 {dst} 失败：{e}；回滚备份失败：{e2}")),
            }
        }
    }
}

/// 把临时文件原子替换为目标（`posix_rename` 优先，不支持/失败时回退备份流程）。
pub async fn remote_replace_file(session: &RawSftpSession, temp: &str, target: &str) -> Result<(), String> {
    match session.posix_rename(temp, target).await {
        Ok(true) => Ok(()),
        Ok(false) => replace_with_backup(session, temp, target).await,
        Err(e) => match replace_with_backup(session, temp, target).await {
            Ok(()) => Ok(()),
            Err(e2) => Err(format!("原子替换失败：{e}；回退失败：{e2}")),
        },
    }
}

/// 远端重命名替换（`posix_rename` 优先；不支持时备份-替换-回滚）。
pub async fn remote_rename_replace(session: &RawSftpSession, old: &str, new: &str) -> Result<(), String> {
    if old == new {
        return Ok(());
    }
    match session.posix_rename(old, new).await {
        Ok(true) => Ok(()),
        Ok(false) => replace_with_backup(session, old, new).await,
        Err(e) => match replace_with_backup(session, old, new).await {
            Ok(()) => Ok(()),
            Err(e2) => Err(format!("重命名失败：{e}；回退失败：{e2}")),
        },
    }
}

async fn cleanup_remote_temp(session: &RawSftpSession, temp: &str, tracker: &TempTracker) -> Vec<String> {
    let removed = matches!(
        tokio::time::timeout(Duration::from_millis(800), session.remove_file(temp)).await,
        Ok(Ok(_))
    );
    if removed {
        tracker.clear();
        Vec::new()
    } else {
        vec![temp.to_string()]
    }
}

// ---- 单文件传输 --------------------------------------------------------------

enum OneOutcome {
    Ok,
    Cancelled(Vec<String>),
    Failed(String, Vec<String>),
}

async fn upload_one(
    session: &SftpSession,
    local: &Path,
    remote: &str,
    total: u64,
    cancel: &mut watch::Receiver<bool>,
    on_progress: &(dyn Fn(u64, u64) + Send + Sync),
    temp: &TempTracker,
) -> OneOutcome {
    let mut local_file = match tokio::fs::File::open(local).await {
        Ok(f) => f,
        Err(e) => return OneOutcome::Failed(format!("打开本地文件失败：{e}"), Vec::new()),
    };
    let tmp_remote = remote_temp_path(remote);
    temp.set(TempLocation::Remote(tmp_remote.clone()));
    let mut remote_file = match session
        .inner()
        .open_with_flags(&tmp_remote, OpenFlags::CREATE | OpenFlags::WRITE | OpenFlags::TRUNCATE)
        .await
    {
        Ok(f) => f,
        Err(e) => {
            temp.clear();
            return OneOutcome::Failed(format!("创建远端临时文件失败：{e}"), Vec::new());
        }
    };

    let mut buf = vec![0u8; CHUNK_SIZE];
    let mut done = 0u64;
    let mut cancelled = false;
    let mut error: Option<String> = None;
    on_progress(0, total);

    loop {
        if *cancel.borrow() {
            cancelled = true;
            break;
        }
        let read = tokio::select! {
            biased;
            _ = cancel.changed() => { cancelled = true; break; }
            r = local_file.read(&mut buf) => r,
        };
        let n = match read {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => {
                error = Some(format!("读取本地文件失败：{e}"));
                break;
            }
        };
        if *cancel.borrow() {
            cancelled = true;
            break;
        }
        let write = tokio::select! {
            biased;
            _ = cancel.changed() => { cancelled = true; break; }
            r = remote_file.write_all(&buf[..n]) => r,
        };
        if let Err(e) = write {
            error = Some(format!("写入远端文件失败：{e}"));
            break;
        }
        done += n as u64;
        on_progress(done.min(total), total);
    }

    // 同一任务内限时关闭（File::close(self) 消耗所有权；超时 drop 走 close_nowait）。
    let close_res = tokio::time::timeout(CLOSE_TIMEOUT, remote_file.close()).await;
    if cancelled {
        let cleanup = cleanup_remote_temp(session.inner(), &tmp_remote, temp).await;
        return OneOutcome::Cancelled(cleanup);
    }
    if let Some(err) = error {
        let cleanup = cleanup_remote_temp(session.inner(), &tmp_remote, temp).await;
        return OneOutcome::Failed(err, cleanup);
    }
    match close_res {
        Ok(Ok(())) => {}
        Ok(Err(e)) => {
            let cleanup = cleanup_remote_temp(session.inner(), &tmp_remote, temp).await;
            return OneOutcome::Failed(format!("关闭远端临时文件失败：{e}"), cleanup);
        }
        Err(_) => {
            let cleanup = cleanup_remote_temp(session.inner(), &tmp_remote, temp).await;
            return OneOutcome::Failed("关闭远端临时文件超时".to_string(), cleanup);
        }
    }

    match remote_replace_file(session.inner(), &tmp_remote, remote).await {
        Ok(()) => {
            temp.clear();
            OneOutcome::Ok
        }
        Err(e) => {
            let cleanup = cleanup_remote_temp(session.inner(), &tmp_remote, temp).await;
            OneOutcome::Failed(e, cleanup)
        }
    }
}

#[cfg(unix)]
fn local_file_mode(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
fn local_file_mode(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn copy_permissions(from: &std::fs::Metadata, to: &Path) -> std::io::Result<()> {
    std::fs::set_permissions(to, from.permissions())
}

#[cfg(not(unix))]
fn copy_permissions(_from: &std::fs::Metadata, _to: &Path) -> std::io::Result<()> {
    Ok(())
}

async fn download_one(
    session: &SftpSession,
    remote: &str,
    local: &Path,
    total: u64,
    cancel: &mut watch::Receiver<bool>,
    on_progress: &(dyn Fn(u64, u64) + Send + Sync),
    temp: &TempTracker,
) -> OneOutcome {
    if let Some(parent) = local.parent() {
        if !parent.as_os_str().is_empty() {
            if let Err(e) = tokio::fs::create_dir_all(parent).await {
                return OneOutcome::Failed(format!("创建本地目录失败：{e}"), Vec::new());
            }
        }
    }
    let existing_meta = tokio::fs::symlink_metadata(local).await.ok().filter(|m| m.file_type().is_file());
    let tmp_local = local_temp_path(local);
    temp.set(TempLocation::Local(tmp_local.clone()));
    let mut opts = tokio::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        opts.mode(0o600);
    }
    let mut local_file = match opts.open(&tmp_local).await {
        Ok(f) => f,
        Err(e) => {
            temp.clear();
            return OneOutcome::Failed(format!("创建本地临时文件失败：{e}"), Vec::new());
        }
    };
    let mut remote_file = match session.inner().open(remote).await {
        Ok(f) => f,
        Err(e) => {
            let _ = tokio::fs::remove_file(&tmp_local).await;
            temp.clear();
            return OneOutcome::Failed(format!("打开远端文件失败：{e}"), Vec::new());
        }
    };

    let mut buf = vec![0u8; CHUNK_SIZE];
    let mut done = 0u64;
    let mut cancelled = false;
    let mut error: Option<String> = None;
    on_progress(0, total);

    loop {
        if *cancel.borrow() {
            cancelled = true;
            break;
        }
        let read = tokio::select! {
            biased;
            _ = cancel.changed() => { cancelled = true; break; }
            r = remote_file.read(&mut buf) => r,
        };
        let n = match read {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => {
                error = Some(format!("读取远端文件失败：{e}"));
                break;
            }
        };
        if *cancel.borrow() {
            cancelled = true;
            break;
        }
        let write = tokio::select! {
            biased;
            _ = cancel.changed() => { cancelled = true; break; }
            r = local_file.write_all(&buf[..n]) => r,
        };
        if let Err(e) = write {
            error = Some(format!("写入本地文件失败：{e}"));
            break;
        }
        done += n as u64;
        on_progress(done.min(total), total);
    }

    let close_res = tokio::time::timeout(CLOSE_TIMEOUT, remote_file.close()).await;

    if cancelled || error.is_some() {
        drop(local_file);
        let _ = tokio::fs::remove_file(&tmp_local).await;
        temp.clear();
        if cancelled {
            return OneOutcome::Cancelled(Vec::new());
        }
        return OneOutcome::Failed(error.unwrap_or_default(), Vec::new());
    }
    match close_res {
        Ok(Ok(())) => {}
        Ok(Err(e)) => {
            drop(local_file);
            let _ = tokio::fs::remove_file(&tmp_local).await;
            temp.clear();
            return OneOutcome::Failed(format!("关闭远端文件失败：{e}"), Vec::new());
        }
        Err(_) => {
            drop(local_file);
            let _ = tokio::fs::remove_file(&tmp_local).await;
            temp.clear();
            return OneOutcome::Failed("关闭远端文件超时".to_string(), Vec::new());
        }
    }

    if let Err(e) = local_file.flush().await {
        drop(local_file);
        let _ = tokio::fs::remove_file(&tmp_local).await;
        temp.clear();
        return OneOutcome::Failed(format!("刷新本地文件失败：{e}"), Vec::new());
    }
    let _ = local_file.sync_all().await;
    drop(local_file);
    // 目标已存在则沿用其权限，否则 0600。
    let perm_res = match &existing_meta {
        Some(meta) => copy_permissions(meta, &tmp_local),
        None => local_file_mode(&tmp_local),
    };
    let _ = perm_res;
    match tokio::fs::rename(&tmp_local, local).await {
        Ok(()) => {
            temp.clear();
            OneOutcome::Ok
        }
        Err(e) => {
            let _ = tokio::fs::remove_file(&tmp_local).await;
            temp.clear();
            OneOutcome::Failed(format!("替换本地目标失败：{e}"), Vec::new())
        }
    }
}

// ---- 批量执行 -----------------------------------------------------------------

/// 执行传输计划（逐文件分块、取消、原子替换、覆盖策略）。
pub async fn execute_plan(
    session: &SftpSession,
    plan: &FilePlan,
    options: TransferOptions,
    mut cancel: watch::Receiver<bool>,
    progress: Option<ProgressCallback>,
    temp: Arc<TempTracker>,
) -> TransferOutcome {
    let direction = plan.direction();
    let dir_label = direction.label();

    // 1) 建立目录。
    match direction {
        TransferDirection::Download => {
            for dir in &plan.dirs_local {
                if let Err(e) = tokio::fs::create_dir_all(dir).await {
                    return TransferOutcome::Failed {
                        message: format!("创建本地目录 {} 失败：{e}", dir.display()),
                        cleanup_remote: Vec::new(),
                    };
                }
            }
        }
        TransferDirection::Upload => {
            for dir in &plan.dirs_remote {
                if let Err(e) = remote_ensure_dir(session.inner(), dir).await {
                    return TransferOutcome::Failed { message: e, cleanup_remote: Vec::new() };
                }
            }
        }
    }

    let mut skipped = 0usize;
    let total_files = plan.files.len();
    let mut done_files = 0usize;

    for (idx, file) in plan.files.iter().enumerate() {
        if *cancel.borrow() {
            return TransferOutcome::Cancelled {
                message: format!("已取消传输（完成 {done_files}/{total_files} 个文件）"),
                cleanup_remote: Vec::new(),
            };
        }
        if options.skip_existing {
            let exists = match direction {
                TransferDirection::Upload => session.exists(&file.remote).await.unwrap_or(false),
                TransferDirection::Download => tokio::fs::symlink_metadata(&file.local).await.is_ok(),
            };
            if exists {
                skipped += 1;
                done_files += 1;
                continue;
            }
        }
        let file_name = match direction {
            TransferDirection::Upload => local_file_name(&file.local),
            TransferDirection::Download => remote_file_name(&file.remote).to_string(),
        };
        let total = file.size;
        let progress_cb = progress.clone();
        let file_name_for_progress = file_name.clone();
        let reporter = move |done: u64, total_now: u64| {
            if let Some(cb) = &progress_cb {
                cb(TransferProgressInfo {
                    direction,
                    file_name: file_name_for_progress.clone(),
                    done,
                    total: total_now,
                    file_index: idx,
                    file_count: total_files,
                });
            }
        };
        let outcome = match direction {
            TransferDirection::Upload => {
                upload_one(session, &file.local, &file.remote, total, &mut cancel, &reporter, &temp).await
            }
            TransferDirection::Download => {
                download_one(session, &file.remote, &file.local, total, &mut cancel, &reporter, &temp).await
            }
        };
        match outcome {
            OneOutcome::Ok => {
                done_files += 1;
            }
            OneOutcome::Cancelled(cleanup_remote) => {
                return TransferOutcome::Cancelled {
                    message: format!(
                        "已取消{dir_label}：{file_name}（完成 {done_files}/{total_files} 个文件）"
                    ),
                    cleanup_remote,
                };
            }
            OneOutcome::Failed(msg, cleanup_remote) => {
                return TransferOutcome::Failed {
                    message: format!("{dir_label}失败（{file_name}）：{msg}"),
                    cleanup_remote,
                };
            }
        }
    }

    let skip_note =
        if skipped > 0 { format!("，跳过 {skipped} 个已存在文件") } else { String::new() };
    let sym_note = if plan.skipped_symlinks > 0 {
        format!("，跳过 {} 个符号链接", plan.skipped_symlinks)
    } else {
        String::new()
    };
    let message = match direction {
        TransferDirection::Upload => {
            format!("已上传 {done_files} 个文件{skip_note}{sym_note}")
        }
        TransferDirection::Download => {
            format!("已下载 {done_files} 个文件{skip_note}{sym_note}")
        }
    };
    TransferOutcome::Done { message, skipped }
}

fn local_file_name(path: &Path) -> String {
    path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| path.display().to_string())
}

/// 兼容单文件上传（无取消；用于旧 `SftpClient::upload`）。
pub async fn compat_upload_file(
    session: &SftpSession,
    local: &Path,
    remote: &str,
    progress: Option<ProgressCallback>,
) -> SftpResult<String> {
    let meta = tokio::fs::symlink_metadata(local).await.map_err(|e| format!("读取本地文件失败：{e}"))?;
    if meta.file_type().is_symlink() {
        return Err(format!("不跟随符号链接：{}", local.display()));
    }
    let name = local_file_name(local);
    let total = meta.len();
    let (_cancel_tx, mut cancel) = watch::channel(false);
    let temp = TempTracker::default();
    let reporter = move |done: u64, total_now: u64| {
        if let Some(cb) = &progress {
            cb(TransferProgressInfo {
                direction: TransferDirection::Upload,
                file_name: name.clone(),
                done,
                total: total_now,
                file_index: 0,
                file_count: 1,
            });
        }
    };
    match upload_one(session, local, remote, total, &mut cancel, &reporter, &temp).await {
        OneOutcome::Ok => Ok(format!("已上传 {} ({} 字节)", remote_file_name(remote), total)),
        OneOutcome::Cancelled(_) => Err("上传已取消".to_string()),
        OneOutcome::Failed(e, _) => Err(format!("上传失败：{e}")),
    }
}

/// 兼容单文件下载（无取消；用于旧 `SftpClient::download`）。
pub async fn compat_download_file(
    session: &SftpSession,
    remote: &str,
    local: &Path,
    progress: Option<ProgressCallback>,
) -> SftpResult<String> {
    let total = session.inner().symlink_metadata(remote).await.ok().and_then(|m| m.size).unwrap_or(0);
    let name = remote_file_name(remote).to_string();
    let (_cancel_tx, mut cancel) = watch::channel(false);
    let temp = TempTracker::default();
    let reporter = move |done: u64, total_now: u64| {
        if let Some(cb) = &progress {
            cb(TransferProgressInfo {
                direction: TransferDirection::Download,
                file_name: name.clone(),
                done,
                total: total_now,
                file_index: 0,
                file_count: 1,
            });
        }
    };
    match download_one(session, remote, local, total, &mut cancel, &reporter, &temp).await {
        OneOutcome::Ok => Ok(format!("已下载到 {}", local.display())),
        OneOutcome::Cancelled(_) => Err("下载已取消".to_string()),
        OneOutcome::Failed(e, _) => Err(format!("下载失败：{e}")),
    }
}

/// 从冲突列表构造集合（测试/辅助）。
pub fn conflict_set(conflicts: &[String]) -> HashSet<String> {
    conflicts.iter().cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temp_paths_are_sibling_hidden_names() {
        let tmp = remote_temp_path("/home/u/file.txt");
        assert!(tmp.starts_with("/home/u/.file.txt.wtui-tmp."), "{tmp}");
        let bak = remote_backup_path("/home/u/file.txt");
        assert!(bak.starts_with("/home/u/.file.txt.wtui-bak."), "{bak}");
        let local = local_temp_path(Path::new("/tmp/dir/file.bin"));
        let name = local.file_name().unwrap().to_string_lossy().to_string();
        assert!(local.starts_with("/tmp/dir"));
        assert!(name.starts_with(".file.bin.wtui-part."), "{name}");
        assert_ne!(remote_temp_path("/a/b"), remote_temp_path("/a/b"));
    }

    #[test]
    fn plan_upload_file_and_recursive_with_symlink_and_depth() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("src");
        std::fs::create_dir_all(root.join("sub/deep")).unwrap();
        std::fs::write(root.join("a.txt"), b"aaa").unwrap();
        std::fs::write(root.join("sub/b.txt"), b"bbbb").unwrap();
        std::fs::write(root.join("sub/deep/c.txt"), b"c").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("a.txt"), root.join("link.txt")).unwrap();
        let plan = plan_upload(&root, "/remote").unwrap();
        assert_eq!(plan.direction(), TransferDirection::Upload);
        assert_eq!(plan.skipped_symlinks, 1);
        assert_eq!(plan.files.len(), 3);
        let remotes: Vec<&str> = plan.files.iter().map(|f| f.remote.as_str()).collect();
        assert!(remotes.contains(&"/remote/src/a.txt"));
        assert!(remotes.contains(&"/remote/src/sub/b.txt"));
        assert!(remotes.contains(&"/remote/src/sub/deep/c.txt"));
        assert_eq!(plan.total_bytes(), 8);
        let dirs = &plan.dirs_remote;
        assert_eq!(dirs, &vec!["/remote/src", "/remote/src/sub", "/remote/src/sub/deep"]);

        // 单文件
        let one = plan_upload(&root.join("a.txt"), "/remote/src").unwrap();
        assert_eq!(one.files.len(), 1);
        assert_eq!(one.files[0].remote, "/remote/src/a.txt");

        // 深度上限 32：构造 33 层目录
        let deep = dir.path().join("deepcase");
        let mut p = deep.clone();
        std::fs::create_dir_all(&p).unwrap();
        for i in 0..33 {
            p = p.join(format!("d{i}"));
            std::fs::create_dir_all(&p).unwrap();
        }
        let err = plan_upload(&deep, "/r").unwrap_err();
        assert!(err.contains("32"), "深度错误：{err}");

        // 根为符号链接不跟随
        #[cfg(unix)]
        {
            let link_root = dir.path().join("rootlink");
            std::os::unix::fs::symlink(&root, &link_root).unwrap();
            let err = plan_upload(&link_root, "/r").unwrap_err();
            assert!(err.contains("不跟随符号链接"), "{err}");
        }
    }

    #[test]
    fn transfer_job_display_and_direction() {
        let up = TransferJob {
            id: 1,
            session_id: 1,
            kind: TransferJobKind::Upload { local: PathBuf::from("/a/b.txt"), remote_dir: "/r".into() },
        };
        assert_eq!(up.direction(), TransferDirection::Upload);
        assert_eq!(up.display_name(), "b.txt");
        let down = TransferJob {
            id: 2,
            session_id: 1,
            kind: TransferJobKind::Download { remote: "/r/x.bin".into(), local_dir: PathBuf::from("/tmp") },
        };
        assert_eq!(down.direction(), TransferDirection::Download);
        assert_eq!(down.display_name(), "x.bin");
        assert_eq!(TransferDirection::Upload.label(), "上传");
        assert_eq!(TransferDirection::Download.arrow(), "↓");
    }

    #[test]
    fn temp_tracker_tracks_and_takes() {
        let t = TempTracker::default();
        assert!(t.current().is_none());
        t.set(TempLocation::Remote("/r/.a.wtui-tmp.1".into()));
        assert_eq!(t.current(), Some(TempLocation::Remote("/r/.a.wtui-tmp.1".into())));
        assert_eq!(t.take(), Some(TempLocation::Remote("/r/.a.wtui-tmp.1".into())));
        assert!(t.current().is_none());
        t.set(TempLocation::Local(PathBuf::from("/tmp/.a.wtui-part.2")));
        t.clear();
        assert!(t.current().is_none());
    }

    #[test]
    fn conflict_set_contains_all() {
        let set = conflict_set(&["a".into(), "b".into()]);
        assert!(set.contains("a") && set.contains("b") && set.len() == 2);
    }
}
