use crate::radio::{Caption, Channel, Cue};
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

#[derive(Default)]
pub struct StableCaption {
    shown: Option<Caption>,
    waiting: Option<(Caption, f64)>,
    companion: Option<(Caption, f64)>,
    replace_after: f64,
    hide_after: f64,
}

impl StableCaption {
    pub fn companion(&self, now: f64) -> Option<Caption> {
        self.companion
            .as_ref()
            .filter(|(caption, until)| now < *until && self.shown.as_ref() != Some(caption))
            .map(|(caption, _)| caption.clone())
    }

    pub fn present(
        &mut self,
        next: Option<Caption>,
        now: f64,
        channel: Channel,
    ) -> Option<Caption> {
        if let Some(next) = next {
            if self.shown.as_ref() == Some(&next) {
                self.waiting = None;
                self.hide_after = self.hide_after.max(now + 0.45);
            } else {
                if channel != Channel::Police {
                    if let Some((pending, _)) = self
                        .waiting
                        .as_ref()
                        .filter(|(pending, _)| *pending != next)
                    {
                        self.companion = Some((pending.clone(), now + 1.8));
                    }
                }
                self.waiting = Some((next, now));
            }
        }
        // Keep a short cue that was seen while the previous one was still readable.
        // In a burst, the most recent line takes precedence over older queued lines.
        if self
            .waiting
            .as_ref()
            .is_some_and(|(_, seen)| now - seen > 0.65)
        {
            self.waiting = None;
        }
        if now >= self.replace_after {
            if let Some((caption, _)) = self.waiting.take() {
                let read = reading_time(&caption.cue).as_secs_f64();
                let (minimum, hold) = if channel == Channel::Police {
                    // A slow line outlasts its text estimate; keep it until the
                    // voice has finished, as the multi-line feed does.
                    let voice = (caption.cue.end - caption.cue.start).max(0.0) + 2.0;
                    (
                        (read * 0.5).clamp(1.2, 1.8),
                        (read + 4.0).max(8.0).max(voice).min(60.0),
                    )
                } else {
                    ((read * 0.45).clamp(0.85, 1.45), read)
                };
                self.replace_after = now + minimum;
                if channel != Channel::Police
                    && self.companion(now).is_none()
                    && now < self.hide_after
                {
                    self.companion = self
                        .shown
                        .take()
                        .map(|old| (old, self.hide_after.min(now + 1.8)));
                }
                self.hide_after = now + hold;
                self.shown = Some(caption);
            }
        }
        if now >= self.hide_after {
            self.shown = None;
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
        }
    }

    #[test]
    fn a_slow_police_line_stays_until_its_voice_ends() {
        let mut stage = StableCaption::default();
        // Ten seconds of voice for six characters: reading alone would ask for
        // about five seconds and the line would vanish mid-sentence.
        let slow = slow_caption("收到收到", 10.0);
        assert_eq!(
            stage.present(Some(slow.clone()), 0.0, Channel::Police),
            Some(slow.clone())
        );
        assert_eq!(
            stage.present(None, 11.9, Channel::Police),
            Some(slow.clone())
        );
        assert_eq!(stage.present(None, 12.1, Channel::Police), None);
    }

    #[test]
    fn fast_dialogue_shows_first_immediately_and_catches_up_without_a_backlog() {
        let mut stage = StableCaption::default();
        let present = |stage: &mut StableCaption, text: Option<&str>, time| {
            stage.present(text.map(caption), time, Channel::Npc)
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
        assert_eq!(stage.companion(0.7), Some(caption("second")));
        assert_eq!(present(&mut stage, None, 1.1), Some(caption("latest")));
        assert_eq!(present(&mut stage, None, 2.9), Some(caption("latest")));
        assert_eq!(stage.companion(2.9), None);
        assert_eq!(present(&mut stage, None, 3.6), None);
    }
}
