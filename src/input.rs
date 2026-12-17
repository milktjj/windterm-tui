//! 滚轮手势合并（R12）。
//!
//! 终端 / 弹窗 / 列表的滚轮事件以纯逻辑 [`WheelReducer`] 合并：
//! * 同一次手势内同方向的滚轮事件累计步数，静默超过 `wheel_gesture_quiet_ms` 后作为一批输出；
//! * 任意按键 / 非滚轮鼠标事件通过 [`WheelReducer::interrupt`] 立即结束手势并输出累计批次；
//! * 反向滚轮立即结束旧手势并开始新手势；
//! * 每批累计步数上限 [`MAX_WHEEL_BATCH_STEPS`]（12 步），调用方再乘以 `wheel_scroll_lines`。

use std::time::{Duration, Instant};

/// 单批最多累计的滚轮步数（上限 12 步）。
pub const MAX_WHEEL_BATCH_STEPS: u32 = 12;

/// 滚轮方向（与物理滚动方向一致：`Up` 向历史 / 列表上方，`Down` 向最新 / 列表下方）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WheelDirection {
    Up,
    Down,
}

impl WheelDirection {
    /// 滚动方向符号：`Up` 为 +1（终端向上回滚），`Down` 为 -1。
    pub fn sign(self) -> i32 {
        match self {
            WheelDirection::Up => 1,
            WheelDirection::Down => -1,
        }
    }
}

/// 一批合并后的滚轮事件。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WheelBatch {
    pub direction: WheelDirection,
    /// 已按单批上限裁剪的累计步数（1..=MAX_WHEEL_BATCH_STEPS）。
    pub steps: u32,
}

impl WheelBatch {
    /// 应用到终端滚动的行数增量（`steps × lines_per_step`，`Up` 为正）。
    pub fn lines(&self, lines_per_step: usize) -> i32 {
        self.direction.sign() * self.steps as i32 * lines_per_step as i32
    }
}

/// 滚轮手势合并状态机。
#[derive(Debug, Clone)]
pub struct WheelReducer {
    quiet: Duration,
    direction: Option<WheelDirection>,
    steps: u32,
    last_at: Option<Instant>,
}

impl Default for WheelReducer {
    fn default() -> Self {
        Self::new(crate::config::default_wheel_gesture_quiet_ms())
    }
}

impl WheelReducer {
    /// 以给定静默窗口（毫秒）创建。
    pub fn new(quiet_ms: u64) -> Self {
        Self { quiet: Duration::from_millis(quiet_ms), direction: None, steps: 0, last_at: None }
    }

    /// 更新静默窗口（毫秒）；不改变当前待处理手势。
    pub fn set_quiet_ms(&mut self, quiet_ms: u64) {
        self.quiet = Duration::from_millis(quiet_ms);
    }

    /// 当前静默窗口（毫秒）。
    pub fn quiet_ms(&self) -> u64 {
        self.quiet.as_millis() as u64
    }

    /// 是否有尚未输出的待处理手势。
    pub fn is_pending(&self) -> bool {
        self.direction.is_some()
    }

    /// 待处理手势方向。
    pub fn pending_direction(&self) -> Option<WheelDirection> {
        self.direction
    }

    /// 待处理累计原始步数（未裁剪）。
    pub fn pending_steps(&self) -> u32 {
        self.steps
    }

    fn take_batch(&mut self) -> Option<WheelBatch> {
        let direction = self.direction.take()?;
        let steps = self.steps.clamp(1, MAX_WHEEL_BATCH_STEPS);
        self.steps = 0;
        self.last_at = None;
        Some(WheelBatch { direction, steps })
    }

    /// 输入一个滚轮事件。
    ///
    /// 返回需要**立即**应用的旧手势批次（方向翻转、或距上次事件已达到静默窗口导致旧手势结束）；
    /// 同方向且仍在静默窗口内时仅累计步数，返回空。
    pub fn push(&mut self, direction: WheelDirection, now: Instant) -> Vec<WheelBatch> {
        let mut out = Vec::new();
        if let (Some(pending_dir), Some(last_at)) = (self.direction, self.last_at) {
            let quiet_elapsed = now.saturating_duration_since(last_at) >= self.quiet;
            if pending_dir != direction || quiet_elapsed {
                if let Some(batch) = self.take_batch() {
                    out.push(batch);
                }
            }
        }
        match self.direction {
            Some(pending_dir) if pending_dir == direction => {
                self.steps = self.steps.saturating_add(1);
                self.last_at = Some(now);
            }
            _ => {
                self.direction = Some(direction);
                self.steps = 1;
                self.last_at = Some(now);
            }
        }
        out
    }

    /// 若当前手势已静默达到窗口，则输出累计批次并清空手势。
    pub fn flush_due(&mut self, now: Instant) -> Option<WheelBatch> {
        let last_at = self.last_at?;
        if now.saturating_duration_since(last_at) >= self.quiet {
            self.take_batch()
        } else {
            None
        }
    }

    /// 立即结束当前手势（任意按键 / 非滚轮鼠标事件），输出累计批次。
    pub fn interrupt(&mut self) -> Option<WheelBatch> {
        self.take_batch()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t0() -> Instant {
        Instant::now()
    }

    #[test]
    fn same_direction_accumulates_until_quiet_timeout() {
        let t = t0();
        let mut r = WheelReducer::new(145);
        assert!(r.push(WheelDirection::Up, t).is_empty());
        assert!(r.is_pending());
        assert_eq!(r.pending_steps(), 1);
        // 静默窗口内继续累计。
        assert!(r.push(WheelDirection::Up, t + Duration::from_millis(100)).is_empty());
        assert_eq!(r.pending_steps(), 2);
        assert_eq!(r.flush_due(t + Duration::from_millis(244)), None, "距上次 144ms 未到窗口");
        let batch = r.flush_due(t + Duration::from_millis(245)).expect("145ms 静默应输出");
        assert_eq!(batch, WheelBatch { direction: WheelDirection::Up, steps: 2 });
        assert!(!r.is_pending());
        assert_eq!(r.flush_due(t + Duration::from_millis(500)), None);
    }

    #[test]
    fn quiet_boundary_zero_ms_flushes_immediately() {
        let t = t0();
        let mut r = WheelReducer::new(0);
        assert!(r.push(WheelDirection::Down, t).is_empty());
        // 0ms 窗口：边界（elapsed == quiet）即视为手势结束。
        let batch = r.flush_due(t).expect("0ms 静默应立即可输出");
        assert_eq!(batch, WheelBatch { direction: WheelDirection::Down, steps: 1 });
        // 连续事件且窗口为 0：第二个事件视为新手势，立即输出旧批次。
        r.push(WheelDirection::Down, t);
        let batches = r.push(WheelDirection::Down, t);
        assert_eq!(batches, vec![WheelBatch { direction: WheelDirection::Down, steps: 1 }]);
        assert_eq!(r.pending_steps(), 1);
    }

    #[test]
    fn quiet_elapsed_between_events_flushes_old_and_starts_new() {
        let t = t0();
        let mut r = WheelReducer::new(145);
        r.push(WheelDirection::Up, t);
        r.push(WheelDirection::Up, t + Duration::from_millis(10));
        // 120ms 后事件：距上次 120 未到 145 → 继续累计。
        assert!(r.push(WheelDirection::Up, t + Duration::from_millis(130)).is_empty());
        assert_eq!(r.pending_steps(), 3);
        // 再隔 145ms 的事件：旧手势结束并输出，新事件作为新手势。
        let batches = r.push(WheelDirection::Up, t + Duration::from_millis(275));
        assert_eq!(batches, vec![WheelBatch { direction: WheelDirection::Up, steps: 3 }]);
        assert_eq!(r.pending_steps(), 1, "新事件应开启新手势");
    }

    #[test]
    fn reverse_direction_flushes_old_gesture_and_starts_new() {
        let t = t0();
        let mut r = WheelReducer::new(145);
        r.push(WheelDirection::Up, t);
        r.push(WheelDirection::Up, t + Duration::from_millis(20));
        let batches = r.push(WheelDirection::Down, t + Duration::from_millis(30));
        assert_eq!(batches, vec![WheelBatch { direction: WheelDirection::Up, steps: 2 }]);
        assert_eq!(r.pending_direction(), Some(WheelDirection::Down));
        assert_eq!(r.pending_steps(), 1);
        let batch = r.interrupt().unwrap();
        assert_eq!(batch, WheelBatch { direction: WheelDirection::Down, steps: 1 });
        assert_eq!(r.interrupt(), None);
    }

    #[test]
    fn keyboard_or_non_wheel_mouse_interrupt_flushes() {
        let t = t0();
        let mut r = WheelReducer::new(145);
        for i in 0..3 {
            r.push(WheelDirection::Up, t + Duration::from_millis(i * 10));
        }
        let batch = r.interrupt().expect("按键打断应立即输出累计批次");
        assert_eq!(batch, WheelBatch { direction: WheelDirection::Up, steps: 3 });
        assert!(!r.is_pending());
    }

    #[test]
    fn batch_steps_are_capped_at_twelve() {
        let t = t0();
        let mut r = WheelReducer::new(145);
        for i in 0..20 {
            r.push(WheelDirection::Up, t + Duration::from_millis(i));
        }
        assert_eq!(r.pending_steps(), 20);
        let batch = r.interrupt().unwrap();
        assert_eq!(batch.steps, MAX_WHEEL_BATCH_STEPS);
        assert_eq!(batch.steps, 12);
        assert_eq!(batch.lines(3), 36);
        assert_eq!(WheelBatch { direction: WheelDirection::Down, steps: 2 }.lines(3), -6);
    }

    #[test]
    fn set_quiet_ms_updates_window() {
        let t = t0();
        let mut r = WheelReducer::new(145);
        assert_eq!(r.quiet_ms(), 145);
        r.set_quiet_ms(50);
        assert_eq!(r.quiet_ms(), 50);
        r.push(WheelDirection::Down, t);
        assert!(r.flush_due(t + Duration::from_millis(49)).is_none());
        assert!(r.flush_due(t + Duration::from_millis(50)).is_some());
    }
}
