//! 会话层：把增量前端（`stream_extract`）与滚动投票（`rolling_votes`）连起来，
//! 对应上游 `gs_stream_session_*` 那套 C ABI 的语义。
//!
//! 与我们现在 `probe_pass` 的区别是本质的：
//!
//! | | `probe_pass`（现在） | 本模块（上游） |
//! |---|---|---|
//! | 每次查询算什么 | 整个 2.35 s 窗口的哈希 + 全库投票 | 只算新进来的样本，投票跨窗累积 |
//! | 成本 | 与窗口长度成正比（现场 `search_ms ≈ 1333`） | 与新增样本成正比（250 ms 一档） |
//! | 候选证据 | 单窗内凑 `fresh_ends`/`span` | 滚动窗口内累积，`evidence_serial` 只在新证据出现时前进 |
//!
//! 上游把它写成「一条音频视图一个会话」，位置口径钉在当前输入末端，所以两次
//! 查询之间的时间推进不需要重新定位。

#![allow(dead_code)] // 还没接进 `Radio::probe_pass`：先固化实现与用例。

use crate::rolling_votes::Rank;
use crate::stream_extract::{Extractor, Fingerprint, HOP};

/// 参考索引的最小接口：给定一个哈希，吐出它出现在哪些（轨道, 参考锚点）。
/// `Library` 的 postings 就是它的实现；测试里用内存表。
pub trait Lookup {
    /// 给定一个哈希，把 `(轨道, 参考锚点)` 追加进 `output`。实现负责先清空。
    /// `output` 由调用方复用，避免每条指纹都分配一次。
    fn lookup(&mut self, hash: u32, output: &mut Vec<(i64, i64)>);
}

/// 一条音频视图的流式会话。
pub struct StreamSession {
    extractor: Extractor,
    votes: crate::rolling_votes::RollingVotes,
    /// 已经推导出的当前帧号（`extractor.seen() / HOP`）。
    frame: i64,
    /// 上一次 `query` 报告给调用方的「最新证据帧」，用于 `evidence_serial` 去重。
    reported: i64,
    /// 复用同一次 `push` / `push_prints` 里的 postings 查询结果，避免每条指纹分配。
    rows: Vec<(i64, i64)>,
}

impl StreamSession {
    /// `window_seconds` 与 `fresh_seconds` 用秒；内部换算成 hop 帧（上游同口径）。
    pub fn new(window_seconds: f64, fresh_seconds: f64, budget: usize) -> Self {
        let rate = f64::from(crate::stream_extract::RATE);
        let window = ((window_seconds * rate) / HOP as f64).round() as i64;
        let fresh = ((fresh_seconds * rate) / HOP as f64).round() as i64;
        Self {
            extractor: Extractor::new(),
            votes: crate::rolling_votes::RollingVotes::new(window.max(1), fresh.max(1), budget),
            frame: 0,
            reported: -1,
            rows: Vec::new(),
        }
    }

    pub fn reset(&mut self) {
        self.extractor.reset();
        self.votes.reset();
        self.frame = 0;
        self.reported = -1;
        self.rows.clear();
    }

    /// 当前已消费的帧号——查询位置就是这个值，与上游「位置钉在输入末端」一致。
    pub fn frame(&self) -> i64 {
        self.frame
    }

    /// 喂新样本：每条新定稿的指纹立刻进投票器（只查这一条哈希的 postings）。
    pub fn push<L: Lookup>(&mut self, samples: &[f32], library: &mut L) {
        let Self {
            extractor,
            votes,
            rows,
            ..
        } = self;
        extractor.push(samples, |print| {
            library.lookup(print.hash, rows);
            for &(track, reference) in rows.iter() {
                let track = u32::try_from(track).unwrap_or(u32::MAX);
                votes.add(track, reference, print.anchor, print.end, print.hash);
            }
        });
        self.frame = self.extractor.seen() / HOP as i64;
        self.votes.advance(self.frame);
    }

    /// Apply fingerprints computed by a shared broadcast front (J09). The
    /// votes and postings lookups stay in this channel's own session/library;
    /// only the resampling + FFT extraction was shared with the other
    /// broadcast channel. `seen` is the shared extractor's sample position.
    pub fn push_prints<L: Lookup>(&mut self, prints: &[Fingerprint], seen: i64, library: &mut L) {
        let Self { votes, rows, .. } = self;
        for &print in prints {
            let (anchor, end) = (print.anchor, print.end);
            library.lookup(print.hash, rows);
            for &(track, reference) in rows.iter() {
                let track = u32::try_from(track).unwrap_or(u32::MAX);
                votes.add(track, reference, anchor, end, print.hash);
            }
        }
        self.frame = seen / HOP as i64;
        self.votes.advance(self.frame);
    }

    /// 出候选。`min_votes` 是不同哈希数门，`max_candidates` 是条数上限。
    pub fn query(&self, min_votes: u32, max_candidates: usize) -> Vec<Rank> {
        self.votes.top(self.frame, min_votes, max_candidates)
    }

    pub fn complete(&self) -> bool {
        self.votes.complete()
    }

    /// 排掉「同一份证据被反复提名」：只有出现更新的证据帧才返回 true。
    /// 上游用 `evidence_serial = evidence_end + samples_seen - 上报时的 samples_seen`
    /// 做同一件事，这里直接用最新的证据帧号。
    pub fn advance_serial(&mut self, top: &[Rank]) -> bool {
        let latest = top.iter().map(|rank| rank.latest_end).max().unwrap_or(-1);
        if latest > self.reported {
            self.reported = latest;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// 内存索引：轨道 0 的哈希在 0..40 帧上，轨道 1 在 100..140 帧上。
    struct Table(HashMap<u32, Vec<(u32, i64)>>);

    impl Lookup for Table {
        fn lookup(&mut self, hash: u32, output: &mut Vec<(i64, i64)>) {
            output.clear();
            for (track, anchor) in self.0.get(&hash).into_iter().flatten() {
                output.push((i64::from(*track), *anchor));
            }
        }
    }

    fn catalog() -> Table {
        let mut map: HashMap<u32, Vec<(u32, i64)>> = HashMap::new();
        for anchor in 0..40i64 {
            map.entry(1000 + anchor as u32)
                .or_default()
                .push((0, anchor));
        }
        for anchor in 100..140i64 {
            map.entry(2000 + (anchor - 100) as u32)
                .or_default()
                .push((1, anchor));
        }
        Table(map)
    }

    /// 会话必须自己把「新样本」变成投票，不需要外部再算一遍窗口。
    #[test]
    fn a_session_accumulates_votes_from_the_samples_it_is_given() {
        let mut table = catalog();
        let mut session = StreamSession::new(2.35, 0.6, 1_000_000);
        // 喂假指纹：直接构造等价于「轨道 0 在 0..8 帧各命中一条不同哈希」的输入。
        for anchor in 0..8i64 {
            session
                .votes
                .add(0, anchor, anchor, anchor, 1000 + anchor as u32);
        }
        session.frame = 8;
        session.votes.advance(8);
        let top = session.query(4, 3);
        assert_eq!(top.len(), 1, "只有轨道 0 有证据");
        assert_eq!(top[0].track, 0);
        assert!(top[0].distinct_hashes >= 4, "不同哈希数要到门");
        assert!(top[0].fresh_ends >= 2, "新鲜证据端点要够");
        let _ = &mut table;
    }

    /// 真实音频走一遍：前端出指纹、索引查 postings、投票出候选，端到端通。
    #[test]
    fn audio_flows_through_extractor_and_index() {
        let mut table = catalog();
        let rate = crate::stream_extract::RATE;
        let seconds = 1.2;
        let count = (f64::from(rate) * seconds) as usize;
        let samples: Vec<f32> = (0..count)
            .map(|index| {
                let time = index as f64 / f64::from(rate);
                ((2.0 * std::f64::consts::PI * 700.0 * time).sin() * 0.5) as f32
            })
            .collect();
        let mut session = StreamSession::new(2.35, 0.6, 1_000_000);
        session.push(&samples, &mut table);
        assert!(session.frame() > 0, "帧号要随样本前进");
        // 假索引里的哈希是 1000..1040，真实音频算出来的哈希对不上，所以这里只验证
        // 「不 panic 且帧号推进」；命中路径由上面的合成用例覆盖。
        assert!(session.query(4, 3).is_empty());
    }

    /// 直接喂样本的 `push` 与复用共享前端指纹的 `push_prints` 必须投票一致。
    #[test]
    fn direct_push_and_shared_prints_vote_the_same() {
        struct Modulo;
        impl Lookup for Modulo {
            fn lookup(&mut self, hash: u32, output: &mut Vec<(i64, i64)>) {
                output.clear();
                output.push((0, i64::from(hash % 40)));
            }
        }
        let rate = crate::stream_extract::RATE;
        let samples: Vec<f32> = (0..rate)
            .map(|index| {
                let time = index as f64 / f64::from(rate);
                ((2.0 * std::f64::consts::PI * 700.0 * time).sin() * 0.5) as f32
            })
            .collect();

        let mut direct = StreamSession::new(2.35, 0.6, 1_000_000);
        direct.push(&samples, &mut Modulo);

        let mut extractor = Extractor::new();
        let mut prints = Vec::new();
        extractor.push(&samples, |print| prints.push(print));
        let mut shared = StreamSession::new(2.35, 0.6, 1_000_000);
        shared.push_prints(&prints, extractor.seen(), &mut Modulo);

        assert_eq!(direct.frame(), shared.frame());
        assert_eq!(direct.query(4, 3), shared.query(4, 3));
    }

    /// 同一份证据被判两次时，第二次不该再上屏。
    #[test]
    fn the_same_evidence_is_not_nominated_twice() {
        let mut session = StreamSession::new(2.35, 0.6, 1_000_000);
        for anchor in 0..8i64 {
            session
                .votes
                .add(0, anchor, anchor, anchor, 1000 + anchor as u32);
        }
        session.frame = 8;
        session.votes.advance(8);
        let top = session.query(4, 3);
        assert!(session.advance_serial(&top), "第一次要放行");
        assert!(!session.advance_serial(&top), "同样的证据第二次不该再放行");
    }
}
