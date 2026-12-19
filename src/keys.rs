//! 键盘事件 → 远端终端字节序列的编码器。
//!
//! 该模块不依赖 SSH，也不依赖 TUI，可以独立单元测试。
//!
//! 编码规则遵循 xterm / VT100 常规：
//! * 普通字符按 UTF-8 编码；
//! * `Ctrl+字母` 编码为 C0 控制码（`Ctrl+A` → `0x01`）；
//! * `Alt+可打印字符` 前置 `ESC`；
//! * 方向键 / Home / End / Insert / Delete / PgUp / PgDn / F1–F12 带 Shift/Ctrl/Alt 时使用
//!   标准 xterm 修饰序列（`CSI 1;{mod}{final}` 或 `CSI {n};{mod}~`，`mod = 1 + Shift + 2×Alt + 4×Ctrl`）；
//! * `Command（SUPER）` 组合**不会**转发给远端（留给本地应用，例如复制 / 粘贴）；
//! * 方向键在 **application cursor mode**（`DECCKM`）下使用 `SS3`（`ESC O A`），
//!   无修饰时 `ESC O A`，带修饰时按 xterm 改用 `CSI 1;{mod}A`；否则使用 CSI（`ESC [ A`）；
//! * `Home` / `End` 在 **application keypad mode** 下无修饰使用 `SS3`（`ESC O H/F`），带修饰使用 CSI；
//! * 欧洲键盘 AltGr 通常上报 `CONTROL|ALT` + 可打印字符：此时直接发送字符本身（不加 ESC、
//!   不转 C0 控制码）。现代终端无法仅凭 modifier 区分 AltGr 与真实 Ctrl+Alt，因此
//!   `Ctrl+Alt+可打印字符` 优先保证文本输入正确；窗口层 `Ctrl+Alt` 绑定仍可能与其冲突。

use alacritty_terminal::term::TermMode;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// AltGr 与 Ctrl+Alt 窗口 Mod 的架构取舍说明（帮助/文档共用）。
pub const ALTGR_NOTE: &str =
    "AltGr/欧洲键位：Ctrl+Alt+可打印字符优先作为字符本身发送；Ctrl+Alt 窗口 Mod 与 AltGr 冲突，建议优先选 Alt 或 Super。";

/// 把一个按键事件编码为要发送给远端的字节序列。
///
/// 返回 `None` 表示该按键不应被转发（例如未处理的按键）。
///
/// **Command（macOS 的 `Cmd` / Windows 键）组合不会转发给远端**：
/// 它们留给本地应用处理（复制 / 粘贴等），否则 `Cmd+C` 会被远端当成 `Ctrl+C`
/// 甚至插入一段乱码。
pub fn encode_key(event: &KeyEvent, mode: &TermMode) -> Option<Vec<u8>> {
    // Command / Cmd 组合保留给本地应用。
    if event.modifiers.contains(KeyModifiers::SUPER) {
        return None;
    }
    // AltGr 优先：现代终端通常把 AltGr 上报为 CONTROL|ALT。优先保证 @、€、{} 等文本输入，
    // 不再把 Ctrl+Alt+字母转为 C0 控制码，也不加 ALT 的 ESC 前缀。
    if is_altgr_printable(event) {
        if let KeyCode::Char(c) = event.code {
            let mut buf = [0u8; 4];
            return Some(c.encode_utf8(&mut buf).as_bytes().to_vec());
        }
    }
    let ctrl = event.modifiers.contains(KeyModifiers::CONTROL);
    let alt = event.modifiers.contains(KeyModifiers::ALT);
    let special_mods = event.modifiers & (KeyModifiers::SHIFT | KeyModifiers::CONTROL | KeyModifiers::ALT);

    let base: Vec<u8> = match event.code {
        KeyCode::Char(c) => {
            if ctrl {
                // Ctrl+字母 → C0 控制码；Ctrl+其他可见字符按 xterm 惯例处理。
                match c.to_ascii_lowercase() {
                    'a'..='z' => Some(vec![(c.to_ascii_lowercase() as u8) - b'a' + 1]),
                    ' ' => Some(vec![0x00]),
                    '[' => Some(vec![0x1b]),
                    '\\' => Some(vec![0x1c]),
                    ']' => Some(vec![0x1d]),
                    '^' => Some(vec![0x1e]),
                    '_' => Some(vec![0x1f]),
                    '?' => Some(vec![0x7f]),
                    _ => None,
                }
            } else {
                let mut buf = [0u8; 4];
                Some(c.encode_utf8(&mut buf).as_bytes().to_vec())
            }
        }
        KeyCode::Enter => Some(vec![b'\r']),
        KeyCode::Tab => {
            // Shift+Tab 使用常见 CSI Z；Ctrl+Tab 无统一标准，保持安全的 \t，不自行发明序列。
            if event.modifiers.contains(KeyModifiers::SHIFT)
                && !event.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
            {
                Some(b"\x1b[Z".to_vec())
            } else {
                Some(vec![b'\t'])
            }
        }
        KeyCode::BackTab => Some(b"\x1b[Z".to_vec()),
        KeyCode::Backspace => Some(vec![0x7f]),
        KeyCode::Esc => Some(vec![0x1b]),
        // 上述特殊键已在 xterm 修饰序列中携带 Alt，返回时不再叠加 ESC 前缀。
        KeyCode::Up | KeyCode::Down | KeyCode::Right | KeyCode::Left => {
            return Some(encode_cursor_key(event.code, mode, special_mods));
        }
        KeyCode::Home | KeyCode::End => {
            return Some(encode_home_end(event.code, mode, special_mods));
        }
        KeyCode::Insert => return Some(encode_tilde_key(2, special_mods)),
        KeyCode::Delete => return Some(encode_tilde_key(3, special_mods)),
        KeyCode::PageUp => return Some(encode_tilde_key(5, special_mods)),
        KeyCode::PageDown => return Some(encode_tilde_key(6, special_mods)),
        KeyCode::F(n @ 1..=4) => return Some(encode_f1_f4(n, special_mods)),
        KeyCode::F(n @ 5..=12) => return Some(encode_f5_f12(n, special_mods)),
        KeyCode::Null => Some(vec![0]),
        _ => None,
    }?;

    // 仅普通字符/Enter/Tab 等非 xterm-modifier 序列走 ESC 前缀；AltGr 已在上方提前返回。
    if alt && event.code != KeyCode::Esc {
        let mut out = vec![0x1b];
        out.extend_from_slice(&base);
        Some(out)
    } else {
        Some(base)
    }
}

/// 是否为 AltGr 可打印字符事件（SUPER 已由调用方排除）。
fn is_altgr_printable(event: &KeyEvent) -> bool {
    event.modifiers.contains(KeyModifiers::CONTROL)
        && event.modifiers.contains(KeyModifiers::ALT)
        && matches!(event.code, KeyCode::Char(c) if !c.is_control())
}

/// xterm 修饰编码：`1 + Shift(1) + Alt(2) + Ctrl(4)`。
fn xterm_modifier(modifiers: KeyModifiers) -> u8 {
    let mut value = 1u8;
    if modifiers.contains(KeyModifiers::SHIFT) {
        value += 1;
    }
    if modifiers.contains(KeyModifiers::ALT) {
        value += 2;
    }
    if modifiers.contains(KeyModifiers::CONTROL) {
        value += 4;
    }
    value
}

fn encode_cursor_key(code: KeyCode, mode: &TermMode, modifiers: KeyModifiers) -> Vec<u8> {
    let final_byte = match code {
        KeyCode::Up => b'A',
        KeyCode::Down => b'B',
        KeyCode::Right => b'C',
        KeyCode::Left => b'D',
        _ => return Vec::new(),
    };
    if modifiers.is_empty() {
        if mode.contains(TermMode::APP_CURSOR) {
            vec![0x1b, b'O', final_byte]
        } else {
            vec![0x1b, b'[', final_byte]
        }
    } else {
        format!("\x1b[1;{}{}", xterm_modifier(modifiers), final_byte as char).into_bytes()
    }
}

fn encode_home_end(code: KeyCode, mode: &TermMode, modifiers: KeyModifiers) -> Vec<u8> {
    let final_byte = match code {
        KeyCode::Home => b'H',
        KeyCode::End => b'F',
        _ => return Vec::new(),
    };
    if modifiers.is_empty() {
        if mode.contains(TermMode::APP_KEYPAD) {
            vec![0x1b, b'O', final_byte]
        } else {
            vec![0x1b, b'[', final_byte]
        }
    } else {
        format!("\x1b[1;{}{}", xterm_modifier(modifiers), final_byte as char).into_bytes()
    }
}

fn encode_tilde_key(n: u8, modifiers: KeyModifiers) -> Vec<u8> {
    if modifiers.is_empty() {
        format!("\x1b[{n}~").into_bytes()
    } else {
        format!("\x1b[{n};{}~", xterm_modifier(modifiers)).into_bytes()
    }
}

fn encode_f1_f4(n: u8, modifiers: KeyModifiers) -> Vec<u8> {
    let final_byte = match n {
        1 => b'P',
        2 => b'Q',
        3 => b'R',
        4 => b'S',
        _ => return Vec::new(),
    };
    if modifiers.is_empty() {
        vec![0x1b, b'O', final_byte]
    } else {
        format!("\x1b[1;{}{}", xterm_modifier(modifiers), final_byte as char).into_bytes()
    }
}

fn encode_f5_f12(n: u8, modifiers: KeyModifiers) -> Vec<u8> {
    let number = match n {
        5 => 15,
        6 => 17,
        7 => 18,
        8 => 19,
        9 => 20,
        10 => 21,
        11 => 23,
        12 => 24,
        _ => return Vec::new(),
    };
    encode_tilde_key(number, modifiers)
}

/// 编码一段粘贴文本（bracketed paste 由调用方包裹标记）。
pub fn encode_paste(text: &str) -> Vec<u8> {
    text.as_bytes().to_vec()
}

/// bracketed paste 起始标记。
pub const BRACKETED_PASTE_START: &[u8] = b"\x1b[200~";
/// bracketed paste 结束标记。
pub const BRACKETED_PASTE_END: &[u8] = b"\x1b[201~";

/// 生成一次完整的 bracketed paste 序列。
pub fn bracketed_paste(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len() + 16);
    out.extend_from_slice(BRACKETED_PASTE_START);
    out.extend_from_slice(text.as_bytes());
    out.extend_from_slice(BRACKETED_PASTE_END);
    out
}

/// 按远端的终端模式编码一段粘贴文本。
///
/// 远端开启了 bracketed paste（`DECSET 2004`）时用 `ESC[200~ … ESC[201~` 包裹，
/// 否则直接发送原始文本（有些程序收到标记会显示出来）。
pub fn encode_paste_for_mode(text: &str, mode: &TermMode) -> Vec<u8> {
    if mode.contains(TermMode::BRACKETED_PASTE) {
        bracketed_paste(text)
    } else {
        text.as_bytes().to_vec()
    }
}

/// 应用光标模式下方向键的字节序列（供测试与文档引用）。
pub const ARROW_NORMAL: [(&str, &[u8]); 4] =
    [("Up", b"\x1b[A"), ("Down", b"\x1b[B"), ("Right", b"\x1b[C"), ("Left", b"\x1b[D")];

/// 应用光标模式下方向键的字节序列。
pub const ARROW_APP_CURSOR: [(&str, &[u8]); 4] =
    [("Up", b"\x1bOA"), ("Down", b"\x1bOB"), ("Right", b"\x1bOC"), ("Left", b"\x1bOD")];

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn key_mod(code: KeyCode, m: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, m)
    }

    #[test]
    fn plain_char_ascii() {
        assert_eq!(encode_key(&key(KeyCode::Char('a')), &TermMode::default()), Some(vec![b'a']));
        assert_eq!(encode_key(&key(KeyCode::Char('Z')), &TermMode::default()), Some(vec![b'Z']));
    }

    #[test]
    fn plain_char_utf8_multibyte() {
        let out = encode_key(&key(KeyCode::Char('中')), &TermMode::default()).unwrap();
        assert_eq!(out, vec![0xE4, 0xB8, 0xAD]);
        let out = encode_key(&key(KeyCode::Char('é')), &TermMode::default()).unwrap();
        assert_eq!(out, vec![0xC3, 0xA9]);
    }

    #[test]
    fn ctrl_letters_map_to_control_codes() {
        let m = KeyModifiers::CONTROL;
        assert_eq!(encode_key(&key_mod(KeyCode::Char('c'), m), &TermMode::default()), Some(vec![3]));
        assert_eq!(encode_key(&key_mod(KeyCode::Char('a'), m), &TermMode::default()), Some(vec![1]));
        assert_eq!(encode_key(&key_mod(KeyCode::Char('z'), m), &TermMode::default()), Some(vec![26]));
        // Ctrl+C 在很多程序里是 SIGINT，应该原样透传。
        assert_eq!(encode_key(&key_mod(KeyCode::Char('C'), m), &TermMode::default()), Some(vec![3]));
    }

    #[test]
    fn altgr_printable_characters_are_sent_verbatim() {
        let altgr = KeyModifiers::CONTROL | KeyModifiers::ALT;
        assert_eq!(
            encode_key(&key_mod(KeyCode::Char('@'), altgr), &TermMode::default()),
            Some(b"@".to_vec())
        );
        assert_eq!(
            encode_key(&key_mod(KeyCode::Char('€'), altgr), &TermMode::default()),
            Some("€".as_bytes().to_vec())
        );
        let altgr_shift = altgr | KeyModifiers::SHIFT;
        assert_eq!(
            encode_key(&key_mod(KeyCode::Char('{'), altgr_shift), &TermMode::default()),
            Some(b"{".to_vec())
        );
        assert_eq!(
            encode_key(&key_mod(KeyCode::Char('}'), altgr_shift), &TermMode::default()),
            Some(b"}".to_vec())
        );
        assert_eq!(
            encode_key(&key_mod(KeyCode::Char(' '), altgr), &TermMode::default()),
            Some(b" ".to_vec()),
            "Ctrl+Alt+Space 应作为 AltGr 文本，而不是 NUL"
        );
        // 架构取舍：现代终端无法仅凭 modifier 区分 AltGr 与真实 Ctrl+Alt；优先保证文本输入。
        assert_eq!(
            encode_key(&key_mod(KeyCode::Char('x'), altgr), &TermMode::default()),
            Some(b"x".to_vec())
        );
    }

    #[test]
    fn alt_prefixes_printable_characters_without_double_escaping_special_keys() {
        let m = KeyModifiers::ALT;
        assert_eq!(encode_key(&key_mod(KeyCode::Char('b'), m), &TermMode::default()), Some(vec![0x1b, b'b']));
        assert_eq!(encode_key(&key_mod(KeyCode::Up, m), &TermMode::default()), Some(b"\x1b[1;3A".to_vec()));
        assert_eq!(encode_key(&key_mod(KeyCode::Home, m), &TermMode::default()), Some(b"\x1b[1;3H".to_vec()));
        assert_eq!(encode_key(&key_mod(KeyCode::F(1), m), &TermMode::default()), Some(b"\x1b[1;3P".to_vec()));
        assert_eq!(
            encode_key(&key_mod(KeyCode::F(5), m), &TermMode::default()),
            Some(b"\x1b[15;3~".to_vec())
        );
    }

    #[test]
    fn arrows_follow_term_mode() {
        let normal = TermMode::default();
        assert_eq!(encode_key(&key(KeyCode::Up), &normal), Some(b"\x1b[A".to_vec()));
        let app = TermMode::APP_CURSOR;
        assert_eq!(encode_key(&key(KeyCode::Up), &app), Some(b"\x1bOA".to_vec()));
        assert_eq!(encode_key(&key(KeyCode::Down), &app), Some(b"\x1bOB".to_vec()));
        assert_eq!(encode_key(&key(KeyCode::Right), &app), Some(b"\x1bOC".to_vec()));
        assert_eq!(encode_key(&key(KeyCode::Left), &app), Some(b"\x1bOD".to_vec()));
    }

    #[test]
    fn arrows_use_xterm_modifier_sequences_in_both_cursor_modes() {
        let normal = TermMode::default();
        let app = TermMode::APP_CURSOR;
        let combos = [
            (KeyModifiers::CONTROL, 5u8),
            (KeyModifiers::ALT, 3),
            (KeyModifiers::SHIFT, 2),
            (KeyModifiers::CONTROL | KeyModifiers::ALT, 7),
        ];
        for (code, final_byte) in
            [(KeyCode::Up, b'A'), (KeyCode::Down, b'B'), (KeyCode::Right, b'C'), (KeyCode::Left, b'D')]
        {
            for (mods, modn) in combos {
                assert_eq!(
                    encode_key(&key_mod(code, mods), &normal),
                    Some(format!("\x1b[1;{modn}{}", final_byte as char).into_bytes()),
                    "{code:?} + {mods:?} 应使用 CSI 1;mod 序列"
                );
            }
            // 应用光标模式下带修饰仍按 xterm 使用 CSI 1;mod final；无修饰保持 SS3。
            assert_eq!(
                encode_key(&key_mod(code, KeyModifiers::CONTROL), &app),
                Some(format!("\x1b[1;5{}", final_byte as char).into_bytes())
            );
            assert_eq!(encode_key(&key(code), &app), Some(vec![0x1b, b'O', final_byte]));
        }
        assert_eq!(
            encode_key(&key_mod(KeyCode::Right, KeyModifiers::ALT | KeyModifiers::SHIFT), &normal),
            Some(b"\x1b[1;4C".to_vec())
        );
    }

    #[test]
    fn home_end_follow_keypad_mode() {
        let normal = TermMode::default();
        assert_eq!(encode_key(&key(KeyCode::Home), &normal), Some(b"\x1b[H".to_vec()));
        assert_eq!(encode_key(&key(KeyCode::End), &normal), Some(b"\x1b[F".to_vec()));
        let app = TermMode::APP_KEYPAD;
        assert_eq!(encode_key(&key(KeyCode::Home), &app), Some(b"\x1bOH".to_vec()));
        assert_eq!(encode_key(&key(KeyCode::End), &app), Some(b"\x1bOF".to_vec()));
    }

    #[test]
    fn home_end_with_modifiers_use_csi_even_in_application_keypad_mode() {
        let app = TermMode::APP_KEYPAD;
        let combos = [
            (KeyModifiers::CONTROL, 5u8),
            (KeyModifiers::ALT, 3),
            (KeyModifiers::SHIFT, 2),
            (KeyModifiers::CONTROL | KeyModifiers::ALT, 7),
        ];
        for (code, final_byte) in [(KeyCode::Home, b'H'), (KeyCode::End, b'F')] {
            for (mods, modn) in combos {
                assert_eq!(
                    encode_key(&key_mod(code, mods), &app),
                    Some(format!("\x1b[1;{modn}{}", final_byte as char).into_bytes()),
                    "{code:?} + {mods:?} 应使用 CSI 1;mod"
                );
            }
        }
        assert_eq!(
            encode_key(&key_mod(KeyCode::Home, KeyModifiers::ALT | KeyModifiers::SHIFT), &app),
            Some(b"\x1b[1;4H".to_vec())
        );
    }

    #[test]
    fn navigation_and_function_keys() {
        let m = TermMode::default();
        assert_eq!(encode_key(&key(KeyCode::Insert), &m), Some(b"\x1b[2~".to_vec()));
        assert_eq!(encode_key(&key(KeyCode::Delete), &m), Some(b"\x1b[3~".to_vec()));
        assert_eq!(encode_key(&key(KeyCode::PageUp), &m), Some(b"\x1b[5~".to_vec()));
        assert_eq!(encode_key(&key(KeyCode::PageDown), &m), Some(b"\x1b[6~".to_vec()));
        assert_eq!(encode_key(&key(KeyCode::F(1)), &m), Some(b"\x1bOP".to_vec()));
        assert_eq!(encode_key(&key(KeyCode::F(5)), &m), Some(b"\x1b[15~".to_vec()));
        assert_eq!(encode_key(&key(KeyCode::F(12)), &m), Some(b"\x1b[24~".to_vec()));
    }

    #[test]
    fn navigation_keys_use_xterm_modifiers() {
        let m = TermMode::default();
        let combos = [
            (KeyModifiers::CONTROL, 5u8),
            (KeyModifiers::ALT, 3),
            (KeyModifiers::SHIFT, 2),
            (KeyModifiers::CONTROL | KeyModifiers::ALT, 7),
        ];
        for (code, n) in
            [(KeyCode::Insert, 2u8), (KeyCode::Delete, 3), (KeyCode::PageUp, 5), (KeyCode::PageDown, 6)]
        {
            for (mods, modn) in combos {
                assert_eq!(
                    encode_key(&key_mod(code, mods), &m),
                    Some(format!("\x1b[{n};{modn}~").into_bytes()),
                    "{code:?} + {mods:?} 应使用 CSI n;mod~"
                );
            }
        }
        assert_eq!(
            encode_key(&key_mod(KeyCode::PageUp, KeyModifiers::ALT | KeyModifiers::SHIFT), &m),
            Some(b"\x1b[5;4~".to_vec())
        );
    }

    #[test]
    fn function_keys_use_xterm_modifiers_and_keep_unmodified_sequences() {
        let m = TermMode::default();
        assert_eq!(encode_key(&key(KeyCode::F(1)), &m), Some(b"\x1bOP".to_vec()));
        assert_eq!(encode_key(&key(KeyCode::F(4)), &m), Some(b"\x1bOS".to_vec()));
        let combos = [
            (KeyModifiers::CONTROL, 5u8),
            (KeyModifiers::ALT, 3),
            (KeyModifiers::SHIFT, 2),
            (KeyModifiers::CONTROL | KeyModifiers::ALT, 7),
        ];
        // F1–F4：未修饰 SS3；带修饰 CSI 1;mod P/Q/R/S。
        for (f, final_byte) in [(1u8, b'P'), (2, b'Q'), (3, b'R'), (4, b'S')] {
            assert_eq!(
                encode_key(&key(KeyCode::F(f)), &m),
                Some(vec![0x1b, b'O', final_byte]),
                "F{f} 无修饰保持 SS3"
            );
            for (mods, modn) in combos {
                assert_eq!(
                    encode_key(&key_mod(KeyCode::F(f), mods), &m),
                    Some(format!("\x1b[1;{modn}{}", final_byte as char).into_bytes()),
                    "F{f} + {mods:?} 应使用 CSI 1;mod"
                );
            }
        }
        // F5–F12：无修饰保持原序列；带修饰为 CSI {n};{mod}~。
        let expected = [(5u8, 15u8), (6, 17), (7, 18), (8, 19), (9, 20), (10, 21), (11, 23), (12, 24)];
        for (f, n) in expected {
            assert_eq!(
                encode_key(&key(KeyCode::F(f)), &m),
                Some(format!("\x1b[{n}~").into_bytes()),
                "F{f} 无修饰回归"
            );
            for (mods, modn) in combos {
                assert_eq!(
                    encode_key(&key_mod(KeyCode::F(f), mods), &m),
                    Some(format!("\x1b[{n};{modn}~").into_bytes()),
                    "F{f} + {mods:?} 应使用 CSI n;mod~"
                );
            }
        }
    }

    #[test]
    fn control_keys() {
        let m = TermMode::default();
        assert_eq!(encode_key(&key(KeyCode::Enter), &m), Some(vec![b'\r']));
        assert_eq!(encode_key(&key(KeyCode::Tab), &m), Some(vec![b'\t']));
        assert_eq!(encode_key(&key(KeyCode::BackTab), &m), Some(b"\x1b[Z".to_vec()));
        assert_eq!(encode_key(&key(KeyCode::Backspace), &m), Some(vec![0x7f]));
        assert_eq!(encode_key(&key(KeyCode::Esc), &m), Some(vec![0x1b]));
    }

    #[test]
    fn tab_enter_space_modifiers_stay_conservative() {
        let m = TermMode::default();
        // Shift+Tab 已有标准 CSI Z；Ctrl+Tab 无统一标准，保持 \t 不发明序列。
        assert_eq!(encode_key(&key_mod(KeyCode::Tab, KeyModifiers::SHIFT), &m), Some(b"\x1b[Z".to_vec()));
        assert_eq!(encode_key(&key_mod(KeyCode::Tab, KeyModifiers::CONTROL), &m), Some(b"\t".to_vec()));
        assert_eq!(encode_key(&key_mod(KeyCode::Tab, KeyModifiers::ALT), &m), Some(b"\x1b\t".to_vec()));
        assert_eq!(
            encode_key(&key_mod(KeyCode::Enter, KeyModifiers::CONTROL | KeyModifiers::SHIFT), &m),
            Some(b"\r".to_vec())
        );
        assert_eq!(encode_key(&key_mod(KeyCode::Enter, KeyModifiers::ALT), &m), Some(b"\x1b\r".to_vec()));
        assert_eq!(encode_key(&key(KeyCode::Char(' ')), &m), Some(b" ".to_vec()));
        assert_eq!(encode_key(&key_mod(KeyCode::Char(' '), KeyModifiers::CONTROL), &m), Some(vec![0]));
        assert_eq!(encode_key(&key_mod(KeyCode::Char(' '), KeyModifiers::ALT), &m), Some(b"\x1b ".to_vec()));
    }

    #[test]
    fn unsupported_key_returns_none() {
        assert!(encode_key(&key(KeyCode::CapsLock), &TermMode::default()).is_none());
    }

    #[test]
    fn bracketed_paste_wraps_text() {
        let out = bracketed_paste("hi");
        assert_eq!(out, b"\x1b[200~hi\x1b[201~".to_vec());
    }

    #[test]
    fn paste_is_wrapped_only_when_remote_enables_it() {
        let plain = TermMode::default();
        assert_eq!(encode_paste_for_mode("hi", &plain), b"hi".to_vec());
        let bracketed = TermMode::BRACKETED_PASTE;
        assert_eq!(encode_paste_for_mode("hi", &bracketed), b"\x1b[200~hi\x1b[201~".to_vec());
    }

    #[test]
    fn xterm_modifier_encoding_formula_is_standard() {
        assert_eq!(xterm_modifier(KeyModifiers::NONE), 1);
        assert_eq!(xterm_modifier(KeyModifiers::SHIFT), 2);
        assert_eq!(xterm_modifier(KeyModifiers::ALT), 3);
        assert_eq!(xterm_modifier(KeyModifiers::ALT | KeyModifiers::SHIFT), 4);
        assert_eq!(xterm_modifier(KeyModifiers::CONTROL), 5);
        assert_eq!(xterm_modifier(KeyModifiers::CONTROL | KeyModifiers::SHIFT), 6);
        assert_eq!(xterm_modifier(KeyModifiers::CONTROL | KeyModifiers::ALT), 7);
        assert_eq!(xterm_modifier(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT), 8);
    }

    /// macOS 的 Command 键（SUPER）不能被当成普通输入发给远端（包括 Ctrl+Alt 组合）。
    #[test]
    fn super_combos_are_not_forwarded() {
        let m = KeyModifiers::SUPER;
        assert_eq!(encode_key(&key_mod(KeyCode::Char('c'), m), &TermMode::default()), None);
        assert_eq!(encode_key(&key_mod(KeyCode::Char('v'), m), &TermMode::default()), None);
        assert_eq!(encode_key(&key_mod(KeyCode::Up, m), &TermMode::default()), None);
        assert_eq!(
            encode_key(
                &key_mod(KeyCode::Char('@'), m | KeyModifiers::CONTROL | KeyModifiers::ALT),
                &TermMode::default()
            ),
            None,
            "SUPER 不得被 AltGr 分支误放行"
        );
    }
}
