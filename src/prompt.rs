//! 终端外的主密码输入（不回显）。

use std::io::{BufRead, IsTerminal, Write};

use crossterm::event::{Event, KeyCode, KeyEventKind};
use crossterm::terminal::{disable_raw_mode, enable_raw_mode};

/// 读取一行秘密输入。
///
/// * 在 TTY 上关闭回显；
/// * 非 TTY（例如脚本 / 管道）时从标准输入读一行。
///
/// 返回 `None` 表示用户直接回车（空）。
pub fn read_secret(prompt: &str) -> std::io::Result<Option<String>> {
    let mut stdout = std::io::stdout();
    write!(stdout, "{prompt}")?;
    stdout.flush()?;

    if !std::io::stdin().is_terminal() {
        let mut line = String::new();
        let mut input = std::io::stdin().lock();
        input.read_line(&mut line)?;
        let trimmed = line.trim_end_matches(['\r', '\n']).to_string();
        println!();
        return Ok(Some(trimmed));
    }

    enable_raw_mode()?;
    let mut buf = String::new();
    let result = loop {
        match crossterm::event::read() {
            Ok(Event::Key(k)) if k.kind != KeyEventKind::Release => match k.code {
                KeyCode::Enter => break Ok(()),
                KeyCode::Esc => {
                    buf.clear();
                    break Ok(());
                }
                KeyCode::Backspace => {
                    buf.pop();
                }
                KeyCode::Char(c) => buf.push(c),
                _ => {}
            },
            Ok(_) => {}
            Err(e) => break Err(e),
        }
    };
    let _ = disable_raw_mode();
    println!();
    result?;

    if buf.is_empty() {
        Ok(None)
    } else {
        Ok(Some(buf))
    }
}
