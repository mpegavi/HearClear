//! NPC 对话组与组内说话人编号。
//!
//! 每个对话组（topic）各自从 1 开始编号；同一场对话里同一个人保持同号，对话
//! 结束（空闲超时，或对话目录里下一场的开场句换了）后下一场重新从 1 开始。编号
//! 只用于显示（「路人¹：」），不参与识别。显示层每组最多保留最近两句（当前/上
//! 一句），其他对话组最多 3 组；高度由 NPC 字幕区域决定，放不下时由绘制端按优
//! 先级裁剪。

#![cfg_attr(not(windows), allow(dead_code))]

use crate::radio::{Caption, NearbyCaption};
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// 每组最多编号到 99（上标数字支持多位）；实际几乎不会用完。
const MAX_NUMBER: u8 = 99;
/// 其他对话组里的旧句在没人说话后还能保留多久（压暗显示，留着上下文）。
const GROUP_IDLE: Duration = Duration::from_secs(12);
/// 同一个对话组这么久没有句子在显示，就当作上一场对话已经说完：之后这个组
/// 再开口时编号从 1 重新开始（同一场对话里句子之间的停顿远短于这个值）。
const GROUP_IDLE_RESET: Duration = Duration::from_secs(20);
/// 每组内部最多保留的句子数；显示多少句由 NPC 区域高度决定。
const MAX_STORED_LINES: usize = 8;
/// 每组最多交给绘制端的最近句数（更旧的只留作内部去重/编号）。
const MAX_DISPLAY_LINES: usize = 6;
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
    /// (对话组, 录音) -> 当时显示的组内编号，历史句复用；按组分开存，
    /// 同一录音在不同组说话时不会互相覆盖编号。
    lines: HashMap<(u64, String), u8>,
    order: Vec<(u64, String)>,
    /// 每个对话组最近一次「开场句」（对话目录里位置 0 的录音），用来识别
    /// 同一话题的新一场对话。
    starts: HashMap<u64, String>,
}

#[derive(Default)]
struct GroupNumbers {
    speakers: HashMap<u32, u8>,
    last_seen: Option<Instant>,
}

impl NpcSpeakerNumbers {
    pub(crate) fn reset(&mut self) {
        self.groups.clear();
        self.starts.clear();
    }

    /// 给这个对话组里的说话人一个本地编号（1 开始，组内唯一；同一场对话里
    /// 固定，对话结束后下一场重新从 1 开始）。`speaker == 0` 表示未知身份，
    /// 返回 0（调用方当作没有编号）。
    pub(crate) fn number_for(&mut self, group: u64, speaker: u32, now: Instant) -> u8 {
        if speaker == 0 {
            return 0;
        }
        let state = self.groups.entry(group).or_default();
        if state
            .last_seen
            .is_some_and(|seen| now.saturating_duration_since(seen) >= GROUP_IDLE_RESET)
        {
            state.speakers.clear();
        }
        state.last_seen = Some(now);
        if let Some(number) = state.speakers.get(&speaker) {
            return *number;
        }
        let mut used = [false; 256];
        for number in state.speakers.values() {
            used[*number as usize] = true;
        }
        let number = (1..=MAX_NUMBER)
            .find(|n| !used[*n as usize])
            .unwrap_or_else(|| {
                // 同组已经用完 99 个编号：才复用当前最小的编号。
                state
                    .speakers
                    .iter()
                    .min_by_key(|(_, number)| **number)
                    .map(|(key, _)| *key)
                    .map(|key| state.speakers.remove(&key).unwrap_or(1))
                    .unwrap_or(1)
            });
        state.speakers.insert(speaker, number);
        number
    }

    /// 清掉一个对话组记住的说话人编号（不动历史句的 `lines` 映射）：
    /// 无话题的主对话在屏上完全清空后调用，下一场再开口从 1 开始。
    pub(crate) fn reset_group(&mut self, group: u64) {
        if let Some(state) = self.groups.get_mut(&group) {
            state.speakers.clear();
            state.last_seen = None;
        }
        self.starts.remove(&group);
    }

    /// 对话目录里位置 0 的句子换了（一场新的对话开始）：清掉这个组以前的
    /// 编号，让开口的人从 1 重新开始。同一句反复命中不算新的对话；已经显示过
    /// 的上一句仍按 `lines` 里的旧编号显示（旧句还在屏上压暗）。
    pub(crate) fn begin_conversation(&mut self, group: u64, audio_id: &str, now: Instant) {
        if audio_id.is_empty() {
            return;
        }
        if self.starts.get(&group).map(String::as_str) == Some(audio_id) {
            return;
        }
        self.starts.insert(group, audio_id.to_owned());
        if let Some(state) = self.groups.get_mut(&group) {
            state.speakers.clear();
            state.last_seen = Some(now);
        }
    }

    /// 记下这条录音在本组显示时的编号；历史句按 (组, audio_id) 复用。
    pub(crate) fn remember_line(&mut self, group: u64, audio_id: &str, number: u8) {
        if number == 0 || audio_id.is_empty() {
            return;
        }
        let key = (group, audio_id.to_owned());
        if !self.lines.contains_key(&key) {
            self.order.push(key.clone());
        }
        self.lines.insert(key, number);
        while self.order.len() > LINE_MEMORY {
            let oldest = self.order.remove(0);
            self.lines.remove(&oldest);
        }
    }

    /// 这条录音在任意组里的编号（最近记住的优先）；没记过就是 `None`。
    pub(crate) fn line_number(&self, audio_id: &str) -> Option<u8> {
        self.order
            .iter()
            .rev()
            .filter(|(_, id)| id == audio_id)
            .find_map(|key| self.lines.get(key).copied())
            .filter(|number| *number > 0)
    }

    /// 只在指定分组里查这条录音的编号。
    pub(crate) fn line_number_in(&self, group: u64, audio_id: &str) -> Option<u8> {
        self.lines
            .get(&(group, audio_id.to_owned()))
            .copied()
            .filter(|number| *number > 0)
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
    /// 第一次观察到这句的时刻：组内按它排先后（跨录音的 cue.start 没有先后意义）。
    first_seen: Instant,
    /// 最后一次听到说话的时刻；停下后作为压暗的上下文保留到整组空闲超时。
    last_active: Option<Instant>,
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
                line.last_active = Some(now);
            } else {
                group.lines.push(StoredLine {
                    caption: nearby.caption,
                    speaker: nearby.speaker,
                    distance: nearby.distance,
                    active: true,
                    first_seen: now,
                    last_active: Some(now),
                });
            }
        }
        for group in &mut self.groups {
            // 组内按第一次观察到的先后排（不同录音的 cue.start 都从 0 起，不能拿来排序）。
            group.lines.sort_by(|left, right| {
                left.first_seen
                    .cmp(&right.first_seen)
                    .then_with(|| left.caption.cue.start.total_cmp(&right.caption.cue.start))
            });
            // 超过内部保留数时先丢最旧的已说完句；全都在说才丢最早开口的。
            while group.lines.len() > MAX_STORED_LINES {
                let oldest_inactive = group
                    .lines
                    .iter()
                    .position(|line| !line.active);
                group.lines.remove(oldest_inactive.unwrap_or(0));
            }
            // 组距离取组内所有行（含压暗上下文）的最小距离：没人说话时也跟得上。
            if let Some(nearest) = group
                .lines
                .iter()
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

    /// 按距离由近到远取最多 `max_groups` 组；每组返回最近最多
    /// `MAX_DISPLAY_LINES` 句（正在说的点亮；刚停下、还在朗读停留时间内的
    /// 也保持点亮，过了停留时间才压暗作上下文），按观察先后从旧到新排列。
    /// 实际显示多少句由绘制端按 NPC 区域高度决定——不再固定只保留
    /// 「当前句 + 刚说完一句」。
    pub(crate) fn display(&self, max_groups: usize, now: Instant) -> Vec<DisplayGroup> {
        let mut groups: Vec<&StoredGroup> = self
            .groups
            .iter()
            .filter(|group| !group.lines.is_empty())
            .collect();
        groups.sort_by(|left, right| left.distance.total_cmp(&right.distance));
        groups.truncate(max_groups);
        groups
            .into_iter()
            .filter_map(|group| {
                let skip = group.lines.len().saturating_sub(MAX_DISPLAY_LINES);
                let lines: Vec<&StoredLine> = group.lines.iter().skip(skip).collect();
                if lines.is_empty() {
                    return None;
                }
                Some(DisplayGroup {
                    key: group.key,
                    lines: lines
                        .into_iter()
                        .map(|line| DisplayLine {
                            caption: line.caption.clone(),
                            speaker: line.speaker,
                            // 正在说，或刚停下还没过朗读停留时间：保持点亮，
                            // 保证说得快/短的句子看得清再压暗。
                            active: line.active
                                || line.last_active.is_some_and(|seen| {
                                    now.saturating_duration_since(seen)
                                        <= reading_dwell(&line.caption)
                                }),
                        })
                        .collect(),
                })
            })
            .collect()
    }
}

/// 一句刚说完的字幕保持点亮多久：按朗读时间估算（至少 2.4 秒）。
#[cfg(any(windows, test))]
fn reading_dwell(caption: &Caption) -> Duration {
    crate::caption_timing::reading_time(&caption.cue)
}

/// 非 Windows 构建不编译 `caption_timing`，按最短朗读时间兜底（只影响编译通过）。
#[cfg(not(any(windows, test)))]
fn reading_dwell(_caption: &Caption) -> Duration {
    Duration::from_secs(3)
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
            elapsed: 0.0,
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
        // 组内第三个人是 3；同一场对话里停顿一会儿再说话仍保持原编号
        assert_eq!(numbers.number_for(100, 55, now), 3);
        let later = now + Duration::from_secs(12);
        assert_eq!(numbers.number_for(100, 11, later), 1);
        assert_eq!(numbers.number_for(100, 22, later), 2);
        assert_eq!(numbers.number_for(100, 55, later), 3);
        // 第四个人拿 4，不跟之前的人混号
        assert_eq!(numbers.number_for(100, 66, later), 4);
        // 新组仍从 1 开始
        assert_eq!(numbers.number_for(300, 77, later), 1);
        // 沉默超过空闲时间：这一组当作换了一场对话，重新从 1 开始
        let much_later = later + Duration::from_secs(30);
        assert_eq!(numbers.number_for(100, 11, much_later), 1);
        assert_eq!(numbers.number_for(100, 22, much_later), 2);
        // 没说话的旧人不再占号：新来的第三个人拿 3，而不是 5
        assert_eq!(numbers.number_for(100, 77, much_later), 3);
    }

    #[test]
    fn a_new_conversation_start_restarts_that_groups_numbering() {
        let now = Instant::now();
        let mut numbers = NpcSpeakerNumbers::default();
        numbers.begin_conversation(43, "audio_open_a", now);
        assert_eq!(numbers.number_for(43, 11, now), 1);
        assert_eq!(numbers.number_for(43, 22, now), 2);
        numbers.remember_line(43, "audio_open_a", 1);
        assert_eq!(numbers.line_number_in(43, "audio_open_a"), Some(1));
        // 同一句反复命中不算新的对话
        numbers.begin_conversation(43, "audio_open_a", now + Duration::from_secs(1));
        assert_eq!(numbers.number_for(43, 11, now + Duration::from_secs(1)), 1);
        // 下一场的开场句换了：编号重新从 1 开始；上一场已显示过的句子仍保留它的
        // 编号（还在屏上压暗的那句不丢编号）
        numbers.begin_conversation(43, "audio_open_b", now + Duration::from_secs(2));
        assert_eq!(numbers.line_number_in(43, "audio_open_a"), Some(1));
        assert_eq!(numbers.number_for(43, 33, now + Duration::from_secs(2)), 1);
        assert_eq!(numbers.number_for(43, 44, now + Duration::from_secs(2)), 2);
        // 别的组不受影响
        numbers.begin_conversation(17, "audio_other", now);
        assert_eq!(numbers.number_for(17, 55, now + Duration::from_secs(2)), 1);
        numbers.begin_conversation(43, "audio_open_c", now + Duration::from_secs(3));
        assert_eq!(numbers.number_for(17, 55, now + Duration::from_secs(3)), 1);
    }

    #[test]
    fn reset_group_restarts_numbering_without_forgetting_lines() {
        let now = Instant::now();
        let mut numbers = NpcSpeakerNumbers::default();
        assert_eq!(numbers.number_for(100, 11, now), 1);
        assert_eq!(numbers.number_for(100, 22, now), 2);
        numbers.remember_line(100, "audio_a", 1);
        numbers.reset_group(100);
        // 下一场从 1 重新开始，但已显示过的历史句编号还在。
        assert_eq!(numbers.number_for(100, 11, now), 1);
        assert_eq!(numbers.line_number_in(100, "audio_a"), Some(1));
        // 其它组不受影响。
        assert_eq!(numbers.number_for(200, 33, now), 1);
        numbers.reset_group(100);
        assert_eq!(numbers.number_for(200, 33, now), 1);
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
    fn groups_keep_hot_lines_in_spoken_order_and_mark_active_speakers() {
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
        let listed = groups.display(MAX_OTHER_GROUPS, now);
        assert_eq!(listed.len(), 2);
        // 距离近的在前；同一组内按开口时间从旧到新
        assert_eq!(listed[0].key, 20);
        assert_eq!(listed[0].lines[0].caption.audio_id, "b");
        assert_eq!(listed[0].lines[1].caption.audio_id, "c");
        assert_eq!(listed[1].key, 10);
        // 第二拍只有 b 还在说：c 刚停下、还在朗读停留时间内 → 仍点亮。
        let later = now + Duration::from_secs(1);
        groups.observe(
            later,
            [
                (20, nearby("b", 0.0, 2, 2.0)),
                (10, nearby("a", 0.0, 1, 5.0)),
            ],
        );
        let listed = groups.display(MAX_OTHER_GROUPS, later);
        let near = &listed[0].lines;
        assert!(near.iter().any(|line| line.caption.audio_id == "c" && line.active));
        assert!(near.iter().any(|line| line.caption.audio_id == "b" && line.active));
        // 过了朗读停留时间（最短 2.4 秒）才压暗，但仍作为上下文保留。
        // 先喂一拍「都不在说」的探针（生产里每拍都喂，active 标记才会落下）。
        let settled = later + Duration::from_secs(3);
        groups.observe(settled, []);
        let listed = groups.display(MAX_OTHER_GROUPS, settled);
        let near = &listed[0].lines;
        assert!(near.iter().any(|line| line.caption.audio_id == "c" && !line.active));
        assert!(near.iter().any(|line| line.caption.audio_id == "b" && !line.active));
        // 朗读停留时间和 idle 都过去后整组收起
        groups.observe(now + Duration::from_secs(30), []);
        assert!(groups.display(MAX_OTHER_GROUPS, now).is_empty());
        // 最多 3 组
        let mut many = NpcGroups::default();
        many.observe(
            now,
            (0..5u64).map(|index| (index, nearby("x", index as f64, index as u32 + 1, index as f32))),
        );
        assert_eq!(many.display(MAX_OTHER_GROUPS, now).len(), 3);
    }

    #[test]
    fn groups_show_recent_context_lines_not_just_two_in_observation_order() {
        let now = Instant::now();
        let mut groups = NpcGroups::default();
        for (index, id) in ["a", "b", "c", "d"].iter().enumerate() {
            let mut line = nearby(id, 0.0, 1, 4.0);
            // 不同录音的 cue.start 没有先后意义；组内应按观察先后排。
            line.caption.cue.start = (3 - index) as f64;
            groups.observe(now + Duration::from_millis(index as u64 * 500), [(7, line)]);
        }
        let shown = groups.display(MAX_OTHER_GROUPS, now + Duration::from_secs(2));
        let ids: Vec<_> = shown[0]
            .lines
            .iter()
            .map(|line| line.caption.audio_id.as_str())
            .collect();
        assert_eq!(ids, ["a", "b", "c", "d"]);
        // 都在朗读停留时间内：正在说的和刚停下的都点亮。
        assert!(shown[0].lines.iter().all(|line| line.active));
        // 过了朗读停留时间（最短 2.4 秒）后全部压暗，但仍作上下文保留。
        // 先喂一拍「都不在说」的探针（生产里每拍都喂，active 标记才会落下）。
        groups.observe(now + Duration::from_secs(5), []);
        let settled = groups.display(MAX_OTHER_GROUPS, now + Duration::from_secs(5));
        assert!(settled[0].lines.iter().all(|line| !line.active));
        // 整组空闲超过 GROUP_IDLE 后收起。
        groups.observe(now + Duration::from_secs(20), []);
        assert!(groups
            .display(MAX_OTHER_GROUPS, now + Duration::from_secs(20))
            .is_empty());
    }

    #[test]
    fn a_third_simultaneous_speaker_is_kept_in_order() {
        let now = Instant::now();
        let mut groups = NpcGroups::default();
        groups.observe(
            now,
            [
                (7, nearby("a", 0.0, 1, 3.0)),
                (7, nearby("b", 1.0, 2, 3.5)),
            ],
        );
        groups.observe(
            now + Duration::from_secs(1),
            [
                (7, nearby("a", 0.0, 1, 3.0)),
                (7, nearby("b", 1.0, 2, 3.5)),
                (7, nearby("c", 2.0, 3, 4.0)),
            ],
        );
        let shown = groups.display(MAX_OTHER_GROUPS, now);
        let ids: Vec<_> = shown[0]
            .lines
            .iter()
            .map(|line| line.caption.audio_id.as_str())
            .collect();
        // 三个同时在说的人都保留，按开口顺序排列；高度不够时绘制端从前面取
        assert_eq!(ids, ["a", "b", "c"]);
        assert!(shown[0].lines.iter().all(|line| line.active));
    }
}
