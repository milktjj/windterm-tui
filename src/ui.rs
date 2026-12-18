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

use ratatui::layout::{Alignment, Constraint, Direction, Layout as RLayout, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, Paragraph, Wrap};
use ratatui::Frame;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::app::{App, Focus, Layout, Modal, ModalButton, ModalLayout, SessionChipHit, SftpRuntime};
use crate::keymap::{self, HelpStyle};
use crate::menu::{self, BAR_MENUS};
use crate::scrolling::ScrollWindow;
use crate::session::{SessionRecord, SessionState};
use crate::ssh::Role;
use crate::term::CursorShape;

/// 模态框列表一次最多显示的行数（超出使用 ScrollWindow 滚动窗口）。
const MODAL_LIST_CAP: usize = 8;

/// 计算布局。
pub fn compute_layout(area: Rect, app: &App) -> Layout {
    let mut layout = Layout::default();
    if area.width < 10 || area.height < 3 {
        layout.menu_bar = Rect { x: area.x, y: area.y, width: area.width, height: area.height.min(1) };
        layout.terminal = area;
        layout.status = area;
        return layout;
    }

    let menu_height = 1u16;
    layout.menu_bar = Rect { x: area.x, y: area.y, width: area.width, height: menu_height };

    // 顶部菜单条每一项的位置（中文按显示宽度占 2 列）。
    let mut x = area.x;
    for kind in BAR_MENUS {
        let text = format!(" {} ", menu::menu_label(kind));
        let w = UnicodeWidthStr::width(text.as_str()) as u16;
        if x + w > area.x + area.width {
            break;
        }
        layout.menu_bar_items.push((Rect::new(x, area.y, w, 1), kind));
        x += w;
    }

    // 会话栏：菜单条下方 1 行；配置开启、至少 1 条记录且总高度 ≥8 才显示。
    let show_session_bar = app.config.general.session_bar && !app.sessions.is_empty() && area.height >= 8;
    let session_height = u16::from(show_session_bar);
    if show_session_bar {
        let bar = Rect { x: area.x, y: area.y + menu_height, width: area.width, height: 1 };
        layout.session_bar = Some(bar);
        layout.session_chips = compute_session_chips(bar, app);
    }

    let status_height = 1u16;
    let key_bar_height = 1u16;
    let body_y = area.y + menu_height + session_height;
    let body_height =
        area.height.saturating_sub(menu_height + session_height + key_bar_height + status_height);
    let body = Rect { x: area.x, y: body_y, width: area.width, height: body_height };
    layout.key_bar = Rect {
        x: area.x,
        y: area.y + area.height.saturating_sub(status_height + key_bar_height),
        width: area.width,
        height: key_bar_height,
    };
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
    let (terminal_area, sftp_area) = if app.sftp_visible
        && app.active_sftp_allowed()
        && app.active_sftp().is_some()
        && main.height > 10
    {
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

    // 主机列表每一项的位置（Block 边框内，每项 1 行；滚动窗口内可见行 → 过滤后原始下标）。
    if let Some(sb) = sidebar {
        let inner_h = sb.height.saturating_sub(2) as usize;
        let visible = app.filtered_host_indices();
        if inner_h > 0 && !visible.is_empty() {
            let selected_pos = visible.iter().position(|&i| i == app.selected_host).unwrap_or(0);
            let win = ScrollWindow::new(visible.len(), inner_h, selected_pos);
            let list_y = sb.y + 1;
            let item_x = sb.x + 1;
            let item_w = sb.width.saturating_sub(2);
            for (row_i, pos) in win.visible_range().enumerate() {
                let orig_idx = visible[pos];
                layout.host_rows.push((Rect::new(item_x, list_y + row_i as u16, item_w, 1), orig_idx));
            }
        }
    }

    // SFTP 列表每一项的位置（滚动窗口内的可见行 → 过滤后的原始条目下标）。
    if let Some(sp) = sftp_area {
        if let Some(rt) = app.active_sftp() {
            let inner = Rect {
                x: sp.x + 1,
                y: sp.y + 1,
                width: sp.width.saturating_sub(2),
                height: sp.height.saturating_sub(2),
            };
            let list_area = sftp_list_area(inner, rt);
            let visible = app.filtered_sftp_indices();
            if list_area.width > 0 && list_area.height > 0 && !visible.is_empty() {
                let selected_pos = visible.iter().position(|&i| i == rt.selected).unwrap_or(0);
                let win = ScrollWindow::new(visible.len(), list_area.height as usize, selected_pos);
                for (row_i, pos) in win.visible_range().enumerate() {
                    let idx = visible[pos];
                    layout
                        .sftp_rows
                        .push((Rect::new(list_area.x, list_area.y + row_i as u16, list_area.width, 1), idx));
                }
            }
        }
    }

    // 展开的菜单（顶部下拉或右键上下文菜单）的位置和菜单项矩形。
    if let Some(menu) = &app.menu {
        let items = menu::menu_items(menu.kind);
        if !items.is_empty() {
            let max_label = items.iter().map(|it| UnicodeWidthStr::width(it.label) as u16).max().unwrap_or(0);
            let popup_w = (max_label + 4).max(12).min(area.width);
            let needed_h = items.len() as u16 + 2;
            let (mut px, mut py) =
                match (menu.anchor, layout.menu_bar_items.iter().find(|(_, k)| *k == menu.kind)) {
                    (Some((ax, ay)), _) => (ax, ay),
                    (None, Some((bar_rect, _))) => (bar_rect.x, bar_rect.y + bar_rect.height),
                    (None, None) => (area.x, area.y + menu_height),
                };
            let max_h = if menu.anchor.is_none() {
                area.height.saturating_sub(menu_height).max(1)
            } else {
                area.height.max(1)
            };
            let popup_h = needed_h.min(max_h);
            if px + popup_w > area.x + area.width {
                px = (area.x + area.width).saturating_sub(popup_w).max(area.x);
            }
            if px < area.x {
                px = area.x;
            }
            if py + popup_h > area.y + area.height {
                py = (area.y + area.height).saturating_sub(popup_h).max(area.y);
            }
            if py < area.y {
                py = area.y;
            }
            let popup = Rect::new(px, py, popup_w, popup_h);
            layout.menu_popup = Some(popup);
            let inner_y = popup.y + 1;
            let inner_h = popup.height.saturating_sub(2);
            let item_x = popup.x + 1;
            let item_w = popup.width.saturating_sub(2);
            for i in 0..items.len() {
                if i as u16 >= inner_h {
                    break;
                }
                layout.menu_items.push((Rect::new(item_x, inner_y + i as u16, item_w, 1), i));
            }
        }
    }

    layout
}

/// 绘制整个界面。
pub fn draw(frame: &mut Frame, app: &mut App) {
    let area = frame.area();
    let mut layout = compute_layout(area, app);

    draw_terminal(frame, app, &layout);
    if let Some(sb) = layout.sidebar {
        draw_sidebar(frame, app, sb);
    }
    if let Some(sp) = layout.sftp {
        draw_sftp(frame, app, sp);
    }
    draw_menu_bar(frame, app, &layout);
    draw_session_bar(frame, app, &layout);
    if app.search.active {
        draw_search_bar(frame, app, layout.key_bar);
    } else {
        draw_key_bar(frame, app, layout.key_bar);
    }
    draw_status(frame, app, layout.status);
    draw_menu_dropdown(frame, app, &layout);

    let modal = app.modal.take();
    if let Some(ref m) = modal {
        layout.modal = Some(draw_modal(frame, app, m, area));
    } else {
        layout.modal = None;
    }
    app.modal = modal;

    app.layout = layout;
    app.force_redraw = false;
}

/// 会话状态对应的符号（颜色与符号共同区分状态）。
pub fn session_state_symbol(state: SessionState) -> &'static str {
    match state {
        SessionState::Pending => "◌",
        SessionState::Authenticating => "…",
        SessionState::Connected => "●",
        SessionState::Reconnecting => "↻",
        SessionState::Disconnected => "○",
        SessionState::Failed => "!",
    }
}

/// 会话状态对应的颜色。
pub fn session_state_color(state: SessionState) -> Color {
    match state {
        SessionState::Pending => Color::Yellow,
        SessionState::Authenticating => Color::LightBlue,
        SessionState::Connected => Color::Green,
        SessionState::Reconnecting => Color::Magenta,
        SessionState::Disconnected => Color::Gray,
        SessionState::Failed => Color::Red,
    }
}

const SESSION_BAR_BG: Color = Color::Rgb(22, 24, 32);
const SESSION_CHIP_ACTIVE_BG: Color = Color::Rgb(58, 78, 108);

fn session_chip_prefix_w(index: usize) -> usize {
    format!("[{}] ", index + 1).len()
}

/// chip 固定宽度：`[n] ` + 空格 + 符号 + 空格 + `✕`。
fn session_chip_fixed_width(index: usize) -> usize {
    session_chip_prefix_w(index) + 4
}

fn session_chip_desired_width(rec: &SessionRecord, index: usize) -> usize {
    session_chip_fixed_width(index) + UnicodeWidthStr::width(rec.host_label.as_str())
}

/// 生成恰好 `width` 列宽的 chip 文本（名称过长时用 `…` 截断，并保持尾部符号与 `✕`）。
fn session_chip_text(rec: &SessionRecord, index: usize, width: usize) -> String {
    let prefix = format!("[{}] ", index + 1);
    let sym = session_state_symbol(rec.state);
    let prefix_w = UnicodeWidthStr::width(prefix.as_str());
    if width <= prefix_w {
        return truncate_to_width(&prefix, width);
    }
    let fixed = prefix_w + 4;
    if width < fixed {
        let base = format!("{} {}", prefix.trim_end(), sym);
        return truncate_to_width(&base, width);
    }
    let name_w = width - fixed;
    let name = if name_w == 0 {
        String::new()
    } else {
        let truncated = truncate_to_width(&rec.host_label, name_w);
        let used = UnicodeWidthStr::width(truncated.as_str());
        format!("{truncated}{}", " ".repeat(name_w.saturating_sub(used)))
    };
    format!("{prefix}{name} {sym} ✕")
}

/// 按可用宽度分配会话 chip：当前活动 chip 始终保留，其余按顺序截断 `…` 或省略。
fn compute_session_chips(bar: Rect, app: &App) -> Vec<SessionChipHit> {
    let n = app.sessions.len();
    if n == 0 || bar.width == 0 {
        return Vec::new();
    }
    let active_idx = app.active.unwrap_or(0).min(n - 1);
    let desired: Vec<usize> =
        app.sessions.iter().enumerate().map(|(i, r)| session_chip_desired_width(r, i)).collect();
    let budget = bar.width as usize;
    let active_w = desired[active_idx].min(budget);
    let remaining = budget - active_w;
    let mut alloc: Vec<Option<usize>> = vec![None; n];
    alloc[active_idx] = Some(active_w);
    let mut remaining = remaining;
    for i in 0..n {
        if i == active_idx {
            continue;
        }
        // 其余每个 chip 需要与前一个已渲染 chip 间隔 1 列，且至少保留省略后的名称 1 列。
        let min_w = session_chip_fixed_width(i) + 1;
        if remaining > desired[i] {
            alloc[i] = Some(desired[i]);
            remaining -= desired[i] + 1;
        } else if remaining > min_w {
            alloc[i] = Some(remaining - 1);
            remaining = 0;
        } else {
            break;
        }
    }
    let mut chips = Vec::new();
    let mut x = bar.x;
    let mut rendered = 0usize;
    for (i, slot) in alloc.iter().enumerate() {
        let Some(w) = *slot else { continue };
        if rendered > 0 {
            x = x.saturating_add(1);
        }
        if w == 0 || x >= bar.x + bar.width {
            break;
        }
        let actual = (w as u16).min(bar.x + bar.width - x);
        let rect = Rect::new(x, bar.y, actual, 1);
        let close_rect = Rect::new(x + actual.saturating_sub(1), bar.y, 1, 1);
        chips.push(SessionChipHit { session_id: app.sessions[i].id, index: i, rect, close_rect });
        x += actual;
        rendered += 1;
    }
    chips
}

/// 绘制顶部会话栏：每记录一个 chip，活动高亮；宽度不足时活动 chip 始终可见。
fn draw_session_bar(frame: &mut Frame, app: &App, layout: &Layout) {
    let Some(bar) = layout.session_bar else {
        return;
    };
    if bar.width == 0 || bar.height == 0 {
        return;
    }
    frame.render_widget(Paragraph::new("").style(Style::default().bg(SESSION_BAR_BG)), bar);
    let mut right_edge = bar.x;
    for hit in &layout.session_chips {
        let Some(rec) = app.sessions.get(hit.index) else {
            continue;
        };
        if hit.session_id != rec.id || hit.rect.width == 0 {
            continue;
        }
        let active = app.active == Some(hit.index);
        let color = session_state_color(rec.state);
        let style = if active {
            Style::default().fg(color).bg(SESSION_CHIP_ACTIVE_BG).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(color).bg(SESSION_BAR_BG)
        };
        let text = session_chip_text(rec, hit.index, hit.rect.width as usize);
        frame.render_widget(Paragraph::new(Line::from(Span::styled(text, style))), hit.rect);
        right_edge = right_edge.max(hit.rect.x + hit.rect.width);
    }
    // 被省略的会话：若行尾有空余列，绘制 `…` 提示还有更多会话。
    if layout.session_chips.len() < app.sessions.len() && right_edge < bar.x + bar.width && bar.width >= 2 {
        let marker = Rect::new(right_edge, bar.y, 1, 1);
        frame.render_widget(
            Paragraph::new(Span::styled("…", Style::default().fg(Color::DarkGray).bg(SESSION_BAR_BG))),
            marker,
        );
    }
}

/// 绘制顶部菜单条。
fn draw_menu_bar(frame: &mut Frame, app: &App, layout: &Layout) {
    let area = layout.menu_bar;
    if area.width == 0 || area.height == 0 {
        return;
    }
    let bg = Style::default().bg(Color::Rgb(32, 32, 40));
    frame.render_widget(Paragraph::new("").style(bg), area);
    let active_kind = app.menu.as_ref().filter(|m| m.anchor.is_none()).map(|m| m.kind);
    for (rect, kind) in &layout.menu_bar_items {
        let text = format!(" {} ", menu::menu_label(*kind));
        let style = if Some(*kind) == active_kind {
            Style::default().bg(Color::Cyan).fg(Color::Black).add_modifier(Modifier::BOLD)
        } else {
            bg.fg(Color::White)
        };
        frame.render_widget(Paragraph::new(Line::from(Span::styled(text, style))), *rect);
    }
}

/// 绘制展开的下拉菜单 / 右键上下文菜单（覆盖层）。
fn draw_menu_dropdown(frame: &mut Frame, app: &App, layout: &Layout) {
    let Some(menu) = &app.menu else {
        return;
    };
    let Some(popup) = layout.menu_popup else {
        return;
    };
    let defs = menu::menu_items(menu.kind);
    frame.render_widget(Clear, popup);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan))
        .style(Style::default().bg(Color::Rgb(24, 24, 24)));
    frame.render_widget(block, popup);
    for (rect, idx) in &layout.menu_items {
        let Some(def) = defs.get(*idx) else {
            continue;
        };
        let selected = *idx == menu.selected;
        let style = if selected {
            Style::default().bg(Color::Cyan).fg(Color::Black).add_modifier(Modifier::BOLD)
        } else {
            Style::default().bg(Color::Rgb(24, 24, 24)).fg(Color::White)
        };
        let line = Line::from(Span::styled(format!(" {}", def.label), style));
        frame.render_widget(Paragraph::new(line).style(style), *rect);
    }
}

/// 非 Connected 状态的空终端占位文字。
fn placeholder_lines(rec: &SessionRecord) -> Option<Vec<Line<'static>>> {
    match rec.state {
        SessionState::Connected => None,
        SessionState::Pending => Some(vec![
            Line::from(Span::styled(
                format!("正在连接 {}…", rec.host_label),
                Style::default().fg(Color::Cyan),
            )),
            Line::from(Span::styled("请稍候", Style::default().fg(Color::DarkGray))),
        ]),
        SessionState::Authenticating => {
            Some(vec![Line::from(Span::styled("等待认证…", Style::default().fg(Color::Yellow)))])
        }
        SessionState::Reconnecting => Some(vec![Line::from(Span::styled(
            format!("重连中…（第 {} 次）", rec.attempt),
            Style::default().fg(Color::Yellow),
        ))]),
        SessionState::Disconnected => {
            let reason =
                rec.last_error.as_ref().map(|e| e.to_string()).unwrap_or_else(|| "用户断开".to_string());
            Some(vec![
                Line::from(Span::styled("已断开", Style::default().fg(Color::Gray))),
                Line::from(Span::styled(reason, Style::default().fg(Color::DarkGray))),
            ])
        }
        SessionState::Failed => {
            let mut lines = vec![Line::from(Span::styled(
                "连接失败",
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            ))];
            if let Some(err) = &rec.last_error {
                lines.push(Line::from(Span::styled(err.to_string(), Style::default().fg(Color::Red))));
            }
            if let Some(kind) = rec.auth_failure_kind {
                let recovery = match kind {
                    crate::ssh::AuthRejectKind::Password => "按 p 重新输入密码 / 更换凭证",
                    crate::ssh::AuthRejectKind::KeyPassphrase => "按 p 重新输入私钥口令 / 更换凭证",
                    crate::ssh::AuthRejectKind::PublicKey => "按 p 更换凭证（公钥被拒，请检查私钥路径）",
                };
                lines.push(Line::from(Span::styled(recovery, Style::default().fg(Color::Yellow))));
                if kind == crate::ssh::AuthRejectKind::PublicKey {
                    lines.push(Line::from(Span::styled(
                        "公钥被拒不提供纯重输口令项，可换用含密码/口令的配对凭证",
                        Style::default().fg(Color::DarkGray),
                    )));
                }
            }
            lines.push(Line::from(Span::styled("按 R 重试", Style::default().fg(Color::Yellow))));
            Some(lines)
        }
    }
}

fn render_placeholder(frame: &mut Frame, area: Rect, lines: Vec<Line<'static>>) {
    let height = (lines.len() as u16).min(area.height);
    if height == 0 {
        return;
    }
    let y = area.y + area.height.saturating_sub(height) / 2;
    let rect = Rect { x: area.x, y, width: area.width, height };
    let p = Paragraph::new(lines).alignment(Alignment::Center).wrap(Wrap { trim: false });
    frame.render_widget(p, rect);
}

/// 绘制终端内容。
fn draw_terminal(frame: &mut Frame, app: &mut App, layout: &Layout) {
    let area = layout.terminal;
    if area.width == 0 || area.height == 0 {
        return;
    }

    let Some(session_idx) = app.active else {
        // 没有会话：显示欢迎信息。
        let text = vec![
            Line::from(Span::styled(
                "windterm-tui",
                Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
            )),
            Line::from(""),
            Line::from("右侧是主机列表：双击或选中后按 Enter 连接。"),
            Line::from("按 ? 查看全部命令模式单键快捷键。"),
        ];
        let p = Paragraph::new(text).wrap(Wrap { trim: false });
        frame.render_widget(p, area);
        return;
    };

    let state = app.sessions[session_idx].state;
    let placeholder = if app.sessions[session_idx].term.is_empty() {
        placeholder_lines(&app.sessions[session_idx])
    } else {
        None
    };
    if let Some(lines) = placeholder {
        render_placeholder(frame, area, lines);
        return;
    }

    // ratatui 每帧提供的是全新/清空的缓冲区，因此每帧都必须把终端可见区完整
    // 写进 buffer；不能只画 `Term::damage()` 的脏行，否则未绘制的历史行在新帧
    // 中会变成空白（表现为只显示当前输入行，选区/整屏重绘时闪一下又消失）。
    let (cursor_row, cursor_col, shape) = {
        let term = &app.sessions[session_idx].term;
        let search = if app.search.active { Some(&app.search) } else { None };
        let _info = term.render_with_search(frame.buffer_mut(), area, None, search);
        term.cursor_info()
    };
    // 清空 damage 记录，避免跨帧累积（本帧已完整重绘，无需依赖增量信息）。
    app.sessions[session_idx].term.reset_damage();

    // 仅在 Connected 状态绘制光标；断开/失败保留内容为只读。
    if state == SessionState::Connected
        && shape != CursorShape::Hidden
        && cursor_row < area.height as usize
        && cursor_col < area.width as usize
    {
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
}

/// 绘制主机列表侧栏。
fn draw_sidebar(frame: &mut Frame, app: &App, area: Rect) {
    let focused = app.focus == Focus::Sidebar;
    let visible = app.filtered_host_indices();
    let selected_pos = visible.iter().position(|&i| i == app.selected_host).unwrap_or(0);
    let win = ScrollWindow::new(visible.len(), area.height.saturating_sub(2) as usize, selected_pos);
    let filter_info = if app.sidebar_filter.is_filtering() || app.sidebar_filter.active {
        let q = if app.sidebar_filter.query.is_empty() { "_" } else { app.sidebar_filter.query.as_str() };
        format!(" 过滤: {q} ({}/{})", visible.len(), app.hosts.len())
    } else {
        String::new()
    };
    let pos_info = format!(" [{}]", win.position_label(selected_pos));
    let title = if focused {
        format!(" ▶ 主机{filter_info}{pos_info} ")
    } else {
        format!(" 主机{filter_info}{pos_info} ")
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(if focused { Color::Yellow } else { Color::DarkGray }))
        .title(Span::styled(title, Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if app.hosts.is_empty() {
        frame.render_widget(
            Paragraph::new("暂无主机\n侧栏焦点按 a 新建（? 帮助）")
                .style(Style::default().fg(Color::DarkGray)),
            inner,
        );
        return;
    }
    if visible.is_empty() {
        frame.render_widget(Paragraph::new("无匹配项").style(Style::default().fg(Color::DarkGray)), inner);
        return;
    }

    let items: Vec<ListItem> = win
        .visible_range()
        .map(|pos| {
            let i = visible[pos];
            let h = &app.hosts[i];
            let connected = app.session_of_host(&h.id).is_some();
            let star = if h.favorite { "★" } else { "" };
            let marker = if connected { "● " } else { "○ " };
            let mut meta = String::new();
            if !h.group.trim().is_empty() {
                meta.push_str(&format!(" [{}]", h.group.trim()));
            }
            for tag in &h.tags {
                meta.push_str(&format!(" #{tag}"));
            }
            let full = format!("{star}{marker}{}{meta}  {}", h.name, app.effective_target(h));
            let text = truncate_to_width(&full, inner.width as usize);
            let fg = if i == app.selected_host {
                Color::White
            } else if connected {
                Color::Green
            } else {
                Color::White
            };
            let mut item = ListItem::new(Line::from(Span::styled(text, Style::default().fg(fg))));
            if i == app.selected_host {
                item = item.style(Style::default().bg(Color::DarkGray).fg(Color::White));
            }
            item
        })
        .collect();

    let list = List::new(items);
    frame.render_widget(list, inner);
}

/// SFTP 面板底部进度/队列行文本。
fn sftp_footer_text(rt: &SftpRuntime) -> Option<String> {
    if let Some(progress) = rt.progress_text() {
        if rt.queue.is_empty() {
            return Some(progress);
        }
        return Some(format!("{progress}  （队列 {}）", rt.queue.len()));
    }
    if !rt.queue.is_empty() {
        return Some(format!("队列中 {} 个传输任务", rt.queue.len()));
    }
    if rt.pending_plan.is_some() && !rt.active.is_some() {
        return Some("等待覆盖确认…".to_string());
    }
    None
}

/// SFTP 面板列表区域（扣除顶部消息行与底部进度行）。
fn sftp_list_area(inner: Rect, rt: &SftpRuntime) -> Rect {
    let top = u16::from(rt.message.is_some());
    let bottom = u16::from(sftp_footer_text(rt).is_some());
    if inner.height <= top + bottom {
        return Rect { x: inner.x, y: inner.y + top.min(inner.height), width: inner.width, height: 0 };
    }
    Rect { x: inner.x, y: inner.y + top, width: inner.width, height: inner.height - top - bottom }
}

/// 绘制 SFTP 面板。
fn draw_sftp(frame: &mut Frame, app: &App, area: Rect) {
    let Some(rt) = app.active_sftp() else {
        return;
    };
    let focused = app.focus == Focus::Sftp;
    let visible = app.filtered_sftp_indices();
    let filter_info = if rt.filter.is_filtering() || rt.filter.active {
        let q = if rt.filter.query.is_empty() { "_" } else { rt.filter.query.as_str() };
        format!(" 过滤: {q} ({}/{})", visible.len(), rt.entries.len())
    } else {
        String::new()
    };
    let selected_pos = visible.iter().position(|&i| i == rt.selected);
    let pos_label = match selected_pos {
        Some(p) if !visible.is_empty() => format!(" [{}/{}]", p + 1, visible.len()),
        _ => " [0/0]".to_string(),
    };
    let title = if focused {
        format!(" ▶ SFTP {}{filter_info}{pos_label} ", rt.cwd)
    } else {
        format!(" SFTP {}{filter_info}{pos_label} ", rt.cwd)
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(if focused { Color::Yellow } else { Color::DarkGray }))
        .title(Span::styled(title, Style::default().fg(Color::Green).add_modifier(Modifier::BOLD)));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if let Some(msg) = &rt.message {
        if inner.height > 0 {
            let msg_area = Rect::new(inner.x, inner.y, inner.width, 1);
            frame.render_widget(
                Paragraph::new(msg.clone()).style(Style::default().fg(Color::Yellow)),
                msg_area,
            );
        }
    }
    let list_area = sftp_list_area(inner, rt);
    let footer = sftp_footer_text(rt);
    if let Some(footer) = footer {
        if inner.height > 0 {
            let y = inner.y + inner.height - 1;
            let footer_area = Rect::new(inner.x, y, inner.width, 1);
            frame
                .render_widget(Paragraph::new(footer).style(Style::default().fg(Color::Yellow)), footer_area);
        }
    }

    if list_area.height == 0 || list_area.width == 0 {
        return;
    }
    if rt.entries.is_empty() {
        frame.render_widget(
            Paragraph::new("（空目录）").style(Style::default().fg(Color::DarkGray)),
            list_area,
        );
        return;
    }
    if visible.is_empty() {
        frame
            .render_widget(Paragraph::new("无匹配项").style(Style::default().fg(Color::DarkGray)), list_area);
        return;
    }
    let win = ScrollWindow::new(visible.len(), list_area.height as usize, selected_pos.unwrap_or(0));
    for (row_i, pos) in win.visible_range().enumerate() {
        let idx = visible[pos];
        let e = &rt.entries[idx];
        let icon = if e.is_dir { "📁" } else { "📄" };
        let size = if e.is_dir { String::new() } else { format!("  {}", e.size) };
        let line = Line::from(vec![
            Span::raw(format!("{icon} {}", e.name)),
            Span::styled(size, Style::default().fg(Color::DarkGray)),
        ]);
        let style = if idx == rt.selected {
            Style::default().bg(Color::Blue).fg(Color::White)
        } else {
            Style::default()
        };
        let row_rect = Rect::new(list_area.x, list_area.y + row_i as u16, list_area.width, 1);
        frame.render_widget(Paragraph::new(line).style(style), row_rect);
    }
}

/// 快捷键提示栏统一背景色（略亮于状态栏的同色系）。
const KEY_BAR_BG: Color = Color::Rgb(30, 30, 38);

/// 绘制底部动态快捷键提示栏：单一 Line / Paragraph 整行绘制、统一背景。
fn draw_key_bar(frame: &mut Frame, app: &App, area: Rect) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let layout = keymap::build_key_bar(app, area.width as usize);
    let mut spans: Vec<Span> = Vec::new();
    let mut used = 0usize;
    for seg in layout.segments {
        let w = UnicodeWidthStr::width(seg.text.as_str());
        used = used.saturating_add(w);
        let fg = if seg.enabled { Color::White } else { Color::DarkGray };
        spans.push(Span::styled(seg.text, Style::default().fg(fg)));
    }
    let width = area.width as usize;
    if used < width {
        spans.push(Span::raw(" ".repeat(width - used)));
    }
    let p = Paragraph::new(Line::from(spans)).style(Style::default().bg(KEY_BAR_BG));
    frame.render_widget(p, area);
}

/// 绘制底部搜索输入栏（R6，占用提示栏所在行）。
fn draw_search_bar(frame: &mut Frame, app: &App, area: Rect) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let prefix = "搜索: ";
    let mut query_rendered = String::new();
    let mut inserted_cursor = false;
    for (i, ch) in app.search.query.chars().enumerate() {
        if i == app.search.cursor && !inserted_cursor {
            query_rendered.push('▏');
            inserted_cursor = true;
        }
        query_rendered.push(ch);
    }
    if !inserted_cursor {
        query_rendered.push('▏');
    }
    let left = format!("{prefix}{query_rendered}");
    let right = if app.search.query.is_empty() {
        "Enter 导航  Esc 退出".to_string()
    } else {
        app.search.match_label()
    };
    let right_style = if !app.search.query.is_empty() && app.search.matches.is_empty() {
        Style::default().fg(Color::Red)
    } else {
        Style::default().fg(Color::Yellow)
    };
    let width = area.width as usize;
    let right_w = UnicodeWidthStr::width(right.as_str());
    let show_right = right_w > 0 && right_w + 1 < width;
    let left_budget = if show_right { width.saturating_sub(right_w + 1) } else { width };
    let left_shown = truncate_to_width(&left, left_budget);
    let left_w = UnicodeWidthStr::width(left_shown.as_str());
    let mut spans: Vec<Span> = vec![Span::styled(left_shown, Style::default().fg(Color::White))];
    let pad = width.saturating_sub(left_w + if show_right { right_w } else { 0 });
    if pad > 0 {
        spans.push(Span::raw(" ".repeat(pad)));
    }
    if show_right {
        spans.push(Span::styled(right, right_style));
    }
    let p = Paragraph::new(Line::from(spans)).style(Style::default().bg(KEY_BAR_BG));
    frame.render_widget(p, area);
}

/// 状态栏统一背景色。
const STATUS_BG: Color = Color::Rgb(24, 24, 24);

/// 绘制状态栏：整条一行、连续背景，固定字段、状态消息与右侧提示合并进同一个 Line。
fn draw_status(frame: &mut Frame, app: &App, area: Rect) {
    if area.width == 0 || area.height == 0 {
        return;
    }

    let host_text = match app.active_session() {
        Some(s) => format!("{} ({})", s.host.name, app.effective_target(&s.host)),
        None => match app.hosts.get(app.selected_host) {
            Some(h) => format!("{} ({})", h.name, app.effective_target(h)),
            None => "未连接".to_string(),
        },
    };
    let conn_text = match app.active_session() {
        Some(s) => match s.state {
            SessionState::Pending => "连接中…".to_string(),
            SessionState::Authenticating => "等待认证…".to_string(),
            SessionState::Connected => "已连接".to_string(),
            SessionState::Reconnecting => "重连中…".to_string(),
            SessionState::Disconnected => {
                let reason =
                    s.last_error.as_ref().map(|e| e.to_string()).unwrap_or_else(|| "用户断开".to_string());
                format!("已断开（{reason}）")
            }
            SessionState::Failed => "连接失败".to_string(),
        },
        None => "离线".to_string(),
    };
    let active_id = app.active_session().map(|s| s.id);
    let cwd = app
        .active_sftp()
        .filter(|rt| active_id.is_none_or(|id| rt.session_id == id) && app.active_sftp_allowed())
        .map(|rt| if rt.cwd.is_empty() { "-".to_string() } else { rt.cwd.clone() })
        .unwrap_or_else(|| "-".to_string());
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
        Span::raw("  "),
        Span::styled("模式 ", Style::default().fg(Color::Black).bg(Color::LightBlue)),
        Span::raw(app.mode.label()),
    ];

    // 固定字段宽度：右侧快捷键提示只为固定字段让路，不会被状态消息挤掉；
    // 状态消息超宽时截断自己。有状态消息且完整提示放不下时先退化为紧凑提示，
    // 既保留右提示又给状态文本留出空间；窄窗口（<=90 列）沿用原逻辑省略右提示。
    let fixed_used: u16 = spans.iter().map(|s| UnicodeWidthStr::width(s.content.as_ref()) as u16).sum();
    let full_hint = " ?=帮助  b=侧栏  s=SFTP  q=退出 ";
    let compact_hint = " ?=帮助 ";
    let full_w = UnicodeWidthStr::width(full_hint) as u16;
    let compact_w = UnicodeWidthStr::width(compact_hint) as u16;
    let full_fits = area.width > 90 && fixed_used + full_w + 2 <= area.width;
    let compact_fits = area.width > 90 && fixed_used + compact_w + 2 <= area.width;
    let hint = match &app.status {
        None => {
            if full_fits {
                Some(full_hint)
            } else if compact_fits {
                Some(compact_hint)
            } else {
                None
            }
        }
        Some(status) => {
            let status_w = UnicodeWidthStr::width(status.text.as_str()) as u16 + 2;
            if full_fits && fixed_used + status_w + full_w < area.width {
                Some(full_hint)
            } else if compact_fits {
                Some(compact_hint)
            } else {
                None
            }
        }
    };
    let hint_w = hint.map(|h| UnicodeWidthStr::width(h) as u16).unwrap_or(0);
    // 右提示与状态内容之间至少保留 1 列填充。
    let hint_reserved = if hint.is_some() { hint_w + 1 } else { 0 };

    if let Some(status) = &app.status {
        let color = match status.kind {
            crate::app::StatusKind::Info => Color::Gray,
            crate::app::StatusKind::Success => Color::Green,
            crate::app::StatusKind::Error => Color::Red,
        };
        // 为状态消息预留 "  " 分隔符，剩余宽度不足时按显示宽度截断并加省略号。
        let max_text =
            area.width.saturating_sub(hint_reserved).saturating_sub(fixed_used).saturating_sub(2) as usize;
        if max_text > 0 {
            let text = truncate_to_width(&status.text, max_text);
            spans.push(Span::raw("  "));
            spans.push(Span::styled(text, Style::default().fg(color)));
        }
    }

    // 用填充空格把右侧提示顶到最右，使整行宽度恰好等于 area.width（同一背景无缺口）。
    let content_used: u16 = spans
        .iter()
        .map(|s| UnicodeWidthStr::width(s.content.as_ref()) as u16)
        .sum::<u16>()
        .saturating_add(hint_w);
    let padding = area.width.saturating_sub(content_used);
    if padding > 0 {
        spans.push(Span::raw(" ".repeat(padding as usize)));
    }
    if let Some(hint) = hint {
        spans.push(Span::styled(hint, Style::default().fg(Color::DarkGray)));
    }

    let line = Line::from(spans);
    let p = Paragraph::new(line).style(Style::default().bg(STATUS_BG));
    frame.render_widget(p, area);
}

/// 按显示宽度截断字符串；被截断时末尾追加 `…`。
fn truncate_to_width(text: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    if UnicodeWidthStr::width(text) <= max_width {
        return text.to_string();
    }
    if max_width == 1 {
        return "…".to_string();
    }
    let budget = max_width - 1; // 给省略号留 1 列
    let mut out = String::new();
    let mut used = 0usize;
    for ch in text.chars() {
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + w > budget {
            break;
        }
        out.push(ch);
        used += w;
    }
    out.push('…');
    out
}

/// 绘制模态框，并返回按钮 / 行等可点击区域的命中矩形。
fn draw_modal(frame: &mut Frame, app: &mut App, modal: &Modal, area: Rect) -> ModalLayout {
    let mut buttons: Vec<(&'static str, ModalButton)> = Vec::new();
    let is_help = matches!(modal, Modal::Help);
    let help_modal_w = 110u16.min(area.width.saturating_sub(4)).max(20);
    let help_pack_w = help_modal_w.saturating_sub(4) as usize;
    let help_all = if is_help { keymap::help_lines(app, help_pack_w) } else { Vec::new() };
    let (mut title, lines) = match modal {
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
        ),
        Modal::Credentials(c) => {
            let mut lines = Vec::new();
            let win = ScrollWindow::new(c.items.len(), MODAL_LIST_CAP, c.selected);
            for i in win.visible_range() {
                let item = &c.items[i];
                let marker = if i == c.selected { "▶ " } else { "  " };
                lines.push(Line::from(format!("{marker}{}", item.label)));
            }
            if c.items.is_empty() {
                lines.push(Line::from("（凭据库为空）"));
            }
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "↑/↓ 选择  Enter 或单击行确认  Esc/取消 取消",
                Style::default().fg(Color::DarkGray),
            )));
            buttons.push(("取消", ModalButton::Cancel));
            (format!(" {} [{}] ", c.title, win.position_label(c.selected)), lines)
        }
        Modal::AuthRecovery(m) => {
            let mut lines = vec![
                Line::from(Span::styled(
                    format!("认证失败：{}", m.slot.host_label),
                    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                )),
                Line::from(format!("被拒类型：{}", m.kind.label())),
                Line::from(""),
            ];
            if !m.kind.can_reenter_secret() {
                lines.push(Line::from(Span::styled(
                    "公钥被拒：不提供纯重输口令项；请检查私钥路径，或通过“更换凭证”换用含密码/口令的配对凭证。",
                    Style::default().fg(Color::Yellow),
                )));
                lines.push(Line::from(""));
            }
            for (i, opt) in m.options().iter().enumerate() {
                let marker = if i == m.selected { "▶ " } else { "  " };
                lines.push(Line::from(format!("{marker}{opt}")));
            }
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "↑/↓ 选择  Enter 确认  Esc/n 取消（不重连）",
                Style::default().fg(Color::DarkGray),
            )));
            buttons.push(("取消", ModalButton::Cancel));
            (" 认证失败恢复 ".to_string(), lines)
        }
        Modal::LoginCredentialChooser(c) => {
            let mut lines = Vec::new();
            let win = ScrollWindow::new(c.items.len(), MODAL_LIST_CAP, c.selected);
            for i in win.visible_range() {
                let item = &c.items[i];
                let marker = if i == c.selected { "▶ " } else { "  " };
                let mut marks = String::new();
                if item.has_password {
                    marks.push_str(" [密码]");
                }
                if item.has_key_passphrase {
                    marks.push_str(" [口令]");
                }
                if item.current {
                    marks.push_str(" [当前]");
                }
                lines.push(Line::from(format!("{marker}{}{marks}", item.label)));
            }
            if c.items.is_empty() {
                lines.push(Line::from("（没有可用凭证）"));
            }
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "↑/↓ 选择  Enter 或单击行确认  Esc 取消（不会创建空会话）",
                Style::default().fg(Color::DarkGray),
            )));
            buttons.push(("取消", ModalButton::Cancel));
            (format!(" {} [{}] ", c.title, win.position_label(c.selected)), lines)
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
            if let Some(err) = &h.error {
                lines.push(Line::from(Span::styled(
                    format!("错误：{err}"),
                    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                )));
            }
            let hint = if h.editing {
                "编辑中：Enter/Esc 结束编辑（保留输入）  Ctrl+S 保存"
            } else {
                "↑/↓ 选字段  Enter 编辑  Ctrl+S 保存  Esc 取消（可点击字段/按钮）"
            };
            lines.push(Line::from(Span::styled(hint, Style::default().fg(Color::DarkGray))));
            buttons.push(("保存", ModalButton::Confirm));
            buttons.push(("取消", ModalButton::Cancel));
            let title = if h.is_new { " 新建主机 ".to_string() } else { " 编辑主机 ".to_string() };
            (title, lines)
        }
        Modal::CredentialManager(m) => {
            let mut lines = Vec::new();
            let win = ScrollWindow::new(m.entries.len(), MODAL_LIST_CAP, m.selected);
            for i in win.visible_range() {
                let row = &m.entries[i];
                let marker = if i == m.selected { "▶ " } else { "  " };
                let username =
                    if row.username.trim().is_empty() { "未设用户名" } else { row.username.as_str() };
                let reveal = i == m.selected && m.plaintext_verified && m.plaintext_shown;
                let cred = if reveal { app.vault.as_ref().and_then(|v| v.get(&row.id)) } else { None };
                let pwd = if let Some(p) = cred.and_then(|c| c.password.as_deref()) {
                    format!("明文:{p}")
                } else if row.has_password {
                    "已存***".to_string()
                } else {
                    "未存".to_string()
                };
                let kp = if let Some(k) = cred.and_then(|c| c.key_passphrase.as_deref()) {
                    format!(" 口令明文:{k}")
                } else if row.has_key_passphrase {
                    " 口令:已存***".to_string()
                } else {
                    String::new()
                };
                let style = if i == m.selected {
                    Style::default().fg(Color::Cyan)
                } else {
                    Style::default().fg(Color::White)
                };
                lines.push(Line::from(Span::styled(
                    format!("{marker}{}  用户:{username}  密码:{pwd}{kp}  引用:{}", row.name, row.ref_count),
                    style,
                )));
            }
            if m.entries.is_empty() {
                lines.push(Line::from("（暂无凭证，按 n 新建）"));
            }
            lines.push(Line::from(""));
            if let Some(err) = &m.error {
                lines.push(Line::from(Span::styled(
                    format!("错误：{err}"),
                    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                )));
            }
            if let Some(target_id) = &m.delete_target {
                let name = m
                    .entries
                    .iter()
                    .find(|r| &r.id == target_id)
                    .map(|r| r.name.clone())
                    .unwrap_or_else(|| target_id.clone());
                lines.push(Line::from(Span::styled(
                    format!("确定要删除凭证 “{name}” 吗？"),
                    Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD),
                )));
                lines.push(Line::from("Enter/y 确认   Esc/n 取消"));
                buttons.push(("删除", ModalButton::Confirm));
                buttons.push(("取消", ModalButton::Cancel));
            } else {
                let plaintext_hint = if m.plaintext_verified && m.plaintext_shown {
                    "p 隐藏密码明文"
                } else {
                    "p 验证主密码并查看明文"
                };
                lines.push(Line::from(Span::styled(
                    format!("↑/↓ 选择  Enter/e 编辑  n 新建  d 删除  {plaintext_hint}  Esc 关闭（可点击行/按钮）"),
                    Style::default().fg(Color::DarkGray),
                )));
                buttons.push(("新建", ModalButton::New));
                buttons.push((
                    if m.plaintext_verified && m.plaintext_shown { "隐藏密码" } else { "显示密码" },
                    ModalButton::Toggle,
                ));
                buttons.push(("编辑", ModalButton::Edit));
                buttons.push(("删除", ModalButton::Delete));
                buttons.push(("关闭", ModalButton::Close));
            }
            (format!(" 凭证管理 [{}] ", win.position_label(m.selected)), lines)
        }
        Modal::PlaintextVerify(v) => {
            let mut lines = vec![
                Line::from("输入数据主密码以查看密码明文（即使已解锁也需重新验证）"),
                Line::from(""),
            ];
            if v.verifying {
                lines.push(Line::from(Span::styled(
                    "验证中…",
                    Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD),
                )));
            } else {
                let masked = if v.input.is_empty() {
                    "（空）".to_string()
                } else {
                    "*".repeat(v.input.chars().count())
                };
                lines.push(Line::from(vec![
                    Span::raw("主密码："),
                    Span::styled(masked, Style::default().fg(Color::Cyan)),
                ]));
            }
            lines.push(Line::from(""));
            if let Some(err) = &v.error {
                lines.push(Line::from(Span::styled(
                    format!("错误：{err}"),
                    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                )));
            }
            lines.push(Line::from(Span::styled(
                if v.verifying { "正在后台校验 Argon2id，请稍候…" } else { "Enter 验证  Esc 取消（输入以 * 掩码显示）" },
                Style::default().fg(Color::DarkGray),
            )));
            buttons.push(("验证", ModalButton::Confirm));
            buttons.push(("取消", ModalButton::Cancel));
            (" 验证主密码 ".to_string(), lines)
        }
        Modal::CredentialEditChooser(c) => {
            let mut lines = Vec::new();
            let win = ScrollWindow::new(c.items.len(), MODAL_LIST_CAP, c.selected);
            for i in win.visible_range() {
                let item = &c.items[i];
                let marker = if i == c.selected { "▶ " } else { "  " };
                lines.push(Line::from(format!("{marker}{}", item.label)));
            }
            if c.items.is_empty() {
                lines.push(Line::from("（该主机没有有效配对凭证）"));
            }
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "↑/↓ 选择要编辑的配对凭证  Enter 确认  Esc 取消",
                Style::default().fg(Color::DarkGray),
            )));
            buttons.push(("取消", ModalButton::Cancel));
            (format!(" 选择要编辑的凭证（{}）[{}] ", c.host_label, win.position_label(c.selected)), lines)
        }
        Modal::CredentialEditor(e) => {
            let mut lines = Vec::new();
            let names = e.field_names();
            for (i, name) in names.iter().enumerate() {
                let mut value = if i == e.field { e.field_value() } else { e.field_value_at(i) };
                if e.id.is_some() && e.password.is_empty() && i == 2 {
                    value = "（留空保持原密码）".to_string();
                } else if e.id.is_some() && e.key_passphrase.is_empty() && i == 3 {
                    value = "（留空保持原口令）".to_string();
                }
                let marker = if i == e.field { "▶ " } else { "  " };
                let style = if i == e.field {
                    Style::default().fg(Color::Cyan)
                } else {
                    Style::default().fg(Color::White)
                };
                lines.push(Line::from(vec![
                    Span::raw(marker),
                    Span::styled(format!("{name:<12}"), Style::default().fg(Color::DarkGray)),
                    Span::styled(value, style),
                ]));
            }
            lines.push(Line::from(""));
            if let Some(err) = &e.error {
                lines.push(Line::from(Span::styled(
                    format!("错误：{err}"),
                    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                )));
            }
            let hint = if e.editing {
                "编辑中：Enter/Esc 结束编辑  Ctrl+S 保存（密码/口令以 * 掩码显示）"
            } else {
                "↑/↓ 选字段  Enter 编辑/切换  Ctrl+S 保存  Esc 返回（可点击字段/按钮）"
            };
            lines.push(Line::from(Span::styled(hint, Style::default().fg(Color::DarkGray))));
            buttons.push(("保存", ModalButton::Confirm));
            buttons.push(("取消", ModalButton::Cancel));
            let title = if e.id.is_some() { " 编辑凭证 " } else { " 新建凭证 " };
            (title.to_string(), lines)
        }
        Modal::CredentialPair(p) => {
            let mut lines = Vec::new();
            let win = ScrollWindow::new(p.items.len(), MODAL_LIST_CAP, p.selected);
            for i in win.visible_range() {
                let item = &p.items[i];
                let marker = if i == p.selected { "▶ " } else { "  " };
                let check = if item.checked { "[x]" } else { "[ ]" };
                let mut marks = String::new();
                if item.has_password {
                    marks.push_str(" 密");
                }
                if item.has_key_passphrase {
                    marks.push_str(" 令");
                }
                if !item.valid {
                    marks.push_str(" 已失效");
                }
                lines.push(Line::from(format!("{marker}{check} {}{marks}", item.label)));
            }
            if p.items.is_empty() {
                lines.push(Line::from("（凭据库为空，按 n 新建凭证）"));
            }
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                format!("已选 {} 个凭证；Space/Enter 切换勾选  n 新建  c 清空  Ctrl+S 确定  Esc 取消", p.checked_ids().len()),
                Style::default().fg(Color::DarkGray),
            )));
            if let Some(err) = &p.error {
                lines.push(Line::from(Span::styled(
                    format!("错误：{err}"),
                    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                )));
            }
            buttons.push(("新建凭证", ModalButton::New));
            buttons.push(("清空配对", ModalButton::Clear));
            buttons.push(("确定", ModalButton::Confirm));
            buttons.push(("取消", ModalButton::Cancel));
            (format!(" 登录凭证配对 [{}] ", win.position_label(p.selected)), lines)
        }
        Modal::CredentialChooser(c) => {
            let mut lines = Vec::new();
            let win = ScrollWindow::new(c.items.len(), MODAL_LIST_CAP, c.selected);
            for i in win.visible_range() {
                let item = &c.items[i];
                let marker = if i == c.selected { "▶ " } else { "  " };
                lines.push(Line::from(format!("{marker}{}", item.label)));
            }
            if c.items.is_empty() {
                lines.push(Line::from("（暂无凭证）"));
            }
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "↑/↓ 选择  Enter 或单击行确认  Esc/取消 返回主机编辑",
                Style::default().fg(Color::DarkGray),
            )));
            buttons.push(("取消", ModalButton::Cancel));
            (format!(" 选择凭证 [{}] ", win.position_label(c.selected)), lines)
        }
        Modal::JumpChooser(c) => {
            let mut lines = Vec::new();
            let win = ScrollWindow::new(c.items.len(), MODAL_LIST_CAP, c.selected);
            for i in win.visible_range() {
                let item = &c.items[i];
                let marker = if i == c.selected { "▶ " } else { "  " };
                lines.push(Line::from(format!("{marker}{}", item.label)));
            }
            if c.items.is_empty() {
                lines.push(Line::from("（无主机可选）"));
            }
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "↑/↓ 选择  Enter 或单击行确认  Esc/取消 返回主机编辑",
                Style::default().fg(Color::DarkGray),
            )));
            buttons.push(("取消", ModalButton::Cancel));
            (format!(" 选择跳板机 [{}] ", win.position_label(c.selected)), lines)
        }
        Modal::ProxyAuth(p) => {
            let mut lines = vec![
                Line::from(Span::styled(p.request.host_label.clone(), Style::default().fg(Color::Cyan))),
                Line::from(""),
            ];
            for (i, (label, value)) in [
                ("用户名", p.username.clone()),
                (
                    "密码",
                    if p.password.is_empty() {
                        "（空）".to_string()
                    } else {
                        "*".repeat(p.password.chars().count())
                    },
                ),
            ]
            .iter()
            .enumerate()
            {
                let marker = if i == p.field { "▶ " } else { "  " };
                let style = if i == p.field {
                    Style::default().fg(Color::Cyan)
                } else {
                    Style::default().fg(Color::White)
                };
                lines.push(Line::from(vec![
                    Span::raw(marker),
                    Span::styled(format!("{label:<8}"), Style::default().fg(Color::DarkGray)),
                    Span::styled(value.clone(), style),
                ]));
            }
            lines.push(Line::from(""));
            if let Some(err) = &p.error {
                lines.push(Line::from(Span::styled(
                    format!("错误：{err}"),
                    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                )));
            }
            lines.push(Line::from(Span::styled(
                "Tab/↑/↓ 切换字段  Enter 提交  Esc 取消（仅本次会话使用，不保存）",
                Style::default().fg(Color::DarkGray),
            )));
            buttons.push(("确定", ModalButton::Confirm));
            buttons.push(("取消", ModalButton::Cancel));
            (" 代理认证 ".to_string(), lines)
        }
        Modal::PortForward(m) => {
            let mut lines = Vec::new();
            let win = ScrollWindow::new(app.forwards.rules.len(), MODAL_LIST_CAP, m.selected);
            for i in win.visible_range() {
                let rule = &app.forwards.rules[i];
                let marker = if i == m.selected { "▶ " } else { "  " };
                let style = if i == m.selected {
                    Style::default().fg(Color::Cyan)
                } else {
                    Style::default().fg(Color::White)
                };
                let host = app.host_label_by_id(&rule.host_id);
                let status = app.forward_status_text(&rule.id);
                let status_style = match app.forward_runtime_status(&rule.id) {
                    crate::app::ForwardStatus::Running => Style::default().fg(Color::Green),
                    crate::app::ForwardStatus::Starting => Style::default().fg(Color::Yellow),
                    crate::app::ForwardStatus::Error(_) => Style::default().fg(Color::Red),
                    crate::app::ForwardStatus::Stopped => Style::default().fg(Color::DarkGray),
                };
                lines.push(Line::from(vec![
                    Span::styled(marker.to_string(), style),
                    Span::styled(format!("{} ", rule.display_name()), style),
                    Span::styled(format!("[{}] ", rule.kind.label()), Style::default().fg(Color::Magenta)),
                    Span::styled(
                        format!("{}→{} ", rule.bind_display(), rule.target_display()),
                        Style::default().fg(Color::LightBlue),
                    ),
                    Span::styled(format!("@{} ", host), Style::default().fg(Color::DarkGray)),
                    Span::styled(status, status_style),
                ]));
            }
            if app.forwards.rules.is_empty() {
                lines.push(Line::from("（暂无转发规则，按 a 新建）"));
            }
            lines.push(Line::from(""));
            if let Some(err) = &m.error {
                lines.push(Line::from(Span::styled(
                    format!("错误：{err}"),
                    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                )));
            }
            lines.push(Line::from(Span::styled(
                "a 新建  e 编辑  d 删除  Enter/Space 启停  Esc/q 关闭（可点击行/按钮）",
                Style::default().fg(Color::DarkGray),
            )));
            buttons.push(("新建", ModalButton::New));
            buttons.push(("编辑", ModalButton::Edit));
            buttons.push(("删除", ModalButton::Delete));
            buttons.push(("启停", ModalButton::Toggle));
            buttons.push(("关闭", ModalButton::Close));
            (format!(" 端口转发管理 [{}] ", win.position_label(m.selected)), lines)
        }
        Modal::PortForwardEditor(e) => {
            let mut lines = Vec::new();
            for (i, name) in crate::app::FORWARD_FIELDS.iter().enumerate() {
                let value = e.field_value_at(i, &app.hosts);
                let marker = if i == e.field { "▶ " } else { "  " };
                let style = if i == e.field {
                    Style::default().fg(Color::Cyan)
                } else {
                    Style::default().fg(Color::White)
                };
                let disabled_hint =
                    if e.draft.kind == crate::forward::ForwardKind::Dynamic && matches!(i, 5 | 6) {
                        Style::default().fg(Color::DarkGray)
                    } else {
                        style
                    };
                lines.push(Line::from(vec![
                    Span::raw(marker),
                    Span::styled(format!("{name:<10}"), Style::default().fg(Color::DarkGray)),
                    Span::styled(value, disabled_hint),
                ]));
            }
            if e.draft.kind == crate::forward::ForwardKind::Dynamic {
                lines.push(Line::from(Span::styled(
                    "动态 SOCKS5 仅支持无认证，不需要目标地址/端口",
                    Style::default().fg(Color::DarkGray),
                )));
            }
            lines.push(Line::from(""));
            if let Some(err) = &e.error {
                lines.push(Line::from(Span::styled(
                    format!("错误：{err}"),
                    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                )));
            }
            let hint = if e.editing {
                "编辑中：Enter/Esc 结束编辑（保留输入）  Ctrl+S 保存"
            } else {
                "↑/↓ 选字段  Enter 编辑/选择/切换  Ctrl+S 保存  Esc 返回（可点击字段/按钮）"
            };
            lines.push(Line::from(Span::styled(hint, Style::default().fg(Color::DarkGray))));
            buttons.push(("保存", ModalButton::Confirm));
            buttons.push(("取消", ModalButton::Cancel));
            let title = if e.is_new { " 新建转发规则 " } else { " 编辑转发规则 " };
            (title.to_string(), lines)
        }
        Modal::ForwardHostChooser(c) => {
            let mut lines = Vec::new();
            let win = ScrollWindow::new(app.hosts.len(), MODAL_LIST_CAP, c.selected);
            for i in win.visible_range() {
                let host = &app.hosts[i];
                let marker = if i == c.selected { "▶ " } else { "  " };
                let style = if i == c.selected {
                    Style::default().fg(Color::Cyan)
                } else {
                    Style::default().fg(Color::White)
                };
                lines.push(Line::from(Span::styled(format!("{marker}{}", host.display_name()), style)));
            }
            if app.hosts.is_empty() {
                lines.push(Line::from("（暂无主机，请先创建主机）"));
            }
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "↑/↓ 选择  Enter 或单击行确认  Esc/取消 返回编辑",
                Style::default().fg(Color::DarkGray),
            )));
            buttons.push(("取消", ModalButton::Cancel));
            (format!(" 选择主机 [{}] ", win.position_label(c.selected)), lines)
        }
        Modal::OverwriteConfirm(m) => {
            let mut lines = Vec::new();
            lines.push(Line::from(Span::styled(
                m.message.clone(),
                Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD),
            )));
            let max_files = MODAL_LIST_CAP;
            for (i, name) in m.files.iter().take(max_files).enumerate() {
                lines.push(Line::from(format!("  {}. {}", i + 1, name)));
            }
            if m.files.len() > max_files {
                lines.push(Line::from(Span::styled(
                    format!("  … 另有 {} 个文件", m.files.len() - max_files),
                    Style::default().fg(Color::DarkGray),
                )));
            }
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "Enter/y 覆盖当前  a 全部覆盖  p 跳过当前  s 全部跳过  Esc/n 取消",
                Style::default().fg(Color::DarkGray),
            )));
            buttons.push(("覆盖", ModalButton::Confirm));
            buttons.push(("全部覆盖", ModalButton::OverwriteAll));
            buttons.push(("跳过", ModalButton::Skip));
            buttons.push(("全部跳过", ModalButton::SkipAll));
            buttons.push(("取消", ModalButton::Cancel));
            (" 覆盖确认 ".to_string(), lines)
        }
        Modal::LocalBrowser(lb) => {
            let mut lines = Vec::new();
            let visible = lb.filtered_indices();
            let selected_pos = visible.iter().position(|&i| i == lb.selected).unwrap_or(0);
            let win = ScrollWindow::new(visible.len(), MODAL_LIST_CAP, selected_pos);
            // 第 0 行：路径栏（可点击进入路径编辑，布局映射为 usize::MAX）。
            let path_line = if lb.path_editing {
                format!("路径: {}█", lb.path_input)
            } else {
                format!("路径: {}（p 或点击可编辑）", lb.cwd.display())
            };
            lines.push(Line::from(Span::styled(path_line, Style::default().fg(Color::Yellow))));
            // 第 1 行：过滤 / 隐藏文件状态。
            let filter_text = if lb.filter.active || !lb.filter.query.is_empty() {
                let q = if lb.filter.query.is_empty() { "_" } else { lb.filter.query.as_str() };
                format!("过滤: {q} ({}/{})", visible.len(), lb.entries.len())
            } else {
                format!(
                    "隐藏文件: {}  条目: {}",
                    if lb.show_hidden { "显示" } else { "隐藏" },
                    lb.entries.len()
                )
            };
            lines.push(Line::from(Span::styled(filter_text, Style::default().fg(Color::DarkGray))));
            // 第 2 行：空行；从第 3 行开始为可见条目行。
            lines.push(Line::from(""));
            for (row_i, pos) in win.visible_range().enumerate() {
                let idx = visible[pos];
                let e = &lb.entries[idx];
                let marker = if idx == lb.selected { "▶ " } else { "  " };
                let style = if idx == lb.selected {
                    Style::default().fg(Color::Cyan)
                } else {
                    Style::default().fg(Color::White)
                };
                let kind = if e.is_symlink {
                    "链接"
                } else if e.is_dir {
                    "目录"
                } else {
                    ""
                };
                let size = if e.is_dir { String::new() } else { format!("  {}B", e.size) };
                let kind_suffix = if kind.is_empty() { String::new() } else { format!("  [{kind}]") };
                lines.push(Line::from(Span::styled(format!("{marker}{}{kind_suffix}{size}", e.name), style)));
                let _ = row_i;
            }
            if visible.is_empty() {
                lines.push(Line::from("（无匹配条目）"));
            }
            lines.push(Line::from(""));
            if let Some(err) = &lb.error {
                lines.push(Line::from(Span::styled(
                    format!("错误：{err}"),
                    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                )));
            }
            if let Some(notice) = &lb.notice {
                lines.push(Line::from(Span::styled(
                    format!("提示：{notice}"),
                    Style::default().fg(Color::Yellow),
                )));
            }
            let hint = if lb.path_editing {
                "路径编辑中：Enter 确认  Esc 取消输入"
            } else if lb.filter.active {
                "过滤中：输入过滤词  Enter 确认  Esc 清除过滤"
            } else {
                "j/k 选择  Enter 进入目录/上传文件  Space 上传选中  Bksp/. 上级  h 隐藏  / 过滤  p 路径  Esc 关闭"
            };
            lines.push(Line::from(Span::styled(hint, Style::default().fg(Color::DarkGray))));
            buttons.push((if lb.path_editing { "确定" } else { "上传" }, ModalButton::Confirm));
            buttons.push((if lb.path_editing { "取消编辑" } else { "上级" }, ModalButton::Parent));
            buttons.push(("隐藏文件", ModalButton::ToggleHidden));
            buttons.push(("关闭", ModalButton::Cancel));
            (format!(" 选择本地文件 [{}] → {} ", win.position_label(selected_pos), lb.remote_dir), lines)
        }
        Modal::UrlChooser(c) => {
            let mut lines = Vec::new();
            let win = ScrollWindow::new(c.urls.len(), MODAL_LIST_CAP, c.selected);
            for i in win.visible_range() {
                let url = &c.urls[i];
                let marker = if i == c.selected { "▶ " } else { "  " };
                let style = if i == c.selected {
                    Style::default().fg(Color::Cyan)
                } else {
                    Style::default().fg(Color::White)
                };
                lines.push(Line::from(Span::styled(format!("{marker}{url}"), style)));
            }
            if c.urls.is_empty() {
                lines.push(Line::from("（没有 URL）"));
            }
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "↑/↓ 选择  Enter 或单击行打开  Esc/取消 取消",
                Style::default().fg(Color::DarkGray),
            )));
            buttons.push(("取消", ModalButton::Cancel));
            (format!(" 选择 URL [{}] ", win.position_label(c.selected)), lines)
        }
        Modal::ExportConfig(m) => {
            let mut lines = Vec::new();
            for (i, label) in ["路径", "导出密码", "确认密码"].iter().enumerate() {
                let marker = if i == m.field { "▶ " } else { "  " };
                let style = if i == m.field {
                    Style::default().fg(Color::Cyan)
                } else {
                    Style::default().fg(Color::White)
                };
                lines.push(Line::from(vec![
                    Span::raw(marker),
                    Span::styled(format!("{label:<10}"), Style::default().fg(Color::DarkGray)),
                    Span::styled(m.field_value_at(i), style),
                ]));
            }
            if let Some(notice) = &m.notice {
                lines.push(Line::from(Span::styled(
                    format!("提示：{notice}"),
                    Style::default().fg(Color::Yellow),
                )));
            }
            lines.push(Line::from(""));
            if let Some(err) = &m.error {
                lines.push(Line::from(Span::styled(
                    format!("错误：{err}"),
                    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                )));
            }
            lines.push(Line::from(Span::styled(
                "Tab/↑/↓ 切换字段  Enter 下一项/导出  Esc 取消（密码以 * 掩码显示）",
                Style::default().fg(Color::DarkGray),
            )));
            buttons.push(("导出", ModalButton::Confirm));
            buttons.push(("取消", ModalButton::Cancel));
            (" 导出配置 ".to_string(), lines)
        }
        Modal::ImportConfig(m) => {
            let mut lines = Vec::new();
            for (i, label) in ["路径", "导入密码"].iter().enumerate() {
                let marker = if i == m.field { "▶ " } else { "  " };
                let style = if i == m.field {
                    Style::default().fg(Color::Cyan)
                } else {
                    Style::default().fg(Color::White)
                };
                lines.push(Line::from(vec![
                    Span::raw(marker),
                    Span::styled(format!("{label:<10}"), Style::default().fg(Color::DarkGray)),
                    Span::styled(m.field_value_at(i), style),
                ]));
            }
            lines.push(Line::from(""));
            if let Some(err) = &m.error {
                lines.push(Line::from(Span::styled(
                    format!("错误：{err}"),
                    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                )));
            }
            lines.push(Line::from(Span::styled(
                "Tab/↑/↓ 切换字段  Enter 下一项/导入  Esc 取消（密码以 * 掩码显示）",
                Style::default().fg(Color::DarkGray),
            )));
            buttons.push(("导入", ModalButton::Confirm));
            buttons.push(("取消", ModalButton::Cancel));
            (" 导入配置 ".to_string(), lines)
        }
        Modal::Locked(m) => {
            let mut lines = vec![
                Line::from(Span::styled(
                    "凭据库已自动锁定（内存中的凭据与临时秘密已清除）。",
                    Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD),
                )),
                Line::from("已建立的 SSH 会话保持连接；重连时需要重新选择凭据。"),
                Line::from(""),
                Line::from(vec![
                    Span::raw("主密码："),
                    Span::styled(
                        if m.input.is_empty() {
                            "（空）".to_string()
                        } else {
                            "*".repeat(m.input.chars().count())
                        },
                        Style::default().fg(Color::Cyan),
                    ),
                ]),
                Line::from(""),
            ];
            if let Some(err) = &m.error {
                lines.push(Line::from(Span::styled(
                    format!("错误：{err}"),
                    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                )));
            }
            lines.push(Line::from(Span::styled(
                "输入主密码后按 Enter 解锁（密码以 * 掩码显示）",
                Style::default().fg(Color::DarkGray),
            )));
            buttons.push(("解锁", ModalButton::Confirm));
            (" 凭据库已锁定 ".to_string(), lines)
        }
        Modal::ChangeMasterPassword(m) => {
            let mut lines = Vec::new();
            for (i, label) in ["旧主密码", "新主密码", "确认新密码"].iter().enumerate() {
                let marker = if i == m.field { "▶ " } else { "  " };
                let style = if i == m.field {
                    Style::default().fg(Color::Cyan)
                } else {
                    Style::default().fg(Color::White)
                };
                lines.push(Line::from(vec![
                    Span::raw(marker),
                    Span::styled(format!("{label:<10}"), Style::default().fg(Color::DarkGray)),
                    Span::styled(m.field_value_at(i), style),
                ]));
            }
            lines.push(Line::from(""));
            if let Some(err) = &m.error {
                lines.push(Line::from(Span::styled(
                    format!("错误：{err}"),
                    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                )));
            }
            lines.push(Line::from(Span::styled(
                "Tab/↑/↓ 切换字段  Enter 下一项/提交  Esc 取消（密码以 * 掩码显示）",
                Style::default().fg(Color::DarkGray),
            )));
            buttons.push(("确定", ModalButton::Confirm));
            buttons.push(("取消", ModalButton::Cancel));
            (" 修改主密码 ".to_string(), lines)
        }
        Modal::HostKeyConfirm(m) => {
            let mut lines = Vec::new();
            lines.push(Line::from(Span::styled(
                format!("{} {}", m.role, m.label),
                Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD),
            )));
            lines.push(Line::from(format!("地址：{}:{}", m.host, m.port)));
            lines.push(Line::from(""));
            lines.push(Line::from(vec![
                Span::styled("旧指纹：", Style::default().fg(Color::DarkGray)),
                Span::styled(m.expected.clone(), Style::default().fg(Color::White)),
            ]));
            lines.push(Line::from(vec![
                Span::styled("新指纹：", Style::default().fg(Color::DarkGray)),
                Span::styled(m.actual.clone(), Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)),
            ]));
            lines.push(Line::from(""));
            lines
                .push(Line::from("主机密钥与已记录的不一致，可能遭到中间人攻击。仅在确认新指纹可信时继续："));
            if m.role == Role::Jump {
                lines.push(Line::from("信任后将重建整条跳板链路并自动重连一次。"));
            } else {
                lines.push(Line::from("信任后将更新 known_hosts 并自动重连一次。"));
            }
            if let Some(err) = &m.error {
                lines.push(Line::from(Span::styled(
                    format!("错误：{err}"),
                    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                )));
            }
            lines.push(Line::from(""));
            lines.push(Line::from("Enter/y 信任并重连一次   Esc/n 取消（可点击按钮）"));
            buttons.push(("信任", ModalButton::Confirm));
            buttons.push(("取消", ModalButton::Cancel));
            (" 主机密钥变更确认 ".to_string(), lines)
        }
        Modal::Snippets(m) => {
            let mut lines = Vec::new();
            let win = ScrollWindow::new(app.config.snippets.len(), MODAL_LIST_CAP, m.selected);
            for i in win.visible_range() {
                let snippet = &app.config.snippets[i];
                let marker = if i == m.selected { "▶ " } else { "  " };
                let style = if i == m.selected {
                    Style::default().fg(Color::Cyan)
                } else {
                    Style::default().fg(Color::White)
                };
                let newline = if snippet.send_newline { "回车" } else { "不回车" };
                lines.push(Line::from(Span::styled(
                    format!("{marker}{}  [{}]  {}", snippet.display_name(), newline, snippet.preview(32)),
                    style,
                )));
            }
            if app.config.snippets.is_empty() {
                lines.push(Line::from("（暂无快捷片段，按 a 新建）"));
            }
            lines.push(Line::from(""));
            if let Some(err) = &m.error {
                lines.push(Line::from(Span::styled(
                    format!("错误：{err}"),
                    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                )));
            }
            lines.push(Line::from(Span::styled(
                "↑/↓ 选择  Enter 发送  a 新建  e 编辑  d 删除  Esc 关闭（可点击行/按钮）",
                Style::default().fg(Color::DarkGray),
            )));
            buttons.push(("发送", ModalButton::Confirm));
            buttons.push(("新建", ModalButton::New));
            buttons.push(("编辑", ModalButton::Edit));
            buttons.push(("删除", ModalButton::Delete));
            buttons.push(("关闭", ModalButton::Close));
            (format!(" 快捷命令片段 [{}] ", win.position_label(m.selected)), lines)
        }
        Modal::SnippetEditor(e) => {
            let mut lines = Vec::new();
            for (i, name) in crate::app::SNIPPET_FIELDS.iter().enumerate() {
                let value = e.field_value_at(i);
                let marker = if i == e.field { "▶ " } else { "  " };
                let style = if i == e.field {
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
            if let Some(err) = &e.error {
                lines.push(Line::from(Span::styled(
                    format!("错误：{err}"),
                    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                )));
            }
            let hint = if e.editing {
                "编辑中：Enter/Esc 结束编辑（保留输入）  Ctrl+S 保存"
            } else {
                "↑/↓ 选字段  Enter 编辑/切换  Ctrl+S 保存  Esc 返回（可点击字段/按钮）"
            };
            lines.push(Line::from(Span::styled(hint, Style::default().fg(Color::DarkGray))));
            buttons.push(("保存", ModalButton::Confirm));
            buttons.push(("取消", ModalButton::Cancel));
            let title = if e.index.is_some() { " 编辑快捷片段 " } else { " 新建快捷片段 " };
            (title.to_string(), lines)
        }
        Modal::Confirm(c) => {
            buttons.push(("确定", ModalButton::Confirm));
            buttons.push(("取消", ModalButton::Cancel));
            let hint = if matches!(c.action, crate::app::ConfirmAction::UpdateVaultPassword { .. }) {
                "y 更新凭据库并重连   n/Esc/Enter 不更新（默认 N）并重连"
            } else {
                "Enter/y 确认   Esc/n 取消"
            };
            (" 确认 ".to_string(), vec![Line::from(c.message.clone()), Line::from(""), Line::from(hint)])
        }
        Modal::TextInput(t) => {
            buttons.push(("确定", ModalButton::Confirm));
            buttons.push(("取消", ModalButton::Cancel));
            let secret = matches!(
                t.target,
                crate::app::TextTarget::ManualPassword { .. }
                    | crate::app::TextTarget::PreConnectSecret { .. }
                    | crate::app::TextTarget::AuthFailureSecret { .. }
                    | crate::app::TextTarget::SetHostKeyPassphrase { .. }
            );
            let shown = if t.input.is_empty() {
                "（空）".to_string()
            } else if secret {
                "*".repeat(t.input.chars().count())
            } else {
                t.input.clone()
            };
            let mut lines = vec![
                Line::from(t.hint.clone()),
                Line::from(""),
                Line::from(Span::styled(shown, Style::default().fg(Color::Yellow))),
            ];
            if let Some(err) = &t.error {
                lines.push(Line::from(Span::styled(
                    format!("错误：{err}"),
                    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                )));
            }
            (format!(" {} ", t.title), lines)
        }
        Modal::Help => {
            buttons.push(("关闭", ModalButton::Close));
            (" 帮助 ".to_string(), Vec::new())
        }
        Modal::Message { title, body } => {
            buttons.push(("关闭", ModalButton::Close));
            (format!(" {title} "), vec![Line::from(body.clone())])
        }
    };

    let width = if is_help { help_modal_w } else { 76.min(area.width.saturating_sub(4)).max(20) };
    let reserve_buttons: u16 = if buttons.is_empty() { 0 } else { 2 };
    let desired_height = if is_help {
        help_all.len() as u16 + reserve_buttons + 2
    } else {
        lines.len() as u16 + reserve_buttons + 2
    };
    let height = desired_height.min(area.height.saturating_sub(2)).max(3);
    let rect = Rect {
        x: area.x + (area.width.saturating_sub(width)) / 2,
        y: area.y + (area.height.saturating_sub(height)) / 2,
        width,
        height,
    };

    // 先按边框内尺寸计算内容高度，供帮助滚动切片使用。
    let inner_height = rect.height.saturating_sub(2);
    let reserve_for_content = reserve_buttons.min(inner_height);
    let content_height = inner_height.saturating_sub(reserve_for_content);
    let content_lines: Vec<Line> = if is_help {
        let total = help_all.len();
        let max_scroll = total.saturating_sub(content_height as usize);
        app.help_scroll = app.help_scroll.min(max_scroll);
        app.help_max_scroll = max_scroll;
        let start = app.help_scroll.min(total);
        let end = (start + content_height as usize).min(total);
        let top = if total == 0 { 0 } else { start + 1 };
        let bottom = if total == 0 { 0 } else { end };
        title = format!(" 帮助 [{top}-{bottom}/{total}] ");
        help_all[start..end]
            .iter()
            .map(|hl| {
                let style = match hl.style {
                    HelpStyle::Header => Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
                    HelpStyle::Normal => Style::default().fg(Color::White),
                    HelpStyle::Dim => Style::default().fg(Color::DarkGray),
                };
                Line::from(Span::styled(hl.text.clone(), style))
            })
            .collect()
    } else {
        lines
    };

    frame.render_widget(Clear, rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan))
        .title(Span::styled(title, Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);

    let mut rows = Vec::new();
    if content_height > 0 {
        let content_area = Rect::new(inner.x, inner.y, inner.width, content_height);
        if is_help {
            frame.render_widget(Paragraph::new(content_lines), content_area);
        } else {
            frame.render_widget(Paragraph::new(content_lines).wrap(Wrap { trim: false }), content_area);
        }
        match modal {
            Modal::AuthRecovery(m) => {
                // 选项位于标题/失败信息/空行（公钥被拒时另有提示两行）之后。
                let start = if m.kind.can_reenter_secret() { 3 } else { 5 };
                for i in 0..m.options().len() {
                    let y = inner.y + start as u16 + i as u16;
                    if y < inner.y + content_height {
                        rows.push((Rect::new(inner.x, y, inner.width, 1), i));
                    }
                }
            }
            Modal::LoginCredentialChooser(c) => {
                let win = ScrollWindow::new(c.items.len(), MODAL_LIST_CAP, c.selected);
                for (row_i, i) in win.visible_range().enumerate() {
                    if row_i as u16 >= content_height {
                        break;
                    }
                    rows.push((Rect::new(inner.x, inner.y + row_i as u16, inner.width, 1), i));
                }
            }
            Modal::Credentials(c) => {
                let win = ScrollWindow::new(c.items.len(), MODAL_LIST_CAP, c.selected);
                for (row_i, i) in win.visible_range().enumerate() {
                    if row_i as u16 >= content_height {
                        break;
                    }
                    rows.push((Rect::new(inner.x, inner.y + row_i as u16, inner.width, 1), i));
                }
            }
            Modal::HostEditor(_) => {
                for i in 0..crate::app::HOST_FIELDS.len() {
                    if i as u16 >= content_height {
                        break;
                    }
                    rows.push((Rect::new(inner.x, inner.y + i as u16, inner.width, 1), i));
                }
            }
            Modal::CredentialManager(m) => {
                let win = ScrollWindow::new(m.entries.len(), MODAL_LIST_CAP, m.selected);
                for (row_i, i) in win.visible_range().enumerate() {
                    if row_i as u16 >= content_height {
                        break;
                    }
                    rows.push((Rect::new(inner.x, inner.y + row_i as u16, inner.width, 1), i));
                }
            }
            Modal::CredentialEditor(e) => {
                for i in 0..e.field_count() {
                    if i as u16 >= content_height {
                        break;
                    }
                    rows.push((Rect::new(inner.x, inner.y + i as u16, inner.width, 1), i));
                }
            }
            Modal::CredentialEditChooser(c) => {
                let win = ScrollWindow::new(c.items.len(), MODAL_LIST_CAP, c.selected);
                for (row_i, i) in win.visible_range().enumerate() {
                    if row_i as u16 >= content_height {
                        break;
                    }
                    rows.push((Rect::new(inner.x, inner.y + row_i as u16, inner.width, 1), i));
                }
            }
            Modal::CredentialPair(p) => {
                let win = ScrollWindow::new(p.items.len(), MODAL_LIST_CAP, p.selected);
                for (row_i, i) in win.visible_range().enumerate() {
                    if row_i as u16 >= content_height {
                        break;
                    }
                    rows.push((Rect::new(inner.x, inner.y + row_i as u16, inner.width, 1), i));
                }
            }
            Modal::CredentialChooser(c) => {
                let win = ScrollWindow::new(c.items.len(), MODAL_LIST_CAP, c.selected);
                for (row_i, i) in win.visible_range().enumerate() {
                    if row_i as u16 >= content_height {
                        break;
                    }
                    rows.push((Rect::new(inner.x, inner.y + row_i as u16, inner.width, 1), i));
                }
            }
            Modal::JumpChooser(c) => {
                let win = ScrollWindow::new(c.items.len(), MODAL_LIST_CAP, c.selected);
                for (row_i, i) in win.visible_range().enumerate() {
                    if row_i as u16 >= content_height {
                        break;
                    }
                    rows.push((Rect::new(inner.x, inner.y + row_i as u16, inner.width, 1), i));
                }
            }
            Modal::ProxyAuth(_) => {
                for i in 0..2u16 {
                    let y = inner.y + 2 + i;
                    if y < inner.y + content_height {
                        rows.push((Rect::new(inner.x, y, inner.width, 1), i as usize));
                    }
                }
            }
            Modal::PortForward(m) => {
                let win = ScrollWindow::new(app.forwards.rules.len(), MODAL_LIST_CAP, m.selected);
                for (row_i, i) in win.visible_range().enumerate() {
                    if row_i as u16 >= content_height {
                        break;
                    }
                    rows.push((Rect::new(inner.x, inner.y + row_i as u16, inner.width, 1), i));
                }
            }
            Modal::PortForwardEditor(_) => {
                for i in 0..crate::app::FORWARD_FIELDS.len() {
                    if i as u16 >= content_height {
                        break;
                    }
                    rows.push((Rect::new(inner.x, inner.y + i as u16, inner.width, 1), i));
                }
            }
            Modal::ForwardHostChooser(c) => {
                let win = ScrollWindow::new(app.hosts.len(), MODAL_LIST_CAP, c.selected);
                for (row_i, i) in win.visible_range().enumerate() {
                    if row_i as u16 >= content_height {
                        break;
                    }
                    rows.push((Rect::new(inner.x, inner.y + row_i as u16, inner.width, 1), i));
                }
            }
            Modal::LocalBrowser(lb) => {
                if content_height >= 1 {
                    rows.push((Rect::new(inner.x, inner.y, inner.width, 1), usize::MAX));
                }
                let visible = lb.filtered_indices();
                let selected_pos = visible.iter().position(|&i| i == lb.selected).unwrap_or(0);
                let win = ScrollWindow::new(visible.len(), MODAL_LIST_CAP, selected_pos);
                for (row_i, pos) in win.visible_range().enumerate() {
                    let line = 3u16 + row_i as u16;
                    if line >= content_height {
                        break;
                    }
                    rows.push((Rect::new(inner.x, inner.y + line, inner.width, 1), visible[pos]));
                }
            }
            Modal::UrlChooser(c) => {
                let win = ScrollWindow::new(c.urls.len(), MODAL_LIST_CAP, c.selected);
                for (row_i, i) in win.visible_range().enumerate() {
                    if row_i as u16 >= content_height {
                        break;
                    }
                    rows.push((Rect::new(inner.x, inner.y + row_i as u16, inner.width, 1), i));
                }
            }
            Modal::Snippets(m) => {
                let win = ScrollWindow::new(app.config.snippets.len(), MODAL_LIST_CAP, m.selected);
                for (row_i, i) in win.visible_range().enumerate() {
                    if row_i as u16 >= content_height {
                        break;
                    }
                    rows.push((Rect::new(inner.x, inner.y + row_i as u16, inner.width, 1), i));
                }
            }
            Modal::SnippetEditor(_) => {
                for i in 0..crate::app::SNIPPET_FIELDS.len() {
                    if i as u16 >= content_height {
                        break;
                    }
                    rows.push((Rect::new(inner.x, inner.y + i as u16, inner.width, 1), i));
                }
            }
            Modal::ChangeMasterPassword(_) => {
                for i in 0..3u16 {
                    if i >= content_height {
                        break;
                    }
                    rows.push((Rect::new(inner.x, inner.y + i, inner.width, 1), i as usize));
                }
            }
            Modal::ExportConfig(_) => {
                for i in 0..3u16 {
                    if i >= content_height {
                        break;
                    }
                    rows.push((Rect::new(inner.x, inner.y + i, inner.width, 1), i as usize));
                }
            }
            Modal::ImportConfig(_) => {
                for i in 0..2u16 {
                    if i >= content_height {
                        break;
                    }
                    rows.push((Rect::new(inner.x, inner.y + i, inner.width, 1), i as usize));
                }
            }
            _ => {}
        }
    }

    let mut button_rects = Vec::new();
    if !buttons.is_empty() && inner.height >= 2 {
        let btn_y = inner.y + inner.height - 1;
        let btn_area = Rect::new(inner.x, btn_y, inner.width, 1);
        let mut spans: Vec<Span> = vec![Span::raw(" ")];
        let mut x = inner.x + 1;
        let max_x = inner.x + inner.width;
        for (label, kind) in &buttons {
            let text = format!("[ {label} ]");
            let w = UnicodeWidthStr::width(text.as_str()) as u16;
            if x + w > max_x {
                break;
            }
            spans.push(Span::styled(
                text,
                Style::default().fg(Color::Black).bg(Color::Cyan).add_modifier(Modifier::BOLD),
            ));
            button_rects.push((Rect::new(x, btn_y, w, 1), *kind));
            x += w;
            spans.push(Span::raw("  "));
            x += 2;
        }
        frame.render_widget(Paragraph::new(Line::from(spans)), btn_area);
    }

    ModalLayout { rect, buttons: button_rects, rows }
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
