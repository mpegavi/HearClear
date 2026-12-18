use crate::{radio::Caption, MAX_POLICE_RECENT_LINES};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

/// 一句警频在屏幕上待多久。
///
/// 上游按阅读时长退场（`reading_seconds` 4..60 s，入场动画的那段时间还会
/// 额外补 450 ms）。这里按需求改成「一直留着，直到下一句把它挤下去」：
/// 警频本来就是低频信息，一句只停几秒等于让人来不及看第二眼。
/// `show_until` 因此只承担两件事——给渲染端过滤，以及给 `retired` 判重——
/// 所以给一个单场会话不会走完的长窗口。`reading_seconds` 仍然有用：
/// 分页换页的节奏靠它。
pub(crate) const PERSIST_LINE: Duration = Duration::from_secs(24 * 60 * 60);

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

    /// 句首在音频时钟上的时刻。
    ///
    /// `started_at` 是「这个音频时刻刚好读到 cue.start」，所以句首 = 该时刻
    /// 减去 cue 内的偏移。警情事实的 `observed_at` 记的正是句首，两者用这个
    /// 值对齐，才不会随着字幕在屏幕上停留多久而漂移。
    #[allow(dead_code)] // 旧卡面路径停用后暂时无人读，批次 5 清理
    pub fn onset(&self) -> f64 {
        self.started_at - self.caption.cue.start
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

/// 一句播报退场的记录：它原本该显示到什么时候。
///
/// 满位时新播报会把最旧的一条挤出屏幕。被挤掉的句子如果之后又被同一段音频
/// 报上来，不能当成新的一句重新打开——那会让已经退场的话重新出现，
/// 并且重新拿到一整段停留时间。只要原来的期限还没过，就一律忽略。
#[derive(Clone)]
struct Retired {
    audio_id: String,
    cue_start: f64,
    cue_end: f64,
    started_at: f64,
    until: Instant,
}

/// 警频字幕队列，外加一张已退场句子的表。
///
/// 对 `VecDeque<FeedEntry>` 做 `Deref`，所以调用方照旧可以用 `iter`、`len`、
/// `clear` 这些方法，只有 `observe` 需要看到整张表。
#[derive(Clone, Default)]
pub(crate) struct Feed {
    visible: VecDeque<FeedEntry>,
    retired: Vec<Retired>,
}

impl std::ops::Deref for Feed {
    type Target = VecDeque<FeedEntry>;
    fn deref(&self) -> &Self::Target {
        &self.visible
    }
}

impl std::ops::DerefMut for Feed {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.visible
    }
}

impl Feed {
    /// 采集流断开或偏移改变后整个作废：屏幕上和退场表都不能留下痕迹。
    pub(crate) fn reset(&mut self) {
        self.visible.clear();
        self.retired.clear();
    }
}

pub(crate) fn observe(feed: &mut Feed, broadcast: Option<Broadcast>, now: Instant) {
    feed.visible.retain(|entry| now < entry.show_until);
    feed.retired.retain(|entry| now < entry.until);
    let Some(broadcast) = broadcast else { return };
    let same = |entry: &Broadcast| {
        entry.caption.audio_id == broadcast.caption.audio_id
            && entry.caption.cue.start == broadcast.caption.cue.start
            && entry.caption.cue.end == broadcast.caption.cue.end
            && (entry.started_at - broadcast.started_at).abs() < 0.16
    };
    if let Some(index) = feed.visible.iter().position(|entry| same(&entry.broadcast)) {
        // 同一句仍在屏幕上：保留原来的停留期限，也保留它按音频顺序的位置。
        // 两条可以同时在屏上，把旧的一条挪到最前会让它们每次刷新都交换位置。
        let entry = feed.visible.remove(index).expect("police line");
        let at = feed
            .visible
            .partition_point(|other| other.broadcast.started_at >= entry.broadcast.started_at);
        feed.visible.insert(at, entry);
        return;
    }
    // 已经被挤下屏幕、但原定期限还没过的句子，不能借一份新证据重新出现。
    if feed.retired.iter().any(|entry| {
        entry.audio_id == broadcast.caption.audio_id
            && entry.cue_start == broadcast.caption.cue.start
            && entry.cue_end == broadcast.caption.cue.end
            && (entry.started_at - broadcast.started_at).abs() < 0.16
    }) {
        return;
    }
    let show_until = now + PERSIST_LINE;
    let index = feed
        .visible
        .partition_point(|entry| entry.broadcast.started_at >= broadcast.started_at);
    feed.visible.insert(
        index,
        FeedEntry {
            broadcast,
            arrived_at: now,
            show_until,
        },
    );
    let cap = usize::from(MAX_POLICE_RECENT_LINES);
    while feed.visible.len() > cap {
        if let Some(entry) = feed.visible.pop_back() {
            feed.retired.push(Retired {
                audio_id: entry.broadcast.caption.audio_id,
                cue_start: entry.broadcast.caption.cue.start,
                cue_end: entry.broadcast.caption.cue.end,
                started_at: entry.broadcast.started_at,
                until: entry.show_until,
            });
        }
    }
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
    let chars = text
        .chars()
        .filter(|character| !character.is_whitespace())
        .count() as f64;
    let reading = (2.5 + chars / 4.0).clamp(4.0, 60.0);
    let voice = (caption.cue.end - caption.cue.start).max(0.0) + 2.0;
    // 阅读估计和语音长度都封顶到 60 s：单条警频字幕最多停留一分钟，
    // 防止异常长的 cue 把警频行卡在屏幕上。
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
                predicted: false,
            },
            started_at,
        )
    }

    #[test]
    fn the_plugin_surface_compiles_here_too() {
        // `plugin/mod.rs` 整体是 cfg(windows)，这台机器编译不到它。
        // 这里把那边对 `Feed` 用到的每一种操作都在能编译的地方走一遍：
        // Hud 派生出来的 Clone 和 Default、reset、observe、iter、下标和 len。
        // 这些一旦不成立，Windows 上就会编译失败，而这里先会失败。
        let mut hud_like = Feed::default();
        let copy = hud_like.clone();
        assert!(copy.is_empty(), "Default 出来的队列应当是空的");

        let now = Instant::now();
        observe(&mut hud_like, Some(broadcast("a", 1.0)), now);
        // 渲染端按 show_until 过滤，再把结果收成 Vec。
        let shown: Vec<FeedEntry> = hud_like
            .iter()
            .filter(|entry| now < entry.show_until)
            .take(usize::from(MAX_POLICE_RECENT_LINES))
            .cloned()
            .collect();
        assert_eq!(shown.len(), 1);
        // 另一处只问「有没有还在屏上的」。
        assert!(hud_like.iter().any(|entry| now < entry.show_until));
        assert_eq!(hud_like.len(), 1);
        assert_eq!(hud_like[0].broadcast.caption.audio_id, "a");

        // 断开和换偏移都走 reset，两个方向都不能留痕迹。
        hud_like.reset();
        assert!(hud_like.is_empty());
        // 重置之后同一句可以重新进来，说明退场表确实被清了。
        observe(
            &mut hud_like,
            Some(broadcast("a", 1.0)),
            now + Duration::from_secs(1),
        );
        assert_eq!(hud_like.len(), 1);
    }

    #[test]
    fn a_displaced_long_line_cannot_return_before_its_deadline() {
        // 长播报被 10 条短播报挤下屏幕，但它的停留期限还远没有到。
        // 短播报过期后队列空了，这时长播报又被同一段音频报上来——
        // 不能重新出现，否则已经退场的话会回来，还多拿一整段停留时间。
        let long = Broadcast::new(
            Caption {
                audio_id: "long".into(),
                cue: Cue {
                    start: 0.0,
                    end: 40.0,
                    source: "字".repeat(300),
                    translation: String::new(),
                    speaker: String::new(),
                },
                podcast: false,
                predicted: false,
            },
            1.0,
        );
        let mut feed = Feed::default();
        let start = Instant::now();
        observe(&mut feed, Some(long.clone()), start);
        let deadline = feed[0].show_until;
        for index in 0..usize::from(MAX_POLICE_RECENT_LINES) {
            observe(
                &mut feed,
                Some(broadcast(&format!("s{index}"), 2.0 + index as f64)),
                start,
            );
        }
        assert!(
            !feed
                .iter()
                .any(|entry| entry.broadcast.caption.audio_id == "long"),
            "长播报应该已经被挤掉"
        );
        // 短播报都过期了，但长播报自己的期限还没到。
        let later = start + Duration::from_secs(6);
        assert!(deadline > later, "precondition: deadline is still ahead");
        observe(&mut feed, Some(broadcast("fresh", 20.0)), later);
        observe(&mut feed, Some(long), later);
        assert!(
            !feed
                .iter()
                .any(|entry| entry.broadcast.caption.audio_id == "long"),
            "被挤掉的长播报重新出现了"
        );
    }

    #[test]
    fn a_line_pushed_out_by_newer_speech_cannot_come_back() {
        // 满位时新播报把最旧的一条挤掉。被挤掉的这一句如果之后又被同一段音频
        // 报上来，不能当成新的一句重新打开——那会让已经退场的话重新出现，
        // 并且重新拿到一整段停留时间。
        let mut feed = Feed::default();
        let start = Instant::now();
        let cap = usize::from(MAX_POLICE_RECENT_LINES);
        for index in 0..=cap {
            observe(
                &mut feed,
                Some(broadcast(&format!("line{index}"), 1.0 + index as f64)),
                start,
            );
        }
        // 队列已满，最早那句被挤掉了。
        assert_eq!(feed.len(), cap);
        assert!(
            !feed
                .iter()
                .any(|entry| entry.broadcast.caption.audio_id == "line0"),
            "line0 应该已经被挤掉"
        );
        // 它又被报了回来：不能重新出现。
        observe(
            &mut feed,
            Some(broadcast("line0", 1.0)),
            start + Duration::from_millis(500),
        );
        assert!(
            !feed
                .iter()
                .any(|entry| entry.broadcast.caption.audio_id == "line0"),
            "被挤掉的句子重新出现了"
        );
    }

    #[test]
    fn a_line_stays_on_screen_until_the_next_one_arrives() {
        // 一句警频不再按阅读时长退场：它一直留着，直到新的播报把它挤下去。
        // `reading_seconds` 还在用——分页换页的节奏靠它，而不是靠退场。
        let mut feed = Feed::default();
        let now = Instant::now();
        observe(&mut feed, Some(broadcast("a", 1.0)), now);
        assert_eq!(feed[0].show_until, now + PERSIST_LINE);
        let reading = reading_seconds(&feed[0].broadcast.caption);
        assert!(reading >= 4.0, "阅读时长下限不该被这次改动带走");
        // 很久之后它仍然在屏幕上。
        let later = now + Duration::from_secs(600);
        observe(&mut feed, None, later);
        assert_eq!(feed.len(), 1, "没有新播报时不会自己退场");
        // 新的一句子到了，旧的那句还在（没到容量上限），两句一起看。
        observe(&mut feed, Some(broadcast("b", 2.0)), later);
        assert_eq!(feed.len(), 2);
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
                predicted: false,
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
                predicted: false,
            },
            1.0,
        );
        assert!(reading_seconds(&long.caption) <= 60.0);
    }

    #[test]
    fn delayed_matches_keep_audio_order_and_repeated_calls_remain_distinct() {
        let mut feed = Feed::default();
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
    fn the_same_police_line_does_not_extend_its_deadline() {
        let mut feed = Feed::default();
        let start = Instant::now();
        observe(&mut feed, Some(broadcast("a", 1.0)), start);
        let until = feed[0].show_until;
        observe(
            &mut feed,
            Some(broadcast("a", 1.1)),
            start + Duration::from_secs(1),
        );
        assert_eq!(feed[0].show_until, until);
        assert_eq!(feed.len(), 1);
    }

    #[test]
    fn a_repeated_line_keeps_its_place_in_audio_order() {
        // Two lanes can be on screen together. Re-reporting the older one must
        // not move it in front of the newer one, or the pair would swap places
        // on every window.
        let mut feed = Feed::default();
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
    fn two_concurrent_lanes_stay_distinct_across_interleaved_refreshes_and_promotion() {
        // 主路与副路同时被报上来，之后每一窗只刷新各自那一句；两条都必须
        // 留在屏幕上、保持音频顺序，且刷新不能延长停留期限或复制出新卡。
        let mut feed = Feed::default();
        let start = Instant::now();
        let main = broadcast("main", 10.0);
        let partner = broadcast("partner", 9.5);
        observe(&mut feed, Some(partner.clone()), start);
        observe(&mut feed, Some(main.clone()), start);
        let deadlines: Vec<_> = feed.iter().map(|entry| entry.show_until).collect();
        assert_eq!(
            feed.iter()
                .map(|entry| entry.broadcast.caption.audio_id.as_str())
                .collect::<Vec<_>>(),
            ["main", "partner"]
        );

        // 交错刷新主/副两路，顺序与期限都不变。
        observe(
            &mut feed,
            Some(main.clone()),
            start + Duration::from_millis(400),
        );
        observe(
            &mut feed,
            Some(partner.clone()),
            start + Duration::from_millis(750),
        );
        observe(
            &mut feed,
            Some(main.clone()),
            start + Duration::from_millis(1_100),
        );
        assert_eq!(
            feed.iter()
                .map(|entry| entry.broadcast.caption.audio_id.as_str())
                .collect::<Vec<_>>(),
            ["main", "partner"]
        );
        assert_eq!(
            feed.iter()
                .map(|entry| entry.show_until)
                .collect::<Vec<_>>(),
            deadlines
        );

        // 副路晋升为主路时会用同一 audio_id 再报一次：仍只保留一行。
        observe(
            &mut feed,
            Some(partner),
            start + Duration::from_millis(1_500),
        );
        assert_eq!(feed.len(), 2);
        assert_eq!(
            feed.iter()
                .map(|entry| entry.broadcast.caption.audio_id.as_str())
                .collect::<Vec<_>>(),
            ["main", "partner"]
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
