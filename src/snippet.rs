//! 快捷命令片段（R8）。
//!
//! * [`Snippet`] 为配置文件 `[[snippets]]` 的模型；
//! * [`validate_snippet`] / [`validate_snippets`] 校验名称非空唯一与内容不含 NUL；
//! * [`encode_snippet`] 把片段编码为发往远端的字节块序列（处理 bracketed paste 与回车）。

use alacritty_terminal::term::TermMode;
use serde::{Deserialize, Serialize};

fn default_send_newline() -> bool {
    true
}

fn is_true(v: &bool) -> bool {
    *v
}

/// 一条快捷命令片段。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snippet {
    /// 片段名称（非空且唯一）。
    #[serde(default)]
    pub name: String,
    /// 发送到远端的内容（不含 NUL）。
    #[serde(default)]
    pub payload: String,
    /// 发送后是否追加回车（单独 `\r`；默认 true）。
    #[serde(default = "default_send_newline", skip_serializing_if = "is_true")]
    pub send_newline: bool,
}

impl Default for Snippet {
    fn default() -> Self {
        Self { name: String::new(), payload: String::new(), send_newline: true }
    }
}

impl Snippet {
    /// 新建片段（默认发送回车）。
    pub fn new(name: impl Into<String>, payload: impl Into<String>) -> Self {
        Self { name: name.into(), payload: payload.into(), send_newline: true }
    }

    /// 展示名称（空名时回退为占位文本）。
    pub fn display_name(&self) -> String {
        let name = self.name.trim();
        if name.is_empty() {
            "（未命名）".to_string()
        } else {
            name.to_string()
        }
    }

    /// 内容预览：把控制字符替换为空格，避免破坏列表显示。
    pub fn preview(&self, max_chars: usize) -> String {
        let mut out = String::new();
        for (idx, c) in self.payload.chars().enumerate() {
            if idx >= max_chars {
                out.push('…');
                break;
            }
            if c.is_control() {
                out.push(' ');
            } else {
                out.push(c);
            }
        }
        out
    }
}

/// 校验单条片段；`ignore_index` 为编辑时的当前下标（不与自身比较重名）。
pub fn validate_snippet(
    snippet: &Snippet,
    existing: &[Snippet],
    ignore_index: Option<usize>,
) -> Result<(), String> {
    let name = snippet.name.trim();
    if name.is_empty() {
        return Err("快捷片段名称不能为空".to_string());
    }
    if existing.iter().enumerate().any(|(i, other)| Some(i) != ignore_index && other.name.trim() == name) {
        return Err(format!("快捷片段名称重复：{name}"));
    }
    if snippet.payload.contains('\0') {
        return Err(format!("快捷片段 “{name}” 的内容不能包含 NUL 字符"));
    }
    Ok(())
}

/// 校验全部片段（名称非空唯一、内容不含 NUL）。
pub fn validate_snippets(snippets: &[Snippet]) -> Result<(), String> {
    for (i, snippet) in snippets.iter().enumerate() {
        validate_snippet(snippet, snippets, Some(i))?;
    }
    Ok(())
}

/// 把片段编码为依次发送给远端的字节块。
///
/// * 远端开启 bracketed paste（`DECSET 2004`）时：先发送
///   [`crate::keys::bracketed_paste`] 包裹的 payload；若 `send_newline` 再**单独**发送 `\r`；
/// * 未开启 bracketed paste 时：发送 `payload` + `\r`（若 `send_newline`）；
/// * 其他情况只发送 `payload`。
pub fn encode_snippet(payload: &str, send_newline: bool, mode: &TermMode) -> Vec<Vec<u8>> {
    if mode.contains(TermMode::BRACKETED_PASTE) {
        let mut chunks = vec![crate::keys::bracketed_paste(payload)];
        if send_newline {
            chunks.push(vec![b'\r']);
        }
        chunks
    } else {
        let mut bytes = payload.as_bytes().to_vec();
        if send_newline {
            bytes.push(b'\r');
        }
        vec![bytes]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snippet_serde_defaults_and_roundtrip() {
        let s: Snippet = toml::from_str("name = \"ls\"\npayload = \"ls -la\"\n").unwrap();
        assert_eq!(s.name, "ls");
        assert_eq!(s.payload, "ls -la");
        assert!(s.send_newline, "send_newline 默认 true");
        let text = toml::to_string_pretty(&s).unwrap();
        assert!(!text.contains("send_newline"), "默认 true 不写出：{text}");
        let back: Snippet = toml::from_str(&text).unwrap();
        assert_eq!(back, s);
        let mut custom = s.clone();
        custom.send_newline = false;
        let text = toml::to_string_pretty(&custom).unwrap();
        assert!(text.contains("send_newline = false"), "{text}");
        assert_eq!(toml::from_str::<Snippet>(&text).unwrap(), custom);
        assert!(Snippet::default().send_newline);
    }

    #[test]
    fn snippet_validation_rejects_empty_duplicate_and_nul() {
        let ok = Snippet::new("deploy", "git pull");
        assert!(validate_snippet(&ok, &[], None).is_ok());
        let empty = Snippet::new("   ", "x");
        assert!(validate_snippet(&empty, &[], None).unwrap_err().contains("不能为空"));
        let dup = Snippet::new("deploy", "other");
        let existing = vec![ok.clone()];
        let err = validate_snippet(&dup, &existing, None).unwrap_err();
        assert!(err.contains("重复") && err.contains("deploy"), "{err}");
        // 编辑自身时允许保持同名。
        assert!(validate_snippet(&dup, &existing, Some(0)).is_ok());
        let nul = Snippet::new("bad", "abc\0def");
        assert!(validate_snippet(&nul, &[], None).unwrap_err().contains("NUL"));
        assert!(validate_snippets(std::slice::from_ref(&ok)).is_ok());
        assert!(validate_snippets(&[ok.clone(), ok.clone()]).unwrap_err().contains("重复"));
        let empty_name = Snippet::new("", "x");
        assert!(validate_snippets(&[empty_name]).unwrap_err().contains("不能为空"));
    }

    #[test]
    fn encode_snippet_bracketed_sends_wrap_then_separate_cr() {
        let bracketed = TermMode::BRACKETED_PASTE;
        let chunks = encode_snippet("echo hi", true, &bracketed);
        assert_eq!(chunks.len(), 2, "开启 bracketed paste 时应拆成包裹块 + 单独回车");
        assert_eq!(chunks[0], b"\x1b[200~echo hi\x1b[201~".to_vec());
        assert_eq!(chunks[1], vec![b'\r']);
        let chunks = encode_snippet("echo hi", false, &bracketed);
        assert_eq!(chunks, vec![b"\x1b[200~echo hi\x1b[201~".to_vec()]);
    }

    #[test]
    fn encode_snippet_plain_sends_payload_and_optional_cr() {
        let plain = TermMode::default();
        assert_eq!(encode_snippet("pwd", true, &plain), vec![b"pwd\r".to_vec()]);
        assert_eq!(encode_snippet("pwd", false, &plain), vec![b"pwd".to_vec()]);
        assert_eq!(encode_snippet("中文", true, &plain), vec![b"\xe4\xb8\xad\xe6\x96\x87\r".to_vec()]);
    }

    #[test]
    fn snippet_preview_sanitizes_control_chars() {
        let mut s = Snippet::new("x", "a\nb\x1b[31mc");
        assert!(!s.preview(10).contains('\n'));
        assert!(!s.preview(10).contains('\x1b'));
        s.payload = "abcdef".into();
        assert_eq!(s.preview(3), "abc…");
        assert_eq!(Snippet::new("", "").display_name(), "（未命名）");
    }
}
