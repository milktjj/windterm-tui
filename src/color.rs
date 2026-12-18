//! 主机/组颜色值解析与外层 TUI 显示降级。
//!
//! 颜色块只用于 TUI 标识：自定义 `#RRGGBB` 是否使用 24-bit 取决于外层终端的
//! 显示能力，与远端 PTY 的 `color_mode` 完全解耦。

use ratatui::style::Color;

use crate::config::{normalize_color, COLOR_PALETTE};

/// 稳定调色板映射：(Color, 真彩 RGB)。
pub fn palette_rgb(name: &str) -> Option<Color> {
    Some(match name.to_ascii_lowercase().as_str() {
        "red" => Color::Rgb(220, 60, 60),
        "orange" => Color::Rgb(255, 140, 0),
        "yellow" => Color::Rgb(240, 200, 40),
        "green" => Color::Rgb(60, 180, 90),
        "cyan" => Color::Rgb(40, 190, 200),
        "blue" => Color::Rgb(70, 120, 240),
        "purple" => Color::Rgb(145, 90, 220),
        "magenta" => Color::Rgb(210, 70, 200),
        "pink" => Color::Rgb(245, 130, 170),
        "gray" => Color::Rgb(140, 145, 155),
        _ => return None,
    })
}

/// 简单稳定的 24-bit → 256 色立方体降级。
pub fn rgb_to_256(r: u8, g: u8, b: u8) -> u8 {
    fn q(v: u8) -> u8 {
        if v < 48 {
            0
        } else if v < 115 {
            1
        } else {
            ((v as u16 - 35) / 40).min(5) as u8
        }
    }
    16 + 36 * q(r) + 6 * q(g) + q(b)
}

/// 把配置颜色转成 TUI Color。非法值返回 None，不崩溃。
pub fn display_color(value: &str, truecolor_capable: bool) -> Option<Color> {
    let normalized = normalize_color(value, false).ok()?;
    if COLOR_PALETTE.contains(&normalized.as_str()) {
        return palette_rgb(&normalized);
    }
    let hex = normalized.strip_prefix('#')?;
    if hex.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    if truecolor_capable {
        Some(Color::Rgb(r, g, b))
    } else {
        Some(Color::Indexed(rgb_to_256(r, g, b)))
    }
}

/// 外层 TUI 终端是否确认支持真彩（与远端会话 color_mode 无关）。
pub fn outer_truecolor_supported() -> bool {
    match std::env::var("COLORTERM").ok().as_deref() {
        Some(v) if v.eq_ignore_ascii_case("truecolor") || v.eq_ignore_ascii_case("24bit") => true,
        _ => std::env::var("TERM")
            .ok()
            .is_some_and(|t| t.contains("direct") || t.contains("truecolor") || t.contains("kitty")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_and_custom_hex_degrade_independently_of_remote_mode() {
        assert_eq!(display_color("red", false), palette_rgb("red"));
        let custom_tc = display_color("#12abef", true).unwrap();
        assert_eq!(custom_tc, Color::Rgb(0x12, 0xab, 0xef));
        let custom_256 = display_color("#12ABEF", false).unwrap();
        assert!(matches!(custom_256, Color::Indexed(_)));
        assert_eq!(display_color("invalid", true), None);
    }

    #[test]
    fn rgb_quantization_is_in_range() {
        for (r, g, b) in [(0, 0, 0), (255, 255, 255), (18, 171, 239)] {
            let idx = rgb_to_256(r, g, b);
            assert!((16..=231).contains(&idx), "{idx}");
        }
    }
}
