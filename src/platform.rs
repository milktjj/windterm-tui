//! 平台与终端环境探测（轻量、纯函数、可单测）。
//!
//! v0.6 发行范围仅限 Linux x86_64 与 macOS arm64；Windows 暂不支持完整移植。
//! 这里的平台抽象只负责可编译的键名标签（macOS `Cmd`、Linux `Super`、Windows `Win`）
//! 与终端能力分类，不包含未验证的平台运行时实现。

/// 平台标签类型（与编译目标解耦，便于单测三平台显示）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    MacOs,
    Linux,
    Windows,
}

impl Platform {
    /// 当前编译目标对应的平台。
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(target_os = "windows") {
            Self::Windows
        } else {
            Self::Linux
        }
    }

    /// 平台显示名。
    pub const fn label(self) -> &'static str {
        match self {
            Self::MacOs => "macOS",
            Self::Linux => "Linux",
            Self::Windows => "Windows",
        }
    }

    /// 窗口 Mod=Super 时使用的统一键名。
    pub const fn super_key_label(self) -> &'static str {
        match self {
            Self::MacOs => "Cmd",
            Self::Linux => "Super",
            Self::Windows => "Win",
        }
    }

    /// v0.6 是否在正式支持/发行范围内（Windows 仅保留标签抽象，不提供运行时实现）。
    pub const fn is_release_supported(self) -> bool {
        !matches!(self, Self::Windows)
    }
}

/// 终端类型分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalKind {
    AppleTerminal,
    Iterm2,
    Kitty,
    WezTerm,
    Ghostty,
    Tmux,
    Screen,
    Generic,
    Unknown,
}

impl TerminalKind {
    /// 稳定显示名（用于帮助/诊断，不直接回显原始环境变量）。
    pub const fn label(self) -> &'static str {
        match self {
            Self::AppleTerminal => "Apple Terminal",
            Self::Iterm2 => "iTerm2",
            Self::Kitty => "kitty",
            Self::WezTerm => "WezTerm",
            Self::Ghostty => "Ghostty",
            Self::Tmux => "tmux",
            Self::Screen => "screen",
            Self::Generic => "generic",
            Self::Unknown => "unknown",
        }
    }

    /// 是否为可能拦截/改写修饰键的外层复用器。
    pub const fn is_multiplexer(self) -> bool {
        matches!(self, Self::Tmux | Self::Screen)
    }
}

/// 启动时读取的终端相关环境变量快照。
///
/// 为请求可测试性，本结构不保存任何秘密；诊断文本只输出分类结果，不输出原始值。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TerminalEnv {
    pub term_program: Option<String>,
    pub term: Option<String>,
    pub wtui_super_keys: Option<String>,
    pub wtui_keyboard_protocol: Option<String>,
}

fn nonempty_env(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

impl TerminalEnv {
    /// 读取 `TERM_PROGRAM`、`TERM`、`WTUI_SUPER_KEYS` 与 `WTUI_KEYBOARD_PROTOCOL`。
    pub fn from_env() -> Self {
        Self {
            term_program: nonempty_env("TERM_PROGRAM"),
            term: nonempty_env("TERM"),
            wtui_super_keys: nonempty_env("WTUI_SUPER_KEYS"),
            wtui_keyboard_protocol: nonempty_env("WTUI_KEYBOARD_PROTOCOL"),
        }
    }

    /// 通过显式值构造（单元测试与注入用）。
    pub fn from_values(
        term_program: Option<&str>,
        term: Option<&str>,
        wtui_super_keys: Option<&str>,
        wtui_keyboard_protocol: Option<&str>,
    ) -> Self {
        let clean = |v: Option<&str>| v.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
        Self {
            term_program: clean(term_program),
            term: clean(term),
            wtui_super_keys: clean(wtui_super_keys),
            wtui_keyboard_protocol: clean(wtui_keyboard_protocol),
        }
    }

    /// 当前环境是否显式确认 Super 键可达（与 `keymap::detect_super_keyboard_support` 一致）。
    pub fn super_keyboard_confirmed(&self) -> bool {
        super_keyboard_confirmed_from(self.wtui_super_keys.as_deref(), self.wtui_keyboard_protocol.as_deref())
    }

    /// 按 `TERM_PROGRAM` / `TERM` 分类当前终端。
    pub fn classify(&self) -> TerminalKind {
        classify_terminal(self)
    }
}

/// 纯函数版本的 Super 探测：`WTUI_SUPER_KEYS=1/0` 显式覆盖，其次确认协议标记。
pub fn super_keyboard_confirmed_from(
    wtui_super_keys: Option<&str>,
    wtui_keyboard_protocol: Option<&str>,
) -> bool {
    match wtui_super_keys.map(str::trim) {
        Some("1") => return true,
        Some("0") => return false,
        _ => {}
    }
    matches!(
        wtui_keyboard_protocol.map(str::trim).map(str::to_ascii_lowercase).as_deref(),
        Some("kitty") | Some("kitty-enhanced")
    )
}

/// 将终端环境分类为稳定枚举；tmux/screen 作为外层包装优先识别，以提示透传限制。
pub fn classify_terminal(env: &TerminalEnv) -> TerminalKind {
    let program = env.term_program.as_deref().unwrap_or_default().trim().to_ascii_lowercase();
    let term = env.term.as_deref().unwrap_or_default().trim().to_ascii_lowercase();

    if program == "tmux" || term.contains("tmux") {
        return TerminalKind::Tmux;
    }
    if program == "screen" || term.contains("screen") {
        return TerminalKind::Screen;
    }
    match program.as_str() {
        "apple_terminal" => return TerminalKind::AppleTerminal,
        "iterm.app" | "iterm2" => return TerminalKind::Iterm2,
        "kitty" => return TerminalKind::Kitty,
        "wezterm" => return TerminalKind::WezTerm,
        "ghostty" => return TerminalKind::Ghostty,
        _ => {}
    }
    if term.contains("kitty") {
        TerminalKind::Kitty
    } else if term.contains("wezterm") {
        TerminalKind::WezTerm
    } else if term.contains("ghostty") {
        TerminalKind::Ghostty
    } else if program.is_empty() && term.is_empty() {
        TerminalKind::Unknown
    } else {
        TerminalKind::Generic
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(program: Option<&str>, term: Option<&str>) -> TerminalEnv {
        TerminalEnv::from_values(program, term, None, None)
    }

    #[test]
    fn platform_super_labels_are_stable() {
        assert_eq!(Platform::MacOs.super_key_label(), "Cmd");
        assert_eq!(Platform::Linux.super_key_label(), "Super");
        assert_eq!(Platform::Windows.super_key_label(), "Win");
        assert!(Platform::MacOs.is_release_supported());
        assert!(Platform::Linux.is_release_supported());
        assert!(!Platform::Windows.is_release_supported());
    }

    #[test]
    fn classifies_terminal_programs_and_terms() {
        assert_eq!(
            env(Some("Apple_Terminal"), Some("xterm-256color")).classify(),
            TerminalKind::AppleTerminal
        );
        assert_eq!(env(Some("iTerm.app"), Some("xterm-256color")).classify(), TerminalKind::Iterm2);
        assert_eq!(env(Some("kitty"), Some("xterm-kitty")).classify(), TerminalKind::Kitty);
        assert_eq!(env(None, Some("xterm-kitty")).classify(), TerminalKind::Kitty);
        assert_eq!(env(Some("WezTerm"), Some("xterm-256color")).classify(), TerminalKind::WezTerm);
        assert_eq!(env(None, Some("wezterm")).classify(), TerminalKind::WezTerm);
        assert_eq!(env(Some("ghostty"), Some("xterm-ghostty")).classify(), TerminalKind::Ghostty);
        assert_eq!(env(None, Some("ghostty")).classify(), TerminalKind::Ghostty);
        assert_eq!(env(None, Some("tmux-256color")).classify(), TerminalKind::Tmux);
        assert_eq!(env(Some("tmux"), Some("xterm-256color")).classify(), TerminalKind::Tmux);
        assert_eq!(env(None, Some("screen-256color")).classify(), TerminalKind::Screen);
        assert_eq!(env(Some("screen"), Some("xterm-256color")).classify(), TerminalKind::Screen);
        assert_eq!(env(None, Some("xterm-256color")).classify(), TerminalKind::Generic);
        assert_eq!(env(Some("custom-term"), None).classify(), TerminalKind::Generic);
        assert_eq!(env(None, None).classify(), TerminalKind::Unknown);
        assert!(TerminalKind::Tmux.is_multiplexer());
        assert!(TerminalKind::Screen.is_multiplexer());
        assert!(!TerminalKind::Kitty.is_multiplexer());
    }

    #[test]
    fn multiplexer_wrapper_wins_over_inner_terminal_program() {
        assert_eq!(
            env(Some("Apple_Terminal"), Some("tmux-256color")).classify(),
            TerminalKind::Tmux,
            "tmux 作为外层包装时应优先提示透传限制"
        );
        assert_eq!(env(Some("iTerm.app"), Some("screen-256color")).classify(), TerminalKind::Screen);
    }

    #[test]
    fn super_key_markers_override_and_fall_back() {
        assert!(super_keyboard_confirmed_from(Some("1"), None));
        assert!(!super_keyboard_confirmed_from(Some("0"), Some("kitty")));
        assert!(super_keyboard_confirmed_from(None, Some("kitty")));
        assert!(super_keyboard_confirmed_from(None, Some("KITTY-ENHANCED")));
        assert!(!super_keyboard_confirmed_from(None, Some("legacy")));
        assert!(!super_keyboard_confirmed_from(None, None));
    }
}
