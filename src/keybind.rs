//! 可配置按键的解析与匹配。
//!
//! 用于 `config.toml` 里的 leader 键与回滚键：
//!
//! ```text
//! leader = "ctrl+o"          # Ctrl+O
//! scrollback_keys = ["pgup", "pgdn", "home"]
//! scroll_line_keys = ["alt+up", "alt+down"]
//! ```
//!
//! 语法为 `<修饰键>+<主键>`，修饰键可以写多个（`ctrl+shift+x`），
//! 主键可以是单个字符（`o`）、`space`，也可以是功能键名（`pgup`、`home`……）。
//!
//! 字母**不区分大小写**：`"CTRL+O"` 与 `"ctrl+o"` 等价。

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// 按键解析失败。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyParseError {
    /// 原始输入。
    pub input: String,
    /// 失败原因（中文）。
    pub reason: String,
}

impl std::fmt::Display for KeyParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "无效的按键配置 \"{}\"：{}", self.input, self.reason)
    }
}

impl std::error::Error for KeyParseError {}

fn err(input: &str, reason: impl Into<String>) -> KeyParseError {
    KeyParseError { input: input.to_string(), reason: reason.into() }
}

/// 一个可配置的按键组合。
///
/// 修饰键（Ctrl / Alt / Shift / Super）与按键事件**精确匹配**：
/// 配置里写了 `ctrl+o`，那么 `Ctrl+Shift+O` 不会命中，
/// `Alt+Ctrl+O` 也不会命中。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeySpec {
    /// 主键。
    pub code: KeyCode,
    /// 修饰键。
    pub modifiers: KeyModifiers,
}

impl KeySpec {
    /// 构造一个不带修饰键的按键。
    pub fn plain(code: KeyCode) -> Self {
        Self { code, modifiers: KeyModifiers::NONE }
    }

    /// 解析按键配置字符串。
    ///
    /// 失败时返回带中文原因的 [`KeyParseError`]。
    pub fn parse(input: &str) -> Result<Self, KeyParseError> {
        let raw = input.trim();
        if raw.is_empty() {
            return Err(err(raw, "按键不能为空"));
        }
        let parts: Vec<&str> = raw.split('+').map(|p| p.trim()).collect();
        let (key_part, modifier_parts) = parts.split_last().expect("split_last 至少返回一个元素");
        if key_part.is_empty() {
            return Err(err(raw, "缺少主键"));
        }

        let mut modifiers = KeyModifiers::NONE;
        for part in modifier_parts {
            if part.is_empty() {
                return Err(err(raw, "修饰键不能为空"));
            }
            match part.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => modifiers |= KeyModifiers::CONTROL,
                "alt" | "opt" | "option" => modifiers |= KeyModifiers::ALT,
                "shift" => modifiers |= KeyModifiers::SHIFT,
                "super" | "cmd" | "command" | "meta" => modifiers |= KeyModifiers::SUPER,
                other => return Err(err(raw, format!("未知的修饰键 \"{other}\""))),
            }
        }

        let code = parse_key_code(raw, key_part)?;
        Ok(Self { code, modifiers })
    }

    /// 判断按键事件是否命中该配置。
    pub fn matches(&self, event: &KeyEvent) -> bool {
        let code_ok = match (self.code, event.code) {
            (KeyCode::Char(a), KeyCode::Char(b)) => a.eq_ignore_ascii_case(&b),
            (a, b) => a == b,
        };
        if !code_ok {
            return false;
        }
        // 修饰键必须完全一致，避免 Ctrl+O 命中 Ctrl+Shift+O。
        // 只比较四个常用修饰位，忽略平台附加的其它位。
        mask(event.modifiers) == mask(self.modifiers)
    }

    /// 可读的按键描述（用于界面提示与文档）。
    pub fn label(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if self.modifiers.contains(KeyModifiers::CONTROL) {
            parts.push("Ctrl".to_string());
        }
        if self.modifiers.contains(KeyModifiers::ALT) {
            parts.push("Alt".to_string());
        }
        if self.modifiers.contains(KeyModifiers::SHIFT) {
            parts.push("Shift".to_string());
        }
        if self.modifiers.contains(KeyModifiers::SUPER) {
            parts.push("Cmd".to_string());
        }
        parts.push(key_label(self.code));
        parts.join("+")
    }
}

/// 只保留常用修饰位（忽略平台附加位）。
fn mask(mods: KeyModifiers) -> KeyModifiers {
    (KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT | KeyModifiers::SUPER) & mods
}

/// 解析主键。
fn parse_key_code(input: &str, key: &str) -> Result<KeyCode, KeyParseError> {
    let lower = key.to_ascii_lowercase();
    let code = match lower.as_str() {
        "space" => KeyCode::Char(' '),
        "enter" | "return" => KeyCode::Enter,
        "tab" => KeyCode::Tab,
        "backtab" => KeyCode::BackTab,
        "esc" | "escape" => KeyCode::Esc,
        "backspace" => KeyCode::Backspace,
        "insert" => KeyCode::Insert,
        "delete" | "del" => KeyCode::Delete,
        "up" => KeyCode::Up,
        "down" => KeyCode::Down,
        "left" => KeyCode::Left,
        "right" => KeyCode::Right,
        "home" => KeyCode::Home,
        "end" => KeyCode::End,
        "pgup" | "pageup" => KeyCode::PageUp,
        "pgdn" | "pagedown" => KeyCode::PageDown,
        _ => {
            // 功能键 F1 ~ F12。
            if let Some(rest) = lower.strip_prefix('f') {
                if let Ok(n) = rest.parse::<u8>() {
                    if (1..=12).contains(&n) {
                        return Ok(KeyCode::F(n));
                    }
                }
            }
            let mut chars = lower.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) => KeyCode::Char(c),
                _ => return Err(err(input, format!("未知的按键 \"{key}\""))),
            }
        }
    };
    Ok(code)
}

/// 按键的可读名称。
fn key_label(code: KeyCode) -> String {
    match code {
        KeyCode::Char(' ') => "Space".to_string(),
        KeyCode::Char(c) => c.to_ascii_uppercase().to_string(),
        KeyCode::Enter => "Enter".to_string(),
        KeyCode::Tab => "Tab".to_string(),
        KeyCode::BackTab => "Shift+Tab".to_string(),
        KeyCode::Esc => "Esc".to_string(),
        KeyCode::Backspace => "Bksp".to_string(),
        KeyCode::Insert => "Insert".to_string(),
        KeyCode::Delete => "Delete".to_string(),
        KeyCode::Up => "Up".to_string(),
        KeyCode::Down => "Down".to_string(),
        KeyCode::Left => "Left".to_string(),
        KeyCode::Right => "Right".to_string(),
        KeyCode::Home => "Home".to_string(),
        KeyCode::End => "End".to_string(),
        KeyCode::PageUp => "PgUp".to_string(),
        KeyCode::PageDown => "PgDn".to_string(),
        KeyCode::F(n) => format!("F{n}"),
        KeyCode::Null => "Null".to_string(),
        KeyCode::CapsLock => "CapsLock".to_string(),
        KeyCode::ScrollLock => "ScrollLock".to_string(),
        KeyCode::NumLock => "NumLock".to_string(),
        KeyCode::PrintScreen => "PrtSc".to_string(),
        KeyCode::Pause => "Pause".to_string(),
        KeyCode::Menu => "Menu".to_string(),
        KeyCode::KeypadBegin => "KeypadBegin".to_string(),
        KeyCode::Media(_) => "Media".to_string(),
        KeyCode::Modifier(_) => "Modifier".to_string(),
    }
}

/// 批量解析按键列表，返回解析结果与错误信息。
///
/// 出错的条目会被跳过（调用方可以据此回退到默认值并提示用户）。
pub fn parse_specs(list: &[String]) -> (Vec<KeySpec>, Vec<String>) {
    let mut specs = Vec::new();
    let mut errors = Vec::new();
    for item in list {
        match KeySpec::parse(item) {
            Ok(spec) => specs.push(spec),
            Err(e) => errors.push(e.to_string()),
        }
    }
    (specs, errors)
}

/// 解析 leader 键。
///
/// leader 必须是 **Ctrl + 某个键**（例如 `ctrl+o`、`ctrl+space`、`ctrl+b`），
/// 其它修饰键（Alt/Shift/Super）不允许，避免与终端/系统快捷键冲突。
pub fn parse_leader(spec: &str) -> Result<KeySpec, KeyParseError> {
    let parsed = KeySpec::parse(spec)?;
    if !parsed.modifiers.contains(KeyModifiers::CONTROL) {
        return Err(KeyParseError {
            input: spec.to_string(),
            reason: "leader 键必须带 Ctrl（例如 \"ctrl+o\"）".to_string(),
        });
    }
    let extra = parsed.modifiers & (KeyModifiers::ALT | KeyModifiers::SHIFT | KeyModifiers::SUPER);
    if !extra.is_empty() {
        return Err(KeyParseError {
            input: spec.to_string(),
            reason: "leader 键只允许 Ctrl+某键（例如 \"ctrl+o\"）".to_string(),
        });
    }
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ctrl_plus_letter() {
        let spec = KeySpec::parse("ctrl+o").unwrap();
        assert_eq!(spec.code, KeyCode::Char('o'));
        assert_eq!(spec.modifiers, KeyModifiers::CONTROL);
        assert!(spec.matches(&KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL)));
    }

    #[test]
    fn parsing_is_case_insensitive() {
        let a = KeySpec::parse("CTRL+O").unwrap();
        let b = KeySpec::parse("ctrl+o").unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn parses_space_and_named_keys() {
        assert_eq!(KeySpec::parse("ctrl+space").unwrap().code, KeyCode::Char(' '));
        assert_eq!(KeySpec::parse("pgup").unwrap().code, KeyCode::PageUp);
        assert_eq!(KeySpec::parse("pgdn").unwrap().code, KeyCode::PageDown);
        assert_eq!(KeySpec::parse("home").unwrap().code, KeyCode::Home);
        assert_eq!(KeySpec::parse("alt+up").unwrap().code, KeyCode::Up);
        assert_eq!(KeySpec::parse("alt+up").unwrap().modifiers, KeyModifiers::ALT);
        assert_eq!(KeySpec::parse("f5").unwrap().code, KeyCode::F(5));
    }

    #[test]
    fn invalid_config_has_clear_error() {
        let e = KeySpec::parse("ctrl+").unwrap_err();
        assert!(e.to_string().contains("无效的按键配置"), "{e}");
        let e = KeySpec::parse("hyper+o").unwrap_err();
        assert!(e.to_string().contains("未知的修饰键"), "{e}");
        let e = KeySpec::parse("ctrl+nosuchkey").unwrap_err();
        assert!(e.to_string().contains("未知的按键"), "{e}");
        let e = KeySpec::parse("  ").unwrap_err();
        assert!(e.to_string().contains("不能为空"), "{e}");
    }

    #[test]
    fn modifiers_must_match_exactly() {
        let spec = KeySpec::parse("ctrl+o").unwrap();
        assert!(
            !spec.matches(&KeyEvent::new(KeyCode::Char('O'), KeyModifiers::CONTROL | KeyModifiers::SHIFT))
        );
        assert!(!spec.matches(&KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL | KeyModifiers::ALT)));
        assert!(!spec.matches(&KeyEvent::new(KeyCode::Char('o'), KeyModifiers::NONE)));
    }

    #[test]
    fn label_is_readable() {
        assert_eq!(KeySpec::parse("ctrl+o").unwrap().label(), "Ctrl+O");
        assert_eq!(KeySpec::parse("ctrl+space").unwrap().label(), "Ctrl+Space");
        assert_eq!(KeySpec::parse("alt+up").unwrap().label(), "Alt+Up");
        assert_eq!(KeySpec::parse("pgup").unwrap().label(), "PgUp");
    }

    #[test]
    fn parse_specs_skips_broken_entries() {
        let list = vec!["ctrl+o".to_string(), "bogus++".to_string(), "pgup".to_string()];
        let (specs, errors) = parse_specs(&list);
        assert_eq!(specs.len(), 2);
        assert_eq!(errors.len(), 1);
    }

    #[test]
    fn leader_requires_ctrl_only() {
        assert!(parse_leader("ctrl+o").is_ok());
        assert!(parse_leader("ctrl+space").is_ok());
        assert!(parse_leader("ctrl+b").is_ok());
        assert!(parse_leader("CTRL+O").is_ok());

        let e = parse_leader("ctrl+alt+o").unwrap_err();
        assert!(e.to_string().contains("只允许 Ctrl"), "{e}");
        let e = parse_leader("alt+o").unwrap_err();
        assert!(e.to_string().contains("必须带 Ctrl"), "{e}");
        let e = parse_leader("ctrl+nope").unwrap_err();
        assert!(e.to_string().contains("未知的按键"), "{e}");
    }
}
