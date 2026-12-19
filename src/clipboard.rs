//! 剪贴板后端抽象。
//!
//! * [`ClipboardBackend`] 是可替换的 trait，方便单元测试注入假的实现；
//! * [`SystemClipboard`] 是真实实现：
//!   * macOS 使用 `pbcopy` / `pbpaste`；
//!   * Linux 依次尝试 `wl-copy` / `wl-paste`、`xclip`、`xsel`；
//!   * 复制失败时退回到 **OSC 52**（把转义序列发给外层终端，由外层终端写入剪贴板）；
//!   * 粘贴没有 OSC 52 对应能力，没有可用命令时给出清晰的错误提示。
//!   * Windows 不在 v0.6 发行范围：不启用未验证的命令后端，复制/粘贴返回明确“不支持”错误。
//!
//! 所有外部命令都不存在时只会返回 [`ClipboardError`]，**不会 panic**，
//! 因此在没有显示环境（CI、SSH、无 X11/Wayland）里也是安全的。

#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::io::Write;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::process::{Command, Stdio};

/// 剪贴板操作失败。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardError {
    /// 没有可用的剪贴板后端。
    Unavailable(String),
    /// 后端存在，但执行失败。
    Failed(String),
}

impl std::fmt::Display for ClipboardError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClipboardError::Unavailable(msg) => write!(f, "剪贴板不可用：{msg}"),
            ClipboardError::Failed(msg) => write!(f, "剪贴板操作失败：{msg}"),
        }
    }
}

impl std::error::Error for ClipboardError {}

/// 可替换的剪贴板后端。
pub trait ClipboardBackend: Send + Sync {
    /// 把文本写入剪贴板。
    fn copy(&self, text: &str) -> Result<(), ClipboardError>;

    /// 读取剪贴板文本。
    fn paste(&self) -> Result<String, ClipboardError>;

    /// 读取“主选区”文本（Linux 中键粘贴使用）。
    ///
    /// 默认回退到普通剪贴板，因此只实现 `copy`/`paste` 的测试后端无需改动。
    fn paste_primary(&self) -> Result<String, ClipboardError> {
        self.paste()
    }
}

/// 真实的系统剪贴板。
///
/// 命令探测全部失败时：
/// * 复制会退回到 **OSC 52**（把转义序列写给外层终端，由外层终端写入剪贴板）；
/// * 粘贴会返回明确的错误（OSC 52 只能写入、不能读取）。
#[derive(Debug, Clone, Copy)]
pub struct SystemClipboard {
    /// 复制失败时是否退回 OSC 52。
    pub osc52_fallback: bool,
}

impl SystemClipboard {
    /// 构造一个带 OSC 52 兜底的系统剪贴板。
    pub fn new() -> Self {
        Self { osc52_fallback: true }
    }

    /// 构造一个**不带** OSC 52 兜底的系统剪贴板（测试用，避免往 stdout 写转义序列）。
    pub fn without_osc52() -> Self {
        Self { osc52_fallback: false }
    }
}

impl Default for SystemClipboard {
    fn default() -> Self {
        Self::new()
    }
}

impl ClipboardBackend for SystemClipboard {
    fn copy(&self, text: &str) -> Result<(), ClipboardError> {
        #[cfg(target_os = "macos")]
        {
            match run_pbcopy(text) {
                Ok(()) => Ok(()),
                Err(e) => self.osc52_fallback(text, e),
            }
        }
        #[cfg(target_os = "linux")]
        {
            let mut last_err = String::from("没有找到可用的剪贴板命令");
            for (prog, args) in copy_commands() {
                match run_copy_command(prog, &args, text) {
                    Ok(()) => return Ok(()),
                    Err(e) => last_err = e,
                }
            }
            self.osc52_fallback(text, last_err)
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            let _ = text;
            Err(ClipboardError::Unavailable(
                "当前平台暂不支持系统剪贴板（v0.6 仅支持 Linux 与 macOS）".to_string(),
            ))
        }
    }

    fn paste(&self) -> Result<String, ClipboardError> {
        #[cfg(target_os = "macos")]
        {
            run_pbpaste()
        }
        #[cfg(target_os = "linux")]
        {
            let mut last_err = String::from("没有找到可用的剪贴板命令");
            for (prog, args) in paste_commands() {
                match run_paste_command(prog, &args) {
                    Ok(text) => return Ok(text),
                    Err(e) => last_err = e,
                }
            }
            Err(ClipboardError::Unavailable(format!("{last_err}（OSC 52 只能写入、不能读取剪贴板）")))
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            Err(ClipboardError::Unavailable(
                "当前平台暂不支持系统剪贴板（v0.6 仅支持 Linux 与 macOS）".to_string(),
            ))
        }
    }

    fn paste_primary(&self) -> Result<String, ClipboardError> {
        #[cfg(target_os = "linux")]
        {
            // 主选区优先：wl-paste --primary → xclip primary → xsel primary。
            for (prog, args) in primary_paste_commands() {
                if let Ok(text) = run_paste_command(prog, &args) {
                    if !text.is_empty() {
                        return Ok(text);
                    }
                }
            }
            // 没有主选区、主选区为空或命令不可用：回退普通剪贴板。
            self.paste()
        }
        #[cfg(not(target_os = "linux"))]
        {
            // macOS 回退 pbpaste；Windows 沿用既有“不支持”错误。
            self.paste()
        }
    }
}

impl SystemClipboard {
    /// OSC 52 兜底。
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn osc52_fallback(&self, text: &str, last_err: String) -> Result<(), ClipboardError> {
        if !self.osc52_fallback {
            return Err(ClipboardError::Unavailable(last_err));
        }
        osc52_write(text).map_err(|e| ClipboardError::Unavailable(format!("{last_err}；{e}")))
    }
}

/// 复制命令候选（按优先级）。
#[cfg(target_os = "linux")]
fn copy_commands() -> Vec<(&'static str, Vec<&'static str>)> {
    let mut list = Vec::new();
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        list.push(("wl-copy", vec!["--type", "text/plain;charset=utf-8"]));
    }
    list.push(("xclip", vec!["-selection", "clipboard"]));
    list.push(("xsel", vec!["--clipboard", "--input"]));
    list
}

/// 粘贴命令候选（按优先级）。
#[cfg(target_os = "linux")]
fn paste_commands() -> Vec<(&'static str, Vec<&'static str>)> {
    let mut list = Vec::new();
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        list.push(("wl-paste", vec!["--no-newline"]));
    }
    list.push(("xclip", vec!["-selection", "clipboard", "-o"]));
    list.push(("xsel", vec!["--clipboard", "--output"]));
    list
}

/// Linux 主选区（Primary Selection）粘贴命令候选（按优先级）。
///
/// 不依赖 `WAYLAND_DISPLAY` 预判：命令不存在或不能连接显示服务时直接失败并尝试下一个，
/// 最后回退 [`SystemClipboard::paste`] 的普通剪贴板链路。
#[cfg(target_os = "linux")]
fn primary_paste_commands() -> Vec<(&'static str, Vec<&'static str>)> {
    vec![
        ("wl-paste", vec!["--primary", "--no-newline"]),
        ("xclip", vec!["-selection", "primary", "-o"]),
        ("xsel", vec!["--primary", "--output"]),
    ]
}

/// 运行一个复制命令，把文本送进它的标准输入。
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn run_copy_command(prog: &str, args: &[&str], text: &str) -> Result<(), String> {
    let mut child = Command::new(prog)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("{prog} 启动失败：{e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(text.as_bytes()).map_err(|e| format!("{prog} 写入失败：{e}"))?;
    }
    let status = child.wait().map_err(|e| format!("{prog} 等待失败：{e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{prog} 返回非零状态：{status}"))
    }
}

/// 运行一个粘贴命令，读取它的标准输出。
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn run_paste_command(prog: &str, args: &[&str]) -> Result<String, String> {
    let output = Command::new(prog)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|e| format!("{prog} 启动失败：{e}"))?;
    if !output.status.success() {
        return Err(format!("{prog} 返回非零状态：{}", output.status));
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

/// macOS 复制（`pbcopy`）。
#[cfg(target_os = "macos")]
fn run_pbcopy(text: &str) -> Result<(), String> {
    run_copy_command("pbcopy", &[], text)
}

/// macOS 粘贴（`pbpaste`）。
#[cfg(target_os = "macos")]
fn run_pbpaste() -> Result<String, ClipboardError> {
    run_paste_command("pbpaste", &[]).map_err(ClipboardError::Unavailable)
}

/// 生成 OSC 52 转义序列（base64 编码的剪贴板内容）。
///
/// 格式：`ESC ] 52 ; c ; <base64> BEL`。
pub fn encode_osc52(text: &str) -> String {
    use base64::Engine;
    let encoded = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
    format!("\x1b]52;c;{encoded}\x07")
}

/// 把 OSC 52 序列写到标准输出（外层终端会把它写进剪贴板）。
pub fn osc52_write(text: &str) -> Result<(), String> {
    let seq = encode_osc52(text);
    let stdout = std::io::stdout();
    let mut lock = stdout.lock();
    lock.write_all(seq.as_bytes()).map_err(|e| format!("写 OSC 52 失败：{e}"))?;
    lock.flush().map_err(|e| format!("刷新 OSC 52 失败：{e}"))
}

/// 内存剪贴板（测试用假实现）。
///
/// 记录所有写入过的内容，并可以预置粘贴内容。
#[derive(Debug, Default)]
pub struct MemoryClipboard {
    copied: std::sync::Mutex<Vec<String>>,
    paste_text: std::sync::Mutex<String>,
    primary_text: std::sync::Mutex<Option<String>>,
    primary_calls: std::sync::atomic::AtomicUsize,
    fail: std::sync::Mutex<bool>,
}

impl MemoryClipboard {
    pub fn new() -> Self {
        Self::default()
    }

    /// 预置粘贴内容。
    pub fn with_paste(text: impl Into<String>) -> Self {
        let cb = Self::new();
        *cb.paste_text.lock().unwrap() = text.into();
        cb
    }

    /// 预置 Linux 主选区内容（中键粘贴测试）。
    pub fn with_primary(text: impl Into<String>) -> Self {
        let cb = Self::new();
        *cb.primary_text.lock().unwrap() = Some(text.into());
        cb
    }

    /// 主选区读取次数（验证中键走 `paste_primary`）。
    pub fn primary_calls(&self) -> usize {
        self.primary_calls.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// 让所有操作都失败（用于测试错误提示）。
    pub fn failing() -> Self {
        let cb = Self::new();
        *cb.fail.lock().unwrap() = true;
        cb
    }

    /// 所有被复制过的文本（按顺序）。
    pub fn copied(&self) -> Vec<String> {
        self.copied.lock().unwrap().clone()
    }
}

impl ClipboardBackend for MemoryClipboard {
    fn copy(&self, text: &str) -> Result<(), ClipboardError> {
        if *self.fail.lock().unwrap() {
            return Err(ClipboardError::Failed("测试用失败".into()));
        }
        self.copied.lock().unwrap().push(text.to_string());
        Ok(())
    }

    fn paste(&self) -> Result<String, ClipboardError> {
        if *self.fail.lock().unwrap() {
            return Err(ClipboardError::Failed("测试用失败".into()));
        }
        Ok(self.paste_text.lock().unwrap().clone())
    }

    fn paste_primary(&self) -> Result<String, ClipboardError> {
        self.primary_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if *self.fail.lock().unwrap() {
            return Err(ClipboardError::Failed("测试用失败".into()));
        }
        if let Some(text) = self.primary_text.lock().unwrap().clone() {
            return Ok(text);
        }
        self.paste()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;

    #[test]
    fn memory_clipboard_roundtrips() {
        let cb = MemoryClipboard::with_paste("hello");
        cb.copy("world").unwrap();
        assert_eq!(cb.copied(), vec!["world".to_string()]);
        assert_eq!(cb.paste().unwrap(), "hello");
    }

    #[test]
    fn failing_clipboard_reports_error() {
        let cb = MemoryClipboard::failing();
        assert!(cb.copy("x").is_err());
        assert!(cb.paste().is_err());
    }

    #[test]
    fn osc52_is_base64_encoded() {
        let seq = encode_osc52("hi");
        assert!(seq.starts_with("\x1b]52;c;"));
        assert!(seq.ends_with("\x07"));
        // "hi" 的 base64 是 "aGk="
        assert!(seq.contains("aGk="), "{seq:?}");
    }

    #[test]
    fn osc52_encodes_unicode() {
        let seq = encode_osc52("中文");
        assert!(seq.contains(&base64::engine::general_purpose::STANDARD.encode("中文".as_bytes())));
    }

    /// 无显示环境下不能崩溃：要么成功，要么返回明确的错误。
    #[test]
    fn system_clipboard_never_panics() {
        let cb = SystemClipboard::without_osc52();
        let copy = cb.copy("wtui-clipboard-test");
        assert!(copy.is_ok() || copy.is_err());
        let paste = cb.paste();
        assert!(paste.is_ok() || paste.is_err());
    }

    #[test]
    fn primary_paste_defaults_to_regular_clipboard() {
        let cb = MemoryClipboard::with_paste("regular");
        assert_eq!(cb.paste_primary().unwrap(), "regular");
        assert_eq!(cb.primary_calls(), 1);
        let primary = MemoryClipboard::with_primary("primary");
        assert_eq!(primary.paste_primary().unwrap(), "primary");
        assert_eq!(primary.primary_calls(), 1);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_primary_command_order_prefers_wl_then_x11() {
        let commands = primary_paste_commands();
        let names: Vec<&str> = commands.iter().map(|(p, _)| *p).collect();
        assert_eq!(names, vec!["wl-paste", "xclip", "xsel"]);
        assert_eq!(commands[0].1, vec!["--primary", "--no-newline"]);
        assert_eq!(commands[1].1, vec!["-selection", "primary", "-o"]);
        assert_eq!(commands[2].1, vec!["--primary", "--output"]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_command_lists_are_prioritised() {
        let copy = copy_commands();
        assert!(copy.iter().any(|(p, _)| *p == "xclip"));
        let paste = paste_commands();
        assert!(paste.iter().any(|(p, _)| *p == "xclip"));
    }
}
