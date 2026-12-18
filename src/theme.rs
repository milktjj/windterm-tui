//! TUI chrome 主题常量表。
//!
//! 主题只改变界面 chrome 配色，不影响远端 ANSI 输出，也不覆盖主机/组颜色块。

use ratatui::style::Color;

/// 一套完整的 TUI chrome 配色。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    pub name: &'static str,
    pub menu_bg: Color,
    pub workspace_bg: Color,
    pub session_bg: Color,
    pub session_active_bg: Color,
    pub keybar_bg: Color,
    pub status_bg: Color,
    pub modal_bg: Color,
    pub border: Color,
    pub focus: Color,
    pub accent: Color,
    pub selected_bg: Color,
    pub selected_fg: Color,
    pub text: Color,
    pub dim: Color,
    pub success: Color,
    pub warning: Color,
    pub error: Color,
}

/// 内置六套主题。
pub const THEME_NAMES: [&str; 6] =
    ["default", "midnight", "solarized-dark", "gruvbox-dark", "high-contrast", "light"];

/// 按主题名取主题；未知名称安全回退 default。
pub fn theme_by_name(name: &str) -> Theme {
    match name.trim().to_ascii_lowercase().as_str() {
        "midnight" => Theme {
            name: "midnight",
            menu_bg: Color::Rgb(16, 20, 38),
            workspace_bg: Color::Rgb(20, 26, 48),
            session_bg: Color::Rgb(14, 18, 34),
            session_active_bg: Color::Rgb(42, 62, 110),
            keybar_bg: Color::Rgb(18, 22, 42),
            status_bg: Color::Rgb(12, 15, 28),
            modal_bg: Color::Rgb(18, 22, 40),
            border: Color::Rgb(80, 96, 140),
            focus: Color::Rgb(120, 180, 255),
            accent: Color::Rgb(130, 190, 255),
            selected_bg: Color::Rgb(48, 66, 106),
            selected_fg: Color::Rgb(240, 244, 255),
            text: Color::Rgb(225, 232, 248),
            dim: Color::Rgb(134, 146, 178),
            success: Color::Rgb(120, 220, 160),
            warning: Color::Rgb(255, 208, 110),
            error: Color::Rgb(255, 120, 140),
        },
        "solarized-dark" => Theme {
            name: "solarized-dark",
            menu_bg: Color::Rgb(0, 43, 54),
            workspace_bg: Color::Rgb(7, 54, 66),
            session_bg: Color::Rgb(0, 43, 54),
            session_active_bg: Color::Rgb(38, 70, 83),
            keybar_bg: Color::Rgb(7, 54, 66),
            status_bg: Color::Rgb(0, 36, 46),
            modal_bg: Color::Rgb(7, 54, 66),
            border: Color::Rgb(88, 110, 117),
            focus: Color::Rgb(181, 137, 0),
            accent: Color::Rgb(42, 161, 152),
            selected_bg: Color::Rgb(38, 70, 83),
            selected_fg: Color::Rgb(238, 232, 213),
            text: Color::Rgb(238, 232, 213),
            dim: Color::Rgb(147, 161, 161),
            success: Color::Rgb(133, 153, 0),
            warning: Color::Rgb(181, 137, 0),
            error: Color::Rgb(220, 50, 47),
        },
        "gruvbox-dark" => Theme {
            name: "gruvbox-dark",
            menu_bg: Color::Rgb(40, 40, 40),
            workspace_bg: Color::Rgb(49, 44, 35),
            session_bg: Color::Rgb(40, 40, 40),
            session_active_bg: Color::Rgb(80, 73, 69),
            keybar_bg: Color::Rgb(29, 32, 33),
            status_bg: Color::Rgb(29, 32, 33),
            modal_bg: Color::Rgb(40, 40, 40),
            border: Color::Rgb(146, 131, 116),
            focus: Color::Rgb(250, 189, 47),
            accent: Color::Rgb(131, 165, 152),
            selected_bg: Color::Rgb(80, 73, 69),
            selected_fg: Color::Rgb(251, 241, 199),
            text: Color::Rgb(235, 219, 178),
            dim: Color::Rgb(146, 131, 116),
            success: Color::Rgb(184, 187, 38),
            warning: Color::Rgb(250, 189, 47),
            error: Color::Rgb(251, 73, 52),
        },
        "high-contrast" => Theme {
            name: "high-contrast",
            menu_bg: Color::Black,
            workspace_bg: Color::Black,
            session_bg: Color::Black,
            session_active_bg: Color::Blue,
            keybar_bg: Color::Black,
            status_bg: Color::Black,
            modal_bg: Color::Black,
            border: Color::White,
            focus: Color::Yellow,
            accent: Color::Cyan,
            selected_bg: Color::Blue,
            selected_fg: Color::White,
            text: Color::White,
            dim: Color::Gray,
            success: Color::LightGreen,
            warning: Color::LightYellow,
            error: Color::LightRed,
        },
        "light" => Theme {
            name: "light",
            menu_bg: Color::Rgb(224, 230, 238),
            workspace_bg: Color::Rgb(206, 214, 226),
            session_bg: Color::Rgb(232, 236, 242),
            session_active_bg: Color::Rgb(168, 196, 226),
            keybar_bg: Color::Rgb(216, 223, 232),
            status_bg: Color::Rgb(204, 212, 224),
            modal_bg: Color::Rgb(245, 247, 250),
            border: Color::Rgb(90, 100, 116),
            focus: Color::Rgb(0, 92, 170),
            accent: Color::Rgb(0, 110, 180),
            selected_bg: Color::Rgb(190, 210, 232),
            selected_fg: Color::Black,
            text: Color::Black,
            dim: Color::Rgb(80, 88, 100),
            success: Color::Rgb(0, 120, 60),
            warning: Color::Rgb(160, 100, 0),
            error: Color::Rgb(180, 30, 40),
        },
        _ => Theme {
            name: "default",
            menu_bg: Color::Rgb(32, 32, 40),
            workspace_bg: Color::Rgb(28, 32, 42),
            session_bg: Color::Rgb(22, 24, 32),
            session_active_bg: Color::Rgb(58, 78, 108),
            keybar_bg: Color::Rgb(30, 30, 38),
            status_bg: Color::Rgb(24, 24, 24),
            modal_bg: Color::Rgb(20, 22, 28),
            border: Color::DarkGray,
            focus: Color::Yellow,
            accent: Color::Cyan,
            selected_bg: Color::DarkGray,
            selected_fg: Color::White,
            text: Color::White,
            dim: Color::DarkGray,
            success: Color::Green,
            warning: Color::Yellow,
            error: Color::Red,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_theme_preserves_existing_chrome_colors() {
        let t = theme_by_name("default");
        assert_eq!(t.status_bg, Color::Rgb(24, 24, 24));
        assert_eq!(t.keybar_bg, Color::Rgb(30, 30, 38));
        assert_eq!(t.session_bg, Color::Rgb(22, 24, 32));
        assert_eq!(t.session_active_bg, Color::Rgb(58, 78, 108));
    }

    #[test]
    fn all_six_themes_exist_and_unknown_falls_back() {
        for name in THEME_NAMES {
            assert_eq!(theme_by_name(name).name, name);
        }
        assert_eq!(theme_by_name("no-such-theme").name, "default");
    }
}
