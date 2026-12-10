use crate::{radio::Caption, MAX_POLICE_RECENT_LINES};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

/// 新条目入场这段时间里，读者读不到完整的一句，要额外补进停留时长。
///
/// 入场动画 260 ms（`POLICE_SCROLL_DURATION`）里条目从零高度长起来，
/// 文字还没排满。再加约 90 ms 给文字提交到画面的延迟。
pub(crate) const REVEAL_ALLOWANCE: f64 = 0.35;

#[derive(Clone, PartialEq)]
pub(crate) struct Broadcast {
    pub caption: Caption,
    pub started_at: f64,
}

impl Broadcast {
    pub fn new(caption: Caption, started_at: f64) -> Self {
        Self {
            caption,
            started_at,
        }
    }
}

#[derive(Clone)]
pub(crate) struct FeedEntry {
    pub broadcast: Broadcast,
    pub arrived_at: Instant,
    pub show_until: Instant,
}

impl PartialEq for FeedEntry {
    fn eq(&self, other: &Self) -> bool {
        self.broadcast == other.broadcast && self.arrived_at == other.arrived_at
    }
}

pub(crate) fn observe(feed: &mut VecDeque<FeedEntry>, broadcast: Option<Broadcast>, now: Instant) {
    feed.retain(|entry| now < entry.show_until);
    let Some(broadcast) = broadcast else { return };
    let show_until = now + Duration::from_secs_f64(reading_seconds(&broadcast.caption) + REVEAL_ALLOWANCE);
    if let Some(index) = feed.iter().position(|entry| {
        entry.broadcast.caption.audio_id == broadcast.caption.audio_id
            && entry.broadcast.caption.cue.start == broadcast.caption.cue.start
            && entry.broadcast.caption.cue.end == broadcast.caption.cue.end
            && (entry.broadcast.started_at - broadcast.started_at).abs() < 0.16
    }) {
        // The same utterance keeps its original reading deadline. It must also
        // keep its place in audio order: two lines can be on screen at once, and
        // moving an older one to the front would swap them mid-display.
        let entry = feed.remove(index).expect("police line");
        let at = feed.partition_point(|other| other.broadcast.started_at >= entry.broadcast.started_at);
        feed.insert(at, entry);
        return;
    }
    let index = feed.partition_point(|entry| entry.broadcast.started_at >= broadcast.started_at);
    feed.insert(
        index,
        FeedEntry {
            broadcast,
            arrived_at: now,
            show_until,
        },
    );
    feed.truncate(usize::from(MAX_POLICE_RECENT_LINES));
}

/// How long one police line stays on screen.
///
/// A short line spoken slowly needs longer than its text suggests, so the
/// voice's own length plus two seconds sets a floor under the reading time.
/// Upstream applies the same floor before its reveal allowance.
pub(crate) fn reading_seconds(caption: &crate::radio::Caption) -> f64 {
    let text = if caption.cue.translation.trim().is_empty() {
        caption.cue.source.as_str()
    } else {
        caption.cue.translation.as_str()
    };
    let chars = text.chars().filter(|character| !character.is_whitespace()).count() as f64;
    let reading = (2.5 + chars / 4.0).clamp(4.0, 60.0);
    let voice = (caption.cue.end - caption.cue.start).max(0.0) + 2.0;
    reading.max(voice).min(60.0)
}

/// How long each page of a split message stays up.
///
/// A message that had to be split gets its whole reading time shared evenly, so
/// the pages of a long line are not rushed by a fixed interval.
pub(crate) fn page_seconds(reading: f64, parts: usize) -> f64 {
    (reading / parts.max(1) as f64).max(1.2)
}

pub(crate) fn complete_rows(
    heights: impl IntoIterator<Item = i32>,
    height: i32,
    gap: i32,
) -> usize {
    let mut used = 0;
    let mut count = 0;
    for row in heights {
        let next = used + row + if count == 0 { 0 } else { gap };
        if next > height {
            break;
        }
        used = next;
        count += 1;
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::radio::Cue;

    fn broadcast(id: &str, started_at: f64) -> Broadcast {
        Broadcast::new(
            Caption {
                audio_id: id.into(),
                cue: Cue {
                    start: 0.0,
                    end: 1.0,
                    source: id.into(),
                    translation: String::new(),
                    speaker: String::new(),
                },
                podcast: false,
            },
            started_at,
        )
    }

    #[test]
    fn a_new_line_keeps_its_full_reading_time_after_it_has_grown_in() {
        // 新条目进来时先从零高度长起来（260 ms）。这段时间里文字还没排满，
        // 读者读不到完整的一句，所以停留时长要额外补上入场的余量，
        // 否则「4 秒的阅读时间」里有一段其实是看动画。
        let mut feed = VecDeque::new();
        let now = Instant::now();
        observe(&mut feed, Some(broadcast("a", 1.0)), now);
        let shown = (feed[0].show_until - now).as_secs_f64();
        let reading = reading_seconds(&feed[0].broadcast.caption);
        assert!(
            shown >= reading + REVEAL_ALLOWANCE - 1e-6,
            "停留 {shown}s，阅读 {reading}s，没有入场余量"
        );
    }

    #[test]
    fn a_slow_short_line_stays_until_its_voice_has_finished() {
        // Five characters spoken over six seconds: the text alone would ask for
        // four seconds, so the line would vanish while still being spoken.
        let slow = Broadcast::new(
            Caption {
                audio_id: "slow".into(),
                cue: Cue {
                    start: 0.0,
                    end: 6.0,
                    source: "收到收到".into(),
                    translation: String::new(),
                    speaker: String::new(),
                },
                podcast: false,
            },
            1.0,
        );
        let reading = reading_seconds(&slow.caption);
        assert!(reading >= 8.0, "{reading}");
        // A long line is still capped.
        let long = Broadcast::new(
            Caption {
                audio_id: "long".into(),
                cue: Cue {
                    start: 0.0,
                    end: 120.0,
                    source: "字".repeat(400),
                    translation: String::new(),
                    speaker: String::new(),
                },
                podcast: false,
            },
            1.0,
        );
        assert!(reading_seconds(&long.caption) <= 60.0);
    }

    #[test]
    fn delayed_matches_keep_audio_order_and_repeated_calls_remain_distinct() {
        let mut feed = VecDeque::new();
        let now = Instant::now();
        for (id, start) in [("a", 7.0), ("b", 5.0), ("a", 7.15), ("a", 9.0), ("c", 8.0)] {
            observe(&mut feed, Some(broadcast(id, start)), now);
        }
        assert_eq!(
            feed.iter()
                .map(|entry| entry.broadcast.started_at)
                .collect::<Vec<_>>(),
            [9.0, 8.0, 7.0, 5.0]
        );
    }

    #[test]
    fn the_same_police_line_does_not_extend_its_reading_time() {
        let mut feed = VecDeque::new();
        let start = Instant::now();
        observe(&mut feed, Some(broadcast("a", 1.0)), start);
        let until = feed[0].show_until;
        observe(
            &mut feed,
            Some(broadcast("a", 1.1)),
            start + Duration::from_secs(1),
        );
        assert_eq!(feed[0].show_until, until);
        assert!((until - start).as_secs_f64() >= 4.0);
        assert!((until - start).as_secs_f64() <= 60.0);
    }

    #[test]
    fn a_repeated_line_keeps_its_place_in_audio_order() {
        // Two lanes can be on screen together. Re-reporting the older one must
        // not move it in front of the newer one, or the pair would swap places
        // on every window.
        let mut feed = VecDeque::new();
        let start = Instant::now();
        observe(&mut feed, Some(broadcast("partner", 9.5)), start);
        observe(&mut feed, Some(broadcast("main", 10.0)), start);
        assert_eq!(
            feed.iter()
                .map(|entry| entry.broadcast.started_at)
                .collect::<Vec<_>>(),
            [10.0, 9.5]
        );
        // The partner is reported again on the next window, as a lane would be.
        observe(
            &mut feed,
            Some(broadcast("partner", 9.5)),
            start + Duration::from_millis(500),
        );
        assert_eq!(
            feed.iter()
                .map(|entry| entry.broadcast.started_at)
                .collect::<Vec<_>>(),
            [10.0, 9.5]
        );
    }

    #[test]
    fn a_split_message_gives_each_page_an_equal_share() {
        // Ten seconds of reading split over four pages is 2.5 s each, not a
        // fixed interval that would rush the later pages.
        assert!((page_seconds(10.0, 4) - 2.5).abs() < 1e-9);
        assert!((page_seconds(10.0, 1) - 10.0).abs() < 1e-9);
        // A very short page still gets a readable floor.
        assert!((page_seconds(4.0, 8) - 1.2).abs() < 1e-9);
        // A zero part count cannot divide by zero.
        assert!((page_seconds(6.0, 0) - 6.0).abs() < 1e-9);
    }

    #[test]
    fn feed_height_keeps_only_complete_messages() {
        assert_eq!(complete_rows([40, 60, 20], 105, 6), 1);
        assert_eq!(complete_rows([40, 60, 20], 106, 6), 2);
        assert_eq!(complete_rows([107, 20], 106, 6), 0);
    }
}
