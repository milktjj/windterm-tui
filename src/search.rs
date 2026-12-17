//! 终端回滚搜索（R6）。
//!
//! 不依赖 `alacritty_terminal` 不存在的 search feature，直接扫描网格：
//! * 扫描全部历史行 + 当前屏幕行；备用屏幕（alt screen）只扫描当前屏幕；
//! * 行坐标使用网格 [`Line`]（历史行为负数）；
//! * 宽字符占位格跳过，列范围映射到真实网格列（含宽字符占两列）；
//! * 不区分大小写的单行子串匹配，同一行内返回全部（不重叠）匹配；
//! * 提供搜索状态（输入 / 导航）、高亮查询与滚动定位纯逻辑。

use alacritty_terminal::grid::{Dimensions, Grid};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::{Cell, Flags};

use crate::term::TerminalState;

/// 一条匹配：网格行、起止列（`col_start..col_end`，结束列不含，单位是网格列）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchMatch {
    pub line: Line,
    pub col_start: usize,
    pub col_end: usize,
}

impl SearchMatch {
    /// 该匹配是否覆盖给定网格列。
    pub fn contains_col(&self, col: usize) -> bool {
        col >= self.col_start && col < self.col_end
    }

    /// 映射到当前视口的行号（0 为视口顶部；可能为负数或在视口之外）。
    pub fn viewport_row(&self, display_offset: usize) -> i32 {
        self.line.0 + display_offset as i32
    }
}

/// 高亮类型：普通匹配 / 当前选中的匹配。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchHighlight {
    Match,
    Current,
}

/// 扫描给定网格的全部行，返回全部匹配（按行从上到下、每行从左到右排序）。
pub fn find_matches(
    grid: &Grid<Cell>,
    screen_lines: usize,
    columns: usize,
    alt_screen: bool,
    query: &str,
) -> Vec<SearchMatch> {
    if query.is_empty() || screen_lines == 0 || columns == 0 {
        return Vec::new();
    }
    let query_lower: Vec<char> = query.chars().flat_map(|c| c.to_lowercase()).collect();
    if query_lower.is_empty() {
        return Vec::new();
    }
    let qlen = query_lower.len();
    let grid_cols = grid.columns().min(columns);
    if grid_cols == 0 {
        return Vec::new();
    }

    // alt screen 只有当前屏幕（没有历史）；普通屏幕扫描全部历史 + 当前屏幕。
    let start_line = if alt_screen { 0i32 } else { -(grid.history_size() as i32) };
    let end_line = screen_lines as i32;
    let mut out = Vec::new();

    for line_idx in start_line..end_line {
        let line = Line(line_idx);
        let row = &grid[line];
        let mut chars: Vec<char> = Vec::with_capacity(grid_cols);
        // 每个文本字符对应的网格列范围 [start, end)。
        let mut cols: Vec<(usize, usize)> = Vec::with_capacity(grid_cols);
        for col in 0..grid_cols {
            let cell = &row[Column(col)];
            if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                continue;
            }
            let mut ch = if cell.c == '\0' { ' ' } else { cell.c };
            if ch.is_control() {
                ch = ' ';
            }
            let width = if cell.flags.contains(Flags::WIDE_CHAR) {
                2
            } else if ch == ' ' {
                1
            } else {
                // 宽字符在没有 WIDE_CHAR 标志时也按占位格推算：若下一格是占位格则宽 2。
                if col + 1 < grid_cols && row[Column(col + 1)].flags.contains(Flags::WIDE_CHAR_SPACER) {
                    2
                } else {
                    1
                }
            };
            let end_col = (col + width).min(columns);
            chars.push(ch);
            cols.push((col, end_col));
        }
        // 去掉行尾空白（保持字符 → 列映射不变）。
        while chars.last().is_some_and(|c| *c == ' ') {
            chars.pop();
            cols.pop();
        }
        if chars.is_empty() {
            continue;
        }

        // 构造小写字符流，并记录每个小写字符对应的原始字符下标（兼容大小写展开）。
        let mut lower: Vec<char> = Vec::new();
        let mut lower_to_orig: Vec<usize> = Vec::new();
        for (i, ch) in chars.iter().enumerate() {
            for lc in ch.to_lowercase() {
                lower.push(lc);
                lower_to_orig.push(i);
            }
        }
        let mut i = 0usize;
        while i + qlen <= lower.len() {
            if lower[i..i + qlen] == query_lower[..] {
                let orig_start = lower_to_orig[i];
                let orig_end = lower_to_orig[i + qlen - 1];
                let col_start = cols[orig_start].0;
                let col_end = cols[orig_end].1;
                if col_end > col_start {
                    out.push(SearchMatch { line, col_start, col_end });
                }
                i += qlen;
            } else {
                i += 1;
            }
        }
    }
    out
}

/// 扫描一个 [`TerminalState`] 的网格。
pub fn search_terminal(term: &TerminalState, query: &str) -> Vec<SearchMatch> {
    let (cols, rows) = term.size();
    find_matches(term.grid(), rows as usize, cols as usize, term.alt_screen(), query)
}

/// 计算使目标网格行进入视口所需的 `scroll_display` 增量。
///
/// 返回正数向历史顶部滚动、负数向最新输出滚动；0 表示已经可见。
pub fn scroll_delta_to_reveal(line: Line, display_offset: usize, rows: usize) -> i32 {
    if rows == 0 {
        return 0;
    }
    let viewport_row = line.0 + display_offset as i32;
    if viewport_row < 0 {
        -viewport_row
    } else if viewport_row >= rows as i32 {
        -(viewport_row - (rows as i32 - 1))
    } else {
        0
    }
}

/// 搜索界面状态（输入态 / 导航态、查询编辑、匹配列表与当前匹配）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchState {
    /// 搜索栏是否打开（输入或导航）。
    pub active: bool,
    /// 是否处于输入态（`true`）还是导航态（`false`，Enter 之后）。
    pub editing: bool,
    /// 查询词（单行）。
    pub query: String,
    /// 光标位置（按字符计）。
    pub cursor: usize,
    /// 当前匹配列表（从上到下、行内从左到右）。
    pub matches: Vec<SearchMatch>,
    /// 当前匹配下标。
    pub current: Option<usize>,
}

impl SearchState {
    /// 字符数。
    pub fn char_len(&self) -> usize {
        self.query.chars().count()
    }

    /// 光标对应的字节偏移。
    pub fn cursor_byte(&self) -> usize {
        self.query.char_indices().nth(self.cursor).map(|(i, _)| i).unwrap_or(self.query.len())
    }

    /// 打开搜索栏并重置状态。
    pub fn open(&mut self) {
        self.active = true;
        self.editing = true;
        self.query.clear();
        self.cursor = 0;
        self.matches.clear();
        self.current = None;
    }

    /// 退出搜索并清除高亮状态（不修改终端滚动位置）。
    pub fn close(&mut self) {
        self.active = false;
        self.editing = false;
        self.query.clear();
        self.cursor = 0;
        self.matches.clear();
        self.current = None;
    }

    /// 在光标处插入字符。
    pub fn insert_char(&mut self, c: char) {
        let idx = self.cursor_byte();
        self.query.insert(idx, c);
        self.cursor += 1;
    }

    /// 删除光标前一个字符。
    pub fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let prev = self.cursor - 1;
        let start = self.query.char_indices().nth(prev).map(|(i, _)| i).unwrap_or(0);
        let end = self.cursor_byte();
        self.query.replace_range(start..end, "");
        self.cursor = prev;
    }

    /// 删除光标处字符。
    pub fn delete(&mut self) {
        if self.cursor >= self.char_len() {
            return;
        }
        let start = self.cursor_byte();
        let end = self.query.char_indices().nth(self.cursor + 1).map(|(i, _)| i).unwrap_or(self.query.len());
        self.query.replace_range(start..end, "");
    }

    pub fn move_left(&mut self) {
        if self.cursor > 0 {
            self.cursor -= 1;
        }
    }

    pub fn move_right(&mut self) {
        if self.cursor < self.char_len() {
            self.cursor += 1;
        }
    }

    pub fn move_home(&mut self) {
        self.cursor = 0;
    }

    pub fn move_end(&mut self) {
        self.cursor = self.char_len();
    }

    /// 清空查询词并重置光标。
    pub fn clear(&mut self) {
        self.query.clear();
        self.cursor = 0;
    }

    /// 更新匹配列表并选中最后一个（最靠底部 / 最新）匹配。
    pub fn set_matches_bottom_most(&mut self, matches: Vec<SearchMatch>) {
        self.current = matches.len().checked_sub(1);
        self.matches = matches;
    }

    /// 当前匹配。
    pub fn current_match(&self) -> Option<SearchMatch> {
        self.current.and_then(|i| self.matches.get(i)).copied()
    }

    /// 循环到下一个匹配（向下 / 更新方向，末尾回绕）。
    pub fn next_match(&mut self) -> Option<SearchMatch> {
        if self.matches.is_empty() {
            self.current = None;
            return None;
        }
        let next = match self.current {
            Some(i) => (i + 1) % self.matches.len(),
            None => 0,
        };
        self.current = Some(next);
        self.matches.get(next).copied()
    }

    /// 循环到上一个匹配（向上 / 更早方向，开头回绕）。
    pub fn prev_match(&mut self) -> Option<SearchMatch> {
        if self.matches.is_empty() {
            self.current = None;
            return None;
        }
        let prev = match self.current {
            Some(i) => (i + self.matches.len() - 1) % self.matches.len(),
            None => self.matches.len() - 1,
        };
        self.current = Some(prev);
        self.matches.get(prev).copied()
    }

    /// 匹配计数提示文本（查询为空时返回空串）。
    pub fn match_label(&self) -> String {
        if self.query.is_empty() {
            return String::new();
        }
        if self.matches.is_empty() {
            return "无匹配".to_string();
        }
        let k = self.current.map(|i| i + 1).unwrap_or(1);
        format!("第 {k}/{} 个匹配", self.matches.len())
    }

    /// 视口单元格的高亮类型（仅搜索激活且有匹配时返回）。
    pub fn highlight_at(&self, line: Line, col: usize) -> Option<SearchHighlight> {
        if !self.active {
            return None;
        }
        for (i, m) in self.matches.iter().enumerate() {
            if m.line == line && m.contains_col(col) {
                return Some(if Some(i) == self.current {
                    SearchHighlight::Current
                } else {
                    SearchHighlight::Match
                });
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn term(cols: u16, rows: u16) -> TerminalState {
        TerminalState::new(cols, rows)
    }

    #[test]
    fn empty_query_returns_no_matches() {
        let mut t = term(20, 3);
        t.feed(b"hello world");
        assert!(search_terminal(&t, "").is_empty());
        assert!(search_terminal(&t, "hello").len() == 1);
    }

    #[test]
    fn case_insensitive_and_multiple_matches_on_one_line() {
        let mut t = term(40, 3);
        t.feed(b"Foo foo FOO barfoo");
        let matches = search_terminal(&t, "foo");
        assert_eq!(matches.len(), 4, "{matches:?}");
        assert_eq!((matches[0].col_start, matches[0].col_end), (0, 3));
        assert_eq!((matches[1].col_start, matches[1].col_end), (4, 7));
        assert_eq!((matches[2].col_start, matches[2].col_end), (8, 11));
        assert_eq!((matches[3].col_start, matches[3].col_end), (15, 18));
        // 不区分大小写：查询大写也能找到小写。
        assert_eq!(search_terminal(&t, "BAR").len(), 1);
    }

    #[test]
    fn wide_characters_map_to_grid_columns() {
        let mut t = term(30, 3);
        t.feed("中abcdef".as_bytes());
        // “中”占第 0、1 列；a=2, b=3, c=4...
        let zh = search_terminal(&t, "中");
        assert_eq!(zh.len(), 1);
        assert_eq!((zh[0].line, zh[0].col_start, zh[0].col_end), (Line(0), 0, 2), "{zh:?}");
        let bc = search_terminal(&t, "bc");
        assert_eq!(bc.len(), 1);
        assert_eq!((bc[0].col_start, bc[0].col_end), (3, 5), "{bc:?}");
        // 宽字符后的 ASCII 偏移正确。
        let ab = search_terminal(&t, "ab");
        assert_eq!(ab.len(), 1);
        assert_eq!((ab[0].col_start, ab[0].col_end), (2, 4));
    }

    #[test]
    fn long_wrapped_lines_are_matched_per_grid_line() {
        let mut t = term(10, 4);
        // 30 个字符在 10 列宽终端里折成多行；同一条匹配只在单个网格行内。
        t.feed(b"0123456789ABCDEFGHIJ0123456789");
        let second = search_terminal(&t, "ABCD");
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].line, Line(1), "{second:?}");
        assert_eq!((second[0].col_start, second[0].col_end), (0, 4));
        // 跨行查询不应匹配。
        assert!(search_terminal(&t, "9A").is_empty(), "不支持跨行查询");
        let tail = search_terminal(&t, "6789");
        assert_eq!(tail.len(), 2, "两个折行片段各自匹配：{tail:?}");
        assert_eq!(tail[0].line, Line(0));
        assert_eq!(tail[1].line, Line(2));
    }

    #[test]
    fn history_lines_use_negative_line_coordinates() {
        let mut t = term(20, 3);
        for i in 0..8 {
            t.feed(format!("line{i}\r\n").as_bytes());
        }
        assert!(t.display_offset() == 0);
        let matches = search_terminal(&t, "line0");
        assert_eq!(matches.len(), 1, "{matches:?}");
        let m = matches[0];
        assert_eq!(m.line, Line(-6), "3 行屏幕 + 8 行输出，line0 位于历史第 6 行（负坐标）");
        assert!(m.line.0 < 0, "历史匹配行坐标应为负数");
        // 目标行在视口外时，滚动增量应把它移入视口。
        let delta = scroll_delta_to_reveal(m.line, t.display_offset(), t.size().1 as usize);
        assert!(delta > 0);
        t.scroll_display(delta);
        let viewport_row = m.line.0 + t.display_offset() as i32;
        assert!((0..t.size().1 as i32).contains(&viewport_row), "viewport_row={viewport_row}");
        assert!(t.visible_lines().iter().any(|l| l.contains("line0")));
    }

    #[test]
    fn alt_screen_only_scans_current_screen() {
        let mut t = term(20, 4);
        t.feed(b"main-only\r\n");
        assert_eq!(search_terminal(&t, "main-only").len(), 1);
        t.feed(b"\x1b[?1049h\x1b[Halt-content");
        assert!(t.alt_screen());
        assert!(search_terminal(&t, "main-only").is_empty(), "alt screen 不应扫描主屏幕历史");
        assert_eq!(search_terminal(&t, "alt-content").len(), 1);
        // alt screen 中输出多行也不应有负行坐标匹配。
        for i in 0..10 {
            t.feed(format!("\r\nalt{i}").as_bytes());
        }
        let matches = search_terminal(&t, "alt");
        assert!(!matches.is_empty());
        assert!(matches.iter().all(|m| m.line.0 >= 0), "{matches:?}");
    }

    #[test]
    fn scroll_delta_reveals_lines_above_and_below_viewport() {
        // 视口 offset=0，行 0 已可见。
        assert_eq!(scroll_delta_to_reveal(Line(0), 0, 5), 0);
        // 历史行 -3 在视口外：需要向上增加 offset 3。
        assert_eq!(scroll_delta_to_reveal(Line(-3), 0, 5), 3);
        // offset=10 时行 2 在视口下方（视口行 12）：需要向下滚动 8 到视口行 4。
        assert_eq!(scroll_delta_to_reveal(Line(2), 10, 5), -8);
        // 空高度安全返回 0。
        assert_eq!(scroll_delta_to_reveal(Line(-3), 0, 0), 0);
    }

    #[test]
    fn search_state_editing_and_navigation() {
        let m = |line: i32, s: usize, e: usize| SearchMatch { line: Line(line), col_start: s, col_end: e };
        let mut st = SearchState::default();
        st.open();
        assert!(st.active && st.editing);
        for c in "abc".chars() {
            st.insert_char(c);
        }
        assert_eq!(st.query, "abc");
        st.backspace();
        assert_eq!(st.query, "ab");
        st.move_left();
        st.insert_char('X');
        assert_eq!(st.query, "aXb");
        assert_eq!(st.cursor, 2);
        st.move_home();
        st.move_right();
        st.delete();
        assert_eq!(st.query, "ab");
        st.clear();
        assert!(st.query.is_empty());
        st.insert_char('x');

        st.set_matches_bottom_most(vec![m(-2, 0, 1), m(0, 2, 4), m(1, 0, 2)]);
        assert_eq!(st.current, Some(2), "默认定位到最底部（最新）匹配");
        assert_eq!(st.match_label(), "第 3/3 个匹配");
        assert_eq!(st.next_match().unwrap().line, Line(-2), "n 循环回首个");
        assert_eq!(st.match_label(), "第 1/3 个匹配");
        assert_eq!(st.prev_match().unwrap().line, Line(1), "N 循环到末尾");
        assert!(st.highlight_at(Line(1), 1).is_some());
        assert_eq!(st.highlight_at(Line(1), 1), Some(SearchHighlight::Current));
        assert_eq!(st.highlight_at(Line(0), 2), Some(SearchHighlight::Match));
        assert_eq!(st.highlight_at(Line(0), 4), None);
        st.close();
        assert!(!st.active);
        assert!(st.highlight_at(Line(1), 1).is_none());
        assert_eq!(st.match_label(), "");
    }

    #[test]
    fn no_match_label() {
        let mut st = SearchState::default();
        st.open();
        st.insert_char('z');
        st.set_matches_bottom_most(Vec::new());
        assert_eq!(st.match_label(), "无匹配");
        assert_eq!(st.next_match(), None);
        assert_eq!(st.prev_match(), None);
    }
}
