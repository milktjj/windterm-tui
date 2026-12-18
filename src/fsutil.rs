//! 配置目录写入安全工具。
//!
//! * 所有持久化文件通过同目录临时文件 + `rename` 原子提交；
//! * 文件权限 0600、配置目录 0700；
//! * 整个配置目录的写操作由 `.lock` 上的 `flock` 互斥保护。
//!
//! 实现只使用标准库与系统 libc 的 `flock`，不引入网络依赖。

use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use anyhow::{Context, Result};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

fn held_lock_roots() -> &'static Mutex<HashSet<PathBuf>> {
    static HELD: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    HELD.get_or_init(|| Mutex::new(HashSet::new()))
}

/// 配置目录写锁冲突错误。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("配置目录正被另一个 wtui 实例占用（写锁冲突）：{path}")]
pub struct ConfigLockError {
    pub path: PathBuf,
}

/// 在 Unix 上把目录权限设为 0700（尽力而为；不存在则创建）。
pub fn ensure_private_dir(dir: &Path) -> Result<()> {
    if dir.as_os_str().is_empty() {
        return Ok(());
    }
    std::fs::create_dir_all(dir).with_context(|| format!("创建目录失败: {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(dir)?.permissions();
        perms.set_mode(0o700);
        std::fs::set_permissions(dir, perms)
            .with_context(|| format!("设置目录权限失败: {}", dir.display()))?;
    }
    Ok(())
}

/// 以 0600 创建/打开一个文件。
pub fn open_private_write(path: &Path) -> Result<File> {
    if let Some(parent) = path.parent() {
        ensure_private_dir(parent)?;
    }
    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let file = opts.open(path).with_context(|| format!("写入文件失败: {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = file.metadata()?.permissions();
        perms.set_mode(0o600);
        file.set_permissions(perms)?;
    }
    Ok(file)
}

/// 原子写入私有文件（同目录临时文件 0600 → fsync → rename → fsync 目录）。
pub fn atomic_write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    ensure_private_dir(parent)?;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{name}.{}.{}.tmp", std::process::id(), seq));
    let result = (|| -> Result<()> {
        let mut file = open_private_write(&tmp)?;
        file.write_all(bytes).with_context(|| format!("写入临时文件失败: {}", tmp.display()))?;
        file.sync_all().with_context(|| format!("同步临时文件失败: {}", tmp.display()))?;
        drop(file);
        crate::config::set_secure_permissions(&tmp)?;
        std::fs::rename(&tmp, path).with_context(|| format!("原子替换文件失败: {}", path.display()))?;
        if let Ok(dir) = File::open(parent) {
            let _ = dir.sync_all();
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// 以 0600 复制备份文件（目标已存在则覆盖）。
pub fn copy_private(src: &Path, dst: &Path) -> Result<()> {
    let bytes = std::fs::read(src).with_context(|| format!("读取备份源失败: {}", src.display()))?;
    atomic_write_private(dst, &bytes)
}

/// 把一个文件权限设为 0600（POSIX；不存在时忽略）。
pub fn ensure_private_file(path: &Path) -> Result<()> {
    if path.exists() {
        crate::config::set_secure_permissions(path)?;
    }
    Ok(())
}

#[cfg(unix)]
fn flock_fd(file: &File, op: i32) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    unsafe extern "C" {
        fn flock(fd: i32, operation: i32) -> i32;
    }
    let rc = unsafe { flock(file.as_raw_fd(), op) };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(not(unix))]
fn flock_fd(_file: &File, _op: i32) -> std::io::Result<()> {
    Ok(())
}

/// 整个配置目录的长期写锁（GUI 启动后持有；CLI 短持）。
#[derive(Debug)]
pub struct ConfigRootLock {
    file: File,
    root: PathBuf,
    registered: bool,
}

impl ConfigRootLock {
    /// 规范化锁键：使用配置目录的绝对/规范路径，使 GUI 与保存入口识别同一把锁。
    fn lock_key(root: &Path) -> PathBuf {
        if let Ok(canon) = std::fs::canonicalize(root) {
            return canon;
        }
        if root.is_absolute() {
            root.to_path_buf()
        } else if let Ok(cwd) = std::env::current_dir() {
            cwd.join(root)
        } else {
            root.to_path_buf()
        }
    }

    /// 非阻塞获取配置目录独占锁。冲突返回中文 [`ConfigLockError`]。
    pub fn acquire(root: &Path) -> Result<Self, ConfigLockError> {
        ensure_private_dir(root).map_err(|_e| ConfigLockError { path: root.to_path_buf() })?;
        let lock_path = root.join(".lock");
        let mut opts = OpenOptions::new();
        opts.read(true).write(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let file = opts.open(&lock_path).map_err(|_| ConfigLockError { path: lock_path.clone() })?;
        let _ = crate::config::set_secure_permissions(&lock_path);
        #[cfg(unix)]
        {
            const LOCK_EX: i32 = 2;
            const LOCK_NB: i32 = 4;
            if let Err(e) = flock_fd(&file, LOCK_EX | LOCK_NB) {
                return Err(ConfigLockError {
                    path: if e.kind() == std::io::ErrorKind::WouldBlock {
                        lock_path
                    } else {
                        root.to_path_buf()
                    },
                });
            }
        }
        let key = Self::lock_key(root);
        if let Ok(mut held) = held_lock_roots().lock() {
            held.insert(key);
        }
        Ok(Self { file, root: root.to_path_buf(), registered: true })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }
}

impl Drop for ConfigRootLock {
    fn drop(&mut self) {
        let key = Self::lock_key(&self.root);
        if let Ok(mut held) = held_lock_roots().lock() {
            held.remove(&key);
        }
        #[cfg(unix)]
        {
            let _ = flock_fd(&self.file, 8);
        }
        self.registered = false;
    }
}

/// 在未持有长期锁时短持配置目录锁；GUI 已持有时直接执行（避免同进程重复 flock）。
pub fn with_config_write_lock<T>(root: &Path, f: impl FnOnce() -> Result<T>) -> Result<T> {
    let key = ConfigRootLock::lock_key(root);
    let already = held_lock_roots().lock().map(|held| held.contains(&key)).unwrap_or(false);
    if already {
        return f();
    }
    let _guard = ConfigRootLock::acquire(root).map_err(anyhow::Error::new)?;
    f()
}

/// 在指定文件所在配置目录执行短锁写入。
pub fn with_parent_write_lock<T>(path: &Path, f: impl FnOnce() -> Result<T>) -> Result<T> {
    let root = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    with_config_write_lock(root, f)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn atomic_write_is_0600_and_parent_0700() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("cfg");
        let path = root.join("config.toml");
        atomic_write_private(&path, b"hello").unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::metadata(&root).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(std::fs::read(&path).unwrap(), b"hello");
        // 临时文件已 rename，不残留。
        let leftovers: Vec<_> = std::fs::read_dir(&root)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn lock_conflict_is_reported_and_released_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let guard = ConfigRootLock::acquire(dir.path()).unwrap();
        // 直接再次 acquire 必须由 OS flock 拒绝，模拟另一实例。
        let err = ConfigRootLock::acquire(dir.path()).unwrap_err();
        assert!(err.to_string().contains("写锁冲突"), "{err}");
        drop(guard);
        let again = ConfigRootLock::acquire(dir.path());
        assert!(again.is_ok());
    }

    #[test]
    fn nested_short_lock_under_held_gui_lock_succeeds() {
        let dir = tempfile::tempdir().unwrap();
        let _gui = ConfigRootLock::acquire(dir.path()).unwrap();
        let path = dir.path().join("config.toml");
        with_parent_write_lock(&path, || atomic_write_private(&path, b"ok")).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"ok");
    }
}
