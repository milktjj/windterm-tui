//! `~/.ssh/config` 解析与导入。
//!
//! 支持常用字段：`Host`（多模式 / 通配符）、`HostName` / `Port` / `User` / `IdentityFile` /
//! `ProxyJump`（单跳：`user@host[:port]` 或别名，`none` 表示不设置）与 `ProxyCommand`
//! （检测到则跳过该 Host 并报告）。通配符模式会被跳过不导入。

use std::path::Path;

use crate::config::{AuthKind, HostConfig};

/// `~/.ssh/config` 中的一条记录（对应一个 `Host` 段）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshConfigEntry {
    /// `Host` 后的原始模式串（可能包含多个以空白分隔的模式）。
    pub pattern: String,
    pub hostname: String,
    pub port: u16,
    pub user: String,
    pub identity_file: Option<String>,
    /// `ProxyJump` 原始值（含 `none`）。
    pub proxy_jump: Option<String>,
    /// `ProxyCommand` 原始值。
    pub proxy_command: Option<String>,
}

impl SshConfigEntry {
    /// 拆分为多个模式。
    pub fn patterns(&self) -> Vec<&str> {
        self.pattern.split_whitespace().collect()
    }

    /// 是否是通配符模式（包含 `*` / `?`，或 OpenSSH 的否定模式 `!`）。
    pub fn is_wildcard_pattern(pattern: &str) -> bool {
        pattern.contains('*') || pattern.contains('?') || pattern.starts_with('!')
    }

    /// 条目是否包含任何通配符模式。
    pub fn is_wildcard(&self) -> bool {
        self.patterns().iter().any(|p| Self::is_wildcard_pattern(p))
    }

    /// 该段是否只包含通配符模式（没有可导入的具体主机名）。
    pub fn only_wildcards(&self) -> bool {
        self.patterns().iter().all(|p| Self::is_wildcard_pattern(p))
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
                    proxy_jump: None,
                    proxy_command: None,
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
            "proxyjump" => {
                if let Some(item) = current.as_mut() {
                    item.proxy_jump = Some(value);
                }
            }
            "proxycommand" => {
                if let Some(item) = current.as_mut() {
                    item.proxy_command = Some(value);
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

/// 把 `~/.ssh/config` 条目转换成应用内的主机配置（旧简化入口；支持多模式与通配符跳过）。
pub fn to_host_configs(entries: &[SshConfigEntry]) -> Vec<HostConfig> {
    let mut out = Vec::new();
    for e in entries {
        for pattern in e.patterns() {
            if SshConfigEntry::is_wildcard_pattern(pattern) {
                continue;
            }
            let hostname = if e.hostname.trim().is_empty() { pattern } else { e.hostname.as_str() };
            let mut host = HostConfig::new(format!("sshcfg-{pattern}"), pattern, hostname);
            host.port = e.port;
            host.username = e.user.clone();
            if let Some(key) = &e.identity_file {
                host.private_key_path = Some(key.clone());
                host.auth = AuthKind::KeyOrPassword;
            }
            out.push(host);
        }
    }
    out
}

/// 导入结果摘要。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportSummary {
    /// 新增主机数（不含自动创建的跳板机）。
    pub added: usize,
    /// 更新已有主机跳板机设置的数量。
    pub updated: usize,
    /// 自动创建的跳板机主机条目。
    pub created_jumps: Vec<HostConfig>,
    /// 复用已有跳板机条目的次数。
    pub reused_jumps: usize,
    /// 跳过 / 警告信息（中文）。
    pub skipped: Vec<String>,
}

impl ImportSummary {
    /// 一行摘要（用于状态栏）。
    pub fn summary_line(&self) -> String {
        let mut parts = vec![format!("已从 ~/.ssh/config 导入 {} 个主机", self.added)];
        if self.updated > 0 {
            parts.push(format!("更新 {} 个跳板机设置", self.updated));
        }
        if !self.created_jumps.is_empty() {
            let names: Vec<String> = self
                .created_jumps
                .iter()
                .map(|h| format!("{}（{}@{}:{}）", h.display_name(), h.username, h.host, h.port))
                .collect();
            parts.push(format!("新建跳板机：{}", names.join("、")));
        }
        if self.reused_jumps > 0 {
            parts.push(format!("复用 {} 个跳板机条目", self.reused_jumps));
        }
        if !self.skipped.is_empty() {
            parts.push(format!("跳过：{}", self.skipped.join("；")));
        }
        parts.join("；")
    }
}

/// 解析 `host[:port]`（支持 `[ipv6]:port`）。
fn split_host_port(raw: &str) -> Option<(String, Option<u16>)> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    if let Some(rest) = raw.strip_prefix('[') {
        let end = rest.find(']')?;
        let host = rest[..end].to_string();
        let tail = &rest[end + 1..];
        if tail.is_empty() {
            return Some((host, None));
        }
        let port = tail.strip_prefix(':')?.parse::<u16>().ok().filter(|p| *p > 0)?;
        return Some((host, Some(port)));
    }
    if raw.matches(':').count() > 1 {
        // 未加方括号的 IPv6 视为非法。
        return None;
    }
    if let Some((host, port)) = raw.rsplit_once(':') {
        if host.is_empty() {
            return None;
        }
        let port = port.parse::<u16>().ok().filter(|p| *p > 0)?;
        return Some((host.to_string(), Some(port)));
    }
    Some((raw.to_string(), None))
}

/// 查找别名对应的 Host 段（精确匹配具体模式）。
fn find_alias<'a>(entries: &'a [SshConfigEntry], alias: &str) -> Option<&'a SshConfigEntry> {
    for e in entries {
        for pattern in e.patterns() {
            if !SshConfigEntry::is_wildcard_pattern(pattern) && pattern.eq_ignore_ascii_case(alias) {
                return Some(e);
            }
        }
    }
    None
}

enum JumpOutcome {
    None,
    Jump { jump: Box<HostConfig> },
    Skip(String),
}

fn resolve_jump(
    entries: &[SshConfigEntry],
    spec: Option<&str>,
    target_user: &str,
    hosts: &mut Vec<HostConfig>,
    summary: &mut ImportSummary,
) -> JumpOutcome {
    let Some(spec) = spec.map(str::trim).filter(|s| !s.is_empty()) else {
        return JumpOutcome::None;
    };
    if spec.eq_ignore_ascii_case("none") {
        return JumpOutcome::None;
    }
    if spec.contains(',') {
        return JumpOutcome::Skip(format!("不支持多跳 ProxyJump（{spec}）"));
    }
    let (explicit_user, host_part) = match spec.split_once('@') {
        Some((u, h)) => {
            let u = u.trim();
            if u.is_empty() || h.trim().is_empty() || h.contains('@') {
                return JumpOutcome::Skip(format!("ProxyJump 格式无效（{spec}）"));
            }
            (Some(u.to_string()), h.trim())
        }
        None => (None, spec),
    };
    let Some((alias, explicit_port)) = split_host_port(host_part) else {
        return JumpOutcome::Skip(format!("ProxyJump 格式无效（{spec}）"));
    };
    let alias_entry = find_alias(entries, &alias);
    if let Some(entry) = alias_entry {
        if entry
            .proxy_jump
            .as_deref()
            .map(str::trim)
            .is_some_and(|p| !p.is_empty() && !p.eq_ignore_ascii_case("none"))
        {
            return JumpOutcome::Skip(format!("跳板机别名 {alias} 自身配置了 ProxyJump（不支持多跳）"));
        }
        if entry.proxy_command.as_deref().map(str::trim).is_some_and(|p| !p.is_empty()) {
            return JumpOutcome::Skip(format!("跳板机别名 {alias} 使用了 ProxyCommand"));
        }
    }
    let resolved_host = alias_entry
        .map(|e| e.hostname.trim())
        .filter(|h| !h.is_empty())
        .unwrap_or(alias.as_str())
        .to_string();
    let port = explicit_port.or_else(|| alias_entry.map(|e| e.port)).unwrap_or(22);
    let user = explicit_user
        .or_else(|| alias_entry.map(|e| e.user.trim().to_string()).filter(|u| !u.is_empty()))
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| target_user.to_string());

    if let Some(existing) =
        hosts.iter().find(|h| h.host == resolved_host && h.port == port && h.username == user)
    {
        summary.reused_jumps += 1;
        return JumpOutcome::Jump { jump: Box::new(existing.clone()) };
    }
    let id = unique_host_id(hosts, &format!("sshcfg-jump-{}", sanitize_id(&alias)));
    let name = if alias != resolved_host { alias.clone() } else { resolved_host.clone() };
    let mut jump = HostConfig::new(id, name, resolved_host);
    jump.port = port;
    jump.username = user;
    jump.auth = AuthKind::KeyOrPassword;
    if let Some(key) = alias_entry.and_then(|e| e.identity_file.clone()) {
        jump.private_key_path = Some(key);
    }
    hosts.push(jump.clone());
    summary.created_jumps.push(jump.clone());
    JumpOutcome::Jump { jump: Box::new(jump) }
}

fn sanitize_id(s: &str) -> String {
    let out: String = s
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' { c } else { '-' })
        .collect();
    if out.is_empty() {
        "jump".to_string()
    } else {
        out
    }
}

fn unique_host_id(hosts: &[HostConfig], base: &str) -> String {
    let mut candidate = base.to_string();
    let mut n = 2u32;
    while hosts.iter().any(|h| h.id == candidate) {
        candidate = format!("{base}-{n}");
        n += 1;
    }
    candidate
}

/// 把解析出的 ssh config 条目导入 `hosts`（就地修改），返回摘要。
pub fn import_entries(entries: &[SshConfigEntry], hosts: &mut Vec<HostConfig>) -> ImportSummary {
    let mut summary = ImportSummary::default();

    for entry in entries {
        let concrete: Vec<&str> =
            entry.patterns().into_iter().filter(|p| !SshConfigEntry::is_wildcard_pattern(p)).collect();
        if concrete.is_empty() {
            continue;
        }
        let label = concrete.join(",");
        if entry.proxy_command.as_deref().map(str::trim).is_some_and(|p| !p.is_empty()) {
            summary.skipped.push(format!("Host {label}：包含 ProxyCommand，已跳过"));
            continue;
        }
        // 先验证并解析 ProxyJump（可能创建跳板机条目）。
        let target_user = entry.user.trim().to_string();
        let jump_id =
            match resolve_jump(entries, entry.proxy_jump.as_deref(), &target_user, hosts, &mut summary) {
                JumpOutcome::None => None,
                JumpOutcome::Jump { jump, .. } => Some(jump.id.clone()),
                JumpOutcome::Skip(reason) => {
                    summary.skipped.push(format!("Host {label}：{reason}，已跳过"));
                    continue;
                }
            };

        for pattern in concrete {
            let hostname = if entry.hostname.trim().is_empty() { pattern } else { entry.hostname.as_str() };
            if let Some(existing) = hosts.iter_mut().find(|h| {
                h.name == pattern && h.host == hostname && h.port == entry.port && h.username == target_user
            }) {
                // 已有 proxy_jump 不覆盖；没有时才补齐。
                let has_jump = existing.proxy_jump.as_deref().map(str::trim).is_some_and(|p| !p.is_empty());
                if !has_jump {
                    if let Some(jid) = jump_id.as_ref() {
                        existing.proxy_jump = Some(jid.clone());
                        summary.updated += 1;
                    }
                }
                continue;
            }
            let id = unique_host_id(hosts, &format!("sshcfg-{}", sanitize_id(pattern)));
            let mut host = HostConfig::new(id, pattern, hostname);
            host.port = entry.port;
            host.username = target_user.clone();
            if let Some(key) = &entry.identity_file {
                host.private_key_path = Some(key.clone());
                host.auth = AuthKind::KeyOrPassword;
            }
            host.proxy_jump = jump_id.clone();
            hosts.push(host);
            summary.added += 1;
        }
    }
    summary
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

    #[test]
    fn multi_pattern_host_imports_concrete_patterns_and_skips_wildcards() {
        let entries = parse("Host web *.example.com api\n  HostName 10.0.0.8\n  User deploy\n");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].patterns(), vec!["web", "*.example.com", "api"]);
        let hosts = to_host_configs(&entries);
        let names: Vec<&str> = hosts.iter().map(|h| h.name.as_str()).collect();
        assert_eq!(names, vec!["web", "api"]);
        assert!(hosts.iter().all(|h| h.host == "10.0.0.8" && h.username == "deploy"));
    }

    #[test]
    fn parse_reads_proxy_jump_and_proxy_command() {
        let entries = parse(
            "Host a\n  HostName 10.0.0.1\n  ProxyJump ops@jump.example.com:2200\n\
             Host b\n  HostName 10.0.0.2\n  ProxyCommand ssh -W %h:%p gw\n\
             Host c\n  HostName 10.0.0.3\n  ProxyJump none\n",
        );
        assert_eq!(entries[0].proxy_jump.as_deref(), Some("ops@jump.example.com:2200"));
        assert_eq!(entries[1].proxy_command.as_deref(), Some("ssh -W %h:%p gw"));
        assert_eq!(entries[2].proxy_jump.as_deref(), Some("none"));
    }

    #[test]
    fn import_single_jump_with_explicit_user_host_port_creates_jump_host() {
        let entries =
            parse("Host target\n  HostName 10.0.0.9\n  User alice\n  ProxyJump ops@jump.example.com:2222\n");
        let mut hosts = Vec::new();
        let s = import_entries(&entries, &mut hosts);
        assert_eq!(s.added, 1);
        assert_eq!(s.created_jumps.len(), 1);
        let jump = &s.created_jumps[0];
        assert_eq!(jump.host, "jump.example.com");
        assert_eq!(jump.port, 2222);
        assert_eq!(jump.username, "ops");
        assert_eq!(jump.auth, AuthKind::KeyOrPassword);
        let target = hosts.iter().find(|h| h.name == "target").unwrap();
        assert_eq!(target.proxy_jump.as_deref(), Some(jump.id.as_str()));
        assert!(s.summary_line().contains("新建跳板机"));
    }

    #[test]
    fn import_jump_alias_resolves_hostname_port_user_and_dedupes() {
        let entries = parse(
            "Host a\n  HostName 10.0.0.1\n  User alice\n  ProxyJump jumpal\n\
             Host b\n  HostName 10.0.0.3\n  User bob\n  ProxyJump ops@10.0.0.2:2200\n\
             Host jumpal\n  HostName 10.0.0.2\n  Port 2200\n  User ops\n",
        );
        let mut hosts = Vec::new();
        let s = import_entries(&entries, &mut hosts);
        // jumpal 本身也是一个普通主机；a/b 共用同一个跳板机条目。
        assert_eq!(s.created_jumps.len(), 1, "相同 host+port+user 应复用跳板机条目");
        assert_eq!(s.reused_jumps, 1);
        let a = hosts.iter().find(|h| h.name == "a").unwrap();
        let b = hosts.iter().find(|h| h.name == "b").unwrap();
        assert_eq!(a.proxy_jump, b.proxy_jump);
        let jump_id = a.proxy_jump.as_deref().unwrap();
        let jump = hosts.iter().find(|h| h.id == jump_id).unwrap();
        assert_eq!((jump.host.as_str(), jump.port, jump.username.as_str()), ("10.0.0.2", 2200, "ops"));
    }

    #[test]
    fn import_does_not_overwrite_existing_proxy_jump() {
        let entries = parse("Host target\n  HostName 10.0.0.9\n  User alice\n  ProxyJump ops@newjump:2222\n");
        let mut existing = HostConfig::new("keep", "target", "10.0.0.9");
        existing.username = "alice".into();
        existing.proxy_jump = Some("existing-jump".into());
        let mut hosts = vec![existing];
        let s = import_entries(&entries, &mut hosts);
        assert_eq!(s.added, 0);
        assert_eq!(s.updated, 0);
        let target = hosts.iter().find(|h| h.name == "target").unwrap();
        assert_eq!(target.proxy_jump.as_deref(), Some("existing-jump"));
    }

    #[test]
    fn import_jump_none_leaves_proxy_jump_empty() {
        let entries = parse("Host plain\n  HostName 10.0.0.4\n  User bob\n  ProxyJump none\n");
        let mut hosts = Vec::new();
        let s = import_entries(&entries, &mut hosts);
        assert_eq!(s.added, 1);
        assert!(s.created_jumps.is_empty());
        assert!(hosts[0].proxy_jump.is_none());
    }

    #[test]
    fn import_skips_multi_hop_and_proxy_command_with_report() {
        let entries = parse(
            "Host multi\n  HostName 10.0.0.1\n  ProxyJump a,b\n\
             Host cmd\n  HostName 10.0.0.2\n  ProxyCommand nc %h %p\n\
             Host ok\n  HostName 10.0.0.3\n",
        );
        let mut hosts = Vec::new();
        let s = import_entries(&entries, &mut hosts);
        assert_eq!(s.added, 1);
        assert_eq!(s.skipped.len(), 2);
        assert!(s.skipped.iter().any(|m| m.contains("multi") && m.contains("多跳")), "{:?}", s.skipped);
        assert!(s.skipped.iter().any(|m| m.contains("cmd") && m.contains("ProxyCommand")), "{:?}", s.skipped);
        assert!(hosts.iter().any(|h| h.name == "ok"));
        assert!(!hosts.iter().any(|h| h.name == "multi" || h.name == "cmd"));
    }
}
