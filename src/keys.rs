//! 键盘事件 → 远端终端字节序列的编码器。
//!
//! 该模块不依赖 SSH，也不依赖 TUI，可以独立单元测试。
//!
//! 编码规则遵循 xterm / VT100 常规：
//! * 普通字符按 UTF-8 编码；
//! * `Ctrl+字母` 编码为 C0 控制码（`Ctrl+A` → `0x01`）；
//! * `Alt+键` 前置 `ESC`；
//! * `Command（SUPER）` 组合**不会**转发给远端（留给本地应用，例如复制 / 粘贴）；
//! * 方向键在 **application cursor mode**（`DECCKM`）下使用 `SS3`（`ESC O A`），
//!   否则使用 CSI（`ESC [ A`）；
//! * `Home` / `End` 在 **application keypad mode** 下同样使用 `SS3`。

use alacritty_terminal::term::TermMode;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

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
    let ctrl = event.modifiers.contains(KeyModifiers::CONTROL);
    let alt = event.modifiers.contains(KeyModifiers::ALT);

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
        KeyCode::Tab => Some(vec![b'\t']),
        KeyCode::BackTab => Some(b"\x1b[Z".to_vec()),
        KeyCode::Backspace => Some(vec![0x7f]),
        KeyCode::Esc => Some(vec![0x1b]),
        KeyCode::Up => {
            Some(if mode.contains(TermMode::APP_CURSOR) { b"\x1bOA".to_vec() } else { b"\x1b[A".to_vec() })
        }
        KeyCode::Down => {
            Some(if mode.contains(TermMode::APP_CURSOR) { b"\x1bOB".to_vec() } else { b"\x1b[B".to_vec() })
        }
        KeyCode::Right => {
            Some(if mode.contains(TermMode::APP_CURSOR) { b"\x1bOC".to_vec() } else { b"\x1b[C".to_vec() })
        }
        KeyCode::Left => {
            Some(if mode.contains(TermMode::APP_CURSOR) { b"\x1bOD".to_vec() } else { b"\x1b[D".to_vec() })
        }
        KeyCode::Home => {
            Some(if mode.contains(TermMode::APP_KEYPAD) { b"\x1bOH".to_vec() } else { b"\x1b[H".to_vec() })
        }
        KeyCode::End => {
            Some(if mode.contains(TermMode::APP_KEYPAD) { b"\x1bOF".to_vec() } else { b"\x1b[F".to_vec() })
        }
        KeyCode::Insert => Some(b"\x1b[2~".to_vec()),
        KeyCode::Delete => Some(b"\x1b[3~".to_vec()),
        KeyCode::PageUp => Some(b"\x1b[5~".to_vec()),
        KeyCode::PageDown => Some(b"\x1b[6~".to_vec()),
        KeyCode::F(1) => Some(b"\x1bOP".to_vec()),
        KeyCode::F(2) => Some(b"\x1bOQ".to_vec()),
        KeyCode::F(3) => Some(b"\x1bOR".to_vec()),
        KeyCode::F(4) => Some(b"\x1bOS".to_vec()),
        KeyCode::F(5) => Some(b"\x1b[15~".to_vec()),
        KeyCode::F(6) => Some(b"\x1b[17~".to_vec()),
        KeyCode::F(7) => Some(b"\x1b[18~".to_vec()),
        KeyCode::F(8) => Some(b"\x1b[19~".to_vec()),
        KeyCode::F(9) => Some(b"\x1b[20~".to_vec()),
        KeyCode::F(10) => Some(b"\x1b[21~".to_vec()),
        KeyCode::F(11) => Some(b"\x1b[23~".to_vec()),
        KeyCode::F(12) => Some(b"\x1b[24~".to_vec()),
        KeyCode::Null => Some(vec![0]),
        _ => None,
    }?;

    if alt && event.code != KeyCode::Esc {
        let mut out = vec![0x1b];
        out.extend_from_slice(&base);
        Some(out)
    } else {
        Some(base)
    }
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
    fn control_and_alt_combine_as_esc_prefix() {
        let m = KeyModifiers::CONTROL | KeyModifiers::ALT;
        assert_eq!(encode_key(&key_mod(KeyCode::Char('x'), m), &TermMode::default()), Some(vec![0x1b, 24]));
    }

    #[test]
    fn alt_prefixes_escape() {
        let m = KeyModifiers::ALT;
        assert_eq!(encode_key(&key_mod(KeyCode::Char('b'), m), &TermMode::default()), Some(vec![0x1b, b'b']));
        assert_eq!(
            encode_key(&key_mod(KeyCode::Up, m), &TermMode::default()),
            Some(vec![0x1b, b'\x1b', b'[', b'A'])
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
    fn home_end_follow_keypad_mode() {
        let normal = TermMode::default();
        assert_eq!(encode_key(&key(KeyCode::Home), &normal), Some(b"\x1b[H".to_vec()));
        assert_eq!(encode_key(&key(KeyCode::End), &normal), Some(b"\x1b[F".to_vec()));
        let app = TermMode::APP_KEYPAD;
        assert_eq!(encode_key(&key(KeyCode::Home), &app), Some(b"\x1bOH".to_vec()));
        assert_eq!(encode_key(&key(KeyCode::End), &app), Some(b"\x1bOF".to_vec()));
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
    fn control_keys() {
        let m = TermMode::default();
        assert_eq!(encode_key(&key(KeyCode::Enter), &m), Some(vec![b'\r']));
        assert_eq!(encode_key(&key(KeyCode::Tab), &m), Some(vec![b'\t']));
        assert_eq!(encode_key(&key(KeyCode::BackTab), &m), Some(b"\x1b[Z".to_vec()));
        assert_eq!(encode_key(&key(KeyCode::Backspace), &m), Some(vec![0x7f]));
        assert_eq!(encode_key(&key(KeyCode::Esc), &m), Some(vec![0x1b]));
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

    /// macOS 的 Command 键（SUPER）不能被当成普通输入发给远端。
    #[test]
    fn super_combos_are_not_forwarded() {
        let m = KeyModifiers::SUPER;
        assert_eq!(encode_key(&key_mod(KeyCode::Char('c'), m), &TermMode::default()), None);
        assert_eq!(encode_key(&key_mod(KeyCode::Char('v'), m), &TermMode::default()), None);
        assert_eq!(encode_key(&key_mod(KeyCode::Up, m), &TermMode::default()), None);
    }
}
