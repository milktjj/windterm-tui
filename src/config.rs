//! 主机与通用配置。
//!
//! 配置与凭据分开存放：
//! * `config.toml` —— 主机列表、通用设置、已知主机密钥指纹（**不含任何密码**）
//! * `vault.bin`  —— 加密后的凭据（见 [`crate::vault`])

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// 默认的“远端提示密码”匹配正则。
pub const DEFAULT_PROMPT_PATTERN: &str = r"(?i)(password|passphrase|密码|口令).*[:：]\s*$";

/// 默认下载目录（相对 `~`）。
pub const DEFAULT_DOWNLOAD_DIR: &str = "~/Downloads";

/// 默认的本地回滚键组（不发送给远端）。
pub const DEFAULT_SCROLLBACK_KEYS: [&str; 3] = ["pgup", "pgdn", "home"];

/// 默认的行滚动键组（MacBook 没有 PgUp/PgDn 时可用）。
pub const DEFAULT_SCROLL_LINE_KEYS: [&str; 2] = ["alt+up", "alt+down"];

/// 认证方式。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthKind {
    /// 仅密码认证。
    #[default]
    Password,
    /// 仅公钥认证。
    Key,
    /// 公钥优先，失败后回退到密码。
    KeyOrPassword,
}

impl AuthKind {
    pub fn label(&self) -> &'static str {
        match self {
            AuthKind::Password => "密码",
            AuthKind::Key => "私钥",
            AuthKind::KeyOrPassword => "私钥/密码",
        }
    }
}

/// 默认端口。
pub fn default_port() -> u16 {
    22
}

/// 单个 SSH 主机条目。
///
/// `last_connected_at` 是运行期记录（Unix 秒），不参与相等比较，也不影响主机草稿校验。
#[derive(Debug, Clone, Eq, Serialize, Deserialize)]
pub struct HostConfig {
    /// 稳定唯一 id，用于关联凭据与已知主机密钥。
    pub id: String,
    /// 显示名称。
    #[serde(default)]
    pub name: String,
    /// 主机地址或 IP。
    #[serde(default)]
    pub host: String,
    /// SSH 端口。
    pub port: u16,
    /// 登录用户名。
    pub username: String,
    /// 认证方式。
    #[serde(default)]
    pub auth: AuthKind,
    /// 私钥路径（可为 `~` 开头）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub private_key_path: Option<String>,
    /// 私钥口令在凭据库中的条目 id。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_passphrase_ref: Option<String>,
    /// 登录密码在凭据库中的条目 id。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_ref: Option<String>,
    /// 备注。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// 跳板机主机 id（引用同一配置中的另一台主机；跳板机自身不得再配置跳板机）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_jump: Option<String>,
    /// HTTP / SOCKS5 代理 URL（`http://host[:port]` / `socks5://host[:port]`，禁止 userinfo）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub proxy_url: String,
    /// 代理认证在凭据库中的命名凭证 id（用户名/密码）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_auth_ref: Option<String>,
    /// 分组名称（用于侧栏显示与过滤；空串表示未分组）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub group: String,
    /// 标签列表（逗号分隔编辑，持久化为数组）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// 是否收藏（收藏主机置顶显示）。
    #[serde(default, skip_serializing_if = "is_false")]
    pub favorite: bool,
    /// 最近一次成功建立连接的 Unix 时间戳（秒）；0 表示从未连接。
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub last_connected_at: u64,
}

impl PartialEq for HostConfig {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.name == other.name
            && self.host == other.host
            && self.port == other.port
            && self.username == other.username
            && self.auth == other.auth
            && self.private_key_path == other.private_key_path
            && self.key_passphrase_ref == other.key_passphrase_ref
            && self.credential_ref == other.credential_ref
            && self.note == other.note
            && self.proxy_jump == other.proxy_jump
            && self.proxy_url == other.proxy_url
            && self.proxy_auth_ref == other.proxy_auth_ref
            && self.group == other.group
            && self.tags == other.tags
            && self.favorite == other.favorite
    }
}

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

fn default_keepalive_interval_secs() -> u64 {
    30
}
fn is_default_keepalive_interval_secs(v: &u64) -> bool {
    *v == default_keepalive_interval_secs()
}
fn default_keepalive_max_misses() -> usize {
    3
}
fn is_default_keepalive_max_misses(v: &usize) -> bool {
    *v == default_keepalive_max_misses()
}
fn default_connect_timeout_secs() -> u64 {
    15
}
fn is_default_connect_timeout_secs(v: &u64) -> bool {
    *v == default_connect_timeout_secs()
}
fn default_auto_reconnect_max_attempts() -> u32 {
    1
}
fn is_default_auto_reconnect_max_attempts(v: &u32) -> bool {
    *v == default_auto_reconnect_max_attempts()
}
/// 滚轮每步滚动行数默认值。
pub fn default_wheel_scroll_lines() -> usize {
    3
}
fn is_default_wheel_scroll_lines(v: &usize) -> bool {
    *v == default_wheel_scroll_lines()
}
/// 滚轮手势静默合并窗口默认值（毫秒）。
pub fn default_wheel_gesture_quiet_ms() -> u64 {
    145
}
fn is_default_wheel_gesture_quiet_ms(v: &u64) -> bool {
    *v == default_wheel_gesture_quiet_ms()
}
/// 主机列表默认排序方式。
pub fn default_host_sort() -> String {
    "manual".to_string()
}
fn is_default_host_sort(v: &str) -> bool {
    v == "manual"
}
/// 校验 `host_sort` 取值（manual / name / recent）。
pub fn validate_host_sort(value: &str) -> Result<(), String> {
    match value.trim() {
        "manual" | "name" | "recent" => Ok(()),
        other => Err(format!("host_sort 必须是 manual、name 或 recent 之一（当前：{other}）")),
    }
}

fn is_false(v: &bool) -> bool {
    !*v
}

fn is_true(v: &bool) -> bool {
    *v
}

fn default_true() -> bool {
    true
}

impl HostConfig {
    pub fn new(id: impl Into<String>, name: impl Into<String>, host: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            host: host.into(),
            port: 22,
            username: String::new(),
            auth: AuthKind::Password,
            private_key_path: None,
            key_passphrase_ref: None,
            credential_ref: None,
            note: None,
            proxy_jump: None,
            proxy_url: String::new(),
            proxy_auth_ref: None,
            group: String::new(),
            tags: Vec::new(),
            favorite: false,
            last_connected_at: 0,
        }
    }

    /// 侧栏展示的 `user@host:port`。
    pub fn target(&self) -> String {
        format!("{}@{}:{}", self.username, self.host, self.port)
    }

    /// 已知主机密钥使用的键名。
    pub fn known_hosts_key(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }

    /// 展示名称（空名称时回退为 `user@host:port` 或 `host`）。
    pub fn display_name(&self) -> String {
        if self.name.trim().is_empty() {
            if self.host.trim().is_empty() {
                self.id.clone()
            } else {
                self.target()
            }
        } else {
            self.name.clone()
        }
    }
}

/// 校验候选主机配置里的 `proxy_jump` 引用（中文错误）。
///
/// 规则：
/// * 不能引用自身（自引用 / 循环）；
/// * 引用的主机必须存在；
/// * 被引用的跳板机自身不得再配置 `proxy_jump`（阶段 1 仅支持单跳，拒绝多跳 / 循环）；
/// * 不允许 `A → B → A` 形式的循环。
pub fn validate_proxy_jump(hosts: &[HostConfig], host: &HostConfig) -> Result<(), String> {
    let Some(jump_id) = host.proxy_jump.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    if !host.id.trim().is_empty() && jump_id == host.id {
        return Err("跳板机不能引用自身（循环）".to_string());
    }
    let Some(jump) = hosts.iter().find(|h| h.id == jump_id) else {
        return Err(format!("找不到跳板机主机：{jump_id}"));
    };
    if let Some(next) = jump.proxy_jump.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if !host.id.trim().is_empty() && next == host.id {
            return Err("跳板机引用形成循环（不支持循环跳板）".to_string());
        }
        return Err(format!("跳板机 “{}” 自身不能再配置跳板机（不支持多跳）", jump.display_name()));
    }
    Ok(())
}

/// 解析并校验某台主机的跳板机配置，返回跳板机主机的克隆。
pub fn resolve_proxy_jump(hosts: &[HostConfig], host: &HostConfig) -> Result<Option<HostConfig>, String> {
    validate_proxy_jump(hosts, host)?;
    let Some(jump_id) = host.proxy_jump.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    hosts
        .iter()
        .find(|h| h.id == jump_id)
        .cloned()
        .map(Some)
        .ok_or_else(|| format!("找不到跳板机主机：{jump_id}"))
}

/// 通用设置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GeneralConfig {
    /// 右侧主机列表侧栏是否展开。
    pub sidebar_visible: bool,
    /// 侧栏宽度（列）。
    pub sidebar_width: u16,
    /// 下载目录。
    pub download_dir: String,
    /// 远端密码提示的匹配正则。
    pub password_prompt_pattern: String,
    /// SFTP 浏览器是否默认显示隐藏文件。
    pub show_hidden_files: bool,
    /// 终端滚动历史行数。
    pub scrolling_history: usize,
    /// 本地回滚键组（这些键**不会**发送给远端）。
    pub scrollback_keys: Vec<String>,
    /// 行滚动键组（MacBook 没有 PgUp/PgDn 时可用）。
    pub scroll_line_keys: Vec<String>,
    /// 是否把本地回滚键**同时**发送给远端。
    ///
    /// 默认 `false`：PgUp/PgDn/Home（以及 Alt+Up/Alt+Down）只做本地回滚查看。
    /// 设为 `true` 时既做本地回滚、也把按键发给远端（例如让 `less` / `vim` 也能用 PgUp）。
    pub send_scrollback_to_remote: bool,
    /// 保活间隔（秒），0 表示关闭（具体保活行为在 R2 启用）。
    #[serde(
        default = "default_keepalive_interval_secs",
        skip_serializing_if = "is_default_keepalive_interval_secs"
    )]
    pub keepalive_interval_secs: u64,
    /// 保活最大未响应次数（≥1）。
    #[serde(
        default = "default_keepalive_max_misses",
        skip_serializing_if = "is_default_keepalive_max_misses"
    )]
    pub keepalive_max_misses: usize,
    /// 连接超时（秒，仅 TCP 建连 / 握手阶段使用；≥1）。
    #[serde(
        default = "default_connect_timeout_secs",
        skip_serializing_if = "is_default_connect_timeout_secs"
    )]
    pub connect_timeout_secs: u64,
    /// 全局默认代理 URL（主机未配置 `proxy_url` 时使用）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ssh_proxy: String,
    /// 全局默认代理认证凭证 id（主机 `proxy_auth_ref` 优先）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_proxy_auth_ref: Option<String>,
    /// 非用户主动断开时是否自动重连。
    #[serde(default, skip_serializing_if = "is_false")]
    pub auto_reconnect: bool,
    /// 自动重连最多尝试次数（0 = 不自动重连，1 = 最多自动重连 1 次）。
    #[serde(
        default = "default_auto_reconnect_max_attempts",
        skip_serializing_if = "is_default_auto_reconnect_max_attempts"
    )]
    pub auto_reconnect_max_attempts: u32,
    /// 是否显示顶部会话栏（默认 true；高度不足时仍会自动隐藏）。
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub session_bar: bool,
    /// 滚轮每步滚动行数（1..=50，默认 3）。
    #[serde(default = "default_wheel_scroll_lines", skip_serializing_if = "is_default_wheel_scroll_lines")]
    pub wheel_scroll_lines: usize,
    /// 滚轮手势静默合并窗口（毫秒，0..=1000，默认 145）。
    #[serde(
        default = "default_wheel_gesture_quiet_ms",
        skip_serializing_if = "is_default_wheel_gesture_quiet_ms"
    )]
    pub wheel_gesture_quiet_ms: u64,
    /// 是否在状态栏显示响铃提示（默认 true；不发出声音）。
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub bell_enabled: bool,
    /// 主机列表排序方式：`manual`（默认，保持配置顺序）/ `name` / `recent`。
    #[serde(default = "default_host_sort", skip_serializing_if = "is_default_host_sort")]
    pub host_sort: String,
    /// 空闲自动锁定凭据库的超时秒数（0 = 关闭；>0 启用；范围 0..=86400）。
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub vault_auto_lock_secs: u64,
}

impl GeneralConfig {
    /// 校验通用配置取值范围（中文错误）。
    pub fn validate(&self) -> Result<(), String> {
        if self.keepalive_max_misses < 1 {
            return Err("keepalive_max_misses 必须 ≥ 1".to_string());
        }
        if self.connect_timeout_secs < 1 {
            return Err("connect_timeout_secs 必须 ≥ 1".to_string());
        }
        if self.wheel_scroll_lines < 1 || self.wheel_scroll_lines > 50 {
            return Err("wheel_scroll_lines 必须在 1..=50 之间".to_string());
        }
        if self.wheel_gesture_quiet_ms > 1000 {
            return Err("wheel_gesture_quiet_ms 必须在 0..=1000 之间".to_string());
        }
        validate_host_sort(&self.host_sort)?;
        if self.vault_auto_lock_secs > 86400 {
            return Err("vault_auto_lock_secs 必须在 0..=86400 之间".to_string());
        }
        Ok(())
    }
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            sidebar_visible: true,
            sidebar_width: 34,
            download_dir: DEFAULT_DOWNLOAD_DIR.to_string(),
            password_prompt_pattern: DEFAULT_PROMPT_PATTERN.to_string(),
            show_hidden_files: false,
            scrolling_history: 10000,
            scrollback_keys: DEFAULT_SCROLLBACK_KEYS.iter().map(|s| s.to_string()).collect(),
            scroll_line_keys: DEFAULT_SCROLL_LINE_KEYS.iter().map(|s| s.to_string()).collect(),
            send_scrollback_to_remote: false,
            keepalive_interval_secs: default_keepalive_interval_secs(),
            keepalive_max_misses: default_keepalive_max_misses(),
            connect_timeout_secs: default_connect_timeout_secs(),
            ssh_proxy: String::new(),
            ssh_proxy_auth_ref: None,
            auto_reconnect: false,
            auto_reconnect_max_attempts: default_auto_reconnect_max_attempts(),
            session_bar: true,
            wheel_scroll_lines: default_wheel_scroll_lines(),
            wheel_gesture_quiet_ms: default_wheel_gesture_quiet_ms(),
            bell_enabled: true,
            host_sort: default_host_sort(),
            vault_auto_lock_secs: 0,
        }
    }
}

/// 整个应用配置。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default)]
    pub general: GeneralConfig,
    #[serde(default)]
    pub hosts: Vec<HostConfig>,
    /// `host:port` → 主机密钥指纹（SHA256）。
    #[serde(default)]
    pub known_hosts: BTreeMap<String, String>,
    /// 自定义命令模式按键覆盖：稳定英文 intent 名 → 键名（如 `"quit" = "z"`）。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub keybindings: BTreeMap<String, String>,
    /// 快捷命令片段（`[[snippets]]`）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub snippets: Vec<crate::snippet::Snippet>,
}

impl AppConfig {
    /// 从 TOML 文件读取；文件不存在时返回默认配置。
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let text =
            std::fs::read_to_string(path).with_context(|| format!("读取配置失败: {}", path.display()))?;
        let cfg: AppConfig =
            toml::from_str(&text).with_context(|| format!("解析配置失败: {}", path.display()))?;
        Ok(cfg)
    }

    /// 原子写入 TOML 文件（权限 0600）。
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("创建配置目录失败: {}", parent.display()))?;
        }
        let text = toml::to_string_pretty(self).context("序列化配置失败")?;
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, text).with_context(|| format!("写入临时配置失败: {}", tmp.display()))?;
        set_secure_permissions(&tmp)?;
        std::fs::rename(&tmp, path).with_context(|| format!("保存配置失败: {}", path.display()))?;
        Ok(())
    }

    /// 按 id 查找主机。
    pub fn host(&self, id: &str) -> Option<&HostConfig> {
        self.hosts.iter().find(|h| h.id == id)
    }

    /// 按 id 查找主机（可变）。
    pub fn host_mut(&mut self, id: &str) -> Option<&mut HostConfig> {
        self.hosts.iter_mut().find(|h| h.id == id)
    }
}

/// 把文件权限设为 0600（POSIX）。
pub fn set_secure_permissions(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(path)?.permissions();
        perms.set_mode(0o600);
        std::fs::set_permissions(path, perms)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_roundtrips_through_toml() {
        let cfg = AppConfig::default();
        let text = toml::to_string_pretty(&cfg).unwrap();
        let back: AppConfig = toml::from_str(&text).unwrap();
        assert_eq!(cfg, back);
    }

    #[test]
    fn host_target_contains_user_host_port() {
        let mut h = HostConfig::new("id1", "web", "10.0.0.1");
        h.username = "root".into();
        h.port = 2222;
        assert_eq!(h.target(), "root@10.0.0.1:2222");
        assert_eq!(h.known_hosts_key(), "10.0.0.1:2222");
    }

    #[test]
    fn load_missing_file_returns_default() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = AppConfig::load(&dir.path().join("nope.toml")).unwrap();
        assert_eq!(cfg, AppConfig::default());
    }

    #[test]
    fn save_and_load_preserves_hosts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let mut cfg = AppConfig::default();
        let mut h = HostConfig::new("a", "alpha", "1.1.1.1");
        h.username = "u".into();
        cfg.hosts.push(h);
        cfg.known_hosts.insert("1.1.1.1:22".into(), "SHA256:xxx".into());
        cfg.save(&path).unwrap();
        let back = AppConfig::load(&path).unwrap();
        assert_eq!(back.hosts.len(), 1);
        assert_eq!(back.hosts[0].username, "u");
        assert_eq!(back.known_hosts.get("1.1.1.1:22").unwrap(), "SHA256:xxx");
    }

    #[cfg(unix)]
    #[test]
    fn saved_config_is_0600() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        AppConfig::default().save(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn legacy_leader_field_is_ignored_and_not_saved() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "[general]\nleader = \"ctrl+o\"\nsidebar_width = 40\n\n[[hosts]]\nid = \"h1\"\nname = \"alpha\"\nhost = \"1.1.1.1\"\nport = 22\nusername = \"root\"\n",
        )
        .unwrap();
        let cfg = AppConfig::load(&path).expect("旧配置里的 leader 字段不应导致加载失败");
        assert_eq!(cfg.general.sidebar_width, 40);
        assert_eq!(cfg.hosts.len(), 1);
        // 保存后不再写出 leader 字段。
        let out = dir.path().join("saved.toml");
        cfg.save(&out).unwrap();
        let text = std::fs::read_to_string(&out).unwrap();
        assert!(!text.contains("leader"), "保存的配置不应再包含 leader：\n{text}");
    }

    #[test]
    fn connection_timeout_and_keepalive_defaults_roundtrip() {
        let g = GeneralConfig::default();
        assert_eq!(g.keepalive_interval_secs, 30);
        assert_eq!(g.keepalive_max_misses, 3);
        assert_eq!(g.connect_timeout_secs, 15);
        let text = toml::to_string_pretty(&g).unwrap();
        // 默认值不写出，但旧配置/缺省配置加载后仍是默认值。
        assert!(!text.contains("connect_timeout_secs"));
        let back: GeneralConfig = toml::from_str(&text).unwrap();
        assert_eq!(back, g);
        let custom: GeneralConfig = toml::from_str(
            "connect_timeout_secs = 5\nkeepalive_interval_secs = 0\nkeepalive_max_misses = 2\n",
        )
        .unwrap();
        assert_eq!(custom.connect_timeout_secs, 5);
        assert_eq!(custom.keepalive_interval_secs, 0);
        assert_eq!(custom.keepalive_max_misses, 2);
    }

    #[test]
    fn last_connected_at_is_ignored_for_equality_and_serialized_when_set() {
        let mut a = HostConfig::new("id", "n", "h");
        let b = a.clone();
        a.last_connected_at = 12345;
        assert_eq!(a, b, "last_connected_at 不应参与相等比较");
        let text = toml::to_string_pretty(&a).unwrap();
        assert!(text.contains("last_connected_at = 12345"));
        let zero = HostConfig::new("id", "n", "h");
        assert!(!toml::to_string_pretty(&zero).unwrap().contains("last_connected_at"));
    }

    #[test]
    fn proxy_jump_validation_rejects_self_missing_cycle_and_multi_hop() {
        let mut target = HostConfig::new("t", "target", "10.0.0.1");
        let jump = HostConfig::new("j", "jump", "10.0.0.2");
        let hosts = vec![target.clone(), jump.clone()];
        assert!(validate_proxy_jump(&hosts, &target).is_ok());
        assert_eq!(resolve_proxy_jump(&hosts, &target).unwrap(), None);

        target.proxy_jump = Some("t".into());
        let err = validate_proxy_jump(&hosts, &target).unwrap_err();
        assert!(err.contains("自身") && err.contains("循环"), "{err}");

        target.proxy_jump = Some("missing".into());
        let err = validate_proxy_jump(&hosts, &target).unwrap_err();
        assert!(err.contains("找不到跳板机"), "{err}");

        // 多跳：跳板机自身也配置了 proxy_jump。
        let mut multi_jump = jump.clone();
        multi_jump.proxy_jump = Some("another".into());
        let hosts2 = vec![target.clone(), multi_jump];
        target.proxy_jump = Some("j".into());
        let err = validate_proxy_jump(&hosts2, &target).unwrap_err();
        assert!(err.contains("多跳"), "{err}");

        // 循环 A -> B -> A。
        let mut a = HostConfig::new("a", "a", "10.0.0.1");
        let mut b = HostConfig::new("b", "b", "10.0.0.2");
        a.proxy_jump = Some("b".into());
        b.proxy_jump = Some("a".into());
        let err = validate_proxy_jump(&[a.clone(), b.clone()], &a).unwrap_err();
        assert!(err.contains("循环"), "{err}");

        // 正常单跳可解析。
        let mut ok_target = HostConfig::new("t", "target", "10.0.0.1");
        ok_target.proxy_jump = Some("j".into());
        let resolved = resolve_proxy_jump(&hosts, &ok_target).unwrap().unwrap();
        assert_eq!(resolved.id, "j");
    }

    #[test]
    fn proxy_jump_roundtrips_and_is_part_of_equality() {
        let mut h = HostConfig::new("h", "n", "host");
        h.proxy_jump = Some("jump-id".into());
        let text = toml::to_string_pretty(&h).unwrap();
        assert!(text.contains("proxy_jump = \"jump-id\""), "{text}");
        let back: HostConfig = toml::from_str(&text).unwrap();
        assert_eq!(back, h);
        let other = HostConfig::new("h", "n", "host");
        assert_ne!(back, other);
    }

    #[test]
    fn proxy_config_fields_roundtrip_and_equality() {
        let mut h = HostConfig::new("h", "n", "host");
        h.proxy_url = "http://127.0.0.1:8080".into();
        h.proxy_auth_ref = Some("cred-proxy".into());
        let text = toml::to_string_pretty(&h).unwrap();
        assert!(text.contains("proxy_url = \"http://127.0.0.1:8080\""), "{text}");
        assert!(text.contains("proxy_auth_ref = \"cred-proxy\""), "{text}");
        let back: HostConfig = toml::from_str(&text).unwrap();
        assert_eq!(back, h);
        let other = HostConfig::new("h", "n", "host");
        assert_ne!(back, other);
        // 旧配置没有新字段时默认为空。
        let old: HostConfig = toml::from_str("id=\"h\"\nport=22\nusername=\"u\"\n").unwrap();
        assert!(old.proxy_url.is_empty());
        assert!(old.proxy_auth_ref.is_none());

        let g = GeneralConfig::default();
        assert!(g.ssh_proxy.is_empty());
        assert!(g.ssh_proxy_auth_ref.is_none());
        let custom: GeneralConfig =
            toml::from_str("ssh_proxy = \"socks5://proxy.local:1080\"\nssh_proxy_auth_ref = \"cred-g\"\n")
                .unwrap();
        assert_eq!(custom.ssh_proxy, "socks5://proxy.local:1080");
        assert_eq!(custom.ssh_proxy_auth_ref.as_deref(), Some("cred-g"));
        // 默认值不写出。
        let default_text = toml::to_string_pretty(&GeneralConfig::default()).unwrap();
        assert!(!default_text.contains("ssh_proxy"));
    }

    #[test]
    fn auto_reconnect_config_defaults_roundtrip_and_validation() {
        let g = GeneralConfig::default();
        assert!(!g.auto_reconnect);
        assert_eq!(g.auto_reconnect_max_attempts, 1);
        let text = toml::to_string_pretty(&g).unwrap();
        assert!(!text.contains("auto_reconnect"), "默认值不写出：{text}");
        let custom: GeneralConfig =
            toml::from_str("auto_reconnect = true\nauto_reconnect_max_attempts = 3\n").unwrap();
        assert!(custom.auto_reconnect);
        assert_eq!(custom.auto_reconnect_max_attempts, 3);
        let back: GeneralConfig = toml::from_str(&toml::to_string_pretty(&custom).unwrap()).unwrap();
        assert_eq!(back, custom);
        assert!(GeneralConfig::default().validate().is_ok());
        let bad = GeneralConfig { keepalive_max_misses: 0, ..Default::default() };
        assert!(bad.validate().unwrap_err().contains("keepalive_max_misses"));
        let bad2 = GeneralConfig { connect_timeout_secs: 0, ..Default::default() };
        assert!(bad2.validate().unwrap_err().contains("connect_timeout_secs"));
    }

    #[test]
    fn default_pattern_matches_common_prompts() {
        let re = regex::Regex::new(DEFAULT_PROMPT_PATTERN).unwrap();
        assert!(re.is_match("user@host's password:"));
        assert!(re.is_match("Password:"));
        assert!(re.is_match("请输入密码："));
        assert!(!re.is_match("hello world"));
    }

    #[test]
    fn session_bar_default_true_and_roundtrip() {
        let g = GeneralConfig::default();
        assert!(g.session_bar, "session_bar 默认应为 true");
        let text = toml::to_string(&g).unwrap();
        assert!(!text.contains("session_bar"), "默认 true 不写出：{text}");
        let custom: GeneralConfig = toml::from_str("session_bar = false\n").unwrap();
        assert!(!custom.session_bar);
        let out = toml::to_string(&custom).unwrap();
        assert!(out.contains("session_bar = false"), "{out}");
        let parsed: GeneralConfig = toml::from_str(&out).unwrap();
        assert!(!parsed.session_bar);
    }

    #[test]
    fn wheel_and_bell_config_defaults_roundtrip_and_validation() {
        let g = GeneralConfig::default();
        assert_eq!(g.wheel_scroll_lines, 3);
        assert_eq!(g.wheel_gesture_quiet_ms, 145);
        assert!(g.bell_enabled);
        let text = toml::to_string_pretty(&g).unwrap();
        assert!(!text.contains("wheel_scroll_lines"), "默认值不写出：{text}");
        assert!(!text.contains("wheel_gesture_quiet_ms"), "默认值不写出：{text}");
        assert!(!text.contains("bell_enabled"), "默认 true 不写出：{text}");
        let back: GeneralConfig = toml::from_str(&text).unwrap();
        assert_eq!(back, g);
        assert!(g.validate().is_ok());

        // 自定义值往返。
        let custom: GeneralConfig =
            toml::from_str("wheel_scroll_lines = 5\nwheel_gesture_quiet_ms = 0\nbell_enabled = false\n")
                .unwrap();
        assert_eq!(custom.wheel_scroll_lines, 5);
        assert_eq!(custom.wheel_gesture_quiet_ms, 0);
        assert!(!custom.bell_enabled);
        assert!(custom.validate().is_ok());
        let out = toml::to_string(&custom).unwrap();
        assert!(out.contains("wheel_scroll_lines = 5"), "{out}");
        assert!(out.contains("wheel_gesture_quiet_ms = 0"), "{out}");
        assert!(out.contains("bell_enabled = false"), "{out}");
        let reparsed: GeneralConfig = toml::from_str(&out).unwrap();
        assert_eq!(reparsed, custom);
        // 边界值合法。
        assert!(GeneralConfig { wheel_scroll_lines: 1, ..Default::default() }.validate().is_ok());
        assert!(GeneralConfig { wheel_scroll_lines: 50, ..Default::default() }.validate().is_ok());
        assert!(GeneralConfig { wheel_gesture_quiet_ms: 1000, ..Default::default() }.validate().is_ok());

        // 非法值中文错误。
        let err = GeneralConfig { wheel_scroll_lines: 0, ..Default::default() }.validate().unwrap_err();
        assert!(err.contains("wheel_scroll_lines") && err.contains("1..=50"), "{err}");
        let err = GeneralConfig { wheel_scroll_lines: 51, ..Default::default() }.validate().unwrap_err();
        assert!(err.contains("wheel_scroll_lines"), "{err}");
        let err =
            GeneralConfig { wheel_gesture_quiet_ms: 1001, ..Default::default() }.validate().unwrap_err();
        assert!(err.contains("wheel_gesture_quiet_ms") && err.contains("0..=1000"), "{err}");
    }
    #[test]
    fn r13_host_group_tags_favorite_roundtrip_and_defaults() {
        let mut h = HostConfig::new("h", "name", "host");
        h.group = "prod".into();
        h.tags = vec!["web".into(), "linux".into()];
        h.favorite = true;
        let text = toml::to_string_pretty(&h).unwrap();
        assert!(text.contains("group = \"prod\""), "{text}");
        assert!(text.contains("\"web\"") && text.contains("\"linux\""), "{text}");
        assert!(text.contains("favorite = true"), "{text}");
        let back: HostConfig = toml::from_str(&text).unwrap();
        assert_eq!(back, h);
        let mut other = h.clone();
        other.group = "staging".into();
        assert_ne!(other, h);
        let mut other2 = h.clone();
        other2.tags = vec!["web".into()];
        assert_ne!(other2, h);
        let mut other3 = h.clone();
        other3.favorite = false;
        assert_ne!(other3, h);
        // 旧配置缺失新字段时默认空/空/false，且默认值不写出。
        let old: HostConfig = toml::from_str("id=\"h\"\nport=22\nusername=\"u\"\n").unwrap();
        assert!(old.group.is_empty() && old.tags.is_empty() && !old.favorite);
        let default_text = toml::to_string_pretty(&HostConfig::new("h", "n", "x")).unwrap();
        assert!(!default_text.contains("group"));
        assert!(!default_text.contains("tags"));
        assert!(!default_text.contains("favorite"));
    }

    #[test]
    fn r13_host_sort_defaults_roundtrip_and_validation() {
        let g = GeneralConfig::default();
        assert_eq!(g.host_sort, "manual");
        let text = toml::to_string_pretty(&g).unwrap();
        assert!(!text.contains("host_sort"), "默认 manual 不写出：{text}");
        let custom: GeneralConfig = toml::from_str("host_sort = \"recent\"\n").unwrap();
        assert_eq!(custom.host_sort, "recent");
        let out = toml::to_string_pretty(&custom).unwrap();
        assert!(out.contains("host_sort = \"recent\""), "{out}");
        assert_eq!(toml::from_str::<GeneralConfig>(&out).unwrap().host_sort, "recent");
        assert!(GeneralConfig { host_sort: "manual".into(), ..Default::default() }.validate().is_ok());
        assert!(GeneralConfig { host_sort: "name".into(), ..Default::default() }.validate().is_ok());
        assert!(GeneralConfig { host_sort: "recent".into(), ..Default::default() }.validate().is_ok());
        let err = GeneralConfig { host_sort: "bogus".into(), ..Default::default() }.validate().unwrap_err();
        assert!(err.contains("host_sort") && err.contains("manual"), "{err}");
    }
    #[test]
    fn r8_app_config_keybindings_and_snippets_roundtrip() {
        let mut cfg = AppConfig::default();
        assert!(cfg.keybindings.is_empty() && cfg.snippets.is_empty());
        let default_text = toml::to_string_pretty(&cfg).unwrap();
        assert!(!default_text.contains("keybindings"), "{default_text}");
        assert!(!default_text.contains("snippets"), "{default_text}");

        cfg.keybindings.insert("quit".into(), "z".into());
        cfg.keybindings.insert("scroll_line_down".into(), "n".into());
        cfg.snippets.push(crate::snippet::Snippet::new("uptime", "uptime"));
        cfg.snippets.push(crate::snippet::Snippet {
            name: "deploy".into(),
            payload: "git pull".into(),
            send_newline: false,
        });
        let text = toml::to_string_pretty(&cfg).unwrap();
        assert!(text.contains("[keybindings]"), "{text}");
        assert!(text.contains("quit = \"z\""), "{text}");
        assert!(text.contains("[[snippets]]"), "{text}");
        assert!(text.contains("name = \"deploy\""), "{text}");
        assert!(text.contains("send_newline = false"), "{text}");
        let back: AppConfig = toml::from_str(&text).unwrap();
        assert_eq!(back, cfg);
        // 旧配置无新字段兼容。
        let old: AppConfig = toml::from_str("[[hosts]]\nid=\"h\"\nport=22\nusername=\"u\"\n").unwrap();
        assert!(old.keybindings.is_empty() && old.snippets.is_empty());
    }
    #[test]
    fn r7_vault_auto_lock_config_defaults_roundtrip_and_validation() {
        let g = GeneralConfig::default();
        assert_eq!(g.vault_auto_lock_secs, 0);
        let text = toml::to_string_pretty(&g).unwrap();
        assert!(!text.contains("vault_auto_lock_secs"), "默认 0 不写出：{text}");
        let custom: GeneralConfig = toml::from_str("vault_auto_lock_secs = 300\n").unwrap();
        assert_eq!(custom.vault_auto_lock_secs, 300);
        let out = toml::to_string_pretty(&custom).unwrap();
        assert!(out.contains("vault_auto_lock_secs = 300"), "{out}");
        assert_eq!(toml::from_str::<GeneralConfig>(&out).unwrap().vault_auto_lock_secs, 300);
        assert!(GeneralConfig { vault_auto_lock_secs: 0, ..Default::default() }.validate().is_ok());
        assert!(GeneralConfig { vault_auto_lock_secs: 86400, ..Default::default() }.validate().is_ok());
        let err = GeneralConfig { vault_auto_lock_secs: 86401, ..Default::default() }.validate().unwrap_err();
        assert!(err.contains("vault_auto_lock_secs") && err.contains("86400"), "{err}");
    }
}
