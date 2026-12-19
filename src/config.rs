//! 主机、分组与通用配置。
//!
//! 配置与凭据分开存放：
//! * `config.toml` —— 主机列表、分组、通用设置、已知主机密钥指纹（**不含任何密码**）
//! * `vault.bin`  —— 加密后的凭据（见 [`crate::vault`]）

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Deserializer, Serialize};

/// 默认的“远端提示密码”匹配正则。
pub const DEFAULT_PROMPT_PATTERN: &str = r"(?i)(password|passphrase|密码|口令).*[:：]\s*$";

/// 默认下载目录（相对 `~`）。
pub const DEFAULT_DOWNLOAD_DIR: &str = "~/Downloads";

/// 默认的本地回滚键组（不发送给远端）。
pub const DEFAULT_SCROLLBACK_KEYS: [&str; 3] = ["pgup", "pgdn", "home"];

/// 默认的行滚动键组（MacBook 没有 PgUp/PgDn 时可用）。
pub const DEFAULT_SCROLL_LINE_KEYS: [&str; 2] = ["alt+up", "alt+down"];

/// 内置主机/组颜色调色板（稳定顺序）。
pub const COLOR_PALETTE: [&str; 10] =
    ["red", "orange", "yellow", "green", "cyan", "blue", "purple", "magenta", "pink", "gray"];

/// 主题清单。
pub const THEMES: [&str; 6] =
    ["default", "midnight", "solarized-dark", "gruvbox-dark", "high-contrast", "light"];

/// 颜色模式（只控制远端 PTY 输出）。
pub const COLOR_MODES: [&str; 4] = ["auto", "truecolor", "256", "off"];

/// 窗口修饰键配置值。
pub const WINDOW_MOD_KEYS: [&str; 5] = ["auto", "super", "alt", "ctrl+alt", "ctrl+shift"];

/// 远端 PTY 色彩能力（仅影响远端输出，不影响 TUI 主题/色块）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorMode {
    Auto,
    TrueColor,
    Xterm256,
    Off,
}

impl ColorMode {
    pub fn parse(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "truecolor" => ColorMode::TrueColor,
            "256" => ColorMode::Xterm256,
            "off" => ColorMode::Off,
            _ => ColorMode::Auto,
        }
    }

    /// 传给远端 PTY 的 COLORTERM 值（`None` 表示不设置）。
    pub fn colorterm(self) -> Option<&'static str> {
        match self {
            ColorMode::Auto | ColorMode::TrueColor => Some("truecolor"),
            ColorMode::Xterm256 | ColorMode::Off => None,
        }
    }
}

/// 计算新会话 PTY 参数：(TERM, COLORTERM)。
pub fn pty_color_env(term: &str, color_mode: &str) -> (String, Option<&'static str>) {
    let term = if term.trim().is_empty() { "xterm-256color".to_string() } else { term.trim().to_string() };
    (term, ColorMode::parse(color_mode).colorterm())
}

fn default_port() -> u16 {
    22
}

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}
fn is_zero_usize(v: &usize) -> bool {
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
/// 校验主题名。
pub fn validate_theme(value: &str) -> Result<String, String> {
    let v = value.trim().to_ascii_lowercase();
    if THEMES.contains(&v.as_str()) {
        Ok(v)
    } else {
        Err(format!("theme 必须是 {} 之一（当前：{value}）", THEMES.join(" / ")))
    }
}
/// 校验远端颜色模式。
pub fn validate_color_mode(value: &str) -> Result<String, String> {
    let v = value.trim().to_ascii_lowercase();
    if COLOR_MODES.contains(&v.as_str()) {
        Ok(v)
    } else {
        Err(format!("color_mode 必须是 {} 之一（当前：{value}）", COLOR_MODES.join(" / ")))
    }
}
/// 校验窗口修饰键配置。
pub fn validate_window_mod_key(value: &str) -> Result<String, String> {
    let v = value.trim().to_ascii_lowercase().replace(' ', "");
    if WINDOW_MOD_KEYS.contains(&v.as_str()) {
        Ok(v)
    } else {
        Err(format!("window_mod_key 必须是 {} 之一（当前：{value}）", WINDOW_MOD_KEYS.join(" / ")))
    }
}
/// 校验侧栏分组模式。
pub fn validate_sidebar_group_mode(value: &str) -> Result<String, String> {
    let v = value.trim().to_ascii_lowercase();
    match v.as_str() {
        "grouped" | "flat" => Ok(v),
        _ => Err(format!("sidebar_group_mode 必须是 grouped 或 flat（当前：{value}）")),
    }
}
/// 校验 restore_workspace。
pub fn validate_restore_workspace(value: &str) -> Result<String, String> {
    let v = value.trim().to_ascii_lowercase();
    match v.as_str() {
        "layout" | "off" => Ok(v),
        _ => Err(format!("restore_workspace 必须是 layout 或 off（当前：{value}）")),
    }
}

/// 规范化颜色值：调色板名转小写，`#RRGGBB` 转大写；`allow_none` 时接受 `"none"`。
pub fn normalize_color(value: &str, allow_none: bool) -> Result<String, String> {
    let raw = value.trim();
    if raw.is_empty() {
        return Err("颜色不能为空".to_string());
    }
    if allow_none && raw.eq_ignore_ascii_case("none") {
        return Ok("none".to_string());
    }
    let lower = raw.to_ascii_lowercase();
    if COLOR_PALETTE.contains(&lower.as_str()) {
        return Ok(lower);
    }
    let hex = raw.strip_prefix('#').unwrap_or(raw);
    if hex.len() == 6 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return Ok(format!("#{}", hex.to_ascii_uppercase()));
    }
    Err(format!("颜色值 “{raw}” 无效（可用调色板 {} 或 #RRGGBB）", COLOR_PALETTE.join("/")))
}

/// 判断颜色值是否合法。
pub fn validate_color(value: &str, allow_none: bool) -> Result<(), String> {
    normalize_color(value, allow_none).map(|_| ())
}

/// 合并后的组成员 / 颜色配置。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupConfig {
    /// 组颜色；`None` 表示无颜色（保存时省略字段）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
}

impl GroupConfig {
    pub fn with_color(color: Option<String>) -> Self {
        Self { color }
    }
}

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

/// 单个 SSH 主机条目。
///
/// `last_connected_at` 是运行期记录（Unix 秒），不参与相等比较，也不影响主机草稿校验。
#[derive(Debug, Clone, Eq, Serialize)]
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
    /// 私钥口令在凭据库中的条目 id（兼容读取的旧单值兜底）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_passphrase_ref: Option<String>,
    /// 权威登录凭证配对列表：有序、去重、过滤空串；总是序列化（含清空后的 `[]`）。
    #[serde(default)]
    pub credential_refs: Vec<String>,
    /// 旧单值字段：只用于一次性迁移读取，永不写回。
    #[serde(skip_serializing)]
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
    /// 主机会话颜色三态：`None` 跟随组、`Some("none")` 显式无色、具体颜色值自定义。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// 标签列表（逗号分隔编辑，持久化为数组）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// 是否收藏（收藏主机置顶显示）。
    #[serde(default, skip_serializing_if = "is_false")]
    pub favorite: bool,
    /// 最近一次成功建立连接的 Unix 时间戳（秒）；0 表示从未连接。
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub last_connected_at: u64,
    /// 运行期 PTY TERM 覆盖（不持久化到 host；来自 general.term）。
    #[serde(skip)]
    pub pty_term: Option<String>,
    /// 运行期远端 color_mode 覆盖（不持久化到 host；来自 general.color_mode）。
    #[serde(skip)]
    pub pty_color_mode: Option<String>,
}

#[derive(Deserialize)]
struct HostConfigDe {
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    host: String,
    #[serde(default = "default_port")]
    port: u16,
    #[serde(default)]
    username: String,
    #[serde(default)]
    auth: AuthKind,
    #[serde(default)]
    private_key_path: Option<String>,
    #[serde(default)]
    key_passphrase_ref: Option<String>,
    #[serde(default)]
    credential_refs: Option<Vec<String>>,
    #[serde(default)]
    credential_ref: Option<String>,
    #[serde(default)]
    note: Option<String>,
    #[serde(default)]
    proxy_jump: Option<String>,
    #[serde(default)]
    proxy_url: String,
    #[serde(default)]
    proxy_auth_ref: Option<String>,
    #[serde(default)]
    group: String,
    #[serde(default)]
    color: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    favorite: bool,
    #[serde(default)]
    last_connected_at: u64,
}

fn sanitize_credential_refs(refs: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out = Vec::new();
    for raw in refs {
        let id = raw.trim();
        if !id.is_empty() && !out.iter().any(|x: &String| x == id) {
            out.push(id.to_string());
        }
    }
    out
}

thread_local! {
    static LOAD_WARNINGS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

fn push_load_warning(msg: impl Into<String>) {
    LOAD_WARNINGS.with(|w| w.borrow_mut().push(msg.into()));
}

fn take_load_warnings() -> Vec<String> {
    LOAD_WARNINGS.with(|w| std::mem::take(&mut *w.borrow_mut()))
}

impl<'de> Deserialize<'de> for HostConfig {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let de = HostConfigDe::deserialize(deserializer)?;
        let legacy = de.credential_ref.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        let credential_refs = match de.credential_refs {
            Some(refs) => {
                let sanitized = sanitize_credential_refs(refs);
                if let Some(old) = legacy.as_ref() {
                    if !sanitized.iter().any(|x| x == old) {
                        push_load_warning(format!(
                            "主机 “{}” 同时配置了 credential_refs 与旧 credential_ref；已以 credential_refs 为准并忽略旧字段",
                            if de.name.trim().is_empty() { &de.id } else { &de.name }
                        ));
                    }
                }
                sanitized
            }
            None => legacy.into_iter().collect(),
        };
        Ok(HostConfig {
            id: de.id,
            name: de.name,
            host: de.host,
            port: de.port,
            username: de.username,
            auth: de.auth,
            private_key_path: de.private_key_path,
            key_passphrase_ref: de.key_passphrase_ref,
            credential_refs,
            credential_ref: None,
            note: de.note,
            proxy_jump: de.proxy_jump,
            proxy_url: de.proxy_url,
            proxy_auth_ref: de.proxy_auth_ref,
            group: de.group,
            color: de.color,
            tags: de.tags,
            favorite: de.favorite,
            last_connected_at: de.last_connected_at,
            pty_term: None,
            pty_color_mode: None,
        })
    }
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
            && self.credential_refs == other.credential_refs
            && self.note == other.note
            && self.proxy_jump == other.proxy_jump
            && self.proxy_url == other.proxy_url
            && self.proxy_auth_ref == other.proxy_auth_ref
            && self.group == other.group
            && self.color == other.color
            && self.tags == other.tags
            && self.favorite == other.favorite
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
fn default_sidebar_group_mode() -> String {
    "grouped".to_string()
}
fn is_default_sidebar_group_mode(v: &str) -> bool {
    v == "grouped"
}
fn default_theme() -> String {
    "default".to_string()
}
fn is_default_theme(v: &str) -> bool {
    v == "default"
}
fn default_term() -> String {
    "xterm-256color".to_string()
}
fn is_default_term(v: &str) -> bool {
    v == "xterm-256color"
}
fn default_color_mode() -> String {
    "auto".to_string()
}
fn is_default_color_mode(v: &str) -> bool {
    v == "auto"
}
fn default_window_mod_key() -> String {
    "auto".to_string()
}
fn is_default_window_mod_key(v: &str) -> bool {
    v == "auto"
}
fn default_restore_workspace() -> String {
    "layout".to_string()
}
fn is_default_restore_workspace(v: &str) -> bool {
    v == "layout"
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
            credential_refs: Vec::new(),
            credential_ref: None,
            note: None,
            proxy_jump: None,
            proxy_url: String::new(),
            proxy_auth_ref: None,
            group: String::new(),
            color: None,
            tags: Vec::new(),
            favorite: false,
            last_connected_at: 0,
            pty_term: None,
            pty_color_mode: None,
        }
    }

    /// 有序、去重、过滤空的配对凭证 id 列表。
    pub fn normalized_credential_refs(&self) -> Vec<String> {
        let mut refs = sanitize_credential_refs(self.credential_refs.clone());
        if refs.is_empty() {
            if let Some(old) = self.credential_ref.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                refs.push(old.to_string());
            }
        }
        refs
    }

    /// 主凭证（首个有效配对 id；未配对时兼容旧单值）。
    pub fn primary_credential_ref(&self) -> Option<String> {
        self.normalized_credential_refs().into_iter().next()
    }

    /// 侧栏展示的 `user@host:port`。
    pub fn target(&self) -> String {
        format!("{}@{}:{}", self.username, self.host, self.port)
    }

    /// 已知主机密钥使用的键名。
    pub fn known_hosts_key(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }

    /// 本主机新会话 PTY 参数（TERM + 可选 COLORTERM）。
    pub fn pty_env(&self) -> (String, Option<&'static str>) {
        let term = self.pty_term.as_deref().unwrap_or("xterm-256color");
        let mode = self.pty_color_mode.as_deref().unwrap_or("auto");
        pty_color_env(term, mode)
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
    pub send_scrollback_to_remote: bool,
    /// 保活间隔（秒），0 表示关闭。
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
    /// 全局默认代理 URL。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ssh_proxy: String,
    /// 全局默认代理认证凭证 id。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_proxy_auth_ref: Option<String>,
    /// 非用户主动断开时是否自动重连。
    #[serde(default, skip_serializing_if = "is_false")]
    pub auto_reconnect: bool,
    /// 自动重连最多尝试次数（0 = 不自动重连）。
    #[serde(
        default = "default_auto_reconnect_max_attempts",
        skip_serializing_if = "is_default_auto_reconnect_max_attempts"
    )]
    pub auto_reconnect_max_attempts: u32,
    /// 是否显示顶部会话/Tab 栏（默认 true）。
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
    /// 是否显示响铃提示（默认 true）。
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub bell_enabled: bool,
    /// 主机列表排序方式：`manual` / `name` / `recent`。
    #[serde(default = "default_host_sort", skip_serializing_if = "is_default_host_sort")]
    pub host_sort: String,
    /// 空闲自动锁定凭据库的超时秒数（0 = 关闭）。
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub vault_auto_lock_secs: u64,
    /// TUI 主题（即时生效）。
    #[serde(default = "default_theme", skip_serializing_if = "is_default_theme")]
    pub theme: String,
    /// 是否显示底部快捷键提示栏（默认 true）。
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub key_bar: bool,
    /// 是否显示工作区栏（默认 true）。
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub workspace_bar: bool,
    /// 侧栏主机分组显示模式（`grouped` 默认，`flat` 旧平铺）。
    #[serde(default = "default_sidebar_group_mode", skip_serializing_if = "is_default_sidebar_group_mode")]
    pub sidebar_group_mode: String,
    /// SFTP 面板默认显隐（启动时；默认 false）。
    #[serde(default, skip_serializing_if = "is_false")]
    pub sftp_visible: bool,
    /// 远端 PTY TERM 值（新会话生效）。
    #[serde(default = "default_term", skip_serializing_if = "is_default_term")]
    pub term: String,
    /// 远端 PTY 色彩模式 `auto|truecolor|256|off`（新会话生效）。
    #[serde(default = "default_color_mode", skip_serializing_if = "is_default_color_mode")]
    pub color_mode: String,
    /// 纯文本回滚保存行数（0 关闭，下次启动/保存生效）。
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub persist_scrollback_lines: usize,
    /// 启动恢复工作区布局（默认 `layout`，`off` 禁用）。
    #[serde(default = "default_restore_workspace", skip_serializing_if = "is_default_restore_workspace")]
    pub restore_workspace: String,
    /// 启动恢复后是否尝试安全自动连接（默认 false）。
    #[serde(default, skip_serializing_if = "is_false")]
    pub restore_auto_connect: bool,
    /// 窗口 Mod 键配置 `auto|super|alt|ctrl+alt|ctrl+shift`。
    #[serde(default = "default_window_mod_key", skip_serializing_if = "is_default_window_mod_key")]
    pub window_mod_key: String,
    /// 终端模式下是否也拦截窗口 Mod 键（默认 false，直接发给远端）。
    #[serde(default, skip_serializing_if = "is_false")]
    pub window_mod_in_terminal: bool,
    /// 是否允许左键点击模态框外关闭/取消非破坏性弹窗（默认 false，保持不穿透也不关闭）。
    #[serde(default, skip_serializing_if = "is_false")]
    pub modal_click_outside_closes: bool,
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
        validate_theme(&self.theme)?;
        validate_color_mode(&self.color_mode)?;
        validate_sidebar_group_mode(&self.sidebar_group_mode)?;
        validate_restore_workspace(&self.restore_workspace)?;
        validate_window_mod_key(&self.window_mod_key)?;
        if self.term.trim().is_empty() {
            return Err("term 不能为空".to_string());
        }
        if self.sidebar_width == 0 {
            return Err("sidebar_width 必须 ≥ 1".to_string());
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
            theme: default_theme(),
            key_bar: true,
            workspace_bar: true,
            sidebar_group_mode: default_sidebar_group_mode(),
            sftp_visible: false,
            term: default_term(),
            color_mode: default_color_mode(),
            persist_scrollback_lines: 0,
            restore_workspace: default_restore_workspace(),
            restore_auto_connect: false,
            window_mod_key: default_window_mod_key(),
            window_mod_in_terminal: false,
            modal_click_outside_closes: false,
        }
    }
}

/// 整个应用配置。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default)]
    pub general: GeneralConfig,
    #[serde(default)]
    pub hosts: Vec<HostConfig>,
    /// 分组定义：组名 → 颜色（无颜色省略 `color`）。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub groups: BTreeMap<String, GroupConfig>,
    /// `host:port` → 主机密钥指纹（SHA256）。
    #[serde(default)]
    pub known_hosts: BTreeMap<String, String>,
    /// 自定义按键覆盖：稳定英文 intent 名 → 键名。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub keybindings: BTreeMap<String, String>,
    /// 快捷命令片段（`[[snippets]]`）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub snippets: Vec<crate::snippet::Snippet>,
    /// 加载/规范化告警（不落盘、不参与相等比较）。
    #[serde(skip)]
    pub load_warnings: Vec<String>,
}

impl PartialEq for AppConfig {
    fn eq(&self, other: &Self) -> bool {
        self.general == other.general
            && self.hosts == other.hosts
            && self.groups == other.groups
            && self.known_hosts == other.known_hosts
            && self.keybindings == other.keybindings
            && self.snippets == other.snippets
    }
}
impl Eq for AppConfig {}

/// 规范组名：trim；空串表示未分组。
pub fn normalize_group_name(name: &str) -> String {
    name.trim().to_string()
}

/// 组名大小写不敏感比较键。
pub fn group_name_key(name: &str) -> String {
    name.trim().to_lowercase()
}

/// 在分组表中按大小写不敏感查找实际键名（返回保存的大小写）。
pub fn find_group_key(map: &BTreeMap<String, GroupConfig>, name: &str) -> Option<String> {
    let key = group_name_key(name);
    if key.is_empty() {
        return None;
    }
    map.keys().find(|k| group_name_key(k) == key).cloned()
}

/// 校验新建/重命名组名：非空、大小写不敏感唯一（`except` 为当前重命名键）。
pub fn validate_group_name(
    map: &BTreeMap<String, GroupConfig>,
    name: &str,
    except: Option<&str>,
) -> Result<String, String> {
    let trimmed = normalize_group_name(name);
    if trimmed.is_empty() {
        return Err("组名不能为空".to_string());
    }
    let key = group_name_key(&trimmed);
    if map.keys().any(|k| Some(k.as_str()) != except && group_name_key(k) == key) {
        return Err(format!("分组 “{trimmed}” 已存在（组名不区分大小写）"));
    }
    Ok(trimmed)
}

/// 有效颜色优先级：主机具体色 > 显式 none > 组色 > 无。
///
/// 非法值按缺省处理（主机跟随组、组无色），避免渲染崩溃。
pub fn effective_host_color(host: &HostConfig, groups: &BTreeMap<String, GroupConfig>) -> Option<String> {
    if let Some(raw) = host.color.as_deref() {
        if raw.eq_ignore_ascii_case("none") {
            return None;
        }
        if let Ok(c) = normalize_color(raw, true) {
            if c != "none" {
                return Some(c);
            }
        }
    }
    let group = normalize_group_name(&host.group);
    if group.is_empty() {
        return None;
    }
    let key = find_group_key(groups, &group)?;
    let raw = groups.get(&key)?.color.as_deref()?;
    normalize_color(raw, false).ok()
}

/// 组颜色（非法或 `none` 视为无颜色）。
pub fn group_color(groups: &BTreeMap<String, GroupConfig>, name: &str) -> Option<String> {
    let key = find_group_key(groups, name)?;
    let raw = groups.get(&key)?.color.as_deref()?;
    normalize_color(raw, false).ok()
}

/// 规范化分组与颜色；返回加载告警（不会删除主机，不清空未知字段）。
pub fn normalize_config(config: &mut AppConfig) -> Vec<String> {
    let mut warnings = Vec::new();
    // 1) 分组：trim、大小写不敏感合并（保留首次出现的键大小写）、颜色校验。
    let old_groups = std::mem::take(&mut config.groups);
    let mut groups: BTreeMap<String, GroupConfig> = BTreeMap::new();
    let mut canonical_by_lower: HashMap<String, String> = HashMap::new();
    for (raw_key, mut cfg) in old_groups {
        let key = normalize_group_name(&raw_key);
        if key.is_empty() {
            warnings.push("发现空组名配置，已忽略".to_string());
            continue;
        }
        let lower = group_name_key(&key);
        if let Some(first) = canonical_by_lower.get(&lower).cloned() {
            warnings.push(format!("分组 “{key}” 与 “{first}” 仅大小写不同，已合并到首个分组"));
            let normalized = cfg.color.as_deref().and_then(|c| normalize_color(c, false).ok());
            if let Some(c) = cfg.color.as_deref() {
                if let Err(e) = normalize_color(c, false) {
                    warnings.push(format!("分组 “{key}” 的颜色无效：{e}（按无颜色处理）"));
                }
            }
            if let Some(c) = normalized {
                if let Some(first_cfg) = groups.get_mut(&first) {
                    if first_cfg.color.is_none() {
                        first_cfg.color = Some(c);
                    }
                }
            }
            continue;
        }
        if let Some(raw) = cfg.color.as_deref() {
            match normalize_color(raw, false) {
                Ok(c) => cfg.color = Some(c),
                Err(e) => {
                    warnings.push(format!("分组 “{key}” 的颜色无效（{e}），已按无颜色处理"));
                    cfg.color = None;
                }
            }
        }
        canonical_by_lower.insert(lower, key.clone());
        groups.insert(key, cfg);
    }
    config.groups = groups;

    // 2) 主机组名归并到已存在组的大小写；主机颜色校验。
    for host in &mut config.hosts {
        host.credential_refs = sanitize_credential_refs(std::mem::take(&mut host.credential_refs));
        host.group = normalize_group_name(&host.group);
        if !host.group.is_empty() {
            let lower = group_name_key(&host.group);
            if let Some(canonical) = canonical_by_lower.get(&lower).cloned() {
                if host.group != canonical {
                    warnings.push(format!(
                        "主机 “{}” 的分组 “{}” 与已有分组 “{canonical}” 仅大小写不同，已归并",
                        host.display_name(),
                        host.group
                    ));
                    host.group = canonical;
                }
            } else {
                canonical_by_lower.insert(lower, host.group.clone());
            }
        }
        if let Some(raw) = host.color.as_deref() {
            match normalize_color(raw, true) {
                Ok(c) => host.color = Some(c),
                Err(e) => {
                    warnings
                        .push(format!("主机 “{}” 的颜色无效（{e}），已按跟随分组处理", host.display_name()));
                    host.color = None;
                }
            }
        }
    }
    warnings
}

impl AppConfig {
    /// 从 TOML 文件读取；文件不存在时返回默认配置。
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let text =
            std::fs::read_to_string(path).with_context(|| format!("读取配置失败: {}", path.display()))?;
        let _ = take_load_warnings();
        let mut cfg: AppConfig =
            toml::from_str(&text).with_context(|| format!("解析配置失败: {}", path.display()))?;
        let mut warnings = take_load_warnings();
        warnings.extend(normalize_config(&mut cfg));
        for w in &warnings {
            log::warn!("配置告警：{w}");
        }
        cfg.load_warnings = warnings;
        Ok(cfg)
    }

    /// 原子写入 TOML 文件（同目录临时文件 + rename；权限 0600，配置目录 0700；写锁保护）。
    pub fn save(&self, path: &Path) -> Result<()> {
        let text = toml::to_string_pretty(self).context("序列化配置失败")?;
        let bytes = text.as_bytes().to_vec();
        crate::fsutil::with_parent_write_lock(path, || crate::fsutil::atomic_write_private(path, &bytes))
            .with_context(|| format!("保存配置失败: {}", path.display()))
    }

    /// 校验主配置（分组/颜色/通用设置）。
    pub fn validate(&self) -> Result<(), String> {
        self.general.validate()?;
        for host in &self.hosts {
            if let Some(raw) = host.color.as_deref() {
                normalize_color(raw, true)?;
            }
        }
        let mut seen_group_names = std::collections::HashSet::new();
        for (name, group) in &self.groups {
            let normalized = normalize_group_name(name);
            if normalized.is_empty() {
                return Err("组名不能为空".to_string());
            }
            if !seen_group_names.insert(group_name_key(&normalized)) {
                return Err(format!("分组 “{normalized}” 重复（组名不区分大小写）"));
            }
            if let Some(raw) = group.color.as_deref() {
                normalize_color(raw, false)?;
            }
        }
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

    #[test]
    fn credential_refs_migrates_once_roundtrips_and_clear_does_not_refill() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "[[hosts]]\nid=\"h1\"\nhost=\"10.0.0.1\"\nport=22\nusername=\"root\"\ncredential_ref=\"cred-old\"\n",
        )
        .unwrap();
        let mut cfg = AppConfig::load(&path).unwrap();
        assert_eq!(cfg.hosts[0].credential_refs, vec!["cred-old"]);
        assert!(cfg.hosts[0].credential_ref.is_none(), "迁移后不再保留双份真相");
        cfg.save(&path).unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(saved.contains("credential_refs = [\"cred-old\"]"), "{saved}");
        assert!(!saved.contains("credential_ref ="), "旧字段不得回写：{saved}");

        // 清空配对并保存 []；再次加载不能从旧字段回填。
        cfg.hosts[0].credential_refs.clear();
        cfg.save(&path).unwrap();
        let cleared = std::fs::read_to_string(&path).unwrap();
        assert!(cleared.contains("credential_refs = []"), "{cleared}");
        assert!(!cleared.contains("credential_ref ="), "{cleared}");
        let back = AppConfig::load(&path).unwrap();
        assert!(back.hosts[0].credential_refs.is_empty(), "清空后重载不得回填");
    }

    #[test]
    fn credential_refs_existing_field_wins_and_conflict_warns() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "[[hosts]]\nid=\"h1\"\nhost=\"h\"\nport=22\nusername=\"u\"\ncredential_refs=[]\ncredential_ref=\"legacy\"\n",
        )
        .unwrap();
        let cfg = AppConfig::load(&path).unwrap();
        assert!(cfg.hosts[0].credential_refs.is_empty(), "显式 [] 必须优先于旧字段");
        assert!(cfg.load_warnings.iter().any(|w| w.contains("credential_ref")), "{:?}", cfg.load_warnings);

        let clean = r#"
[[hosts]]
id = "h2"
host = "h"
port = 22
username = "u"
credential_refs = ["a", "a", "", " b ", "b"]
"#;
        let cfg: AppConfig = toml::from_str(clean).unwrap();
        assert_eq!(cfg.hosts[0].credential_refs, vec!["a", "b"], "有序去重并过滤空串");
    }

    #[test]
    fn groups_and_host_color_roundtrip_and_priority() {
        let mut cfg = AppConfig::default();
        cfg.groups.insert("Prod".into(), GroupConfig { color: Some("red".into()) });
        cfg.groups.insert("Empty".into(), GroupConfig { color: None });
        let mut h = HostConfig::new("h", "web", "10.0.0.1");
        h.group = "prod".into();
        cfg.hosts.push(h.clone());
        let mut explicit_none = h.clone();
        explicit_none.id = "h2".into();
        explicit_none.color = Some("none".into());
        cfg.hosts.push(explicit_none);
        let mut custom = h.clone();
        custom.id = "h3".into();
        custom.color = Some("#aBcDeF".into());
        cfg.hosts.push(custom);
        let warnings = normalize_config(&mut cfg);
        assert_eq!(cfg.groups["Prod"].color.as_deref(), Some("red"));
        assert_eq!(cfg.hosts[0].group, "Prod");
        assert_eq!(cfg.hosts[2].color.as_deref(), Some("#ABCDEF"));
        assert_eq!(effective_host_color(&cfg.hosts[0], &cfg.groups).as_deref(), Some("red"));
        assert_eq!(effective_host_color(&cfg.hosts[1], &cfg.groups), None);
        assert_eq!(effective_host_color(&cfg.hosts[2], &cfg.groups).as_deref(), Some("#ABCDEF"));
        assert!(warnings.iter().any(|w| w.contains("归并")), "{warnings:?}");
        let text = toml::to_string_pretty(&cfg).unwrap();
        assert!(text.contains("[groups.Empty]"), "{text}");
        assert!(!text.contains("[groups.Empty]\ncolor"), "无颜色省略 color：{text}");
        assert!(text.contains("color = \"#ABCDEF\""), "{text}");
        let back: AppConfig = toml::from_str(&text).unwrap();
        assert_eq!(back.groups, cfg.groups);
        assert_eq!(back.hosts, cfg.hosts);
    }

    #[test]
    fn invalid_colors_warn_and_fall_back() {
        let mut cfg = AppConfig::default();
        cfg.groups.insert("bad".into(), GroupConfig { color: Some("chartreuse".into()) });
        let mut h = HostConfig::new("h", "web", "h");
        h.group = "bad".into();
        h.color = Some("not-a-color".into());
        cfg.hosts.push(h);
        let warnings = normalize_config(&mut cfg);
        assert_eq!(cfg.groups["bad"].color, None);
        assert_eq!(cfg.hosts[0].color, None, "非法主机色按跟随组处理");
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(normalize_color("#12abEF", false).unwrap() == "#12ABEF");
        assert!(normalize_color("RED", false).unwrap() == "red");
        assert!(normalize_color("none", true).unwrap() == "none");
        assert!(normalize_color("none", false).is_err());
        assert!(validate_color("#12345G", false).is_err());
    }

    #[test]
    fn group_names_trim_case_insensitive_and_duplicates_merge() {
        let mut groups = BTreeMap::new();
        groups.insert("Prod".into(), GroupConfig::default());
        assert!(validate_group_name(&groups, " prod ", None).is_err());
        assert_eq!(validate_group_name(&groups, " Staging ", None).unwrap(), "Staging");
        assert!(validate_group_name(&groups, "   ", None).is_err());

        let mut cfg = AppConfig::default();
        cfg.groups.insert("Prod".into(), GroupConfig { color: Some("red".into()) });
        cfg.groups.insert("prod".into(), GroupConfig { color: Some("blue".into()) });
        let mut h = HostConfig::new("h", "web", "h");
        h.group = "PROD".into();
        cfg.hosts.push(h);
        let warnings = normalize_config(&mut cfg);
        assert_eq!(cfg.hosts[0].group, "Prod");
        assert_eq!(cfg.groups.len(), 1);
        assert!(warnings.iter().any(|w| w.contains("合并")), "{warnings:?}");
    }
    #[test]
    fn pty_term_and_color_mode_are_computed_per_new_session() {
        assert_eq!(pty_color_env("", "auto"), ("xterm-256color".to_string(), Some("truecolor")));
        assert_eq!(
            pty_color_env("tmux-256color", "truecolor"),
            ("tmux-256color".to_string(), Some("truecolor"))
        );
        assert_eq!(pty_color_env("dumb", "256"), ("dumb".to_string(), None));
        assert_eq!(pty_color_env("dumb", "off"), ("dumb".to_string(), None));
        let mut h = HostConfig::new("h", "n", "host");
        assert_eq!(h.pty_env(), ("xterm-256color".to_string(), Some("truecolor")));
        h.pty_term = Some("screen-256color".into());
        h.pty_color_mode = Some("256".into());
        assert_eq!(h.pty_env(), ("screen-256color".to_string(), None));
        // ColorMode 只控制远端 PTY，不参与 TUI 主题/主机颜色。
        let g = GeneralConfig { term: "xterm-direct".into(), color_mode: "off".into(), ..Default::default() };
        assert!(g.validate().is_ok());
    }
}
