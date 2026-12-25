//! NPC 对话组与组内说话人编号。
//!
//! 每个对话组（topic）各自从 1 开始编号；同一个人在本组内保持同号。编号只用于
//! 显示（「路人¹：」），不参与识别。显示层每组最多保留最近两句（当前/上一句），
//! 其他对话组最多 3 组；高度由 NPC 字幕区域决定，放不下时由绘制端按优先级裁剪。

#![cfg_attr(not(windows), allow(dead_code))]

use crate::radio::{Caption, NearbyCaption};
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// 每组最多同时编号到 9（上标数字 ¹..⁹）。
const MAX_NUMBER: u8 = 9;
/// 一个对话组多久没有任何活动就回收整组的编号。
const GROUP_EXPIRE: Duration = Duration::from_secs(12);
/// 其他对话组里的旧句在没人说话后还能保留多久（压暗显示）。
const GROUP_IDLE: Duration = Duration::from_secs(4);
/// 每组最多保留的句子数（当前句 + 上一句）。
pub(crate) const MAX_GROUP_LINES: usize = 2;
/// 主对话之外最多显示几组其他对话。
pub(crate) const MAX_OTHER_GROUPS: usize = 3;
/// 记住最近多少条历史录音的组内编号。
const LINE_MEMORY: usize = 256;

/// 没有对话目录 topic 时，主对话使用这个分组键（不会与其他键冲突）。
pub(crate) const MAIN_GROUP: u64 = u64::MAX;

/// 其他对话组的键：优先用对话目录的 topic；没有目录时按说话人分开。
pub(crate) fn other_group_key(topic: Option<u32>, speaker: u32) -> u64 {
    match topic {
        Some(topic) => u64::from(topic),
        None => 0x1_0000_0000 | u64::from(speaker),
    }
}

#[derive(Default)]
pub(crate) struct NpcSpeakerNumbers {
    /// 每个对话组自己的编号表：说话人 -> (组内编号, 最后一次出现)。
    groups: HashMap<u64, GroupNumbers>,
    /// 录音 -> (所属对话组, 当时显示的组内编号)，历史句复用。
    lines: HashMap<String, (u64, u8)>,
    order: Vec<String>,
}

#[derive(Default)]
struct GroupNumbers {
    speakers: HashMap<u32, (u8, Instant)>,
    last_seen: Option<Instant>,
}

impl NpcSpeakerNumbers {
    pub(crate) fn reset(&mut self) {
        self.groups.clear();
    }

    /// 给这个对话组里的说话人一个本地编号（1 开始，组内唯一）。`speaker == 0`
    /// 表示未知身份，返回 0（调用方当作没有编号）。
    pub(crate) fn number_for(&mut self, group: u64, speaker: u32, now: Instant) -> u8 {
        if speaker == 0 {
            return 0;
        }
        self.expire(now);
        let state = self.groups.entry(group).or_default();
        state.last_seen = Some(now);
        if let Some((number, seen)) = state.speakers.get_mut(&speaker) {
            *seen = now;
            return *number;
        }
        let mut used = [false; 10];
        for (number, _) in state.speakers.values() {
            if (*number as usize) < used.len() {
                used[*number as usize] = true;
            }
        }
        let number = if let Some(free) = (1..=MAX_NUMBER).find(|n| !used[*n as usize]) {
            free
        } else {
            // 同组同时说话的人超过 9 个：抢本组最久没出现的那个编号。
            let stale = state
                .speakers
                .iter()
                .min_by_key(|(_, (_, seen))| *seen)
                .map(|(key, (number, _))| (*key, *number));
            match stale {
                Some((key, number)) => {
                    state.speakers.remove(&key);
                    number
                }
                None => 1,
            }
        };
        state.speakers.insert(speaker, (number, now));
        number
    }

    /// 记下这条录音在本组显示时的编号；历史句按 audio_id 复用。
    pub(crate) fn remember_line(&mut self, group: u64, audio_id: &str, number: u8) {
        if number == 0 || audio_id.is_empty() {
            return;
        }
        if !self.lines.contains_key(audio_id) {
            self.order.push(audio_id.to_owned());
        }
        self.lines.insert(audio_id.to_owned(), (group, number));
        while self.order.len() > LINE_MEMORY {
            let oldest = self.order.remove(0);
            self.lines.remove(&oldest);
        }
    }

    /// 历史句的编号；没记过就是 `None`。
    pub(crate) fn line_number(&self, audio_id: &str) -> Option<u8> {
        self.lines
            .get(audio_id)
            .map(|(_, number)| *number)
            .filter(|number| *number > 0)
    }

    /// 只在指定分组里查这条录音的编号。
    pub(crate) fn line_number_in(&self, group: u64, audio_id: &str) -> Option<u8> {
        self.lines
            .get(audio_id)
            .filter(|(saved, _)| *saved == group)
            .map(|(_, number)| *number)
            .filter(|number| *number > 0)
    }

    fn expire(&mut self, now: Instant) {
        self.groups.retain(|_, group| {
            group
                .last_seen
                .is_some_and(|seen| now.saturating_duration_since(seen) <= GROUP_EXPIRE)
        });
    }
}

/// 其他对话组显示出来的一行。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DisplayLine {
    pub caption: Caption,
    pub speaker: u32,
    /// 探针此刻是否还听到这个说话人在说这句（正在说 → 点亮）。
    pub active: bool,
}

/// 一组其他对话；`lines` 按最新在前排列（[0] 当前句，[1] 上一句）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DisplayGroup {
    pub key: u64,
    pub lines: Vec<DisplayLine>,
}

#[derive(Clone, Debug)]
struct StoredLine {
    caption: Caption,
    speaker: u32,
    distance: f32,
    active: bool,
}

#[derive(Clone, Debug)]
struct StoredGroup {
    key: u64,
    distance: f32,
    lines: Vec<StoredLine>,
    last_active: Option<Instant>,
}

/// 其他对话组的显示状态：每组最多保留两句，正在说话的标记 active；没人说之后
/// 旧句压暗保留一小段时间，整组太久没活动就丢掉。
#[derive(Default)]
pub(crate) struct NpcGroups {
    groups: Vec<StoredGroup>,
}

impl NpcGroups {
    pub(crate) fn reset(&mut self) {
        self.groups.clear();
    }

    /// 这个分组升成主对话（或不再算作「另一场对话」）时丢掉它保留的旧句，
    /// 避免同一句同时出现在主对话和另一场对话里。
    pub(crate) fn forget(&mut self, key: u64) {
        self.groups.retain(|group| group.key != key);
    }

    /// 用这一拍探针里还在说话的其他对话候选刷新各组。
    pub(crate) fn observe(
        &mut self,
        now: Instant,
        active: impl IntoIterator<Item = (u64, NearbyCaption)>,
    ) {
        for group in &mut self.groups {
            for line in &mut group.lines {
                line.active = false;
            }
        }
        for (key, nearby) in active {
            let group = match self.groups.iter_mut().find(|group| group.key == key) {
                Some(group) => group,
                None => {
                    self.groups.push(StoredGroup {
                        key,
                        distance: nearby.distance,
                        lines: Vec::new(),
                        last_active: Some(now),
                    });
                    self.groups.last_mut().expect("just pushed")
                }
            };
            group.last_active = Some(now);
            if let Some(line) = group
                .lines
                .iter_mut()
                .find(|line| same_caption(&line.caption, &nearby.caption))
            {
                line.speaker = nearby.speaker;
                line.distance = nearby.distance;
                line.active = true;
            } else {
                group.lines.push(StoredLine {
                    caption: nearby.caption,
                    speaker: nearby.speaker,
                    distance: nearby.distance,
                    active: true,
                });
            }
        }
        for group in &mut self.groups {
            group
                .lines
                .sort_by(|left, right| left.caption.cue.start.total_cmp(&right.caption.cue.start));
            if group.lines.len() > MAX_GROUP_LINES {
                let drop = group.lines.len() - MAX_GROUP_LINES;
                group.lines.drain(0..drop);
            }
            if let Some(nearest) = group
                .lines
                .iter()
                .filter(|line| line.active)
                .map(|line| line.distance)
                .min_by(f32::total_cmp)
            {
                group.distance = nearest;
            }
        }
        self.groups.retain(|group| {
            let any_active = group.lines.iter().any(|line| line.active);
            any_active
                || group.last_active.is_some_and(|seen| {
                    now.saturating_duration_since(seen) <= GROUP_IDLE
                })
        });
    }

    /// 按距离由近到远取最多 `max_groups` 组；每组内部按最新在前排列。
    pub(crate) fn display(&self, max_groups: usize) -> Vec<DisplayGroup> {
        let mut groups: Vec<&StoredGroup> = self
            .groups
            .iter()
            .filter(|group| !group.lines.is_empty())
            .collect();
        groups.sort_by(|left, right| left.distance.total_cmp(&right.distance));
        groups.truncate(max_groups);
        groups
            .into_iter()
            .map(|group| {
                let mut lines: Vec<&StoredLine> = group.lines.iter().collect();
                lines.sort_by(|left, right| {
                    right.caption.cue.start.total_cmp(&left.caption.cue.start)
                });
                DisplayGroup {
                    key: group.key,
                    lines: lines
                        .into_iter()
                        .map(|line| DisplayLine {
                            caption: line.caption.clone(),
                            speaker: line.speaker,
                            active: line.active,
                        })
                        .collect(),
                }
            })
            .collect()
    }
}

fn same_caption(left: &Caption, right: &Caption) -> bool {
    left.audio_id == right.audio_id && (left.cue.start - right.cue.start).abs() <= 0.05
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::radio::Cue;

    fn caption(id: &str, start: f64, text: &str) -> Caption {
        Caption {
            audio_id: id.into(),
            cue: Cue {
                start,
                end: start + 1.0,
                source: text.into(),
                translation: String::new(),
                speaker: String::new(),
            },
            podcast: false,
            predicted: false,
        }
    }

    fn nearby(id: &str, start: f64, speaker: u32, distance: f32) -> NearbyCaption {
        NearbyCaption {
            caption: caption(id, start, id),
            speaker,
            distance,
        }
    }

    #[test]
    fn each_group_numbers_speakers_from_one() {
        let now = Instant::now();
        let mut numbers = NpcSpeakerNumbers::default();
        assert_eq!(numbers.number_for(100, 0, now), 0);
        assert_eq!(numbers.number_for(100, 11, now), 1);
        assert_eq!(numbers.number_for(100, 22, now), 2);
        assert_eq!(numbers.number_for(100, 11, now + Duration::from_secs(3)), 1);
        // 另一组也从 1 开始，互不影响
        assert_eq!(numbers.number_for(200, 33, now), 1);
        assert_eq!(numbers.number_for(200, 44, now), 2);
        // 组内第三个人是 3
        assert_eq!(numbers.number_for(100, 55, now), 3);
        // 超过 12 秒没活动的组回收，重新从 1 开始
        let later = now + Duration::from_secs(20);
        assert_eq!(numbers.number_for(100, 11, later), 1);
    }

    #[test]
    fn line_numbers_are_remembered_per_group() {
        let mut numbers = NpcSpeakerNumbers::default();
        numbers.remember_line(100, "audio_1_00000001", 2);
        assert_eq!(numbers.line_number("audio_1_00000001"), Some(2));
        assert_eq!(numbers.line_number_in(100, "audio_1_00000001"), Some(2));
        assert_eq!(numbers.line_number_in(200, "audio_1_00000001"), None);
        assert_eq!(numbers.line_number("audio_missing"), None);
        numbers.remember_line(100, "audio_1_00000001", 0);
        assert_eq!(numbers.line_number("audio_1_00000001"), Some(2));
        for index in 0..(LINE_MEMORY + 4) {
            numbers.remember_line(100, &format!("audio_x_{index:08}"), 1);
        }
        assert_eq!(numbers.line_number("audio_1_00000001"), None);
        assert_eq!(
            numbers.line_number(&format!("audio_x_{:08}", LINE_MEMORY + 3)),
            Some(1)
        );
    }

    #[test]
    fn groups_keep_two_lines_and_mark_active_speakers() {
        let now = Instant::now();
        let mut groups = NpcGroups::default();
        groups.observe(
            now,
            [
                (10, nearby("a", 0.0, 1, 5.0)),
                (20, nearby("b", 0.0, 2, 2.0)),
                (20, nearby("c", 3.0, 3, 2.0)),
            ],
        );
        let listed = groups.display(MAX_OTHER_GROUPS);
        assert_eq!(listed.len(), 2);
        // 距离近的在前
        assert_eq!(listed[0].key, 20);
        assert_eq!(listed[0].lines[0].caption.audio_id, "c");
        assert_eq!(listed[0].lines[1].caption.audio_id, "b");
        assert_eq!(listed[1].key, 10);
        // 第二拍只有 b 还在说：c 变暗、b 保持，a 也变暗
        let later = now + Duration::from_secs(1);
        groups.observe(
            later,
            [
                (20, nearby("b", 0.0, 2, 2.0)),
                (10, nearby("a", 0.0, 1, 5.0)),
            ],
        );
        let listed = groups.display(MAX_OTHER_GROUPS);
        let near = &listed[0].lines;
        assert!(near.iter().any(|line| line.caption.audio_id == "c" && !line.active));
        assert!(near.iter().any(|line| line.caption.audio_id == "b" && line.active));
        // 没人说之后保留一小段时间，再由数量上限限制组数
        groups.observe(now + Duration::from_secs(3), []);
        assert_eq!(groups.display(MAX_OTHER_GROUPS).len(), 2);
        assert!(groups
            .display(MAX_OTHER_GROUPS)
            .iter()
            .all(|group| group.lines.iter().all(|line| !line.active)));
        // 最多 3 组
        let mut many = NpcGroups::default();
        many.observe(
            now,
            (0..5u64).map(|index| (index, nearby("x", index as f64, index as u32 + 1, index as f32))),
        );
        assert_eq!(many.display(MAX_OTHER_GROUPS).len(), 3);
    }
}
