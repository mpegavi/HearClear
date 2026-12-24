//! NPC 说话人编号：同一场对话里的路人按出现顺序给 1..=9，人走开/一段时间不说就回收。
//!
//! 编号只用于显示（「路人¹：」），不参与识别。身份来自探针的 ped 句柄折叠
//! （`GameSpeech.speaker`）；没有探针身份（指纹命中）的行没有编号，显示原来的
//! 「路人：」。历史句已经没有实时说话人了，按当时显示这条录音时记下的编号复用。

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// 最多同时编号到 9（上标数字 ¹..⁹）。
const MAX_NUMBER: u8 = 9;
/// 一个说话人多久没再出现就回收编号。
const EXPIRE: Duration = Duration::from_secs(12);
/// 记住最近多少条历史录音的编号。
const LINE_MEMORY: usize = 128;

#[derive(Default)]
pub(crate) struct NpcSpeakerNumbers {
    /// speaker key -> (编号, 最后一次出现)
    active: HashMap<u32, (u8, Instant)>,
    /// audio_id -> 编号（历史句复用）
    lines: HashMap<String, u8>,
    order: Vec<String>,
}

impl NpcSpeakerNumbers {
    /// 给这个说话人一个编号（已有就沿用并刷新时间）。`speaker == 0` 表示未知
    /// 身份，返回 `0`（调用方当作没有编号）。
    pub(crate) fn number_for(&mut self, speaker: u32, now: Instant) -> u8 {
        if speaker == 0 {
            return 0;
        }
        self.expire(now);
        if let Some((number, seen)) = self.active.get_mut(&speaker) {
            *seen = now;
            return *number;
        }
        let mut used = [false; 10];
        for (number, _) in self.active.values() {
            if (*number as usize) < used.len() {
                used[*number as usize] = true;
            }
        }
        let number = if let Some(free) = (1..=MAX_NUMBER).find(|n| !used[*n as usize]) {
            free
        } else {
            // 同时说话的人超过 9 个：抢最久没出现的那个编号。
            let stale = self
                .active
                .iter()
                .min_by_key(|(_, (_, seen))| *seen)
                .map(|(key, (number, _))| (*key, *number));
            match stale {
                Some((key, number)) => {
                    self.active.remove(&key);
                    number
                }
                None => 1,
            }
        };
        self.active.insert(speaker, (number, now));
        number
    }

    /// 记下这条录音显示时的编号，历史句按 audio_id 复用。
    pub(crate) fn remember_line(&mut self, audio_id: &str, number: u8) {
        if number == 0 || audio_id.is_empty() {
            return;
        }
        if !self.lines.contains_key(audio_id) {
            self.order.push(audio_id.to_owned());
        }
        self.lines.insert(audio_id.to_owned(), number);
        while self.order.len() > LINE_MEMORY {
            let oldest = self.order.remove(0);
            self.lines.remove(&oldest);
        }
    }

    /// 历史句的编号；没记过就是 `None`。
    pub(crate) fn line_number(&self, audio_id: &str) -> Option<u8> {
        self.lines.get(audio_id).copied().filter(|number| *number > 0)
    }

    fn expire(&mut self, now: Instant) {
        self.active
            .retain(|_, (_, seen)| now.saturating_duration_since(*seen) <= EXPIRE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speakers_get_stable_numbers_and_expire() {
        let start = Instant::now();
        let mut numbers = NpcSpeakerNumbers::default();
        assert_eq!(numbers.number_for(0, start), 0);
        assert_eq!(numbers.number_for(11, start), 1);
        assert_eq!(numbers.number_for(22, start), 2);
        // 同一个说话人再出现：编号不变。
        assert_eq!(numbers.number_for(11, start + Duration::from_secs(3)), 1);
        assert_eq!(numbers.number_for(33, start + Duration::from_secs(3)), 3);
        // 11 一直在说（过期前又出现）：仍是 1。
        assert_eq!(numbers.number_for(11, start + Duration::from_secs(10)), 1);
        let later = start + Duration::from_secs(20);
        assert_eq!(numbers.number_for(11, later), 1);
        // 22 超过 12 秒没再出现：编号 2 回收给新人。
        assert_eq!(numbers.number_for(44, later), 2);
    }

    #[test]
    fn line_numbers_are_remembered_for_history() {
        let mut numbers = NpcSpeakerNumbers::default();
        numbers.remember_line("audio_1_00000001", 2);
        assert_eq!(numbers.line_number("audio_1_00000001"), Some(2));
        assert_eq!(numbers.line_number("audio_missing"), None);
        numbers.remember_line("audio_1_00000001", 0);
        assert_eq!(numbers.line_number("audio_1_00000001"), Some(2));
        // 超出容量后最旧的记录被挤掉。
        for index in 0..(LINE_MEMORY + 4) {
            numbers.remember_line(&format!("audio_x_{index:08}"), 1);
        }
        assert_eq!(numbers.line_number("audio_1_00000001"), None);
        assert_eq!(
            numbers.line_number(&format!("audio_x_{:08}", LINE_MEMORY + 3)),
            Some(1)
        );
    }
}
