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

    /// 当前句在屏幕上停留的时长。
    ///
    /// 警频共用 `police_feed::reading_seconds`：单行「最新」和多行播报条用同一个
    /// 下限，才不会对同一条播报给出不同的停留时间。
    /// 对话把句尾绑在这句自己的语音上（上游的 `valid_until = cue end`），再以朗读
    /// 估计的时间兜底：说得慢的句子不会因为字少就中途消失，字多语快的句子也读得完。
    fn hold(caption: &Caption, channel: Channel) -> f64 {
        if channel == Channel::Police {
            crate::police_feed::reading_seconds(caption)
        } else {
            let read = reading_time(&caption.cue).as_secs_f64();
            let voice = (caption.cue.end - caption.cue.start).max(0.0);
            read.max(voice).min(60.0)
        }
    }

    /// 换句的最小间隔：防止快句连环到达时上一条还没看清就被顶掉。
    /// 警频旧下限 1.8 s 等于每句固定压 1.8 s 才换屏，叠加识别延迟就是「慢一拍」，
    /// 所以按 hold 取 0.8~1.2 s。
    fn minimum(caption: &Caption, hold: f64, channel: Channel) -> f64 {
        if channel == Channel::Police {
            (hold * 0.5).clamp(0.8, 1.2)
        } else {
            (reading_time(&caption.cue).as_secs_f64() * 0.45).clamp(0.85, 1.45)
        }
    }

    /// 把 `caption` 顶上当前句：记下换句间隔与新的到期时间，旧句按频道规则进历史。
    fn replace(&mut self, caption: Caption, now: f64, channel: Channel) {
        let hold = Self::hold(&caption, channel);
        self.replace_after = now + Self::minimum(&caption, hold, channel);
        // 新句替换当前句时把旧句推进历史（最近的在前，最多 8 句）。
        // 警频保持原来的单行语义，不进历史；预测出来的补全句也不进，
        // 它不是真正说过的话。
        if channel != Channel::Police && now < self.hide_after {
            if let Some(previous) = self.shown.take() {
                if !previous.predicted {
                    self.history.insert(0, previous);
                    self.history.truncate(MAX_HISTORY);
                }
            }
        }
        self.hide_after = now + hold;
        self.shown = Some(caption);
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
            } else if self.shown.as_ref().is_some_and(|shown| {
                Self::same_line(shown, &next) && (shown.predicted || !next.predicted)
            }) {
                // 同一句的文字更新（补全被声学确认、译文补齐）：原地换字，不等换句
                // 间隔，也不把旧的那一版推进历史。上层每拍都会重新报同一句，
                // 走等待队列只会让屏幕停在旧文字上最多一个换句间隔。
                self.waiting = None;
                self.hide_after = self.hide_after.max(now + Self::hold(&next, channel));
                self.shown = Some(next);
            } else if self.shown.as_ref().is_some_and(|shown| shown.predicted) && !next.predicted {
                // 预测上屏后被真实声学结果纠正：立刻换上确认过的句子，不等最小
                // 间隔；旧的预测句不留在屏幕上，也不进历史。
                self.waiting = None;
                self.replace(next, now, channel);
            } else if self
                .waiting
                .as_ref()
                .is_some_and(|(waiting, _)| Self::same_line(waiting, &next))
            {
                // 排队中的同一句更新了文字：保留它第一次被看到的时间。
                if let Some((waiting, _)) = self.waiting.as_mut() {
                    *waiting = next;
                }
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
                self.replace(caption, now, channel);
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

    /// 是否同一条录音里的同一句：`audio_id` 相同，且起句时间落在同一句上。
    fn same_line(shown: &Caption, next: &Caption) -> bool {
        shown.audio_id == next.audio_id
            && shown.podcast == next.podcast
            && (shown.cue.start - next.cue.start).abs() <= 0.05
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

    fn line(audio: &str, start: f64, original: &str, translation: &str, predicted: bool) -> Caption {
        Caption {
            audio_id: audio.into(),
            cue: Cue {
                start,
                end: start + 2.0,
                source: original.into(),
                translation: translation.into(),
                speaker: String::new(),
            },
            podcast: false,
            predicted,
        }
    }

    #[test]
    fn a_same_line_update_swaps_the_text_in_place_without_waiting_or_history() {
        let mut stage = StableCaption::default();
        let predicted = line("track", 1.0, "先猜的", "", true);
        let confirmed = line("track", 1.0, "先猜的", "后补的译文", false);
        assert_eq!(
            stage.present(Some(predicted.clone()), 0.0, Channel::Npc, Clear),
            Some(predicted)
        );
        // 0.3 s 就来了确认后的同一句：不等最小换句间隔（1.08 s），直接换字。
        assert_eq!(
            stage.present(Some(confirmed.clone()), 0.3, Channel::Npc, Clear),
            Some(confirmed.clone())
        );
        assert!(stage.history().is_empty(), "同一句的更新不能多出一行历史");
        // 已经确认的句子不会被同一条的预测版本降级回去。
        assert_eq!(
            stage.present(
                Some(line("track", 1.0, "先猜的", "后补的译文", true)),
                0.4,
                Channel::Npc,
                Clear
            ),
            Some(confirmed.clone())
        );
        let hold = StableCaption::hold(&confirmed, Channel::Npc);
        assert_eq!(
            stage.present(None, 0.3 + hold - 0.1, Channel::Npc, Clear),
            Some(confirmed.clone())
        );
        assert_eq!(
            stage.present(None, 0.3 + hold + 0.1, Channel::Npc, Clear),
            None
        );
        assert!(stage.history().is_empty());
    }

    #[test]
    fn a_confirmed_line_replaces_a_wrong_prediction_at_once() {
        let mut stage = StableCaption::default();
        let predicted = line("guess", 1.0, "猜错了", "", true);
        let confirmed = line("real", 5.0, "真的说了这句", "", false);
        assert_eq!(
            stage.present(Some(predicted.clone()), 0.0, Channel::Npc, Clear),
            Some(predicted)
        );
        // 真实声学结果在 0.2 s 就到了：立刻换掉预测，不等换句间隔。
        assert_eq!(
            stage.present(Some(confirmed.clone()), 0.2, Channel::Npc, Clear),
            Some(confirmed.clone())
        );
        assert!(stage.history().is_empty(), "预测句不是说过的话，不进历史");
        let hold = StableCaption::hold(&confirmed, Channel::Npc);
        assert_eq!(
            stage.present(None, 0.2 + hold - 0.1, Channel::Npc, Clear),
            Some(confirmed.clone())
        );
        assert_eq!(
            stage.present(None, 0.2 + hold + 0.1, Channel::Npc, Clear),
            None
        );
    }

    #[test]
    fn a_predicted_line_never_lands_in_history() {
        let mut stage = StableCaption::default();
        let old = caption("old");
        let predicted = line("guess", 1.0, "猜的下一句", "", true);
        let confirmed = line("real", 8.0, "下一句真的台词", "", false);
        assert_eq!(
            stage.present(Some(old.clone()), 0.0, Channel::Npc, Clear),
            Some(old.clone())
        );
        assert_eq!(
            stage.present(Some(predicted), 1.2, Channel::Npc, Clear),
            Some(line("guess", 1.0, "猜的下一句", "", true))
        );
        assert_eq!(stage.history(), vec![old.clone()]);
        assert_eq!(
            stage.present(Some(confirmed.clone()), 2.0, Channel::Npc, Clear),
            Some(confirmed)
        );
        // 被换下来的预测句不留在历史里，历史里仍然只有真正说过的 old。
        assert_eq!(stage.history(), vec![old]);
    }

    #[test]
    fn a_queued_line_keeps_its_place_when_its_text_is_corrected() {
        let mut stage = StableCaption::default();
        let first = caption("first");
        assert_eq!(
            stage.present(Some(first.clone()), 0.0, Channel::Npc, Clear),
            Some(first.clone())
        );
        let old = line("second", 0.0, "旧的", "", false);
        let corrected = line("second", 0.0, "旧的", "更正", false);
        assert_eq!(
            stage.present(Some(old), 0.2, Channel::Npc, Clear),
            Some(first.clone())
        );
        assert_eq!(
            stage.present(Some(corrected.clone()), 0.4, Channel::Npc, Clear),
            Some(first)
        );
        // 第一句的最小间隔 1.08 s 到点后，换上的是更正后的文字，没有被重排到 1.6 s。
        assert_eq!(
            stage.present(None, 1.1, Channel::Npc, Clear),
            Some(corrected)
        );
    }
}
