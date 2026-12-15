pub mod app;
pub mod config;
pub mod keys;
pub mod prompt;
pub mod sftp;
pub mod ssh;
pub mod ssh_config;
pub mod term;
pub mod ui;
pub mod vault;

pub fn config_dir() -> std::path::PathBuf {
    std::path::PathBuf::from("/tmp")
}
pub fn config_path() -> std::path::PathBuf {
    std::path::PathBuf::from("/tmp/config.toml")
}
pub fn vault_path() -> std::path::PathBuf {
    std::path::PathBuf::from("/tmp/vault.bin")
}
