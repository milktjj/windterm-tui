pub mod app;
pub mod cli;
pub mod clipboard;
pub mod color;
pub mod config;
pub mod export;
pub mod forward;
pub mod fsutil;
pub mod input;
pub mod keybind;
pub mod keymap;
pub mod keys;
pub mod menu;
pub mod persist;
pub mod platform;
pub mod prompt;
pub mod proxy;
pub mod scrolling;
pub mod search;
pub mod session;
pub mod sftp;
pub mod snippet;
pub mod ssh;
pub mod ssh_config;
pub mod term;
pub mod theme;
pub mod transfer;
pub mod ui;
pub mod url;
pub mod vault;
pub mod windterm;
pub mod workspace;

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use anyhow::{bail, Result};

/// 配置目录名（位于 `$XDG_CONFIG_HOME` 或 `$HOME/.config` 下）。
pub const APP_DIR_NAME: &str = "windterm-tui";
/// 默认配置文件名。
pub const CONFIG_FILE_NAME: &str = "config.toml";
/// 默认凭据库文件名。
pub const VAULT_FILE_NAME: &str = "vault.bin";
/// 端口转发规则文件名。
pub const FORWARDS_FILE_NAME: &str = "forwards.toml";

/// 解析后的应用路径集合。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    /// 配置文件完整路径。
    pub config: PathBuf,
    /// 配置根目录（`vault.bin` / `forwards.toml` 的默认父目录）。
    pub config_root: PathBuf,
    /// 凭据库完整路径。
    pub vault: PathBuf,
    /// 端口转发规则完整路径。
    pub forwards: PathBuf,
}

/// 校验 `--config` 给出的路径：必须指向一个文件（可以尚不存在），不能以路径分隔符结尾，
/// 也不能是目录。
fn validate_config_arg(path: &Path) -> Result<()> {
    if path.as_os_str().is_empty() {
        bail!("无效的 --config 路径：路径不能为空");
    }
    let raw = path.as_os_str().to_string_lossy();
    if raw.ends_with('/') || (cfg!(windows) && raw.ends_with('\\')) {
        bail!("无效的 --config 路径 \"{raw}\"：必须指定配置文件路径，不能以 / 结尾");
    }
    match path.file_name() {
        Some(name) if !name.is_empty() => {}
        _ => bail!("无效的 --config 路径 \"{raw}\"：必须包含非空的文件名"),
    }
    if path.is_dir() {
        bail!("无效的 --config 路径 \"{raw}\"：该路径是一个目录，需要指定配置文件");
    }
    Ok(())
}

/// 由显式 `--config` 路径推导配置根目录（父目录；无父目录时使用 `.`）。
fn config_root_for_arg(path: &Path) -> Result<PathBuf> {
    validate_config_arg(path)?;
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => Ok(parent.to_path_buf()),
        _ => Ok(PathBuf::from(".")),
    }
}

/// 不读取环境变量的纯函数版本：按规则解析配置根目录。
///
/// 传入 `None` 表示该环境变量未设置；空字符串按“未设置”处理。
pub fn resolve_config_root_from(
    config_arg: Option<&Path>,
    xdg_config_home: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Result<PathBuf> {
    if let Some(path) = config_arg {
        return config_root_for_arg(path);
    }
    if let Some(xdg) = xdg_config_home {
        if !xdg.is_empty() {
            return Ok(PathBuf::from(xdg).join(APP_DIR_NAME));
        }
    }
    if let Some(home) = home {
        if !home.is_empty() {
            return Ok(PathBuf::from(home).join(".config").join(APP_DIR_NAME));
        }
    }
    bail!(
        "无法确定配置目录：未设置 HOME 或 XDG_CONFIG_HOME；请设置环境变量，或使用 --config 指定配置文件路径"
    );
}

/// 读取当前进程环境变量解析配置根目录。
pub fn resolve_config_root(config_arg: Option<&Path>) -> Result<PathBuf> {
    let xdg = std::env::var_os("XDG_CONFIG_HOME");
    let home = std::env::var_os("HOME");
    resolve_config_root_from(config_arg, xdg.as_deref(), home.as_deref())
}

/// 纯函数版本：解析配置文件、配置根目录、凭据库与转发规则路径。
pub fn resolve_paths_from(
    config_arg: Option<&Path>,
    vault_arg: Option<&Path>,
    xdg_config_home: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Result<AppPaths> {
    let config_root = resolve_config_root_from(config_arg, xdg_config_home, home)?;
    let config = match config_arg {
        Some(path) => {
            validate_config_arg(path)?;
            path.to_path_buf()
        }
        None => config_root.join(CONFIG_FILE_NAME),
    };
    let vault = match vault_arg {
        Some(path) => path.to_path_buf(),
        None => config_root.join(VAULT_FILE_NAME),
    };
    let forwards = config_root.join(FORWARDS_FILE_NAME);
    Ok(AppPaths { config, config_root, vault, forwards })
}

/// 按当前环境解析全部应用路径。
pub fn resolve_paths(config_arg: Option<&Path>, vault_arg: Option<&Path>) -> Result<AppPaths> {
    let xdg = std::env::var_os("XDG_CONFIG_HOME");
    let home = std::env::var_os("HOME");
    resolve_paths_from(config_arg, vault_arg, xdg.as_deref(), home.as_deref())
}

/// 默认配置根目录（读取环境变量；`XDG_CONFIG_HOME` 非空优先，其次 `$HOME/.config`）。
pub fn config_dir() -> Result<PathBuf> {
    resolve_config_root(None)
}

/// 默认配置文件路径。
pub fn config_path() -> Result<PathBuf> {
    Ok(resolve_paths(None, None)?.config)
}

/// 默认凭据库路径。
pub fn vault_path() -> Result<PathBuf> {
    Ok(resolve_paths(None, None)?.vault)
}

/// 默认端口转发规则路径。
pub fn forwards_path() -> Result<PathBuf> {
    Ok(resolve_paths(None, None)?.forwards)
}

/// 给定配置根目录的凭据库路径（显式 `--vault` 优先）。
pub fn vault_path_for(config_root: &Path, vault_arg: Option<&Path>) -> PathBuf {
    vault_arg.map(Path::to_path_buf).unwrap_or_else(|| config_root.join(VAULT_FILE_NAME))
}

/// 给定配置根目录的转发规则路径。
pub fn forwards_path_for(config_root: &Path) -> PathBuf {
    config_root.join(FORWARDS_FILE_NAME)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(
        config: Option<&str>,
        vault: Option<&str>,
        xdg: Option<&str>,
        home: Option<&str>,
    ) -> Result<AppPaths> {
        resolve_paths_from(
            config.map(Path::new),
            vault.map(Path::new),
            xdg.map(OsStr::new),
            home.map(OsStr::new),
        )
    }

    #[test]
    fn explicit_config_uses_parent_directory_as_root() {
        let p = paths(Some("/etc/wtui/custom.toml"), None, Some("/xdg"), Some("/home/u")).unwrap();
        assert_eq!(p.config, PathBuf::from("/etc/wtui/custom.toml"));
        assert_eq!(p.config_root, PathBuf::from("/etc/wtui"));
        assert_eq!(p.vault, PathBuf::from("/etc/wtui/vault.bin"));
        assert_eq!(p.forwards, PathBuf::from("/etc/wtui/forwards.toml"));
    }

    #[test]
    fn relative_config_without_parent_uses_dot() {
        let p = paths(Some("custom.toml"), None, None, None).unwrap();
        assert_eq!(p.config, PathBuf::from("custom.toml"));
        assert_eq!(p.config_root, PathBuf::from("."));
        assert_eq!(p.vault, PathBuf::from("./vault.bin"));
        assert_eq!(p.forwards, PathBuf::from("./forwards.toml"));
    }

    #[test]
    fn relative_config_in_subdirectory_uses_that_parent() {
        let p = paths(Some("conf/custom.toml"), None, None, None).unwrap();
        assert_eq!(p.config_root, PathBuf::from("conf"));
        assert_eq!(p.vault, PathBuf::from("conf/vault.bin"));
    }

    #[test]
    fn explicit_vault_wins_over_derived_vault() {
        let p = paths(Some("/tmp/x/config.toml"), Some("/secret/my-vault.bin"), None, None).unwrap();
        assert_eq!(p.vault, PathBuf::from("/secret/my-vault.bin"));
        assert_eq!(p.forwards, PathBuf::from("/tmp/x/forwards.toml"));
    }

    #[test]
    fn config_with_trailing_slash_is_rejected() {
        for bad in ["dir/", "/etc/wtui/"] {
            let err = paths(Some(bad), None, None, None).unwrap_err().to_string();
            assert!(err.contains("--config") && err.contains('/'), "错误不清晰：{err}");
        }
    }

    #[test]
    fn config_pointing_at_directory_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let err = paths(Some(dir.path().to_str().unwrap()), None, None, None).unwrap_err().to_string();
        assert!(err.contains("目录"), "错误不清晰：{err}");
    }

    #[test]
    fn config_without_filename_is_rejected() {
        let err = paths(Some("."), None, None, None).unwrap_err().to_string();
        assert!(err.contains("--config"), "{err}");
        let err = paths(Some("/"), None, None, None).unwrap_err().to_string();
        assert!(err.contains("--config"), "{err}");
        let err = paths(Some(""), None, None, None).unwrap_err().to_string();
        assert!(err.contains("不能为空"), "{err}");
    }

    #[test]
    fn config_file_may_not_exist_yet() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("does-not-exist.toml");
        let p = paths(Some(path.to_str().unwrap()), None, None, None).unwrap();
        assert_eq!(p.config, path);
        assert_eq!(p.config_root, dir.path());
    }

    #[test]
    fn xdg_config_home_nonempty_wins_over_home() {
        let p = paths(None, None, Some("/xdg"), Some("/home/u")).unwrap();
        assert_eq!(p.config_root, PathBuf::from("/xdg/windterm-tui"));
        assert_eq!(p.config, PathBuf::from("/xdg/windterm-tui/config.toml"));
        assert_eq!(p.vault, PathBuf::from("/xdg/windterm-tui/vault.bin"));
        assert_eq!(p.forwards, PathBuf::from("/xdg/windterm-tui/forwards.toml"));
    }

    #[test]
    fn xdg_empty_or_missing_falls_back_to_home() {
        let absent = paths(None, None, None, Some("/home/u")).unwrap();
        assert_eq!(absent.config_root, PathBuf::from("/home/u/.config/windterm-tui"));
        let empty = paths(None, None, Some(""), Some("/home/u")).unwrap();
        assert_eq!(empty.config_root, PathBuf::from("/home/u/.config/windterm-tui"));
        assert_eq!(empty.config, PathBuf::from("/home/u/.config/windterm-tui/config.toml"));
    }

    #[test]
    fn missing_home_and_xdg_returns_clear_error() {
        let err = paths(None, None, None, None).unwrap_err().to_string();
        assert!(err.contains("HOME") && err.contains("XDG_CONFIG_HOME"), "{err}");
        let err = paths(None, None, Some(""), None).unwrap_err().to_string();
        assert!(err.contains("HOME"), "{err}");
        let err = paths(None, None, None, Some("")).unwrap_err().to_string();
        assert!(err.contains("HOME"), "{err}");
    }
}
