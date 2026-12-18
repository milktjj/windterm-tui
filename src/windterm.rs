//! WindTerm 会话导入（R10，gated：基于公开已知结构的假设，待真实脱敏样本校准）。
//!
//! * 容错解析 WindTerm 会话 JSON（如 `profiles/*/terminal/user.sessions` 等常见结构）；
//!   缺失字段、类型异常、未知字段给出可读中文警告而不崩溃；
//! * 只提取主机字段（name/host/port/username/认证方式/私钥路径）→ 映射 [`HostConfig`]；
//! * **绝不导入或解密密码/口令/加密字段**，检测到即跳过并在摘要计数提示“请绑定 wtui 凭证”；
//! * 输入大小上限 16 MiB；按 host+port+user 去重；导入时生成新 id 不覆盖已有主机；
//! * 不把任何敏感原文写入日志/错误/警告。
//!
//! 本阶段仅提供纯解析/导入逻辑与单测；`wtui import windterm <dir>` CLI 子命令在阶段 5（R9）接入。

use std::collections::HashSet;

use serde_json::Value;

use crate::config::{AppConfig, AuthKind, HostConfig};

/// WindTerm 输入文本大小上限（16 MiB）。
pub const MAX_WINDTERM_INPUT_BYTES: usize = 16 * 1024 * 1024;
const MAX_DEPTH: usize = 64;
const MAX_SESSIONS: usize = 10_000;

/// 从 WindTerm 会话数据解析出的主机候选（不含任何密码/口令/加密值）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostCandidate {
    pub name: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub auth: AuthKind,
    pub private_key_path: Option<String>,
    /// WindTerm `session.group`（只保留组名，不导入颜色）。
    pub group: String,
    /// 该会话中被跳过（不导入/不解密）的密码/口令/加密字段数量。
    pub skipped_sensitive_fields: usize,
}

/// 导入摘要（由 [`import_into_config`] 返回）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportSummary {
    /// 新增主机数量。
    pub added: usize,
    /// 因 host+port+user 已存在于配置而跳过的主机数量。
    pub skipped_existing: usize,
    /// 因候选中重复（同 host+port+user）而跳过的数量；包含解析阶段的文件内去重与导入阶段的候选内重复。
    pub skipped_duplicates: usize,
    /// 因缺少有效主机等无效候选而跳过的数量。
    pub skipped_invalid: usize,
    /// 因协议字段显式非 SSH（如 Shell）而跳过的会话数量。
    pub skipped_protocol: usize,
    /// 检测到并跳过的密码/口令/加密字段总数（不会导入或解密）。
    pub skipped_sensitive: usize,
    /// 新增主机的名称（用于报告，不含敏感信息）。
    pub added_names: Vec<String>,
}

impl ImportSummary {
    /// 单行中文摘要（含“请绑定 wtui 凭证”提示）。
    pub fn summary_line(&self) -> String {
        let mut line = format!(
            "WindTerm 导入：新增 {} 台主机；跳过已存在/重复 {} 台",
            self.added,
            self.skipped_existing + self.skipped_duplicates
        );
        if self.skipped_invalid > 0 {
            line.push_str(&format!("；跳过无效 {} 台", self.skipped_invalid));
        }
        if self.skipped_protocol > 0 {
            line.push_str(&format!("；跳过非 SSH 协议 {} 台", self.skipped_protocol));
        }
        if self.skipped_sensitive > 0 {
            line.push_str(&format!(
                "；检测到 {} 个密码/口令/加密字段已跳过，请绑定 wtui 凭证",
                self.skipped_sensitive
            ));
        }
        line
    }
}

impl std::fmt::Display for ImportSummary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.summary_line())
    }
}

struct ParseState {
    candidates: Vec<HostCandidate>,
    warnings: Vec<String>,
    seen: HashSet<String>,
    truncated: bool,
    skipped_protocol: usize,
    skipped_duplicates: usize,
}

impl ParseState {
    fn new() -> Self {
        Self {
            candidates: Vec::new(),
            warnings: Vec::new(),
            seen: HashSet::new(),
            truncated: false,
            skipped_protocol: 0,
            skipped_duplicates: 0,
        }
    }

    fn warn(&mut self, msg: impl Into<String>) {
        self.warnings.push(msg.into());
    }

    fn warn_once_truncated(&mut self) {
        if !self.truncated {
            self.truncated = true;
            self.warnings.push(format!("会话数量超过上限 {MAX_SESSIONS}，其余会话已忽略"));
        }
    }
}

fn sanitize_text(input: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (count, c) in input.chars().enumerate() {
        if count >= max_chars {
            out.push('…');
            break;
        }
        if c.is_control() {
            out.push(' ');
        } else {
            out.push(c);
        }
    }
    out.trim().to_string()
}

fn is_sensitive_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    const NEEDLES: &[&str] = &[
        "password",
        "passwd",
        "passphrase",
        "passcode",
        "secret",
        "credential",
        "encrypted",
        "encryption",
        "cipher",
        "ciphertext",
        "token",
    ];
    NEEDLES.iter().any(|n| lower.contains(n))
        || lower == "pass"
        || lower == "pwd"
        || lower == "pw"
        || key.contains("密码")
        || key.contains("口令")
        || key.contains("加密")
        || key.contains("密文")
}

fn count_sensitive_fields(value: &Value, count: &mut usize, depth: usize) {
    if depth > MAX_DEPTH {
        return;
    }
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                if is_sensitive_key(k) {
                    *count += 1;
                    // 绝不读取或记录敏感值；跳过其子树。
                    continue;
                }
                count_sensitive_fields(v, count, depth + 1);
            }
        }
        Value::Array(arr) => {
            for v in arr {
                count_sensitive_fields(v, count, depth + 1);
            }
        }
        _ => {}
    }
}

/// 剥离 WindTerm 字段前缀（`session.` / `ssh.`，大小写不敏感），返回剩余字段名。
fn strip_known_prefix(key: &str) -> Option<&str> {
    for prefix in ["session.", "ssh."] {
        if key.len() > prefix.len() && key.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
        {
            return key.get(prefix.len()..);
        }
    }
    None
}

/// 字段名是否匹配别名列表（扁平 key 或带 `session.`/`ssh.` 前缀的 key）。
fn key_matches_alias(key: &str, names: &[&str]) -> bool {
    let base = strip_known_prefix(key).unwrap_or(key);
    names.iter().any(|n| key.eq_ignore_ascii_case(n) || base.eq_ignore_ascii_case(n))
}

fn get_field<'a>(obj: &'a serde_json::Map<String, Value>, names: &[&str]) -> Option<(&'a str, &'a Value)> {
    for name in names {
        if let Some((k, v)) = obj.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)) {
            return Some((k.as_str(), v));
        }
        if let Some((k, v)) = obj
            .iter()
            .find(|(k, _)| strip_known_prefix(k).is_some_and(|base| base.eq_ignore_ascii_case(name)))
        {
            return Some((k.as_str(), v));
        }
    }
    None
}

/// 只在带 WindTerm 前缀的字段中查找给定别名（用于 `session.target` 这类高优先级字段）。
fn get_prefixed_field<'a>(
    obj: &'a serde_json::Map<String, Value>,
    names: &[&str],
) -> Option<(&'a str, &'a Value)> {
    for name in names {
        if let Some((k, v)) = obj
            .iter()
            .find(|(k, _)| strip_known_prefix(k).is_some_and(|base| base.eq_ignore_ascii_case(name)))
        {
            return Some((k.as_str(), v));
        }
    }
    None
}

const HOST_FIELDS: &[&str] = &["host", "hostName", "hostname", "hostAddress", "address", "ip"];
/// 带前缀的 WindTerm host 别名，优先级高于 [`HOST_FIELDS`] 中的任何别名。
const PREFIXED_HOST_PRIORITY_FIELDS: &[&str] = &["target"];
const PORT_FIELDS: &[&str] = &["port"];
const PROTOCOL_FIELDS: &[&str] = &["protocol"];
const USER_FIELDS: &[&str] = &["username", "userName", "user", "login", "loginName"];
const NAME_FIELDS: &[&str] = &["name", "sessionName", "title", "label", "nickname"];
const AUTH_FIELDS: &[&str] = &["authentication", "authType", "authMethod", "auth", "method"];
const KEY_PATH_FIELDS: &[&str] = &[
    "privateKey",
    "privateKeyPath",
    "private_key",
    "identityFile",
    "identity_file",
    "keyFile",
    "keyPath",
    "key_path",
];
const KNOWN_OTHER_FIELDS: &[&str] = &[
    "id",
    "uuid",
    "protocol",
    "type",
    "sessionType",
    "encoding",
    "charset",
    "terminalType",
    "term",
    "note",
    "comment",
    "description",
    "group",
    "tags",
    "initialDirectory",
    "remoteDirectory",
    "proxyJump",
    "proxyType",
    "keepalive",
];
/// 仅在带 `session.`/`ssh.` 前缀时视为已知的 WindTerm 字段。
const PREFIXED_KNOWN_OTHER_FIELDS: &[&str] = &["target", "verifyServerFingerprint"];

fn all_known_aliases() -> Vec<&'static str> {
    let mut v = Vec::new();
    v.extend_from_slice(HOST_FIELDS);
    v.extend_from_slice(PREFIXED_HOST_PRIORITY_FIELDS);
    v.extend_from_slice(PORT_FIELDS);
    v.extend_from_slice(PROTOCOL_FIELDS);
    v.extend_from_slice(USER_FIELDS);
    v.extend_from_slice(NAME_FIELDS);
    v.extend_from_slice(AUTH_FIELDS);
    v.extend_from_slice(KEY_PATH_FIELDS);
    v.extend_from_slice(KNOWN_OTHER_FIELDS);
    v.extend_from_slice(PREFIXED_KNOWN_OTHER_FIELDS);
    v
}

fn is_known_field(key: &str) -> bool {
    if let Some(base) = strip_known_prefix(key) {
        return all_known_aliases().iter().any(|a| base.eq_ignore_ascii_case(a));
    }
    let aliases = all_known_aliases();
    // 扁平 key 保持既有行为：`target` 等仅前缀字段不算已知。
    aliases.iter().any(|a| {
        !PREFIXED_KNOWN_OTHER_FIELDS.iter().any(|p| p.eq_ignore_ascii_case(a)) && key.eq_ignore_ascii_case(a)
    })
}

fn looks_like_session(obj: &serde_json::Map<String, Value>) -> bool {
    let hint = [
        "host",
        "hostname",
        "hostAddress",
        "address",
        "ip",
        "target",
        "port",
        "protocol",
        "username",
        "user",
        "login",
        "authentication",
        "authType",
        "authMethod",
        "privateKey",
        "privateKeyPath",
        "identityFile",
        "keyFile",
        "keyPath",
        "label",
        "name",
    ];
    if obj.keys().any(|k| key_matches_alias(k, &hint)) {
        return true;
    }
    // 只有 name + 标量字段的对象也当作缺少字段的会话候选处理。
    let has_name = obj.keys().any(|k| key_matches_alias(k, NAME_FIELDS));
    has_name && obj.values().all(|v| !v.is_object() && !v.is_array())
}

fn parse_auth_value(v: &Value) -> std::result::Result<AuthKind, String> {
    let text = match v {
        Value::String(s) => s.trim().to_string(),
        Value::Object(map) => {
            let inner = ["type", "method", "name", "kind", "authType", "authentication"]
                .iter()
                .find_map(|k| {
                    map.iter().find(|(key, _)| key.eq_ignore_ascii_case(k)).and_then(|(_, val)| val.as_str())
                })
                .ok_or_else(|| "认证方式对象缺少可识别的类型字符串".to_string())?;
            inner.trim().to_string()
        }
        _ => return Err("认证方式字段类型异常（期望字符串）".to_string()),
    };
    let lower = text.to_ascii_lowercase();
    let compact: String = lower.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    if compact.is_empty() {
        return Err("认证方式为空".to_string());
    }
    if compact.contains("keyorpassword")
        || compact.contains("keypassword")
        || (compact.contains("key") && compact.contains("password") && !compact.contains("keyboard"))
    {
        return Ok(AuthKind::KeyOrPassword);
    }
    if compact == "keyboardinteractive" || compact == "keyboard" {
        return Ok(AuthKind::Password);
    }
    if compact.contains("publickey")
        || compact.contains("privatekey")
        || compact == "key"
        || compact == "keys"
        || compact.contains("identity")
        || compact.contains("rsa")
        || compact.contains("ed25519")
        || compact.contains("ecdsa")
    {
        return Ok(AuthKind::Key);
    }
    if compact.contains("password")
        || compact == "passwd"
        || compact == "pw"
        || compact == "pwd"
        || compact == "plain"
    {
        return Ok(AuthKind::Password);
    }
    Err("认证方式未知，已按密码处理".to_string())
}

fn process_session(obj: &serde_json::Map<String, Value>, state: &mut ParseState) {
    if state.candidates.len() >= MAX_SESSIONS {
        state.warn_once_truncated();
        return;
    }

    // 协议过滤：显式非 SSH（如 Shell）静默跳过并计数；缺失/空值沿用既有行为视为候选。
    match get_field(obj, PROTOCOL_FIELDS) {
        Some((_, Value::String(s))) if !s.trim().is_empty() => {
            if !s.trim().eq_ignore_ascii_case("ssh") {
                state.skipped_protocol += 1;
                return;
            }
        }
        Some((_, Value::Null)) | Some((_, Value::String(_))) | None => {}
        Some((k, _)) => {
            state.warn(format!("会话字段 “{k}” 类型异常（协议应为字符串），已跳过"));
            state.skipped_protocol += 1;
            return;
        }
    }

    let mut sensitive_count = 0usize;
    count_sensitive_fields(&Value::Object(obj.clone()), &mut sensitive_count, 0);

    // host 必填（非空字符串）；`session.target` 优先于其它 host 别名。
    let host_field =
        get_prefixed_field(obj, PREFIXED_HOST_PRIORITY_FIELDS).or_else(|| get_field(obj, HOST_FIELDS));
    let host = match host_field {
        Some((_, Value::String(s))) if !s.trim().is_empty() => sanitize_text(s.trim(), 255),
        Some((k, Value::String(_))) => {
            state.warn(format!("会话缺少有效主机地址（字段 “{k}” 为空），已跳过"));
            return;
        }
        Some((k, _)) => {
            state.warn(format!("会话字段 “{k}” 类型异常（主机地址应为字符串），已跳过"));
            return;
        }
        None => {
            state.warn("会话缺少主机地址，已跳过");
            return;
        }
    };

    // name（缺失/类型异常回退为 host）。
    let name = match get_field(obj, NAME_FIELDS) {
        Some((_, Value::String(s))) if !s.trim().is_empty() => sanitize_text(s.trim(), 200),
        Some((k, Value::String(_))) => {
            state.warn(format!("会话字段 “{k}” 为空，使用主机地址作为名称"));
            host.clone()
        }
        Some((k, _)) => {
            state.warn(format!("会话字段 “{k}” 类型异常（名称应为字符串），已忽略并使用主机地址"));
            host.clone()
        }
        None => {
            state.warn("会话缺少名称，使用主机地址作为名称");
            host.clone()
        }
    };
    let display = if name.is_empty() { host.clone() } else { name.clone() };

    // port（缺失/非法默认 22 并警告）。
    let port = match get_field(obj, PORT_FIELDS) {
        Some((_, Value::Number(n))) => match n.as_u64() {
            Some(p) if (1..=65535).contains(&p) => p as u16,
            _ => {
                state.warn(format!("会话 “{display}” 的端口超出范围，已使用默认 22"));
                22
            }
        },
        Some((_, Value::String(s))) => match s.trim().parse::<u16>() {
            Ok(p) if p >= 1 => p,
            _ => {
                state.warn(format!("会话 “{display}” 的端口格式无效，已使用默认 22"));
                22
            }
        },
        Some((k, _)) => {
            state.warn(format!("会话 “{display}” 的字段 “{k}” 类型异常，端口使用默认 22"));
            22
        }
        None => {
            state.warn(format!("会话 “{display}” 缺少端口，已使用默认 22"));
            22
        }
    };

    // username（缺失/类型异常为空并警告）。
    let username = match get_field(obj, USER_FIELDS) {
        Some((_, Value::String(s))) => sanitize_text(s.trim(), 128),
        Some((k, _)) => {
            state.warn(format!("会话 “{display}” 的字段 “{k}” 类型异常（用户名应为字符串），已忽略"));
            String::new()
        }
        None => {
            state.warn(format!("会话 “{display}” 缺少用户名"));
            String::new()
        }
    };

    // 认证方式。
    let auth = match get_field(obj, AUTH_FIELDS) {
        Some((_, v)) => match parse_auth_value(v) {
            Ok(a) => a,
            Err(msg) => {
                state.warn(format!("会话 “{display}” 的认证方式：{msg}"));
                AuthKind::Password
            }
        },
        None => {
            state.warn(format!("会话 “{display}” 缺少认证方式，默认按密码处理"));
            AuthKind::Password
        }
    };

    // 私钥路径（仅字符串；不含口令）。
    let private_key_path = match get_field(obj, KEY_PATH_FIELDS) {
        Some((_, Value::String(s))) if !s.trim().is_empty() => Some(sanitize_text(s.trim(), 512)),
        Some((_, Value::String(_) | Value::Null)) => None,
        Some((k, _)) => {
            state.warn(format!("会话 “{display}” 的字段 “{k}” 类型异常（私钥路径应为字符串），已忽略"));
            None
        }
        None => None,
    };

    // 分组名（`session.group` / `group`；仅文本，不导入颜色）。
    let group = match get_field(obj, &["group"]) {
        Some((_, Value::String(s))) => sanitize_text(s.trim(), 128),
        Some((k, _)) => {
            state.warn(format!("会话 “{display}” 的字段 “{k}” 类型异常（分组应为字符串），已忽略"));
            String::new()
        }
        None => String::new(),
    };

    // 未知字段警告（不输出字段值）。
    for key in obj.keys() {
        if is_sensitive_key(key) {
            continue;
        }
        if is_known_field(key) {
            continue;
        }
        state.warn(format!("会话 “{display}” 含未知字段 “{}”，已忽略", sanitize_text(key, 80)));
    }

    // 敏感字段只计数/提示，绝不导入或解密。
    if sensitive_count > 0 {
        state.warn(format!(
            "会话 “{display}” 检测到 {sensitive_count} 个密码/口令/加密字段，已跳过（不会导入或解密）；请绑定 wtui 凭证"
        ));
    }

    // 按 host+port+user 去重。
    let dedup_key = format!("{}|{}|{}", host.to_ascii_lowercase(), port, username.trim());
    if !state.seen.insert(dedup_key) {
        state.skipped_duplicates += 1;
        state.warn(format!("跳过重复会话 “{display}”（{}@{}:{} 已存在）", username, host, port));
        return;
    }

    if auth != AuthKind::Password && private_key_path.is_none() {
        state.warn(format!("会话 “{display}” 配置为私钥认证但缺少私钥路径"));
    }

    state.candidates.push(HostCandidate {
        name,
        host,
        port,
        username,
        auth,
        private_key_path,
        group,
        skipped_sensitive_fields: sensitive_count,
    });
}

fn walk(value: &Value, depth: usize, state: &mut ParseState) {
    if depth > MAX_DEPTH {
        state.truncated = true;
        return;
    }
    match value {
        Value::Array(arr) => {
            for item in arr {
                walk(item, depth + 1, state);
            }
        }
        Value::Object(obj) => {
            if looks_like_session(obj) {
                process_session(obj, state);
            } else {
                for v in obj.values() {
                    match v {
                        Value::Object(_) | Value::Array(_) => walk(v, depth + 1, state),
                        Value::String(s)
                            if depth < MAX_DEPTH
                                && s.len() <= 1024 * 1024
                                && (s.trim_start().starts_with('{') || s.trim_start().starts_with('[')) =>
                        {
                            if let Ok(inner) = serde_json::from_str::<Value>(s) {
                                walk(&inner, depth + 1, state);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        Value::String(s) if depth == 0 && s.len() <= 1024 * 1024 => {
            let trimmed = s.trim_start();
            if trimmed.starts_with('{') || trimmed.starts_with('[') {
                if let Ok(inner) = serde_json::from_str::<Value>(trimmed) {
                    walk(&inner, depth + 1, state);
                }
            }
        }
        _ => {}
    }
}

/// WindTerm 会话解析结果（含候选、警告与解析阶段跳过的会话数）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WindtermParseReport {
    pub candidates: Vec<HostCandidate>,
    pub warnings: Vec<String>,
    /// 显式协议非 SSH（如 `Shell`）而被跳过的会话数量。
    pub skipped_protocol: usize,
    /// 解析阶段因文件内 host+port+user 重复而跳过的会话数量。
    pub skipped_duplicates: usize,
}

/// 容错解析 WindTerm 会话 JSON 文本，返回完整解析报告。
///
/// 输入超过 16 MiB 时拒绝解析并返回警告。
/// 绝不解密或导入密码/口令/加密字段，警告中也不包含任何敏感原文。
pub fn parse_windterm_sessions_report(text: &str) -> WindtermParseReport {
    if text.len() > MAX_WINDTERM_INPUT_BYTES {
        return WindtermParseReport {
            candidates: Vec::new(),
            warnings: vec![format!("WindTerm 输入过大（{} 字节，超过 16 MiB 上限），已拒绝解析", text.len())],
            skipped_protocol: 0,
            skipped_duplicates: 0,
        };
    }
    let value: Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(e) => {
            return WindtermParseReport {
                candidates: Vec::new(),
                warnings: vec![format!(
                    "WindTerm 会话 JSON 解析失败（第 {} 行第 {} 列）",
                    e.line(),
                    e.column()
                )],
                skipped_protocol: 0,
                skipped_duplicates: 0,
            };
        }
    };
    let mut state = ParseState::new();
    walk(&value, 0, &mut state);
    if state.truncated && !state.warnings.iter().any(|w| w.contains("超过上限")) {
        // 深度截断等静默情况补充提示。
        state.warnings.push("WindTerm 会话结构嵌套过深，部分内容已忽略".to_string());
    }
    WindtermParseReport {
        candidates: state.candidates,
        warnings: state.warnings,
        skipped_protocol: state.skipped_protocol,
        skipped_duplicates: state.skipped_duplicates,
    }
}

/// 容错解析 WindTerm 会话 JSON 文本。
///
/// 返回 `(候选主机列表, 可读中文警告)`；输入超过 16 MiB 时拒绝解析并返回警告。
/// 绝不解密或导入密码/口令/加密字段，警告中也不包含任何敏感原文。
pub fn parse_windterm_sessions(text: &str) -> (Vec<HostCandidate>, Vec<String>) {
    let report = parse_windterm_sessions_report(text);
    (report.candidates, report.warnings)
}

/// 读取 WindTerm 会话文件（大小上限 16 MiB）并解析为完整报告。
pub fn parse_windterm_file_report(path: &std::path::Path) -> WindtermParseReport {
    match std::fs::metadata(path) {
        Ok(meta) if meta.len() > MAX_WINDTERM_INPUT_BYTES as u64 => WindtermParseReport {
            candidates: Vec::new(),
            warnings: vec!["WindTerm 输入过大（超过 16 MiB 上限），已拒绝解析".to_string()],
            skipped_protocol: 0,
            skipped_duplicates: 0,
        },
        Ok(_) => match std::fs::read_to_string(path) {
            Ok(text) => parse_windterm_sessions_report(&text),
            Err(e) => WindtermParseReport {
                candidates: Vec::new(),
                warnings: vec![format!("读取 WindTerm 会话文件失败：{e}")],
                skipped_protocol: 0,
                skipped_duplicates: 0,
            },
        },
        Err(e) => WindtermParseReport {
            candidates: Vec::new(),
            warnings: vec![format!("读取 WindTerm 会话文件失败：{e}")],
            skipped_protocol: 0,
            skipped_duplicates: 0,
        },
    }
}

/// 读取 WindTerm 会话文件（大小上限 16 MiB）并解析。
pub fn parse_windterm_file(path: &std::path::Path) -> (Vec<HostCandidate>, Vec<String>) {
    let report = parse_windterm_file_report(path);
    (report.candidates, report.warnings)
}

fn next_windterm_host_id(existing: &HashSet<String>, seq: &mut u64) -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0);
    loop {
        let candidate = format!("windterm-{nanos}-{}", *seq);
        *seq += 1;
        if !existing.contains(&candidate) {
            return candidate;
        }
    }
}

/// 把候选主机合并进配置：生成新 id、不覆盖已有主机，按 host+port+user 去重。
///
/// 不落盘（原子保存由调用方/CLI 负责）；绝不写入或返回敏感值。
pub fn import_into_config<C: AsRef<[HostCandidate]>>(cfg: &mut AppConfig, candidates: C) -> ImportSummary {
    let candidates = candidates.as_ref();
    let mut summary = ImportSummary::default();
    let mut initial_seen: HashSet<String> = HashSet::new();
    for h in &cfg.hosts {
        initial_seen.insert(format!(
            "{}|{}|{}",
            h.host.trim().to_ascii_lowercase(),
            h.port,
            h.username.trim()
        ));
    }
    let mut seen = initial_seen.clone();
    let mut existing_ids: HashSet<String> = cfg.hosts.iter().map(|h| h.id.clone()).collect();
    let mut seq = 0u64;
    for cand in candidates {
        summary.skipped_sensitive += cand.skipped_sensitive_fields;
        if cand.host.trim().is_empty() {
            summary.skipped_invalid += 1;
            continue;
        }
        let key = format!("{}|{}|{}", cand.host.trim().to_ascii_lowercase(), cand.port, cand.username.trim());
        if !seen.insert(key.clone()) {
            // 区分配置中原本已存在（skipped_existing）与本批候选中重复（skipped_duplicates）。
            if initial_seen.contains(&key) {
                summary.skipped_existing += 1;
            } else {
                summary.skipped_duplicates += 1;
            }
            continue;
        }
        let id = next_windterm_host_id(&existing_ids, &mut seq);
        existing_ids.insert(id.clone());
        let name = if cand.name.trim().is_empty() {
            cand.host.trim().to_string()
        } else {
            cand.name.trim().to_string()
        };
        let mut host = HostConfig::new(id, name.clone(), cand.host.trim());
        host.port = cand.port;
        host.username = cand.username.trim().to_string();
        host.auth = cand.auth;
        host.private_key_path =
            cand.private_key_path.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
        host.group = cand.group.trim().to_string();
        if !host.group.is_empty() {
            let g = host.group.clone();
            if crate::config::find_group_key(&cfg.groups, &g).is_none() {
                cfg.groups.insert(g, crate::config::GroupConfig::default());
            }
        }
        cfg.hosts.push(host);
        summary.added += 1;
        summary.added_names.push(name);
    }
    summary
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;

    #[test]
    fn r10_parse_normal_sessions_array_and_auth_mapping() {
        let json = r#"{
            "sessions": [
                {
                    "name": "web",
                    "host": "10.0.0.1",
                    "port": 2222,
                    "userName": "root",
                    "authentication": "password"
                },
                {
                    "name": "db",
                    "host": "10.0.0.2",
                    "port": 22,
                    "userName": "deploy",
                    "authentication": "publickey",
                    "privateKey": "/home/u/.ssh/id_ed25519"
                },
                {
                    "name": "mixed",
                    "host": "10.0.0.3",
                    "port": "2200",
                    "userName": "ops",
                    "authentication": {"type": "key_or_password"},
                    "identityFile": "~/.ssh/id_rsa"
                }
            ]
        }"#;
        let (cands, warnings) = parse_windterm_sessions(json);
        assert_eq!(cands.len(), 3, "warnings={warnings:?}");
        assert_eq!(cands[0].name, "web");
        assert_eq!(cands[0].host, "10.0.0.1");
        assert_eq!(cands[0].port, 2222);
        assert_eq!(cands[0].username, "root");
        assert_eq!(cands[0].auth, AuthKind::Password);
        assert_eq!(cands[1].auth, AuthKind::Key);
        assert_eq!(cands[1].private_key_path.as_deref(), Some("/home/u/.ssh/id_ed25519"));
        assert_eq!(cands[2].port, 2200);
        assert_eq!(cands[2].auth, AuthKind::KeyOrPassword);
        assert_eq!(cands[2].private_key_path.as_deref(), Some("~/.ssh/id_rsa"));
        assert!(warnings.is_empty(), "正常夹具不应有警告：{warnings:?}");
    }

    #[test]
    fn r10_parse_nested_profiles_and_session_map() {
        let json = r#"{
            "profiles": {
                "default": {
                    "terminal": {
                        "user.sessions": {
                            "s1": {"name": "alpha", "host": "alpha.example", "port": 22, "user": "a", "authentication": "password"},
                            "s2": {"name": "beta", "host": "beta.example", "port": 23, "user": "b", "authentication": "key", "privateKeyPath": "/k"}
                        }
                    }
                }
            }
        }"#;
        let (cands, warnings) = parse_windterm_sessions(json);
        assert_eq!(cands.len(), 2, "warnings={warnings:?}");
        let names: Vec<&str> = cands.iter().map(|c| c.name.as_str()).collect();
        assert!(names.contains(&"alpha") && names.contains(&"beta"));
    }

    #[test]
    fn r10_parse_missing_fields_and_type_anomalies_warn_without_panic() {
        let json = r#"[
            {"name": "nohost", "port": 22},
            {"host": 123, "name": "badhost"},
            {"host": "10.0.0.1", "name": 42, "port": "abc", "userName": 99, "authentication": true, "privateKey": 7},
            {"host": "10.0.0.2"},
            {"name": "onlyname"}
        ]"#;
        let (cands, warnings) = parse_windterm_sessions(json);
        assert_eq!(cands.len(), 2, "仅有效主机的会话应保留：cands={cands:?}");
        assert_eq!(cands[0].host, "10.0.0.1");
        assert_eq!(cands[0].name, "10.0.0.1", "类型异常名称回退主机地址");
        assert_eq!(cands[0].port, 22, "非法端口使用默认 22");
        assert_eq!(cands[0].username, "");
        assert_eq!(cands[0].auth, AuthKind::Password);
        assert_eq!(cands[0].private_key_path, None);
        assert_eq!(cands[1].host, "10.0.0.2");
        let joined = warnings.join("\n");
        assert!(joined.contains("缺少主机地址"), "{joined}");
        assert!(joined.contains("类型异常"), "{joined}");
        assert!(
            joined.contains("缺少口令") || joined.contains("缺少端口") || joined.contains("缺少名称"),
            "{joined}"
        );
        assert!(warnings.len() >= 5, "{warnings:?}");
    }

    #[test]
    fn r10_parse_unknown_fields_warn_without_values() {
        let json = r#"[{"name":"x","host":"h","port":22,"userName":"u","authentication":"password","mysteryField":"SECRET-MYSTERY-VALUE"}]"#;
        let (cands, warnings) = parse_windterm_sessions(json);
        assert_eq!(cands.len(), 1);
        let joined = warnings.join("\n");
        assert!(joined.contains("mysteryField") && joined.contains("未知字段"), "{joined}");
        assert!(!joined.contains("SECRET-MYSTERY-VALUE"), "警告不得包含未知字段值：{joined}");
    }

    #[test]
    fn r10_parse_dedupes_by_host_port_user() {
        let json = r#"[
            {"name":"a","host":"Example.COM","port":22,"userName":"root","authentication":"password"},
            {"name":"b","host":"example.com","port":22,"userName":"root","authentication":"password"},
            {"name":"c","host":"example.com","port":22,"userName":"other","authentication":"password"},
            {"name":"d","host":"example.com","port":2222,"userName":"root","authentication":"password"}
        ]"#;
        let (cands, warnings) = parse_windterm_sessions(json);
        assert_eq!(cands.len(), 3, "同 host+port+user 去重：{cands:?}");
        assert!(warnings.iter().any(|w| w.contains("重复")), "{warnings:?}");
    }

    #[test]
    fn r10_sensitive_fields_skipped_counted_never_leak() {
        let json = r#"[
            {
                "name": "prod",
                "host": "10.0.0.1",
                "port": 22,
                "userName": "root",
                "authentication": "password",
                "password": "TOP-SECRET-PW",
                "passphrase": "TOP-SECRET-PASSPHRASE",
                "encryptedPassword": "TOP-SECRET-ENC",
                "privateKey": "/keys/id_rsa"
            },
            {
                "name": "keyonly",
                "host": "10.0.0.2",
                "port": 22,
                "userName": "u",
                "authentication": "key",
                "privateKeyPath": "/keys/id_ed25519"
            }
        ]"#;
        let (cands, warnings) = parse_windterm_sessions(json);
        assert_eq!(cands.len(), 2);
        assert_eq!(cands[0].skipped_sensitive_fields, 3);
        assert_eq!(cands[1].skipped_sensitive_fields, 0);
        assert_eq!(cands[0].private_key_path.as_deref(), Some("/keys/id_rsa"));
        let joined = warnings.join("\n");
        assert!(joined.contains("请绑定 wtui 凭证"), "{joined}");
        assert!(joined.contains("3 个密码/口令/加密字段"), "{joined}");
        for secret in ["TOP-SECRET-PW", "TOP-SECRET-PASSPHRASE", "TOP-SECRET-ENC"] {
            assert!(!joined.contains(secret), "警告泄露了敏感值 {secret}：{joined}");
            assert!(!format!("{cands:?}").contains(secret), "候选结构泄露了敏感值 {secret}");
        }
        let mut cfg = AppConfig::default();
        let summary = import_into_config(&mut cfg, &cands);
        assert_eq!(summary.added, 2);
        assert_eq!(summary.skipped_sensitive, 3);
        let line = summary.summary_line();
        assert!(line.contains("请绑定 wtui 凭证") && line.contains("3"), "{line}");
        let text = toml::to_string_pretty(&cfg).unwrap();
        for secret in ["TOP-SECRET-PW", "TOP-SECRET-PASSPHRASE", "TOP-SECRET-ENC"] {
            assert!(!text.contains(secret), "配置泄露了敏感值：{text}");
        }
        assert!(!format!("{summary:?}").contains("TOP-SECRET"));
    }

    #[test]
    fn r10_oversized_input_and_bad_json_rejected_gracefully() {
        let huge = "x".repeat(MAX_WINDTERM_INPUT_BYTES + 1);
        let (cands, warnings) = parse_windterm_sessions(&huge);
        assert!(cands.is_empty());
        assert!(warnings.iter().any(|w| w.contains("16 MiB")), "{warnings:?}");
        let (cands, warnings) = parse_windterm_sessions("{not valid json");
        assert!(cands.is_empty());
        assert!(warnings.iter().any(|w| w.contains("JSON 解析失败")), "{warnings:?}");
        let (cands, warnings) = parse_windterm_sessions("{\"sessions\": []}");
        assert!(cands.is_empty() && warnings.is_empty());
        let (cands, warnings) = parse_windterm_file(std::path::Path::new("/nonexistent/windterm.sessions"));
        assert!(cands.is_empty() && !warnings.is_empty());
    }

    #[test]
    fn r10_parse_prefixed_session_fields_array_and_label_fallback() {
        let json = r#"[
            {
                "session.target": "10.1.0.1",
                "session.port": 22,
                "session.label": "线上数据库",
                "session.protocol": "SSH",
                "session.uuid": "uuid-1",
                "session.description": "主库",
                "session.group": "生产",
                "ssh.verifyServerFingerprint": false
            },
            {
                "session.target": "10.1.0.2",
                "session.port": "2222",
                "session.protocol": "ssh"
            },
            {
                "session.target": "10.1.0.3",
                "session.host": "10.9.9.9",
                "session.hostname": "ignored.example",
                "host": "10.8.8.8",
                "session.label": "target-wins",
                "session.protocol": "Ssh"
            }
        ]"#;
        let report = parse_windterm_sessions_report(json);
        assert_eq!(report.candidates.len(), 3, "warnings={:?}", report.warnings);
        assert_eq!(report.candidates[0].host, "10.1.0.1");
        assert_eq!(report.candidates[0].name, "线上数据库");
        assert_eq!(report.candidates[0].port, 22);
        assert_eq!(report.candidates[0].username, "");
        assert_eq!(report.candidates[0].auth, AuthKind::Password);
        assert_eq!(report.candidates[1].host, "10.1.0.2");
        assert_eq!(report.candidates[1].name, "10.1.0.2", "缺失 session.label 时回退 host");
        assert_eq!(report.candidates[1].port, 2222, "session.port 支持字符串数字");
        assert_eq!(report.candidates[2].host, "10.1.0.3", "session.target 优先于其它 host 别名");
        assert_eq!(report.candidates[2].name, "target-wins");
        assert_eq!(report.skipped_protocol, 0);
        let joined = report.warnings.join("\n");
        assert!(!joined.contains("未知字段"), "前缀已知字段不应报未知字段：{joined}");
    }

    #[test]
    fn r10_parse_prefixed_protocol_filters_non_ssh_case_insensitive() {
        let json = r#"[
            {"session.target":"10.2.0.1","session.protocol":"Shell","session.label":"shell-one"},
            {"session.target":"10.2.0.2","session.protocol":"shell","session.label":"shell-two"},
            {"session.target":"10.2.0.3","session.protocol":"ssh","session.label":"lower","session.port":22},
            {"session.target":"10.2.0.4","session.label":"no-protocol","session.port":22},
            {"session.target":"10.2.0.5","session.protocol":"SSH","session.label":"upper","session.port":22}
        ]"#;
        let report = parse_windterm_sessions_report(json);
        let names: Vec<&str> = report.candidates.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["lower", "no-protocol", "upper"], "warnings={:?}", report.warnings);
        assert_eq!(report.skipped_protocol, 2);
        let joined = report.warnings.join("\n");
        assert!(
            !joined.contains("shell-one") && !joined.contains("shell-two"),
            "Shell 会话不应产生警告：{joined}"
        );
        assert!(!joined.contains("协议"), "非 SSH 跳过不应产生重复协议警告：{joined}");
        // 兼容旧 API：只返回候选与警告。
        let (cands, warnings) = parse_windterm_sessions(json);
        assert_eq!(cands.len(), 3);
        assert!(!warnings.join("\n").contains("Shell"));
    }

    #[test]
    fn r10_parse_prefixed_ssh_credentials_mapping() {
        let json = r#"[
            {
                "session.target": "10.3.0.1",
                "session.port": 22,
                "session.label": "key1",
                "session.protocol": "SSH",
                "ssh.username": "alice",
                "ssh.authType": "publickey",
                "ssh.privateKey": "/Users/alice/.ssh/id_ed25519",
                "ssh.verifyServerFingerprint": true
            },
            {
                "session.target": "10.3.0.2",
                "session.port": 22,
                "session.label": "key2",
                "session.protocol": "SSH",
                "ssh.user": "bob",
                "ssh.authType": "key_or_password",
                "ssh.privateKeyPath": "~/.ssh/id_rsa"
            },
            {
                "session.target": "10.3.0.3",
                "session.port": 22,
                "session.label": "pw",
                "session.protocol": "SSH",
                "ssh.user": "carol",
                "ssh.authType": "password"
            },
            {
                "session.target": "10.3.0.4",
                "session.port": 22,
                "session.label": "key4",
                "session.protocol": "SSH",
                "ssh.user": "dave",
                "ssh.authType": "key",
                "ssh.identityFile": "/keys/id_ecdsa"
            }
        ]"#;
        let (cands, warnings) = parse_windterm_sessions(json);
        assert_eq!(cands.len(), 4, "warnings={warnings:?}");
        assert_eq!(cands[0].username, "alice");
        assert_eq!(cands[0].auth, AuthKind::Key);
        assert_eq!(cands[0].private_key_path.as_deref(), Some("/Users/alice/.ssh/id_ed25519"));
        assert_eq!(cands[1].username, "bob");
        assert_eq!(cands[1].auth, AuthKind::KeyOrPassword);
        assert_eq!(cands[1].private_key_path.as_deref(), Some("~/.ssh/id_rsa"));
        assert_eq!(cands[2].username, "carol");
        assert_eq!(cands[2].auth, AuthKind::Password);
        assert_eq!(cands[2].private_key_path, None);
        assert_eq!(cands[3].username, "dave");
        assert_eq!(cands[3].auth, AuthKind::Key);
        assert_eq!(cands[3].private_key_path.as_deref(), Some("/keys/id_ecdsa"));
        let joined = warnings.join("\n");
        assert!(!joined.contains("未知字段"), "ssh.* 已知前缀字段不应报未知：{joined}");
        assert!(!joined.contains("缺少用户名"), "已映射 ssh.user 不应告警缺少用户名：{joined}");
        assert!(!joined.contains("缺少认证方式"), "已映射 ssh.authType 不应告警缺少认证：{joined}");
    }

    #[test]
    fn r10_parse_prefixed_52_session_fixture_imports_45_with_7_shell_skipped() {
        let mut sessions = Vec::new();
        for i in 0..45 {
            sessions.push(serde_json::json!({
                "session.uuid": format!("uuid-ssh-{i}"),
                "session.label": format!("ssh-{i}"),
                "session.target": format!("10.119.10.{}", i + 1),
                "session.port": 22,
                "session.protocol": "SSH",
                "session.description": "imported from windterm",
                "session.group": "default",
                "ssh.verifyServerFingerprint": false
            }));
        }
        for i in 0..7 {
            sessions.push(serde_json::json!({
                "session.uuid": format!("uuid-shell-{i}"),
                "session.label": format!("shell-{i}"),
                "session.target": format!("localhost-shell-{i}"),
                "session.port": 22,
                "session.protocol": if i % 2 == 0 { "Shell" } else { "shell" },
                "session.description": "local shell",
                "session.group": "local",
                "ssh.verifyServerFingerprint": false
            }));
        }
        let json = serde_json::to_string(&sessions).unwrap();
        let report = parse_windterm_sessions_report(&json);
        assert_eq!(report.candidates.len(), 45, "warnings={:?}", report.warnings);
        assert_eq!(report.skipped_protocol, 7);
        assert_eq!(report.skipped_duplicates, 0);
        assert!(report.warnings.iter().all(|w| !w.contains("未知字段")), "{:?}", report.warnings);
        assert!(report.candidates.iter().all(|c| c.username.is_empty() && c.auth == AuthKind::Password));
        assert_eq!(report.candidates[0].name, "ssh-0");
        assert_eq!(report.candidates[0].host, "10.119.10.1");

        let mut cfg = AppConfig::default();
        let mut summary = import_into_config(&mut cfg, &report.candidates);
        summary.skipped_protocol += report.skipped_protocol;
        assert_eq!(summary.added, 45);
        assert_eq!(summary.skipped_existing, 0);
        assert_eq!(summary.skipped_duplicates, 0);
        assert_eq!(summary.skipped_protocol, 7);
        let line = summary.summary_line();
        assert!(line.contains("新增 45 台主机"), "{line}");
        assert!(line.contains("跳过已存在/重复 0 台"), "{line}");
        assert!(line.contains("跳过非 SSH 协议 7 台"), "{line}");
        assert_eq!(cfg.hosts.len(), 45);
    }

    #[test]
    fn r10_parse_prefixed_52_session_fixture_with_5_duplicate_groups_counts_6() {
        let mut sessions = Vec::new();
        let dup_groups: &[(&str, usize)] = &[
            ("10.119.2.37", 2),
            ("10.119.2.140", 3),
            ("10.119.2.163", 2),
            ("10.119.6.186", 2),
            ("10.119.15.165", 2),
        ];
        let mut seq = 0usize;
        for (host, count) in dup_groups {
            for i in 0..*count {
                sessions.push(serde_json::json!({
                    "session.uuid": format!("uuid-dup-{seq}"),
                    "session.label": format!("{host}-label-{i}"),
                    "session.target": host,
                    "session.port": 22,
                    "session.protocol": "SSH",
                    "session.description": "imported from windterm",
                    "session.group": "default",
                    "ssh.verifyServerFingerprint": false
                }));
                seq += 1;
            }
        }
        for i in 0..34 {
            sessions.push(serde_json::json!({
                "session.uuid": format!("uuid-single-{i}"),
                "session.label": format!("single-{i}"),
                "session.target": format!("10.119.10.{}", i + 1),
                "session.port": 22,
                "session.protocol": "SSH",
                "session.description": "imported from windterm",
                "session.group": "default",
                "ssh.verifyServerFingerprint": false
            }));
        }
        for i in 0..7 {
            sessions.push(serde_json::json!({
                "session.uuid": format!("uuid-shell-{i}"),
                "session.label": format!("shell-{i}"),
                "session.target": format!("localhost-shell-{i}"),
                "session.port": 22,
                "session.protocol": if i % 2 == 0 { "Shell" } else { "shell" },
                "session.description": "local shell",
                "session.group": "local",
                "ssh.verifyServerFingerprint": false
            }));
        }
        assert_eq!(sessions.len(), 52, "45 SSH（含 6 条重复）+ 7 Shell");
        let json = serde_json::to_string(&sessions).unwrap();
        let report = parse_windterm_sessions_report(&json);
        assert_eq!(report.candidates.len(), 39, "warnings={:?}", report.warnings);
        assert_eq!(report.skipped_duplicates, 6);
        assert_eq!(report.skipped_protocol, 7);
        assert_eq!(
            report.warnings.iter().filter(|w| w.contains("跳过重复会话")).count(),
            6,
            "warnings={:?}",
            report.warnings
        );
        let unique_hosts: HashSet<&str> = report.candidates.iter().map(|c| c.host.as_str()).collect();
        assert_eq!(unique_hosts.len(), 39);
        assert!(unique_hosts.contains("10.119.2.37"));
        assert!(unique_hosts.contains("10.119.2.140"));
        assert!(unique_hosts.contains("10.119.15.165"));
        assert!(unique_hosts.contains("10.119.10.34"));

        let mut cfg = AppConfig::default();
        let mut summary = import_into_config(&mut cfg, &report.candidates);
        summary.skipped_protocol += report.skipped_protocol;
        summary.skipped_duplicates += report.skipped_duplicates;
        assert_eq!(summary.added, 39);
        assert_eq!(summary.skipped_existing, 0);
        assert_eq!(summary.skipped_duplicates, 6);
        assert_eq!(summary.skipped_protocol, 7);
        assert_eq!(summary.skipped_invalid, 0);
        assert_eq!(summary.skipped_sensitive, 0);
        assert!(cfg.groups.contains_key("default"), "WindTerm session.group 应成为组");
        assert!(cfg.hosts.iter().all(|h| h.group == "default"), "主机应保留导入组名");
        let line = summary.summary_line();
        assert!(line.contains("新增 39 台主机"), "{line}");
        assert!(line.contains("跳过已存在/重复 6 台"), "{line}");
        assert!(line.contains("跳过非 SSH 协议 7 台"), "{line}");
        assert_eq!(cfg.hosts.len(), 39);
    }

    #[test]
    fn r10_import_into_config_generates_ids_dedupes_and_preserves_existing() {
        let mut cfg = AppConfig::default();
        let mut existing = HostConfig::new("existing-id", "existing", "10.0.0.1");
        existing.port = 22;
        existing.username = "root".into();
        cfg.hosts.push(existing);
        let json = r#"[
            {"name":"dup-existing","host":"10.0.0.1","port":22,"userName":"root","authentication":"password"},
            {"name":"new1","host":"10.0.0.2","port":2200,"userName":"u1","authentication":"key","privateKey":"/k1"},
            {"name":"new1-dup","host":"10.0.0.2","port":2200,"userName":"u1","authentication":"password"},
            {"name":"new2","host":"10.0.0.3","port":22,"userName":"u2","authentication":"password"}
        ]"#;
        let report = parse_windterm_sessions_report(json);
        let cands = report.candidates;
        assert_eq!(cands.len(), 3, "解析阶段已去重候选");
        assert_eq!(report.skipped_duplicates, 1, "解析阶段去重计入 skipped_duplicates");
        let summary = import_into_config(&mut cfg, &cands);
        assert_eq!(summary.added, 2);
        assert_eq!(summary.skipped_existing, 1);
        assert_eq!(summary.skipped_duplicates, 0, "解析阶段已移除重复，导入阶段不重复计数");
        assert_eq!(cfg.hosts.len(), 3);
        // 原有主机 id/字段不被覆盖。
        assert_eq!(cfg.hosts[0].id, "existing-id");
        assert_eq!(cfg.hosts[0].name, "existing");
        assert_eq!(cfg.hosts[0].host, "10.0.0.1");
        // 新主机获得互不冲突的新 id 且不覆盖已有 id。
        let new_ids: HashSet<&str> = cfg.hosts[1..].iter().map(|h| h.id.as_str()).collect();
        assert_eq!(new_ids.len(), 2);
        assert!(!new_ids.contains("existing-id"));
        let new1 = cfg.hosts.iter().find(|h| h.name == "new1").unwrap();
        assert_eq!(new1.host, "10.0.0.2");
        assert_eq!(new1.port, 2200);
        assert_eq!(new1.username, "u1");
        assert_eq!(new1.auth, AuthKind::Key);
        assert_eq!(new1.private_key_path.as_deref(), Some("/k1"));
        // 同一批候选重复（未经 parse 去重时）也会跳过。
        let mut cfg2 = AppConfig::default();
        let cand = HostCandidate {
            name: "x".into(),
            host: "h".into(),
            port: 22,
            username: "u".into(),
            auth: AuthKind::Password,
            private_key_path: None,
            group: "Prod".into(),
            skipped_sensitive_fields: 1,
        };
        let summary2 = import_into_config(&mut cfg2, vec![cand.clone(), cand.clone()]);
        assert_eq!(summary2.added, 1);
        assert_eq!(summary2.skipped_duplicates, 1);
        assert_eq!(summary2.skipped_sensitive, 2);
        // 非法候选（空 host）跳过。
        let invalid = HostCandidate { host: "  ".into(), ..cand };
        let summary3 = import_into_config(&mut cfg2, vec![invalid]);
        assert_eq!(summary3.skipped_invalid, 1);
        assert!(summary3.summary_line().contains("跳过无效"));
    }
}
