//! `~/.ssh/config` 解析与导入。
//!
//! 只支持常用字段：`Host` / `HostName` / `Port` / `User` / `IdentityFile`。
//! 通配符模式（`*`、`?`）会被跳过。

use std::path::Path;

use crate::config::{AuthKind, HostConfig};

/// `~/.ssh/config` 中的一条记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshConfigEntry {
    pub pattern: String,
    pub hostname: String,
    pub port: u16,
    pub user: String,
    pub identity_file: Option<String>,
}

impl SshConfigEntry {
    /// 是否是通配符模式。
    pub fn is_wildcard(&self) -> bool {
        self.pattern.contains('*') || self.pattern.contains('?')
    }
}

/// 解析 `~/.ssh/config` 文本。
pub fn parse(text: &str) -> Vec<SshConfigEntry> {
    let mut out: Vec<SshConfigEntry> = Vec::new();
    let mut current: Option<SshConfigEntry> = None;

    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.splitn(2, char::is_whitespace);
        let key = parts.next().unwrap_or("").to_ascii_lowercase();
        let value = parts.next().unwrap_or("").trim().to_string();
        match key.as_str() {
            "host" => {
                if let Some(item) = current.take() {
                    out.push(item);
                }
                current = Some(SshConfigEntry {
                    pattern: value,
                    hostname: String::new(),
                    port: 22,
                    user: String::new(),
                    identity_file: None,
                });
            }
            "hostname" => {
                if let Some(item) = current.as_mut() {
                    item.hostname = value;
                }
            }
            "port" => {
                if let Some(item) = current.as_mut() {
                    item.port = value.parse().unwrap_or(22);
                }
            }
            "user" => {
                if let Some(item) = current.as_mut() {
                    item.user = value;
                }
            }
            "identityfile" => {
                if let Some(item) = current.as_mut() {
                    item.identity_file = Some(value);
                }
            }
            _ => {}
        }
    }
    if let Some(item) = current.take() {
        out.push(item);
    }
    out
}

/// 从文件读取并解析。
pub fn parse_file(path: &Path) -> std::io::Result<Vec<SshConfigEntry>> {
    let text = std::fs::read_to_string(path)?;
    Ok(parse(&text))
}

/// 把 `~/.ssh/config` 条目转换成应用内的主机配置。
pub fn to_host_configs(entries: &[SshConfigEntry]) -> Vec<HostConfig> {
    entries
        .iter()
        .filter(|e| !e.is_wildcard() && !e.hostname.is_empty())
        .map(|e| {
            let mut host = HostConfig::new(
                format!("sshcfg-{}", e.pattern),
                e.pattern.clone(),
                e.hostname.clone(),
            );
            host.port = e.port;
            host.username = e.user.clone();
            if let Some(key) = &e.identity_file {
                host.private_key_path = Some(key.clone());
                host.auth = AuthKind::KeyOrPassword;
            }
            host
        })
        .collect()
}

/// 默认的 `~/.ssh/config` 路径。
pub fn default_path() -> Option<std::path::PathBuf> {
    dirs::home_dir().map(|h| h.join(".ssh").join("config"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
# 这是注释
Host web
    HostName web.example.com
    User www
    Port 2222

Host db
    HostName 10.0.0.5
    IdentityFile ~/.ssh/id_ed25519

Host *
    ServerAliveInterval 60
";

    #[test]
    fn parses_entries() {
        let entries = parse(SAMPLE);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].pattern, "web");
        assert_eq!(entries[0].hostname, "web.example.com");
        assert_eq!(entries[0].port, 2222);
        assert_eq!(entries[0].user, "www");
        assert_eq!(entries[1].hostname, "10.0.0.5");
        assert_eq!(entries[1].identity_file.as_deref(), Some("~/.ssh/id_ed25519"));
        assert_eq!(entries[1].port, 22);
    }

    #[test]
    fn wildcards_are_detected_and_skipped() {
        let entries = parse(SAMPLE);
        assert!(entries[2].is_wildcard());
        let hosts = to_host_configs(&entries);
        assert_eq!(hosts.len(), 2);
        assert_eq!(hosts[0].host, "web.example.com");
        assert_eq!(hosts[0].port, 2222);
        assert_eq!(hosts[0].username, "www");
        assert_eq!(hosts[1].auth, AuthKind::KeyOrPassword);
        assert_eq!(hosts[1].private_key_path.as_deref(), Some("~/.ssh/id_ed25519"));
    }

    #[test]
    fn empty_input_yields_nothing() {
        assert!(parse("").is_empty());
        assert!(to_host_configs(&[]).is_empty());
    }
}
