//! 可配置按键的解析与匹配（唯一匹配实现）。
//!
//! 用于 `config.toml` 里的回滚键组与自定义按键覆盖：
//!
//! ```text
//! scrollback_keys = ["pgup", "pgdn", "home"]
//! scroll_line_keys = ["alt+up", "alt+down"]
//! ```
//!
//! 语法为 `<修饰键>+<主键>`，修饰键可以写多个（`ctrl+shift+x`），
//! 主键可以是单个字符（`u`）、`space`，也可以是功能键名（`pgup`、`home`……）。
//!
//! 匹配规则（v3.1）：
//! * 修饰键名不区分大小写（`CTRL` / `Ctrl` / `ctrl` 等价）；
//! * 字母按键**区分大小写**：大写 spec（`R`、`shift+r`，规范化为同一大写 chord）只匹配
//!   “大写语义事件”（`Char('A'..='Z')` 或小写字母 + SHIFT）；小写 spec 只匹配小写且无 SHIFT；
//! * 非字母符号/功能键按最终字符/KeyCode 精确比较并忽略 SHIFT 位；
//! * 数字键区分 Shift：`shift+1` 同时接受 CSI-u/kitty 的 `Char('1')+SHIFT` 与传统终端的
//!   `Char('!')+SHIFT`（`!@#$%^&*(` 对应 `1..=9`，`)` 对应 `0`），无 SHIFT 的 `!` 不命中；
//! * 除 Shift 外的修饰键（Ctrl/Alt/Super）必须精确相等。

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::platform::Platform;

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

/// 一个解析后的按键组合。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeySpec {
    /// 主键。
    pub code: KeyCode,
    /// 修饰键（字母 spec 规范化后，大写字母会带 SHIFT 语义位）。
    pub modifiers: KeyModifiers,
}

/// 仅保留常用四个修饰位。
fn mask(mods: KeyModifiers) -> KeyModifiers {
    (KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT | KeyModifiers::SUPER) & mods
}

/// 非 Shift 修饰位（匹配字母/非字母时都需要精确相等）。
fn non_shift(mods: KeyModifiers) -> KeyModifiers {
    mask(mods) & !KeyModifiers::SHIFT
}

/// 传统终端在 Shift+数字后上报的最终符号 → 原始数字。
fn shifted_digit_symbol(c: char) -> Option<char> {
    match c {
        '!' => Some('1'),
        '@' => Some('2'),
        '#' => Some('3'),
        '$' => Some('4'),
        '%' => Some('5'),
        '^' => Some('6'),
        '&' => Some('7'),
        '*' => Some('8'),
        '(' => Some('9'),
        ')' => Some('0'),
        _ => None,
    }
}

/// 事件是否具有“大写语义”：`Char('A'..='Z')` 或小写字母 + SHIFT。
pub fn effective_upper(event: &KeyEvent) -> bool {
    match event.code {
        KeyCode::Char(c) if c.is_ascii_uppercase() => true,
        KeyCode::Char(c) if c.is_ascii_lowercase() => event.modifiers.contains(KeyModifiers::SHIFT),
        _ => false,
    }
}

/// 事件是否具有“小写语义”：小写字母且不带 SHIFT。
pub fn effective_lower(event: &KeyEvent) -> bool {
    matches!(event.code, KeyCode::Char(c) if c.is_ascii_lowercase())
        && !event.modifiers.contains(KeyModifiers::SHIFT)
}

/// 把解析出的 code/modifiers 规范化：大写字母带 SHIFT 语义；`shift+小写字母` → 大写字母。
fn normalize_letter(code: KeyCode, modifiers: KeyModifiers) -> (KeyCode, KeyModifiers) {
    match code {
        KeyCode::Char(c) if c.is_ascii_uppercase() => (code, modifiers | KeyModifiers::SHIFT),
        KeyCode::Char(c) if c.is_ascii_lowercase() && modifiers.contains(KeyModifiers::SHIFT) => {
            (KeyCode::Char(c.to_ascii_uppercase()), modifiers)
        }
        _ => (code, modifiers),
    }
}

impl KeySpec {
    /// 构造一个不带修饰键的按键（字母大写时自动带上 Shift 语义）。
    pub fn plain(code: KeyCode) -> Self {
        let (code, modifiers) = normalize_letter(code, KeyModifiers::NONE);
        Self { code, modifiers }
    }

    /// 构造大写字母 chord（如 `R`、`shift+r` 规范化后的结果）。
    pub fn upper(c: char) -> Self {
        let upper = c.to_ascii_uppercase();
        Self { code: KeyCode::Char(upper), modifiers: KeyModifiers::SHIFT }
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
        let (code, modifiers) = normalize_letter(code, modifiers);
        Ok(Self { code, modifiers })
    }

    /// 判断按键事件是否命中该配置（唯一匹配实现）。
    pub fn matches(&self, event: &KeyEvent) -> bool {
        // 非 Shift 修饰键必须完全一致。
        if non_shift(self.modifiers) != non_shift(event.modifiers) {
            return false;
        }
        match self.code {
            KeyCode::Char(sc) if sc.is_ascii_alphabetic() => {
                let spec_upper = sc.is_ascii_uppercase() || self.modifiers.contains(KeyModifiers::SHIFT);
                if spec_upper {
                    if !effective_upper(event) {
                        return false;
                    }
                    matches!(event.code, KeyCode::Char(ec) if ec.eq_ignore_ascii_case(&sc))
                } else {
                    if !effective_lower(event) {
                        return false;
                    }
                    matches!(event.code, KeyCode::Char(ec) if ec == sc)
                }
            }
            // 空格需要区分 Shift（窗口 Mod+Shift+space 与无 Shift 不同）。
            KeyCode::Char(' ') => {
                self.code == event.code
                    && self.modifiers.contains(KeyModifiers::SHIFT)
                        == event.modifiers.contains(KeyModifiers::SHIFT)
            }
            // 数字同时接受 kitty/CSI-u 的 Shift+数字和传统终端的 Shift 后符号。
            // 符号形态仍要求事件带 SHIFT，因此无 SHIFT 的字面 `!` 不会误触 `shift+1`。
            KeyCode::Char(sc @ '0'..='9') => {
                let spec_shift = self.modifiers.contains(KeyModifiers::SHIFT);
                let event_shift = event.modifiers.contains(KeyModifiers::SHIFT);
                match event.code {
                    KeyCode::Char(ec) if ec == sc => spec_shift == event_shift,
                    KeyCode::Char(ec) => spec_shift && event_shift && shifted_digit_symbol(ec) == Some(sc),
                    _ => false,
                }
            }
            // 其余非字母沿用既有终端语义：最终字符/KeyCode 精确相等，忽略 SHIFT 位。
            _ => self.code == event.code,
        }
    }

    /// 可读的按键描述（按当前平台显示 Super 标签：macOS `Cmd`、Linux `Super`、Windows `Win`）。
    pub fn label(&self) -> String {
        self.label_for(Platform::current())
    }

    /// 可读的按键描述（显式注入平台，便于三平台标签单测与界面一致性）。
    pub fn label_for(&self, platform: Platform) -> String {
        let mut parts: Vec<String> = Vec::new();
        if self.modifiers.contains(KeyModifiers::CONTROL) {
            parts.push("Ctrl".to_string());
        }
        if self.modifiers.contains(KeyModifiers::ALT) {
            parts.push("Alt".to_string());
        }
        if self.modifiers.contains(KeyModifiers::SUPER) {
            parts.push(platform.super_key_label().to_string());
        }
        if self.modifiers.contains(KeyModifiers::SHIFT) {
            parts.push("Shift".to_string());
        }
        parts.push(key_label(self.code));
        parts.join("+")
    }
}

/// 自定义按键覆盖使用的规范按键组合（支持 super/ctrl/alt/shift 任意组合）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct KeyChord {
    pub code: KeyCode,
    pub modifiers: KeyModifiers,
}

impl KeyChord {
    /// 从已解析的 [`KeySpec`] 构造 chord；保留全部修饰键并规范字母大小写。
    pub fn from_spec(spec: &KeySpec) -> Result<Self, KeyParseError> {
        let (code, modifiers) = normalize_letter(spec.code, mask(spec.modifiers));
        Ok(KeyChord { code, modifiers })
    }

    /// 解析字符串并规范化为 chord。
    pub fn parse(input: &str) -> Result<Self, KeyParseError> {
        let spec = KeySpec::parse(input)?;
        Self::from_spec(&spec)
    }

    /// 转回 [`KeySpec`] 以便复用统一匹配器。
    pub fn to_spec(&self) -> KeySpec {
        KeySpec { code: self.code, modifiers: mask(self.modifiers) }
    }

    /// 是否带 Shift。
    pub fn shift(&self) -> bool {
        self.modifiers.contains(KeyModifiers::SHIFT)
    }

    /// 使用统一匹配器匹配事件。
    pub fn matches(&self, event: &KeyEvent) -> bool {
        self.to_spec().matches(event)
    }

    /// 界面显示的键名（含修饰键，如 `Ctrl+Shift+V`；单独大写字母显示为 `R`）。
    pub fn display(&self) -> String {
        self.display_for(Platform::current())
    }

    /// 按显式平台生成界面显示的键名。
    pub fn display_for(&self, platform: Platform) -> String {
        match (self.code, self.modifiers) {
            (KeyCode::Char(c), m) if m == KeyModifiers::NONE || m == KeyModifiers::SHIFT => c.to_string(),
            _ => self.to_spec().label_for(platform),
        }
    }
}

impl std::fmt::Display for KeyChord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.display())
    }
}

/// 解析主键。
fn parse_key_code(input: &str, key: &str) -> Result<KeyCode, KeyParseError> {
    // 单字符：保留字母大小写（符号同理）。
    let mut chars = key.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        return Ok(KeyCode::Char(c));
    }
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
            return Err(err(input, format!("未知的按键 \"{key}\"")));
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

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(code: KeyCode, mods: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, mods)
    }

    #[test]
    fn parses_ctrl_plus_letter() {
        let spec = KeySpec::parse("ctrl+o").unwrap();
        assert_eq!(spec.code, KeyCode::Char('o'));
        assert_eq!(spec.modifiers, KeyModifiers::CONTROL);
        assert!(spec.matches(&ev(KeyCode::Char('o'), KeyModifiers::CONTROL)));
    }

    #[test]
    fn modifier_names_are_case_insensitive_but_letters_are_not() {
        assert_eq!(KeySpec::parse("CTRL+o").unwrap(), KeySpec::parse("ctrl+o").unwrap());
        assert_eq!(
            KeySpec::parse("Ctrl+Shift+o").unwrap().modifiers,
            KeyModifiers::CONTROL | KeyModifiers::SHIFT
        );
        assert_ne!(KeySpec::parse("CTRL+O").unwrap(), KeySpec::parse("ctrl+o").unwrap());
        assert_eq!(KeySpec::parse("R").unwrap(), KeySpec::parse("shift+r").unwrap());
        assert_eq!(KeySpec::parse("CTRL+R").unwrap(), KeySpec::parse("Ctrl+shift+r").unwrap());
        assert_eq!(KeySpec::parse("R").unwrap().code, KeyCode::Char('R'));
        assert_eq!(KeySpec::parse("r").unwrap().code, KeyCode::Char('r'));
    }

    #[test]
    fn parses_space_and_named_keys() {
        assert_eq!(KeySpec::parse("ctrl+space").unwrap().code, KeyCode::Char(' '));
        assert_eq!(KeySpec::parse("pgup").unwrap().code, KeyCode::PageUp);
        assert_eq!(KeySpec::parse("PGUP").unwrap().code, KeyCode::PageUp);
        assert_eq!(KeySpec::parse("pgdn").unwrap().code, KeyCode::PageDown);
        assert_eq!(KeySpec::parse("home").unwrap().code, KeyCode::Home);
        assert_eq!(KeySpec::parse("alt+up").unwrap().code, KeyCode::Up);
        assert_eq!(KeySpec::parse("alt+up").unwrap().modifiers, KeyModifiers::ALT);
        assert_eq!(KeySpec::parse("f5").unwrap().code, KeyCode::F(5));
        assert_eq!(KeySpec::parse("F5").unwrap().code, KeyCode::F(5));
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
        assert!(!spec.matches(&ev(KeyCode::Char('O'), KeyModifiers::CONTROL | KeyModifiers::SHIFT)));
        assert!(!spec.matches(&ev(KeyCode::Char('O'), KeyModifiers::CONTROL)));
        assert!(!spec.matches(&ev(KeyCode::Char('o'), KeyModifiers::CONTROL | KeyModifiers::ALT)));
        assert!(!spec.matches(&ev(KeyCode::Char('o'), KeyModifiers::NONE)));
        assert!(spec.matches(&ev(KeyCode::Char('o'), KeyModifiers::CONTROL)));
    }

    #[test]
    fn letter_case_truth_table() {
        let lower = KeySpec::parse("r").unwrap();
        let upper = KeySpec::parse("R").unwrap();
        let shift_r = KeySpec::parse("shift+r").unwrap();
        assert_eq!(upper, shift_r);

        let events = [
            ev(KeyCode::Char('r'), KeyModifiers::NONE),
            ev(KeyCode::Char('R'), KeyModifiers::NONE),
            ev(KeyCode::Char('r'), KeyModifiers::SHIFT),
            ev(KeyCode::Char('R'), KeyModifiers::SHIFT),
        ];
        // 大写语义事件：Char('R') 无 SHIFT、Char('r')+SHIFT、Char('R')+SHIFT。
        let expected_upper = [false, true, true, true];
        for (event, want_upper) in events.iter().zip(expected_upper) {
            assert_eq!(lower.matches(event), !want_upper, "lower spec vs {event:?}");
            assert_eq!(upper.matches(event), want_upper, "upper spec vs {event:?}");
            assert_eq!(shift_r.matches(event), want_upper, "shift+r spec vs {event:?}");
        }
        // 真值表 4×2：effective_upper / effective_lower
        let expected_eff = [(false, true), (true, false), (true, false), (true, false)];
        for (event, (up, low)) in events.iter().zip(expected_eff) {
            assert_eq!(effective_upper(event), up, "{event:?}");
            assert_eq!(effective_lower(event), low, "{event:?}");
        }
        // 不同字母不匹配。
        assert!(!upper.matches(&ev(KeyCode::Char('A'), KeyModifiers::NONE)));
        assert!(!upper.matches(&ev(KeyCode::Char('a'), KeyModifiers::SHIFT)));
    }

    #[test]
    fn boundary_ctrl_r_and_question_mark() {
        // "CTRL+R" 是大写 R（Shift 语义），不匹配单纯 Ctrl+r。
        let ctrl_upper = KeySpec::parse("CTRL+R").unwrap();
        let ctrl_lower = KeySpec::parse("ctrl+r").unwrap();
        assert!(ctrl_upper.matches(&ev(KeyCode::Char('R'), KeyModifiers::CONTROL)));
        assert!(ctrl_upper.matches(&ev(KeyCode::Char('r'), KeyModifiers::CONTROL | KeyModifiers::SHIFT)));
        assert!(ctrl_upper.matches(&ev(KeyCode::Char('R'), KeyModifiers::CONTROL | KeyModifiers::SHIFT)));
        assert!(!ctrl_upper.matches(&ev(KeyCode::Char('r'), KeyModifiers::CONTROL)));
        assert!(ctrl_lower.matches(&ev(KeyCode::Char('r'), KeyModifiers::CONTROL)));
        assert!(!ctrl_lower.matches(&ev(KeyCode::Char('R'), KeyModifiers::CONTROL)));
        assert!(!ctrl_lower.matches(&ev(KeyCode::Char('r'), KeyModifiers::CONTROL | KeyModifiers::SHIFT)));

        // 符号键忽略 SHIFT 位（终端上报 `?` 常带 SHIFT）。
        let q = KeySpec::parse("?").unwrap();
        assert!(q.matches(&ev(KeyCode::Char('?'), KeyModifiers::NONE)));
        assert!(q.matches(&ev(KeyCode::Char('?'), KeyModifiers::SHIFT)));
        assert!(!q.matches(&ev(KeyCode::Char('?'), KeyModifiers::CONTROL)));
        // 功能键忽略 SHIFT，但 Ctrl/Alt 精确。
        let pgup = KeySpec::parse("shift+pgup").unwrap();
        assert!(pgup.matches(&ev(KeyCode::PageUp, KeyModifiers::NONE)));
        assert!(pgup.matches(&ev(KeyCode::PageUp, KeyModifiers::SHIFT)));
        assert!(!pgup.matches(&ev(KeyCode::PageUp, KeyModifiers::ALT)));
    }

    #[test]
    fn shift_digits_match_csi_u_and_legacy_symbol_forms_without_unshifted_conflict() {
        let shifted_symbols = [
            ('!', '1'),
            ('@', '2'),
            ('#', '3'),
            ('$', '4'),
            ('%', '5'),
            ('^', '6'),
            ('&', '7'),
            ('*', '8'),
            ('(', '9'),
            (')', '0'),
        ];
        for base in [KeyModifiers::ALT, KeyModifiers::CONTROL | KeyModifiers::ALT, KeyModifiers::SUPER] {
            let mods = base | KeyModifiers::SHIFT;
            let wrong_mod =
                if base.contains(KeyModifiers::SUPER) { KeyModifiers::CONTROL } else { KeyModifiers::SUPER };
            let prefix = match base {
                m if m == KeyModifiers::ALT => "alt+",
                m if m == KeyModifiers::CONTROL | KeyModifiers::ALT => "ctrl+alt+",
                m if m == KeyModifiers::SUPER => "super+",
                _ => unreachable!(),
            };
            for (symbol, digit) in shifted_symbols {
                // 与窗口 Mod 层一致：除 Shift 外的修饰键必须精确匹配。
                let spec = KeySpec::parse(&format!("{prefix}shift+{digit}")).unwrap();
                assert_eq!(spec.code, KeyCode::Char(digit));
                assert_eq!(spec.modifiers, mods);
                assert!(
                    spec.label().contains("Shift+") && spec.label().ends_with(digit),
                    "unexpected label {} for {prefix}shift+{digit}",
                    spec.label()
                );
                assert!(spec.matches(&ev(KeyCode::Char(digit), mods)), "{base:?} + shift+{digit}");
                assert!(spec.matches(&ev(KeyCode::Char(symbol), mods)), "{base:?} + {symbol}+SHIFT");
                assert!(
                    !spec.matches(&ev(KeyCode::Char(symbol), base)),
                    "{base:?} 下无 SHIFT 的字面 {symbol} 不应命中 shift+{digit}"
                );
                assert!(
                    !spec.matches(&ev(KeyCode::Char(symbol), mods | wrong_mod)),
                    "非 Shift 修饰必须精确相等"
                );
            }
        }

        // `shift+1` 解析为数字 + SHIFT，标签保持 Shift+1 而不是传统符号 `!`。
        let plain_shift_one = KeySpec::parse("shift+1").unwrap();
        assert_eq!(plain_shift_one.code, KeyCode::Char('1'));
        assert_eq!(plain_shift_one.modifiers, KeyModifiers::SHIFT);
        assert_eq!(plain_shift_one.label(), "Shift+1");
        assert!(plain_shift_one.matches(&ev(KeyCode::Char('1'), KeyModifiers::SHIFT)));
        assert!(plain_shift_one.matches(&ev(KeyCode::Char('!'), KeyModifiers::SHIFT)));
        assert!(!plain_shift_one.matches(&ev(KeyCode::Char('!'), KeyModifiers::NONE)));

        // 无 SHIFT 的数字 spec 不接受 Shift 最终符号或 Shift+数字。
        let plain_one = KeySpec::parse("1").unwrap();
        assert!(plain_one.matches(&ev(KeyCode::Char('1'), KeyModifiers::NONE)));
        assert!(!plain_one.matches(&ev(KeyCode::Char('1'), KeyModifiers::SHIFT)));
        assert!(!plain_one.matches(&ev(KeyCode::Char('!'), KeyModifiers::NONE)));
        assert!(!plain_one.matches(&ev(KeyCode::Char('!'), KeyModifiers::SHIFT)));

        // 字面符号 spec 保留既有“忽略 Shift 位”语义，与数字 spec 不同。
        let bang = KeySpec::parse("!").unwrap();
        assert_eq!(bang.code, KeyCode::Char('!'));
        assert_eq!(bang.label(), "!");
        assert!(bang.matches(&ev(KeyCode::Char('!'), KeyModifiers::NONE)));
        assert!(bang.matches(&ev(KeyCode::Char('!'), KeyModifiers::SHIFT)));
    }

    #[test]
    fn key_chords_normalize_and_support_full_modifiers() {
        let r = KeyChord::parse("R").unwrap();
        let shift_r = KeyChord::parse("shift+r").unwrap();
        assert_eq!(r, shift_r);
        assert_eq!(r, KeyChord { code: KeyCode::Char('R'), modifiers: KeyModifiers::SHIFT });
        assert_eq!(
            KeyChord::parse("r").unwrap(),
            KeyChord { code: KeyCode::Char('r'), modifiers: KeyModifiers::NONE }
        );
        assert_eq!(
            KeyChord::parse("?").unwrap(),
            KeyChord { code: KeyCode::Char('?'), modifiers: KeyModifiers::NONE }
        );
        assert!(r.matches(&ev(KeyCode::Char('R'), KeyModifiers::NONE)));
        assert!(r.matches(&ev(KeyCode::Char('r'), KeyModifiers::SHIFT)));
        assert!(!r.matches(&ev(KeyCode::Char('r'), KeyModifiers::NONE)));
        assert_eq!(
            KeyChord::parse("ctrl+alt+shift+r").unwrap().modifiers,
            KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT
        );
        assert_eq!(KeyChord::parse("super+v").unwrap().modifiers, KeyModifiers::SUPER);
        assert_eq!(KeyChord::parse("shift+space").unwrap().modifiers, KeyModifiers::SHIFT);
        assert!(KeyChord::parse("alt+up").is_ok());
        assert!(KeyChord::parse("shift+pgup").is_ok());
        assert_eq!(KeyChord::parse("ctrl+r").unwrap().display(), "Ctrl+R");
        assert_eq!(r.display(), "R");
        assert_eq!(KeyChord::parse("?").unwrap().display(), "?");
    }

    #[test]
    fn label_is_readable() {
        assert_eq!(KeySpec::parse("ctrl+o").unwrap().label(), "Ctrl+O");
        assert_eq!(KeySpec::parse("ctrl+space").unwrap().label(), "Ctrl+Space");
        assert_eq!(KeySpec::parse("alt+up").unwrap().label(), "Alt+Up");
        assert_eq!(KeySpec::parse("pgup").unwrap().label(), "PgUp");
        assert_eq!(KeySpec::parse("shift+1").unwrap().label(), "Shift+1");
        assert_eq!(KeySpec::parse("!").unwrap().label(), "!");
    }

    #[test]
    fn super_labels_follow_platform_and_never_mix() {
        let spec = KeySpec::parse("super+c").unwrap();
        assert_eq!(spec.label_for(Platform::MacOs), "Cmd+C");
        assert_eq!(spec.label_for(Platform::Linux), "Super+C");
        assert_eq!(spec.label_for(Platform::Windows), "Win+C");
        // `cmd` 只是 `super` 的输入别名，显示始终跟随实际平台（Linux 不得显示 Cmd）。
        let alias = KeySpec::parse("cmd+c").unwrap();
        assert_eq!(alias.label_for(Platform::MacOs), "Cmd+C");
        assert_eq!(alias.label_for(Platform::Linux), "Super+C");
        assert_eq!(alias.label_for(Platform::Windows), "Win+C");
        let chord = KeyChord::parse("super+shift+v").unwrap();
        assert_eq!(chord.display_for(Platform::MacOs), "Cmd+Shift+V");
        assert_eq!(chord.display_for(Platform::Linux), "Super+Shift+V");
        assert_eq!(chord.display_for(Platform::Windows), "Win+Shift+V");
        let pgup = KeySpec::parse("super+pgup").unwrap();
        assert_eq!(pgup.label_for(Platform::MacOs), "Cmd+PgUp");
        assert_eq!(pgup.label_for(Platform::Linux), "Super+PgUp");
        assert_eq!(pgup.label_for(Platform::Windows), "Win+PgUp");
    }

    #[test]
    fn parse_specs_skips_broken_entries() {
        let list = vec!["ctrl+o".to_string(), "bogus++".to_string(), "pgup".to_string()];
        let (specs, errors) = parse_specs(&list);
        assert_eq!(specs.len(), 2);
        assert_eq!(errors.len(), 1);
    }

    #[test]
    fn plain_single_keys_parse_for_scrollback_lists() {
        // 回滚键组里常用的无修饰单键与组合键仍能正常解析。
        assert_eq!(KeySpec::parse("pgup").unwrap(), KeySpec::plain(KeyCode::PageUp));
        assert_eq!(KeySpec::parse("enter").unwrap(), KeySpec::plain(KeyCode::Enter));
        assert_eq!(KeySpec::parse("shift+pgup").unwrap().modifiers, KeyModifiers::SHIFT);
        assert!(KeySpec::parse("ctrl+alt+o").is_ok());
        assert!(KeySpec::parse("alt+o").is_ok());
        assert!(KeySpec::parse("ctrl+nope").is_err());
    }
}
