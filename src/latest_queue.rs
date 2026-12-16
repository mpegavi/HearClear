//! 一个「只留最新」的有界队列。
//!
//! 上游的做法是**只识别最新的那一个窗**：识别跟不上时丢掉旧窗、标一个 gap、
//! 重新对齐，而不是排队等
//! （`gamesub/veyra_worker.py:489-523` 只取最新一个已播完的窗、
//! `gamesub/multi.py:165-173` 新窗覆盖旧窗、
//! `src/ui/GameSubController.cpp:510-517` 溢出后重建 ring 并标 gap）。
//!
//! 我们原来用的是 `mpsc::sync_channel(256)`：队列满了以后**丢最新的一包、
//! 留着最旧的 256 包**。于是识别线程永远在补历史，越补越晚——日志里 `late`
//! 一路涨到几百毫秒，而且只会越来越大。丢掉的又恰好是新采集到的音频。
//!
//! 这里换成上游的语义：队列满了就丢**最旧**的一包，留最新的。被丢掉的量单独
//! 计数（`dropped()`），由调用方写进日志。丢包在时间轴上留下一个洞，识别侧
//! 靠它原有的 gap 检测重新对齐——这正是上游 `invalidateGap("tap overflow")`
//! 做的事。
//!
//! 但「丢最旧」只适用于**消费端已经跟得上**的时候。插件启动时，识别线程要先
//! 加载通道资源库（警频 113 万条 track，实机 9~23 秒），这期间采集线程照常
//! 推包，队列（稳态 256 包）会被塞满，于是**启动那几秒的音频整段被挤掉**：
//! 实机两局分别丢了警频 645 / 1999 包、npc 868 包。
//! `with_startup_buffer` 给队列留一个启动积压区：消费端还没开始取包时，队列
//! 可以涨到 `hard_cap`；积压消化完（或涨过 `hard_cap`）才回到稳态的「丢最旧」。

// 运行时只有 Windows 的 `plugin` 用它；在别的平台上编译测试目标以外的代码时
// 这些 API 自然是「没用过」，不该变成警告。
#![cfg_attr(not(windows), allow(dead_code))]

use std::collections::VecDeque;
use std::sync::{Condvar, Mutex};
use std::time::Duration;

/// 一次 `push` 的结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pushed {
    /// 队列没满，这一包直接进了队尾。
    Kept,
    /// 队列满了，最旧的一包被挤掉，这包留了下来。
    DroppedOldest,
}

/// 一次 `pop_timeout` 的结果。
#[derive(Debug)]
pub enum Popped<T> {
    /// 取到一包。
    Item(T),
    /// 等待超时，队列还是空的。
    Timeout,
    /// 队列已经关闭，没有别的了。
    Closed,
}

struct State<T> {
    items: VecDeque<T>,
    closed: bool,
    dropped: u64,
    /// 消费端还没开始取包时压进来的那批包，还剩几个没被取走。
    ///
    /// 它们是「启动积压」：识别线程正等着这段音频，把它按「丢最旧」挤掉，等于
    /// 把插件启动那几秒的电台整段丢掉。
    startup_pending: usize,
    /// 消费端是不是已经开始取包了。
    consumer_started: bool,
}

/// 单生产者、单消费者的有界队列：满了丢最旧的，留最新的。
///
/// `capacity` 是**稳态**的容量：消费端跟得上时，队列最多留这么多包，多了就丢
/// 最旧的（上游语义：只识别最新的窗）。`with_startup_buffer` 另给一个
/// `hard_cap`：消费端**还没开始取包**时，队列可以先涨到 `hard_cap`，把启动
/// 积压保住；积压消化完（或涨过 `hard_cap`）才回到 `capacity` 的稳态语义。
pub struct LatestQueue<T> {
    state: Mutex<State<T>>,
    wake: Condvar,
    capacity: usize,
    hard_cap: usize,
}

impl<T> LatestQueue<T> {
    /// 容量至少为 1。启动积压不额外保留（`hard_cap` 等于 `capacity`）。
    #[cfg(test)]
    pub fn new(capacity: usize) -> Self {
        Self::with_startup_buffer(capacity, capacity)
    }

    /// 稳态容量 `capacity`，启动积压最多留 `hard_cap` 个包。
    pub fn with_startup_buffer(capacity: usize, hard_cap: usize) -> Self {
        let capacity = capacity.max(1);
        Self {
            state: Mutex::new(State {
                items: VecDeque::new(),
                closed: false,
                dropped: 0,
                startup_pending: 0,
                consumer_started: false,
            }),
            wake: Condvar::new(),
            capacity,
            hard_cap: hard_cap.max(capacity),
        }
    }

    /// 放进一个新包。
    ///
    /// 消费端还没开始取包时，这包是启动积压的一部分，队列涨到 `hard_cap` 为止
    /// 都留着；消费端开始取包之后，稳态下满了就丢最旧的一包。积压还没消化完
    /// 时同样不挤它——挤掉的正是识别线程正等着的那段音频。
    pub fn push(&self, item: T) -> Pushed {
        let mut state = self.lock();
        if state.closed {
            return Pushed::Kept;
        }
        if !state.consumer_started && state.items.len() < self.hard_cap {
            state.items.push_back(item);
            state.startup_pending += 1;
            self.wake.notify_one();
            return Pushed::Kept;
        }
        let limit = if !state.consumer_started || state.startup_pending > 0 {
            self.hard_cap
        } else {
            self.capacity
        };
        let mut result = Pushed::Kept;
        while state.items.len() >= limit {
            state.items.pop_front();
            state.dropped += 1;
            if state.startup_pending > 0 {
                state.startup_pending -= 1;
            }
            result = Pushed::DroppedOldest;
        }
        state.items.push_back(item);
        self.wake.notify_one();
        result
    }

    /// 等最多 `timeout` 取一包。队列空且没关闭时返回 `Timeout`；关闭后返回
    /// `Closed`。
    pub fn pop_timeout(&self, timeout: Duration) -> Popped<T> {
        let mut state = self.lock();
        loop {
            if let Some(item) = state.items.pop_front() {
                state.consumer_started = true;
                if state.startup_pending > 0 {
                    state.startup_pending -= 1;
                }
                return Popped::Item(item);
            }
            if state.closed {
                return Popped::Closed;
            }
            let (guard, outcome) = self
                .wake
                .wait_timeout(state, timeout)
                .unwrap_or_else(|poison| poison.into_inner());
            state = guard;
            if outcome.timed_out() && state.items.is_empty() && !state.closed {
                return Popped::Timeout;
            }
        }
    }

    /// 关闭队列：取空之后 `pop_timeout` 一律返回 `Closed`。
    pub fn close(&self) {
        let mut state = self.lock();
        state.closed = true;
        self.wake.notify_all();
    }

    /// 一共被挤掉过多少包。
    pub fn dropped(&self) -> u64 {
        self.lock().dropped
    }

    /// 是否已经关闭。采集线程用它判断这个通道还要不要继续塞音频。
    pub fn is_closed(&self) -> bool {
        self.lock().closed
    }

    /// 现在排队里有多少包。
    ///
    /// 只有测试用它核对「丢最旧、留最新」的语义；运行时没有人读队列长度，
    /// 所以别在发布构建里留成 API（否则就是一条 dead_code）。
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.lock().items.len()
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State<T>> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_queue_keeps_the_order_it_was_given() {
        let queue = LatestQueue::new(4);
        assert_eq!(queue.push(1), Pushed::Kept);
        assert_eq!(queue.push(2), Pushed::Kept);
        match queue.pop_timeout(Duration::from_millis(10)) {
            Popped::Item(item) => assert_eq!(item, 1),
            other => panic!("expected the first item, got {other:?}"),
        }
        match queue.pop_timeout(Duration::from_millis(10)) {
            Popped::Item(item) => assert_eq!(item, 2),
            other => panic!("expected the second item, got {other:?}"),
        }
    }

    #[test]
    fn a_full_queue_drops_the_oldest_and_keeps_the_newest() {
        // 上游是「只留最新」：旧窗让位给新窗，而不是把新窗丢掉。
        let queue = LatestQueue::new(2);
        assert_eq!(queue.push(1), Pushed::Kept);
        assert_eq!(queue.push(2), Pushed::Kept);
        assert_eq!(queue.push(3), Pushed::DroppedOldest);
        assert_eq!(queue.dropped(), 1);
        assert_eq!(queue.len(), 2);
        match queue.pop_timeout(Duration::from_millis(10)) {
            Popped::Item(item) => assert_eq!(item, 2),
            other => panic!("expected the newer item, got {other:?}"),
        }
        match queue.pop_timeout(Duration::from_millis(10)) {
            Popped::Item(item) => assert_eq!(item, 3),
            other => panic!("expected the newest item, got {other:?}"),
        }
    }

    #[test]
    fn an_empty_queue_times_out_and_a_closed_one_says_so() {
        let queue = LatestQueue::new(2);
        assert!(matches!(
            queue.pop_timeout(Duration::from_millis(5)),
            Popped::Timeout
        ));
        queue.close();
        assert!(matches!(
            queue.pop_timeout(Duration::from_millis(5)),
            Popped::Closed
        ));
        // 关闭之后不再接收新包。
        assert_eq!(queue.push(9), Pushed::Kept);
        assert!(queue.is_empty());
    }

    #[test]
    fn a_waiter_is_woken_by_a_push() {
        let queue = std::sync::Arc::new(LatestQueue::new(2));
        let writer = std::sync::Arc::clone(&queue);
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            writer.push(7);
        });
        match queue.pop_timeout(Duration::from_millis(2_000)) {
            Popped::Item(item) => assert_eq!(item, 7),
            other => panic!("expected the pushed item, got {other:?}"),
        }
        handle.join().expect("writer");
    }

    #[test]
    fn a_consumer_that_fell_behind_reads_the_newest_audio() {
        // 这正是现场日志里的情形：采集线程一直往前跑，识别线程落后。旧行为
        // （满了丢最新）会让它读到最旧的包，于是越读越落后；新行为读到的是
        // 「现在」。
        let queue = LatestQueue::new(8);
        for sequence in 0..100u64 {
            queue.push(sequence);
        }
        let first = match queue.pop_timeout(Duration::from_millis(10)) {
            Popped::Item(item) => item,
            other => panic!("expected the newest window, got {other:?}"),
        };
        assert!(
            first >= 92,
            "a lagging reader must land near the newest audio, got {first}"
        );
        assert_eq!(queue.dropped(), 92);
    }

    #[test]
    fn closing_makes_the_producer_and_the_consumer_agree() {
        // plugin 用它收尾：通道线程结束后关闭队列，采集线程看到关闭就不再塞，
        // 消费侧读空后得到 `Closed` 而不是一直等。
        let queue = LatestQueue::new(4);
        queue.push(1);
        queue.close();
        assert!(queue.is_closed());
        assert_eq!(queue.push(2), Pushed::Kept);
        assert!(matches!(
            queue.pop_timeout(Duration::from_millis(10)),
            Popped::Item(1)
        ));
        assert!(matches!(
            queue.pop_timeout(Duration::from_millis(10)),
            Popped::Closed
        ));
    }

    /// 启动积压：消费端还没开始取包时，队列不能按「丢最旧」把这段音频挤掉。
    ///
    /// 实机情形：插件启动后警频库要加载 9~23 秒，这期间采集线程推了 900~2300
    /// 包，稳态容量 256，于是启动那几秒的电台整段被丢掉（丢了 645~1999 包）。
    #[test]
    fn the_startup_backlog_is_kept_until_the_consumer_starts() {
        let queue = LatestQueue::with_startup_buffer(2, 16);
        for sequence in 0..12u64 {
            assert_eq!(queue.push(sequence), Pushed::Kept);
        }
        assert_eq!(
            queue.dropped(),
            0,
            "the startup backlog must not be dropped"
        );
        assert_eq!(queue.len(), 12);
        // 消费端一上来拿到的就是最早那一包，中间没有被挤掉。
        match queue.pop_timeout(Duration::from_millis(10)) {
            Popped::Item(item) => assert_eq!(item, 0),
            other => panic!("expected the oldest backlog item, got {other:?}"),
        }
        assert_eq!(queue.dropped(), 0);
    }

    /// 积压消化完之后，队列回到稳态语义：满了丢最旧的。
    #[test]
    fn the_steady_state_bound_returns_after_the_backlog_is_drained() {
        let queue = LatestQueue::with_startup_buffer(2, 16);
        for sequence in 0..3u64 {
            queue.push(sequence);
        }
        for expected in 0..3u64 {
            match queue.pop_timeout(Duration::from_millis(10)) {
                Popped::Item(item) => assert_eq!(item, expected),
                other => panic!("expected the backlog item {expected}, got {other:?}"),
            }
        }
        // 积压清空：又开始按稳态容量丢最旧。
        assert_eq!(queue.push(3), Pushed::Kept);
        assert_eq!(queue.push(4), Pushed::Kept);
        assert_eq!(queue.push(5), Pushed::DroppedOldest);
        assert_eq!(queue.dropped(), 1);
        match queue.pop_timeout(Duration::from_millis(10)) {
            Popped::Item(item) => assert_eq!(item, 4),
            other => panic!("expected the newer item, got {other:?}"),
        }
    }

    /// 启动积压也有上限：内存不能无限涨，涨过上限才回到「丢最旧」。
    #[test]
    fn the_startup_buffer_is_bounded() {
        let queue = LatestQueue::with_startup_buffer(2, 4);
        for sequence in 0..10u64 {
            queue.push(sequence);
        }
        assert_eq!(queue.len(), 4);
        assert_eq!(queue.dropped(), 6);
        // 保住的是最新的几包。
        for expected in 6..10u64 {
            match queue.pop_timeout(Duration::from_millis(10)) {
                Popped::Item(item) => assert_eq!(item, expected),
                other => panic!("expected item {expected}, got {other:?}"),
            }
        }
    }
}
