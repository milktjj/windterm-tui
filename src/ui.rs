//! ratatui 绘制。
//!
//! 界面结构：
//!
//! ```text
//! ┌───────────────────────────────────────────────┬──────────────┐
//! │ 终端（当前 SSH 会话）                        │ 主机列表侧栏 │
//! │                                              │              │
//! ├───────────────────────────────────────────────┤              │
//! │ SFTP 浏览器（可折叠）                        │              │
//! ├───────────────────────────────────────────────┴──────────────┤
//! │ 状态栏：主机 / 连接状态 / 当前目录 / 快捷键提示              │
//! └────────────────────────────────────────────────────────────────┘
//! ```

use ratatui::layout::{Constraint, Direction, Layout as RLayout, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap};
use ratatui::Frame;

use crate::app::{App, Focus, Layout, Modal};
use crate::term::CursorShape;

/// 计算布局。
pub fn compute_layout(area: Rect, app: &App) -> Layout {
    let mut layout = Layout::default();
    if area.width < 10 || area.height < 3 {
        layout.terminal = area;
        layout.status = area;
        return layout;
    }

    let status_height = 1u16;
    let body =
        Rect { x: area.x, y: area.y, width: area.width, height: area.height.saturating_sub(status_height) };
    layout.status = Rect {
        x: area.x,
        y: area.y + area.height.saturating_sub(status_height),
        width: area.width,
        height: status_height,
    };

    let sidebar_width = app.config.general.sidebar_width.min(body.width / 2).max(16);
    let (main, sidebar) = if app.sidebar_visible && body.width > sidebar_width + 20 {
        let sb = Rect {
            x: body.x + body.width - sidebar_width,
            y: body.y,
            width: sidebar_width,
            height: body.height,
        };
        let main = Rect { x: body.x, y: body.y, width: body.width - sidebar_width, height: body.height };
        (main, Some(sb))
    } else {
        (body, None)
    };
    layout.sidebar = sidebar;

    // SFTP 面板占据终端区下方。
    let (terminal_area, sftp_area) = if app.sftp_visible && main.height > 10 {
        let sftp_height = (main.height / 3).clamp(6, 16);
        let term = Rect { x: main.x, y: main.y, width: main.width, height: main.height - sftp_height };
        let sp =
            Rect { x: main.x, y: main.y + main.height - sftp_height, width: main.width, height: sftp_height };
        (term, Some(sp))
    } else {
        (main, None)
    };
    layout.terminal = terminal_area;
    layout.sftp = sftp_area;

    // 主机列表每一项的位置（Block 边框内，每项 1 行）。
    if let Some(sb) = sidebar {
        let list_y = sb.y + 1;
        let item_x = sb.x + 1;
        let item_w = sb.width.saturating_sub(2);
        for (i, _) in app.hosts.iter().enumerate() {
            let y = list_y + i as u16;
            if y + 1 >= sb.y + sb.height {
                break;
            }
            layout.host_rows.push((Rect::new(item_x, y, item_w, 1), i));
        }
    }

    // SFTP 列表每一项的位置。
    if let Some(sp) = sftp_area {
        let list_y = sp.y + 1;
        let item_x = sp.x + 1;
        let item_w = sp.width.saturating_sub(2);
        if let Some(panel) = &app.sftp {
            for (i, _) in panel.entries.iter().enumerate() {
                let y = list_y + i as u16;
                if y + 1 >= sp.y + sp.height {
                    break;
                }
                layout.sftp_rows.push((Rect::new(item_x, y, item_w, 1), i));
            }
        }
    }

    layout
}

/// 绘制整个界面。
pub fn draw(frame: &mut Frame, app: &mut App) {
    let area = frame.area();
    let layout = compute_layout(area, app);

    draw_terminal(frame, app, &layout);
    if let Some(sb) = layout.sidebar {
        draw_sidebar(frame, app, sb);
    }
    if let Some(sp) = layout.sftp {
        draw_sftp(frame, app, sp);
    }
    draw_status(frame, app, layout.status);

    let modal = app.modal.take();
    if let Some(ref m) = modal {
        draw_modal(frame, m, area, &app.leader_label());
    }
    app.modal = modal;

    app.layout = layout;
    app.force_redraw = false;
}

/// 绘制终端内容。
fn draw_terminal(frame: &mut Frame, app: &mut App, layout: &Layout) {
    let area = layout.terminal;
    if area.width == 0 || area.height == 0 {
        return;
    }

    // 先算脏行。
    let rows: Option<Vec<usize>> = if app.force_redraw {
        None
    } else {
        match app.active_session_mut() {
            Some(s) => s.term.damaged_rows(),
            None => None,
        }
    };

    let Some(session_idx) = app.active else {
        // 没有会话：显示欢迎信息。
        let text = vec![
            Line::from(Span::styled(
                "windterm-tui",
                Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
            )),
            Line::from(""),
            Line::from("右侧是主机列表：双击或选中后按 Enter 连接。"),
            Line::from(format!("按 {} 然后按 ? 查看完整快捷键。", app.leader_label())),
        ];
        let p = Paragraph::new(text).wrap(Wrap { trim: false });
        frame.render_widget(p, area);
        return;
    };

    let term = &app.sessions[session_idx].term;
    let info = term.render(frame.buffer_mut(), area, rows.as_deref());
    let (cursor_row, cursor_col, shape) = term.cursor_info();
    app.sessions[session_idx].term.reset_damage();

    // 绘制光标（自己画，以便支持不同形状）。
    if shape != CursorShape::Hidden && cursor_row < area.height as usize && cursor_col < area.width as usize {
        let x = area.x + cursor_col as u16;
        let y = area.y + cursor_row as u16;
        if let Some(cell) = frame.buffer_mut().cell_mut(Position::new(x, y)) {
            match shape {
                CursorShape::Bar => {
                    cell.set_symbol("▏");
                }
                CursorShape::Underline => {
                    cell.set_symbol("_");
                }
                _ => {}
            }
            cell.set_style(cell.style().add_modifier(Modifier::REVERSED));
        }
    }
    let _ = info;
}

/// 绘制主机列表侧栏。
fn draw_sidebar(frame: &mut Frame, app: &App, area: Rect) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::DarkGray))
        .title(Span::styled(" 主机 ", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let items: Vec<ListItem> = app
        .hosts
        .iter()
        .enumerate()
        .map(|(i, h)| {
            let connected = app.session_of_host(&h.id).is_some();
            let marker = if connected { "● " } else { "○ " };
            let mut spans = vec![Span::raw(marker)];
            spans.push(Span::styled(
                h.name.clone(),
                Style::default().fg(if connected { Color::Green } else { Color::White }),
            ));
            spans.push(Span::styled(format!("  {}", h.target()), Style::default().fg(Color::DarkGray)));
            let mut item = ListItem::new(Line::from(spans));
            if i == app.selected_host {
                item = item.style(Style::default().bg(Color::DarkGray).fg(Color::White));
            }
            item
        })
        .collect();

    let list = List::new(items).highlight_style(Style::default().bg(Color::Blue).fg(Color::White));
    let mut state = ListState::default();
    if app.hosts.is_empty() {
        frame.render_widget(
            Paragraph::new(format!("暂无主机\n按 {} n 添加", app.leader_label()))
                .style(Style::default().fg(Color::DarkGray)),
            inner,
        );
        return;
    }
    state.select(Some(app.selected_host.min(app.hosts.len() - 1)));
    frame.render_stateful_widget(list, inner, &mut state);
}

/// 绘制 SFTP 面板。
fn draw_sftp(frame: &mut Frame, app: &App, area: Rect) {
    let panel = match &app.sftp {
        Some(p) => p,
        None => return,
    };
    let title = format!(" SFTP {} ", panel.cwd);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::DarkGray))
        .title(Span::styled(title, Style::default().fg(Color::Green).add_modifier(Modifier::BOLD)));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if let Some(msg) = &panel.message {
        frame.render_widget(Paragraph::new(msg.clone()).style(Style::default().fg(Color::Yellow)), inner);
        return;
    }

    if panel.entries.is_empty() {
        frame.render_widget(Paragraph::new("（空目录）").style(Style::default().fg(Color::DarkGray)), inner);
        return;
    }

    let items: Vec<ListItem> = panel
        .entries
        .iter()
        .map(|e| {
            let icon = if e.is_dir { "📁" } else { "📄" };
            let size = if e.is_dir { String::new() } else { format!("  {}", e.size) };
            ListItem::new(Line::from(vec![
                Span::raw(format!("{icon} {}", e.name)),
                Span::styled(size, Style::default().fg(Color::DarkGray)),
            ]))
        })
        .collect();
    let list = List::new(items).highlight_style(Style::default().bg(Color::Blue).fg(Color::White));
    let mut state = ListState::default();
    state.select(Some(panel.selected.min(panel.entries.len() - 1)));
    frame.render_stateful_widget(list, inner, &mut state);
}

/// 绘制状态栏。
fn draw_status(frame: &mut Frame, app: &App, area: Rect) {
    let host_text = match app.active_session() {
        Some(s) => format!("{} ({})", s.host.name, s.host.target()),
        None => match app.hosts.get(app.selected_host) {
            Some(h) => format!("{} ({})", h.name, h.target()),
            None => "未连接".to_string(),
        },
    };
    let conn_text = match app.active_session() {
        Some(s) if s.alive => "已连接".to_string(),
        Some(_) => "已断开".to_string(),
        None => "离线".to_string(),
    };
    let cwd = app.sftp.as_ref().map(|p| p.cwd.clone()).unwrap_or_else(|| "-".to_string());
    let focus = match app.focus {
        Focus::Terminal => "终端",
        Focus::Sidebar => "侧栏",
        Focus::Sftp => "SFTP",
    };

    let mut spans = vec![
        Span::styled(" 主机 ", Style::default().fg(Color::Black).bg(Color::Cyan)),
        Span::raw(host_text),
        Span::raw("  "),
        Span::styled("状态 ", Style::default().fg(Color::Black).bg(Color::Green)),
        Span::raw(conn_text),
        Span::raw("  "),
        Span::styled("目录 ", Style::default().fg(Color::Black).bg(Color::Magenta)),
        Span::raw(cwd),
        Span::raw("  "),
        Span::styled("焦点 ", Style::default().fg(Color::Black).bg(Color::Yellow)),
        Span::raw(focus),
    ];

    if let Some(status) = &app.status {
        let color = match status.kind {
            crate::app::StatusKind::Info => Color::Gray,
            crate::app::StatusKind::Success => Color::Green,
            crate::app::StatusKind::Error => Color::Red,
        };
        spans.push(Span::raw("  "));
        spans.push(Span::styled(status.text.clone(), Style::default().fg(color)));
    }

    let hint = format!(" {}=leader  ?=帮助 ", app.leader_label());
    let line = Line::from(spans);
    let p = Paragraph::new(line).style(Style::default().bg(Color::Rgb(24, 24, 24)));
    frame.render_widget(p, area);

    // 右侧提示（如果空间足够）。
    if area.width > 90 {
        let hint_area = Rect {
            x: area.x + area.width - hint.chars().count() as u16 - 1,
            y: area.y,
            width: hint.chars().count() as u16 + 1,
            height: 1,
        };
        if hint_area.x > area.x {
            frame.render_widget(Paragraph::new(hint).style(Style::default().fg(Color::DarkGray)), hint_area);
        }
    }
}

/// 绘制模态框。
fn draw_modal(frame: &mut Frame, modal: &Modal, area: Rect, leader: &str) {
    let (title, body, height) = match modal {
        Modal::MasterPassword(m) => (
            " 主密码 ".to_string(),
            vec![
                Line::from(if m.confirm {
                    "请再次输入主密码："
                } else {
                    "请输入主密码（留空表示不使用凭据库）："
                }),
                Line::from(""),
                Line::from(Span::styled(
                    format!(
                        "{}{}",
                        "*".repeat(m.input.chars().count()),
                        if m.input.is_empty() { "（空）" } else { "" }
                    ),
                    Style::default().fg(Color::Yellow),
                )),
            ],
            6,
        ),
        Modal::Credentials(c) => {
            let mut lines = Vec::new();
            for (i, item) in c.items.iter().enumerate() {
                let marker = if i == c.selected { "▶ " } else { "  " };
                lines.push(Line::from(format!("{marker}{}", item.label)));
            }
            if lines.is_empty() {
                lines.push(Line::from("（凭据库为空）"));
            }
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "↑/↓ 选择  Enter 确认  Esc 取消",
                Style::default().fg(Color::DarkGray),
            )));
            (format!(" {} ", c.title), lines, (c.items.len() as u16 + 4).min(18))
        }
        Modal::HostEditor(h) => {
            let mut lines = Vec::new();
            for (i, name) in crate::app::HOST_FIELDS.iter().enumerate() {
                let value = if i == h.field { h.field_value() } else { h.field_value_at(i) };
                let marker = if i == h.field { "▶ " } else { "  " };
                let style = if i == h.field {
                    Style::default().fg(Color::Cyan)
                } else {
                    Style::default().fg(Color::White)
                };
                lines.push(Line::from(vec![
                    Span::raw(marker),
                    Span::styled(format!("{name:<10}"), Style::default().fg(Color::DarkGray)),
                    Span::styled(value, style),
                ]));
            }
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "↑/↓ 选字段  Enter 编辑  Ctrl+S 保存  Esc 取消",
                Style::default().fg(Color::DarkGray),
            )));
            (" 编辑主机 ".to_string(), lines, (crate::app::HOST_FIELDS.len() as u16 + 3))
        }
        Modal::Confirm(c) => (
            " 确认 ".to_string(),
            vec![Line::from(c.message.clone()), Line::from(""), Line::from("Enter/y 确认   Esc/n 取消")],
            5,
        ),
        Modal::TextInput(t) => (
            format!(" {} ", t.title),
            vec![
                Line::from(t.hint.clone()),
                Line::from(""),
                Line::from(Span::styled(
                    if t.input.is_empty() { "（空）".to_string() } else { t.input.clone() },
                    Style::default().fg(Color::Yellow),
                )),
            ],
            6,
        ),
        Modal::Help => {
            let lines = vec![
                Line::from(Span::styled(
                    format!("全局快捷键（{leader} 为 leader 键，可在 config.toml 里改）"),
                    Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
                )),
                Line::from(format!("  {leader} h    显示/隐藏主机侧栏")),
                Line::from(format!("  {leader} s    显示/隐藏 SFTP 浏览器")),
                Line::from(format!("  {leader} n    新建主机")),
                Line::from(format!("  {leader} e    编辑当前主机")),
                Line::from(format!("  {leader} d    删除当前主机")),
                Line::from(format!("  {leader} i    导入 ~/.ssh/config")),
                Line::from(format!("  {leader} f    切换焦点（终端/侧栏/SFTP）")),
                Line::from(format!("  {leader} p    设置当前主机的登录密码")),
                Line::from(format!("  {leader} k    设置当前主机的私钥口令")),
                Line::from(format!("  {leader} r    重连当前会话")),
                Line::from(format!("  {leader} x    断开当前会话")),
                Line::from(format!("  {leader} q    退出")),
                Line::from(format!("  {leader} ?    显示本帮助")),
                Line::from(format!("  {leader} Tab  把 Tab 发送给远端")),
                Line::from(""),
                Line::from(Span::styled(
                    "会话与终端",
                    Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
                )),
                Line::from("  Tab / Shift+Tab  切换会话"),
                Line::from("  PgUp / PgDn      本地回滚查看（可在配置里改）"),
                Line::from("  Home             回滚到最早"),
                Line::from("  Alt+Up / Alt+Down 按行回滚（MacBook 没有 PgUp/PgDn）"),
                Line::from("  Ctrl+Shift+C/V   复制 / 粘贴"),
                Line::from("  Cmd+C / Cmd+V    复制 / 粘贴（macOS）"),
                Line::from("  鼠标拖选         选择终端文本"),
                Line::from("  鼠标滚轮         回滚查看"),
                Line::from("  鼠标双击主机     连接"),
                Line::from(""),
                Line::from(Span::styled(
                    "侧栏（焦点在侧栏时）",
                    Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
                )),
                Line::from("  ↑/↓ 或 j/k 选择，Enter 连接，a 新增，e 编辑，d 删除"),
                Line::from(""),
                Line::from(Span::styled(
                    "SFTP（焦点在 SFTP 时）",
                    Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
                )),
                Line::from("  Enter 进入目录/下载  u 上传  d 下载  n 新建目录"),
                Line::from("  r 重命名  x 删除  h 显示隐藏文件  f 刷新"),
                Line::from("  . 或 Backspace 上一级"),
            ];
            // 高度按内容行数计算，避免最后几行被裁掉。
            let height = (lines.len() as u16 + 2).min(40);
            (" 帮助 ".to_string(), lines, height)
        }
        Modal::Message { title, body } => (format!(" {title} "), vec![Line::from(body.clone())], 5),
    };

    let width = 76.min(area.width.saturating_sub(4)).max(20);
    let height = height.min(area.height.saturating_sub(2)).max(3);
    let rect = Rect {
        x: area.x + (area.width.saturating_sub(width)) / 2,
        y: area.y + (area.height.saturating_sub(height)) / 2,
        width,
        height,
    };

    frame.render_widget(Clear, rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan))
        .title(Span::styled(title, Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    frame.render_widget(Paragraph::new(body).wrap(Wrap { trim: false }), inner);
}

/// 供测试使用的辅助：把若干行拼成字符串。
pub fn buffer_to_lines(buf: &ratatui::buffer::Buffer) -> Vec<String> {
    let area = buf.area();
    (0..area.height)
        .map(|y| (0..area.width).map(|x| buf[(x, y)].symbol().to_string()).collect::<String>())
        .collect()
}

/// 便捷函数：生成一个纵向切分。
pub fn split_vertical(area: Rect, constraints: &[Constraint]) -> std::vec::IntoIter<Rect> {
    RLayout::default()
        .direction(Direction::Vertical)
        .constraints(constraints.to_vec())
        .split(area)
        .iter()
        .copied()
        .collect::<Vec<_>>()
        .into_iter()
}
