use crate::{
    radio::{Caption, Channel, Cue},
    settings::CaptionHistory,
};
use std::time::Duration;

pub fn reading_time(cue: &Cue) -> Duration {
    let length = |text: &str| {
        text.chars()
            .filter(|character| !character.is_whitespace())
            .map(|character| if character.is_ascii() { 0.42 } else { 1.0 })
            .sum::<f64>()
    };
    let units = length(&cue.source).max(length(&cue.translation));
    Duration::from_secs_f64((1.15 + units / 6.0).clamp(2.4, 7.0))
}

/// 历史旧句在内存里最多保留的句数（最近的在前）。
pub const MAX_HISTORY: usize = 8;

/// 「保留」模式下，当前句到期（`hide_after`）之后历史旧句还能停留在屏幕上的时长（秒）。
/// 超过这个时间仍没有新句就清空历史、隐藏窗口，不会永久残留。
pub const HISTORY_KEEP_SECONDS: f64 = 25.0;

#[derive(Default)]
pub struct StableCaption {
    shown: Option<Caption>,
    waiting: Option<(Caption, f64)>,
    /// 聊天式历史：被新句替换下来的旧句，最近的在前（`[0]` 紧挨当前句上方），
    /// 最多保留 `MAX_HISTORY` 句。清除模式（默认）下当前句到期时整段清空；
    /// 保留模式下继续留到 `hide_after + HISTORY_KEEP_SECONDS`。
    history: Vec<Caption>,
    replace_after: f64,
    hide_after: f64,
}

impl StableCaption {
    /// 当前句之前的历史旧句，最近的在前，供显示层按字幕带高度决定画几行。
    pub fn history(&self) -> Vec<Caption> {
        self.history.clone()
    }

    pub fn present(
        &mut self,
        next: Option<Caption>,
        now: f64,
        channel: Channel,
        history_mode: CaptionHistory,
    ) -> Option<Caption> {
        if let Some(next) = next {
            if self.shown.as_ref() == Some(&next) {
                self.waiting = None;
                self.hide_after = self.hide_after.max(now + 0.45);
            } else {
                self.waiting = Some((next, now));
            }
        }
        // Keep a short cue that was seen while the previous one was still readable.
        // In a burst, the most recent line takes precedence over older queued lines.
        // 阈值 0.65→1.2：警频一句本来就慢，稍长一点的等待不该把中间那句直接抹掉。
        if self
            .waiting
            .as_ref()
            .is_some_and(|(_, seen)| now - seen > 1.2)
        {
            self.waiting = None;
        }
        if now >= self.replace_after {
            if let Some((caption, _)) = self.waiting.take() {
                let read = reading_time(&caption.cue).as_secs_f64();
                // One hold length per channel, no second private formula.
                //
                // Police shares `police_feed::reading_seconds`, the same floor the
                // multi-line feed uses, so the single "latest" line and the feed
                // can never disagree on how long a broadcast stays up.
                //
                // Dialogue binds its tail to the utterance itself: a line spoken
                // slowly must not vanish mid-sentence just because its text is
                // short. This is upstream's `valid_until = cue end`, floored by
                // the reading estimate so a fast, text-heavy line still has time.
                let hold = if channel == Channel::Police {
                    crate::police_feed::reading_seconds(&caption)
                } else {
                    let voice = (caption.cue.end - caption.cue.start).max(0.0);
                    read.max(voice).min(60.0)
                };
                let minimum = if channel == Channel::Police {
                    // 换屏最小间隔 1.2~1.8 → 0.8~1.2：警频 hold ≥4 s，旧下限 1.8 s 等于
                    // 每句固定压 1.8 s 才换屏，叠加识别本身的延迟就是「慢一拍」。
                    (hold * 0.5).clamp(0.8, 1.2)
                } else {
                    (read * 0.45).clamp(0.85, 1.45)
                };
                self.replace_after = now + minimum;
                // 新句替换当前句时把旧句推进历史（最近的在前，最多 8 句）。
                // 警频保持原来的单行语义，不进历史。
                if channel != Channel::Police && now < self.hide_after {
                    if let Some(previous) = self.shown.take() {
                        self.history.insert(0, previous);
                        self.history.truncate(MAX_HISTORY);
                    }
                }
                self.hide_after = now + hold;
                self.shown = Some(caption);
            }
        }
        if now >= self.hide_after {
            self.shown = None;
            match history_mode {
                // 默认：停顿超过当前句 hold 就整段清空（原有行为）。
                CaptionHistory::Clear => self.history.clear(),
                // 保留：当前句退场后历史继续留在屏幕上，但只多留固定时长；
                // 从 hide_after 起算超过 HISTORY_KEEP_SECONDS 仍无新句就清空。
                CaptionHistory::Keep => {
                    if now >= self.hide_after + HISTORY_KEEP_SECONDS {
                        self.history.clear();
                    }
                }
            }
        }
        self.shown.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caption(text: &str) -> Caption {
        Caption {
            audio_id: text.into(),
            cue: Cue {
                start: 0.0,
                end: 0.4,
                source: text.into(),
                translation: String::new(),
                speaker: String::new(),
            },
            podcast: false,
            predicted: false,
        }
    }

    /// A short line spoken slowly: the text estimate is shorter than the voice.
    fn slow_caption(text: &str, end: f64) -> Caption {
        Caption {
            audio_id: text.into(),
            cue: Cue {
                start: 0.0,
                end,
                source: text.into(),
                translation: String::new(),
                speaker: String::new(),
            },
            podcast: false,
            predicted: false,
        }
    }

    use crate::settings::CaptionHistory::{Clear, Keep};

    #[test]
    fn a_slow_police_line_stays_until_its_voice_ends() {
        let mut stage = StableCaption::default();
        // Ten seconds of voice for six characters: reading alone would ask for
        // about five seconds and the line would vanish mid-sentence.
        let slow = slow_caption("收到收到", 10.0);
        assert_eq!(
            stage.present(Some(slow.clone()), 0.0, Channel::Police, Clear),
            Some(slow.clone())
        );
        assert_eq!(
            stage.present(None, 11.9, Channel::Police, Clear),
            Some(slow.clone())
        );
        assert_eq!(stage.present(None, 12.1, Channel::Police, Clear), None);
    }

    #[test]
    fn fast_dialogue_shows_first_immediately_and_catches_up_without_a_backlog() {
        let mut stage = StableCaption::default();
        let present = |stage: &mut StableCaption, text: Option<&str>, time| {
            stage.present(text.map(caption), time, Channel::Npc, Clear)
        };
        assert_eq!(
            present(&mut stage, Some("first"), 0.0),
            Some(caption("first"))
        );
        assert_eq!(
            present(&mut stage, Some("second"), 0.3),
            Some(caption("first"))
        );
        assert_eq!(
            present(&mut stage, Some("latest"), 0.7),
            Some(caption("first"))
        );
        // 还没替换当前句：历史为空（"second" 只是被更新的等待句顶掉）。
        assert!(stage.history().is_empty());
        assert_eq!(present(&mut stage, None, 1.1), Some(caption("latest")));
        // 旧 shown 进入历史，不再 1.8 秒过期，留到当前句到期。
        assert_eq!(stage.history(), vec![caption("first")]);
        assert_eq!(present(&mut stage, None, 2.9), Some(caption("latest")));
        assert_eq!(stage.history(), vec![caption("first")]);
        assert_eq!(present(&mut stage, None, 3.6), None);
        assert!(stage.history().is_empty());
    }

    #[test]
    fn history_keeps_the_eight_most_recent_previous_lines() {
        let mut stage = StableCaption::default();
        let present = |stage: &mut StableCaption, text: &str, time| {
            stage.present(Some(caption(text)), time, Channel::Npc, Clear)
        };
        // 0.0 显示第一句，之后每 1.2s 替换一次（最小间隔 1.08s）。
        assert_eq!(present(&mut stage, "line0", 0.0), Some(caption("line0")));
        for index in 1..=10 {
            let text = format!("line{index}");
            let now = index as f64 * 1.2;
            assert_eq!(present(&mut stage, &text, now), Some(caption(&text)));
        }
        // 当前句 line10，历史保留最近 8 句 line9..line2（最近的在前）。
        let history = stage.history();
        assert_eq!(history.len(), MAX_HISTORY);
        assert_eq!(history[0], caption("line9"));
        assert_eq!(history[7], caption("line2"));
    }

    #[test]
    fn history_clears_when_the_current_line_expires() {
        let mut stage = StableCaption::default();
        assert_eq!(
            stage.present(Some(caption("old")), 0.0, Channel::Npc, Clear),
            Some(caption("old"))
        );
        assert_eq!(
            stage.present(Some(caption("new")), 1.2, Channel::Npc, Clear),
            Some(caption("new"))
        );
        assert_eq!(stage.history(), vec![caption("old")]);
        // 当前句 hold 2.4s：1.2 + 2.4 = 3.6 到期，历史跟着清空。
        assert_eq!(
            stage.present(None, 3.5, Channel::Npc, Clear),
            Some(caption("new"))
        );
        assert_eq!(stage.history(), vec![caption("old")]);
        assert_eq!(stage.present(None, 3.7, Channel::Npc, Clear), None);
        assert!(stage.history().is_empty());
    }

    #[test]
    fn keep_mode_retains_history_after_the_current_line_expires() {
        let mut stage = StableCaption::default();
        assert_eq!(
            stage.present(Some(caption("old")), 0.0, Channel::Npc, Keep),
            Some(caption("old"))
        );
        assert_eq!(
            stage.present(Some(caption("new")), 1.2, Channel::Npc, Keep),
            Some(caption("new"))
        );
        assert_eq!(stage.history(), vec![caption("old")]);
        // 当前句 hold 2.4s：3.6 到期后当前句消失，但历史保留在屏幕上。
        assert_eq!(stage.present(None, 3.7, Channel::Npc, Keep), None);
        assert_eq!(stage.history(), vec![caption("old")]);
        // 保留超时前一刻仍在；从 hide_after 起算超过 HISTORY_KEEP_SECONDS 才清空。
        let deadline = 3.6 + HISTORY_KEEP_SECONDS;
        assert_eq!(
            stage.present(None, deadline - 0.1, Channel::Npc, Keep),
            None
        );
        assert_eq!(stage.history(), vec![caption("old")]);
        assert_eq!(
            stage.present(None, deadline + 0.1, Channel::Npc, Keep),
            None
        );
        assert!(stage.history().is_empty());
    }

    #[test]
    fn keep_mode_lets_a_new_line_continue_the_retained_history() {
        let mut stage = StableCaption::default();
        assert_eq!(
            stage.present(Some(caption("old")), 0.0, Channel::Npc, Keep),
            Some(caption("old"))
        );
        assert_eq!(
            stage.present(Some(caption("new")), 1.2, Channel::Npc, Keep),
            Some(caption("new"))
        );
        // 停顿：当前句退场，历史保留（"old" 仍在）。
        assert_eq!(stage.present(None, 3.7, Channel::Npc, Keep), None);
        assert_eq!(stage.history(), vec![caption("old")]);
        // 新句在保留超时前到来：直接成为当前句（原亮度），历史继续留在上面。
        assert_eq!(
            stage.present(Some(caption("later")), 6.0, Channel::Npc, Keep),
            Some(caption("later"))
        );
        assert_eq!(stage.history(), vec![caption("old")]);
        // 再替换一次：新句把 "later" 推进历史，旧的 "old" 继续排在后面。
        assert_eq!(
            stage.present(Some(caption("next")), 7.2, Channel::Npc, Keep),
            Some(caption("next"))
        );
        assert_eq!(stage.history(), vec![caption("later"), caption("old")]);
        // 新句把保留超时也重新起算：next 的 hide_after = 7.2 + 2.4 = 9.6。
        let next_hide = 9.6;
        assert_eq!(
            stage.present(None, next_hide + 0.1, Channel::Npc, Keep),
            None
        );
        assert_eq!(stage.history(), vec![caption("later"), caption("old")]);
        assert_eq!(
            stage.present(
                None,
                next_hide + HISTORY_KEEP_SECONDS + 0.1,
                Channel::Npc,
                Keep
            ),
            None
        );
        assert!(stage.history().is_empty());
    }

    #[test]
    fn a_line_after_the_keep_timeout_starts_fresh() {
        // 保留超时已过、历史已清空后新句才来：照常显示当前句，历史从空开始。
        let mut stage = StableCaption::default();
        assert_eq!(
            stage.present(Some(caption("old")), 0.0, Channel::Npc, Keep),
            Some(caption("old"))
        );
        assert_eq!(
            stage.present(Some(caption("new")), 1.2, Channel::Npc, Keep),
            Some(caption("new"))
        );
        assert_eq!(
            stage.present(None, 3.6 + HISTORY_KEEP_SECONDS + 0.1, Channel::Npc, Keep),
            None
        );
        assert!(stage.history().is_empty());
        assert_eq!(
            stage.present(
                Some(caption("fresh")),
                3.6 + HISTORY_KEEP_SECONDS + 1.0,
                Channel::Npc,
                Keep
            ),
            Some(caption("fresh"))
        );
        assert!(stage.history().is_empty());
    }

    #[test]
    fn police_does_not_keep_history() {
        let mut stage = StableCaption::default();
        assert_eq!(
            stage.present(Some(caption("one")), 0.0, Channel::Police, Clear),
            Some(caption("one"))
        );
        assert_eq!(
            stage.present(Some(caption("two")), 1.2, Channel::Police, Clear),
            Some(caption("two"))
        );
        assert!(stage.history().is_empty());
    }

    #[test]
    fn police_stays_single_line_in_keep_mode() {
        let mut stage = StableCaption::default();
        assert_eq!(
            stage.present(Some(caption("one")), 0.0, Channel::Police, Keep),
            Some(caption("one"))
        );
        assert_eq!(
            stage.present(Some(caption("two")), 1.2, Channel::Police, Keep),
            Some(caption("two"))
        );
        assert!(stage.history().is_empty());
        // 警频到期仍然直接消失，不受保留模式影响（hold 走警频自己的公式）。
        let hold = crate::police_feed::reading_seconds(&caption("two"));
        assert_eq!(
            stage.present(None, 1.2 + hold - 0.1, Channel::Police, Keep),
            Some(caption("two"))
        );
        assert_eq!(
            stage.present(None, 1.2 + hold + 0.1, Channel::Police, Keep),
            None
        );
        assert!(stage.history().is_empty());
    }

    #[test]
    fn a_slow_dialogue_line_stays_until_its_voice_ends() {
        // Six seconds of voice for two characters: the text estimate alone is a
        // couple of seconds, so without the utterance floor the line would vanish
        // while it is still being spoken. Upstream binds valid_until to the cue.
        let mut stage = StableCaption::default();
        let slow = slow_caption("收到", 6.0);
        assert_eq!(
            stage.present(Some(slow.clone()), 0.0, Channel::Npc, Clear),
            Some(slow.clone())
        );
        assert_eq!(
            stage.present(None, 5.9, Channel::Npc, Clear),
            Some(slow.clone())
        );
        assert_eq!(stage.present(None, 6.1, Channel::Npc, Clear), None);
    }

    #[test]
    fn a_fast_dialogue_line_is_not_cut_short_by_its_short_cue() {
        // A short cue must not cut a text-heavy line short: the reading estimate
        // still wins, so the floor is max(reading, utterance).
        let mut stage = StableCaption::default();
        let dense = slow_caption("这是一句比较长而且语速很快的台词", 0.4);
        let read = reading_time(&dense.cue).as_secs_f64();
        assert!(stage
            .present(Some(dense.clone()), 0.0, Channel::Npc, Clear)
            .is_some());
        assert_eq!(
            stage.present(None, read - 0.1, Channel::Npc, Clear),
            Some(dense.clone())
        );
    }

    #[test]
    fn the_latest_police_line_uses_the_same_formula_as_the_feed() {
        // The single "latest" police line and the multi-line feed must agree on
        // hold length; before this change caption_timing carried its own formula.
        let caption = slow_caption("收到收到", 10.0);
        let feed = crate::police_feed::reading_seconds(&caption);
        let mut stage = StableCaption::default();
        assert_eq!(
            stage.present(Some(caption.clone()), 0.0, Channel::Police, Clear),
            Some(caption.clone())
        );
        assert_eq!(
            stage.present(None, feed - 0.1, Channel::Police, Clear),
            Some(caption.clone())
        );
        assert_eq!(
            stage.present(None, feed + 0.1, Channel::Police, Clear),
            None
        );
    }
}
