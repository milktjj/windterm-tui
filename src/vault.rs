//! 凭据保险库。
//!
//! * 主密码经 **Argon2id** 派生 32 字节密钥；
//! * 凭据 JSON 经 **ChaCha20-Poly1305**（AEAD）加密后落盘；
//! * 文件头保存 salt / nonce / KDF 参数，文件权限 0600；
//! * 任何地方都不会把明文密码写进日志、报错或 git 历史。

use std::collections::BTreeMap;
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

/// 单条凭据。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Credential {
    /// 展示用标签，例如 `root@10.0.0.1`。
    pub label: String,
    /// 登录密码（可选）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    /// 私钥口令（可选）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_passphrase: Option<String>,
}

impl Credential {
    pub fn new(label: impl Into<String>) -> Self {
        Self { label: label.into(), password: None, key_passphrase: None }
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
        f.debug_struct("Vault")
            .field("path", &self.path)
            .field("entries", &self.entries.len())
            .finish()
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
    let params = Params::new(m_cost, t_cost, p_cost, Some(KEY_LEN))
        .map_err(|e| anyhow!("Argon2 参数非法: {e}"))?;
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
        vault.key = derive_key(
            master_password.as_bytes(),
            &vault.salt,
            vault.m_cost,
            vault.t_cost,
            vault.p_cost,
        )?;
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
        let vault_plain: VaultPlain = serde_json::from_slice(&plain)
            .map_err(|_| anyhow!("凭据库内容解析失败"))?;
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

    /// 取出凭据。
    pub fn get(&self, id: &str) -> Option<&Credential> {
        self.entries.get(id)
    }

    /// 取出某条凭据的密码。
    pub fn password(&self, id: &str) -> Option<&str> {
        self.entries.get(id).and_then(|c| c.password.as_deref())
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
        v.set(
            "cred-1",
            Credential {
                label: "root@host".into(),
                password: Some("s3cret".into()),
                key_passphrase: None,
            },
        );
        v.save().unwrap();

        let v2 = Vault::open(&path, "master-pw").unwrap();
        assert_eq!(v2.len(), 1);
        assert_eq!(v2.password("cred-1"), Some("s3cret"));
        assert_eq!(v2.get("cred-1").unwrap().label, "root@host");
    }

    #[test]
    fn wrong_master_password_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vault.bin");
        let mut v = Vault::create(&path, "right").unwrap();
        v.set("c", Credential { label: "l".into(), password: Some("p".into()), key_passphrase: None });
        v.save().unwrap();

        let err = Vault::open(&path, "wrong").unwrap_err().to_string();
        assert!(err.contains("主密码错误"), "unexpected error: {err}");
    }

    #[test]
    fn plaintext_never_hits_the_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vault.bin");
        let mut v = Vault::create(&path, "master").unwrap();
        v.set(
            "c",
            Credential { label: "l".into(), password: Some("TOPSECRETPW".into()), key_passphrase: None },
        );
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
}
