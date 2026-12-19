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

use crate::app::{
    render_input_with_cursor, App, Focus, Layout, Modal, ModalButton, ModalLayout, PlaceholderAction,
    PlaceholderActionHit, SessionChipHit, SftpRuntime,
};
use crate::keymap::{self, HelpStyle};
use crate::menu::{self, BAR_MENUS};
use crate::scrolling::ScrollWindow;
use crate::session::{SessionRecord, SessionState};
use crate::ssh::Role;
use crate::term::CursorShape;
use crate::theme::{self, Theme};

/// 模态框列表一次最多显示的行数（超出使用 ScrollWindow 滚动窗口）。
const MODAL_LIST_CAP: usize = 8;

fn app_theme(app: &App) -> Theme {
    theme::theme_by_name(&app.config.general.theme)
}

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

    // 工作区栏：有实际工作区布局/多工作区时显示在菜单条下一行（空启动界面不占行）。
    let workspace_active = app.workspaces.workspaces.len() > 1 || !app.active_workspace().is_empty();
    let show_workspace_bar = app.config.general.workspace_bar && workspace_active && area.height >= 8;
    let workspace_height = u16::from(show_workspace_bar);
    if show_workspace_bar {
        let bar = Rect { x: area.x, y: area.y + menu_height, width: area.width, height: 1 };
        layout.workspace_bar = Some(bar);
        let mut x = bar.x;
        for id in app.workspaces.workspaces.keys().copied() {
            let Some(label) = workspace_chip_label(app, id) else { continue };
            let w = UnicodeWidthStr::width(label.as_str()) as u16;
            if x + w > bar.x + bar.width {
                break;
            }
            layout.workspace_chips.push((Rect::new(x, bar.y, w, 1), id));
            x += w + 1;
        }
    }

    // 会话/Tab 栏：至少 1 个 Tab 且总高度 ≥8 才显示。
    let tab_count = app.tab_entries().len();
    let show_session_bar = app.config.general.session_bar && tab_count > 0 && area.height >= 8;
    let session_height = u16::from(show_session_bar);
    if show_session_bar {
        let bar =
            Rect { x: area.x, y: area.y + menu_height + workspace_height, width: area.width, height: 1 };
        layout.session_bar = Some(bar);
        layout.session_chips = compute_session_chips(bar, app);
    }

    let status_height = 1u16;
    let key_bar_height = 1u16;
    let body_y = area.y + menu_height + workspace_height + session_height;
    let body_height = area
        .height
        .saturating_sub(menu_height + workspace_height + session_height + key_bar_height + status_height);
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

    // 工作区可见 Pane 矩形与分割线命中区（最大化时只渲染聚焦 Pane）。
    if app.active_workspace().root.is_some() && !app.active_workspace().panes.is_empty() {
        let workspace_layout = workspace_layout(app, terminal_area);
        layout.pane_rects = workspace_layout.rects;
        layout.split_handles = workspace_layout.handles;
        layout.split_areas = workspace_layout.areas;
        layout.stack_titles = workspace_layout.stacks;
        layout.stack_title_containers = workspace_layout.stack_containers;
        layout.visible_containers = workspace_layout.visible_containers;
        layout.stack_title_items = workspace_layout.stack_items;
    }
    compute_placeholder_action_hits(app, &mut layout);

    // 主机列表每一项的位置（grouped 模式的组标题占行但不进入 host_rows 命中）。
    if let Some(sb) = sidebar {
        let inner_h = sb.height.saturating_sub(2) as usize;
        let rows = app.sidebar_view_rows();
        if inner_h > 0 && !rows.is_empty() {
            let selected_pos = rows
                .iter()
                .position(
                    |r| matches!(r, crate::app::SidebarRow::Host { index } if *index == app.selected_host),
                )
                .unwrap_or(0);
            let win = ScrollWindow::new(rows.len(), inner_h, selected_pos);
            let list_y = sb.y + 1;
            let item_x = sb.x + 1;
            let item_w = sb.width.saturating_sub(2);
            for (row_i, pos) in win.visible_range().enumerate() {
                if let crate::app::SidebarRow::Host { index } = rows[pos] {
                    layout.host_rows.push((Rect::new(item_x, list_y + row_i as u16, item_w, 1), index));
                }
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

fn compute_placeholder_action_hits(app: &App, layout: &mut Layout) {
    layout.placeholder_actions.clear();
    if layout.pane_rects.is_empty() {
        let Some(idx) = app.active else { return };
        let Some(rec) = app.sessions.get(idx) else { return };
        if !rec.term.is_empty() {
            return;
        }
        if let Some(content) = placeholder_content(rec) {
            layout.placeholder_actions.extend(placeholder_action_hits(layout.terminal, &content, rec.id));
        }
        return;
    }

    let ws = app.active_workspace();
    let bordered = layout.pane_rects.len() > 1;
    for (pane, rect) in &layout.pane_rects {
        let Some(session_id) = ws.panes.get(pane).and_then(|pane| pane.session_id) else { continue };
        let Some(rec) = app.sessions.iter().find(|r| r.id == session_id) else { continue };
        if !rec.term.is_empty() {
            continue;
        }
        let Some(content) = placeholder_content(rec) else { continue };
        if content.actions.is_empty() {
            continue;
        }
        let area = if bordered {
            if rect.width <= 2 || rect.height <= 2 {
                continue;
            }
            Rect::new(rect.x + 1, rect.y + 1, rect.width - 2, rect.height - 2)
        } else {
            *rect
        };
        layout.placeholder_actions.extend(placeholder_action_hits(area, &content, session_id));
    }
}

#[derive(Default)]
struct WorkspaceLayoutCollector {
    rects: Vec<(crate::workspace::PaneId, Rect)>,
    handles: Vec<(Rect, crate::workspace::ContainerId, crate::workspace::Orient)>,
    areas: Vec<(crate::workspace::ContainerId, Rect)>,
    stacks: Vec<(Rect, Vec<String>, usize)>,
    stack_containers: Vec<crate::workspace::ContainerId>,
    visible_containers: Vec<crate::workspace::ContainerId>,
    stack_items: Vec<(Rect, crate::workspace::ContainerId, usize)>,
}

/// 递归计算工作区可见 Pane 矩形、分割线命中矩形与 Stacked 标题条。
fn workspace_layout(app: &App, area: Rect) -> WorkspaceLayoutCollector {
    let ws = app.active_workspace();
    let mut out = WorkspaceLayoutCollector::default();
    if area.width == 0 || area.height == 0 {
        return out;
    }
    if let Some(zoom) = app.zoomed_pane {
        if ws.visible_leaf_ids().contains(&zoom) {
            out.rects.push((zoom, area));
            return out;
        }
    }
    fn walk(
        ws: &crate::workspace::Workspace,
        id: crate::workspace::ContainerId,
        rect: Rect,
        out: &mut WorkspaceLayoutCollector,
    ) {
        let Some(node) = ws.node(id) else { return };
        out.visible_containers.push(id);
        match &node.container {
            crate::workspace::Container::Leaf { pane } => out.rects.push((*pane, rect)),
            crate::workspace::Container::Split { orient, ratio, first, second } => {
                out.areas.push((id, rect));
                let ratio = crate::workspace::normalize_ratio(*ratio);
                match orient {
                    crate::workspace::Orient::Horizontal => {
                        if rect.width < 3 {
                            out.rects.push((
                                ws.first_leaf_or_pane(*first).unwrap_or(crate::workspace::PaneId(0)),
                                rect,
                            ));
                        } else {
                            let avail = rect.width.saturating_sub(1);
                            let first_w =
                                (((avail as f32) * ratio).round() as u16).clamp(1, avail.saturating_sub(1));
                            let sep = Rect::new(rect.x + first_w, rect.y, 1, rect.height);
                            out.handles.push((sep, id, *orient));
                            let r1 = Rect::new(rect.x, rect.y, first_w, rect.height);
                            let r2 = Rect::new(rect.x + first_w + 1, rect.y, avail - first_w, rect.height);
                            walk(ws, *first, r1, out);
                            walk(ws, *second, r2, out);
                        }
                    }
                    crate::workspace::Orient::Vertical => {
                        if rect.height < 3 {
                            out.rects.push((
                                ws.first_leaf_or_pane(*first).unwrap_or(crate::workspace::PaneId(0)),
                                rect,
                            ));
                        } else {
                            let avail = rect.height.saturating_sub(1);
                            let first_h =
                                (((avail as f32) * ratio).round() as u16).clamp(1, avail.saturating_sub(1));
                            let sep = Rect::new(rect.x, rect.y + first_h, rect.width, 1);
                            out.handles.push((sep, id, *orient));
                            let r1 = Rect::new(rect.x, rect.y, rect.width, first_h);
                            let r2 = Rect::new(rect.x, rect.y + first_h + 1, rect.width, avail - first_h);
                            walk(ws, *first, r1, out);
                            walk(ws, *second, r2, out);
                        }
                    }
                }
            }
            crate::workspace::Container::Tabbed { children, active } => {
                let title_h = if Some(id) != ws.root && rect.height > 2 { 1 } else { 0 };
                if title_h == 1 {
                    let titles = children
                        .iter()
                        .map(|c| {
                            ws.leaves_in(*c)
                                .first()
                                .and_then(|p| ws.panes.get(p))
                                .map(|p| p.title.clone())
                                .unwrap_or_else(|| "?".to_string())
                        })
                        .collect::<Vec<_>>();
                    let title_rect = Rect::new(rect.x, rect.y, rect.width, 1);
                    record_stack_title_items(title_rect, id, &titles, &mut out.stack_items);
                    out.stacks.push((title_rect, titles, *active));
                    out.stack_containers.push(id);
                }
                if let Some(child) = children.get(*active) {
                    let child_rect =
                        Rect::new(rect.x, rect.y + title_h, rect.width, rect.height.saturating_sub(title_h));
                    walk(ws, *child, child_rect, out);
                }
            }
            crate::workspace::Container::Stacked { children, active } => {
                let title_h = if rect.height > 2 { 1 } else { 0 };
                if title_h == 1 {
                    let titles = children
                        .iter()
                        .map(|c| {
                            ws.leaves_in(*c)
                                .first()
                                .and_then(|p| ws.panes.get(p))
                                .map(|p| p.title.clone())
                                .unwrap_or_else(|| "?".to_string())
                        })
                        .collect::<Vec<_>>();
                    let title_rect = Rect::new(rect.x, rect.y, rect.width, 1);
                    record_stack_title_items(title_rect, id, &titles, &mut out.stack_items);
                    out.stacks.push((title_rect, titles, *active));
                    out.stack_containers.push(id);
                }
                if let Some(child) = children.get(*active) {
                    let child_rect =
                        Rect::new(rect.x, rect.y + title_h, rect.width, rect.height.saturating_sub(title_h));
                    walk(ws, *child, child_rect, out);
                }
            }
        }
    }
    if let Some(root) = ws.root {
        walk(ws, root, area, &mut out);
    }
    out
}

fn stack_title_label(index: usize, title: &str) -> String {
    format!(" {} {} ", index + 1, title)
}

fn record_stack_title_items(
    title_rect: Rect,
    container: crate::workspace::ContainerId,
    titles: &[String],
    out: &mut Vec<(Rect, crate::workspace::ContainerId, usize)>,
) {
    let right = title_rect.x.saturating_add(title_rect.width);
    let mut x = title_rect.x;
    for (index, title) in titles.iter().enumerate() {
        if x >= right {
            break;
        }
        let width = UnicodeWidthStr::width(stack_title_label(index, title).as_str()) as u16;
        let visible = width.min(right.saturating_sub(x));
        if visible > 0 {
            out.push((Rect::new(x, title_rect.y, visible, 1), container, index));
        }
        x = x.saturating_add(width);
    }
}

/// 绘制整个界面。
pub fn draw(frame: &mut Frame, app: &mut App) {
    app.reconcile_active_session_focus();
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
    if let Some(wb) = layout.workspace_bar {
        draw_workspace_bar(frame, app, wb, &layout.workspace_chips);
    }
    draw_session_bar(frame, app, &layout);
    if app.search.active {
        draw_search_bar(frame, app, layout.key_bar);
    } else {
        draw_key_bar(frame, app, layout.key_bar);
    }
    draw_status(frame, app, layout.status, &layout);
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

fn session_chip_prefix_w(index: usize) -> usize {
    format!("[{}] ", index + 1).len()
}

/// chip 固定宽度：`[n] ` + 空格 + 符号 + 空格 + `✕`。
fn session_chip_fixed_width(index: usize) -> usize {
    session_chip_prefix_w(index) + 4
}

fn tab_color_value(app: &App, tab: &crate::app::TabEntry) -> Option<String> {
    let host_id = tab.host_id.as_deref()?;
    let host = app.hosts.iter().find(|h| h.id == host_id)?;
    app.effective_color_for_host(host)
}

fn session_chip_desired_width(app: &App, tab: &crate::app::TabEntry, index: usize) -> usize {
    session_chip_fixed_width(index)
        + UnicodeWidthStr::width(tab.title.as_str())
        + usize::from(tab_color_value(app, tab).is_some()) * 2
}

/// 生成恰好 `width` 列宽的 chip 文本（名称过长时用 `…` 截断，并保持尾部符号与 `✕`）。
fn session_chip_text(tab: &crate::app::TabEntry, index: usize, width: usize) -> String {
    let prefix = format!("[{}] ", index + 1);
    let sym = tab.state.map(session_state_symbol).unwrap_or("○");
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
        let truncated = truncate_to_width(&tab.title, name_w);
        let used = UnicodeWidthStr::width(truncated.as_str());
        format!("{truncated}{}", " ".repeat(name_w.saturating_sub(used)))
    };
    format!("{prefix}{name} {sym} ✕")
}

/// 按可用宽度分配会话 chip：当前活动 chip 始终保留，其余按顺序截断 `…` 或省略。
fn compute_session_chips(bar: Rect, app: &App) -> Vec<SessionChipHit> {
    let tabs = app.tab_entries();
    let n = tabs.len();
    if n == 0 || bar.width == 0 {
        return Vec::new();
    }
    let active_id = app.active_session().map(|r| r.id);
    let active_idx = tabs
        .iter()
        .position(|t| t.session_id.is_some() && t.session_id == active_id)
        .or_else(|| app.active_workspace().root_active_tab())
        .unwrap_or(0)
        .min(n - 1);
    let desired: Vec<usize> =
        tabs.iter().enumerate().map(|(i, t)| session_chip_desired_width(app, t, i)).collect();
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
        chips.push(SessionChipHit {
            session_id: tabs[i].session_id.unwrap_or(0),
            index: i,
            rect,
            close_rect,
        });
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
    let tabs = app.tab_entries();
    let th = app_theme(app);
    frame.render_widget(Paragraph::new("").style(Style::default().bg(th.session_bg)), bar);
    let mut right_edge = bar.x;
    for hit in &layout.session_chips {
        let Some(tab) = tabs.get(hit.index) else {
            continue;
        };
        if hit.session_id != tab.session_id.unwrap_or(0) || hit.rect.width == 0 {
            continue;
        }
        let active = tab.session_id == app.active_session().map(|r| r.id)
            || app.active_workspace().root_active_tab() == Some(hit.index);
        let color = tab.state.map(session_state_color).unwrap_or(Color::DarkGray);
        let style = if active {
            Style::default().fg(color).bg(th.session_active_bg).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(color).bg(th.session_bg)
        };
        let color_value = tab_color_value(app, tab);
        if let Some(c) = color_value
            .as_deref()
            .and_then(|v| crate::color::display_color(v, crate::color::outer_truecolor_supported()))
        {
            if hit.rect.width >= 4 {
                let block_rect = Rect::new(hit.rect.x, hit.rect.y, 2, 1);
                frame.render_widget(Paragraph::new(Line::from(Span::styled("█ ", style.fg(c)))), block_rect);
                let rest = Rect::new(hit.rect.x + 2, hit.rect.y, hit.rect.width - 2, 1);
                let text = session_chip_text(tab, hit.index, rest.width as usize);
                frame.render_widget(Paragraph::new(Line::from(Span::styled(text, style))), rest);
            }
        } else {
            let text = session_chip_text(tab, hit.index, hit.rect.width as usize);
            frame.render_widget(Paragraph::new(Line::from(Span::styled(text, style))), hit.rect);
        }
        right_edge = right_edge.max(hit.rect.x + hit.rect.width);
    }
    // 被省略的 Tab：若行尾有空余列，绘制 `…` 提示还有更多 Tab。
    if layout.session_chips.len() < tabs.len() && right_edge < bar.x + bar.width && bar.width >= 2 {
        let marker = Rect::new(right_edge, bar.y, 1, 1);
        frame.render_widget(
            Paragraph::new(Span::styled("…", Style::default().fg(th.dim).bg(th.session_bg))),
            marker,
        );
    }
}

/// 活动工作区只靠高亮；非活动工作区有活动连接时在名称前加 `●` 标记。
pub fn workspace_activity_marker(active: bool, has_active_connection: bool) -> &'static str {
    if !active && has_active_connection {
        "● "
    } else {
        ""
    }
}

/// 工作区 chip 的权威文本（布局宽度、命中矩形与实际绘制共用，保证完全一致）。
pub fn workspace_chip_label(app: &App, id: u8) -> Option<String> {
    let ws = app.workspaces.workspace(id)?;
    let marker =
        workspace_activity_marker(id == app.workspaces.active, app.workspace_has_active_connection(id));
    Some(format!(" {marker}{} ", ws.display_name()))
}

/// 绘制工作区栏（菜单条下方一行；活动 chip 高亮，点击切换）。
fn draw_workspace_bar(frame: &mut Frame, app: &App, bar: Rect, chips: &[(Rect, u8)]) {
    if bar.width == 0 || bar.height == 0 {
        return;
    }
    let th = app_theme(app);
    frame.render_widget(Paragraph::new("").style(Style::default().bg(th.workspace_bg)), bar);
    let mut x = bar.x;
    for (rect, id) in chips {
        let active = *id == app.workspaces.active;
        let style = if active {
            Style::default().fg(Color::Black).bg(th.accent).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(th.dim).bg(th.workspace_bg)
        };
        let Some(label) = workspace_chip_label(app, *id) else { continue };
        frame.render_widget(Paragraph::new(Span::styled(label, style)), *rect);
        x = x.max(rect.x + rect.width);
    }
    let _ = x;
}

/// 绘制顶部菜单条。
fn draw_menu_bar(frame: &mut Frame, app: &App, layout: &Layout) {
    let area = layout.menu_bar;
    if area.width == 0 || area.height == 0 {
        return;
    }
    let th = app_theme(app);
    let bg = Style::default().bg(th.menu_bg);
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
        .border_style(Style::default().fg(app_theme(app).accent))
        .style(Style::default().bg(app_theme(app).modal_bg));
    frame.render_widget(block, popup);
    for (rect, idx) in &layout.menu_items {
        let Some(def) = defs.get(*idx) else {
            continue;
        };
        let selected = *idx == menu.selected;
        let style = if selected {
            Style::default().bg(Color::Cyan).fg(Color::Black).add_modifier(Modifier::BOLD)
        } else {
            Style::default().bg(app_theme(app).menu_bg).fg(app_theme(app).text)
        };
        let line = Line::from(Span::styled(format!(" {}", def.label), style));
        frame.render_widget(Paragraph::new(line).style(style), *rect);
    }
}

/// 非 Connected 状态的空终端占位内容及可点击动作所在的行。
struct PlaceholderContent {
    lines: Vec<Line<'static>>,
    actions: Vec<(usize, PlaceholderAction)>,
}

/// 非 Connected 状态的空终端占位文字。
fn placeholder_content(rec: &SessionRecord) -> Option<PlaceholderContent> {
    match rec.state {
        SessionState::Connected => None,
        SessionState::Pending => Some(PlaceholderContent {
            lines: vec![
                Line::from(Span::styled(
                    format!("正在连接 {}…", rec.host_label),
                    Style::default().fg(Color::Cyan),
                )),
                Line::from(Span::styled("请稍候", Style::default().fg(Color::DarkGray))),
            ],
            actions: Vec::new(),
        }),
        SessionState::Authenticating => Some(PlaceholderContent {
            lines: vec![Line::from(Span::styled("等待认证…", Style::default().fg(Color::Yellow)))],
            actions: Vec::new(),
        }),
        SessionState::Reconnecting => Some(PlaceholderContent {
            lines: vec![Line::from(Span::styled(
                format!("重连中…（第 {} 次）", rec.attempt),
                Style::default().fg(Color::Yellow),
            ))],
            actions: Vec::new(),
        }),
        SessionState::Disconnected => {
            let reason =
                rec.last_error.as_ref().map(|e| e.to_string()).unwrap_or_else(|| "用户断开".to_string());
            Some(PlaceholderContent {
                lines: vec![
                    Line::from(Span::styled("已断开", Style::default().fg(Color::Gray))),
                    Line::from(Span::styled(reason, Style::default().fg(Color::DarkGray))),
                ],
                actions: Vec::new(),
            })
        }
        SessionState::Failed => {
            let mut lines = vec![Line::from(Span::styled(
                "连接失败",
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            ))];
            let mut actions = Vec::new();
            if let Some(err) = &rec.last_error {
                lines.push(Line::from(Span::styled(err.to_string(), Style::default().fg(Color::Red))));
            }
            if let Some(kind) = rec.auth_failure_kind {
                let recovery = match kind {
                    crate::ssh::AuthRejectKind::Password => "按 p 重新输入密码 / 更换凭证",
                    crate::ssh::AuthRejectKind::KeyPassphrase => "按 p 重新输入私钥口令 / 更换凭证",
                    crate::ssh::AuthRejectKind::PublicKey => "按 p 更换凭证（公钥被拒，请检查私钥路径）",
                };
                actions.push((lines.len(), PlaceholderAction::AuthRecovery));
                lines.push(Line::from(Span::styled(recovery, Style::default().fg(Color::Yellow))));
                if kind == crate::ssh::AuthRejectKind::PublicKey {
                    lines.push(Line::from(Span::styled(
                        "公钥被拒不提供纯重输口令项，可换用含密码/口令的配对凭证",
                        Style::default().fg(Color::DarkGray),
                    )));
                }
                actions.push((lines.len(), PlaceholderAction::Reconnect));
                lines.push(Line::from(Span::styled("按 R 重试", Style::default().fg(Color::Yellow))));
            }
            if rec.auth_failure_kind.is_none() {
                lines.push(Line::from(Span::styled("按 R 重试", Style::default().fg(Color::Yellow))));
            }
            Some(PlaceholderContent { lines, actions })
        }
    }
}

fn wrapped_line_rows(line: &Line<'_>, width: u16) -> u16 {
    if width == 0 {
        return 0;
    }
    let width = width as usize;
    let rows = line.width().max(1).div_ceil(width);
    rows.min(u16::MAX as usize) as u16
}

fn placeholder_wrapped_height(lines: &[Line<'_>], width: u16) -> u16 {
    lines.iter().fold(0u16, |rows, line| rows.saturating_add(wrapped_line_rows(line, width)))
}

/// 按 `render_placeholder` 的居中/裁剪规则生成动作命中矩形。
///
/// 每个动作覆盖其实际渲染行（含换行后的高度）整行；不同动作在纵向上互不重叠。
fn placeholder_action_hits(
    area: Rect,
    content: &PlaceholderContent,
    session_id: crate::session::SessionId,
) -> Vec<PlaceholderActionHit> {
    let height = placeholder_wrapped_height(&content.lines, area.width).min(area.height);
    if height == 0 || area.width == 0 {
        return Vec::new();
    }
    let y = area.y + area.height.saturating_sub(height) / 2;
    let mut visual_row = 0u16;
    let mut out = Vec::new();
    for (line_idx, line) in content.lines.iter().enumerate() {
        if let Some((_, action)) = content.actions.iter().find(|(idx, _)| *idx == line_idx) {
            if visual_row < height {
                let rows = wrapped_line_rows(line, area.width);
                let hit_height = rows.min(height - visual_row);
                if hit_height > 0 {
                    out.push(PlaceholderActionHit {
                        rect: Rect::new(area.x, y + visual_row, area.width, hit_height),
                        action: *action,
                        session_id,
                    });
                }
            }
        }
        visual_row = visual_row.saturating_add(wrapped_line_rows(line, area.width));
    }
    out
}

fn render_placeholder(frame: &mut Frame, area: Rect, lines: Vec<Line<'static>>) {
    let height = placeholder_wrapped_height(&lines, area.width).min(area.height);
    if height == 0 {
        return;
    }
    let y = area.y + area.height.saturating_sub(height) / 2;
    let rect = Rect { x: area.x, y, width: area.width, height };
    let p = Paragraph::new(lines).alignment(Alignment::Center).wrap(Wrap { trim: false });
    frame.render_widget(p, rect);
}

/// 绘制终端内容（工作区容器树或旧单会话回退）。
fn draw_terminal(frame: &mut Frame, app: &mut App, layout: &Layout) {
    let area = layout.terminal;
    if area.width == 0 || area.height == 0 {
        return;
    }

    let th = app_theme(app);
    let focused_container = app.active_workspace().focus.and_then(|focus| match focus {
        crate::workspace::FocusTarget::Container(cid) if layout.visible_containers.contains(&cid) => {
            Some(cid)
        }
        _ => None,
    });
    let visible_zoom = app.visible_zoom_pane();

    // Stacked 容器标题条；容器焦点时用主题 focus 色高亮标题条（不改变终端正文）。
    for (index, (rect, titles, active)) in layout.stack_titles.iter().enumerate() {
        if rect.width == 0 || rect.height == 0 {
            continue;
        }
        let container = layout.stack_title_containers.get(index).copied();
        let container_focused = container.is_some() && container == focused_container;
        let mut spans = Vec::new();
        for (i, title) in titles.iter().enumerate() {
            let label = stack_title_label(i, title);
            let style = if container_focused {
                if i == *active {
                    Style::default().fg(Color::Black).bg(th.focus).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(th.focus).bg(th.menu_bg).add_modifier(Modifier::UNDERLINED)
                }
            } else if i == *active {
                Style::default().fg(Color::Black).bg(Color::Cyan).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(th.dim).bg(th.menu_bg)
            };
            spans.push(Span::styled(label, style));
        }
        frame.render_widget(Paragraph::new(Line::from(spans)), *rect);
    }

    for (rect, container, orient) in &layout.split_handles {
        if rect.width == 0 || rect.height == 0 {
            continue;
        }
        let focused = focused_container == Some(*container);
        let text = match orient {
            crate::workspace::Orient::Horizontal => {
                let glyph = if focused { "┃" } else { "│" };
                std::iter::repeat_n(glyph, rect.height as usize).collect::<Vec<_>>().join("\n")
            }
            crate::workspace::Orient::Vertical => {
                (if focused { "━" } else { "─" }).repeat(rect.width as usize)
            }
        };
        let style = if focused {
            Style::default().fg(th.focus).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(th.border)
        };
        frame.render_widget(Paragraph::new(text).style(style), *rect);
    }

    if layout.pane_rects.is_empty() {
        draw_legacy_terminal(frame, app, area);
        return;
    }

    // 单 Pane 且关联会话：保持既有外观（不加边框）；ZOOM 时叠加可断言徽标。
    if layout.pane_rects.len() == 1 {
        let (pane_id, rect) = layout.pane_rects[0];
        let is_zoomed = visible_zoom == Some(pane_id);
        if let Some(pane) = app.active_workspace().panes.get(&pane_id).cloned() {
            if let Some(sid) = pane.session_id {
                if let Some(idx) = app.record_index_by_id(sid) {
                    draw_single_session_terminal(frame, app, idx, rect);
                    if is_zoomed {
                        draw_zoom_badge(frame, rect);
                    }
                    return;
                }
            }
            draw_disconnected_pane_placeholder(frame, app, &pane, rect);
            if is_zoomed {
                draw_zoom_badge(frame, rect);
            }
            return;
        }
    }

    let focused_pane = app.focused_pane;
    for (pane_id, rect) in &layout.pane_rects {
        let Some(pane) = app.active_workspace().panes.get(pane_id).cloned() else { continue };
        let focused = focused_pane == Some(*pane_id);
        let rec = pane.session_id.and_then(|sid| app.record_index_by_id(sid));
        let state_sym = rec.map(|i| session_state_symbol(app.sessions[i].state)).unwrap_or("○");
        let title = if visible_zoom == Some(*pane_id) {
            format!(" {} {} [ZOOM] ", pane.title, state_sym)
        } else {
            format!(" {} {} ", pane.title, state_sym)
        };
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(if focused {
                app_theme(app).focus
            } else {
                app_theme(app).border
            }))
            .title(Span::styled(title, Style::default().fg(app_theme(app).accent)));
        let inner = block.inner(*rect);
        frame.render_widget(block, *rect);
        if inner.width == 0 || inner.height == 0 {
            continue;
        }
        let Some(idx) = rec else {
            draw_disconnected_pane_placeholder(frame, app, &pane, inner);
            continue;
        };
        let state = app.sessions[idx].state;
        let placeholder = if app.sessions[idx].term.is_empty() {
            placeholder_content(&app.sessions[idx]).map(|c| c.lines)
        } else {
            None
        };
        if let Some(lines) = placeholder {
            render_placeholder(frame, inner, lines);
            continue;
        }
        let (cursor_row, cursor_col, shape) = {
            let term = &app.sessions[idx].term;
            let search = if focused && app.active == Some(idx) && app.search.active {
                Some(&app.search)
            } else {
                None
            };
            let _info = term.render_with_search(frame.buffer_mut(), inner, None, search);
            term.cursor_info()
        };
        app.sessions[idx].term.reset_damage();
        if focused
            && state == SessionState::Connected
            && shape != CursorShape::Hidden
            && cursor_row < inner.height as usize
            && cursor_col < inner.width as usize
        {
            let x = inner.x + cursor_col as u16;
            let y = inner.y + cursor_row as u16;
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
}

/// 最大化单 Pane 时在终端区域右上角绘制 ` ZOOM ` 徽标（渲染缓冲区可断言）。
fn draw_zoom_badge(frame: &mut Frame, area: Rect) {
    if area.width < 6 || area.height == 0 {
        return;
    }
    let badge = Rect::new(area.x + area.width - 6, area.y, 6, 1);
    frame.render_widget(
        Paragraph::new(Span::styled(
            " ZOOM ",
            Style::default().fg(Color::Black).bg(Color::Yellow).add_modifier(Modifier::BOLD),
        )),
        badge,
    );
}

fn draw_disconnected_pane_placeholder(
    frame: &mut Frame,
    app: &App,
    pane: &crate::workspace::PaneRecord,
    area: Rect,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let host = pane.host_id.as_deref().and_then(|id| app.hosts.iter().find(|h| h.id == id));
    // 恢复的纯文本回滚作为只读历史块显示，不注入 PTY。重连后 Pane 绑定会话即不再走此分支。
    if !pane.restored_scrollback.is_empty() {
        let cap = area.height as usize;
        let history_cap = cap.saturating_sub(2).max(1);
        let skip = pane.restored_scrollback.len().saturating_sub(history_cap);
        let mut lines: Vec<Line> = pane.restored_scrollback[skip..]
            .iter()
            .map(|line| Line::from(Span::styled(line.clone(), Style::default().fg(Color::Gray))))
            .collect();
        lines.push(Line::from(Span::styled(
            "── 只读历史（纯文本；连接后清除） ──",
            Style::default().fg(app_theme(app).dim),
        )));
        if host.is_some() {
            lines.push(Line::from(Span::styled(
                "待连接 · 按 Enter / R 或双击连接",
                Style::default().fg(Color::Yellow),
            )));
        } else {
            lines.push(Line::from(Span::styled(
                if pane.title.trim().is_empty() { "未找到主机" } else { pane.title.as_str() },
                Style::default().fg(Color::Red),
            )));
            lines.push(Line::from(Span::styled(
                "按 Enter / 双击选择主机",
                Style::default().fg(Color::Yellow),
            )));
        }
        frame.render_widget(Paragraph::new(lines), area);
        return;
    }
    let lines = if let Some(h) = host {
        vec![
            Line::from(Span::styled(h.display_name(), Style::default().fg(Color::Cyan))),
            Line::from(Span::styled("待连接", Style::default().fg(Color::Yellow))),
            Line::from(Span::styled("按 Enter / R 或双击连接", Style::default().fg(Color::DarkGray))),
        ]
    } else {
        vec![
            Line::from(Span::styled(
                if pane.title.trim().is_empty() { "未找到主机".to_string() } else { pane.title.clone() },
                Style::default().fg(Color::Red),
            )),
            Line::from(Span::styled("未找到主机", Style::default().fg(Color::Red))),
            Line::from(Span::styled("按 Enter / 双击选择主机", Style::default().fg(Color::DarkGray))),
        ]
    };
    render_placeholder(frame, area, lines);
}

fn draw_legacy_terminal(frame: &mut Frame, app: &mut App, area: Rect) {
    let Some(session_idx) = app.active else {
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
    draw_single_session_terminal(frame, app, session_idx, area);
}

fn draw_single_session_terminal(frame: &mut Frame, app: &mut App, session_idx: usize, area: Rect) {
    let state = app.sessions[session_idx].state;
    let placeholder = if app.sessions[session_idx].term.is_empty() {
        placeholder_content(&app.sessions[session_idx]).map(|c| c.lines)
    } else {
        None
    };
    if let Some(lines) = placeholder {
        render_placeholder(frame, area, lines);
        return;
    }
    let (cursor_row, cursor_col, shape) = {
        let term = &app.sessions[session_idx].term;
        let search = if app.search.active { Some(&app.search) } else { None };
        let _info = term.render_with_search(frame.buffer_mut(), area, None, search);
        term.cursor_info()
    };
    app.sessions[session_idx].term.reset_damage();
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

/// 绘制主机列表侧栏（grouped/flat、颜色块、组标题、宽字符安全截断）。
fn draw_sidebar(frame: &mut Frame, app: &App, area: Rect) {
    let focused = app.focus == Focus::Sidebar;
    let th = app_theme(app);
    let visible = app.filtered_host_indices();
    let rows = app.sidebar_view_rows();
    let selected_pos = rows
        .iter()
        .position(|r| matches!(r, crate::app::SidebarRow::Host { index } if *index == app.selected_host))
        .unwrap_or(0);
    let win = ScrollWindow::new(rows.len(), area.height.saturating_sub(2) as usize, selected_pos);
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
        .border_style(Style::default().fg(if focused { th.focus } else { th.border }))
        .title(Span::styled(title, Style::default().fg(th.accent).add_modifier(Modifier::BOLD)));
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

    fn push_span(
        spans: &mut Vec<Span<'static>>,
        used: &mut usize,
        max_width: usize,
        text: impl Into<String>,
        style: Style,
    ) {
        if *used >= max_width {
            return;
        }
        let text = text.into();
        let rem = max_width - *used;
        let clipped = truncate_to_width(&text, rem);
        let w = UnicodeWidthStr::width(clipped.as_str());
        if w > 0 {
            spans.push(Span::styled(clipped, style));
            *used += w;
        }
    }

    let max_width = inner.width as usize;
    let items: Vec<ListItem> = win
        .visible_range()
        .map(|pos| match &rows[pos] {
            crate::app::SidebarRow::GroupHeader { name, color, count } => {
                let mut spans: Vec<Span<'static>> = Vec::new();
                let mut used = 0usize;
                let group_fg = color
                    .as_deref()
                    .and_then(|v| crate::color::display_color(v, crate::color::outer_truecolor_supported()));
                if used + 2 <= max_width {
                    if let Some(c) = group_fg {
                        spans.push(Span::styled("█ ", Style::default().fg(c).add_modifier(Modifier::BOLD)));
                    } else {
                        spans.push(Span::raw("  "));
                    }
                    used += 2;
                }
                push_span(
                    &mut spans,
                    &mut used,
                    max_width,
                    format!("{name} ({count})"),
                    Style::default().fg(th.accent).add_modifier(Modifier::BOLD),
                );
                ListItem::new(Line::from(spans))
            }
            crate::app::SidebarRow::Host { index } => {
                let i = *index;
                let h = &app.hosts[i];
                let connected = app.session_of_host(&h.id).is_some();
                let selected = i == app.selected_host;
                let fg = if selected {
                    th.selected_fg
                } else if connected {
                    th.success
                } else {
                    th.text
                };
                let mut spans: Vec<Span<'static>> = Vec::new();
                let mut used = 0usize;

                let eff_color = app.effective_color_for_host(h);
                let color = eff_color
                    .as_deref()
                    .and_then(|v| crate::color::display_color(v, crate::color::outer_truecolor_supported()));
                if used + 2 <= max_width {
                    if let Some(c) = color {
                        spans.push(Span::styled("█ ", Style::default().fg(c)));
                    } else {
                        spans.push(Span::raw("  "));
                    }
                    used += 2;
                }

                let star = if h.favorite { "★" } else { "" };
                let marker = if connected { "● " } else { "○ " };
                push_span(
                    &mut spans,
                    &mut used,
                    max_width,
                    format!("{star}{marker}{}", h.name),
                    Style::default().fg(fg),
                );
                if !h.group.trim().is_empty() {
                    let group_name = crate::config::find_group_key(&app.config.groups, &h.group)
                        .unwrap_or_else(|| h.group.trim().to_string());
                    let group_fg = app
                        .effective_group_color(&group_name)
                        .as_deref()
                        .and_then(|v| {
                            crate::color::display_color(v, crate::color::outer_truecolor_supported())
                        })
                        .unwrap_or(fg);
                    push_span(
                        &mut spans,
                        &mut used,
                        max_width,
                        format!(" [{group_name}]"),
                        Style::default().fg(group_fg),
                    );
                }
                for tag in &h.tags {
                    push_span(&mut spans, &mut used, max_width, format!(" #{tag}"), Style::default().fg(fg));
                }
                push_span(
                    &mut spans,
                    &mut used,
                    max_width,
                    format!("  {}", app.effective_target(h)),
                    Style::default().fg(if selected { fg } else { th.dim }),
                );
                let mut item = ListItem::new(Line::from(spans));
                if selected {
                    item = item.style(Style::default().bg(th.selected_bg).fg(th.selected_fg));
                }
                item
            }
        })
        .collect();

    frame.render_widget(List::new(items), inner);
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
    let p = Paragraph::new(Line::from(spans)).style(Style::default().bg(app_theme(app).keybar_bg));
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
    let p = Paragraph::new(Line::from(spans)).style(Style::default().bg(app_theme(app).keybar_bg));
    frame.render_widget(p, area);
}

/// 状态栏统一背景色。
/// 绘制状态栏：整条一行、连续背景，固定字段、状态消息与右侧提示合并进同一个 Line。
fn draw_status(frame: &mut Frame, app: &App, area: Rect, layout: &Layout) {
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
    let container_focus = app.active_workspace().focus.and_then(|focus| match focus {
        crate::workspace::FocusTarget::Container(cid) if layout.visible_containers.contains(&cid) => {
            Some(cid)
        }
        _ => None,
    });
    let focus = match app.focus {
        Focus::Terminal if container_focus.is_some() => "终端(容器)",
        Focus::Terminal => "终端",
        Focus::Sidebar => "侧栏",
        Focus::Sftp => "SFTP",
    };
    let zoom_visible = app.visible_zoom_pane().is_some();

    let th = app_theme(app);
    let mut spans = vec![
        Span::styled(" 主机 ", Style::default().fg(Color::Black).bg(th.accent)),
        Span::raw(host_text),
        Span::raw("  "),
        Span::styled("状态 ", Style::default().fg(Color::Black).bg(th.success)),
        Span::raw(conn_text),
        Span::raw("  "),
        Span::styled("目录 ", Style::default().fg(Color::Black).bg(th.accent)),
        Span::raw(cwd),
        Span::raw("  "),
        Span::styled("焦点 ", Style::default().fg(Color::Black).bg(th.focus)),
        Span::raw(focus),
        Span::raw("  "),
        Span::styled("模式 ", Style::default().fg(Color::Black).bg(th.accent)),
        Span::raw(if app.mode == crate::app::Mode::Terminal {
            format!(
                "{}·{}{}",
                app.mode.label(),
                app.effective_window_mod.label_for(app.platform),
                if app.config.general.window_mod_in_terminal { "·拦截" } else { "·直通" }
            )
        } else {
            format!("{}·{}", app.mode.label(), app.effective_window_mod.label_for(app.platform))
        }),
    ];
    if zoom_visible {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(
            " ZOOM ",
            Style::default().fg(Color::Black).bg(Color::Yellow).add_modifier(Modifier::BOLD),
        ));
    }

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
    let p = Paragraph::new(line).style(Style::default().bg(app_theme(app).status_bg));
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
    let is_quick = matches!(modal, Modal::QuickHelp);
    let is_help_like = is_help || is_quick;
    let help_modal_w = 110u16.min(area.width.saturating_sub(4)).max(20);
    let help_pack_w = help_modal_w.saturating_sub(4) as usize;
    let help_all = if is_help {
        keymap::help_lines(app, help_pack_w)
    } else if is_quick {
        keymap::quick_help_lines(app, help_pack_w)
    } else {
        Vec::new()
    };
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
                    render_input_with_cursor(&m.input, m.cursor, true),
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
        Modal::HostPicker(p) => {
            let mut lines = Vec::new();
            let visible = app.host_picker_indices(p);
            let selected_pos = visible.iter().position(|&i| i == p.selected).unwrap_or(0);
            let win = ScrollWindow::new(visible.len(), MODAL_LIST_CAP, selected_pos);
            if p.filter.active || p.filter.is_filtering() {
                let q = if p.filter.query.is_empty() { "_" } else { p.filter.query.as_str() };
                lines.push(Line::from(Span::styled(
                    format!("过滤: {q} ({}/{})", visible.len(), app.hosts.len()),
                    Style::default().fg(Color::Yellow),
                )));
            }
            for pos in win.visible_range() {
                let idx = visible[pos];
                let h = &app.hosts[idx];
                let marker = if idx == p.selected { "▶ " } else { "  " };
                let style = if idx == p.selected {
                    Style::default().fg(Color::Cyan)
                } else {
                    Style::default().fg(Color::White)
                };
                let mut spans = vec![Span::styled(marker.to_string(), style)];
                let eff = app.effective_color_for_host(h);
                if let Some(c) = eff
                    .as_deref()
                    .and_then(|v| crate::color::display_color(v, crate::color::outer_truecolor_supported()))
                {
                    spans.push(Span::styled("█ ", Style::default().fg(c)));
                } else {
                    spans.push(Span::raw("  "));
                }
                spans
                    .push(Span::styled(format!("{} ({})", h.display_name(), app.effective_target(h)), style));
                if !h.group.trim().is_empty() {
                    let group_col = app
                        .effective_group_color(&h.group)
                        .as_deref()
                        .and_then(|v| {
                            crate::color::display_color(v, crate::color::outer_truecolor_supported())
                        })
                        .unwrap_or(app_theme(app).dim);
                    spans.push(Span::styled(format!(" [{}]", h.group.trim()), style.fg(group_col)));
                }
                lines.push(Line::from(spans));
            }
            if app.hosts.is_empty() {
                lines.push(Line::from("（暂无主机，请先在侧栏新建主机）"));
            } else if visible.is_empty() {
                lines.push(Line::from("（无匹配主机）"));
            }
            lines.push(Line::from(""));
            if let Some(err) = &p.error {
                lines.push(Line::from(Span::styled(
                    format!("错误：{err}"),
                    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                )));
            }
            let hint = if p.filter.active {
                "过滤中：输入过滤词  Enter 确认  Esc 清除过滤"
            } else {
                "↑/↓ 选择  Enter 连接（新 Tab / 分屏）  / 过滤  Esc 取消（不留下空 Pane）"
            };
            lines.push(Line::from(Span::styled(hint, Style::default().fg(Color::DarkGray))));
            buttons.push(("取消", ModalButton::Cancel));
            let title = match p.placement {
                crate::workspace::PanePlacement::NewTab => " 选择主机（新 Tab） ",
                crate::workspace::PanePlacement::Split { orient, .. } => match orient {
                    crate::workspace::Orient::Horizontal => " 选择主机（左右分屏） ",
                    crate::workspace::Orient::Vertical => " 选择主机（上下分屏） ",
                },
                crate::workspace::PanePlacement::ReplacePlaceholder(_) => " 选择主机（替换占位窗格） ",
            };
            (title.to_string(), lines)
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
                let mut value = if i == h.field { h.field_value() } else { h.field_value_at(i) };
                if i == crate::app::HOST_COLOR_FIELD && h.draft.color.is_none() {
                    let group_name = crate::config::find_group_key(&app.config.groups, &h.draft.group)
                        .unwrap_or_else(|| h.draft.group.trim().to_string());
                    if let Some(c) = app.effective_group_color(&group_name) {
                        value = format!("跟随分组（■ {c}）");
                    }
                }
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
        Modal::Settings(s) => {
            let defs = crate::app::setting_defs(s.category);
            let th = app_theme(app);
            let mut tab_spans = Vec::new();
            for (i, name) in crate::app::SETTING_CATEGORIES.iter().enumerate() {
                let active = i == s.category;
                let style = if active {
                    Style::default().fg(Color::Black).bg(th.accent).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(th.text).bg(th.modal_bg)
                };
                tab_spans.push(Span::styled(format!(" {name} "), style));
            }
            let mut lines = vec![Line::from(tab_spans), Line::from("")];
            let win = ScrollWindow::new(defs.len(), MODAL_LIST_CAP, s.selected);
            for i in win.visible_range() {
                let def = &defs[i];
                let marker = if i == s.selected { "▶ " } else { "  " };
                let mut value = app.setting_display_value(def);
                if s.editing && i == s.selected {
                    value = format!("{}█", s.input);
                }
                lines.push(Line::from(vec![
                    Span::raw(marker),
                    Span::styled(format!("{:<18}", def.label), Style::default().fg(th.text)),
                    Span::styled(
                        value,
                        if i == s.selected {
                            Style::default().fg(th.accent)
                        } else {
                            Style::default().fg(th.text)
                        },
                    ),
                    Span::styled(format!("  [{}]", def.timing), Style::default().fg(th.dim)),
                ]));
            }
            if defs.is_empty() {
                lines.push(Line::from("（本分类暂无设置项）"));
            }
            lines.push(Line::from(""));
            if let Some(err) = &s.error {
                lines.push(Line::from(Span::styled(
                    format!("错误：{err}"),
                    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                )));
            }
            lines.push(Line::from(Span::styled(
                "←/→ 分类  ↑/↓ 设置项  Enter 切换/编辑  r 恢复当前项  R 恢复本分类  Esc 关闭",
                Style::default().fg(Color::DarkGray),
            )));
            buttons.push(("恢复本项", ModalButton::Toggle));
            buttons.push(("恢复分类", ModalButton::Delete));
            buttons.push(("关闭", ModalButton::Close));
            (" 设置 ".to_string(), lines)
        }
        Modal::GroupManager(m) => {
            let rows = app.group_rows();
            let mut lines = Vec::new();
            let win = ScrollWindow::new(rows.len(), MODAL_LIST_CAP, m.selected);
            for i in win.visible_range() {
                let row = &rows[i];
                let marker = if i == m.selected { "▶ " } else { "  " };
                let mut spans = vec![Span::raw(marker)];
                if let Some(c) = row
                    .color
                    .as_deref()
                    .and_then(|v| crate::color::display_color(v, crate::color::outer_truecolor_supported()))
                {
                    spans.push(Span::styled("█ ", Style::default().fg(c)));
                } else {
                    spans.push(Span::raw("  "));
                }
                spans.push(Span::styled(
                    format!("{} ({})", row.name, row.host_count),
                    if i == m.selected {
                        Style::default().fg(Color::Cyan)
                    } else {
                        Style::default().fg(Color::White)
                    },
                ));
                lines.push(Line::from(spans));
            }
            if rows.is_empty() {
                lines.push(Line::from("（暂无分组，按 n 新建）"));
            }
            lines.push(Line::from(""));
            if let Some(err) = &m.error {
                lines.push(Line::from(Span::styled(
                    format!("错误：{err}"),
                    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                )));
            }
            lines.push(Line::from(Span::styled(
                "↑/↓ 选择  n 新建  e/Enter 重命名  d 删除  c 颜色  m 分配主机  Esc 关闭",
                Style::default().fg(Color::DarkGray),
            )));
            buttons.push(("新建", ModalButton::New));
            buttons.push(("重命名", ModalButton::Edit));
            buttons.push(("删除", ModalButton::Delete));
            buttons.push(("颜色", ModalButton::Toggle));
            buttons.push(("分配主机", ModalButton::Confirm));
            buttons.push(("关闭", ModalButton::Close));
            (format!(" 分组管理 [{}] ", win.position_label(m.selected)), lines)
        }
        Modal::GroupNameEditor(e) => {
            let color_text =
                e.color.as_deref().map(|c| format!("■ {c}")).unwrap_or_else(|| "无颜色".to_string());
            let mut lines = Vec::new();
            for (i, (label, value)) in [("组名", e.input.clone()), ("颜色", color_text)].iter().enumerate()
            {
                let marker = if i == e.field { "▶ " } else { "  " };
                lines.push(Line::from(vec![
                    Span::raw(marker),
                    Span::styled(format!("{label:<8}"), Style::default().fg(Color::DarkGray)),
                    Span::styled(
                        value.clone(),
                        if i == e.field {
                            Style::default().fg(Color::Cyan)
                        } else {
                            Style::default().fg(Color::White)
                        },
                    ),
                ]));
            }
            lines.push(Line::from(""));
            if let Some(err) = &e.error {
                lines.push(Line::from(Span::styled(
                    format!("错误：{err}"),
                    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                )));
            }
            lines.push(Line::from(Span::styled(
                "Tab/↑/↓ 切换字段  Enter 下一项/切换颜色  Ctrl+S 保存  Esc 取消",
                Style::default().fg(Color::DarkGray),
            )));
            buttons.push(("保存", ModalButton::Confirm));
            buttons.push(("取消", ModalButton::Cancel));
            (
                if e.original.is_some() {
                    " 重命名分组 ".to_string()
                } else {
                    " 新建分组 ".to_string()
                },
                lines,
            )
        }
        Modal::GroupChooser(c) => {
            let mut lines = Vec::new();
            let win = ScrollWindow::new(c.items.len(), MODAL_LIST_CAP, c.selected);
            for i in win.visible_range() {
                let item = &c.items[i];
                let marker = if i == c.selected { "▶ " } else { "  " };
                let mut spans = vec![Span::raw(marker)];
                if let Some(col) = item
                    .color
                    .as_deref()
                    .and_then(|v| crate::color::display_color(v, crate::color::outer_truecolor_supported()))
                {
                    spans.push(Span::styled("█ ", Style::default().fg(col)));
                } else {
                    spans.push(Span::raw("  "));
                }
                spans.push(Span::styled(
                    item.label.clone(),
                    if i == c.selected {
                        Style::default().fg(Color::Cyan)
                    } else {
                        Style::default().fg(Color::White)
                    },
                ));
                lines.push(Line::from(spans));
            }
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "↑/↓ 选择  Enter 确认  Esc 返回主机编辑",
                Style::default().fg(Color::DarkGray),
            )));
            buttons.push(("取消", ModalButton::Cancel));
            (" 选择分组 ".to_string(), lines)
        }
        Modal::GroupAssign(a) => {
            let mut lines = Vec::new();
            let win = ScrollWindow::new(app.hosts.len(), MODAL_LIST_CAP, a.selected);
            for i in win.visible_range() {
                let h = &app.hosts[i];
                let checked = a.checked.get(i).copied().unwrap_or(false);
                let marker = if i == a.selected { "▶ " } else { "  " };
                lines.push(Line::from(Span::styled(
                    format!(
                        "{marker}[{}] {} ({})  [{}]",
                        if checked { "x" } else { " " },
                        h.display_name(),
                        app.effective_target(h),
                        h.group
                    ),
                    if i == a.selected {
                        Style::default().fg(Color::Cyan)
                    } else {
                        Style::default().fg(Color::White)
                    },
                )));
            }
            if app.hosts.is_empty() {
                lines.push(Line::from("（暂无主机）"));
            }
            lines.push(Line::from(""));
            if let Some(err) = &a.error {
                lines.push(Line::from(Span::styled(
                    format!("错误：{err}"),
                    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                )));
            }
            lines.push(Line::from(Span::styled(
                format!("分配主机到分组 “{}”：Space/Enter 勾选/取消  Ctrl+S 保存  Esc 取消", a.group),
                Style::default().fg(Color::DarkGray),
            )));
            buttons.push(("确定", ModalButton::Confirm));
            buttons.push(("取消", ModalButton::Cancel));
            (format!(" 分配主机 → {} ", a.group), lines)
        }
        Modal::ColorPicker(p) => {
            let mut lines = Vec::new();
            let win = ScrollWindow::new(p.items.len(), MODAL_LIST_CAP, p.selected);
            for i in win.visible_range() {
                let item = &p.items[i];
                let marker = if i == p.selected { "▶ " } else { "  " };
                let mut spans = vec![Span::raw(marker)];
                if let Some(c) = item
                    .swatch
                    .as_deref()
                    .and_then(|v| crate::color::display_color(v, crate::color::outer_truecolor_supported()))
                {
                    spans.push(Span::styled("█ ", Style::default().fg(c)));
                } else {
                    spans.push(Span::raw("  "));
                }
                spans.push(Span::styled(
                    item.label.clone(),
                    if i == p.selected {
                        Style::default().fg(Color::Cyan)
                    } else {
                        Style::default().fg(Color::White)
                    },
                ));
                lines.push(Line::from(spans));
            }
            if p.custom_active {
                lines.push(Line::from(""));
                lines.push(Line::from(vec![
                    Span::raw("自定义："),
                    Span::styled(format!("{}█", p.custom_input), Style::default().fg(Color::Yellow)),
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
                if p.custom_active {
                    "输入 #RRGGBB 或 6 位十六进制，Enter 确认  Esc 返回列表"
                } else {
                    "↑/↓ 选择  Enter 确认  Esc 取消（不改草稿）"
                },
                Style::default().fg(Color::DarkGray),
            )));
            buttons.push(("确定", ModalButton::Confirm));
            buttons.push(("取消", ModalButton::Cancel));
            (" 选择颜色 ".to_string(), lines)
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
                    format!(
                        "↑/↓ 选择  Enter/e 编辑  n 新建  d 删除  {plaintext_hint}  Esc 关闭（可点击行/按钮）"
                    ),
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
            let mut lines =
                vec![Line::from("输入数据主密码以查看密码明文（即使已解锁也需重新验证）"), Line::from("")];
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
                if v.verifying {
                    "正在后台校验 Argon2id，请稍候…"
                } else {
                    "Enter 验证  Esc 取消（输入以 * 掩码显示）"
                },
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
                format!(
                    "已选 {} 个凭证；Space/Enter 切换勾选  n 新建  c 清空  Ctrl+S 确定  Esc 取消",
                    p.checked_ids().len()
                ),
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
            lines.push(Line::from(""));
            for (idx, label) in ["信任并重连一次", "取消（不更新 known_hosts）"].iter().enumerate()
            {
                let marker = if m.selected.min(1) == idx { "▶ " } else { "  " };
                let style = if m.selected.min(1) == idx {
                    Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(Color::White)
                };
                lines.push(Line::from(Span::styled(format!("{marker}{label}"), style)));
            }
            if let Some(err) = &m.error {
                lines.push(Line::from(Span::styled(
                    format!("错误：{err}"),
                    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                )));
            }
            lines.push(Line::from(""));
            lines.push(Line::from("↑/↓ 选择  Enter 确认  y 信任  n/Esc 取消（可点击按钮）"));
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
            let shown = render_input_with_cursor(&t.input, t.cursor, secret);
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
        Modal::QuickHelp => {
            buttons.push(("关闭", ModalButton::Close));
            (" 快速帮助 ".to_string(), Vec::new())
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

    let width = if is_help_like { help_modal_w } else { 76.min(area.width.saturating_sub(4)).max(20) };
    let reserve_buttons: u16 = if buttons.is_empty() { 0 } else { 2 };
    let desired_height = if is_help_like {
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
    let content_lines: Vec<Line> = if is_help_like {
        let total = help_all.len();
        let max_scroll = total.saturating_sub(content_height as usize);
        app.help_scroll = app.help_scroll.min(max_scroll);
        app.help_max_scroll = max_scroll;
        let start = app.help_scroll.min(total);
        let end = (start + content_height as usize).min(total);
        let top = if total == 0 { 0 } else { start + 1 };
        let bottom = if total == 0 { 0 } else { end };
        title = if is_quick {
            format!(" 快速帮助 [{top}-{bottom}/{total}] ")
        } else if !app.help_query.is_empty() {
            format!(
                " 帮助 /{}{} [{top}-{bottom}/{total}] ",
                app.help_query,
                if app.help_search_active { "▏" } else { "" }
            )
        } else {
            format!(" 帮助 [{top}-{bottom}/{total}] ")
        };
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
    let th = app_theme(app);
    let block = Block::default()
        .borders(Borders::ALL)
        .style(Style::default().bg(th.modal_bg))
        .border_style(Style::default().fg(th.accent))
        .title(Span::styled(title, Style::default().fg(th.accent).add_modifier(Modifier::BOLD)));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);

    let mut rows = Vec::new();
    if content_height > 0 {
        let content_area = Rect::new(inner.x, inner.y, inner.width, content_height);
        if is_help_like {
            frame.render_widget(Paragraph::new(content_lines), content_area);
        } else {
            frame.render_widget(Paragraph::new(content_lines).wrap(Wrap { trim: false }), content_area);
        }
        match modal {
            Modal::MasterPassword(_) | Modal::TextInput(_) => {
                if content_height > 2 {
                    rows.push((Rect::new(inner.x, inner.y + 2, inner.width, 1), 0));
                }
            }
            Modal::HostPicker(p) => {
                let visible = app.host_picker_indices(p);
                let selected_pos = visible.iter().position(|&i| i == p.selected).unwrap_or(0);
                let win = ScrollWindow::new(visible.len(), MODAL_LIST_CAP, selected_pos);
                let offset = u16::from(p.filter.active || p.filter.is_filtering());
                for (row_i, pos) in win.visible_range().enumerate() {
                    let y = inner.y + offset + row_i as u16;
                    if y >= inner.y + content_height {
                        break;
                    }
                    rows.push((Rect::new(inner.x, y, inner.width, 1), visible[pos]));
                }
            }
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
            Modal::Settings(s) => {
                // 分类标签行（索引 1000+cat）。
                let mut x = inner.x;
                for (i, name) in crate::app::SETTING_CATEGORIES.iter().enumerate() {
                    let w = (UnicodeWidthStr::width(*name) + 2) as u16;
                    if x + w > inner.x + inner.width {
                        break;
                    }
                    rows.push((Rect::new(x, inner.y, w, 1), 1000 + i));
                    x += w;
                }
                let defs = crate::app::setting_defs(s.category);
                let win = ScrollWindow::new(defs.len(), MODAL_LIST_CAP, s.selected);
                for (row_i, i) in win.visible_range().enumerate() {
                    let y = inner.y + 2 + row_i as u16;
                    if y >= inner.y + content_height {
                        break;
                    }
                    rows.push((Rect::new(inner.x, y, inner.width, 1), i));
                }
            }
            Modal::GroupManager(m) => {
                let win = ScrollWindow::new(app.group_rows().len(), MODAL_LIST_CAP, m.selected);
                for (row_i, i) in win.visible_range().enumerate() {
                    if row_i as u16 >= content_height {
                        break;
                    }
                    rows.push((Rect::new(inner.x, inner.y + row_i as u16, inner.width, 1), i));
                }
            }
            Modal::GroupNameEditor(_) => {
                for i in 0..2u16 {
                    if i < content_height {
                        rows.push((Rect::new(inner.x, inner.y + i, inner.width, 1), i as usize));
                    }
                }
            }
            Modal::GroupChooser(c) => {
                let win = ScrollWindow::new(c.items.len(), MODAL_LIST_CAP, c.selected);
                for (row_i, i) in win.visible_range().enumerate() {
                    if row_i as u16 >= content_height {
                        break;
                    }
                    rows.push((Rect::new(inner.x, inner.y + row_i as u16, inner.width, 1), i));
                }
            }
            Modal::GroupAssign(a) => {
                let win = ScrollWindow::new(app.hosts.len(), MODAL_LIST_CAP, a.selected);
                for (row_i, i) in win.visible_range().enumerate() {
                    if row_i as u16 >= content_height {
                        break;
                    }
                    rows.push((Rect::new(inner.x, inner.y + row_i as u16, inner.width, 1), i));
                }
            }
            Modal::ColorPicker(p) => {
                let win = ScrollWindow::new(p.items.len(), MODAL_LIST_CAP, p.selected);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AppConfig, HostConfig};
    use crate::session::SessionState;
    use crate::ssh::SshFailure;
    use crate::workspace::{LayoutKind, Orient, PaneId, PaneRecord};
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    fn render_lines(app: &mut App, width: u16, height: u16) -> Vec<String> {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| draw(frame, app)).unwrap();
        buffer_to_lines(terminal.backend().buffer())
    }

    fn compact(line: &str) -> String {
        line.chars().filter(|c| !c.is_whitespace()).collect()
    }

    #[test]
    fn workspace_activity_marker_and_chip_label_share_width_and_hit_rect() {
        let mut app = App::new(AppConfig::default(), None);
        app.config.general.workspace_bar = true;
        app.create_session_record(HostConfig::new("h1", "alpha", "10.0.0.1"));
        app.sessions[0].state = SessionState::Connected;

        app.workspaces.switch(2);
        app.create_session_record(HostConfig::new("h2", "beta", "10.0.0.2"));
        let second_idx = app.record_index_by_id(2).unwrap();
        app.sessions[second_idx].state = SessionState::Connected;
        app.workspaces.switch(1);

        assert_eq!(workspace_activity_marker(true, true), "");
        assert_eq!(workspace_activity_marker(true, false), "");
        assert_eq!(workspace_activity_marker(false, false), "");
        assert_eq!(workspace_activity_marker(false, true), "● ");

        let label1 = workspace_chip_label(&app, 1).unwrap();
        let label2 = workspace_chip_label(&app, 2).unwrap();
        assert_eq!(label1, " 1 ");
        assert_eq!(label2, " ● 2 ", "非活动但连接中的工作区应带 ● 标记");

        let layout = compute_layout(Rect::new(0, 0, 100, 24), &app);
        let rect1 = *layout.workspace_chips.iter().find(|(_, id)| *id == 1).map(|(rect, _)| rect).unwrap();
        let rect2 = *layout.workspace_chips.iter().find(|(_, id)| *id == 2).map(|(rect, _)| rect).unwrap();
        assert_eq!(rect1.width, UnicodeWidthStr::width(label1.as_str()) as u16);
        assert_eq!(rect2.width, UnicodeWidthStr::width(label2.as_str()) as u16);

        let mut app = app;
        app.layout = layout;
        assert_eq!(app.hit_test_workspace_chip(rect2.x, rect2.y), Some(2));

        // 活动工作区只靠高亮；切换后原活动区变为非活动并显示连接标记。
        app.workspaces.switch(2);
        assert_eq!(workspace_chip_label(&app, 2).unwrap(), " 2 ");
        assert_eq!(workspace_chip_label(&app, 1).unwrap(), " ● 1 ");
    }

    #[test]
    fn placeholder_action_hits_only_auth_failure_and_align_with_rendered_rows() {
        let mut app = App::new(AppConfig::default(), None);
        let mut host = HostConfig::new("h1", "web", "10.0.0.1");
        host.username = "root".into();
        let id = app.create_session_record(host);
        app.on_ssh_disconnected(
            id,
            1,
            SshFailure::Auth("目标主机密码被拒：用户 root 的密码被 10.0.0.1 拒绝".into()),
        );

        let lines = render_lines(&mut app, 100, 30);
        let hits = app.layout.placeholder_actions.clone();
        assert_eq!(hits.len(), 2, "认证失败占位页应生成 p/R 两个整行命中区：{hits:?}");
        let p_hit = hits.iter().find(|hit| hit.action == PlaceholderAction::AuthRecovery).unwrap();
        let r_hit = hits.iter().find(|hit| hit.action == PlaceholderAction::Reconnect).unwrap();
        assert_eq!(p_hit.session_id, id);
        assert_eq!(r_hit.session_id, id);
        assert!(p_hit.rect.y < r_hit.rect.y, "p 命中行应位于 R 重试行上方");
        assert!(compact(&lines[p_hit.rect.y as usize]).contains("重新输入"), "p 命中行错位：{lines:?}");
        assert!(compact(&lines[r_hit.rect.y as usize]).contains("按R重试"), "R 命中行错位：{lines:?}");

        // 窄 Pane 中错误行会折行；居中与命中仍按折行后的视觉高度计算，p/R 完整可点。
        let lines = render_lines(&mut app, 40, 30);
        let hits = app.layout.placeholder_actions.clone();
        assert_eq!(hits.len(), 2, "窄 Pane 折行后仍应生成 p/R 命中区：{hits:?}");
        let p_hit = hits.iter().find(|hit| hit.action == PlaceholderAction::AuthRecovery).unwrap();
        let r_hit = hits.iter().find(|hit| hit.action == PlaceholderAction::Reconnect).unwrap();
        assert!(
            compact(&lines[p_hit.rect.y as usize]).contains("重新输入"),
            "窄 Pane p 命中行错位：{lines:?}"
        );
        assert!(
            compact(&lines[r_hit.rect.y as usize]).contains("按R重试"),
            "窄 Pane R 命中行错位：{lines:?}"
        );

        // 非认证失败仍显示“按 R 重试”，但不生成可点击占位动作（鼠标点击不得触发）。
        let rec = app.record_by_id_mut(id).unwrap();
        rec.auth_failure_kind = None;
        rec.auth_failure_slot = None;
        rec.mark_failed(SshFailure::ConnectionClosed);
        let _ = render_lines(&mut app, 100, 30);
        assert!(app.layout.placeholder_actions.is_empty());
    }

    #[test]
    fn nested_tabbed_stack_title_items_match_rendered_title_widths() {
        let mut app = App::new(AppConfig::default(), None);
        let nested = {
            let ws = app.workspaces.active_workspace_mut();
            let first = ws.insert_tab(PaneRecord::new(PaneId(1), None, "one")).unwrap();
            let second =
                ws.split_pane(first, PaneRecord::new(PaneId(2), None, "two"), Orient::Horizontal).unwrap();
            let split = ws.node(ws.leaf_container(second).unwrap()).unwrap().parent.unwrap();
            assert!(ws.set_layout(split, LayoutKind::Tabbed));
            split
        };

        let _ = render_lines(&mut app, 100, 30);
        assert_eq!(app.layout.stack_titles.len(), 1, "根 Tabbed 不重复画标题条");
        let (title_rect, titles, active) = &app.layout.stack_titles[0];
        assert_eq!((titles.as_slice(), *active), (&["one".to_string(), "two".to_string()][..], 0));
        let items = app.layout.stack_title_items.clone();
        assert_eq!(items.len(), 2);
        for (index, (rect, container, item_index)) in items.iter().enumerate() {
            assert_eq!(*container, nested);
            assert_eq!(*item_index, index);
            assert_eq!(rect.y, title_rect.y);
            assert_eq!(rect.height, 1);
            assert_eq!(
                rect.width,
                UnicodeWidthStr::width(stack_title_label(index, &titles[index]).as_str()) as u16
            );
        }
        assert_eq!(items[0].0.x, title_rect.x);
        assert_eq!(items[1].0.x, items[0].0.x + items[0].0.width);
    }
}
