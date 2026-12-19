//! 基于 `alacritty_terminal` 的终端模拟与渲染。
//!
//! 远端字节 → `vte::ansi::Processor` → `alacritty_terminal::Term` → 单元格/样式 →
//! ratatui `Buffer`。
//!
//! 渲染默认每帧整屏输出当前可见区域（ratatui 每帧缓冲区会被清空，不能只画脏行）；
//! `Term::damage()` 仍作为库 API 暴露并每帧清空，调用方也可显式传 `rows` 做局部重绘。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::{Dimensions, Grid, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionRange, SelectionType};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::{Config, Term, TermDamage, TermMode};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};

use crate::search::{SearchHighlight, SearchState};
use crate::url::ViewportUrl;

/// 终端响铃监听器（R12）。
///
/// 在 `alacritty_terminal::event::EventListener` 的 `send_event(Event::Bell)` 中置位
/// 每会话独立的 `Arc<AtomicBool>`；不发声，由 App 每帧消费并更新状态栏。
#[derive(Debug, Clone)]
pub struct BellListener {
    pub flag: Arc<AtomicBool>,
}

impl BellListener {
    /// 使用给定共享标志创建监听器。
    pub fn new(flag: Arc<AtomicBool>) -> Self {
        Self { flag }
    }

    /// 创建一对（监听器，标志）。
    pub fn new_flag() -> (Self, Arc<AtomicBool>) {
        let flag = Arc::new(AtomicBool::new(false));
        (Self { flag: flag.clone() }, flag)
    }

    /// 共享标志。
    pub fn flag(&self) -> Arc<AtomicBool> {
        self.flag.clone()
    }

    /// 读取并清除置位（消费）。
    pub fn take(&self) -> bool {
        self.flag.swap(false, Ordering::SeqCst)
    }
}

impl EventListener for BellListener {
    fn send_event(&self, event: Event) {
        if matches!(event, Event::Bell) {
            self.flag.store(true, Ordering::SeqCst);
        }
    }
}

/// 简单的尺寸实现。
#[derive(Debug, Clone, Copy)]
pub struct TermSize {
    pub columns: usize,
    pub screen_lines: usize,
}

impl Dimensions for TermSize {
    fn total_lines(&self) -> usize {
        self.screen_lines
    }
    fn screen_lines(&self) -> usize {
        self.screen_lines
    }
    fn columns(&self) -> usize {
        self.columns
    }
}

/// 光标形状。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorShape {
    Block,
    Bar,
    Underline,
    Hidden,
}

/// 渲染结果里需要交给 UI 的信息。
#[derive(Debug, Clone, Copy)]
pub struct RenderInfo {
    /// 光标所在行（视口内，0 为顶部）。
    pub cursor_row: usize,
    /// 光标所在列。
    pub cursor_col: usize,
    /// 光标形状。
    pub cursor_shape: CursorShape,
    /// 是否处于备用屏幕（alt screen）。
    pub alt_screen: bool,
}

impl std::fmt::Debug for TerminalState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TerminalState").field("cols", &self.cols).field("rows", &self.rows).finish()
    }
}

/// 终端状态。
pub struct TerminalState {
    term: Term<BellListener>,
    processor: vte::ansi::Processor,
    cols: u16,
    rows: u16,
    /// 每会话独立的响铃标志（由 [`BellListener`] 置位，App 消费）。
    bell_flag: Arc<AtomicBool>,
    /// 鼠标拖选的起点（网格坐标）。
    selection_anchor: Option<Point>,
    /// 是否已经收到过远端输出（用于空终端时显示状态占位文字）。
    received_output: bool,
}

impl TerminalState {
    /// 新建一个终端。
    pub fn new(cols: u16, rows: u16) -> Self {
        let cols = cols.max(2);
        let rows = rows.max(1);
        let config = Config { scrolling_history: 10000, ..Config::default() };
        let (listener, bell_flag) = BellListener::new_flag();
        let term =
            Term::new(config, &TermSize { columns: cols as usize, screen_lines: rows as usize }, listener);
        Self {
            term,
            processor: vte::ansi::Processor::new(),
            cols,
            rows,
            bell_flag,
            selection_anchor: None,
            received_output: false,
        }
    }

    /// 共享响铃标志（每会话独立）。
    pub fn bell_flag(&self) -> Arc<AtomicBool> {
        self.bell_flag.clone()
    }

    /// 响铃标志当前是否置位（不清除）。
    pub fn bell_pending(&self) -> bool {
        self.bell_flag.load(Ordering::SeqCst)
    }

    /// 消费并清除响铃标志（返回本次是否响过铃）。
    pub fn take_bell(&self) -> bool {
        self.bell_flag.swap(false, Ordering::SeqCst)
    }

    /// [`Self::take_bell`] 的别名。
    pub fn consume_bell(&self) -> bool {
        self.take_bell()
    }

    /// 当前终端模式。
    pub fn mode(&self) -> TermMode {
        *self.term.mode()
    }

    /// 访问底层网格（供回滚搜索 / URL 识别扫描使用）。
    pub fn grid(&self) -> &Grid<Cell> {
        self.term.grid()
    }

    /// 列数。
    pub fn columns(&self) -> usize {
        self.cols as usize
    }

    /// 行数。
    pub fn rows(&self) -> usize {
        self.rows as usize
    }

    /// 当前尺寸。
    pub fn size(&self) -> (u16, u16) {
        (self.cols, self.rows)
    }

    /// 是否还没有收到任何远端输出（用于连接中 / 失败时的占位显示）。
    pub fn is_empty(&self) -> bool {
        !self.received_output
    }

    /// 把远端字节喂进终端。
    pub fn feed(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        self.received_output = true;
        self.processor.advance(&mut self.term, bytes);
    }

    /// 调整终端尺寸。
    pub fn resize(&mut self, cols: u16, rows: u16) {
        let cols = cols.max(2);
        let rows = rows.max(1);
        if cols == self.cols && rows == self.rows {
            return;
        }
        self.cols = cols;
        self.rows = rows;
        self.term.resize(TermSize { columns: cols as usize, screen_lines: rows as usize });
    }

    /// 是否处于备用屏幕。
    pub fn alt_screen(&self) -> bool {
        self.term.mode().contains(TermMode::ALT_SCREEN)
    }

    /// 回滚 / 前滚显示。
    ///
    /// `delta > 0` 向历史顶部滚动，`delta < 0` 向最新输出滚动（与
    /// alacritty_terminal 的 `Scroll::Delta` 方向一致）。
    pub fn scroll_display(&mut self, delta: i32) {
        if delta != 0 {
            self.term.scroll_display(Scroll::Delta(delta));
        }
    }

    /// 当前显示偏移（0 表示在最新位置）。
    pub fn display_offset(&self) -> usize {
        self.term.grid().display_offset()
    }

    /// 视口坐标 → 网格坐标。
    ///
    /// `row` 从视口顶部（0）开始计数，`col` 从 0 开始。
    pub fn viewport_point(&self, col: u16, row: u16) -> Point {
        let offset = self.display_offset() as i32;
        Point::new(Line(row as i32 - offset), Column(col as usize))
    }

    /// 开始一次鼠标拖选。
    pub fn start_selection(&mut self, col: u16, row: u16) {
        let point = self.viewport_point(col, row);
        self.selection_anchor = Some(point);
        self.apply_selection(point, point);
    }

    /// 更新鼠标拖选的终点。
    pub fn update_selection(&mut self, col: u16, row: u16) {
        let Some(anchor) = self.selection_anchor else {
            return;
        };
        let point = self.viewport_point(col, row);
        self.apply_selection(anchor, point);
    }

    /// 结束鼠标拖选（保留选区内容）。
    pub fn end_selection(&mut self) {
        self.selection_anchor = None;
    }

    /// 清除选区。
    pub fn clear_selection(&mut self) {
        self.selection_anchor = None;
        self.term.selection = None;
    }

    /// 视口单元格所在的“词”范围（闭区间列，按显示列计）。
    ///
    /// 词边界：Unicode 字母/数字（含中文）以及 `_ . / : - ~ @` 连续字符。
    /// 空白、标点（上述集合除外）和其它符号均视为分隔符；宽字符按其显示列命中。
    pub fn word_selection_at(&self, col: u16, row: u16) -> Option<(u16, u16)> {
        if row >= self.rows || col >= self.cols {
            return None;
        }
        let offset = self.display_offset() as i32;
        let grid = self.term.grid();
        let line_idx = Line(row as i32 - offset);
        if line_idx.0 >= grid.total_lines() as i32 || line_idx.0 < -(grid.history_size() as i32) {
            return None;
        }
        let grid_row = &grid[line_idx];
        let max_cols = self.columns().min(grid.columns());
        let mut chars: Vec<(char, u16, u16)> = Vec::new();
        for c in 0..max_cols {
            let cell = &grid_row[Column(c)];
            if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                continue;
            }
            let ch = if cell.c == '\0' || cell.c.is_control() { ' ' } else { cell.c };
            let width = if cell.flags.contains(Flags::WIDE_CHAR) { 2 } else { 1 };
            let start = c as u16;
            let end = (c + width).min(max_cols) as u16;
            chars.push((ch, start, end));
        }
        let click_idx = chars.iter().position(|(_, start, end)| col >= *start && col < *end)?;
        if !is_word_char(chars[click_idx].0) {
            return None;
        }
        let mut first = click_idx;
        while first > 0 && is_word_char(chars[first - 1].0) {
            first -= 1;
        }
        let mut last = click_idx;
        while last + 1 < chars.len() && is_word_char(chars[last + 1].0) {
            last += 1;
        }
        Some((chars[first].1, chars[last].2.saturating_sub(1)))
    }

    /// 选中视口单元格所在的词；非词字符会清除旧选区并返回 `false`。
    pub fn select_word_at(&mut self, col: u16, row: u16) -> bool {
        let Some((start, end)) = self.word_selection_at(col, row) else {
            self.clear_selection();
            return false;
        };
        self.start_selection(start, row);
        self.update_selection(end, row);
        self.end_selection();
        true
    }

    /// 当前选区覆盖的网格范围（用于高亮绘制）。
    pub fn selection_range(&self) -> Option<SelectionRange> {
        self.term.selection.as_ref().and_then(|s| s.to_range(&self.term))
    }

    /// 当前选区的文本内容。
    pub fn selection_text(&self) -> Option<String> {
        self.term.selection_to_string()
    }

    /// 根据锚点与终点构造选区。
    ///
    /// 始终按“左上 → 右下”排序，因此无论拖动方向如何，选区都包含首尾单元格。
    fn apply_selection(&mut self, anchor: Point, current: Point) {
        let (start, end) = if anchor <= current { (anchor, current) } else { (current, anchor) };
        let mut selection = Selection::new(SelectionType::Simple, start, Side::Left);
        selection.update(end, Side::Right);
        self.term.selection = Some(selection);
    }

    /// 是否处于回滚状态。
    pub fn is_scrolled_back(&self) -> bool {
        self.display_offset() > 0
    }

    /// 回到最新位置。
    pub fn scroll_to_bottom(&mut self) {
        if self.display_offset() > 0 {
            self.term.scroll_display(Scroll::Bottom);
        }
    }

    /// 可见区域每一行的文本（用于密码提示检测等）。
    pub fn visible_lines(&self) -> Vec<String> {
        let offset = self.display_offset() as i32;
        let mut out = Vec::with_capacity(self.rows as usize);
        for row in 0..self.rows as i32 {
            out.push(self.row_text(row, offset));
        }
        out
    }

    /// 取最后 `max_lines` 行纯文本（含回滚历史，去 ANSI/样式与尾随空白）。
    ///
    /// 仅用于工作区回滚文本持久化；不修改终端状态，也不注入终端网格。
    pub fn plain_text_tail(&self, max_lines: usize) -> Vec<String> {
        if max_lines == 0 {
            return Vec::new();
        }
        let grid = self.term.grid();
        let top = -(grid.history_size() as i32);
        let bottom = grid.screen_lines() as i32;
        let cols = self.columns().min(grid.columns());
        let mut lines = Vec::new();
        for line_idx in top..bottom {
            let grid_row = &grid[Line(line_idx)];
            let mut text = String::new();
            for col in 0..cols {
                let cell = &grid_row[Column(col)];
                if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                    continue;
                }
                let ch = if cell.c == '\0' || cell.c.is_control() { ' ' } else { cell.c };
                text.push(ch);
            }
            lines.push(text.trim_end().to_string());
        }
        while lines.last().is_some_and(|line| line.is_empty()) {
            lines.pop();
        }
        if lines.len() > max_lines {
            lines.drain(0..lines.len() - max_lines);
        }
        lines
    }

    /// 当前视口中识别到的全部 URL（含行/列范围，可能包含重复 URL 的多个位置）。
    pub fn visible_urls(&self) -> Vec<ViewportUrl> {
        let offset = self.display_offset() as i32;
        let grid = self.term.grid();
        let grid_cols = self.columns().min(grid.columns());
        let mut out = Vec::new();
        for row in 0..self.rows {
            let line_idx = Line(row as i32 - offset);
            if line_idx.0 >= grid.total_lines() as i32 || line_idx.0 < -(grid.history_size() as i32) {
                continue;
            }
            let grid_row = &grid[line_idx];
            let mut text = String::new();
            let mut col_map: Vec<(u16, u16)> = Vec::new();
            for col in 0..grid_cols {
                let cell = &grid_row[Column(col)];
                if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                    continue;
                }
                let ch = if cell.c == '\0' { ' ' } else { cell.c };
                let ch = if ch.is_control() { ' ' } else { ch };
                let width = if cell.flags.contains(Flags::WIDE_CHAR)
                    || (col + 1 < grid_cols
                        && grid_row[Column(col + 1)].flags.contains(Flags::WIDE_CHAR_SPACER))
                {
                    2
                } else {
                    1
                };
                text.push(ch);
                col_map.push((col as u16, (col + width).min(grid_cols) as u16));
            }
            // 去掉行尾空白（保持字符 → 列映射不变）。
            while text.ends_with(' ') {
                text.pop();
                col_map.pop();
            }
            if text.is_empty() {
                continue;
            }
            for span in crate::url::find_url_spans(&text) {
                if span.start >= col_map.len() || span.end == 0 || span.end > col_map.len() {
                    continue;
                }
                let col_start = col_map[span.start].0;
                let col_end = col_map[span.end - 1].1;
                out.push(ViewportUrl { row, col_start, col_end, url: span.url });
            }
        }
        out
    }

    /// 最后一行非空文本（从下往上找）。
    pub fn last_non_empty_line(&self) -> Option<String> {
        self.visible_lines()
            .into_iter()
            .rev()
            .find(|l| !l.trim().is_empty())
            .map(|l| l.trim_end().to_string())
    }

    /// 指定视口行的文本。
    fn row_text(&self, row: i32, offset: i32) -> String {
        let line_idx = Line(row - offset);
        let grid = self.term.grid();
        let grid_line = line_idx.0;
        if grid_line >= grid.total_lines() as i32 || grid_line < -(grid.history_size() as i32) {
            return String::new();
        }
        let grid_row = &grid[line_idx];
        let mut s = String::new();
        for col in 0..(self.cols as usize).min(grid.columns()) {
            let cell = &grid_row[Column(col)];
            if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                continue;
            }
            s.push(cell.c);
        }
        s.trim_end().to_string()
    }

    /// 光标信息（视口内坐标 + 形状）。
    pub fn cursor_info(&self) -> (usize, usize, CursorShape) {
        let content = self.term.renderable_content();
        let offset = self.display_offset() as i32;
        let row = (content.cursor.point.line.0 + offset).max(0) as usize;
        let col = content.cursor.point.column.0;
        let shape = match content.cursor.shape {
            alacritty_terminal::vte::ansi::CursorShape::Block => CursorShape::Block,
            alacritty_terminal::vte::ansi::CursorShape::Beam => CursorShape::Bar,
            alacritty_terminal::vte::ansi::CursorShape::Underline => CursorShape::Underline,
            alacritty_terminal::vte::ansi::CursorShape::Hidden => CursorShape::Hidden,
            alacritty_terminal::vte::ansi::CursorShape::HollowBlock => CursorShape::Block,
        };
        (row, col, shape)
    }

    /// 收集需要重绘的行。
    ///
    /// 返回 `None` 表示整屏都需要重绘。
    pub fn damaged_rows(&mut self) -> Option<Vec<usize>> {
        let damage = self.term.damage();
        match damage {
            TermDamage::Full => None,
            TermDamage::Partial(iter) => {
                let mut rows = Vec::new();
                for bounds in iter {
                    if bounds.is_damaged() {
                        rows.push(bounds.line);
                    }
                }
                Some(rows)
            }
        }
    }

    /// 标记伤害信息已处理。
    pub fn reset_damage(&mut self) {
        self.term.reset_damage();
    }

    /// 把终端内容画进 ratatui 的 buffer。
    ///
    /// `rows` 为 `None` 时整屏重绘（TUI 每帧都用此模式）；否则只重绘给定行。
    ///
    /// 注意：`rows = Some(..)` 只适合调用方自己维护持久化后备缓冲的场景；若 `buf`
    /// 是新清空的缓冲区，只画部分行会丢失其余内容。
    pub fn render(&self, buf: &mut Buffer, area: Rect, rows: Option<&[usize]>) -> RenderInfo {
        self.render_with_search(buf, area, rows, None)
    }

    /// 渲染终端，并叠加回滚搜索高亮（匹配项黄色背景；当前匹配额外反色 + 粗体）。
    pub fn render_with_search(
        &self,
        buf: &mut Buffer,
        area: Rect,
        rows: Option<&[usize]>,
        search: Option<&SearchState>,
    ) -> RenderInfo {
        let offset = self.display_offset() as i32;
        let grid = self.term.grid();
        let content = self.term.renderable_content();
        let cursor = content.cursor;
        let cursor_row = (cursor.point.line.0 + offset).max(0) as usize;
        let cursor_col = cursor.point.column.0;
        // 选区高亮（没有选区时为 None）。
        let selection = self.selection_range();

        for row in 0..area.height as usize {
            if let Some(rows) = rows {
                if !rows.contains(&row) {
                    continue;
                }
            }
            let line_idx = Line(row as i32 - offset);
            if line_idx.0 >= grid.total_lines() as i32 || line_idx.0 < -(grid.history_size() as i32) {
                continue;
            }
            let grid_row = &grid[line_idx];
            // 以网格的实际列数为上限，避免尺寸不同步时越界。
            let grid_cols = grid.columns();
            for col in 0..(area.width as usize).min(grid_cols) {
                let x = area.x + col as u16;
                let y = area.y + row as u16;
                let cell = &grid_row[Column(col)];

                let search_hl = search.and_then(|s| s.highlight_at(line_idx, col));

                // 宽字符的占位格：留空，由前一个格子里的宽字符占据两列。
                if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                    buf[(x, y)].reset();
                    if let Some(kind) = search_hl {
                        buf[(x, y)].set_style(search_highlight_style(kind));
                    }
                    continue;
                }

                let mut style = Style::default().fg(color_to_ratatui(cell.fg)).bg(color_to_ratatui(cell.bg));
                let flags = cell.flags;
                if flags.contains(Flags::INVERSE) {
                    let fg = color_to_ratatui(cell.fg);
                    let bg = color_to_ratatui(cell.bg);
                    style = style.fg(bg).bg(fg);
                }
                if flags.contains(Flags::BOLD) || flags.contains(Flags::BOLD_ITALIC) {
                    style = style.add_modifier(Modifier::BOLD);
                }
                if flags.contains(Flags::ITALIC) || flags.contains(Flags::BOLD_ITALIC) {
                    style = style.add_modifier(Modifier::ITALIC);
                }
                if flags.contains(Flags::UNDERLINE)
                    || flags.contains(Flags::DOUBLE_UNDERLINE)
                    || flags.contains(Flags::UNDERCURL)
                    || flags.contains(Flags::DOTTED_UNDERLINE)
                    || flags.contains(Flags::DASHED_UNDERLINE)
                {
                    style = style.add_modifier(Modifier::UNDERLINED);
                }
                if flags.contains(Flags::DIM) || flags.contains(Flags::DIM_BOLD) {
                    style = style.add_modifier(Modifier::DIM);
                }
                if flags.contains(Flags::HIDDEN) {
                    style = style.add_modifier(Modifier::HIDDEN);
                }
                if flags.contains(Flags::STRIKEOUT) {
                    style = style.add_modifier(Modifier::CROSSED_OUT);
                }

                // 选区高亮：反色显示被选中的单元格。
                if let Some(sel) = &selection {
                    if sel.contains(Point::new(line_idx, Column(col))) {
                        style = style.add_modifier(Modifier::REVERSED);
                    }
                }

                // 回滚搜索高亮覆盖原样式（普通匹配黄底黑字；当前匹配额外反色 + 粗体）。
                if let Some(kind) = search_hl {
                    style = search_highlight_style(kind);
                }

                let ch = if cell.c == '\0' { ' ' } else { cell.c };
                buf[(x, y)].set_symbol(&ch.to_string());
                buf[(x, y)].set_style(style);
            }
        }

        let shape = match cursor.shape {
            alacritty_terminal::vte::ansi::CursorShape::Block => CursorShape::Block,
            alacritty_terminal::vte::ansi::CursorShape::Beam => CursorShape::Bar,
            alacritty_terminal::vte::ansi::CursorShape::Underline => CursorShape::Underline,
            alacritty_terminal::vte::ansi::CursorShape::Hidden => CursorShape::Hidden,
            alacritty_terminal::vte::ansi::CursorShape::HollowBlock => CursorShape::Block,
        };

        RenderInfo {
            cursor_row,
            cursor_col,
            cursor_shape: shape,
            alt_screen: content.mode.contains(TermMode::ALT_SCREEN),
        }
    }
}

/// 双击选词的词字符集合：Unicode 字母/数字（含中文）+ 常见路径/URL 符号。
fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || matches!(ch, '_' | '.' | '/' | ':' | '-' | '~' | '@')
}

/// 搜索高亮样式：普通匹配黄底黑字；当前匹配额外反色 + 粗体以示区别。
pub fn search_highlight_style(kind: SearchHighlight) -> Style {
    let base = Style::default().bg(Color::Yellow).fg(Color::Black);
    match kind {
        SearchHighlight::Match => base,
        SearchHighlight::Current => base.add_modifier(Modifier::REVERSED | Modifier::BOLD),
    }
}

/// alacritty 颜色 → ratatui 颜色。
pub fn color_to_ratatui(color: alacritty_terminal::vte::ansi::Color) -> Color {
    use alacritty_terminal::vte::ansi::Color as AColor;
    match color {
        AColor::Named(nc) => named_to_ratatui(nc),
        AColor::Indexed(i) => {
            if i < 16 {
                named_to_ratatui(named_from_index(i))
            } else {
                Color::Indexed(i)
            }
        }
        AColor::Spec(rgb) => Color::Rgb(rgb.r, rgb.g, rgb.b),
    }
}

fn named_from_index(i: u8) -> alacritty_terminal::vte::ansi::NamedColor {
    use alacritty_terminal::vte::ansi::NamedColor;
    match i {
        0 => NamedColor::Black,
        1 => NamedColor::Red,
        2 => NamedColor::Green,
        3 => NamedColor::Yellow,
        4 => NamedColor::Blue,
        5 => NamedColor::Magenta,
        6 => NamedColor::Cyan,
        7 => NamedColor::White,
        8 => NamedColor::BrightBlack,
        9 => NamedColor::BrightRed,
        10 => NamedColor::BrightGreen,
        11 => NamedColor::BrightYellow,
        12 => NamedColor::BrightBlue,
        13 => NamedColor::BrightMagenta,
        14 => NamedColor::BrightCyan,
        _ => NamedColor::BrightWhite,
    }
}

fn named_to_ratatui(nc: alacritty_terminal::vte::ansi::NamedColor) -> Color {
    use alacritty_terminal::vte::ansi::NamedColor;
    match nc {
        NamedColor::Black => Color::Black,
        NamedColor::Red => Color::Red,
        NamedColor::Green => Color::Green,
        NamedColor::Yellow => Color::Yellow,
        NamedColor::Blue => Color::Blue,
        NamedColor::Magenta => Color::Magenta,
        NamedColor::Cyan => Color::Cyan,
        NamedColor::White => Color::Gray,
        NamedColor::BrightBlack => Color::DarkGray,
        NamedColor::BrightRed => Color::LightRed,
        NamedColor::BrightGreen => Color::LightGreen,
        NamedColor::BrightYellow => Color::LightYellow,
        NamedColor::BrightBlue => Color::LightBlue,
        NamedColor::BrightMagenta => Color::LightMagenta,
        NamedColor::BrightCyan => Color::LightCyan,
        NamedColor::BrightWhite => Color::White,
        // 前景/背景/光标以及 dim 变体：使用最接近的常规颜色。
        NamedColor::Foreground | NamedColor::Background | NamedColor::Cursor => Color::Reset,
        NamedColor::DimBlack => Color::Black,
        NamedColor::DimRed => Color::Red,
        NamedColor::DimGreen => Color::Green,
        NamedColor::DimYellow => Color::Yellow,
        NamedColor::DimBlue => Color::Blue,
        NamedColor::DimMagenta => Color::Magenta,
        NamedColor::DimCyan => Color::Cyan,
        NamedColor::DimWhite => Color::Gray,
        NamedColor::BrightForeground | NamedColor::DimForeground => Color::Reset,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_plain_text() {
        let mut t = TerminalState::new(20, 3);
        t.feed(b"hello world");
        let mut buf = Buffer::empty(Rect::new(0, 0, 20, 3));
        let info = t.render(&mut buf, Rect::new(0, 0, 20, 3), None);
        assert_eq!(buf[(0, 0)].symbol(), "h");
        assert_eq!(buf[(4, 0)].symbol(), "o");
        assert_eq!(info.cursor_row, 0);
        assert_eq!(info.cursor_col, 11);
    }

    #[test]
    fn renders_utf8_and_wide_chars() {
        let mut t = TerminalState::new(20, 3);
        t.feed("中文abc".as_bytes());
        let mut buf = Buffer::empty(Rect::new(0, 0, 20, 3));
        t.render(&mut buf, Rect::new(0, 0, 20, 3), None);
        assert_eq!(buf[(0, 0)].symbol(), "中");
        // 宽字符占位格必须为空。
        assert_eq!(buf[(1, 0)].symbol(), " ");
        // 宽字符后面紧跟的 ASCII 应落在第 4 列。
        assert_eq!(buf[(4, 0)].symbol(), "a");
    }

    #[test]
    fn applies_bold_and_colors() {
        let mut t = TerminalState::new(20, 3);
        t.feed(b"\x1b[1;31mX\x1b[0m");
        let mut buf = Buffer::empty(Rect::new(0, 0, 20, 3));
        t.render(&mut buf, Rect::new(0, 0, 20, 3), None);
        let cell = &buf[(0, 0)];
        assert_eq!(cell.symbol(), "X");
        assert!(cell.modifier.contains(Modifier::BOLD));
        assert_eq!(cell.fg, Color::Red);
    }

    #[test]
    fn inverse_swaps_colors() {
        let mut t = TerminalState::new(10, 2);
        t.feed(b"\x1b[31;44;7mA");
        let mut buf = Buffer::empty(Rect::new(0, 0, 10, 2));
        t.render(&mut buf, Rect::new(0, 0, 10, 2), None);
        let cell = &buf[(0, 0)];
        // 反色：前景与背景互换。
        assert_eq!(cell.fg, Color::Blue);
        assert_eq!(cell.bg, Color::Red);
    }

    #[test]
    fn plain_text_tail_contains_history_without_ansi_and_limits_lines() {
        let mut t = TerminalState::new(20, 4);
        t.feed(b"line1\r\nline2\r\n\x1b[31mline3\x1b[0m\r\nline4\r\nline5\r\n");
        let tail = t.plain_text_tail(3);
        assert_eq!(tail, vec!["line3", "line4", "line5"]);
        assert!(tail.iter().all(|l| !l.contains('\u{1b}')));
        assert!(t.plain_text_tail(0).is_empty());
    }

    #[test]
    fn renderer_preserves_16_256_and_24bit_colors() {
        let mut t = TerminalState::new(10, 2);
        t.feed(b"\x1b[31mA\x1b[38;5;123mB\x1b[38;2;10;20;30mC");
        let mut buf = Buffer::empty(Rect::new(0, 0, 10, 2));
        t.render(&mut buf, Rect::new(0, 0, 10, 2), None);
        assert_eq!(buf[(0, 0)].fg, Color::Red, "16 色应渲染为命名色");
        assert_eq!(buf[(1, 0)].fg, Color::Indexed(123), "256 色索引应保留");
        assert_eq!(buf[(2, 0)].fg, Color::Rgb(10, 20, 30), "24-bit 真彩应保留");
    }

    #[test]
    fn alt_screen_is_tracked() {
        let mut t = TerminalState::new(10, 2);
        assert!(!t.alt_screen());
        t.feed(b"\x1b[?1049h");
        assert!(t.alt_screen());
        t.feed(b"\x1b[?1049l");
        assert!(!t.alt_screen());
    }

    #[test]
    fn application_cursor_mode_is_visible() {
        let mut t = TerminalState::new(10, 2);
        t.feed(b"\x1b[?1h");
        assert!(t.mode().contains(TermMode::APP_CURSOR));
        t.feed(b"\x1b[?1l");
        assert!(!t.mode().contains(TermMode::APP_CURSOR));
    }

    #[test]
    fn resize_changes_geometry() {
        let mut t = TerminalState::new(20, 5);
        t.resize(40, 10);
        assert_eq!(t.size(), (40, 10));
        let mut buf = Buffer::empty(Rect::new(0, 0, 40, 10));
        t.render(&mut buf, Rect::new(0, 0, 40, 10), None);
    }

    #[test]
    fn visible_lines_reflect_content() {
        let mut t = TerminalState::new(30, 4);
        t.feed(b"first\r\nsecond\r\n");
        let lines = t.visible_lines();
        assert_eq!(lines[0], "first");
        assert_eq!(lines[1], "second");
    }

    #[test]
    fn last_non_empty_line_finds_prompt() {
        let mut t = TerminalState::new(40, 4);
        t.feed(b"login\r\nPassword: ");
        assert_eq!(t.last_non_empty_line().unwrap(), "Password:");
    }

    #[test]
    fn damage_tracks_dirty_rows() {
        let mut t = TerminalState::new(20, 5);
        t.feed(b"hello");
        // 首帧全量损坏。
        assert!(t.damaged_rows().is_none());
        t.reset_damage();
        // 在第 1 行写入内容 → 只有第 1 行（以及光标所在行）被标记为脏行。
        t.feed(b"\r\nworld");
        let rows = t.damaged_rows().unwrap();
        assert!(rows.contains(&1), "rows={rows:?}");
        assert!(!rows.contains(&4), "rows={rows:?}");
    }

    #[test]
    fn scroll_display_moves_viewport() {
        let mut t = TerminalState::new(20, 3);
        for i in 0..10 {
            t.feed(format!("line{i}\r\n").as_bytes());
        }
        assert_eq!(t.display_offset(), 0);
        t.scroll_display(3);
        assert!(t.is_scrolled_back());
        assert!(t.visible_lines().iter().any(|l| l.contains("line5")));
        // 负增量应向前滚动回最新输出方向（修复负值被反向处理的问题）。
        t.scroll_display(-2);
        assert_eq!(t.display_offset(), 1);
        t.scroll_to_bottom();
        assert!(!t.is_scrolled_back());
    }

    // ---- 鼠标选区 -----------------------------------------------------

    #[test]
    fn selection_text_is_extracted() {
        let mut t = TerminalState::new(20, 3);
        t.feed(b"hello world");
        t.start_selection(0, 0);
        t.update_selection(4, 0);
        t.end_selection();
        assert_eq!(t.selection_text().as_deref(), Some("hello"));
    }

    #[test]
    fn selection_is_independent_of_drag_direction() {
        let mut t = TerminalState::new(20, 3);
        t.feed(b"hello world");
        // 从右往左拖。
        t.start_selection(4, 0);
        t.update_selection(0, 0);
        assert_eq!(t.selection_text().as_deref(), Some("hello"));
    }

    #[test]
    fn selection_covers_multiple_lines() {
        let mut t = TerminalState::new(20, 3);
        t.feed(b"first\r\nsecond\r\n");
        t.start_selection(0, 0);
        t.update_selection(5, 1);
        let text = t.selection_text().expect("应该有选中文本");
        assert!(text.starts_with("first"), "{text:?}");
        assert!(text.ends_with("second"), "{text:?}");
    }

    #[test]
    fn selection_highlight_is_rendered() {
        let mut t = TerminalState::new(20, 3);
        t.feed(b"hello");
        t.start_selection(0, 0);
        t.update_selection(2, 0);
        let mut buf = Buffer::empty(Rect::new(0, 0, 20, 3));
        t.render(&mut buf, Rect::new(0, 0, 20, 3), None);
        assert!(buf[(0, 0)].modifier.contains(Modifier::REVERSED));
        assert!(buf[(2, 0)].modifier.contains(Modifier::REVERSED));
        assert!(!buf[(3, 0)].modifier.contains(Modifier::REVERSED));
    }

    #[test]
    fn clearing_selection_removes_highlight() {
        let mut t = TerminalState::new(20, 3);
        t.feed(b"hello");
        t.start_selection(0, 0);
        t.update_selection(2, 0);
        t.clear_selection();
        assert!(t.selection_text().is_none());
        let mut buf = Buffer::empty(Rect::new(0, 0, 20, 3));
        t.render(&mut buf, Rect::new(0, 0, 20, 3), None);
        assert!(!buf[(0, 0)].modifier.contains(Modifier::REVERSED));
    }

    #[test]
    fn word_selection_handles_ascii_paths_cjk_whitespace_and_line_end() {
        let mut t = TerminalState::new(80, 3);
        t.feed("hello world/path-1.txt 中文测试\r\n".as_bytes());
        assert_eq!(t.word_selection_at(2, 0), Some((0, 4)));
        assert_eq!(t.word_selection_at(12, 0), Some((6, 21)));
        assert_eq!(t.word_selection_at(24, 0), Some((23, 30)));
        assert_eq!(t.word_selection_at(5, 0), None, "空格不是词");
        assert_eq!(t.word_selection_at(31, 0), None, "行尾空白不是词");

        assert!(t.select_word_at(1, 0));
        assert_eq!(t.selection_text().as_deref(), Some("hello"));
        assert!(t.select_word_at(24, 0));
        assert_eq!(t.selection_text().as_deref(), Some("中文测试"));
        assert!(!t.select_word_at(5, 0));
        assert!(t.selection_text().is_none(), "双击空白应清除旧选区");
    }

    #[test]
    fn word_selection_includes_path_url_symbols_and_underscore() {
        let mut t = TerminalState::new(80, 2);
        t.feed(b"user@host:/tmp/a_b-1~x\r\n");
        assert_eq!(t.word_selection_at(0, 0), Some((0, 21)));
        assert!(t.select_word_at(10, 0));
        assert_eq!(t.selection_text().as_deref(), Some("user@host:/tmp/a_b-1~x"));
        // 标点分隔：`.` 已并入，`,` 不并入。
        let mut t = TerminalState::new(20, 2);
        t.feed(b"one,two\r\n");
        assert_eq!(t.word_selection_at(0, 0), Some((0, 2)));
        assert_eq!(t.word_selection_at(4, 0), Some((4, 6)));
        assert_eq!(t.word_selection_at(3, 0), None);
    }

    #[test]
    fn bracketed_paste_mode_is_tracked() {
        let mut t = TerminalState::new(20, 3);
        assert!(!t.mode().contains(TermMode::BRACKETED_PASTE));
        t.feed(b"\x1b[?2004h");
        assert!(t.mode().contains(TermMode::BRACKETED_PASTE));
    }

    // ---- R12 响铃 -------------------------------------------------------

    #[test]
    fn bell_listener_sets_flag_only_for_bell_event() {
        let flag = Arc::new(AtomicBool::new(false));
        let listener = BellListener::new(flag.clone());
        // 其它事件不置位。
        listener.send_event(Event::Wakeup);
        listener.send_event(Event::Title("x".into()));
        assert!(!flag.load(Ordering::SeqCst));
        listener.send_event(Event::Bell);
        assert!(flag.load(Ordering::SeqCst), "Event::Bell 应置位");
        assert!(listener.take(), "take 应返回并清除");
        assert!(!flag.load(Ordering::SeqCst));
        // 再次置位可重复消费。
        listener.send_event(Event::Bell);
        assert!(listener.take());
        assert!(!listener.take());
    }

    #[test]
    fn terminal_bell_flag_is_set_by_bel_byte_and_consumed() {
        let mut t = TerminalState::new(20, 3);
        assert!(!t.bell_pending());
        t.feed(b"hello\x07world");
        assert!(t.bell_pending(), "收到 BEL 字节后应置位");
        assert!(t.take_bell(), "消费应返回 true");
        assert!(!t.bell_pending(), "消费后应清除");
        assert!(!t.consume_bell(), "已清除时再次消费返回 false");
        // 多次 BEL 合并为一次置位，消费一次清除。
        t.feed(b"\x07\x07");
        assert!(t.consume_bell());
        assert!(!t.consume_bell());
    }

    #[test]
    fn bell_flags_are_independent_per_terminal() {
        let mut a = TerminalState::new(10, 2);
        let mut b = TerminalState::new(10, 2);
        a.feed(b"\x07");
        assert!(a.bell_pending());
        assert!(!b.bell_pending(), "每会话铃标志相互独立");
        b.feed(b"\x07");
        assert!(a.take_bell());
        assert!(b.bell_pending(), "消费 a 不应清除 b");
        assert!(b.take_bell());
    }

    // ---- R11 URL 识别 ---------------------------------------------------

    #[test]
    fn visible_urls_map_wide_char_columns_and_rows() {
        let mut t = TerminalState::new(60, 5);
        t.feed("中 http://a.test 尾巴\r\nhttps://b.test/x\r\n".as_bytes());
        let urls = t.visible_urls();
        assert_eq!(urls.len(), 2, "{urls:?}");
        assert_eq!(urls[0].url, "http://a.test");
        assert_eq!(urls[0].row, 0);
        // “中”占 0、1 列，空格占第 2 列 → URL 从第 3 列开始，长 13 列。
        assert_eq!((urls[0].col_start, urls[0].col_end), (3, 16), "{urls:?}");
        assert_eq!(urls[1].url, "https://b.test/x");
        assert_eq!(urls[1].row, 1);
        assert_eq!((urls[1].col_start, urls[1].col_end), (0, 16));
        assert!(urls[0].contains_cell(3, 0));
        assert!(urls[0].contains_cell(15, 0));
        assert!(!urls[0].contains_cell(16, 0));
    }

    #[test]
    fn visible_urls_only_scans_viewport_and_cleans_trailing_punctuation() {
        let mut t = TerminalState::new(40, 3);
        t.feed(b"(http://first.test/a).\r\n");
        for i in 0..6 {
            t.feed(format!("line{i}\r\n").as_bytes());
        }
        // 第一条 URL 已被滚入历史，不在视口内。
        assert!(t.visible_urls().is_empty(), "{:?}", t.visible_urls());
        t.scroll_display(100);
        let urls = t.visible_urls();
        assert_eq!(urls.len(), 1);
        assert_eq!(urls[0].url, "http://first.test/a");
    }
}
