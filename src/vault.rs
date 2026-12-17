//! 凭据保险库。
//!
//! * 主密码经 **Argon2id** 派生 32 字节密钥；
//! * 凭据 JSON 经 **ChaCha20-Poly1305**（AEAD）加密后落盘；
//! * 文件头保存 salt / nonce / KDF 参数，文件权限 0600；
//! * 任何地方都不会把明文密码写进日志、报错或 git 历史。

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use rand::Rng;
use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

use crate::config::set_secure_permissions;

const MAGIC: &[u8; 4] = b"WTV1";
const VERSION: u8 = 1;
pub const SALT_LEN: usize = 16;
pub const NONCE_LEN: usize = 12;
pub const KEY_LEN: usize = 32;

/// 默认 Argon2id 参数（19 MiB, t=2, p=1），与 OWASP 推荐一致。
pub const DEFAULT_M_COST: u32 = 19 * 1024;
pub const DEFAULT_T_COST: u32 = 2;
pub const DEFAULT_P_COST: u32 = 1;

/// 单条命名凭证：名称 + 用户名 + 可选密码 / 私钥口令。
///
/// 向后兼容旧凭据库：旧格式只有 `label` / `password` / `key_passphrase` 字段，
/// 反序列化时 `label` 会被当作 `name` 读入，缺失的 `username` 补为空字符串。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Credential {
    /// 凭证名称（用户可命名，不能为空；重命名不影响主机引用）。
    #[serde(default, alias = "label")]
    pub name: String,
    /// 登录用户名（旧条目可能为空，回退到主机配置的 username）。
    #[serde(default)]
    pub username: String,
    /// 登录密码（可选）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    /// 私钥口令（可选）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_passphrase: Option<String>,
}

impl Credential {
    /// 仅指定名称的新凭证。
    pub fn new(name: impl Into<String>) -> Self {
        Self { name: name.into(), username: String::new(), password: None, key_passphrase: None }
    }

    /// 指定名称 + 用户名的新凭证。
    pub fn named(name: impl Into<String>, username: impl Into<String>) -> Self {
        Self { name: name.into(), username: username.into(), password: None, key_passphrase: None }
    }

    /// 带密码的命名凭证。
    pub fn with_password(
        name: impl Into<String>,
        username: impl Into<String>,
        password: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            username: username.into(),
            password: Some(password.into()),
            key_passphrase: None,
        }
    }

    /// 展示用标签：`名称（用户名）`；用户名为空时只显示名称。
    pub fn display_label(&self) -> String {
        let name = self.name.trim();
        let user = self.username.trim();
        if user.is_empty() {
            name.to_string()
        } else {
            format!("{name}（{user}）")
        }
    }

    /// 是否有任何可用秘密。
    pub fn is_empty(&self) -> bool {
        self.password.is_none() && self.key_passphrase.is_none()
    }
}

/// 保险库内部明文结构。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct VaultPlain {
    #[serde(default)]
    entries: BTreeMap<String, Credential>,
}

/// 已解锁的凭据库。
pub struct Vault {
    path: PathBuf,
    m_cost: u32,
    t_cost: u32,
    p_cost: u32,
    salt: [u8; SALT_LEN],
    key: [u8; KEY_LEN],
    entries: BTreeMap<String, Credential>,
}

impl Drop for Vault {
    fn drop(&mut self) {
        self.key.zeroize();
        for cred in self.entries.values_mut() {
            if let Some(p) = cred.password.as_mut() {
                p.zeroize();
            }
            if let Some(p) = cred.key_passphrase.as_mut() {
                p.zeroize();
            }
        }
    }
}

impl std::fmt::Debug for Vault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // 绝不打印密钥或明文凭据。
        f.debug_struct("Vault").field("path", &self.path).field("entries", &self.entries.len()).finish()
    }
}

/// 文件头。
#[derive(Debug, Clone, Copy)]
struct Header {
    version: u8,
    m_cost: u32,
    t_cost: u32,
    p_cost: u32,
    salt: [u8; SALT_LEN],
    nonce: [u8; NONCE_LEN],
}

impl Header {
    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(4 + 1 + 12 + SALT_LEN + NONCE_LEN);
        out.extend_from_slice(MAGIC);
        out.push(self.version);
        out.extend_from_slice(&self.m_cost.to_le_bytes());
        out.extend_from_slice(&self.t_cost.to_le_bytes());
        out.extend_from_slice(&self.p_cost.to_le_bytes());
        out.extend_from_slice(&self.salt);
        out.extend_from_slice(&self.nonce);
        out
    }

    fn decode(buf: &[u8]) -> Result<(Header, &[u8])> {
        const HEAD_LEN: usize = 4 + 1 + 12 + SALT_LEN + NONCE_LEN;
        if buf.len() < HEAD_LEN {
            bail!("凭据库文件损坏（长度不足）");
        }
        if &buf[..4] != MAGIC {
            bail!("凭据库文件格式不正确");
        }
        let version = buf[4];
        if version != VERSION {
            bail!("不支持的凭据库版本: {}", version);
        }
        let m_cost = u32::from_le_bytes(buf[5..9].try_into().unwrap());
        let t_cost = u32::from_le_bytes(buf[9..13].try_into().unwrap());
        let p_cost = u32::from_le_bytes(buf[13..17].try_into().unwrap());
        let mut salt = [0u8; SALT_LEN];
        salt.copy_from_slice(&buf[17..17 + SALT_LEN]);
        let mut nonce = [0u8; NONCE_LEN];
        nonce.copy_from_slice(&buf[17 + SALT_LEN..HEAD_LEN]);
        Ok((Header { version, m_cost, t_cost, p_cost, salt, nonce }, &buf[HEAD_LEN..]))
    }
}

/// 用 Argon2id 从主密码派生密钥。
pub fn derive_key(
    master_password: &[u8],
    salt: &[u8],
    m_cost: u32,
    t_cost: u32,
    p_cost: u32,
) -> Result<[u8; KEY_LEN]> {
    let params =
        Params::new(m_cost, t_cost, p_cost, Some(KEY_LEN)).map_err(|e| anyhow!("Argon2 参数非法: {e}"))?;
    let argon = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut key = [0u8; KEY_LEN];
    argon
        .hash_password_into(master_password, salt, &mut key)
        .map_err(|e| anyhow!("Argon2id 派生密钥失败: {e}"))?;
    Ok(key)
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut buf = [0u8; N];
    rand::rng().fill_bytes(&mut buf);
    buf
}

impl Vault {
    /// 凭据库文件路径。
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 凭据库文件是否已存在。
    pub fn exists(path: &Path) -> bool {
        path.exists()
    }

    /// 新建（覆盖）一个空的凭据库。
    pub fn create(path: &Path, master_password: &str) -> Result<Self> {
        let mut vault = Vault {
            path: path.to_path_buf(),
            m_cost: DEFAULT_M_COST,
            t_cost: DEFAULT_T_COST,
            p_cost: DEFAULT_P_COST,
            salt: random_bytes::<SALT_LEN>(),
            key: [0u8; KEY_LEN],
            entries: BTreeMap::new(),
        };
        vault.key =
            derive_key(master_password.as_bytes(), &vault.salt, vault.m_cost, vault.t_cost, vault.p_cost)?;
        vault.save()?;
        Ok(vault)
    }

    /// 打开凭据库；主密码错误时返回明确错误。
    pub fn open(path: &Path, master_password: &str) -> Result<Self> {
        let raw = std::fs::read(path).with_context(|| format!("读取凭据库失败: {}", path.display()))?;
        let (header, ciphertext) = Header::decode(&raw)?;
        let key = derive_key(
            master_password.as_bytes(),
            &header.salt,
            header.m_cost,
            header.t_cost,
            header.p_cost,
        )?;
        let cipher = ChaCha20Poly1305::new(&Key::from(key));
        let nonce = Nonce::from(header.nonce);
        let plain = cipher.decrypt(&nonce, ciphertext).map_err(|_| {
            // 不泄露任何与明文相关的信息。
            anyhow!("主密码错误，无法解密凭据库")
        })?;
        let mut vault_plain: VaultPlain =
            serde_json::from_slice(&plain).map_err(|_| anyhow!("凭据库内容解析失败"))?;
        // 旧条目可能没有名称：用条目 id（旧版通常是 host id）补齐，用户名保持空字符串。
        for (id, cred) in vault_plain.entries.iter_mut() {
            if cred.name.trim().is_empty() {
                cred.name = id.clone();
            }
        }
        Ok(Vault {
            path: path.to_path_buf(),
            m_cost: header.m_cost,
            t_cost: header.t_cost,
            p_cost: header.p_cost,
            salt: header.salt,
            key,
            entries: vault_plain.entries,
        })
    }

    /// 若凭据库存在则打开，否则新建。`master_password` 为 `None` 时不创建新库。
    pub fn unlock_or_create(path: &Path, master_password: Option<&str>) -> Result<Option<Self>> {
        if path.exists() {
            let pw = master_password.ok_or_else(|| anyhow!("需要主密码解锁凭据库"))?;
            Ok(Some(Vault::open(path, pw)?))
        } else {
            match master_password {
                Some(pw) => Ok(Some(Vault::create(path, pw)?)),
                None => Ok(None),
            }
        }
    }

    /// 加密并原子写回磁盘。
    pub fn save(&self) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("创建凭据库目录失败: {}", parent.display()))?;
        }
        let plain = VaultPlain { entries: self.entries.clone() };
        let plain_json = serde_json::to_vec(&plain).context("序列化凭据失败")?;
        let header = Header {
            version: VERSION,
            m_cost: self.m_cost,
            t_cost: self.t_cost,
            p_cost: self.p_cost,
            salt: self.salt,
            nonce: random_bytes::<NONCE_LEN>(),
        };
        let cipher = ChaCha20Poly1305::new(&Key::from(self.key));
        let ciphertext = cipher
            .encrypt(&Nonce::from(header.nonce), plain_json.as_slice())
            .map_err(|_| anyhow!("加密凭据失败"))?;
        let mut buf = header.encode();
        buf.extend_from_slice(&ciphertext);

        let tmp = self.path.with_extension("bin.tmp");
        std::fs::write(&tmp, &buf).with_context(|| format!("写入凭据库失败: {}", tmp.display()))?;
        set_secure_permissions(&tmp)?;
        std::fs::rename(&tmp, &self.path)
            .with_context(|| format!("保存凭据库失败: {}", self.path.display()))?;
        Ok(())
    }

    /// 旧凭据库备份路径：`<原文件名>.bak`（默认 `vault.bin.bak`）。
    pub fn backup_path(path: &Path) -> PathBuf {
        let name = path
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "vault.bin".to_string());
        path.with_file_name(format!("{name}.bak"))
    }

    /// 修改主密码（R7）。
    ///
    /// 顺序：验证旧密码 → 新盐/新 Argon2id 密钥加密写同目录临时文件 0600 → fsync →
    /// 旧 vault 复制为 `<name>.bak`（0600，覆盖旧 bak）→ 原子 rename 覆盖 → fsync 目录。
    /// 任一步失败清理临时文件且原 vault 保持不变；成功后更新内存 key。
    pub fn change_master_password(&mut self, old_password: &str, new_password: &str) -> Result<()> {
        if new_password.is_empty() {
            bail!("新主密码不能为空");
        }
        let check = derive_key(old_password.as_bytes(), &self.salt, self.m_cost, self.t_cost, self.p_cost)?;
        if check != self.key {
            bail!("旧主密码错误");
        }
        let new_salt = random_bytes::<SALT_LEN>();
        let mut new_key =
            derive_key(new_password.as_bytes(), &new_salt, self.m_cost, self.t_cost, self.p_cost)?;
        let plain = VaultPlain { entries: self.entries.clone() };
        let plain_json = serde_json::to_vec(&plain).context("序列化凭据失败")?;
        let header = Header {
            version: VERSION,
            m_cost: self.m_cost,
            t_cost: self.t_cost,
            p_cost: self.p_cost,
            salt: new_salt,
            nonce: random_bytes::<NONCE_LEN>(),
        };
        let cipher = ChaCha20Poly1305::new(&Key::from(new_key));
        let ciphertext = cipher
            .encrypt(&Nonce::from(header.nonce), plain_json.as_slice())
            .map_err(|_| anyhow!("加密凭据失败"))?;
        let mut buf = header.encode();
        buf.extend_from_slice(&ciphertext);

        let tmp = self.path.with_extension("bin.tmp");
        let path = self.path.clone();
        let result = (|| -> Result<()> {
            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent)
                        .with_context(|| format!("创建凭据库目录失败: {}", parent.display()))?;
                }
            }
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut file = opts.open(&tmp).with_context(|| format!("写入凭据库失败: {}", tmp.display()))?;
            file.write_all(&buf).with_context(|| format!("写入凭据库失败: {}", tmp.display()))?;
            file.sync_all().with_context(|| format!("同步凭据库失败: {}", tmp.display()))?;
            drop(file);
            set_secure_permissions(&tmp)?;

            // 旧 vault 复制为 .bak（0600，覆盖旧 bak）。
            if path.exists() {
                let bak = Vault::backup_path(&path);
                std::fs::copy(&path, &bak).with_context(|| format!("备份凭据库失败: {}", bak.display()))?;
                set_secure_permissions(&bak)?;
            }
            // 原子 rename 覆盖。
            std::fs::rename(&tmp, &path).with_context(|| format!("保存凭据库失败: {}", path.display()))?;
            // fsync 目录（尽力而为）。
            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() {
                    if let Ok(dir) = std::fs::File::open(parent) {
                        let _ = dir.sync_all();
                    }
                }
            }
            Ok(())
        })();
        if let Err(e) = result {
            let _ = std::fs::remove_file(&tmp);
            new_key.zeroize();
            return Err(e);
        }
        self.salt = new_salt;
        self.key.zeroize();
        self.key = new_key;
        Ok(())
    }

    /// 当前凭据条目的完整映射（id → 凭据，内存克隆；仅用于已解锁内存中的导出/导入合并）。
    pub fn entries_map(&self) -> BTreeMap<String, Credential> {
        self.entries.clone()
    }

    /// 用当前密钥/参数把给定条目加密为 vault 文件字节（不落盘；用于原子导入提交）。
    pub fn encode_with_entries(&self, entries: &BTreeMap<String, Credential>) -> Result<Vec<u8>> {
        let plain = VaultPlain { entries: entries.clone() };
        let plain_json = serde_json::to_vec(&plain).context("序列化凭据失败")?;
        let header = Header {
            version: VERSION,
            m_cost: self.m_cost,
            t_cost: self.t_cost,
            p_cost: self.p_cost,
            salt: self.salt,
            nonce: random_bytes::<NONCE_LEN>(),
        };
        let cipher = ChaCha20Poly1305::new(&Key::from(self.key));
        let ciphertext = cipher
            .encrypt(&Nonce::from(header.nonce), plain_json.as_slice())
            .map_err(|_| anyhow!("加密凭据失败"))?;
        let mut buf = header.encode();
        buf.extend_from_slice(&ciphertext);
        Ok(buf)
    }

    /// 替换内存凭据条目（导入提交成功后调用；旧条目的秘密明文会被 zeroize）。
    pub fn replace_entries(&mut self, mut entries: BTreeMap<String, Credential>) {
        let old = std::mem::take(&mut self.entries);
        for (_, mut cred) in old {
            if let Some(p) = cred.password.as_mut() {
                p.zeroize();
            }
            if let Some(p) = cred.key_passphrase.as_mut() {
                p.zeroize();
            }
        }
        self.entries = std::mem::take(&mut entries);
    }

    /// 取出凭据。
    pub fn get(&self, id: &str) -> Option<&Credential> {
        self.entries.get(id)
    }

    /// 取出某条凭据的密码。
    pub fn password(&self, id: &str) -> Option<&str> {
        self.entries.get(id).and_then(|c| c.password.as_deref())
    }

    /// 取出某条凭据的用户名。
    pub fn username(&self, id: &str) -> Option<&str> {
        self.entries.get(id).map(|c| c.username.as_str())
    }

    /// 取出某条凭据的私钥口令。
    pub fn key_passphrase(&self, id: &str) -> Option<&str> {
        self.entries.get(id).and_then(|c| c.key_passphrase.as_deref())
    }

    /// 凭证名称是否已被其他条目占用（排除 `except_id`）。
    pub fn name_exists(&self, name: &str, except_id: Option<&str>) -> bool {
        let target = name.trim();
        self.entries.iter().any(|(id, c)| Some(id.as_str()) != except_id && c.name.trim() == target)
    }

    /// 校验并重命名凭证，返回错误信息（中文）。
    pub fn rename(&mut self, id: &str, new_name: &str) -> Result<(), String> {
        let trimmed = new_name.trim();
        if trimmed.is_empty() {
            return Err("凭证名称不能为空".to_string());
        }
        if self.name_exists(trimmed, Some(id)) {
            return Err("凭证名称已存在，请使用其他名称".to_string());
        }
        let Some(cred) = self.entries.get_mut(id) else {
            return Err("找不到该凭证".to_string());
        };
        cred.name = trimmed.to_string();
        Ok(())
    }

    /// 新增一条凭证并返回生成的 `cred-...` 唯一 id（不落盘，需要显式 [`Vault::save`]）。
    pub fn add_credential(&mut self, cred: Credential) -> String {
        let id = self.generate_credential_id();
        self.entries.insert(id.clone(), cred);
        id
    }

    /// 生成不与现有条目冲突的 `cred-...` id。
    pub fn generate_credential_id(&self) -> String {
        use std::time::{SystemTime, UNIX_EPOCH};
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0);
        let base = format!("cred-{nanos}");
        let mut candidate = base.clone();
        let mut n = 2u64;
        while self.entries.contains_key(&candidate) {
            candidate = format!("{base}-{n}");
            n += 1;
        }
        candidate
    }

    /// 写入 / 覆盖一条凭据（不落盘，需要显式 [`Vault::save`]）。
    pub fn set(&mut self, id: impl Into<String>, cred: Credential) {
        self.entries.insert(id.into(), cred);
    }

    /// 删除一条凭据。
    pub fn remove(&mut self, id: &str) -> Option<Credential> {
        self.entries.remove(id)
    }

    /// 全部凭据（按 id 排序）。
    pub fn list(&self) -> Vec<(String, Credential)> {
        self.entries.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    }

    /// 凭据条数。
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试用低强度参数，保证单测跑得快。
    fn test_params() -> (u32, u32, u32) {
        (64, 1, 1)
    }

    #[test]
    fn create_open_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vault.bin");
        let mut v = Vault::create(&path, "master-pw").unwrap();
        v.set("cred-1", Credential::with_password("生产机", "root", "s3cret"));
        v.save().unwrap();

        let v2 = Vault::open(&path, "master-pw").unwrap();
        assert_eq!(v2.len(), 1);
        assert_eq!(v2.password("cred-1"), Some("s3cret"));
        let cred = v2.get("cred-1").unwrap();
        assert_eq!(cred.name, "生产机");
        assert_eq!(cred.username, "root");
        assert_eq!(cred.display_label(), "生产机（root）");
    }

    #[test]
    fn wrong_master_password_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vault.bin");
        let mut v = Vault::create(&path, "right").unwrap();
        v.set("c", Credential::with_password("l", "u", "p"));
        v.save().unwrap();

        let err = Vault::open(&path, "wrong").unwrap_err().to_string();
        assert!(err.contains("主密码错误"), "unexpected error: {err}");
    }

    #[test]
    fn plaintext_never_hits_the_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vault.bin");
        let mut v = Vault::create(&path, "master").unwrap();
        v.set("c", Credential::with_password("l", "u", "TOPSECRETPW"));
        v.save().unwrap();
        let raw = std::fs::read(&path).unwrap();
        assert!(!String::from_utf8_lossy(&raw).contains("TOPSECRETPW"));
    }

    #[cfg(unix)]
    #[test]
    fn vault_file_is_0600() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vault.bin");
        Vault::create(&path, "master").unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn derive_key_is_deterministic_and_salt_dependent() {
        let (m, t, p) = test_params();
        let salt = [7u8; SALT_LEN];
        let a = derive_key(b"pw", &salt, m, t, p).unwrap();
        let b = derive_key(b"pw", &salt, m, t, p).unwrap();
        let c = derive_key(b"pw", &[8u8; SALT_LEN], m, t, p).unwrap();
        assert_eq!(a, b);
        assert_ne!(a, c);
    }

    #[test]
    fn header_roundtrip() {
        let h = Header {
            version: VERSION,
            m_cost: 1,
            t_cost: 2,
            p_cost: 3,
            salt: [1u8; SALT_LEN],
            nonce: [2u8; NONCE_LEN],
        };
        let buf = h.encode();
        let (h2, rest) = Header::decode(&buf).unwrap();
        assert_eq!(h2.m_cost, 1);
        assert_eq!(h2.t_cost, 2);
        assert_eq!(h2.p_cost, 3);
        assert_eq!(h2.salt, [1u8; SALT_LEN]);
        assert_eq!(h2.nonce, [2u8; NONCE_LEN]);
        assert!(rest.is_empty());
    }

    #[test]
    fn corrupt_file_is_rejected_without_panic() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vault.bin");
        std::fs::write(&path, b"not a vault").unwrap();
        assert!(Vault::open(&path, "x").is_err());
    }

    #[test]
    fn credential_crud_named_rename_and_username_password() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vault.bin");
        let mut v = Vault::create(&path, "master").unwrap();

        let id = v.add_credential(Credential::with_password("deploy", "root", "pw-one"));
        assert!(id.starts_with("cred-"), "新凭证 id 应以 cred- 开头：{id}");
        assert_eq!(v.username(&id), Some("root"));
        assert_eq!(v.password(&id), Some("pw-one"));
        assert_eq!(v.get(&id).unwrap().display_label(), "deploy（root）");

        // 重命名不影响 id / 用户名 / 密码。
        v.rename(&id, "生产服务器").unwrap();
        assert_eq!(v.get(&id).unwrap().name, "生产服务器");
        assert_eq!(v.password(&id), Some("pw-one"));

        // 修改用户名和密码。
        let mut updated = v.get(&id).unwrap().clone();
        updated.username = "admin".into();
        updated.password = Some("pw-two".into());
        updated.key_passphrase = Some("kp".into());
        v.set(&id, updated);
        v.save().unwrap();

        let mut v2 = Vault::open(&path, "master").unwrap();
        let cred = v2.get(&id).unwrap();
        assert_eq!(cred.name, "生产服务器");
        assert_eq!(cred.username, "admin");
        assert_eq!(cred.password.as_deref(), Some("pw-two"));
        assert_eq!(cred.key_passphrase.as_deref(), Some("kp"));
        assert_eq!(v2.key_passphrase(&id), Some("kp"));

        // 名称唯一性校验。
        let id2 = v2.add_credential(Credential::named("备份机", "ops"));
        let err = v2.rename(&id2, "生产服务器").unwrap_err();
        assert!(err.contains("已存在"), "{err}");
        let err = v2.rename(&id2, "   ").unwrap_err();
        assert!(err.contains("不能为空"), "{err}");
        assert!(v2.rename("missing", "x").unwrap_err().contains("找不到"));

        // 删除。
        let removed = v2.remove(&id);
        assert!(removed.is_some());
        assert!(v2.get(&id).is_none());
    }

    #[test]
    fn credential_json_roundtrip_uses_name_and_accepts_legacy_label() {
        let cred = Credential::with_password("alpha", "root", "pw");
        let json = serde_json::to_string(&cred).unwrap();
        assert!(json.contains("\"name\":\"alpha\""), "{json}");
        assert!(json.contains("\"username\":\"root\""), "{json}");
        assert!(!json.contains("\"label\""), "新格式不应再写出 label：{json}");
        let back: Credential = serde_json::from_str(&json).unwrap();
        assert_eq!(back, cred);

        // 旧格式条目（只有 label / password / key_passphrase，没有 username）。
        let legacy: Credential =
            serde_json::from_str(r#"{"label":"root@oldhost","password":"oldpw","key_passphrase":"oldkp"}"#)
                .unwrap();
        assert_eq!(legacy.name, "root@oldhost");
        assert_eq!(legacy.username, "");
        assert_eq!(legacy.password.as_deref(), Some("oldpw"));
        assert_eq!(legacy.key_passphrase.as_deref(), Some("oldkp"));
        assert_eq!(legacy.display_label(), "root@oldhost");
    }

    /// 用旧版明文 JSON 结构手工加密写出一个旧格式凭据库。
    fn write_plain_vault(path: &Path, master: &str, plain_json: &str) {
        let (m, t, p) = test_params();
        let salt = random_bytes::<SALT_LEN>();
        let key = derive_key(master.as_bytes(), &salt, m, t, p).unwrap();
        let header = Header {
            version: VERSION,
            m_cost: m,
            t_cost: t,
            p_cost: p,
            salt,
            nonce: random_bytes::<NONCE_LEN>(),
        };
        let cipher = ChaCha20Poly1305::new(&Key::from(key));
        let ciphertext = cipher.encrypt(&Nonce::from(header.nonce), plain_json.as_bytes()).unwrap();
        let mut buf = header.encode();
        buf.extend_from_slice(&ciphertext);
        std::fs::write(path, buf).unwrap();
    }

    #[test]
    fn legacy_vault_format_loads_and_can_be_resaved() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vault.bin");
        // 旧格式：按 host_id 作为 key，字段只有 label / password / key_passphrase。
        let legacy_json = r#"{
            "entries": {
                "alpha": {"label": "root@10.0.0.1", "password": "legacy-pw"},
                "alpha-key": {"label": "alpha 私钥口令", "key_passphrase": "legacy-kp"},
                "old-host": {"password": "only-pw"}
            }
        }"#;
        write_plain_vault(&path, "master-pw", legacy_json);

        let mut v = Vault::open(&path, "master-pw").unwrap();
        assert_eq!(v.len(), 3);
        assert_eq!(v.get("old-host").unwrap().name, "old-host", "缺少名称的旧条目用 id 补齐");
        assert_eq!(v.username("old-host"), Some(""));
        let alpha = v.get("alpha").unwrap();
        assert_eq!(alpha.name, "root@10.0.0.1");
        assert_eq!(alpha.username, "");
        assert_eq!(v.password("alpha"), Some("legacy-pw"));
        assert_eq!(v.key_passphrase("alpha"), None);
        assert_eq!(v.get("alpha-key").unwrap().key_passphrase.as_deref(), Some("legacy-kp"));
        assert_eq!(v.key_passphrase("alpha-key"), Some("legacy-kp"));

        // 给旧条目补用户名后保存再读，新格式仍可正常读取。
        let mut updated = alpha.clone();
        updated.username = "root".into();
        v.set("alpha", updated);
        v.rename("alpha-key", "alpha 私钥口令改").unwrap();
        v.save().unwrap();
        let raw = std::fs::read(&path).unwrap();
        assert!(!String::from_utf8_lossy(&raw).contains("legacy-pw"));
        assert!(!String::from_utf8_lossy(&raw).contains("legacy-kp"));

        let v2 = Vault::open(&path, "master-pw").unwrap();
        assert_eq!(v2.get("alpha").unwrap().name, "root@10.0.0.1");
        assert_eq!(v2.username("alpha"), Some("root"));
        assert_eq!(v2.password("alpha"), Some("legacy-pw"));
        assert_eq!(v2.get("alpha-key").unwrap().name, "alpha 私钥口令改");
        assert_eq!(v2.key_passphrase("alpha-key"), Some("legacy-kp"));
    }

    #[test]
    fn database_debug_never_prints_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vault.bin");
        let mut v = Vault::create(&path, "master").unwrap();
        v.set("c", Credential::with_password("l", "u", "MY-SECRET-PW"));
        let dbg = format!("{v:?}");
        assert!(!dbg.contains("MY-SECRET-PW"), "{dbg}");
        assert!(!dbg.contains("master"), "{dbg}");
        assert!(dbg.contains("entries"), "{dbg}");
    }
    #[cfg(unix)]
    #[test]
    fn r7_change_master_password_rotates_and_creates_0600_bak() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vault.bin");
        let mut v = Vault::create(&path, "old-master").unwrap();
        v.set("cred-1", Credential::with_password("生产", "root", "secret-pw"));
        v.save().unwrap();
        let old_bytes = std::fs::read(&path).unwrap();

        // 错误旧密码：不改文件。
        let err = v.change_master_password("wrong-master", "new-master").unwrap_err().to_string();
        assert!(err.contains("旧主密码错误"), "{err}");
        assert_eq!(std::fs::read(&path).unwrap(), old_bytes, "旧密码错误不应修改 vault");
        // 空新密码拒绝。
        let err = v.change_master_password("old-master", "").unwrap_err().to_string();
        assert!(err.contains("不能为空"), "{err}");
        assert_eq!(std::fs::read(&path).unwrap(), old_bytes);

        // 成功修改：内存 key 更新、新密码可解、旧密码失效、bak 0600 且可用旧密码打开。
        v.change_master_password("old-master", "new-master").unwrap();
        let reloaded = Vault::open(&path, "new-master").unwrap();
        assert_eq!(reloaded.password("cred-1"), Some("secret-pw"));
        assert_eq!(reloaded.get("cred-1").unwrap().name, "生产");
        let err = Vault::open(&path, "old-master").unwrap_err().to_string();
        assert!(err.contains("主密码错误"), "{err}");
        // 内存 vault 继续保存也使用新 key。
        v.set("cred-2", Credential::with_password("备份", "ops", "pw2"));
        v.save().unwrap();
        let reloaded = Vault::open(&path, "new-master").unwrap();
        assert_eq!(reloaded.password("cred-2"), Some("pw2"));

        let bak = Vault::backup_path(&path);
        assert_eq!(bak.file_name().unwrap().to_string_lossy(), "vault.bin.bak");
        assert!(bak.exists(), "应生成 vault.bin.bak");
        let mode = std::fs::metadata(&bak).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "bak 应为 0600");
        let old_vault = Vault::open(&bak, "old-master").unwrap();
        assert_eq!(old_vault.password("cred-1"), Some("secret-pw"));
        assert!(!path.with_extension("bin.tmp").exists(), "临时文件应清理");

        // 轮换：再次修改覆盖旧 bak（新 bak 用上一版密码可解）。
        v.change_master_password("new-master", "third-master").unwrap();
        assert!(Vault::open(&path, "third-master").is_ok());
        assert!(Vault::open(&path, "new-master").is_err());
        let old_vault = Vault::open(&bak, "new-master").unwrap();
        assert_eq!(old_vault.password("cred-1"), Some("secret-pw"));
        assert!(Vault::open(&bak, "old-master").is_err(), "bak 应被覆盖为上一版");
    }

    #[test]
    fn r7_change_master_password_failure_cleans_temp_and_keeps_original() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vault.bin");
        let mut v = Vault::create(&path, "master").unwrap();
        v.set("c", Credential::with_password("n", "u", "p"));
        v.save().unwrap();
        let before = std::fs::read(&path).unwrap();
        // 让备份路径是目录，使 std::fs::copy 失败。
        let bak = Vault::backup_path(&path);
        std::fs::create_dir(&bak).unwrap();
        let err = v.change_master_password("master", "new").unwrap_err().to_string();
        assert!(err.contains("备份凭据库失败"), "{err}");
        assert!(!path.with_extension("bin.tmp").exists(), "失败应清理临时文件");
        assert_eq!(std::fs::read(&path).unwrap(), before, "原 vault 不变");
        let reopened = Vault::open(&path, "master").unwrap();
        assert_eq!(reopened.password("c"), Some("p"));
    }
}
