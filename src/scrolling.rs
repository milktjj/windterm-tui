//! 通用垂直滚动窗口（R5）：选中项保持可见、显示位置/总数、鼠标可见行映射。

use std::ops::Range;

/// 垂直滚动窗口状态。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScrollWindow {
    /// 第一个可见项下标。
    pub offset: usize,
    /// 可见行数（高度）。
    pub height: usize,
    /// 总项数。
    pub total: usize,
}

impl ScrollWindow {
    /// 构造并保证 `selected` 可见。
    pub fn new(total: usize, height: usize, selected: usize) -> Self {
        let mut w = Self { offset: 0, height, total };
        w.ensure_visible(selected);
        w
    }

    /// 根据新的总数/高度/选中项更新（选中项尽量保持在窗口内）。
    pub fn update(&mut self, total: usize, height: usize, selected: usize) {
        self.total = total;
        self.height = height;
        self.ensure_visible(selected);
    }

    /// 确保选中项位于可见窗口内。
    pub fn ensure_visible(&mut self, selected: usize) {
        if self.height == 0 || self.total == 0 {
            self.offset = 0;
            return;
        }
        let selected = selected.min(self.total.saturating_sub(1));
        if selected < self.offset {
            self.offset = selected;
        } else if selected >= self.offset + self.height {
            self.offset = selected + 1 - self.height;
        }
        let max_offset = self.total.saturating_sub(self.height);
        if self.offset > max_offset {
            self.offset = max_offset;
        }
    }

    /// 当前可见的下标范围 `offset..end`。
    pub fn visible_range(&self) -> Range<usize> {
        if self.height == 0 || self.total == 0 {
            return 0..0;
        }
        let end = (self.offset + self.height).min(self.total);
        self.offset..end
    }

    /// 某项是否可见。
    pub fn is_visible(&self, index: usize) -> bool {
        index >= self.offset && index < self.offset.saturating_add(self.height) && index < self.total
    }

    /// 项下标 → 可见行号（不在窗口内返回 None）。
    pub fn row_of(&self, index: usize) -> Option<usize> {
        if self.is_visible(index) {
            Some(index - self.offset)
        } else {
            None
        }
    }

    /// 可见行号 → 项下标（越界返回 None）。
    pub fn index_at_row(&self, row: usize) -> Option<usize> {
        if row >= self.height {
            return None;
        }
        let idx = self.offset + row;
        (idx < self.total).then_some(idx)
    }

    /// 位置/总数显示（如 `3/120`；空列表显示 `0/0`）。
    pub fn position_label(&self, selected: usize) -> String {
        if self.total == 0 {
            return "0/0".to_string();
        }
        format!("{}/{}", selected.min(self.total - 1) + 1, self.total)
    }
}

/// 纯函数：按总项数、可见高度、选中项计算滚动窗口（无状态初始 offset=0）。
pub fn window_for(total: usize, height: usize, selected: usize) -> ScrollWindow {
    ScrollWindow::new(total, height, selected)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selected_keeps_visible_and_clamps() {
        let mut w = ScrollWindow::new(100, 10, 0);
        assert_eq!(w.visible_range(), 0..10);
        w.ensure_visible(15);
        assert_eq!(w.visible_range(), 6..16, "选中项在窗口底部");
        assert_eq!(w.row_of(15), Some(9));
        assert_eq!(w.index_at_row(0), Some(6));
        w.ensure_visible(3);
        assert_eq!(w.visible_range(), 3..13, "向上选中保持可见");
        w.ensure_visible(99);
        assert_eq!(w.visible_range(), 90..100);
        w.update(5, 10, 4);
        assert_eq!(w.offset, 0, "总数缩小时 offset 收敛");
        assert_eq!(w.visible_range(), 0..5);
        // 越界选中项收敛到末项
        w.update(20, 5, 999);
        assert_eq!(w.visible_range(), 15..20);
        assert_eq!(w.position_label(999), "20/20");
        // 空/零高度
        let empty = ScrollWindow::new(0, 10, 0);
        assert_eq!(empty.visible_range(), 0..0);
        assert_eq!(empty.position_label(0), "0/0");
        let zero = ScrollWindow::new(10, 0, 5);
        assert_eq!(zero.visible_range(), 0..0);
        assert_eq!(zero.index_at_row(0), None);
    }

    #[test]
    fn window_for_scrolls_and_maps_rows() {
        let w = window_for(30, 6, 20);
        assert_eq!(w.offset, 15);
        assert_eq!(w.visible_range(), 15..21);
        assert_eq!(w.row_of(14), None);
        assert_eq!(w.row_of(15), Some(0));
        assert_eq!(w.row_of(20), Some(5));
        assert_eq!(w.index_at_row(0), Some(15));
        assert_eq!(w.index_at_row(5), Some(20));
        assert_eq!(w.index_at_row(6), None);
        assert_eq!(w.position_label(20), "21/30");
    }

    #[test]
    fn ensure_visible_handles_height_larger_than_total() {
        let w = ScrollWindow::new(3, 10, 2);
        assert_eq!(w.offset, 0);
        assert_eq!(w.visible_range(), 0..3);
        assert_eq!(w.row_of(2), Some(2));
        assert_eq!(w.index_at_row(2), Some(2));
        assert_eq!(w.index_at_row(3), None);
    }
}
