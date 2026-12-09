use crate::{radio::Caption, MAX_POLICE_RECENT_LINES};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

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
    let show_until = now + Duration::from_secs(25);
    if let Some(existing) = feed.iter_mut().find(|entry| {
        entry.broadcast.caption == broadcast.caption
            && (entry.broadcast.started_at - broadcast.started_at).abs() < 0.45
    }) {
        existing.show_until = show_until;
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
    fn feed_height_keeps_only_complete_messages() {
        assert_eq!(complete_rows([40, 60, 20], 105, 6), 1);
        assert_eq!(complete_rows([40, 60, 20], 106, 6), 2);
        assert_eq!(complete_rows([107, 20], 106, 6), 0);
    }
}
