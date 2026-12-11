//! 上游 `scripts/gamesub/native/stream/rolling_votes.hpp` 的逐行移植。
//!
//! 一个实例对应「一份索引 × 一条音频视图」。时间是绝对的 hop 帧号，不是秒：
//! 查询侧锚点在 `push` 里随样本前进，窗口过期按**锚点**而不是到达顺序——目标峰
//! 可能乱序定稿，按到达顺序过期会把新旧证据混在一起。
//!
//! 三个关键约定（上游注释逐字）：
//! 1. `K` 条不同轨道各得一分就能认证 `K` 个幸存者，所以同轨邻近 offset 被抑制后
//!    仍能出满 `max_candidates` 条；
//! 2. 未扫描到的 bin 只有在它的原始计数**不可能追平**下端界时才可跳过（`leaders`）；
//! 3. 窗口没填满（`complete() == false`）不算反证，此时不产出候选。
//!
//! 与 C++ 实现的唯一结构差异：上游用侵入式链表做到 O(1) 摘除，这里用
//! `HashMap<Key, Vec<Landmark>>` + `BTreeMap<anchor, Vec<(Key, Landmark)>>`，
//! 过期时按值从向量里删。语义相同，摘除是 O(单元格长度)，而单元格本来就只有
//! 几条（budget 200 万条总量）。

#![allow(dead_code)] // 还没接进 `probe_pass`：先与上游 oracle 逐位对拍，再接。

use std::collections::{BTreeMap, BTreeSet, HashMap};

/// 排名结果，字段与上游 `Rank` 一一对应。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rank {
    pub track: u32,
    pub offset_frames: i64,
    pub votes: u32,
    pub distinct_hashes: u32,
    pub fresh_ends: u32,
    pub first_anchor: i64,
    pub last_anchor: i64,
    pub latest_end: i64,
}

const MAX_FRAME: i64 = i64::MAX / 4;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Key {
    track: u32,
    offset: i64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Landmark {
    hash: u32,
    anchor: i64,
    end: i64,
}

/// 滚动窗口投票。
pub struct RollingVotes {
    cells: HashMap<Key, Vec<Landmark>>,
    /// 按锚点分桶，供 `advance` 过期；桶内保存 (key, landmark) 以便回删。
    by_anchor: BTreeMap<i64, Vec<(Key, Landmark)>>,
    size: usize,
    budget: usize,
    window: i64,
    fresh: i64,
    now: i64,
    dropped_anchor: i64,
}

impl RollingVotes {
    /// `window_frames` 与 `fresh_frames` 都以 hop 帧为单位（hop = 256 样本）。
    pub fn new(window_frames: i64, fresh_frames: i64, budget: usize) -> Self {
        assert!(
            window_frames > 0 && fresh_frames >= 0 && budget > 0,
            "invalid rolling window or capacity"
        );
        Self {
            cells: HashMap::new(),
            by_anchor: BTreeMap::new(),
            size: 0,
            budget,
            window: window_frames,
            fresh: fresh_frames,
            now: 0,
            dropped_anchor: -1,
        }
    }

    pub fn reset(&mut self) {
        self.cells.clear();
        self.by_anchor.clear();
        self.size = 0;
        self.now = 0;
        self.dropped_anchor = -1;
    }

    /// 没丢过证据，或者丢过的证据已经滑出窗口——两种都算「窗口填满了」。
    pub fn complete(&self) -> bool {
        self.dropped_anchor < 0 || self.dropped_anchor < self.now - self.window
    }

    pub fn size(&self) -> usize {
        self.size
    }

    pub fn now(&self) -> i64 {
        self.now
    }

    /// 时钟只能前进；倒退说明音频断流，必须先 `reset`。
    pub fn advance(&mut self, now_frame: i64) {
        assert!(
            now_frame >= self.now && now_frame <= MAX_FRAME,
            "discontinuous rolling clock; reset required"
        );
        self.now = now_frame;
        let horizon = now_frame - self.window;
        while let Some((&anchor, _)) = self.by_anchor.iter().next() {
            if anchor >= horizon {
                break;
            }
            let bucket = self.by_anchor.remove(&anchor).unwrap_or_default();
            for (key, landmark) in bucket {
                if let Some(list) = self.cells.get_mut(&key) {
                    if let Some(index) = list.iter().position(|held| *held == landmark) {
                        list.remove(index);
                    }
                    if list.is_empty() {
                        self.cells.remove(&key);
                    }
                }
                self.size = self.size.saturating_sub(1);
            }
        }
    }

    /// 记一条匹配。`reference_anchor` 是参考侧帧号（相对该录音起点），
    /// `query_anchor` 是查询侧帧号（相对会话起点），`offset = reference - query`。
    pub fn add(
        &mut self,
        track: u32,
        reference_anchor: i64,
        query_anchor: i64,
        query_end: i64,
        hash: u32,
    ) {
        if reference_anchor < 0
            || query_anchor < 0
            || query_end < query_anchor
            || query_end > MAX_FRAME
        {
            return;
        }
        if query_anchor < self.now - self.window {
            return;
        }
        if self.size >= self.budget {
            self.dropped_anchor = self.dropped_anchor.max(query_anchor);
            return;
        }
        let key = Key {
            track,
            offset: reference_anchor - query_anchor,
        };
        let landmark = Landmark {
            hash,
            anchor: query_anchor,
            end: query_end,
        };
        self.cells.entry(key).or_default().push(landmark);
        self.by_anchor
            .entry(query_anchor)
            .or_default()
            .push((key, landmark));
        self.size += 1;
    }

    pub fn top(&self, now_frame: i64, min_votes: u32, max_candidates: usize) -> Vec<Rank> {
        self.top_if(now_frame, min_votes, max_candidates, |_, _| true)
    }

    /// `valid(track, offset_frames)` 用来按库/范围预筛（上游 `top_if`）。
    pub fn top_if<F>(
        &self,
        now_frame: i64,
        min_votes: u32,
        max_candidates: usize,
        valid: F,
    ) -> Vec<Rank>
    where
        F: Fn(u32, i64) -> bool,
    {
        assert!(
            now_frame == self.now && min_votes > 0,
            "advance to query time before ranking"
        );
        if !self.complete() || max_candidates == 0 {
            return Vec::new();
        }
        let count = |key: Key| self.cells.get(&key).map_or(0usize, |list| list.len());
        let mut centers: Vec<(Key, [Option<Key>; 3], u64)> = Vec::new();
        let mut submit = |key: Key, bins: [Option<Key>; 3], upper: u64| {
            if upper >= u64::from(min_votes) && valid(key.track, key.offset) {
                centers.push((key, bins, upper));
            }
        };
        for &key in self.cells.keys() {
            let Key { track, offset } = key;
            let left = Key {
                track,
                offset: offset - 1,
            };
            let right = Key {
                track,
                offset: offset + 1,
            };
            let upper = count(left) as u64 + count(key) as u64 + count(right) as u64;
            submit(key, [Some(left), Some(key), Some(right)], upper);
            // 只有中心右侧为空时才需要用 d+2 撑一个以 d+1 为中心的三连。
            if !self.cells.contains_key(&right) {
                let far = Key {
                    track,
                    offset: offset + 2,
                };
                if self.cells.contains_key(&far) {
                    let upper = count(key) as u64 + count(far) as u64;
                    submit(right, [Some(key), None, Some(far)], upper);
                }
            }
        }
        centers.sort_by(|a, b| b.2.cmp(&a.2));

        let mut good: Vec<Rank> = Vec::new();
        let mut landmarks: Vec<Landmark> = Vec::new();
        let mut ends: Vec<i64> = Vec::new();
        let mut best_by_track: HashMap<u32, u32> = HashMap::new();
        let mut leaders: BTreeSet<(u32, u32)> = BTreeSet::new();

        for (key, bins, upper) in centers {
            if leaders.len() == max_candidates
                && upper < u64::from(leaders.iter().next().map_or(0, |&(n, _)| n))
            {
                break;
            }
            landmarks.clear();
            ends.clear();
            for bin in bins.into_iter().flatten() {
                if let Some(list) = self.cells.get(&bin) {
                    landmarks.extend(list.iter().copied().filter(|lm| lm.end <= now_frame));
                }
            }
            landmarks.sort_by_key(|lm| (lm.hash, lm.anchor, lm.end));
            landmarks.dedup();
            let mut rank = Rank {
                track: key.track,
                offset_frames: key.offset,
                votes: landmarks.len() as u32,
                distinct_hashes: 0,
                fresh_ends: 0,
                first_anchor: MAX_FRAME,
                last_anchor: 0,
                latest_end: 0,
            };
            let mut previous = u32::MAX;
            for lm in &landmarks {
                if lm.hash != previous {
                    rank.distinct_hashes += 1;
                }
                previous = lm.hash;
                if lm.end >= now_frame - self.fresh {
                    ends.push(lm.end);
                }
                rank.first_anchor = rank.first_anchor.min(lm.anchor);
                rank.last_anchor = rank.last_anchor.max(lm.anchor);
                rank.latest_end = rank.latest_end.max(lm.end);
            }
            if rank.distinct_hashes < min_votes || ends.is_empty() {
                continue;
            }
            ends.sort_unstable();
            ends.dedup();
            rank.fresh_ends = ends.len() as u32;
            good.push(rank);
            let best = best_by_track.entry(rank.track).or_insert(0);
            if rank.distinct_hashes > *best {
                leaders.remove(&(*best, rank.track));
                *best = rank.distinct_hashes;
                leaders.insert((*best, rank.track));
                if leaders.len() > max_candidates {
                    let oldest = *leaders.iter().next().expect("non-empty");
                    leaders.remove(&oldest);
                }
            }
        }

        good.sort_by(|a, b| {
            b.distinct_hashes
                .cmp(&a.distinct_hashes)
                .then(b.votes.cmp(&a.votes))
                .then(b.fresh_ends.cmp(&a.fresh_ends))
                .then(b.latest_end.cmp(&a.latest_end))
                .then(a.track.cmp(&b.track))
                .then(a.offset_frames.cmp(&b.offset_frames))
        });

        // 同轨 4 帧内的邻近 offset 是同一个声源的抖动，只留最强的那个。
        let mut result: Vec<Rank> = Vec::new();
        for rank in good {
            let duplicate = result.iter().any(|old| {
                old.track == rank.track && (old.offset_frames - rank.offset_frames).abs() <= 4
            });
            if !duplicate {
                result.push(rank);
            }
            if result.len() >= max_candidates {
                break;
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet as Set;

    /// 上游 `test_rolling_votes.cpp` 的穷举对拍：每个窗口用历史全量重算一遍，
    /// 与增量结果逐字段比较。随机源换成自带的 LCG，语义（含重复 posting）不变。
    #[test]
    fn the_incremental_count_matches_an_exhaustive_recount() {
        struct Hit {
            track: i64,
            offset: i64,
            anchor: i64,
            end: i64,
            hash: i32,
        }
        let mut random = 0x2545F4914F6CDD1Du64;
        let mut next = |bound: u64| {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            (random >> 33) % bound
        };
        let mut rolling = RollingVotes::new(16, 6, 2_000_000);
        let mut history: Vec<Hit> = Vec::new();
        for now in 0..160i64 {
            for i in 0..20u64 {
                let age = next(4) as i64;
                let anchor = (now - age).max(0);
                let track = next(4) as i64;
                let offset = next(20) as i64;
                let hash = next(9) as i32;
                history.push(Hit {
                    track,
                    offset,
                    anchor,
                    end: now,
                    hash,
                });
                rolling.add(track as u32, anchor + offset, anchor, now, hash as u32);
                if i % 3 == 0 {
                    history.push(Hit {
                        track,
                        offset,
                        anchor,
                        end: now,
                        hash,
                    });
                    rolling.add(track as u32, anchor + offset, anchor, now, hash as u32);
                }
            }
            rolling.advance(now);
            let actual = rolling.top(now, 3, 3);

            let mut expected: Vec<(i64, i64, i64, i64, i64, i64, i64, i64)> = Vec::new();
            for track in 0..4i64 {
                for offset in 0..20i64 {
                    let mut votes: Set<(i32, i64, i64)> = Set::new();
                    let mut hashes: Set<i32> = Set::new();
                    let mut ends: Set<i64> = Set::new();
                    let mut closed: Set<i64> = Set::new();
                    let mut first = 10_000i64;
                    let mut last = -1i64;
                    let mut newest = -1i64;
                    for hit in &history {
                        if hit.track == track
                            && hit.anchor >= now - 16
                            && (hit.offset - offset).abs() <= 1
                        {
                            closed.insert(hit.offset);
                            hashes.insert(hit.hash);
                            votes.insert((hit.hash, hit.anchor, hit.end));
                            if hit.end >= now - 6 {
                                ends.insert(hit.end);
                            }
                            first = first.min(hit.anchor);
                            last = last.max(hit.anchor);
                            newest = newest.max(hit.end);
                        }
                    }
                    if (!closed.contains(&offset) && closed.len() < 2)
                        || hashes.len() < 3
                        || ends.is_empty()
                    {
                        continue;
                    }
                    expected.push((
                        -(hashes.len() as i64),
                        -(votes.len() as i64),
                        -(ends.len() as i64),
                        -newest,
                        track,
                        offset,
                        first,
                        last,
                    ));
                }
            }
            expected.sort();
            let mut selected: Vec<(i64, i64, i64, i64, i64, i64, i64, i64)> = Vec::new();
            for row in expected {
                let duplicate = selected
                    .iter()
                    .any(|held| held.4 == row.4 && (held.5 - row.5).abs() <= 4);
                if !duplicate {
                    selected.push(row);
                }
                if selected.len() == 3 {
                    break;
                }
            }
            assert_eq!(
                actual.len(),
                selected.len(),
                "window {now}: candidate count"
            );
            for (rank, row) in actual.iter().zip(selected.iter()) {
                assert_eq!(
                    row,
                    &(
                        -(rank.distinct_hashes as i64),
                        -(rank.votes as i64),
                        -(rank.fresh_ends as i64),
                        -(rank.latest_end as i64),
                        rank.track as i64,
                        rank.offset_frames,
                        rank.first_anchor,
                        rank.last_anchor,
                    ),
                    "window {now}"
                );
            }
        }
    }

    /// 容量、过期、reset 与上游同一条用例。
    #[test]
    fn a_full_window_and_a_reset_behave_like_upstream() {
        let mut limited = RollingVotes::new(4, 2, 2);
        limited.add(1, 7, 1, 1, 42);
        limited.add(1, 7, 1, 1, 42);
        limited.add(1, 8, 2, 2, 43);
        limited.advance(2);
        assert!(!limited.complete(), "过期证据还在窗口里时不能算填满");
        assert!(limited.top(2, 1, 3).is_empty(), "窗口没填满不产出候选");

        limited.advance(7);
        assert!(limited.complete(), "过期证据滑出窗口后恢复");
        assert_eq!(limited.size(), 0, "按锚点过期要清空");

        limited.add(1, 1, 7, 7, 1);
        let top = limited.top(7, 1, 3);
        assert_eq!(top[0].offset_frames, -6, "offset = reference - query");

        limited.reset();
        assert_eq!(limited.size(), 0);
        assert!(limited.complete());
    }

    /// `top_if` 的预筛：被排除的轨道不能出现在结果里，哪怕它票数最高。
    #[test]
    fn a_predicate_can_keep_a_track_out_of_the_ranking() {
        let mut rolling = RollingVotes::new(8, 4, 1000);
        for frame in 0..6i64 {
            rolling.advance(frame);
            rolling.add(1, frame, frame, frame, frame as u32);
            rolling.add(2, frame, frame, frame, 100 + frame as u32);
        }
        rolling.advance(6);
        let all = rolling.top_if(6, 2, 4, |_, _| true);
        assert_eq!(all.len(), 2, "两条轨道都该出");
        let only_two = rolling.top_if(6, 2, 4, |track, _| track == 2);
        assert_eq!(only_two.len(), 1);
        assert_eq!(only_two[0].track, 2);
    }
}
