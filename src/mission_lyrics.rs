//! Upstream `mission_lyrics.py`：用正向的音频证据选择剧情歌曲歌词，
//! 不改变普通电台/音乐识别。
//!
//! 老版 (`version: 1`) 文档自带多语言 `cues`；新版 (`version: 2`) 的剧情
//! 字幕来自语言包里的 `mission_edit_<id>` / `mission_scene_<audio_id>`
//! 字幕行，音乐指纹库和 `mission-lyrics.json` 仍在完整资源里。

use crate::{
    fingerprint::HOP,
    library::{locale_candidates, Library},
    mission_song_probe::{bandlimited, ProbeDocument, SongProbe, RATE as PROBE_RATE},
    radio::{Cue, EngineConfig},
    Result,
};
use serde::{
    de::{MapAccess, Visitor},
    Deserialize, Deserializer, Serialize,
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fmt, fs,
    io::{BufReader, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

const EDIT_VOTES: usize = 16;
const SPEECH_VOTES: usize = 12;
const SPLICE_VOTES: usize = 12;
const FOLLOW_VOTES: usize = 8;
const CAPTURE_GAP: f64 = 2.5;
const EDIT_MEMORY: f64 = 3.5;
const PREDICTION_LIMIT: f64 = 20.0;

/// `Library` supplies subtitle rows and music metadata for the mission bank.
pub(crate) trait MissionLibrary {
    fn has_subtitle_db(&self) -> bool;
    fn cues_by_id(&self, audio_id: &str) -> Result<Vec<Cue>>;
    /// `(title, artist, duration)` for a music track, matching upstream
    /// `music.song_metadata`.
    fn song_metadata_by_id(&self, audio_id: &str) -> Result<Option<(String, String, f64)>>;
}

impl MissionLibrary for Library {
    fn has_subtitle_db(&self) -> bool {
        self.subtitle_db_present()
    }

    fn cues_by_id(&self, audio_id: &str) -> Result<Vec<Cue>> {
        Library::cues_by_id(self, audio_id)
    }

    fn song_metadata_by_id(&self, audio_id: &str) -> Result<Option<(String, String, f64)>> {
        Library::song_metadata_by_id(self, audio_id)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum SeriesKind {
    Full,
    Exclusive,
    Before,
    After,
    Speech,
    Exit,
}

#[derive(Clone, Debug)]
struct Series {
    kind: SeriesKind,
    /// Edit index for song series, scene index for speech/exit series.
    owner: usize,
    /// Splice index for before/after, take index for speech/exit.
    slot: usize,
    /// Only used by speech/exit: 0 or 1.
    phrase: usize,
    duration: f64,
}

#[derive(Clone, Copy, Debug)]
struct Posting {
    hash: u32,
    series: u32,
    time: i32,
}

#[derive(Clone, Debug)]
struct Edit {
    id: String,
    title: String,
    artist: String,
    duration: f64,
    cues: Arc<[Cue]>,
    skip_cues: Arc<[Cue]>,
    intro: f64,
    follow: Option<SongProbe>,
    alignment: Option<(f64, f64, f64)>,
    full: u32,
    exclusive: Option<u32>,
    splices: Vec<(u32, u32)>,
}

#[derive(Clone, Debug)]
struct Scene {
    id: String,
    edits: Vec<usize>,
}

#[derive(Clone, Copy, Debug)]
struct ScenePlayback {
    scene: usize,
    origin: f64,
    position: f64,
    seen: f64,
    duration: f64,
}

#[derive(Clone, Debug)]
struct LyricClock {
    id: String,
    origin: f64,
    confirmed: f64,
    expires: f64,
    stable: bool,
    skip_first: bool,
}

#[derive(Clone, Debug)]
struct ProbeLyrics {
    title: String,
    artist: String,
    cues: Arc<[Cue]>,
    skip_cues: Arc<[Cue]>,
    duration: f64,
}

#[derive(Clone, Debug)]
struct Line {
    locked: bool,
    audio_id: Option<String>,
    pos: f64,
    stamp: f64,
    expires: f64,
}

impl Line {
    fn from_radio(radio: &RadioLine) -> Self {
        Self {
            locked: radio.locked,
            audio_id: radio.audio_id.clone(),
            pos: radio.pos,
            stamp: radio.stamp,
            expires: radio.expires,
        }
    }
}

/// The radio track line as mission logic sees it. `position`/`stamp` are the
/// frozen values from the latest recognition window, like `Timeline`.
#[derive(Clone, Debug)]
pub(crate) struct RadioLine {
    pub locked: bool,
    pub audio_id: Option<String>,
    pub pos: f64,
    pub stamp: f64,
    pub expires: f64,
}

impl RadioLine {
    pub(crate) fn searching() -> Self {
        Self {
            locked: false,
            audio_id: None,
            pos: 0.0,
            stamp: 0.0,
            expires: 0.0,
        }
    }
}

/// Ordinary music metadata/subtitles, used for scene fallback.
#[derive(Clone, Debug)]
pub(crate) struct OrdinaryMusic {
    pub title: String,
    pub artist: String,
    pub cues: Arc<[Cue]>,
    pub duration: f64,
}

/// Selected mission lyrics, with the fields of the synthetic timeline line.
#[derive(Clone, Debug)]
pub(crate) struct MissionPresentation {
    pub audio_id: String,
    pub title: String,
    pub artist: String,
    pub cues: Arc<[Cue]>,
    pub duration: f64,
    pub locked: bool,
    pub line_pos: f64,
    pub line_stamp: f64,
    pub line_expires: f64,
}

impl MissionPresentation {
    pub(crate) fn position_at(&self, now: f64) -> f64 {
        self.line_pos + now - self.line_stamp
    }

    pub(crate) fn deadline(&self) -> f64 {
        self.line_expires
            .min(self.line_stamp + self.duration - self.line_pos)
    }

    pub(crate) fn active_at(&self, now: f64) -> bool {
        if !self.locked || now >= self.line_expires {
            return false;
        }
        let position = self.position_at(now);
        (0.0 <= position && position <= self.duration) && self.deadline() > now
    }
}

#[derive(Clone, Debug, Default)]
struct CueMap(Vec<(String, Vec<Vec<Value>>)>);

impl<'de> Deserialize<'de> for CueMap {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct CueMapVisitor;
        impl<'de> Visitor<'de> for CueMapVisitor {
            type Value = CueMap;
            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                formatter.write_str("a locale to cue rows mapping")
            }
            fn visit_map<A>(self, mut map: A) -> std::result::Result<CueMap, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut rows = Vec::new();
                while let Some((locale, cues)) = map.next_entry::<String, Vec<Vec<Value>>>()? {
                    rows.push((locale, cues));
                }
                Ok(CueMap(rows))
            }
        }
        deserializer.deserialize_map(CueMapVisitor)
    }
}

#[derive(Deserialize)]
struct Document {
    version: Option<i64>,
    fingerprint: Option<Vec<f64>>,
    #[serde(default)]
    edits: Vec<EditDoc>,
    #[serde(default)]
    scenes: Vec<SceneDoc>,
}

#[derive(Deserialize)]
struct EditDoc {
    id: String,
    title: String,
    artist: String,
    duration: f64,
    fingerprints: Vec<[i64; 2]>,
    #[serde(default)]
    exclusive: Vec<[i64; 2]>,
    #[serde(default)]
    splices: Vec<(Vec<[i64; 2]>, Vec<[i64; 2]>)>,
    #[serde(default)]
    lead_in: f64,
    #[serde(default)]
    radio_alignment: Option<Vec<f64>>,
    #[serde(default)]
    follow_signature: Option<ProbeDocument>,
    #[serde(default)]
    cues: Option<CueMap>,
}

#[derive(Deserialize)]
struct SceneDoc {
    audio_id: String,
    takes: Vec<Vec<PhraseDoc>>,
    #[serde(default)]
    cancel_takes: Vec<Vec<PhraseDoc>>,
    #[serde(default)]
    edit_ids: Vec<String>,
    #[serde(default)]
    edit_id: Option<String>,
    #[serde(default)]
    radio_id: Option<String>,
    #[serde(default)]
    allow_radio: Option<bool>,
    #[serde(default)]
    alternative_group: Option<String>,
    #[serde(default)]
    shared_intro_until: Option<f64>,
    #[serde(default)]
    song_signature: Option<ProbeDocument>,
    #[serde(default)]
    cues: Option<CueMap>,
}

#[derive(Deserialize)]
struct PhraseDoc {
    scene_end: f64,
    fingerprints: Vec<[i64; 2]>,
}

pub(crate) struct MissionLyrics {
    rate: u32,
    hop: f64,
    /// Sorted by hash; entries for one hash occupy a contiguous range.
    postings: Vec<Posting>,
    series: Vec<Series>,
    edits: Vec<Edit>,
    edit_index: HashMap<String, usize>,
    scenes: Vec<Scene>,
    scene_index: HashMap<String, usize>,
    edit_scene: HashMap<usize, usize>,
    alternates: HashMap<usize, String>,
    radio_ids: Vec<String>,
    radio_scenes: HashSet<usize>,
    shared_intro: HashMap<usize, f64>,
    scene_cues: HashMap<usize, Arc<[Cue]>>,
    scene_skip_cues: HashMap<usize, Arc<[Cue]>>,
    probes: HashMap<usize, SongProbe>,
    probe_lyrics: HashMap<usize, ProbeLyrics>,

    edit: Option<(usize, f64, f64)>,
    armed: HashMap<usize, f64>,
    last_cue: HashMap<usize, f64>,
    scene: Option<ScenePlayback>,
    first: HashMap<(SeriesKind, usize, usize), f64>,
    last_end: Option<f64>,
    scene_clock: Option<f64>,
    scene_reacquire: bool,
    probe_pending: HashMap<usize, (f64, f64)>,
    probe_line: Option<Line>,
    radio_shadow: Option<(Option<String>, f64)>,
    clock: Option<LyricClock>,
    session_path: Option<PathBuf>,
    saved_session: Option<SessionState>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct SessionState {
    version: u32,
    #[serde(default)]
    armed: BTreeMap<String, f64>,
    #[serde(default)]
    last_cue: BTreeMap<String, f64>,
    #[serde(default)]
    scene: Option<SessionScene>,
    #[serde(default)]
    edit: Option<(String, f64, f64)>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct SessionScene {
    id: String,
    origin: f64,
    position: f64,
    seen: f64,
    duration: f64,
}

fn blank_first(cues: Vec<Cue>) -> (Arc<[Cue]>, Arc<[Cue]>) {
    let mut skipped = cues.clone();
    if let Some(first) = skipped.first_mut() {
        first.source.clear();
        first.translation.clear();
        first.speaker.clear();
    }
    (cues.into(), skipped.into())
}

fn parse_cues(rows: &[Vec<Value>]) -> Result<Vec<Cue>> {
    let mut cues = Vec::with_capacity(rows.len());
    for row in rows {
        if row.len() != 5 {
            return Err("invalid mission subtitle".into());
        }
        let start = row[0].as_f64().ok_or("invalid mission subtitle")?;
        let end = row[1].as_f64().ok_or("invalid mission subtitle")?;
        let source = row[2].as_str().ok_or("invalid mission subtitle")?;
        let translation = row[3].as_str().ok_or("invalid mission subtitle")?;
        let speaker = row[4].as_str().unwrap_or_default();
        cues.push(Cue {
            start,
            end,
            source: source.to_string(),
            translation: translation.to_string(),
            speaker: speaker.to_string(),
        });
    }
    Ok(cues)
}

fn localized_cues(translations: &CueMap, language: &str) -> Result<Vec<Cue>> {
    let mut choices: HashMap<String, &Vec<Vec<Value>>> = HashMap::new();
    for (locale, rows) in &translations.0 {
        choices.insert(locale.to_lowercase(), rows);
    }
    let candidates = if language == "default" {
        Vec::new()
    } else {
        locale_candidates(language)?
    };
    for candidate in candidates
        .iter()
        .map(String::as_str)
        .chain(std::iter::once("default"))
    {
        if let Some(rows) = choices.get(&candidate.to_lowercase()) {
            return parse_cues(rows);
        }
    }
    if let Some((_, rows)) = translations.0.first() {
        let mut cues = parse_cues(rows)?;
        for cue in &mut cues {
            cue.translation.clear();
        }
        return Ok(cues);
    }
    Ok(Vec::new())
}

fn add_series(
    series: &mut Vec<Series>,
    postings: &mut Vec<Posting>,
    kind: SeriesKind,
    owner: usize,
    slot: usize,
    phrase: usize,
    rows: &[[i64; 2]],
    duration: f64,
    hop: f64,
) -> Result<()> {
    if rows.is_empty() {
        return Err("invalid mission fingerprints".into());
    }
    for &[time, hash] in rows {
        let seconds = time as f64 * hop;
        if time < 0
            || time > i64::from(i32::MAX)
            || !(0.0 <= seconds && seconds < duration)
            || !(0..(1 << 20)).contains(&hash)
        {
            return Err("invalid mission fingerprints".into());
        }
    }
    let id = series.len() as u32;
    for &[time, hash] in rows {
        postings.push(Posting {
            hash: hash as u32,
            series: id,
            time: time as i32,
        });
    }
    series.push(Series {
        kind,
        owner,
        slot,
        phrase,
        duration,
    });
    Ok(())
}

fn add_pairs(
    series: &mut Vec<Series>,
    postings: &mut Vec<Posting>,
    kind: SeriesKind,
    owner: usize,
    takes: &[Vec<PhraseDoc>],
    hop: f64,
) -> Result<()> {
    for (slot, take) in takes.iter().enumerate() {
        if take.len() != 2 {
            return Err("mission scene needs two cues".into());
        }
        for (phrase, entry) in take.iter().enumerate() {
            let duration = entry.scene_end;
            if !(0.0 < duration && duration <= 30.0) {
                return Err("invalid mission cue length".into());
            }
            add_series(
                series,
                postings,
                kind,
                owner,
                slot,
                phrase,
                &entry.fingerprints,
                duration,
                hop,
            )?;
        }
    }
    Ok(())
}

fn timeline<L: MissionLibrary + ?Sized>(
    embedded: Option<&CueMap>,
    audio_id: &str,
    version: i64,
    language: &str,
    library: Option<&L>,
) -> Result<Vec<Cue>> {
    if let Some(library) = library {
        if library.has_subtitle_db() {
            let rows = library.cues_by_id(audio_id)?;
            if !rows.is_empty() {
                return Ok(rows);
            }
        }
    }
    if version == 1 {
        if let Some(embedded) = embedded {
            return localized_cues(embedded, language);
        }
    }
    Ok(Vec::new())
}

impl MissionLyrics {
    pub(crate) fn load<L: MissionLibrary + ?Sized>(
        path: &Path,
        config: &EngineConfig,
        language: &str,
        library: Option<&L>,
        session_path: Option<&Path>,
    ) -> Result<Self> {
        let document: Document = serde_json::from_reader(BufReader::new(fs::File::open(path)?))?;
        let mut bank = Self::new(config, language, &document, library)?;
        if let Some(library) = library {
            bank.bind_music(library)?;
        }
        if let Some(session_path) = session_path {
            bank.session_path = Some(session_path.to_path_buf());
            bank.restore_session();
        }
        Ok(bank)
    }

    fn new<L: MissionLibrary + ?Sized>(
        config: &EngineConfig,
        language: &str,
        document: &Document,
        library: Option<&L>,
    ) -> Result<Self> {
        let version = document.version.unwrap_or_default();
        let expected = [1.0, f64::from(config.rate), config.density, 512.0, 256.0];
        if !matches!(version, 1 | 2) || document.fingerprint.as_deref() != Some(&expected[..]) {
            return Err("mission fingerprints use a different extractor".into());
        }
        let hop = HOP as f64 / f64::from(config.rate);
        let expected_postings = document
            .edits
            .iter()
            .map(|item| {
                item.fingerprints
                    .len()
                    .saturating_add(item.exclusive.len())
                    .saturating_add(
                        item.splices
                            .iter()
                            .map(|(before, after)| before.len().saturating_add(after.len()))
                            .sum::<usize>(),
                    )
            })
            .sum::<usize>()
            .saturating_add(
                document
                    .scenes
                    .iter()
                    .flat_map(|scene| scene.takes.iter().chain(scene.cancel_takes.iter()))
                    .flat_map(|take| take.iter())
                    .map(|phrase| phrase.fingerprints.len())
                    .sum::<usize>(),
            );
        let mut postings: Vec<Posting> = Vec::with_capacity(expected_postings);
        let mut series: Vec<Series> = Vec::new();
        let mut edits: Vec<Edit> = Vec::new();
        let mut edit_index: HashMap<String, usize> = HashMap::new();
        let mut scenes: Vec<Scene> = Vec::new();
        let mut scene_index: HashMap<String, usize> = HashMap::new();
        let mut edit_scene: HashMap<usize, usize> = HashMap::new();
        let mut alternates: HashMap<usize, String> = HashMap::new();
        let mut radio_ids: Vec<String> = Vec::new();
        let mut radio_scenes: HashSet<usize> = HashSet::new();
        let mut shared_intro: HashMap<usize, f64> = HashMap::new();
        let mut scene_cues: HashMap<usize, Arc<[Cue]>> = HashMap::new();
        let mut scene_skip_cues: HashMap<usize, Arc<[Cue]>> = HashMap::new();
        let mut probes: HashMap<usize, SongProbe> = HashMap::new();

        for item in &document.edits {
            let aid = item.id.clone();
            let duration = item.duration;
            let cues = timeline(
                item.cues.as_ref(),
                &format!("mission_edit_{aid}"),
                version,
                language,
                library,
            )?;
            if library.is_some() && cues.is_empty() {
                return Err(format!("music language pack lacks story edit {aid}").into());
            }
            let cues_valid = cues
                .iter()
                .all(|cue| 0.0 <= cue.start && cue.start < cue.end && cue.end <= duration)
                && cues.windows(2).all(|pair| pair[0].start <= pair[1].start);
            if aid.is_empty()
                || edit_index.contains_key(&aid)
                || !(0.0 < duration && duration < 3600.0)
                || !cues_valid
            {
                return Err("invalid mission recording".into());
            }
            let intro = item.lead_in;
            if !(0.0 <= intro && intro < duration) {
                return Err("invalid mission lead-in".into());
            }
            let follow = match &item.follow_signature {
                Some(signature) => Some(SongProbe::decode(signature)?),
                None => None,
            };
            let alignment = match &item.radio_alignment {
                Some(values) if !values.is_empty() => {
                    if values.len() != 3 {
                        return Err("invalid mission / radio alignment".into());
                    }
                    let (start, stop, offset) = (values[0], values[1], values[2]);
                    if !(0.0 <= start && start < stop && stop <= duration && offset.is_finite()) {
                        return Err("invalid mission / radio alignment".into());
                    }
                    Some((start, stop, offset))
                }
                _ => None,
            };
            let index = edits.len();
            add_series(
                &mut series,
                &mut postings,
                SeriesKind::Full,
                index,
                0,
                0,
                &item.fingerprints,
                duration,
                hop,
            )?;
            let full = (series.len() - 1) as u32;
            let exclusive = if !item.exclusive.is_empty() {
                add_series(
                    &mut series,
                    &mut postings,
                    SeriesKind::Exclusive,
                    index,
                    0,
                    0,
                    &item.exclusive,
                    duration,
                    hop,
                )?;
                Some((series.len() - 1) as u32)
            } else {
                None
            };
            let mut splices = Vec::new();
            for (splice_index, (before_rows, after_rows)) in item.splices.iter().enumerate() {
                add_series(
                    &mut series,
                    &mut postings,
                    SeriesKind::Before,
                    index,
                    splice_index,
                    0,
                    before_rows,
                    duration,
                    hop,
                )?;
                let before = (series.len() - 1) as u32;
                add_series(
                    &mut series,
                    &mut postings,
                    SeriesKind::After,
                    index,
                    splice_index,
                    0,
                    after_rows,
                    duration,
                    hop,
                )?;
                let after = (series.len() - 1) as u32;
                splices.push((before, after));
            }
            let (cues, skip_cues) = blank_first(cues);
            edit_index.insert(aid.clone(), index);
            edits.push(Edit {
                id: aid,
                title: item.title.clone(),
                artist: item.artist.clone(),
                duration,
                cues,
                skip_cues,
                intro,
                follow,
                alignment,
                full,
                exclusive,
                splices,
            });
        }

        for item in &document.scenes {
            let aid = item.audio_id.clone();
            if aid.is_empty() || scene_index.contains_key(&aid) || item.takes.is_empty() {
                return Err("invalid mission scene".into());
            }
            let scene_index_number = scenes.len();
            let mut edit_ids = item.edit_ids.clone();
            if let Some(edit_id) = &item.edit_id {
                if !edit_id.is_empty() {
                    edit_ids.push(edit_id.clone());
                }
            }
            let mut scene_edits = Vec::new();
            for edit_id in &edit_ids {
                let Some(&edit) = edit_index.get(edit_id) else {
                    return Err("unknown or ambiguous mission edit".into());
                };
                if edit_scene.contains_key(&edit) {
                    return Err("unknown or ambiguous mission edit".into());
                }
                edit_scene.insert(edit, scene_index_number);
                scene_edits.push(edit);
            }
            scene_index.insert(aid.clone(), scene_index_number);
            scenes.push(Scene {
                id: aid.clone(),
                edits: scene_edits.clone(),
            });
            radio_ids.push(item.radio_id.clone().unwrap_or_else(|| aid.clone()));
            if let Some(group) = &item.alternative_group {
                if !group.is_empty() {
                    alternates.insert(scene_index_number, group.clone());
                }
            }
            if let Some(shared) = item.shared_intro_until {
                if shared != 0.0 {
                    let shortest = scene_edits
                        .iter()
                        .map(|&edit| edits[edit].duration)
                        .fold(f64::INFINITY, f64::min);
                    if scene_edits.len() < 2 || !(0.0 < shared && shared <= shortest) {
                        return Err("invalid common intro".into());
                    }
                    shared_intro.insert(scene_index_number, shared);
                }
            }
            if item.allow_radio.unwrap_or(true) {
                radio_scenes.insert(scene_index_number);
            } else if scene_edits.is_empty() || item.song_signature.is_some() {
                return Err("a dedicated timeline needs a mission edit".into());
            }
            let lines = timeline(
                item.cues.as_ref(),
                &format!("mission_scene_{aid}"),
                version,
                language,
                library,
            )?;
            if !lines.is_empty() {
                let valid = lines
                    .iter()
                    .all(|cue| 0.0 <= cue.start && cue.start < cue.end)
                    && lines.windows(2).all(|pair| pair[0].start <= pair[1].start);
                if !valid {
                    return Err("invalid mission scene subtitles".into());
                }
                let (normal, skipped) = blank_first(lines);
                scene_cues.insert(scene_index_number, normal);
                scene_skip_cues.insert(scene_index_number, skipped);
            }
            if let Some(signature) = &item.song_signature {
                probes.insert(scene_index_number, SongProbe::decode(signature)?);
            }
            add_pairs(
                &mut series,
                &mut postings,
                SeriesKind::Speech,
                scene_index_number,
                &item.takes,
                hop,
            )?;
            add_pairs(
                &mut series,
                &mut postings,
                SeriesKind::Exit,
                scene_index_number,
                &item.cancel_takes,
                hop,
            )?;
        }

        for (index, edit) in edits.iter().enumerate() {
            if !edit_scene.contains_key(&index)
                && edit.exclusive.is_none()
                && edit.splices.is_empty()
            {
                return Err("mission recording needs distinguishing evidence".into());
            }
        }

        postings.sort_unstable_by_key(|posting| posting.hash);
        let mut bank = Self {
            rate: config.rate,
            hop,
            postings,
            series,
            edits,
            edit_index,
            scenes,
            scene_index,
            edit_scene,
            alternates,
            radio_ids,
            radio_scenes,
            shared_intro,
            scene_cues,
            scene_skip_cues,
            probes,
            probe_lyrics: HashMap::new(),
            edit: None,
            armed: HashMap::new(),
            last_cue: HashMap::new(),
            scene: None,
            first: HashMap::new(),
            last_end: None,
            scene_clock: None,
            scene_reacquire: true,
            probe_pending: HashMap::new(),
            probe_line: None,
            radio_shadow: None,
            clock: None,
            session_path: None,
            saved_session: None,
        };
        bank.reset();
        Ok(bank)
    }

    fn bind_music<L: MissionLibrary + ?Sized>(&mut self, library: &L) -> Result<()> {
        let scene_numbers: Vec<usize> = self.probes.keys().copied().collect();
        for scene in scene_numbers {
            let aid = self.scenes[scene].id.clone();
            if let Some((title, artist, duration)) = library.song_metadata_by_id(&aid)? {
                let (cues, skip_cues) = blank_first(library.cues_by_id(&aid)?);
                self.probe_lyrics.insert(
                    scene,
                    ProbeLyrics {
                        title,
                        artist,
                        cues,
                        skip_cues,
                        duration,
                    },
                );
            }
        }
        Ok(())
    }

    pub(crate) fn reset(&mut self) {
        self.edit = None;
        self.armed.clear();
        self.last_cue.clear();
        self.scene = None;
        self.session_path = None;
        self.saved_session = None;
        self.reset_capture();
    }

    fn session_state(&self) -> SessionState {
        SessionState {
            version: 1,
            armed: self
                .armed
                .iter()
                .filter_map(|(&scene, &time)| {
                    self.scenes.get(scene).map(|item| (item.id.clone(), time))
                })
                .collect(),
            last_cue: self
                .last_cue
                .iter()
                .filter_map(|(&scene, &time)| {
                    self.scenes.get(scene).map(|item| (item.id.clone(), time))
                })
                .collect(),
            scene: self.scene.and_then(|active| {
                self.scenes.get(active.scene).map(|item| SessionScene {
                    id: item.id.clone(),
                    origin: active.origin,
                    position: active.position,
                    seen: active.seen,
                    duration: active.duration,
                })
            }),
            edit: self.edit.and_then(|(edit, origin, seen)| {
                self.edits
                    .get(edit)
                    .map(|item| (item.id.clone(), origin, seen))
            }),
        }
    }

    fn restore_session(&mut self) {
        let Some(path) = self.session_path.as_deref() else {
            return;
        };
        let Ok(text) = fs::read_to_string(path) else {
            return;
        };
        let Ok(data) = serde_json::from_str::<SessionState>(&text) else {
            return;
        };
        if data.version != 1 {
            return;
        }
        let armed = data
            .armed
            .iter()
            .filter_map(|(id, &time)| {
                self.scene_index
                    .get(id)
                    .filter(|_| time.is_finite())
                    .map(|&scene| (scene, time))
            })
            .collect();
        let last_cue = data
            .last_cue
            .iter()
            .filter_map(|(id, &time)| {
                self.scene_index
                    .get(id)
                    .filter(|_| time.is_finite())
                    .map(|&scene| (scene, time))
            })
            .collect();
        let scene = data.scene.as_ref().and_then(|active| {
            let &scene = self.scene_index.get(&active.id)?;
            (active.origin.is_finite()
                && active.position.is_finite()
                && active.seen.is_finite()
                && active.duration.is_finite())
            .then_some(ScenePlayback {
                scene,
                origin: active.origin,
                position: active.position,
                seen: active.seen,
                duration: active.duration,
            })
        });
        let edit = data.edit.as_ref().and_then(|(id, origin, seen)| {
            let &edit = self.edit_index.get(id)?;
            (origin.is_finite() && seen.is_finite()).then_some((edit, *origin, *seen))
        });
        self.armed = armed;
        self.last_cue = last_cue;
        self.scene = scene;
        self.edit = edit;
        self.saved_session = Some(data);
    }

    /// Persist the one-shot mission state for a worker restart within the same
    /// app instance. Failures disable persistence instead of affecting music
    /// recognition, and unchanged states are not rewritten.
    pub(crate) fn persist(&mut self) {
        let Some(path) = self.session_path.clone() else {
            return;
        };
        let state = self.session_state();
        if let Some(saved) = &self.saved_session {
            if state == *saved {
                return;
            }
            let still_playing = match (&state.scene, &saved.scene) {
                (None, None) => true,
                (Some(now), Some(old)) => {
                    now.id == old.id
                        && (now.origin - old.origin).abs() < 0.65
                        && (now.seen - old.seen).abs() < 1.0
                }
                _ => false,
            };
            let same_edit = match (&state.edit, &saved.edit) {
                (None, None) => true,
                (Some(now), Some(old)) => {
                    now.0 == old.0 && (now.1 - old.1).abs() < 0.65 && (now.2 - old.2).abs() < 1.0
                }
                _ => false,
            };
            if still_playing
                && same_edit
                && state.armed == saved.armed
                && state.last_cue == saved.last_cue
            {
                return;
            }
        }
        let Ok(text) = serde_json::to_string(&state) else {
            self.session_path = None;
            return;
        };
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        let stem = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("mission-session");
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let temporary = parent.join(format!(".{stem}.{}.{nanos}.tmp", std::process::id()));
        let outcome = (|| -> std::io::Result<()> {
            let mut file = fs::File::create(&temporary)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            fs::rename(&temporary, &path)?;
            Ok(())
        })();
        match outcome {
            Ok(()) => self.saved_session = Some(state),
            Err(_) => {
                let _ = fs::remove_file(&temporary);
                self.session_path = None;
            }
        }
    }

    pub(crate) fn reset_capture(&mut self) {
        self.last_end = None;
        self.first.clear();
        self.scene_clock = None;
        self.scene_reacquire = true;
        self.probe_pending.clear();
        self.probe_line = None;
        self.radio_shadow = None;
        self.clock = None;
    }

    pub(crate) fn waiting(&self) -> bool {
        self.scene.is_none()
            && self.edit.is_none()
            && (!self.armed.is_empty()
                || self
                    .first
                    .keys()
                    .any(|(kind, _, _)| *kind == SeriesKind::Speech))
    }

    fn hits(
        &self,
        hashes: &[(i32, u32)],
        base: f64,
        end: f64,
        targets: Option<&HashSet<usize>>,
    ) -> HashMap<u32, Frames> {
        let mut offsets: HashMap<u32, Frames> = HashMap::new();
        let fresh_frame = (end - base - 1.5) / self.hop;
        for &(time, hash) in hashes {
            let fresh = f64::from(time + (hash & 63) as i32) >= fresh_frame;
            let start = self.postings.partition_point(|posting| posting.hash < hash);
            let end = self
                .postings
                .partition_point(|posting| posting.hash <= hash);
            if start == end {
                continue;
            }
            for posting in &self.postings[start..end] {
                let series = posting.series;
                let reference_time = posting.time;
                let info = &self.series[series as usize];
                if let Some(targets) = targets {
                    match info.kind {
                        SeriesKind::Speech => {
                            if info.phrase != 1
                                || !self.first.contains_key(&(
                                    SeriesKind::Speech,
                                    info.owner,
                                    info.slot,
                                ))
                            {
                                continue;
                            }
                        }
                        SeriesKind::Exit => {
                            if !self.armed.contains_key(&info.owner) {
                                continue;
                            }
                        }
                        _ => {
                            if info.kind != SeriesKind::Full || !targets.contains(&info.owner) {
                                continue;
                            }
                        }
                    }
                }
                if fresh || info.kind == SeriesKind::Before {
                    offsets
                        .entry(series)
                        .or_default()
                        .insert(time - reference_time, hash);
                }
            }
        }
        offsets
    }

    fn best(
        &self,
        offsets: &HashMap<u32, Frames>,
        base: f64,
        series: u32,
        votes: usize,
        origin: Option<f64>,
    ) -> Option<(usize, f64)> {
        let by_frame = offsets.get(&series)?;
        let mut best: Option<(usize, f64)> = None;
        for &frame in &by_frame.order {
            let start = base + f64::from(frame) * self.hop;
            if let Some(origin) = origin {
                if (start - origin).abs() > 0.14 {
                    continue;
                }
            }
            let mut unique: HashSet<u32> = HashSet::new();
            for delta in [-1, 0, 1] {
                if let Some(hashes) = by_frame.values.get(&(frame + delta)) {
                    unique.extend(hashes.iter().copied());
                }
            }
            let count = unique.len();
            if count >= votes && best.is_none_or(|(best_count, _)| count > best_count) {
                best = Some((count, start));
            }
        }
        best
    }

    fn scene_events(&mut self, hits: &HashMap<u32, Frames>, base: f64, end: f64) {
        let mut events: Vec<(f64, bool, usize)> = Vec::new();
        for (series_id, info) in self.series.iter().enumerate() {
            if !matches!(info.kind, SeriesKind::Speech | SeriesKind::Exit) {
                continue;
            }
            let Some((_, start)) = self.best(hits, base, series_id as u32, SPEECH_VOTES, None)
            else {
                continue;
            };
            let ending = start + info.duration;
            let (kind, owner, slot, phrase) = (info.kind, info.owner, info.slot, info.phrase);
            if phrase == 0 {
                self.first.insert((kind, owner, slot), ending);
            } else if let Some(first) = self.first.get(&(kind, owner, slot)).copied() {
                if (first - ending).abs() <= 0.18 {
                    events.push((ending, kind == SeriesKind::Exit, owner));
                }
            }
        }
        self.first.retain(|_, time| end - *time <= 3.0);
        events.sort_by(|a, b| {
            a.0.total_cmp(&b.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| self.scenes[a.2].id.cmp(&self.scenes[b.2].id))
        });
        for (ending, cancel, scene) in events {
            if cancel {
                if let Some(&armed_at) = self.armed.get(&scene) {
                    if ending >= armed_at {
                        self.armed.remove(&scene);
                        self.probe_pending.remove(&scene);
                        self.last_cue.insert(scene, ending);
                    }
                }
            } else if ending
                > self
                    .last_cue
                    .get(&scene)
                    .copied()
                    .unwrap_or(f64::NEG_INFINITY)
                    + 0.3
            {
                let playing_edit = self.edit.is_some_and(|(edit, origin, _)| {
                    self.edit_scene.get(&edit) == Some(&scene)
                        && end < origin + self.edits[edit].duration
                });
                if self.scene.is_some_and(|s| s.scene == scene) || playing_edit {
                    continue;
                }
                if let Some(group) = self.alternates.get(&scene).cloned() {
                    let armed: Vec<usize> = self.armed.keys().copied().collect();
                    for other in armed {
                        if other != scene
                            && self.alternates.get(&other) == Some(&group)
                            && self.armed.get(&other).copied().unwrap_or(f64::INFINITY) <= ending
                        {
                            self.armed.remove(&other);
                            self.probe_pending.remove(&other);
                        }
                    }
                }
                self.armed.insert(scene, ending);
                self.last_cue.insert(scene, ending);
            }
        }
    }

    fn follow_edit(
        &mut self,
        hits: &HashMap<u32, Frames>,
        base: f64,
        end: f64,
        radio: &RadioLine,
        pcm: Option<&[f32]>,
    ) {
        let Some((mut edit, origin, _)) = self.edit else {
            return;
        };
        if end >= origin + self.edits[edit].duration {
            self.edit = None;
            return;
        }
        let owner = self.edit_scene.get(&edit).copied();
        if let Some(owner) = owner {
            if let Some(&shared) = self.shared_intro.get(&owner) {
                if end - origin >= shared {
                    let mut candidates: Vec<(usize, usize)> = Vec::new();
                    for &candidate in &self.scenes[owner].edits {
                        if end - origin >= self.edits[candidate].duration {
                            continue;
                        }
                        if let Some((count, _)) = self.best(
                            hits,
                            base,
                            self.edits[candidate].full,
                            FOLLOW_VOTES,
                            Some(origin),
                        ) {
                            candidates.push((count, candidate));
                        }
                    }
                    candidates.sort_by(|a, b| {
                        b.0.cmp(&a.0)
                            .then_with(|| self.edits[b.1].id.cmp(&self.edits[a.1].id))
                    });
                    if !candidates.is_empty()
                        && (candidates.len() == 1
                            || candidates[0].0 as f64 >= 1.5 * candidates[1].0 as f64)
                    {
                        edit = candidates[0].1;
                    }
                }
            }
        }
        if let Some((_, start)) = self.best(
            hits,
            base,
            self.edits[edit].full,
            FOLLOW_VOTES,
            Some(origin),
        ) {
            self.edit = Some((edit, start, end));
            return;
        }
        if let (Some((start, stop, offset)), Some(owner)) = (self.edits[edit].alignment, owner) {
            if radio.audio_id.as_deref() == Some(self.scenes[owner].id.as_str())
                && radio.stamp == end
                && radio.locked
                && end < radio.expires
                && start <= end - origin
                && end - origin < stop
                && (radio.stamp - radio.pos + offset - origin).abs() < 0.35
            {
                self.edit = Some((edit, origin, end));
                return;
            }
        }
        if let (Some(probe), Some(pcm)) = (self.edits[edit].follow.as_ref(), pcm) {
            if pcm.len() as f64 >= f64::from(self.rate) * 2.1 {
                let take = (2.2 * f64::from(self.rate)).round_ties_even() as usize;
                let tail = if pcm.len() > take {
                    &pcm[pcm.len() - take..]
                } else {
                    pcm
                };
                let query = bandlimited(tail, self.rate);
                let stamp = end - query.len() as f64 / PROBE_RATE as f64;
                if let Some(aligned) =
                    probe.match_sample(&query, stamp, origin - 0.15, Some(origin))
                {
                    if (aligned - origin).abs() < 0.14 {
                        self.edit = Some((edit, aligned, end));
                    }
                }
            }
        }
    }

    pub(crate) fn step(
        &mut self,
        hashes: &[(i32, u32)],
        base: f64,
        end: f64,
        radio: &RadioLine,
        duration: f64,
        pcm: Option<&[f32]>,
        focused: bool,
    ) {
        if focused && !self.waiting() {
            return;
        }
        if let Some(pcm) = pcm {
            let rate = self.rate as usize;
            if pcm.len() >= rate && pcm[pcm.len() - rate..].iter().all(|&value| value == 0.0) {
                self.reset_capture();
                return;
            }
        }
        if let Some(last) = self.last_end {
            if !(0.0 < end - last && end - last <= CAPTURE_GAP) {
                self.reset_capture();
            }
        }
        self.last_end = Some(end);
        let targets: Option<HashSet<usize>> = if focused {
            let mut edits = HashSet::new();
            for &scene in self.armed.keys() {
                edits.extend(self.scenes[scene].edits.iter().copied());
            }
            Some(edits)
        } else {
            None
        };
        let hits = self.hits(hashes, base, end, targets.as_ref());
        self.scene_events(&hits, base, end);
        let mut winners: Vec<(usize, f64, usize)> = Vec::new();
        let edit_indices: Vec<usize> = if focused {
            let mut list: Vec<usize> = targets
                .as_ref()
                .map(|set| set.iter().copied().collect())
                .unwrap_or_default();
            list.sort_by(|a, b| self.edits[*a].id.cmp(&self.edits[*b].id));
            list
        } else {
            (0..self.edits.len()).collect()
        };
        for edit in edit_indices {
            let item = &self.edits[edit];
            let mut found = if focused {
                None
            } else {
                item.exclusive
                    .and_then(|series| self.best(&hits, base, series, EDIT_VOTES, None))
            };
            let cue = self
                .edit_scene
                .get(&edit)
                .and_then(|scene| self.armed.get(scene).copied());
            if let Some(cue) = cue {
                if let Some(aligned) = self.best(&hits, base, item.full, SPEECH_VOTES, None) {
                    let at = aligned.1 + item.intro;
                    if cue - 0.18 <= at
                        && at <= end
                        && found.is_none_or(|existing| aligned.0 > existing.0)
                    {
                        found = Some(aligned);
                    }
                }
            }
            if !focused {
                for &(before_series, after_series) in &item.splices {
                    if let Some(after) = self.best(&hits, base, after_series, SPLICE_VOTES, None) {
                        if found.is_none_or(|existing| after.0 > existing.0)
                            && self
                                .best(&hits, base, before_series, SPLICE_VOTES, Some(after.1))
                                .is_some()
                        {
                            found = Some(after);
                        }
                    }
                }
            }
            if let Some((count, origin)) = found {
                if 0.0 <= end - origin && end - origin <= item.duration {
                    winners.push((count, origin, edit));
                }
            }
        }
        winners.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.total_cmp(&a.1))
                .then_with(|| self.edits[b.2].id.cmp(&self.edits[a.2].id))
        });
        if winners.len() > 1 {
            let (_, first_origin, first_id) = winners[0];
            if let Some(owner) = self.edit_scene.get(&first_id).copied() {
                let collapse = self
                    .shared_intro
                    .get(&owner)
                    .is_some_and(|shared| end - first_origin < *shared)
                    && winners.iter().all(|&(_, origin, edit)| {
                        self.edit_scene.get(&edit) == Some(&owner)
                            && (origin - first_origin).abs() < 0.14
                    });
                if collapse {
                    if let Some(winner) = winners.iter().copied().min_by_key(|&(_, _, edit)| {
                        self.scenes[owner]
                            .edits
                            .iter()
                            .position(|&candidate| candidate == edit)
                            .unwrap_or(usize::MAX)
                    }) {
                        winners = vec![winner];
                    }
                }
            }
        }
        let mut new_edit = false;
        if !winners.is_empty()
            && (winners.len() == 1 || winners[0].0 as f64 >= 1.25 * winners[1].0 as f64)
        {
            let (_, origin, edit) = winners[0];
            new_edit = self.edit.is_none_or(|(old, old_origin, _)| {
                old != edit || (origin - old_origin).abs() >= 0.65
            });
            self.edit = Some((edit, origin, end));
        } else if self.edit.is_some() {
            self.follow_edit(&hits, base, end, radio, pcm);
        }

        if new_edit {
            if let Some(&edit) = self.edit.as_ref().map(|entry| &entry.0) {
                if let Some(scene) = self.edit_scene.get(&edit).copied() {
                    if let Some(&cue_end) = self.armed.get(&scene) {
                        if cue_end <= end + 0.18 {
                            self.armed.remove(&scene);
                            self.probe_pending.remove(&scene);
                        }
                    }
                    if self.scene.is_some_and(|active| active.scene == scene) {
                        self.scene = None;
                    }
                }
            }
        }
        let scoped = self.probe_song(pcm, end);
        if let Some(line) = scoped {
            let duration = line
                .audio_id
                .as_deref()
                .and_then(|id| self.scene_index.get(id).copied())
                .and_then(|scene| self.probe_lyrics.get(&scene))
                .map(|lyrics| lyrics.duration)
                .unwrap_or(0.0);
            self.follow_scene(&line, duration, end, true);
            self.probe_line = Some(line);
        } else if !focused
            && self
                .probe_line
                .as_ref()
                .is_none_or(|line| end >= line.expires)
        {
            self.follow_scene(&Line::from_radio(radio), duration, end, false);
        }
        self.advance_clock(end, radio, pcm);

        if !self.shadows(radio, end) {
            self.radio_shadow = None;
        }
        if let Some((edit, origin, seen)) = self.edit {
            if radio.locked && end < radio.expires {
                let expected = self
                    .edit_scene
                    .get(&edit)
                    .and_then(|scene| self.radio_ids.get(*scene));
                if radio.audio_id.as_ref() == expected
                    && end - seen < EDIT_MEMORY
                    && origin <= end
                    && end < origin + self.edits[edit].duration
                {
                    self.radio_shadow = Some((radio.audio_id.clone(), radio.stamp - radio.pos));
                }
            }
        }
    }

    pub(crate) fn shadows(&self, radio: &RadioLine, now: f64) -> bool {
        self.radio_shadow
            .as_ref()
            .is_some_and(|(audio_id, position)| {
                radio.locked
                    && now < radio.expires
                    && radio.audio_id == *audio_id
                    && (radio.stamp - radio.pos - position).abs() < 0.65
            })
    }

    fn probe_song(&mut self, pcm: Option<&[f32]>, now: f64) -> Option<Line> {
        let pcm = pcm?;
        if (pcm.len() as f64) < f64::from(self.rate) * 2.1 {
            return None;
        }
        let mut targets: HashSet<usize> = self
            .armed
            .keys()
            .copied()
            .filter(|scene| self.probe_lyrics.contains_key(scene))
            .collect();
        if let Some(scene) = self.scene {
            if self.probe_lyrics.contains_key(&scene.scene) {
                targets.insert(scene.scene);
            }
        }
        if targets.is_empty() {
            return None;
        }
        let take = (2.2 * f64::from(self.rate)).round_ties_even() as usize;
        let tail = if pcm.len() > take {
            &pcm[pcm.len() - take..]
        } else {
            pcm
        };
        let query = bandlimited(tail, self.rate);
        let start = now - query.len() as f64 / PROBE_RATE as f64;
        let mut sorted: Vec<usize> = targets.into_iter().collect();
        sorted.sort_by(|a, b| self.scenes[*a].id.cmp(&self.scenes[*b].id));
        for scene in sorted {
            let active = self.scene.filter(|active| active.scene == scene);
            let cue = self
                .armed
                .get(&scene)
                .copied()
                .unwrap_or_else(|| self.last_cue.get(&scene).copied().unwrap_or(-1.0e9));
            let mut origin = active.and_then(|active| {
                self.probes.get(&scene).and_then(|probe| {
                    probe.match_sample(&query, start, cue - 0.18, Some(active.origin))
                })
            });
            if origin.is_none() {
                let found = match self.probes.get(&scene) {
                    Some(probe) => probe.match_sample(&query, start, cue - 0.18, None),
                    None => None,
                };
                let Some(found) = found else {
                    continue;
                };
                let previous = self.probe_pending.get(&scene).copied();
                self.probe_pending.insert(scene, (found, now));
                if previous.is_none_or(|(old, at)| now - at > 3.0 || (found - old).abs() > 0.075) {
                    continue;
                }
                origin = Some(found);
                if active.is_some() {
                    self.scene_reacquire = true;
                }
            } else {
                self.probe_pending.remove(&scene);
            }
            let Some(duration) = self.probe_lyrics.get(&scene).map(|lyrics| lyrics.duration) else {
                continue;
            };
            let origin = origin.expect("origin recorded");
            let position = now - origin;
            if let Some(active) = active {
                if (origin - active.origin).abs() >= 0.65
                    && !(5.0f64.max(active.position - 6.0) <= position
                        && position <= active.position + 1.25f64.max(now - active.seen + 0.65))
                {
                    continue;
                }
            }
            if 0.0 <= position && position <= duration {
                return Some(Line {
                    locked: true,
                    audio_id: Some(self.scenes[scene].id.clone()),
                    pos: position,
                    stamp: now,
                    expires: (now + 5.0).min(origin + duration + 0.03),
                });
            }
        }
        if let Some(scene) = self.scene {
            if now >= scene.origin + scene.duration && scene.position >= scene.duration - 12.0 {
                self.scene = None;
                self.probe_line = None;
            }
        }
        None
    }

    fn follow_scene(&mut self, radio: &Line, duration: f64, now: f64, verified_probe: bool) {
        self.scene_clock = None;
        let previous = self.scene;
        if !radio.locked || now >= radio.expires {
            self.scene_reacquire = true;
            return;
        }
        let aid = radio.audio_id.clone();
        let origin = radio.stamp - radio.pos;
        let position = now - origin;
        let matches = previous
            .is_some_and(|active| aid.as_deref() == Some(self.scenes[active.scene].id.as_str()));
        if matches {
            let active = previous.expect("matches implies active");
            let same_clock = (origin - active.origin).abs() < 0.65;
            let resumed = self.scene_reacquire
                && position >= 0.0f64.max(active.position - 0.65)
                && position <= active.position + 1.25f64.max(now - active.seen + 0.65);
            let cut = verified_probe
                && position >= 5.0f64.max(active.position - 6.0)
                && position <= active.position + 1.25f64.max(now - active.seen + 0.65)
                && active.position < active.duration - 1.5;
            if same_clock || resumed || cut {
                if position >= duration {
                    self.scene = None;
                } else {
                    self.scene = Some(ScenePlayback {
                        scene: active.scene,
                        origin,
                        position,
                        seen: now,
                        duration,
                    });
                    self.scene_clock = Some(origin);
                }
                self.scene_reacquire = false;
                return;
            }
            if verified_probe {
                return;
            }
            self.scene = None;
        } else if previous.is_some_and(|active| active.position >= active.duration - 1.5) {
            self.scene = None;
        }

        let Some(scene) = aid
            .as_deref()
            .and_then(|id| self.scene_index.get(id).copied())
        else {
            return;
        };
        if !self.radio_scenes.contains(&scene) {
            return;
        }
        let Some(cue) = self.armed.get(&scene).copied() else {
            return;
        };
        if origin >= cue - 0.18 && 0.0 <= position && position < duration {
            self.scene = Some(ScenePlayback {
                scene,
                origin,
                position,
                seen: now,
                duration,
            });
            self.scene_clock = Some(origin);
            self.scene_reacquire = false;
            self.armed.remove(&scene);
        }
    }

    fn advance_clock(&mut self, now: f64, radio: &RadioLine, pcm: Option<&[f32]>) {
        enum Source<'a> {
            Edit {
                id: String,
                origin: f64,
                seen: f64,
                cues: &'a [Cue],
                duration: f64,
                owner: Option<&'a String>,
                probe: Option<&'a SongProbe>,
            },
            Scene {
                id: String,
                origin: f64,
                seen: f64,
                cues: &'a [Cue],
                duration: f64,
                owner: String,
                probe: Option<&'a SongProbe>,
            },
        }
        let source = if let Some((edit, origin, seen)) = self.edit {
            let item = &self.edits[edit];
            let owner = self
                .edit_scene
                .get(&edit)
                .and_then(|scene| self.radio_ids.get(*scene));
            Source::Edit {
                id: item.id.clone(),
                origin,
                seen,
                cues: item.cues.as_ref(),
                duration: item.duration,
                owner,
                probe: item.follow.as_ref(),
            }
        } else if let Some(scene) = self
            .scene
            .filter(|scene| self.probe_lyrics.contains_key(&scene.scene))
        {
            let id = self.scenes[scene.scene].id.clone();
            let lyrics = self.probe_lyrics.get(&scene.scene).expect("checked");
            let cues = self
                .scene_cues
                .get(&scene.scene)
                .map(|cues| cues.as_ref())
                .unwrap_or(lyrics.cues.as_ref());
            let mut seen = scene.seen;
            if !self
                .probe_line
                .as_ref()
                .is_some_and(|line| line.stamp == now)
            {
                seen = seen.min(radio.stamp);
            }
            Source::Scene {
                id: id.clone(),
                origin: scene.origin,
                seen,
                cues,
                duration: lyrics.duration,
                owner: id,
                probe: self.probes.get(&scene.scene),
            }
        } else {
            self.clock = None;
            return;
        };
        let (id, origin, seen, cues, duration, owner, probe) = match source {
            Source::Edit {
                id,
                origin,
                seen,
                cues,
                duration,
                owner,
                probe,
            } => (id, origin, seen, cues, duration, owner.cloned(), probe),
            Source::Scene {
                id,
                origin,
                seen,
                cues,
                duration,
                owner,
                probe,
            } => (id, origin, seen, cues, duration, Some(owner), probe),
        };
        let same = self
            .clock
            .as_ref()
            .is_some_and(|clock| clock.id == id && (clock.origin - origin).abs() < 0.14);
        let mut new_clock: Option<LyricClock>;
        if seen == now {
            let stable = same
                && self.clock.as_ref().is_some_and(|clock| {
                    0.0 < now - clock.confirmed && now - clock.confirmed <= PREDICTION_LIMIT
                });
            let mut adjusted = origin;
            if stable {
                let clock = self.clock.as_ref().expect("same implies clock");
                adjusted = clock.origin + 0.35 * (origin - clock.origin);
            }
            let skip = if same {
                self.clock.as_ref().expect("same implies clock").skip_first
            } else {
                cues.len() > 1
                    && cues[0].start <= now - adjusted
                    && cues[0].end - (now - adjusted) < 0.75
            };
            new_clock = Some(LyricClock {
                id,
                origin: adjusted,
                confirmed: now,
                expires: now + EDIT_MEMORY,
                stable,
                skip_first: skip,
            });
        } else if !same
            || now >= origin + duration
            || (radio.locked
                && now < radio.expires
                && self
                    .clock
                    .as_ref()
                    .is_some_and(|clock| radio.stamp > clock.confirmed)
                && (radio.audio_id.as_deref() != owner.as_deref()
                    || (self.scene.is_some() && (radio.stamp - radio.pos - origin).abs() >= 0.65)))
        {
            self.clock = None;
            return;
        } else {
            let clock = self.clock.as_ref().expect("same implies clock");
            if !clock.stable
                || now - clock.confirmed >= PREDICTION_LIMIT
                || probe.is_none()
                || pcm.is_none_or(|pcm| (pcm.len() as f64) < f64::from(self.rate) * 2.1)
            {
                return;
            }
            let pcm = pcm.expect("checked");
            let take = (2.2 * f64::from(self.rate)).round_ties_even() as usize;
            let tail = if pcm.len() > take {
                &pcm[pcm.len() - take..]
            } else {
                pcm
            };
            let query = bandlimited(tail, self.rate);
            let probe = probe.expect("checked");
            if !probe.supports(
                &query,
                now - query.len() as f64 / PROBE_RATE as f64,
                clock.origin,
            ) {
                return;
            }
            new_clock = None;
        }
        let clock = new_clock
            .take()
            .unwrap_or_else(|| self.clock.take().expect("existing clock"));
        let mut clock = clock;
        if clock.stable {
            let until = clock.origin + predict_until(cues, now - clock.origin, self.edit.is_none());
            clock.expires = until
                .min(clock.confirmed + PREDICTION_LIMIT)
                .min(clock.origin + duration);
        }
        self.clock = Some(clock);
    }

    pub(crate) fn presentation(
        &self,
        radio: &RadioLine,
        ordinary: Option<&OrdinaryMusic>,
        now: f64,
    ) -> Option<MissionPresentation> {
        if let Some(clock) = &self.clock {
            if clock.origin <= now && now < clock.expires {
                let (title, artist, cues, duration) =
                    if let Some(&edit_index) = self.edit_index.get(&clock.id) {
                        let item = &self.edits[edit_index];
                        let cues = if clock.skip_first {
                            Arc::clone(&item.skip_cues)
                        } else {
                            Arc::clone(&item.cues)
                        };
                        (item.title.clone(), item.artist.clone(), cues, item.duration)
                    } else {
                        let &scene = self.scene_index.get(&clock.id)?;
                        let lyrics = self.probe_lyrics.get(&scene)?;
                        let cues = if clock.skip_first {
                            match self.scene_skip_cues.get(&scene) {
                                Some(cues) => Arc::clone(cues),
                                None => Arc::clone(&lyrics.skip_cues),
                            }
                        } else {
                            match self.scene_cues.get(&scene) {
                                Some(cues) => Arc::clone(cues),
                                None => Arc::clone(&lyrics.cues),
                            }
                        };
                        (
                            lyrics.title.clone(),
                            lyrics.artist.clone(),
                            cues,
                            lyrics.duration,
                        )
                    };
                return Some(MissionPresentation {
                    audio_id: format!("mission:{}", clock.id),
                    title,
                    artist,
                    cues,
                    duration,
                    locked: true,
                    line_pos: 0.0,
                    line_stamp: clock.origin,
                    line_expires: clock.expires,
                });
            }
        }
        let active = self.scene?;
        if self.probe_lyrics.contains_key(&active.scene)
            || radio.audio_id.as_deref() != Some(self.scenes[active.scene].id.as_str())
            || self.scene_clock.is_none()
        {
            return None;
        }
        let ordinary = ordinary?;
        let cues = match self.scene_cues.get(&active.scene) {
            Some(cues) => Arc::clone(cues),
            None => Arc::clone(&ordinary.cues),
        };
        Some(MissionPresentation {
            audio_id: format!("mission:{}", self.scenes[active.scene].id),
            title: ordinary.title.clone(),
            artist: ordinary.artist.clone(),
            cues,
            duration: ordinary.duration,
            locked: radio.locked,
            line_pos: radio.pos,
            line_stamp: radio.stamp,
            line_expires: radio.expires,
        })
    }
}

fn predict_until(cues: &[Cue], position: f64, shared: bool) -> f64 {
    let until = position + 2.5;
    let mut last_stop = 0.0f64;
    for cue in cues {
        let (start, stop) = (cue.start, cue.end);
        if stop <= position {
            last_stop = stop;
            continue;
        }
        if start <= position && stop - start > 3.5 && stop - position > 1.5 {
            return (position + 6.0).min(stop);
        }
        if shared && last_stop != 0.0 && start > position && start - last_stop > 1.5 {
            return until.min(start);
        }
        if start <= until && until < stop {
            return (position + 6.0).min(stop);
        }
        if start > until {
            break;
        }
        last_stop = stop;
    }
    until
}

struct Frames {
    values: HashMap<i32, HashSet<u32>>,
    order: Vec<i32>,
}

impl Default for Frames {
    fn default() -> Self {
        Self {
            values: HashMap::new(),
            order: Vec::new(),
        }
    }
}

impl Frames {
    fn insert(&mut self, frame: i32, hash: u32) {
        if !self.values.contains_key(&frame) {
            self.order.push(frame);
        }
        self.values.entry(frame).or_default().insert(hash);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mission_song_probe::{encode, SongProbe};
    use serde_json::json;

    const HOP: f64 = 256.0 / 11025.0;

    fn fingerprints(start: i64, number: i64) -> Vec<[i64; 2]> {
        (0..20)
            .map(|i| [start + i, 64 * (number + i) + 1])
            .collect()
    }

    fn document() -> Value {
        let exclusive = fingerprints(20, 10);
        let mut full = exclusive.clone();
        full.extend(fingerprints(45, 50));
        json!({
            "version": 1,
            "fingerprint": [1, 11025, 70, 512, 256],
            "edits": [{
                "id": "edit",
                "title": "Song",
                "artist": "",
                "duration": 5,
                "exclusive": exclusive,
                "fingerprints": full,
                "cues": {"zh-Hans": [[0, 2, "Alternate lyric", "剧情字幕", ""]]}
            }],
            "scenes": [{
                "audio_id": "radio",
                "takes": [[
                    {"scene_end": 5, "fingerprints": fingerprints(20, 200)},
                    {"scene_end": 5, "fingerprints": fingerprints(178, 240)}
                ]]
            }]
        })
    }

    fn cue(start: f64, end: f64, source: &str, translation: &str) -> Cue {
        Cue {
            start,
            end,
            source: source.into(),
            translation: translation.into(),
            speaker: String::new(),
        }
    }

    struct MockLibrary {
        subtitle_db: bool,
        source_only: bool,
        rows: HashMap<String, Vec<Cue>>,
        metadata: HashMap<String, (String, String, f64)>,
    }

    impl Default for MockLibrary {
        fn default() -> Self {
            Self {
                subtitle_db: true,
                source_only: false,
                rows: HashMap::new(),
                metadata: HashMap::new(),
            }
        }
    }

    impl MissionLibrary for MockLibrary {
        fn has_subtitle_db(&self) -> bool {
            self.subtitle_db
        }

        fn cues_by_id(&self, audio_id: &str) -> Result<Vec<Cue>> {
            let mut rows = self.rows.get(audio_id).cloned().unwrap_or_default();
            if self.source_only {
                for cue in &mut rows {
                    cue.translation.clear();
                }
            }
            Ok(rows)
        }

        fn song_metadata_by_id(&self, audio_id: &str) -> Result<Option<(String, String, f64)>> {
            Ok(self.metadata.get(audio_id).cloned())
        }
    }

    fn bank_with(value: &Value, language: &str, library: Option<&MockLibrary>) -> MissionLyrics {
        let document: Document = serde_json::from_value(value.clone()).expect("document");
        MissionLyrics::new(&EngineConfig::default(), language, &document, library)
            .expect("mission bank")
    }

    fn radio_line(end: f64, song_start: Option<f64>) -> RadioLine {
        match song_start {
            None => RadioLine::searching(),
            Some(start) => RadioLine {
                locked: true,
                audio_id: Some("radio".into()),
                pos: end - start,
                stamp: end,
                expires: end + 5.0,
            },
        }
    }

    struct T {
        document: Value,
        bank: MissionLyrics,
        guard: Vec<[i64; 2]>,
        jason: Vec<[i64; 2]>,
        exclusive: Vec<[i64; 2]>,
        shared: Vec<[i64; 2]>,
        bar: Vec<[i64; 2]>,
        deck: Vec<[i64; 2]>,
    }

    impl T {
        fn new() -> Self {
            let document = document();
            let bank = bank_with(&document, "zh-Hans", None);
            Self {
                document,
                bank,
                guard: fingerprints(20, 200),
                jason: fingerprints(178, 240),
                exclusive: fingerprints(20, 10),
                shared: fingerprints(45, 50),
                bar: Vec::new(),
                deck: Vec::new(),
            }
        }

        fn rebuild(&mut self) {
            self.bank = bank_with(&self.document, "zh-Hans", None);
        }

        fn feed(
            &mut self,
            clip: &[[i64; 2]],
            end: f64,
            ref_start: f64,
            song_start: Option<f64>,
        ) -> Option<MissionPresentation> {
            let line = radio_line(end, song_start);
            let base = end - 2.9;
            let rows: Vec<(i32, u32)> = if clip.is_empty() {
                Vec::new()
            } else {
                let shift = ((ref_start - base) / HOP).round_ties_even() as i64;
                clip.iter()
                    .filter_map(|&[frame, hash]| {
                        let frame = frame + shift;
                        (frame >= 0).then_some((frame as i32, hash as u32))
                    })
                    .collect()
            };
            self.bank.step(&rows, base, end, &line, 10.0, None, false);
            let ordinary = OrdinaryMusic {
                title: "Song".into(),
                artist: String::new(),
                cues: vec![cue(2.0, 3.0, "radio lyric", "")].into(),
                duration: 10.0,
            };
            self.bank.presentation(&line, Some(&ordinary), end)
        }

        fn scene(&mut self, second_shift: f64, include_first: bool) {
            let guard = self.guard.clone();
            if include_first {
                self.feed(&guard, 31.2, 30.0, None);
            }
            self.feed(&[], 33.0, 0.0, None);
            let jason = self.jason.clone();
            self.feed(&jason, 35.0, 30.0 + second_shift, None);
        }

        fn with_exit(&mut self) {
            self.bar = fingerprints(20, 400);
            self.deck = fingerprints(178, 440);
            self.document["scenes"][0]["cancel_takes"] = json!([[
                {"scene_end": 5, "fingerprints": self.bar},
                {"scene_end": 5, "fingerprints": self.deck}
            ]]);
            self.rebuild();
            self.scene(0.0, true);
        }

        fn leave(&mut self, shift: f64) {
            let bar = self.bar.clone();
            self.feed(&bar, 41.2, 40.0, None);
            self.feed(&[], 43.0, 0.0, None);
            let deck = self.deck.clone();
            self.feed(&deck, 45.0, 40.0 + shift, None);
        }

        fn lock_edit(&mut self) {
            self.document["edits"][0]["duration"] = json!(35);
            self.document["edits"][0]["cues"] = json!({"zh-Hans": [
                [0, 1.65, "One", "一", ""],
                [2, 3.2, "Two", "二", ""],
                [3.5, 7, "Three", "三", ""],
                [7.5, 9, "Four", "四", ""]
            ]});
            self.rebuild();
            let exclusive = self.exclusive.clone();
            let first = self.feed(&exclusive, 11.4, 10.0, None).expect("first");
            assert_eq!(snapshot_index(&first, 0.0, 11.4), -1);
            assert!(!self.bank.clock.as_ref().expect("clock").stable);
            let shared = self.shared.clone();
            self.feed(&shared, 11.9, 10.0, None);
            assert!(self.bank.clock.as_ref().expect("clock").stable);
        }
    }

    fn has_text(cue: &Cue) -> bool {
        !cue.source.trim().is_empty() || !cue.translation.trim().is_empty()
    }

    fn snapshot_index(presentation: &MissionPresentation, offset: f64, now: f64) -> i64 {
        if !presentation.active_at(now) {
            return -1;
        }
        let at = presentation.position_at(now) + offset;
        let cues = &presentation.cues;
        let following = cues.partition_point(|cue| cue.start <= at);
        for index in (0..following).rev() {
            if at < cues[index].end && has_text(&cues[index]) {
                return index as i64;
            }
        }
        -1
    }

    #[test]
    fn music_pack_overrides_legacy_lyrics_and_keeps_radio_separate() {
        let document = document();
        let mut library = MockLibrary::default();
        library
            .rows
            .insert("radio".into(), vec![cue(0.0, 2.0, "Radio", "电台")]);
        library.rows.insert(
            "mission_edit_edit".into(),
            vec![cue(0.0, 2.0, "Edit", "剪辑")],
        );
        library.rows.insert(
            "mission_scene_radio".into(),
            vec![cue(0.0, 2.0, "Scene", "剧情")],
        );
        let bank = bank_with(&document, "zh-Hans", Some(&library));
        assert_eq!(bank.edits[0].cues[0].source, "Edit");
        assert_eq!(bank.edits[0].cues[0].translation, "剪辑");
        assert_eq!(bank.scene_cues[&0][0].source, "Scene");
        assert_eq!(bank.scene_cues[&0][0].translation, "剧情");
        assert_eq!(library.cues_by_id("radio").unwrap()[0].source, "Radio");

        let mut v2 = document.clone();
        v2["version"] = json!(2);
        v2["edits"][0].as_object_mut().unwrap().remove("cues");
        library.source_only = true;
        let bank = bank_with(&v2, "ko", Some(&library));
        assert_eq!(bank.edits[0].cues[0].source, "Edit");
        assert_eq!(bank.edits[0].cues[0].translation, "");
        assert_eq!(bank.scene_cues[&0][0].source, "Scene");
        assert_eq!(bank.scene_cues[&0][0].translation, "");

        library.rows.remove("mission_edit_edit");
        let parsed: Document = serde_json::from_value(v2).unwrap();
        let error = match MissionLyrics::new(
            &EngineConfig::default(),
            "zh-Hans",
            &parsed,
            Some(&library),
        ) {
            Ok(_) => panic!("expected missing edit cue error"),
            Err(error) => error.to_string(),
        };
        assert!(error.contains("language pack lacks"), "{error}");
    }

    #[test]
    fn translation_fallback_keeps_the_original_task_timing() {
        let mut document = document();
        document["scenes"][0]["cues"] = document["edits"][0]["cues"].clone();
        for (locale, translation) in [
            ("zh-Hant", "剧情字幕"),
            ("zh-hans", "剧情字幕"),
            ("en", ""),
            ("ko", ""),
            ("es-419", ""),
        ] {
            let bank = bank_with(&document, locale, None);
            assert_eq!(bank.edits[0].cues[0].translation, translation, "{locale}");
            assert_eq!(bank.scene_cues[&0], bank.edits[0].cues);
        }
        document["edits"][0]["cues"]["es"] = json!([[0, 2, "Alternate lyric", "Otra letra", ""]]);
        let bank = bank_with(&document, "es-419", None);
        assert_eq!(bank.edits[0].cues[0].translation, "Otra letra");
    }

    #[test]
    fn shared_audio_is_not_proof_and_edit_chooses_its_own_clock() {
        let mut t = T::new();
        assert!(t.feed(&t.shared.clone(), 11.2, 10.0, Some(8.0)).is_none());
        let exclusive = t.exclusive.clone();
        let view = t
            .feed(&exclusive, 11.4, 10.0, Some(8.0))
            .expect("edit override");
        assert_eq!(view.audio_id, "mission:edit");
        assert_eq!(view.duration, 5.0);
        assert!((view.line_stamp - 10.0).abs() < HOP);
        assert_eq!(view.cues[0].source, "Alternate lyric");
        assert_eq!(view.cues[0].translation, "剧情字幕");
        let shared = t.shared.clone();
        assert!(t.feed(&shared, 11.9, 10.0, None).is_some());
        let shared = t.shared.clone();
        t.feed(&shared, 13.9, 12.4, Some(12.4));
        let shared = t.shared.clone();
        assert!(t.feed(&shared, 15.4, 12.4, Some(12.4)).is_none());
    }

    #[test]
    fn scene_switches_only_new_playback_and_consumes_the_cue() {
        let mut t = T::new();
        t.scene(0.0, true);
        assert!(t.feed(&[], 36.0, 0.0, Some(30.0)).is_none());
        let view = t.feed(&[], 38.0, 0.0, Some(37.0)).expect("mission scene");
        assert_eq!(view.cues[0].source, "radio lyric");
        assert_eq!(view.audio_id, "mission:radio");
        assert_eq!(view.position_at(38.0), 1.0);
        assert!(t.feed(&[], 39.0, 0.0, Some(38.0)).is_none());
    }

    #[test]
    fn extra_tick_needs_the_right_cue_and_rejects_shared_music_in_preroll() {
        let mut t = T::new();
        t.document["scenes"][0]["edit_ids"] = json!(["edit"]);
        t.document["scenes"][0]["allow_radio"] = json!(false);
        t.document["edits"][0]["lead_in"] = json!(1.5);
        t.rebuild();
        let line = RadioLine::searching();
        let exclusive = raw_hashes(&t.exclusive);
        t.bank.step(&exclusive, 40.0, 41.6, &line, 0.0, None, true);
        assert!(t.bank.edit.is_none());
        t.scene(0.0, true);
        assert!(t.bank.waiting());
        let shared = raw_hashes(&t.shared);
        t.bank.step(&shared, 40.0, 41.3, &line, 0.0, None, true);
        assert!(t.bank.edit.is_none());
        t.bank.step(&shared, 40.0, 41.625, &line, 0.0, None, true);
        let edit = t.bank.edit.expect("edit");
        assert_eq!(edit.0, 0);
        assert!((edit.1 - 40.0).abs() < 1e-9);
        assert!((edit.2 - 41.625).abs() < 1e-9);
        assert!(!t.bank.waiting());
        t.bank.reset();
        t.bank.step(&exclusive, 40.0, 41.2, &line, 0.0, None, false);
        assert_eq!(t.bank.edit.expect("edit").0, 0);
    }

    fn raw_hashes(clip: &[[i64; 2]]) -> Vec<(i32, u32)> {
        clip.iter()
            .map(|&[frame, hash]| (frame as i32, hash as u32))
            .collect()
    }

    #[test]
    fn extra_tick_cannot_steal_a_different_song_or_override_an_exit() {
        let mut t = T::new();
        t.with_exit();
        let line = RadioLine::searching();
        let exclusive = raw_hashes(&t.exclusive);
        t.bank.step(&exclusive, 40.0, 41.2, &line, 0.0, None, true);
        assert!(t.bank.edit.is_none());
        let bar = raw_hashes(&t.bar);
        t.bank.step(&bar, 40.0, 41.325, &line, 0.0, None, true);
        t.bank.step(&[], 41.0, 43.0, &line, 0.0, None, true);
        let deck = raw_hashes(&t.deck);
        t.bank.step(&deck, 40.0, 45.0, &line, 0.0, None, true);
        assert!(!t.bank.waiting());
    }

    #[test]
    fn first_phrase_only_enables_its_reply_until_the_pair_is_complete() {
        let mut t = T::new();
        let guard = t.guard.clone();
        t.feed(&guard, 31.2, 30.0, None);
        assert!(t.bank.waiting());
        let line = RadioLine::searching();
        let exclusive = raw_hashes(&t.exclusive);
        t.bank.step(&exclusive, 31.0, 32.2, &line, 0.0, None, true);
        assert!(t.bank.edit.is_none());
        assert!(t.bank.armed.is_empty());
        t.bank.step(&[], 31.0, 33.0, &line, 0.0, None, false);
        let jason = raw_hashes(&t.jason);
        t.bank.step(&jason, 30.5, 35.125, &line, 0.0, None, true);
        assert!(t.bank.armed.is_empty());
        t.bank.step(&jason, 30.0, 35.25, &line, 0.0, None, true);
        assert!(t.bank.armed.contains_key(&0));
        assert!(t.bank.clock.is_none());
    }

    #[test]
    fn projection_can_start_on_line_two_and_never_replays_or_fills_gaps() {
        let mut t = T::new();
        t.lock_edit();
        let view = t.feed(&[], 12.25, 0.0, None).expect("view");
        let indices: Vec<i64> = [12.25, 13.3, 13.6, 16.5]
            .into_iter()
            .map(|now| snapshot_index(&view, 0.0, now))
            .collect();
        assert_eq!(indices, vec![1, -1, 2, 2]);
        t.feed(&[], 14.5, 0.0, None);
        assert!(t.feed(&[], 16.5, 0.0, None).is_some());
        assert!(t.feed(&[], 17.6, 0.0, None).is_none());
        assert_eq!(t.bank.clock.as_ref().expect("clock").confirmed, 11.9);
    }

    #[test]
    fn projection_stops_on_reset_silence_or_different_confirmed_music() {
        let mut t = T::new();
        t.lock_edit();
        t.bank.reset_capture();
        assert!(t.feed(&[], 12.0, 0.0, None).is_none());
        t.lock_edit();
        let line = RadioLine::searching();
        t.bank
            .step(&[], 10.0, 12.0, &line, 0.0, Some(&vec![0.0; 11025]), false);
        assert!(t.feed(&[], 12.5, 0.0, None).is_none());
        t.lock_edit();
        assert!(t.feed(&[], 12.25, 0.0, Some(12.0)).is_none());
        assert!(t.feed(&[], 12.75, 0.0, None).is_none());
    }

    #[test]
    fn fresh_clock_change_discards_the_old_prediction() {
        let mut t = T::new();
        t.lock_edit();
        let exclusive = t.exclusive.clone();
        let view = t.feed(&exclusive, 13.4, 12.0, None).expect("view");
        assert!((view.line_stamp - 12.0).abs() < HOP);
        assert!(!t.bank.clock.as_ref().expect("clock").stable);
        assert_eq!(snapshot_index(&view, 0.0, 13.4), -1);
    }

    #[test]
    fn weak_support_needs_a_confirmed_clock_and_cannot_retime_it() {
        let mut track_state = 42u64;
        let track: Vec<f32> = (0..10 * 5000)
            .map(|_| {
                track_state = track_state
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                ((track_state >> 33) as f32 / (1u64 << 31) as f32) * 2.0 - 1.0
            })
            .collect();
        let probe = SongProbe::decode(&encode(&track, 5000)).expect("probe");
        let sample = bandlimited(&track[10_000..21_000], 5000);
        assert!(probe.supports(&sample, 32.0, 30.0));
        assert!(!probe.supports(&sample, 32.0, 30.05));
        assert!(!probe.supports(&vec![0.0; sample.len()], 32.0, 30.0));
        let mut t = T::new();
        t.bank.edits[0].follow = Some(probe);
        let line = RadioLine::searching();
        t.bank
            .step(&[], 30.0, 32.0, &line, 0.0, Some(&sample), false);
        assert!(t.bank.clock.is_none());
    }

    #[test]
    fn shared_track_cannot_run_across_a_long_break_or_renew_from_coasting() {
        let mut t = T::new();
        t.scene(0.0, true);
        t.bank.probe_lyrics.insert(
            0,
            ProbeLyrics {
                title: "Song".into(),
                artist: String::new(),
                cues: vec![cue(0.0, 2.0, "One", "一"), cue(4.0, 6.0, "Two", "二")].into(),
                skip_cues: Vec::new().into(),
                duration: 10.0,
            },
        );
        assert!(t.feed(&[], 38.0, 0.0, Some(37.0)).is_some());
        let view = t.feed(&[], 39.5, 0.0, Some(37.0)).expect("view");
        assert_eq!(view.line_expires, 41.0);
        let coast = RadioLine {
            locked: true,
            audio_id: Some("radio".into()),
            pos: 2.5,
            stamp: 39.5,
            expires: 44.5,
        };
        t.bank.step(&[], 38.0, 41.0, &coast, 10.0, None, false);
        assert_eq!(t.bank.clock.as_ref().expect("clock").confirmed, 39.5);
        let ordinary = OrdinaryMusic {
            title: "Song".into(),
            artist: String::new(),
            cues: Vec::new().into(),
            duration: 10.0,
        };
        assert!(t.bank.presentation(&coast, Some(&ordinary), 41.0).is_none());
        assert!(t.feed(&[], 42.0, 0.0, Some(37.0)).is_some());
        assert!(t.feed(&[], 43.0, 0.0, Some(38.0)).is_none());
    }

    #[test]
    fn matching_edit_consumes_the_same_song_context() {
        let mut t = T::new();
        t.document["scenes"][0]["edit_id"] = json!("edit");
        t.rebuild();
        t.scene(0.0, true);
        assert!(t.bank.armed.contains_key(&0));
        let exclusive = t.exclusive.clone();
        assert!(t.feed(&exclusive, 45.0, 44.0, None).is_some());
        assert!(!t.bank.armed.contains_key(&0));
        assert!(t.feed(&[], 55.0, 0.0, Some(54.0)).is_none());
    }

    #[test]
    fn scene_needs_both_aligned_phrases() {
        let mut t = T::new();
        t.scene(0.0, false);
        assert!(t.feed(&[], 37.0, 0.0, Some(36.0)).is_none());
        t.bank.reset();
        t.scene(0.5, true);
        assert!(t.feed(&[], 37.0, 0.0, Some(36.0)).is_none());
    }

    #[test]
    fn scene_waits_for_the_next_track_with_no_timeout() {
        let mut t = T::new();
        t.scene(0.0, true);
        t.bank.reset_capture();
        assert!(t.feed(&[], 500.0, 0.0, Some(490.5)).is_some());
        assert!(t.feed(&[], 500.5, 0.0, Some(490.5)).is_none());
        assert!(t.feed(&[], 505.0, 0.0, Some(503.0)).is_none());
    }

    #[test]
    fn exit_cancels_only_unused_matching_song() {
        let mut t = T::new();
        t.with_exit();
        t.bank.probe_pending.insert(0, (36.0, 39.0));
        t.leave(0.0);
        assert!(!t.bank.armed.contains_key(&0));
        assert!(!t.bank.probe_pending.contains_key(&0));
    }

    #[test]
    fn exit_requires_its_own_aligned_pair() {
        let mut t = T::new();
        t.with_exit();
        t.leave(0.48);
        assert!(t.bank.armed.contains_key(&0));
        let guard = t.guard.clone();
        t.feed(&guard, 51.2, 50.0, None);
        t.feed(&[], 53.0, 0.0, None);
        let deck = t.deck.clone();
        t.feed(&deck, 55.0, 50.0, None);
        assert!(t.feed(&[], 71.0, 0.0, Some(70.0)).is_some());
    }

    #[test]
    fn exit_does_not_cancel_playing_story() {
        let mut t = T::new();
        t.with_exit();
        assert!(t.feed(&[], 39.0, 0.0, Some(38.0)).is_some());
        t.leave(0.0);
        assert!(t.feed(&[], 46.0, 0.0, Some(38.0)).is_some());
    }

    #[test]
    fn shared_edit_needs_scene_and_uses_task_clock_and_text() {
        let mut t = T::new();
        t.document["edits"][0]["exclusive"] = json!([]);
        t.document["scenes"][0]["edit_ids"] = json!(["edit"]);
        t.document["scenes"][0]["allow_radio"] = json!(false);
        t.rebuild();
        let shared = t.shared.clone();
        assert!(t.feed(&shared, 11.9, 10.0, Some(10.0)).is_none());
        t.scene(0.0, true);
        assert!(t.feed(&[], 36.0, 0.0, Some(35.5)).is_none());
        assert!(t.bank.armed.contains_key(&0));
        let shared = t.shared.clone();
        let view = t.feed(&shared, 38.0, 36.2, None).expect("shared edit");
        assert_eq!(view.audio_id, "mission:edit");
        assert_eq!(view.cues[0].translation, "剧情字幕");
        assert!(!t.bank.armed.contains_key(&0));
        assert!(t.feed(&shared, 55.0, 53.2, None).is_none());
    }

    #[test]
    fn same_radio_recording_can_have_different_story_translation() {
        let mut t = T::new();
        t.document["scenes"][0]["cues"] =
            json!({"zh-Hans": [[0, 2, "Alternate lyric", "剧情字幕", ""]]});
        t.rebuild();
        t.scene(0.0, true);
        let view = t.feed(&[], 39.0, 0.0, Some(38.0)).expect("scene view");
        assert_eq!(view.cues[0].translation, "剧情字幕");
    }

    #[test]
    fn other_ending_supersedes_only_pending_alternative() {
        let mut t = T::new();
        t.document["scenes"][0]["alternative_group"] = json!("credits");
        let scenes = t.document["scenes"].as_array_mut().unwrap();
        scenes.push(json!({
            "audio_id": "alternate",
            "alternative_group": "credits",
            "takes": [[
                {"scene_end": 5, "fingerprints": fingerprints(20, 310)},
                {"scene_end": 5, "fingerprints": fingerprints(178, 330)}
            ]]
        }));
        scenes.push(json!({
            "audio_id": "unrelated",
            "takes": [[
                {"scene_end": 5, "fingerprints": fingerprints(20, 510)},
                {"scene_end": 5, "fingerprints": fingerprints(178, 530)}
            ]]
        }));
        t.rebuild();
        t.bank.armed.insert(1, 20.0);
        t.bank.armed.insert(2, 21.0);
        t.scene(0.0, true);
        assert!(t.bank.armed.contains_key(&0));
        assert!(!t.bank.armed.contains_key(&1));
        assert!(t.bank.armed.contains_key(&2));
    }

    #[test]
    fn same_radio_clock_cannot_flash_between_task_sections() {
        let mut t = T::new();
        t.document["scenes"][0]["audio_id"] = json!("water");
        t.document["scenes"][0]["radio_id"] = json!("radio");
        t.document["scenes"][0]["edit_ids"] = json!(["edit"]);
        t.document["scenes"][0]["allow_radio"] = json!(false);
        t.rebuild();
        let exclusive = t.exclusive.clone();
        t.feed(&exclusive, 11.4, 10.0, Some(8.0));
        t.feed(&[], 13.4, 0.0, Some(8.0));
        t.feed(&[], 15.1, 0.0, Some(8.0));
        assert!(t.bank.edit.is_none());
        assert!(t.bank.shadows(
            &RadioLine {
                locked: true,
                audio_id: Some("radio".into()),
                pos: 7.1,
                stamp: 15.1,
                expires: 18.0,
            },
            15.2
        ));
        assert!(!t.bank.shadows(
            &RadioLine {
                locked: true,
                audio_id: Some("radio".into()),
                pos: 0.5,
                stamp: 15.1,
                expires: 18.0,
            },
            15.2
        ));
        assert!(!t.bank.shadows(
            &RadioLine {
                locked: true,
                audio_id: Some("other".into()),
                pos: 7.1,
                stamp: 15.1,
                expires: 18.0,
            },
            15.2
        ));
        t.feed(&[], 15.5, 0.0, None);
        assert!(t.bank.radio_shadow.is_none());
    }

    #[test]
    fn pre_roll_only_permitted_on_a_configured_recording() {
        let mut t = T::new();
        t.document["scenes"][0]["edit_ids"] = json!(["edit"]);
        t.document["scenes"][0]["allow_radio"] = json!(false);
        t.document["edits"][0]["lead_in"] = json!(1.0);
        t.document["edits"][0]["exclusive"] = json!([]);
        t.rebuild();
        t.scene(0.0, true);
        let shared = t.shared.clone();
        assert!(t.feed(&shared, 35.3, 33.6, None).is_none());
        let shared = t.shared.clone();
        assert!(t.feed(&shared, 36.3, 34.6, None).is_some());
    }

    #[test]
    fn momentary_loss_and_capture_restart_do_not_drop_a_playing_scene() {
        let mut t = T::new();
        t.scene(0.0, true);
        assert!(t.feed(&[], 41.0, 0.0, Some(36.0)).is_some());
        assert!(t.feed(&[], 42.0, 0.0, None).is_none());
        assert!(t.feed(&[], 43.0, 0.0, Some(36.0)).is_some());
        t.bank.reset_capture();
        assert!(t.feed(&[], 399.0, 0.0, None).is_none());
        assert!(t.feed(&[], 400.0, 0.0, Some(392.5)).is_some());
    }

    #[test]
    fn full_session_reset_clears_armed_and_active_scenes() {
        let mut t = T::new();
        t.scene(0.0, true);
        t.bank.reset();
        assert!(t.feed(&[], 39.0, 0.0, Some(38.0)).is_none());
        t.bank.reset();
        t.scene(0.0, true);
        assert!(t.feed(&[], 39.0, 0.0, Some(38.0)).is_some());
        t.bank.reset();
        assert!(t.feed(&[], 40.0, 0.0, Some(38.0)).is_none());
    }

    #[test]
    fn verified_in_song_cut_keeps_story_subtitles_without_rearming() {
        let mut t = T::new();
        t.scene(0.0, true);
        assert!(t.feed(&[], 45.0, 0.0, Some(37.0)).is_some());
        let line = |pos: f64, stamp: f64, expires: f64| Line {
            locked: true,
            audio_id: Some("radio".into()),
            pos,
            stamp,
            expires,
        };
        t.bank
            .follow_scene(&line(5.0, 46.0, 50.0), 10.0, 46.0, true);
        assert_eq!(t.bank.scene.expect("scene").position, 5.0);
        t.bank
            .follow_scene(&line(1.0, 47.0, 50.0), 10.0, 47.0, true);
        assert_eq!(t.bank.scene.expect("scene").position, 5.0);
        t.bank
            .follow_scene(&line(1.0, 47.0, 50.0), 10.0, 47.0, false);
        assert!(t.bank.scene.is_none());
    }
    #[test]
    fn weak_music_cannot_prolong_projection_indefinitely() {
        let mut t = T::new();
        t.lock_edit();
        let origin = t.bank.clock.as_ref().expect("clock").origin;
        t.bank.edits[0].follow = Some(SongProbe::test_accepting());
        let pcm = vec![1.0f32; (2.2 * f64::from(t.bank.rate)).round_ties_even() as usize];
        let line = RadioLine::searching();
        let mut view = None;
        for end in 13..=32 {
            let end = f64::from(end);
            t.bank
                .step(&[], end - 2.2, end, &line, 0.0, Some(&pcm), false);
            view = t.bank.presentation(&line, None, end);
            if end <= 31.0 {
                assert_eq!(
                    view.as_ref().expect("view").line_stamp,
                    origin,
                    "projection changed at {end}"
                );
            }
        }
        assert!(view.is_none());
        assert_eq!(t.bank.clock.as_ref().expect("clock").confirmed, 11.9);
    }

    #[test]
    fn restarting_the_worker_in_the_same_app_retains_one_shot_state() {
        let mut t = T::new();
        let directory = std::env::temp_dir().join(format!(
            "hearclear-mission-session-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&directory).unwrap();
        let manifest = directory.join("bank.json");
        let store = directory.join("app-session.json");
        fs::write(&manifest, serde_json::to_vec(&t.document).unwrap()).unwrap();
        let config = EngineConfig::default();
        let load = |language: &str| {
            MissionLyrics::load(
                &manifest,
                &config,
                language,
                None::<&MockLibrary>,
                Some(&store),
            )
            .expect("load")
        };
        t.bank = load("zh-Hans");
        t.scene(0.0, true);
        t.bank.persist();
        t.bank = load("zh-Hant");
        assert!(t.feed(&[], 105.0, 0.0, Some(100.0)).is_some());
        t.bank.persist();
        t.bank = load("zh-Hans");
        assert!(t.feed(&[], 107.0, 0.0, Some(100.0)).is_some());
        assert!(t.feed(&[], 111.0, 0.0, Some(100.0)).is_none());
        t.bank.persist();
        t.bank = load("zh-Hant");
        assert!(t.feed(&[], 115.0, 0.0, Some(113.0)).is_none());
        let _ = fs::remove_dir_all(&directory);
    }
}
