//! 加密配置导出/导入（R7，§7.3）。
//!
//! 容器格式 `WTEX1`：
//! * magic/版本 `WTEX1`；
//! * Argon2id 参数（m/t/p，上限 m≤256MiB、t≤10、p≤4 防 DoS）+ salt；
//! * ChaCha20-Poly1305 nonce + 密文；
//! * 内层 JSON [`ExportPayload`] 仅在已解锁内存中组装，凭据明文只存在于外层 AEAD 内，
//!   不落明文临时文件。
//!
//! 合并策略见 [`plan_merge`]；多文件原子提交见 [`atomic_commit`]。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use rand::Rng;
use serde::{Deserialize, Serialize};

use crate::config::{set_secure_permissions, AppConfig};
use crate::forward::PortForwardRule;
use crate::vault::{Credential, KEY_LEN, NONCE_LEN, SALT_LEN};

/// 导出容器 magic/版本前缀。
pub const EXPORT_MAGIC: &[u8; 5] = b"WTEX1";
/// 导出包格式版本（内层 `format_version`）。
pub const EXPORT_FORMAT_VERSION: u32 = 1;
/// 输入/导入包大小上限（16 MiB）。
pub const MAX_EXPORT_SIZE: usize = 16 * 1024 * 1024;
/// Argon2id 内存上限（KiB，256 MiB）。
pub const MAX_ARGON2_M_COST: u32 = 256 * 1024;
/// Argon2id 迭代次数上限。
pub const MAX_ARGON2_T_COST: u32 = 10;
/// Argon2id 并行度上限。
pub const MAX_ARGON2_P_COST: u32 = 4;

const HEAD_LEN: usize = 5 + 4 + 4 + 4 + SALT_LEN + NONCE_LEN;

/// 导出包中的一条凭据（id 即 vault 的 key；保留全部 id 供合并/引用映射）。
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportedCredential {
    pub id: String,
    pub credential: Credential,
}

impl std::fmt::Debug for ExportedCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // 绝不打印密码/口令明文。
        f.debug_struct("ExportedCredential")
            .field("id", &self.id)
            .field("name", &self.credential.name)
            .field("username", &self.credential.username)
            .field("has_password", &self.credential.password.is_some())
            .field("has_key_passphrase", &self.credential.key_passphrase.is_some())
            .finish()
    }
}

/// 导出包内层明文结构。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportPayload {
    pub format_version: u32,
    #[serde(default)]
    pub config: AppConfig,
    #[serde(default)]
    pub credentials: Vec<ExportedCredential>,
    #[serde(default)]
    pub forwards: Vec<PortForwardRule>,
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut buf = [0u8; N];
    rand::rng().fill_bytes(&mut buf);
    buf
}

/// 使用指定 Argon2id 参数加密导出载荷（默认导出使用 vault 的默认参数）。
pub fn encrypt_payload_with_params(
    payload: &ExportPayload,
    password: &str,
    m_cost: u32,
    t_cost: u32,
    p_cost: u32,
) -> Result<Vec<u8>> {
    if password.is_empty() {
        bail!("导出密码不能为空");
    }
    if m_cost == 0 || m_cost > MAX_ARGON2_M_COST {
        bail!("Argon2 参数超过上限：m_cost 必须在 1..={MAX_ARGON2_M_COST} KiB");
    }
    if t_cost == 0 || t_cost > MAX_ARGON2_T_COST {
        bail!("Argon2 参数超过上限：t_cost 必须在 1..={MAX_ARGON2_T_COST}");
    }
    if p_cost == 0 || p_cost > MAX_ARGON2_P_COST {
        bail!("Argon2 参数超过上限：p_cost 必须在 1..={MAX_ARGON2_P_COST}");
    }
    let params =
        Params::new(m_cost, t_cost, p_cost, Some(KEY_LEN)).map_err(|e| anyhow!("Argon2 参数非法: {e}"))?;
    let salt = random_bytes::<SALT_LEN>();
    let nonce = random_bytes::<NONCE_LEN>();
    let argon = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut key = [0u8; KEY_LEN];
    argon
        .hash_password_into(password.as_bytes(), &salt, &mut key)
        .map_err(|e| anyhow!("Argon2id 派生密钥失败: {e}"))?;
    let plain = serde_json::to_vec(payload).context("序列化导出内容失败")?;
    let cipher = ChaCha20Poly1305::new(&Key::from(key));
    let ciphertext =
        cipher.encrypt(&Nonce::from(nonce), plain.as_slice()).map_err(|_| anyhow!("加密导出内容失败"))?;
    let mut out = Vec::with_capacity(HEAD_LEN + ciphertext.len());
    out.extend_from_slice(EXPORT_MAGIC);
    out.extend_from_slice(&m_cost.to_le_bytes());
    out.extend_from_slice(&t_cost.to_le_bytes());
    out.extend_from_slice(&p_cost.to_le_bytes());
    out.extend_from_slice(&salt);
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// 使用默认 Argon2id 参数加密导出载荷。
pub fn encrypt_payload(payload: &ExportPayload, password: &str) -> Result<Vec<u8>> {
    encrypt_payload_with_params(
        payload,
        password,
        crate::vault::DEFAULT_M_COST,
        crate::vault::DEFAULT_T_COST,
        crate::vault::DEFAULT_P_COST,
    )
}

/// 解密导出容器；限制包大小与 Argon2 参数上限，任何失败都返回中文错误。
pub fn decrypt_payload(bytes: &[u8], password: &str) -> Result<ExportPayload> {
    if bytes.len() > MAX_EXPORT_SIZE {
        bail!("导出包过大（超过 16 MiB）");
    }
    if bytes.len() < HEAD_LEN {
        bail!("导出包损坏或长度不足");
    }
    if &bytes[..5] != EXPORT_MAGIC {
        bail!("不是有效的 wtui 导出包（WTEX1 标识不匹配）");
    }
    let m_cost = u32::from_le_bytes(bytes[5..9].try_into().unwrap());
    let t_cost = u32::from_le_bytes(bytes[9..13].try_into().unwrap());
    let p_cost = u32::from_le_bytes(bytes[13..17].try_into().unwrap());
    if m_cost == 0 || m_cost > MAX_ARGON2_M_COST {
        bail!("导出包 Argon2 参数超过上限：m_cost={m_cost} KiB（上限 {MAX_ARGON2_M_COST}）");
    }
    if t_cost == 0 || t_cost > MAX_ARGON2_T_COST {
        bail!("导出包 Argon2 参数超过上限：t_cost={t_cost}（上限 {MAX_ARGON2_T_COST}）");
    }
    if p_cost == 0 || p_cost > MAX_ARGON2_P_COST {
        bail!("导出包 Argon2 参数超过上限：p_cost={p_cost}（上限 {MAX_ARGON2_P_COST}）");
    }
    if password.is_empty() {
        bail!("导出密码不能为空");
    }
    let mut salt = [0u8; SALT_LEN];
    salt.copy_from_slice(&bytes[17..17 + SALT_LEN]);
    let mut nonce = [0u8; NONCE_LEN];
    nonce.copy_from_slice(&bytes[17 + SALT_LEN..HEAD_LEN]);
    let ciphertext = &bytes[HEAD_LEN..];
    let params = Params::new(m_cost, t_cost, p_cost, Some(KEY_LEN))
        .map_err(|e| anyhow!("导出包 Argon2 参数非法: {e}"))?;
    let argon = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut key = [0u8; KEY_LEN];
    argon
        .hash_password_into(password.as_bytes(), &salt, &mut key)
        .map_err(|e| anyhow!("Argon2id 派生密钥失败: {e}"))?;
    let cipher = ChaCha20Poly1305::new(&Key::from(key));
    let plain = cipher
        .decrypt(&Nonce::from(nonce), ciphertext)
        .map_err(|_| anyhow!("导出密码错误或导出包已损坏，无法解密"))?;
    let payload: ExportPayload =
        serde_json::from_slice(&plain).map_err(|_| anyhow!("导出包内容解析失败（数据损坏）"))?;
    if payload.format_version != EXPORT_FORMAT_VERSION {
        bail!("不支持的导出包格式版本：{}", payload.format_version);
    }
    Ok(payload)
}

/// 组装导出载荷（凭据仅在已解锁内存中传入；本函数不落盘）。
pub fn build_payload(
    config: AppConfig,
    credentials: Vec<(String, Credential)>,
    forwards: Vec<PortForwardRule>,
) -> ExportPayload {
    ExportPayload {
        format_version: EXPORT_FORMAT_VERSION,
        config,
        credentials: credentials
            .into_iter()
            .map(|(id, credential)| ExportedCredential { id, credential })
            .collect(),
        forwards,
    }
}

/// 原子写出加密导出包（0600；临时文件 fsync 后 rename；失败清理临时文件）。
pub fn write_export_file(path: &Path, payload: &ExportPayload, password: &str) -> Result<()> {
    let bytes = encrypt_payload(payload, password)?;
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("创建导出目录失败: {}", parent.display()))?;
        }
    }
    let tmp = temp_path(path);
    let result = (|| -> Result<()> {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp).with_context(|| format!("写入导出文件失败: {}", tmp.display()))?;
        file.write_all(&bytes).with_context(|| format!("写入导出文件失败: {}", tmp.display()))?;
        file.sync_all().with_context(|| format!("同步导出文件失败: {}", tmp.display()))?;
        drop(file);
        set_secure_permissions(&tmp)?;
        if path.exists() {
            let bak = backup_path(path);
            std::fs::copy(path, &bak).with_context(|| format!("备份导出文件失败: {}", bak.display()))?;
            set_secure_permissions(&bak)?;
        }
        std::fs::rename(&tmp, path).with_context(|| format!("保存导出文件失败: {}", path.display()))?;
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                if let Ok(dir) = std::fs::File::open(parent) {
                    let _ = dir.sync_all();
                }
            }
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// 读取并解密导出包（先检查大小上限 ≤16 MiB）。
pub fn read_export_file(path: &Path, password: &str) -> Result<ExportPayload> {
    let meta = std::fs::metadata(path).with_context(|| format!("读取导出包失败: {}", path.display()))?;
    if meta.len() > MAX_EXPORT_SIZE as u64 {
        bail!("导出包过大（超过 16 MiB）");
    }
    let bytes = std::fs::read(path).with_context(|| format!("读取导出包失败: {}", path.display()))?;
    if bytes.len() > MAX_EXPORT_SIZE {
        bail!("导出包过大（超过 16 MiB）");
    }
    decrypt_payload(&bytes, password)
}

fn temp_path(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "export.wtex".to_string());
    path.with_file_name(format!("{name}.tmp"))
}

/// 备份路径：`<原文件名>.bak`（如 `config.toml.bak`、`vault.bin.bak`、`forwards.toml.bak`）。
pub fn backup_path(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "file".to_string());
    path.with_file_name(format!("{name}.bak"))
}

/// 多文件原子提交：写临时文件 0600 + fsync → 现有文件复制为 `.bak`（0600，不存在跳过）
/// → 逐个原子 rename；失败回滚已替换文件并清理临时文件。
pub fn atomic_commit(files: &[(PathBuf, Vec<u8>)]) -> Result<()> {
    atomic_commit_impl(files, None)
}

/// 带故障注入的原子提交（测试回滚用：`fail_rename_at` 模拟第 N 个 rename 失败）。
#[doc(hidden)]
pub fn atomic_commit_with_fault(files: &[(PathBuf, Vec<u8>)], fail_rename_at: Option<usize>) -> Result<()> {
    atomic_commit_impl(files, fail_rename_at)
}

fn cleanup_temps(temps: &[PathBuf]) {
    for t in temps {
        let _ = std::fs::remove_file(t);
    }
}

fn atomic_commit_impl(files: &[(PathBuf, Vec<u8>)], fail_rename_at: Option<usize>) -> Result<()> {
    if files.is_empty() {
        return Ok(());
    }
    let mut temps: Vec<PathBuf> = Vec::with_capacity(files.len());
    // 1) 写临时文件 0600 + fsync。
    for (path, bytes) in files {
        let tmp = temp_path(path);
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                if let Err(e) = std::fs::create_dir_all(parent) {
                    cleanup_temps(&temps);
                    let _ = std::fs::remove_file(&tmp);
                    bail!("创建目录失败 {}: {e}", parent.display());
                }
            }
        }
        let res = (|| -> Result<()> {
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut file = opts.open(&tmp).with_context(|| format!("写入临时文件失败: {}", tmp.display()))?;
            file.write_all(bytes).with_context(|| format!("写入临时文件失败: {}", tmp.display()))?;
            file.sync_all().with_context(|| format!("同步临时文件失败: {}", tmp.display()))?;
            drop(file);
            set_secure_permissions(&tmp)?;
            Ok(())
        })();
        if let Err(e) = res {
            cleanup_temps(&temps);
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        temps.push(tmp);
    }
    let mut had_backup: Vec<bool> = Vec::with_capacity(files.len());
    // 2) 现有文件复制为 .bak（0600，不存在跳过）。
    for (path, _) in files {
        if path.exists() {
            let bak = backup_path(path);
            let res = (|| -> Result<()> {
                std::fs::copy(path, &bak).with_context(|| format!("备份文件失败: {}", bak.display()))?;
                set_secure_permissions(&bak)?;
                Ok(())
            })();
            if let Err(e) = res {
                cleanup_temps(&temps);
                return Err(e);
            }
            had_backup.push(true);
        } else {
            had_backup.push(false);
        }
    }
    // 3) 逐个原子 rename；失败回滚已替换文件并清理剩余临时文件。
    let mut renamed: Vec<usize> = Vec::new();
    for (i, (path, _)) in files.iter().enumerate() {
        if fail_rename_at == Some(i) {
            rollback(files, &had_backup, &renamed);
            cleanup_temps(&temps[i..]);
            bail!("提交文件失败（模拟）：{}", path.display());
        }
        if let Err(e) = std::fs::rename(&temps[i], path) {
            rollback(files, &had_backup, &renamed);
            cleanup_temps(&temps[i..]);
            return Err(anyhow!("提交文件失败 {}: {e}", path.display()));
        }
        renamed.push(i);
    }
    // fsync 目录（尽力而为）。
    let mut dirs: BTreeSet<PathBuf> = BTreeSet::new();
    for (path, _) in files {
        if let Some(parent) = path.parent() {
            dirs.insert(if parent.as_os_str().is_empty() {
                PathBuf::from(".")
            } else {
                parent.to_path_buf()
            });
        }
    }
    for dir in dirs {
        if let Ok(f) = std::fs::File::open(&dir) {
            let _ = f.sync_all();
        }
    }
    Ok(())
}

fn rollback(files: &[(PathBuf, Vec<u8>)], had_backup: &[bool], renamed: &[usize]) {
    for &i in renamed.iter().rev() {
        let path = &files[i].0;
        if had_backup[i] {
            let bak = backup_path(path);
            let _ = std::fs::copy(&bak, path);
            let _ = set_secure_permissions(path);
        } else {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// 重命名后的凭据记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenamedCredential {
    pub id: String,
    pub old_name: String,
    pub new_name: String,
}

/// 导入合并汇总（用于确认框展示）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MergeSummary {
    pub credentials_added: usize,
    pub credentials_overwritten: usize,
    pub credentials_renamed: Vec<RenamedCredential>,
    pub hosts_added: usize,
    pub hosts_overwritten: usize,
    /// 悬空凭据引用清理报告。
    pub host_refs_cleared: Vec<String>,
    /// 无效/循环 proxy_jump 清理报告。
    pub proxy_jumps_cleared: Vec<String>,
    pub forwards_added: usize,
    pub forwards_overwritten: usize,
    pub forwards_skipped: Vec<String>,
    pub known_hosts_added: usize,
    pub known_hosts_overwritten: usize,
    /// general 被覆盖的字段名。
    pub general_changes: Vec<String>,
    /// 其中与安全相关的字段名。
    pub security_changes: Vec<String>,
    pub keybindings_count: usize,
    pub snippets_count: usize,
}

impl MergeSummary {
    /// 确认框使用的多行中文汇总文本。
    pub fn confirm_text(&self) -> String {
        let mut lines = Vec::new();
        lines.push("导入配置汇总：".to_string());
        lines.push(format!(
            "凭据：新增 {}，覆盖 {}，重命名 {}",
            self.credentials_added,
            self.credentials_overwritten,
            self.credentials_renamed.len()
        ));
        for r in &self.credentials_renamed {
            lines.push(format!("  - {}：{} → {}", r.id, r.old_name, r.new_name));
        }
        lines.push(format!("主机：新增 {}，覆盖 {}", self.hosts_added, self.hosts_overwritten));
        if !self.host_refs_cleared.is_empty() {
            lines.push(format!(
                "悬空引用清理（{}）：{}",
                self.host_refs_cleared.len(),
                self.host_refs_cleared.join("；")
            ));
        }
        if !self.proxy_jumps_cleared.is_empty() {
            lines.push(format!(
                "proxy_jump 清理（{}）：{}",
                self.proxy_jumps_cleared.len(),
                self.proxy_jumps_cleared.join("；")
            ));
        }
        lines.push(format!(
            "转发规则：新增 {}，覆盖 {}，跳过 {}",
            self.forwards_added,
            self.forwards_overwritten,
            self.forwards_skipped.len()
        ));
        for s in &self.forwards_skipped {
            lines.push(format!("  - 跳过：{s}"));
        }
        lines.push(format!(
            "known_hosts：新增 {}，覆盖 {}",
            self.known_hosts_added, self.known_hosts_overwritten
        ));
        if self.general_changes.is_empty() {
            lines.push("general：无字段变化".to_string());
        } else {
            lines.push(format!("general 覆盖字段：{}", self.general_changes.join(", ")));
        }
        if !self.security_changes.is_empty() {
            lines.push(format!("安全相关字段变化：{}", self.security_changes.join(", ")));
        }
        lines.push(format!(
            "keybindings：整体替换（{} 条）；snippets：整体替换（{} 条）",
            self.keybindings_count, self.snippets_count
        ));
        lines.push("确认后将原子写入配置/凭据库/转发规则（旧文件备份为 .bak）。".to_string());
        lines.join("\n")
    }
}

/// 合并计划（尚未提交）。
#[derive(Debug, Clone)]
pub struct MergePlan {
    pub config: AppConfig,
    /// 合并后的完整凭据表（id → 凭据）；仅当 `credentials_changed` 时写回 vault。
    pub credentials: BTreeMap<String, Credential>,
    pub credentials_changed: bool,
    pub forwards: Vec<PortForwardRule>,
}

const SECURITY_FIELDS: &[&str] = &[
    "password_prompt_pattern",
    "ssh_proxy",
    "ssh_proxy_auth_ref",
    "auto_reconnect",
    "auto_reconnect_max_attempts",
    "keepalive_interval_secs",
    "keepalive_max_misses",
    "connect_timeout_secs",
    "send_scrollback_to_remote",
    "download_dir",
    "vault_auto_lock_secs",
];

fn changed_general_fields(
    old: &crate::config::GeneralConfig,
    new: &crate::config::GeneralConfig,
) -> Vec<&'static str> {
    let mut out = Vec::new();
    if old.sidebar_visible != new.sidebar_visible {
        out.push("sidebar_visible");
    }
    if old.sidebar_width != new.sidebar_width {
        out.push("sidebar_width");
    }
    if old.download_dir != new.download_dir {
        out.push("download_dir");
    }
    if old.password_prompt_pattern != new.password_prompt_pattern {
        out.push("password_prompt_pattern");
    }
    if old.show_hidden_files != new.show_hidden_files {
        out.push("show_hidden_files");
    }
    if old.scrolling_history != new.scrolling_history {
        out.push("scrolling_history");
    }
    if old.scrollback_keys != new.scrollback_keys {
        out.push("scrollback_keys");
    }
    if old.scroll_line_keys != new.scroll_line_keys {
        out.push("scroll_line_keys");
    }
    if old.send_scrollback_to_remote != new.send_scrollback_to_remote {
        out.push("send_scrollback_to_remote");
    }
    if old.keepalive_interval_secs != new.keepalive_interval_secs {
        out.push("keepalive_interval_secs");
    }
    if old.keepalive_max_misses != new.keepalive_max_misses {
        out.push("keepalive_max_misses");
    }
    if old.connect_timeout_secs != new.connect_timeout_secs {
        out.push("connect_timeout_secs");
    }
    if old.ssh_proxy != new.ssh_proxy {
        out.push("ssh_proxy");
    }
    if old.ssh_proxy_auth_ref != new.ssh_proxy_auth_ref {
        out.push("ssh_proxy_auth_ref");
    }
    if old.auto_reconnect != new.auto_reconnect {
        out.push("auto_reconnect");
    }
    if old.auto_reconnect_max_attempts != new.auto_reconnect_max_attempts {
        out.push("auto_reconnect_max_attempts");
    }
    if old.session_bar != new.session_bar {
        out.push("session_bar");
    }
    if old.wheel_scroll_lines != new.wheel_scroll_lines {
        out.push("wheel_scroll_lines");
    }
    if old.wheel_gesture_quiet_ms != new.wheel_gesture_quiet_ms {
        out.push("wheel_gesture_quiet_ms");
    }
    if old.bell_enabled != new.bell_enabled {
        out.push("bell_enabled");
    }
    if old.host_sort != new.host_sort {
        out.push("host_sort");
    }
    if old.vault_auto_lock_secs != new.vault_auto_lock_secs {
        out.push("vault_auto_lock_secs");
    }
    if old.theme != new.theme {
        out.push("theme");
    }
    if old.key_bar != new.key_bar {
        out.push("key_bar");
    }
    if old.workspace_bar != new.workspace_bar {
        out.push("workspace_bar");
    }
    if old.sidebar_group_mode != new.sidebar_group_mode {
        out.push("sidebar_group_mode");
    }
    if old.sftp_visible != new.sftp_visible {
        out.push("sftp_visible");
    }
    if old.term != new.term {
        out.push("term");
    }
    if old.color_mode != new.color_mode {
        out.push("color_mode");
    }
    if old.persist_scrollback_lines != new.persist_scrollback_lines {
        out.push("persist_scrollback_lines");
    }
    if old.restore_workspace != new.restore_workspace {
        out.push("restore_workspace");
    }
    if old.restore_auto_connect != new.restore_auto_connect {
        out.push("restore_auto_connect");
    }
    if old.window_mod_key != new.window_mod_key {
        out.push("window_mod_key");
    }
    if old.window_mod_in_terminal != new.window_mod_in_terminal {
        out.push("window_mod_in_terminal");
    }
    out
}

/// 按 §7.3 合并导出包到本地配置/凭据/转发规则，返回合并计划与汇总。
///
/// * credentials 按 id 新增/覆盖，不同 id 同名重命名为 `原名 (imported N)`（id 不变）；
/// * hosts 按 id 新增/覆盖，校验凭据引用、proxy_jump 存在且无环、proxy_url 合法；
/// * forwards 按 rule id 新增/覆盖，host_id 缺失跳过并报告；
/// * general 逐字段覆盖并记录安全相关字段；known_hosts 按键合并且冲突以导入为准；
/// * keybindings/snippets 整体替换。
pub fn plan_merge(
    local_config: &AppConfig,
    local_credentials: &BTreeMap<String, Credential>,
    local_forwards: &[PortForwardRule],
    payload: &ExportPayload,
) -> std::result::Result<(MergePlan, MergeSummary), String> {
    if payload.format_version != EXPORT_FORMAT_VERSION {
        return Err(format!("不支持的导出包格式版本：{}", payload.format_version));
    }
    let mut summary = MergeSummary::default();

    // ---- 1) 凭据合并 ------------------------------------------------------
    let mut merged_creds: BTreeMap<String, Credential> = local_credentials.clone();
    let mut imported_ids: Vec<String> = Vec::new();
    let existing_ids: BTreeSet<String> = local_credentials.keys().cloned().collect();
    for ec in &payload.credentials {
        if ec.id.trim().is_empty() {
            return Err("导出包中的凭据 id 不能为空".to_string());
        }
        if existing_ids.contains(&ec.id) || imported_ids.contains(&ec.id) {
            summary.credentials_overwritten += 1;
        } else {
            summary.credentials_added += 1;
        }
        if !imported_ids.contains(&ec.id) {
            imported_ids.push(ec.id.clone());
        }
        let mut cred = ec.credential.clone();
        cred.name = cred.name.trim().to_string();
        if cred.name.is_empty() {
            cred.name = ec.id.clone();
        }
        merged_creds.insert(ec.id.clone(), cred);
    }
    // 名称唯一：导入条目与不同 id 的现有（本地）条目或先前已处理的导入条目同名时，
    // 重命名为 `原名 (imported N)`（N 最小可用），id 保持不变。
    let mut assigned_names: BTreeSet<String> = BTreeSet::new();
    let local_name_conflict = |id: &str, name: &str| -> bool {
        local_credentials.iter().any(|(lid, cred)| lid != id && cred.name.trim() == name)
    };
    for id in &imported_ids {
        let Some(entry) = merged_creds.get(id) else { continue };
        let desired = entry.name.trim().to_string();
        if !assigned_names.contains(&desired) && !local_name_conflict(id, &desired) {
            assigned_names.insert(desired);
            continue;
        }
        let mut n = 1usize;
        let candidate = loop {
            let cand = format!("{desired} (imported {n})");
            if !assigned_names.contains(&cand) && !local_name_conflict(id, &cand) {
                break cand;
            }
            n += 1;
        };
        assigned_names.insert(candidate.clone());
        if let Some(entry) = merged_creds.get_mut(id) {
            entry.name = candidate.clone();
        }
        summary.credentials_renamed.push(RenamedCredential {
            id: id.clone(),
            old_name: desired,
            new_name: candidate,
        });
    }

    // ---- 2) hosts 合并 ----------------------------------------------------
    let mut hosts = local_config.hosts.clone();
    let mut host_pos: HashMap<String, usize> =
        hosts.iter().enumerate().map(|(i, h)| (h.id.clone(), i)).collect();
    let payload_host_ids: BTreeSet<String> = payload.config.hosts.iter().map(|h| h.id.clone()).collect();
    for imported in &payload.config.hosts {
        if let Some(&pos) = host_pos.get(&imported.id) {
            hosts[pos] = imported.clone();
            summary.hosts_overwritten += 1;
        } else {
            host_pos.insert(imported.id.clone(), hosts.len());
            hosts.push(imported.clone());
            summary.hosts_added += 1;
        }
    }
    // proxy_url 校验（拒绝 userinfo 等），非法直接拒绝导入。
    for imported in &payload.config.hosts {
        if !imported.proxy_url.trim().is_empty() {
            if let Err(e) = crate::proxy::parse_proxy_url(&imported.proxy_url) {
                return Err(format!(
                    "主机 “{}” 的 proxy_url 无效（{}）：{e}",
                    imported.display_name(),
                    imported.proxy_url.trim()
                ));
            }
        }
    }
    // 凭据引用校验（导入主机 + general.ssh_proxy_auth_ref）。
    for host in hosts.iter_mut().filter(|h| payload_host_ids.contains(&h.id)) {
        let display = host.display_name();
        // 兼容调用方内存里仍带旧 credential_ref 的导入载荷（反序列化路径已迁移）。
        let mut refs = host.normalized_credential_refs();
        let mut kept = Vec::new();
        for id in refs.drain(..) {
            if merged_creds.contains_key(&id) {
                if !kept.contains(&id) {
                    kept.push(id);
                }
            } else {
                summary
                    .host_refs_cleared
                    .push(format!("主机 “{display}” 的登录凭证引用 “{id}” 不存在，已清空"));
            }
        }
        host.credential_refs = kept;
        host.credential_ref = None;
        for (field, value) in [
            ("key_passphrase_ref", host.key_passphrase_ref.clone()),
            ("proxy_auth_ref", host.proxy_auth_ref.clone()),
        ] {
            let Some(id) = value.as_deref().map(str::trim) else { continue };
            if id.is_empty() {
                if field == "key_passphrase_ref" {
                    host.key_passphrase_ref = None;
                } else {
                    host.proxy_auth_ref = None;
                }
                continue;
            }
            if !merged_creds.contains_key(id) {
                summary
                    .host_refs_cleared
                    .push(format!("主机 “{display}” 的 {field} 引用 “{id}” 不存在，已清空"));
                if field == "key_passphrase_ref" {
                    host.key_passphrase_ref = None;
                } else {
                    host.proxy_auth_ref = None;
                }
            }
        }
        if host.proxy_jump.as_deref().is_some_and(|s| s.trim().is_empty()) {
            host.proxy_jump = None;
        }
    }
    // proxy_jump 存在且无环（不支持多跳）：清理并报告。
    {
        let id_to_idx: HashMap<String, usize> =
            hosts.iter().enumerate().map(|(i, h)| (h.id.clone(), i)).collect();
        let mut to_clear: Vec<usize> = Vec::new();
        // 自引用与缺失。
        for (i, h) in hosts.iter().enumerate() {
            let Some(jump) = h.proxy_jump.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
                continue;
            };
            if jump == h.id {
                summary
                    .proxy_jumps_cleared
                    .push(format!("主机 “{}” 的 proxy_jump 指向自身（循环），已清空", h.display_name()));
                to_clear.push(i);
            } else if !id_to_idx.contains_key(jump) {
                summary
                    .proxy_jumps_cleared
                    .push(format!("主机 “{}” 的 proxy_jump 引用 “{jump}” 不存在，已清空", h.display_name()));
                to_clear.push(i);
            }
        }
        // 环检测：从每个节点沿 proxy_jump 前进，若回到自身则属于环。
        for i in 0..hosts.len() {
            if to_clear.contains(&i) {
                continue;
            }
            let Some(_) = hosts[i].proxy_jump.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
                continue;
            };
            let mut cur = i;
            let mut steps = 0usize;
            let mut cycle_back = false;
            while steps <= hosts.len() {
                let Some(jump) = hosts[cur].proxy_jump.as_deref().map(str::trim).filter(|s| !s.is_empty())
                else {
                    break;
                };
                let Some(&next) = id_to_idx.get(jump) else { break };
                if next == i {
                    cycle_back = true;
                    break;
                }
                cur = next;
                steps += 1;
            }
            if cycle_back && !to_clear.contains(&i) {
                summary
                    .proxy_jumps_cleared
                    .push(format!("主机 “{}” 的 proxy_jump 形成循环，已清空", hosts[i].display_name()));
                to_clear.push(i);
            }
        }
        for &i in &to_clear {
            hosts[i].proxy_jump = None;
        }
        // 多跳（跳板机自身配置了跳板机）清理（循环清理后可能留下链）。
        for i in 0..hosts.len() {
            let Some(jump) = hosts[i].proxy_jump.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
                continue;
            };
            let Some(&jpos) = id_to_idx.get(jump) else { continue };
            if hosts[jpos].proxy_jump.as_deref().is_some_and(|s| !s.trim().is_empty()) {
                summary.proxy_jumps_cleared.push(format!(
                    "主机 “{}” 的 proxy_jump 指向的跳板机自身也配置了跳板机（不支持多跳），已清空",
                    hosts[i].display_name()
                ));
                hosts[i].proxy_jump = None;
            }
        }
        // 最终再校验一次（防御性）。
        for i in 0..hosts.len() {
            if hosts[i].proxy_jump.is_none() {
                continue;
            }
            if crate::config::validate_proxy_jump(&hosts, &hosts[i]).is_err() {
                hosts[i].proxy_jump = None;
            }
        }
    }

    // ---- 3) forwards 合并 -------------------------------------------------
    let host_ids: BTreeSet<String> = hosts.iter().map(|h| h.id.clone()).collect();
    let mut rules: Vec<PortForwardRule> = local_forwards.to_vec();
    for imported in &payload.forwards {
        if !host_ids.contains(&imported.host_id) {
            summary.forwards_skipped.push(format!(
                "规则 “{}”（host_id “{}” 不存在）",
                imported.display_name(),
                imported.host_id
            ));
            continue;
        }
        if let Some(pos) = rules.iter().position(|r| r.id == imported.id) {
            rules[pos] = imported.clone();
            summary.forwards_overwritten += 1;
        } else {
            rules.push(imported.clone());
            summary.forwards_added += 1;
        }
    }

    // ---- 4) general / known_hosts / keybindings / snippets ----------------
    let local_general = local_config.general.clone();
    let imported_general = payload.config.general.clone();
    let changed = changed_general_fields(&local_general, &imported_general);
    summary.general_changes = changed.iter().map(|s| s.to_string()).collect();
    summary.security_changes =
        changed.iter().filter(|f| SECURITY_FIELDS.contains(f)).map(|s| s.to_string()).collect();
    let mut general = imported_general;
    if let Some(rid) = general.ssh_proxy_auth_ref.as_deref().map(str::trim) {
        if rid.is_empty() {
            general.ssh_proxy_auth_ref = None;
        } else if !merged_creds.contains_key(rid) {
            summary.host_refs_cleared.push(format!("general.ssh_proxy_auth_ref 引用 “{rid}” 不存在，已清空"));
            general.ssh_proxy_auth_ref = None;
        }
    }

    let mut known_hosts = local_config.known_hosts.clone();
    for (k, v) in &payload.config.known_hosts {
        match known_hosts.get(k) {
            None => {
                summary.known_hosts_added += 1;
                known_hosts.insert(k.clone(), v.clone());
            }
            Some(old) if old != v => {
                summary.known_hosts_overwritten += 1;
                known_hosts.insert(k.clone(), v.clone());
            }
            Some(_) => {}
        }
    }

    summary.keybindings_count = payload.config.keybindings.len();
    summary.snippets_count = payload.config.snippets.len();

    let mut groups = local_config.groups.clone();
    for (name, cfg) in &payload.config.groups {
        // 导入组名大小写不敏感覆盖/合并，保留导入颜色。
        if let Some(existing) = crate::config::find_group_key(&groups, name) {
            groups.remove(&existing);
        }
        groups.insert(crate::config::normalize_group_name(name), cfg.clone());
    }
    // 导入主机引用的组若未显式带颜色，也作为无颜色组导入（保持归属语义）。
    for h in &hosts {
        let g = crate::config::normalize_group_name(&h.group);
        if !g.is_empty() && crate::config::find_group_key(&groups, &g).is_none() {
            groups.insert(g, crate::config::GroupConfig::default());
        }
    }
    let config = AppConfig {
        general,
        hosts,
        groups,
        known_hosts,
        keybindings: payload.config.keybindings.clone(),
        snippets: payload.config.snippets.clone(),
        load_warnings: Vec::new(),
    };
    Ok((
        MergePlan {
            config,
            credentials: merged_creds,
            credentials_changed: !payload.credentials.is_empty(),
            forwards: rules,
        },
        summary,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AuthKind, HostConfig};
    use crate::forward::ForwardKind;
    use crate::vault::Vault;

    fn sample_config() -> AppConfig {
        let mut cfg = AppConfig::default();
        let mut h = HostConfig::new("h1", "web", "10.0.0.1");
        h.username = "root".into();
        h.auth = AuthKind::Key;
        h.credential_refs = vec!["cred-1".into()];
        h.proxy_jump = Some("j1".into());
        cfg.hosts.push(h);
        cfg.hosts.push(HostConfig::new("j1", "jump", "10.0.0.9"));
        cfg.known_hosts.insert("10.0.0.1:22".into(), "SHA256:web".into());
        cfg.keybindings.insert("quit".into(), "z".into());
        cfg.snippets.push(crate::snippet::Snippet::new("ls", "ls -la"));
        cfg
    }

    fn sample_rule(id: &str, host_id: &str) -> PortForwardRule {
        PortForwardRule {
            id: id.into(),
            name: format!("rule-{id}"),
            host_id: host_id.into(),
            kind: ForwardKind::Local,
            bind_addr: "127.0.0.1".into(),
            bind_port: 18080,
            target_host: "10.0.0.5".into(),
            target_port: 80,
            auto_start: false,
        }
    }

    #[test]
    fn r7_export_container_roundtrip_and_no_plaintext_secrets() {
        let payload = ExportPayload {
            format_version: EXPORT_FORMAT_VERSION,
            config: sample_config(),
            credentials: vec![ExportedCredential {
                id: "cred-1".into(),
                credential: Credential::with_password("生产", "root", "TOPSECRET-PW"),
            }],
            forwards: vec![sample_rule("f-1", "h1")],
        };
        assert!(!format!("{payload:?}").contains("TOPSECRET-PW"), "Debug 不应泄露凭据");
        let bytes = encrypt_payload_with_params(&payload, "export-pw", 64, 1, 1).unwrap();
        assert_eq!(&bytes[..5], b"WTEX1");
        assert!(!String::from_utf8_lossy(&bytes).contains("TOPSECRET-PW"), "容器密文不应含凭据明文");
        let back = decrypt_payload(&bytes, "export-pw").unwrap();
        assert_eq!(back, payload);
        assert!(decrypt_payload(&bytes, "wrong").unwrap_err().to_string().contains("导出密码错误"));
    }

    #[test]
    fn r7_export_rejects_tampering_argon2_limits_and_oversize() {
        let payload = ExportPayload {
            format_version: EXPORT_FORMAT_VERSION,
            config: AppConfig::default(),
            credentials: vec![],
            forwards: vec![],
        };
        let bytes = encrypt_payload_with_params(&payload, "pw", 64, 1, 1).unwrap();
        // 篡改密文。
        let mut tampered = bytes.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x01;
        assert!(decrypt_payload(&tampered, "pw").is_err());
        // 篡改 magic。
        let mut bad_magic = bytes.clone();
        bad_magic[0] = b'X';
        assert!(decrypt_payload(&bad_magic, "pw").unwrap_err().to_string().contains("WTEX1"));
        // Argon2 超限（直接改头部参数，防 DoS）。
        for (off, val, needle) in [
            (5usize, (MAX_ARGON2_M_COST + 1).to_le_bytes(), "m_cost"),
            (9usize, (MAX_ARGON2_T_COST + 1).to_le_bytes(), "t_cost"),
            (13usize, (MAX_ARGON2_P_COST + 1).to_le_bytes(), "p_cost"),
        ] {
            let mut bad = bytes.clone();
            bad[off..off + 4].copy_from_slice(&val);
            let err = decrypt_payload(&bad, "pw").unwrap_err().to_string();
            assert!(err.contains("Argon2 参数超过上限") && err.contains(needle), "{err}");
        }
        // 超过 16MiB 拒绝。
        let mut huge = vec![0u8; MAX_EXPORT_SIZE + 1];
        huge[..5].copy_from_slice(EXPORT_MAGIC);
        let err = decrypt_payload(&huge, "pw").unwrap_err().to_string();
        assert!(err.contains("16 MiB"), "{err}");
        // 导出超限参数拒绝。
        assert!(encrypt_payload_with_params(&payload, "pw", MAX_ARGON2_M_COST + 1, 1, 1).is_err());
        assert!(encrypt_payload_with_params(&payload, "pw", 64, 11, 1).is_err());
        assert!(encrypt_payload_with_params(&payload, "pw", 64, 1, 5).is_err());
        // 错误版本。
        let mut wrong_ver = payload.clone();
        wrong_ver.format_version = 99;
        let b = encrypt_payload_with_params(&wrong_ver, "pw", 64, 1, 1).unwrap();
        assert!(decrypt_payload(&b, "pw").unwrap_err().to_string().contains("格式版本"));
    }

    #[test]
    fn r7_export_file_roundtrip_is_0600_and_cleans_tmp() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("backup.wtex");
        let payload = ExportPayload {
            format_version: EXPORT_FORMAT_VERSION,
            config: sample_config(),
            credentials: vec![],
            forwards: vec![],
        };
        write_export_file(&path, &payload, "pw").unwrap();
        let back = read_export_file(&path, "pw").unwrap();
        assert_eq!(back, payload);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert!(!crate::export::temp_path(&path).exists());
        // 文件过大时拒绝读取（不真的写 16MiB+ 内容也可用 sparse set_len）。
        let huge = dir.path().join("huge.wtex");
        {
            let f = std::fs::File::create(&huge).unwrap();
            f.set_len((MAX_EXPORT_SIZE + 1) as u64).unwrap();
        }
        let err = read_export_file(&huge, "pw").unwrap_err().to_string();
        assert!(err.contains("16 MiB"), "{err}");
    }

    #[test]
    fn r7_merge_credentials_rename_and_references() {
        let dir = tempfile::tempdir().unwrap();
        let vpath = dir.path().join("vault.bin");
        let mut vault = Vault::create(&vpath, "m").unwrap();
        vault.set("cred-1", Credential::with_password("shared", "u1", "p1"));
        let local_creds: BTreeMap<String, Credential> = vault.list().into_iter().collect();
        let local_cfg = AppConfig::default();
        // 导入：不同 id 同名冲突；同 id 覆盖；悬空引用清理。
        let mut host = HostConfig::new("h1", "web", "10.0.0.1");
        host.credential_refs = vec!["missing-cred".into()];
        host.key_passphrase_ref = Some("cred-1".into());
        host.proxy_auth_ref = Some("missing-proxy".into());
        let mut payload = ExportPayload {
            format_version: EXPORT_FORMAT_VERSION,
            config: AppConfig::default(),
            credentials: vec![
                ExportedCredential {
                    id: "cred-2".into(),
                    credential: Credential::with_password("shared", "u2", "p2"),
                },
                ExportedCredential {
                    id: "cred-1".into(),
                    credential: Credential::with_password("shared", "u1", "p1-new"),
                },
            ],
            forwards: vec![],
        };
        payload.config.hosts.push(host);
        payload.config.general.ssh_proxy_auth_ref = Some("missing-global".into());
        let (plan, summary) = plan_merge(&local_cfg, &local_creds, &[], &payload).unwrap();
        assert_eq!(summary.credentials_added, 1);
        assert_eq!(summary.credentials_overwritten, 1);
        assert_eq!(summary.credentials_renamed.len(), 1);
        // cred-2 与本地 cred-1 名 "shared" 冲突 → 重命名。
        assert_eq!(summary.credentials_renamed[0].id, "cred-2");
        assert_eq!(summary.credentials_renamed[0].new_name, "shared (imported 1)");
        assert_eq!(plan.credentials["cred-2"].name, "shared (imported 1)");
        assert_eq!(plan.credentials["cred-2"].password.as_deref(), Some("p2"));
        assert_eq!(plan.credentials["cred-1"].password.as_deref(), Some("p1-new"));
        let h = &plan.config.hosts[0];
        assert!(h.credential_refs.is_empty(), "悬空 credential_ref 应清空");
        assert_eq!(h.key_passphrase_ref.as_deref(), Some("cred-1"));
        assert_eq!(h.proxy_auth_ref, None, "悬空 proxy_auth_ref 应清空");
        assert_eq!(summary.host_refs_cleared.len(), 3, "{:?}", summary.host_refs_cleared);
        assert_eq!(plan.config.general.ssh_proxy_auth_ref, None);
        assert!(summary.host_refs_cleared.iter().any(|s| s.contains("ssh_proxy_auth_ref")));
    }

    #[test]
    fn r7_merge_roundtrips_groups_and_host_colors() {
        let base = AppConfig::default();
        let mut cfg = AppConfig::default();
        cfg.groups.insert("生产".into(), crate::config::GroupConfig { color: Some("#12ABEF".into()) });
        cfg.groups.insert("空组".into(), crate::config::GroupConfig { color: None });
        let mut h = HostConfig::new("h1", "web", "10.0.0.1");
        h.group = "生产".into();
        h.color = Some("none".into());
        cfg.hosts.push(h);
        let payload = ExportPayload {
            format_version: EXPORT_FORMAT_VERSION,
            config: cfg.clone(),
            credentials: vec![],
            forwards: vec![],
        };
        let (plan, _) = plan_merge(&base, &BTreeMap::new(), &[], &payload).unwrap();
        assert_eq!(plan.config.groups.get("生产").and_then(|g| g.color.as_deref()), Some("#12ABEF"));
        assert!(plan.config.groups.contains_key("空组"));
        assert_eq!(plan.config.hosts[0].color.as_deref(), Some("none"));
        assert_eq!(plan.config.hosts[0].group, "生产");
    }

    #[test]
    fn r7_merge_clears_proxy_jump_cycles_missing_and_rejects_userinfo_proxy_url() {
        let base = AppConfig::default();
        let mut a = HostConfig::new("a", "A", "1.1.1.1");
        let mut b = HostConfig::new("b", "B", "2.2.2.2");
        a.proxy_jump = Some("b".into());
        b.proxy_jump = Some("a".into());
        let mut c = HostConfig::new("c", "C", "3.3.3.3");
        c.proxy_jump = Some("missing".into());
        let mut payload = ExportPayload {
            format_version: EXPORT_FORMAT_VERSION,
            config: AppConfig::default(),
            credentials: vec![],
            forwards: vec![],
        };
        payload.config.hosts = vec![a.clone(), b.clone(), c.clone()];
        let (plan, summary) = plan_merge(&base, &BTreeMap::new(), &[], &payload).unwrap();
        for h in &plan.config.hosts {
            assert!(h.proxy_jump.is_none(), "循环/缺失 proxy_jump 应清空：{} {:?}", h.id, h.proxy_jump);
        }
        assert!(summary.proxy_jumps_cleared.len() >= 3, "{:?}", summary.proxy_jumps_cleared);

        // 非法 proxy_url（userinfo）拒绝。
        let mut bad = HostConfig::new("x", "X", "4.4.4.4");
        bad.proxy_url = "http://user:pass@proxy:8080".into();
        let mut payload2 = ExportPayload {
            format_version: EXPORT_FORMAT_VERSION,
            config: AppConfig::default(),
            credentials: vec![],
            forwards: vec![],
        };
        payload2.config.hosts.push(bad);
        let err = plan_merge(&base, &BTreeMap::new(), &[], &payload2).unwrap_err();
        assert!(err.contains("proxy_url") && err.contains("userinfo"), "{err}");
    }

    #[test]
    fn r7_merge_forwards_known_hosts_general_and_replacements() {
        let mut local = AppConfig::default();
        local.known_hosts.insert("h:22".into(), "OLD".into());
        local.known_hosts.insert("same:22".into(), "SAME".into());
        local.general.ssh_proxy = "http://old:8080".into();
        local.general.auto_reconnect = false;
        local.general.sidebar_width = 30;
        local.keybindings.insert("quit".into(), "q".into());
        local.snippets.push(crate::snippet::Snippet::new("old", "old"));
        let mut host = HostConfig::new("h1", "web", "10.0.0.1");
        host.username = "root".into();
        let mut payload = ExportPayload {
            format_version: EXPORT_FORMAT_VERSION,
            config: AppConfig::default(),
            credentials: vec![],
            forwards: vec![sample_rule("f-1", "h1"), sample_rule("f-2", "missing-host")],
        };
        payload.config.hosts.push(host);
        payload.config.known_hosts.insert("h:22".into(), "NEW".into());
        payload.config.known_hosts.insert("same:22".into(), "SAME".into());
        payload.config.known_hosts.insert("new:22".into(), "FRESH".into());
        payload.config.general.ssh_proxy = "socks5://proxy:1080".into();
        payload.config.general.auto_reconnect = true;
        payload.config.general.sidebar_width = 40;
        payload.config.keybindings.insert("help".into(), "h".into());
        payload.config.snippets.push(crate::snippet::Snippet::new("new", "new"));
        let local_forwards = vec![sample_rule("f-1", "local-host")];
        let (plan, summary) = plan_merge(&local, &BTreeMap::new(), &local_forwards, &payload).unwrap();
        assert_eq!(summary.known_hosts_added, 1);
        assert_eq!(summary.known_hosts_overwritten, 1, "只有值冲突才计覆盖");
        assert_eq!(plan.config.known_hosts["h:22"], "NEW");
        assert_eq!(plan.config.known_hosts["new:22"], "FRESH");
        assert_eq!(plan.config.general.ssh_proxy, "socks5://proxy:1080");
        assert_eq!(plan.config.general.sidebar_width, 40);
        assert!(summary.general_changes.contains(&"ssh_proxy".to_string()));
        assert!(summary.security_changes.contains(&"ssh_proxy".to_string()));
        assert!(summary.security_changes.contains(&"auto_reconnect".to_string()));
        assert!(!summary.security_changes.contains(&"sidebar_width".to_string()));
        assert_eq!(plan.config.keybindings.len(), 1);
        assert_eq!(plan.config.keybindings.get("help").map(String::as_str), Some("h"));
        assert!(!plan.config.keybindings.contains_key("quit"), "keybindings 整体替换");
        assert_eq!(plan.config.snippets.len(), 1);
        assert_eq!(plan.config.snippets[0].name, "new");
        assert_eq!(summary.forwards_added, 0);
        assert_eq!(summary.forwards_overwritten, 1);
        assert_eq!(summary.forwards_skipped.len(), 1);
        assert_eq!(plan.forwards.len(), 1);
        assert_eq!(plan.forwards[0].host_id, "h1");
        let text = summary.confirm_text();
        assert!(text.contains("导入配置汇总") && text.contains("安全相关字段变化"), "{text}");
    }

    #[test]
    fn r7_atomic_commit_backup_rollback_and_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let p1 = dir.path().join("config.toml");
        let p2 = dir.path().join("vault.bin");
        std::fs::write(&p1, b"old-config").unwrap();
        std::fs::write(&p2, b"old-vault").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p1, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        // 成功提交：写新内容、0600、旧文件备份 .bak 0600、临时文件消失。
        let files = vec![(p1.clone(), b"new-config".to_vec()), (p2.clone(), b"new-vault".to_vec())];
        atomic_commit(&files).unwrap();
        assert_eq!(std::fs::read(&p1).unwrap(), b"new-config");
        assert_eq!(std::fs::read(&p2).unwrap(), b"new-vault");
        assert_eq!(std::fs::read(backup_path(&p1)).unwrap(), b"old-config");
        assert_eq!(std::fs::read(backup_path(&p2)).unwrap(), b"old-vault");
        assert!(!temp_path(&p1).exists() && !temp_path(&p2).exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for p in [&p1, &p2, &backup_path(&p1), &backup_path(&p2)] {
                assert_eq!(std::fs::metadata(p).unwrap().permissions().mode() & 0o777, 0o600, "{p:?}");
            }
        }

        // 回滚：第 2 个 rename 失败，第 1 个已替换文件恢复原内容，临时文件全部清理。
        let p3 = dir.path().join("forwards.toml");
        std::fs::write(&p3, b"old-fwd").unwrap();
        let files2 = vec![(p3.clone(), b"new-fwd".to_vec()), (p1.clone(), b"new-config-2".to_vec())];
        let err = atomic_commit_with_fault(&files2, Some(1)).unwrap_err().to_string();
        assert!(err.contains("提交文件失败"), "{err}");
        assert_eq!(std::fs::read(&p3).unwrap(), b"old-fwd", "已替换文件应回滚");
        assert_eq!(std::fs::read(&p1).unwrap(), b"new-config", "失败文件保持原内容");
        for p in [&p3, &p1] {
            assert!(!temp_path(p).exists(), "临时文件应清理：{p:?}");
        }

        // 新建目标文件（无旧文件）提交失败时回滚会删除已创建文件。
        let p4 = dir.path().join("new1.toml");
        let p5 = dir.path().join("new2.toml");
        let files3 = vec![(p4.clone(), b"a".to_vec()), (p5.clone(), b"b".to_vec())];
        assert!(atomic_commit_with_fault(&files3, Some(1)).is_err());
        assert!(!p4.exists(), "原本不存在的文件在回滚时应删除");
        assert!(!p5.exists());
        assert!(!backup_path(&p4).exists(), "不存在的文件不生成 .bak");
        assert!(!temp_path(&p4).exists() && !temp_path(&p5).exists());
    }

    #[test]
    fn r7_vault_encode_with_merged_entries_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vault.bin");
        let mut v = Vault::create(&path, "master").unwrap();
        v.set("a", Credential::with_password("A", "u", "pa"));
        v.save().unwrap();
        let v = Vault::open(&path, "master").unwrap();
        let mut merged = v.entries_map();
        merged.insert("b".into(), Credential::with_password("B", "u2", "pb"));
        let bytes = v.encode_with_entries(&merged).unwrap();
        std::fs::write(&path, bytes).unwrap();
        let back = Vault::open(&path, "master").unwrap();
        assert_eq!(back.password("a"), Some("pa"));
        assert_eq!(back.password("b"), Some("pb"));
    }
}
