//! 终端 URL 识别与打开（R11）。
//!
//! * 识别 `http://`、`https://`、`ssh://`、`sftp://`、`mailto:` 链接；
//! * 去除 ANSI 转义序列与控制字符；
//! * 清理尾部标点与不配对的括号；
//! * 按行返回匹配及字符列范围（供点击命中），并按 URL 去重；
//! * 通过外部 opener（macOS `open`，Linux `xdg-open`，测试可用 `WTUI_OPENER` 注入）
//!   以参数数组直接启动（不经过 shell），异步有界等待 ≤2 秒，失败回退由 App 复制到剪贴板。

use std::collections::HashSet;
use std::ffi::OsStr;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use regex::Regex;

/// 打开 URL 的最长等待时间（2 秒）。
pub const OPEN_TIMEOUT: Duration = Duration::from_secs(2);

/// 一条行内 URL 匹配（`start..end` 为清理后该行的字符下标，结束不含）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrlSpan {
    pub url: String,
    pub start: usize,
    pub end: usize,
}

/// 多行文本中的 URL 匹配（`line` 从 0 起，列范围为字符下标，结束不含）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrlMatch {
    pub url: String,
    pub line: usize,
    pub col_start: usize,
    pub col_end: usize,
}

/// 终端当前视口中的一条 URL（行列均为视口相对坐标，`col_end` 不含）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewportUrl {
    pub row: u16,
    pub col_start: u16,
    pub col_end: u16,
    pub url: String,
}

impl ViewportUrl {
    /// 给定视口单元格是否命中该 URL。
    pub fn contains_cell(&self, col: u16, row: u16) -> bool {
        row == self.row && col >= self.col_start && col < self.col_end
    }
}

/// opener 命令计划（程序名 + 参数数组，不经过 shell）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenerPlan {
    pub program: String,
    pub args: Vec<String>,
}

fn ansi_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b[()][A-Za-z0-9]|\x1b[@-Z\\-_]",
        )
        .expect("ANSI 正则")
    })
}

fn url_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?i)(?:^|[^A-Za-z0-9_])((?:(?:https?|ssh|sftp)://|mailto:)[^\s<>"'`\x00-\x1f\x7f]+)"#)
            .expect("URL 正则")
    })
}

/// 去除 ANSI 转义序列与控制字符（制表符/换行等空白控制符替换为单个空格）。
pub fn strip_ansi_and_controls(input: &str) -> String {
    let no_ansi = ansi_regex().replace_all(input, "");
    let mut out = String::with_capacity(no_ansi.len());
    for ch in no_ansi.chars() {
        match ch {
            '\t' | '\r' | '\n' => out.push(' '),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// 清理 URL 尾部标点与不配对的右括号；返回清理后的切片。
pub fn trim_url_trailing(url: &str) -> &str {
    const PUNCT: &[char] =
        &['.', ',', ';', ':', '!', '?', '\'', '"', '`', '*', '。', '，', '；', '：', '！', '？', '、'];
    let mut s = url;
    while let Some(last) = s.chars().last() {
        if PUNCT.contains(&last) {
            let n = s.len() - last.len_utf8();
            s = &s[..n];
            continue;
        }
        let open = match last {
            ')' => Some('('),
            ']' => Some('['),
            '}' => Some('{'),
            '>' => Some('<'),
            '）' => Some('（'),
            '】' => Some('【'),
            '》' => Some('《'),
            '」' => Some('「'),
            '』' => Some('『'),
            _ => None,
        };
        if let Some(open) = open {
            let opens = s.chars().filter(|&c| c == open).count();
            let closes = s.chars().filter(|&c| c == last).count();
            if closes > opens {
                let n = s.len() - last.len_utf8();
                s = &s[..n];
                continue;
            }
        }
        break;
    }
    s
}

/// 清理后确认 URL 在 scheme 之后仍有目标内容（排除仅剩 `http://` / `mailto:` 的情况）。
fn url_has_target(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    for prefix in ["http://", "https://", "ssh://", "sftp://", "mailto:"] {
        if lower.starts_with(prefix) {
            return url.len() > prefix.len();
        }
    }
    false
}

/// 扫描单行文本，返回该行全部 URL 匹配（不做去重，包含重复出现的位置）。
pub fn find_url_spans(line: &str) -> Vec<UrlSpan> {
    let cleaned = strip_ansi_and_controls(line);
    let mut out = Vec::new();
    for caps in url_regex().captures_iter(&cleaned) {
        let Some(m) = caps.get(1) else {
            continue;
        };
        let raw = &cleaned[m.start()..m.end()];
        let trimmed = trim_url_trailing(raw);
        if trimmed.is_empty() || !url_has_target(trimmed) {
            continue;
        }
        let byte_end = m.start() + trimmed.len();
        let start = cleaned[..m.start()].chars().count();
        let end = cleaned[..byte_end].chars().count();
        if end > start {
            out.push(UrlSpan { url: trimmed.to_string(), start, end });
        }
    }
    out
}

/// 扫描多行文本（按 `\n` 分行），返回去重后的 URL（按首次出现顺序）。
///
/// 列范围是清理 ANSI/控制字符后该行的字符下标，`col_end` 不含。
pub fn find_urls(text: &str) -> Vec<UrlMatch> {
    let mut out = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for (line_idx, raw_line) in text.split('\n').enumerate() {
        for span in find_url_spans(raw_line) {
            if seen.insert(span.url.clone()) {
                out.push(UrlMatch {
                    url: span.url,
                    line: line_idx,
                    col_start: span.start,
                    col_end: span.end,
                });
            }
        }
    }
    out
}

/// 清理控制字符 / 转义序列，用于状态栏与错误文本。
pub fn sanitize_status_text(text: &str) -> String {
    strip_ansi_and_controls(text).trim().to_string()
}

/// 默认 opener 程序名（macOS `open`，其它平台 `xdg-open`）。
pub fn default_opener_program() -> &'static str {
    if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    }
}

/// 由环境变量覆盖值（`WTUI_OPENER`）解析 opener 程序名；空值视为未设置。
pub fn opener_program_from(override_value: Option<&OsStr>) -> String {
    match override_value {
        Some(v) => match v.to_str().map(str::trim).filter(|s| !s.is_empty()) {
            Some(s) => s.to_string(),
            None => default_opener_program().to_string(),
        },
        None => default_opener_program().to_string(),
    }
}

/// 当前环境使用的 opener 程序名（读取 `WTUI_OPENER`）。
pub fn opener_program() -> String {
    opener_program_from(std::env::var_os("WTUI_OPENER").as_deref())
}

/// 构造 opener 计划（程序 + 参数数组，不经过 shell）。
pub fn opener_plan_with(url: &str, override_value: Option<&OsStr>) -> OpenerPlan {
    OpenerPlan { program: opener_program_from(override_value), args: vec![url.to_string()] }
}

/// 使用当前环境（含 `WTUI_OPENER`）构造 opener 计划。
pub fn opener_plan(url: &str) -> OpenerPlan {
    opener_plan_with(url, std::env::var_os("WTUI_OPENER").as_deref())
}

/// 根据计划构造 `Command`（参数数组，不经过 shell；标准输入输出均为空）。
pub fn build_command(plan: &OpenerPlan) -> Command {
    let mut cmd = Command::new(&plan.program);
    cmd.args(&plan.args);
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    cmd
}

/// 使用当前 opener 打开 URL（有界等待 `OPEN_TIMEOUT` = 2 秒，不阻塞事件循环由调用方 spawn）。
pub async fn open_url(url: &str) -> Result<(), String> {
    let plan = opener_plan(url);
    open_url_with_plan(&plan, OPEN_TIMEOUT).await
}

/// 使用当前 opener 打开 URL，指定等待上限（测试用）。
pub async fn open_url_with_timeout(url: &str, timeout: Duration) -> Result<(), String> {
    let plan = opener_plan(url);
    open_url_with_plan(&plan, timeout).await
}

/// 按给定计划异步启动 opener 并有界等待退出状态。
pub async fn open_url_with_plan(plan: &OpenerPlan, timeout: Duration) -> Result<(), String> {
    let mut child = build_command(plan)
        .spawn()
        .map_err(|e| sanitize_status_text(&format!("启动 {} 失败：{e}", plan.program)))?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return Ok(());
                }
                let reason = match status.code() {
                    Some(code) => format!("退出码 {code}"),
                    None => "被信号终止".to_string(),
                };
                return Err(sanitize_status_text(&format!("{} {reason}", plan.program)));
            }
            Ok(None) => {
                if started.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("打开超时（超过 {} 毫秒）", timeout.as_millis()));
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Err(e) => {
                return Err(sanitize_status_text(&format!("等待 {} 失败：{e}", plan.program)));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::time::Duration;

    #[test]
    fn recognizes_supported_schemes_and_ignores_others() {
        let text = "http://a.test https://b.test/x ssh://u@c.test:22 sftp://d.test/f mailto:user@example.com ftp://nope.test";
        let found = find_urls(text);
        let urls: Vec<&str> = found.iter().map(|m| m.url.as_str()).collect();
        assert_eq!(
            urls,
            vec![
                "http://a.test",
                "https://b.test/x",
                "ssh://u@c.test:22",
                "sftp://d.test/f",
                "mailto:user@example.com"
            ]
        );
        assert!(found.iter().all(|m| m.line == 0));
    }

    #[test]
    fn trims_trailing_punctuation_and_unpaired_brackets() {
        assert_eq!(trim_url_trailing("http://example.com."), "http://example.com");
        assert_eq!(trim_url_trailing("http://example.com,;:!?'\""), "http://example.com");
        assert_eq!(trim_url_trailing("http://example.com)"), "http://example.com");
        assert_eq!(trim_url_trailing("http://example.com/a(b))"), "http://example.com/a(b)");
        assert_eq!(trim_url_trailing("http://example.com/a(b)"), "http://example.com/a(b)");
        assert_eq!(trim_url_trailing("http://example.com/x]"), "http://example.com/x");
        assert_eq!(trim_url_trailing("http://example.com/x[1]"), "http://example.com/x[1]");
        assert_eq!(trim_url_trailing("http://example.com/x)）。"), "http://example.com/x");
        let spans =
            find_url_spans("see (http://example.com/path), [https://x.test/a(b)] and http://y.test/x.");
        let urls: Vec<&str> = spans.iter().map(|s| s.url.as_str()).collect();
        assert_eq!(urls, vec!["http://example.com/path", "https://x.test/a(b)", "http://y.test/x"]);
        // 恰好包住 URL 的括号不应保留在 URL 中。
        let spans = find_url_spans("(http://example.com/a(b))");
        assert_eq!(spans[0].url, "http://example.com/a(b)");
    }

    #[test]
    fn strips_ansi_and_control_characters_and_returns_column_ranges() {
        let line = "\x1b[31m前置 http://example.com/a\x1b[0m 尾巴";
        let spans = find_url_spans(line);
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].url, "http://example.com/a");
        // 清理后文本为 "前置 http://example.com/a 尾巴"：前置(2) + 空格 => 第 3 列开始。
        assert_eq!(spans[0].start, 3);
        assert_eq!(spans[0].end, 3 + "http://example.com/a".chars().count());

        let with_ctrl = find_url_spans("http://a.test/\x07path\x1b");
        assert_eq!(with_ctrl[0].url, "http://a.test/path");
        assert_eq!(strip_ansi_and_controls("a\tb\x07c\x1b[1md"), "a bcd");
    }

    #[test]
    fn multiple_matches_on_one_line_have_correct_ranges() {
        let line = "a http://x.test b https://y.test/path c";
        let spans = find_url_spans(line);
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].url, "http://x.test");
        assert_eq!((spans[0].start, spans[0].end), (2, 15));
        assert_eq!(spans[1].url, "https://y.test/path");
        assert_eq!((spans[1].start, spans[1].end), (18, 37));
        assert_eq!(&line[spans[0].start..spans[0].end], "http://x.test");
        assert_eq!(&line[spans[1].start..spans[1].end], "https://y.test/path");
    }

    #[test]
    fn find_urls_is_per_line_and_deduplicates() {
        let text = "first http://dup.test/a\nsecond https://other.test/b http://dup.test/a\nmailto:x@y.test";
        let found = find_urls(text);
        let urls: Vec<&str> = found.iter().map(|m| m.url.as_str()).collect();
        assert_eq!(urls, vec!["http://dup.test/a", "https://other.test/b", "mailto:x@y.test"]);
        assert_eq!(found[0].line, 0);
        assert_eq!(found[1].line, 1);
        assert_eq!(found[2].line, 2);
        assert_eq!((found[1].col_start, found[1].col_end), (7, 27));
        // 同一行重复出现时底层 spans 保留全部位置，find_urls 去重保留首次。
        let spans = find_url_spans("http://dup.test http://dup.test");
        assert_eq!(spans.len(), 2);
        assert_eq!(find_urls("http://dup.test http://dup.test").len(), 1);
    }

    #[test]
    fn no_urls_on_plain_text_or_bad_schemes() {
        assert!(find_urls("hello world, no links here.").is_empty());
        assert!(find_urls("ftp://x.test xhttp://y.test").is_empty());
        assert!(find_url_spans("mailto:").is_empty(), "mailto: 后必须有内容");
        assert!(find_url_spans("http://)").is_empty(), "仅剩 scheme 的 URL 应被拒绝");
        assert!(find_url_spans("").is_empty());
    }

    #[test]
    fn viewport_url_contains_cell_checks_row_and_columns() {
        let u = ViewportUrl { row: 2, col_start: 3, col_end: 8, url: "http://x".into() };
        assert!(u.contains_cell(3, 2));
        assert!(u.contains_cell(7, 2));
        assert!(!u.contains_cell(8, 2));
        assert!(!u.contains_cell(4, 1));
    }

    #[test]
    fn opener_plan_uses_override_or_platform_default_without_shell() {
        let plan = opener_plan_with("http://example.com/a;rm -rf /", Some(OsStr::new("/tmp/fake opener")));
        assert_eq!(plan.program, "/tmp/fake opener");
        assert_eq!(plan.args, vec!["http://example.com/a;rm -rf /".to_string()]);
        let default = opener_plan_with("https://x.test", None);
        assert_eq!(default.program, default_opener_program());
        assert_eq!(default.args, vec!["https://x.test".to_string()]);
        let empty = opener_plan_with("https://x.test", Some(OsStr::new("  ")));
        assert_eq!(empty.program, default_opener_program());
        let plan2 = opener_plan_with("https://x.test", Some(OsStr::new("my-opener")));
        assert_eq!(plan2.program, "my-opener");
    }

    #[cfg(unix)]
    fn write_script(dir: &std::path::Path, name: &str, body: &str) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        std::fs::write(&path, body).unwrap();
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).unwrap();
        path
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn open_url_env_fake_opener_receives_single_arg_without_shell() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("arg.txt");
        let script = write_script(
            dir.path(),
            "opener-ok.sh",
            &format!("#!/bin/sh\nprintf '%s' \"$1\" > '{}'\nexit 0\n", out.display()),
        );
        let url = "http://example.com/a;echo injected";
        let plan = opener_plan_with(url, Some(script.as_os_str()));
        assert_eq!(plan.program, script.display().to_string());
        assert_eq!(plan.args, vec![url.to_string()]);
        open_url_with_plan(&plan, Duration::from_secs(2)).await.expect("fake opener 应成功");
        assert_eq!(std::fs::read_to_string(&out).unwrap(), url, "参数应原样单个传入，不被 shell 解释");

        // 通过 WTUI_OPENER 环境变量路径。
        let _guard = ENV_LOCK.lock().await;
        let prev = std::env::var_os("WTUI_OPENER");
        std::env::set_var("WTUI_OPENER", &script);
        let res = open_url_with_timeout("https://env.test/x", Duration::from_secs(2)).await;
        match prev {
            Some(v) => std::env::set_var("WTUI_OPENER", v),
            None => std::env::remove_var("WTUI_OPENER"),
        }
        drop(_guard);
        res.expect("WTUI_OPENER fake opener 应成功");
        assert_eq!(std::fs::read_to_string(&out).unwrap(), "https://env.test/x");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn open_url_reports_nonzero_exit_spawn_failure_and_timeout() {
        let dir = tempfile::tempdir().unwrap();
        // 非零退出码。
        let fail = write_script(dir.path(), "opener-fail.sh", "#!/bin/sh\nexit 7\n");
        let plan = opener_plan_with("http://x.test", Some(fail.as_os_str()));
        let err = open_url_with_plan(&plan, Duration::from_secs(2)).await.unwrap_err();
        assert!(err.contains("退出码 7"), "{err}");
        // spawn 失败。
        let missing = opener_plan_with("http://x.test", Some(OsStr::new("/nonexistent/wtui-opener")));
        let err = open_url_with_plan(&missing, Duration::from_secs(2)).await.unwrap_err();
        assert!(err.contains("启动") || err.contains("失败"), "{err}");
        // 超时（有界 ≤ 给定时间，并杀掉子进程）。
        let slow = write_script(dir.path(), "opener-slow.sh", "#!/bin/sh\nexec sleep 1\n");
        let plan = opener_plan_with("http://x.test", Some(slow.as_os_str()));
        let started = Instant::now();
        let err = open_url_with_plan(&plan, Duration::from_millis(60)).await.unwrap_err();
        assert!(err.contains("超时"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(1), "应尽快超时返回");
    }

    static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    #[test]
    fn env_override_parse_handles_non_utf8_and_empty() {
        assert_eq!(opener_program_from(Some(OsStr::new("custom"))), "custom");
        assert_eq!(opener_program_from(Some(&OsString::from(" "))), default_opener_program());
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let non_utf8 = OsStr::from_bytes(b"\xff\xfe");
            assert_eq!(opener_program_from(Some(non_utf8)), default_opener_program());
        }
    }
}
