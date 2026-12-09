pub use crate::police_status::Card as PoliceCard;
use crate::{
    fingerprint::{resample, speech_band, Analyzer, HOP},
    library::Library,
    police_status::{Catalog, Status},
    police_waveform::{self, Bank},
    Result,
};
use serde::{Deserialize, Serialize};
use std::{
    cell::OnceCell,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    path::Path,
    sync::Arc,
};

const MUSIC_MATCH_COAST: f64 = 1.75;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Channel {
    Radio,
    Music,
    Npc,
    Police,
}

impl Channel {
    pub const ALL: [Self; 4] = [Self::Radio, Self::Music, Self::Npc, Self::Police];

    pub fn id(self) -> &'static str {
        match self {
            Self::Radio => "radio",
            Self::Music => "music",
            Self::Npc => "npc",
            Self::Police => "police_unified",
        }
    }

    pub fn install_dir(self) -> &'static str {
        match self {
            Self::Radio => "radio-2026.12.7",
            Self::Music => "music-2026.12.7",
            Self::Npc => "npc-2026.12.7",
            Self::Police => "police-2026.12.7",
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub(crate) struct EngineConfig {
    pub rate: u32,
    pub density: f64,
    pub window: f64,
    pub interval: f64,
    pub warmup: f64,
    pub min_votes: usize,
    pub margin: f64,
    pub max_postings: usize,
    pub fresh: f64,
    pub coast: f64,
    pub silence_db: f64,
    pub confirm: u32,
    pub track_error: f64,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            rate: 11025,
            density: 70.0,
            window: 2.35,
            interval: 0.5,
            warmup: 1.5,
            min_votes: 9,
            margin: 1.55,
            max_postings: 240,
            fresh: 0.6,
            coast: 0.8,
            silence_db: -65.0,
            confirm: 2,
            track_error: 0.24,
        }
    }
}

impl EngineConfig {
    pub fn validate(&self) -> Result<()> {
        if (6000..=48000).contains(&self.rate)
            && (1.0..=300.0).contains(&self.density)
            && (0.125..=self.warmup).contains(&self.interval)
            && (self.interval..=self.window).contains(&self.warmup)
            && (0.5..=12.0).contains(&self.window)
            && (2..=1000).contains(&self.min_votes)
            && (1.01..=100.0).contains(&self.margin)
            && (1..=2000).contains(&self.max_postings)
            && (0.05..=self.window).contains(&self.fresh)
            && (self.fresh..=5.0).contains(&self.coast)
            && (-160.0..=-1.0).contains(&self.silence_db)
            && (1..=10).contains(&self.confirm)
            && (0.01..=1.0).contains(&self.track_error)
        {
            return Ok(());
        }
        Err("Invalid radio fingerprint engine configuration".into())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Cue {
    pub start: f64,
    pub end: f64,
    pub source: String,
    pub translation: String,
    pub speaker: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Caption {
    pub audio_id: String,
    pub cue: Cue,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub podcast: bool,
}

#[derive(Clone, Debug)]
pub struct Song {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub cues: Arc<[Cue]>,
}

#[derive(Clone, Debug)]
pub struct Lyrics {
    pub song: Arc<Song>,
    pub index: usize,
    pub active: bool,
    pub show_neighbors: bool,
    pub progress: Option<u8>,
}

impl PartialEq for Lyrics {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.song, &other.song)
            && self.index == other.index
            && self.active == other.active
            && self.show_neighbors == other.show_neighbors
            && self.progress == other.progress
    }
}

struct Playable {
    track: i64,
    cues: Arc<[Cue]>,
    song: Option<Arc<Song>>,
    podcast: bool,
}

pub fn resource_present(root: &Path, channel: Channel) -> Result<bool> {
    crate::library::resource_present(root, channel)
}

#[derive(Clone, Copy)]
struct Match {
    track: i64,
    position: f64,
    observed_at: f64,
    waveform: bool,
    alternate: bool,
    continuation: bool,
}

impl Match {
    fn position_at(self, time: f64) -> f64 {
        self.position + time - self.observed_at
    }
}

pub struct Radio {
    library: Library,
    analyzer: Analyzer,
    pending: Option<(Match, u32)>,
    locked: Option<Match>,
    cached: Option<Playable>,
    channel: Channel,
    last_music_position: Option<f64>,
    last_caption_position: Option<f64>,
    shown: Option<Caption>,
    continuing: bool,
    attempted_windows: u64,
    police: Option<Police>,
}

struct Police {
    bank: Option<Bank>,
    catalog: Option<Catalog>,
    status: Status,
    #[cfg(windows)]
    feed_onset: f64,
    notices: Vec<String>,
    waveform_error_reported: bool,
    catalog_error_reported: bool,
}

impl Police {
    fn open(library: &Library) -> Self {
        let mut notices = Vec::new();
        let bank = match (|| {
            let path = library
                .waveform_path
                .as_ref()
                .ok_or("Missing waveform bank path")?;
            let (id, revision, signature) = library.waveform_binding()?;
            Bank::open(path, &id, &revision, &signature)
        })() {
            Ok(bank) => {
                notices.push("Police DCT waveform bank ready".into());
                Some(bank)
            }
            Err(error) => {
                notices.push(format!("Police waveform bank unavailable: {error}"));
                None
            }
        };
        let catalog = match (|| {
            let path = library
                .police_metadata_path
                .as_ref()
                .ok_or("Missing police metadata path")?;
            Catalog::open(path)
        })() {
            Ok(catalog) => {
                notices.push("Police status catalog ready".into());
                Some(catalog)
            }
            Err(error) => {
                notices.push(format!("Police status catalog unavailable: {error}"));
                None
            }
        };
        Self {
            bank,
            catalog,
            status: Status::default(),
            #[cfg(windows)]
            feed_onset: 0.0,
            notices,
            waveform_error_reported: false,
            catalog_error_reported: false,
        }
    }

    fn observe(&mut self, library: &Library, matched: Match) {
        let audio_id = &library.tracks[&matched.track].id;
        let onset = matched.observed_at - matched.position;
        let result = self.status.observe(
            self.catalog.as_ref(),
            audio_id,
            onset,
            matched.observed_at,
            || library.aliases(audio_id),
        );
        if let Err(error) = result {
            if !self.catalog_error_reported {
                self.notices
                    .push(format!("Police status lookup failed: {error}"));
                self.catalog_error_reported = true;
            }
        }
    }
}

impl Radio {
    pub fn open(root: &Path, language: &str) -> Result<Self> {
        Self::open_channel(root, language, Channel::Radio)
    }

    pub fn open_channel(root: &Path, language: &str, channel: Channel) -> Result<Self> {
        let library = Library::open(root, language, channel)?;
        let police = (channel == Channel::Police).then(|| Police::open(&library));
        Ok(Self {
            library,
            analyzer: Analyzer::new(),
            pending: None,
            locked: None,
            cached: None,
            channel,
            last_music_position: None,
            last_caption_position: None,
            shown: None,
            continuing: false,
            attempted_windows: 0,
            police,
        })
    }

    pub fn validate_installed(root: &Path, language: &str, channel: Channel) -> Result<()> {
        let radio = Self::open_channel(root, language, channel)?;
        if let Some(police) = &radio.police {
            if police.bank.is_none() || police.catalog.is_none() {
                return Err(police.notices.join("; ").into());
            }
        }
        Ok(())
    }

    pub fn stream(self, rate: u32) -> Result<Stream> {
        if !(6000..=192000).contains(&rate) {
            return Err("Unsupported input sample rate".into());
        }
        let config = &self.library.config;
        let frames = |seconds: f64| (seconds * f64::from(rate)).round() as usize;
        let (warmup, retry) = if self.channel == Channel::Music {
            (config.warmup, config.interval)
        } else {
            (config.warmup.min(0.85), config.interval.min(0.30))
        };
        Ok(Stream {
            warmup: frames(warmup),
            interval: frames(config.interval),
            retry: frames(retry),
            limit: frames(config.window),
            until_query: frames(warmup),
            radio: self,
            rate,
            samples: VecDeque::new(),
        })
    }

    fn analyze(&mut self, input: &[f32], rate: u32, time: f64) -> Result<()> {
        let config = &self.library.config;
        let block = rate as usize / 8;
        let tail_samples = if self.channel == Channel::Police {
            ((self.police_tail() + 0.25) * f64::from(rate)).ceil() as usize
        } else {
            block
        };
        let tail = &input[input.len().saturating_sub(tail_samples)..];
        let silence = 10f64.powf(config.silence_db / 10.0);
        let quiet = tail.rchunks(block).all(|window| {
            window.iter().map(|&sample| f64::from(sample).powi(2)).sum::<f64>()
                < silence * window.len() as f64
        });
        if quiet {
            if self.channel == Channel::Music {
                self.pending = None;
                if self.locked.is_some_and(|locked| time - locked.observed_at > self.music_coast()) {
                    self.reset();
                }
            } else {
                self.reset();
            }
            return Ok(());
        }
        self.attempted_windows += 1;
        let samples = resample(input, rate, config.rate);
        let matched = self.probe(&samples, time)?;
        let config = &self.library.config;
        let compatible = |a: Match, b: Match| {
            a.track == b.track
                && (a.position_at(b.observed_at) - b.position).abs() <= config.track_error
        };
        let coast = if self.channel == Channel::Music { self.music_coast() } else { config.coast };
        if let Some(mut matched) = matched {
            if let Some(old) = self
                .locked
                .filter(|old| compatible(*old, matched) && time - old.observed_at <= coast)
            {
                if self.channel == Channel::Music {
                    let predicted = old.position_at(time);
                    matched.position =
                        predicted + (matched.position - predicted).clamp(-0.10, 0.10) * 0.35;
                }
                self.pending = None;
                self.locked = Some(Match { waveform: old.waveform || matched.waveform, ..matched });
                self.continuing = true;
                if let Some(police) = self.police.as_mut().filter(|_| !matched.continuation) {
                    police.observe(&self.library, matched);
                }
                return Ok(());
            }
            let count = self
                .pending
                .filter(|(old, _)| compatible(*old, matched)
                    && (self.channel == Channel::Music || time - old.observed_at <= config.interval * 2.1))
                .map_or(1, |(_, count)| count + 1);
            let confirmations = if matched.alternate { config.confirm.max(2) } else { config.confirm };
            if matched.waveform || count >= confirmations {
                if self
                    .cached
                    .as_ref()
                    .is_none_or(|data| data.track != matched.track)
                {
                    let mut cues = self.library.cues(matched.track)?;
                    if cues.iter().any(|cue| cue.speaker.trim().is_empty()) {
                        if let Some(catalog) = self
                            .police
                            .as_ref()
                            .and_then(|police| police.catalog.as_ref())
                        {
                            let role = self
                                .library
                                .aliases(&self.library.tracks[&matched.track].id)
                                .and_then(|aliases| catalog.speaker(&aliases))
                                .unwrap_or_default();
                            if let Some(role) = role {
                                for cue in
                                    cues.iter_mut().filter(|cue| cue.speaker.trim().is_empty())
                                {
                                    cue.speaker = role.into();
                                }
                            }
                        }
                    }
                    let cues: Arc<[Cue]> = cues.into();
                    let song = if self.channel == Channel::Music {
                        let (title, artist) =
                            self.library.track_title(matched.track).unwrap_or_default();
                        Some(Arc::new(Song {
                            id: self.library.tracks[&matched.track].id.clone(),
                            title,
                            artist,
                            cues: Arc::clone(&cues),
                        }))
                    } else {
                        None
                    };
                    self.cached = Some(Playable {
                        track: matched.track,
                        cues,
                        song,
                        podcast: self.channel == Channel::Radio
                            && self.library.is_podcast(matched.track).unwrap_or(false),
                    });
                }
                self.locked = Some(matched);
                self.last_music_position = None;
                self.last_caption_position = None;
                self.continuing = true;
                self.pending = None;
                self.shown = None;
                if let Some(police) = &mut self.police {
                    #[cfg(windows)]
                    {
                        police.feed_onset = matched.observed_at - matched.position;
                    }
                    police.observe(&self.library, matched);
                }
                return Ok(());
            }
            self.pending = Some((matched, count));
        } else if self.channel == Channel::Music || self.pending.is_some_and(|(old, _)| {
            time - old.observed_at > config.interval * 2.1
        }) {
            self.pending = None;
        }
        self.continuing = self.channel != Channel::Music
            && self.locked.is_some_and(|locked| time - locked.observed_at <= coast);
        Ok(())
    }

    fn police_tail(&self) -> f64 {
        self.library.config.interval.clamp(0.25, 0.55)
    }

    fn probe(&mut self, samples: &[f32], time: f64) -> Result<Option<Match>> {
        let waveform = OnceCell::new();
        let raw = self.probe_pass(samples, samples, &waveform, time, false)?;
        let can_verify = self.library.config.rate as usize == police_waveform::RATE
            && self.police.as_ref().is_some_and(|police| police.bank.is_some());
        if can_verify && raw.is_none_or(|matched| !matched.waveform) {
            let speech = police_waveform::bandpass(samples);
            if let Some(verified) = self.probe_pass(&speech, samples, &waveform, time, true)? {
                return Ok(Some(verified));
            }
        }
        if raw.is_some_and(|matched| !matched.continuation)
            || !matches!(self.channel, Channel::Radio | Channel::Npc) {
            return Ok(raw);
        }
        let alternate = speech_band(samples, self.library.config.rate);
        let speech = self.probe_pass(&alternate, samples, &waveform, time, false)?;
        Ok(speech.filter(|matched| !matched.continuation)
            .map(|matched| Match { alternate: true, ..matched })
            .or(raw).or(speech))
    }

    fn probe_pass(
        &mut self,
        samples: &[f32],
        waveform_samples: &[f32],
        waveform: &OnceCell<Vec<f32>>,
        time: f64,
        voice_only: bool,
    ) -> Result<Option<Match>> {
        let config = self.library.config.clone();
        let duration = samples.len() as f64 / f64::from(config.rate);
        let frame = HOP as f64 / f64::from(config.rate);
        let mut query = BTreeMap::<u32, BTreeSet<i32>>::new();
        for shift in [0, HOP / 2] {
            for (offset, hash) in self.analyzer.hashes(&samples[shift..], config.density) {
                query.entry(hash).or_default().insert(offset);
            }
        }

        let mut postings = Vec::new();
        let mut hits = HashMap::<(i64, i64), Vec<(u32, i32)>>::new();
        let mut upper = HashMap::<(i64, i64), usize>::new();
        for (hash, times) in query {
            self.library.postings(hash, &mut postings)?;
            for &(track, reference) in &postings {
                for &offset in &times {
                    let shift = reference - i64::from(offset);
                    hits.entry((track, shift)).or_default().push((hash, offset));
                    for adjacent in shift - 1..=shift + 1 {
                        *upper.entry((track, adjacent)).or_default() += 1;
                    }
                }
            }
        }

        let mut ranked: Vec<_> = upper.into_iter().collect();
        ranked.sort_unstable_by_key(|&((track, offset), votes)| {
            (std::cmp::Reverse(votes), track, offset)
        });
        let mut candidates: Vec<(usize, i64, i64, f64)> = Vec::new();
        let can_verify = config.rate as usize == police_waveform::RATE && self
            .police
            .as_ref()
            .is_some_and(|police| police.bank.is_some());
        let limit = if can_verify { 8 } else { 2 };
        let music = self.channel == Channel::Music;
        let landmark_tail = if music { 0.12 } else { 0.28 };
        let tail = if can_verify {
            self.police_tail().max(landmark_tail)
        } else {
            landmark_tail
        };
        let verify_votes = config.min_votes.saturating_sub(2).max(config.min_votes.min(6));
        for ((track, shift), votes) in ranked {
            if votes < config.min_votes / 2
                || (candidates.len() == limit && votes <= candidates[limit - 1].0)
            {
                break;
            }
            if candidates
                .iter()
                .any(|&(_, n, other, _)| n == track && shift.abs_diff(other) <= 4)
            {
                continue;
            }
            let Some(info) = self.library.tracks.get(&track) else {
                continue;
            };
            let position = shift as f64 * frame + duration;
            if !(0.0..=info.duration + tail).contains(&position) {
                continue;
            }
            let mut hashes = HashSet::new();
            let mut fresh = HashSet::new();
            let mut first = i32::MAX;
            let mut last = i32::MIN;
            for delta in shift - 1..=shift + 1 {
                for &(hash, offset) in hits.get(&(track, delta)).into_iter().flatten() {
                    first = first.min(offset);
                    last = last.max(offset);
                    hashes.insert(hash);
                    let endpoint = offset + (hash & 63) as i32;
                    let fresh_window = if can_verify { config.fresh.max(tail + 0.20) } else { config.fresh };
                    if f64::from(endpoint) * frame >= duration - fresh_window {
                        fresh.insert(endpoint);
                    }
                }
            }
            if fresh.len() < 2 || f64::from(last - first) * frame < 0.22 {
                continue;
            }
            candidates.push((
                hashes.len(),
                track,
                shift,
                position,
            ));
            candidates.sort_unstable_by_key(|&(votes, track, shift, _)| {
                (std::cmp::Reverse(votes), track, shift)
            });
            candidates.truncate(limit);
        }
        let Some(&(votes, track, _, position)) = candidates.first() else {
            return Ok(None);
        };
        if can_verify && votes >= verify_votes {
            let police = self
                .police
                .as_mut()
                .expect("Police waveform requires police resources");
            let bank = police.bank.as_mut().expect("Waveform bank is present");
            let query = waveform.get_or_init(|| police_waveform::filter(waveform_samples));
            let mut verified = Vec::new();
            for &(count, candidate, _, position) in &candidates {
                if count < verify_votes {
                    break;
                }
                let info = &self.library.tracks[&candidate];
                match bank.reference(candidate, info.duration) {
                    Ok(Some(reference)) => {
                        if let Some(verification) =
                            police_waveform::verify(query, &reference, position)
                        {
                            verified.push((count, candidate, verification));
                        }
                    }
                    Err(error) if !police.waveform_error_reported => {
                        police
                            .notices
                            .push(format!("Police waveform packet rejected: {error}"));
                        police.waveform_error_reported = true;
                    }
                    _ => {}
                }
            }
            verified.sort_by(|a, b| b.2.score.total_cmp(&a.2.score).then_with(|| b.0.cmp(&a.0)));
            if let Some((count, track, best)) = verified.first() {
                let rival = verified.iter().skip(1).find(|(_, other, _)| {
                    self.library.tracks[track].id != self.library.tracks[other].id
                });
                if rival.is_some_and(|(other_votes, _, other)| {
                    (*count as f64) < config.margin * *other_votes as f64
                        && best.score - other.score < 0.08f32.max(other.score * 0.16)
                }) {
                    return Ok(None);
                }
                return Ok(Some(Match {
                    track: *track,
                    position: best.position.max(0.0),
                    observed_at: time,
                    waveform: true,
                    alternate: false,
                    continuation: false,
                }));
            }
        }
        if voice_only || position > self.library.tracks[&track].duration + landmark_tail {
            return Ok(None);
        }
        let runner_up = if self.police.is_some() {
            candidates
                .iter()
                .skip(1)
                .find(|&&(_, other, _, _)| {
                    self.library.tracks[&track].id != self.library.tracks[&other].id
                })
                .map_or(0, |candidate| candidate.0)
        } else {
            candidates.get(1).map_or(0, |candidate| candidate.0)
        };
        if votes < config.min_votes || (votes as f64) < config.margin * runner_up as f64 {
            if !matches!(self.channel, Channel::Radio | Channel::Npc | Channel::Police) {
                return Ok(None);
            }
            // Ambiguous mixed audio can extend a recent timeline if a candidate
            // still agrees with it. An unrelated clip must win on its own evidence.
            let fresh = |old: &Match| time - old.observed_at <= config.coast.min(config.interval * 2.1);
            let prior = self.locked.filter(fresh);
            return Ok(prior.and_then(|prior| {
                let expected = prior.position_at(time);
                candidates.iter().find(|&&(count, candidate, _, position)| {
                    candidate == prior.track
                        && count >= config.min_votes
                        && count as f64 * config.margin >= votes as f64
                        && (position - expected).abs() <= config.track_error
                        && position <= self.library.tracks[&candidate].duration + landmark_tail
                }).map(|&(_, track, _, position)| Match {
                    track,
                    position,
                    observed_at: time,
                    waveform: false,
                    alternate: false,
                    continuation: true,
                })
            }));
        }
        Ok(Some(Match {
            track,
            position: if music {
                position.min(self.library.tracks[&track].duration)
            } else {
                position
            },
            observed_at: time,
            waveform: false,
            alternate: false,
            continuation: false,
        }))
    }

    fn caption(&mut self, time: f64, lead: f64) -> Option<Caption> {
        let locked = self.locked?;
        let position = locked
            .position_at(time)
            .max(self.last_caption_position.unwrap_or(0.0));
        self.last_caption_position = Some(position);
        let target = position + lead;
        if time - locked.observed_at > self.library.config.coast {
            self.locked = None;
            self.shown = None;
            return None;
        }
        if self.continuing {
            let data = self.cached.as_ref()?;
            let late = if self.channel == Channel::Police {
                0.95
            } else {
                0.70
            };
            self.shown = speech_cue(&data.cues, position, target, late).map(|cue| Caption {
                audio_id: self.library.tracks[&locked.track].id.clone(),
                cue: cue.clone(),
                podcast: data.podcast,
            });
        } else if self
            .shown
            .as_ref()
            .is_some_and(|caption| target >= caption.cue.end)
        {
            self.shown = None;
        }
        self.shown.clone()
    }

    fn lyrics(&mut self, now: f64, lead: f64) -> Option<Lyrics> {
        let locked = self.locked?;
        if now - locked.observed_at > self.music_coast() {
            return None;
        }
        let song = self.cached.as_ref()?.song.as_ref()?;
        let position = locked
            .position_at(now)
            .max(self.last_music_position.unwrap_or(0.0));
        if position >= self.library.tracks.get(&locked.track)?.duration {
            return None;
        }
        self.last_music_position = Some(position);
        let position = position + lead;
        let next = song.cues.partition_point(|cue| cue.start <= position);
        let previous = next.saturating_sub(1);
        let cue = song.cues.get(previous);
        let upcoming = song.cues.get(next);
        let progress = cue.filter(|cue| next > 0 && position < cue.end).map(|cue| {
            (((position - cue.start) / (cue.end - cue.start)) * 100.0).clamp(0.0, 100.0) as u8
        });
        let active = progress.is_some();
        let show_neighbors = active
            || upcoming.is_some_and(|cue| cue.start - position <= 4.0)
            || cue.is_some_and(|cue| next > 0 && position - cue.end <= 1.25);
        Some(Lyrics {
            song: Arc::clone(song),
            index: previous,
            active,
            show_neighbors,
            progress,
        })
    }

    fn music_coast(&self) -> f64 {
        self.library.config.coast.max(MUSIC_MATCH_COAST)
    }

    fn reset(&mut self) {
        self.pending = None;
        self.locked = None;
        self.last_music_position = None;
        self.last_caption_position = None;
        self.shown = None;
        self.continuing = false;
    }
}

fn speech_cue(cues: &[Cue], position: f64, target: f64, late: f64) -> Option<&Cue> {
    let next = cues.partition_point(|cue| cue.start <= target);
    let mut eligible = cues[..next]
        .iter()
        .rev()
        .filter(|cue| !cue.source.is_empty() || !cue.translation.is_empty());
    let latest = eligible.next()?;
    if latest.end > target {
        return Some(latest);
    }
    eligible.find(|cue| cue.end > target).or_else(|| {
        (latest.start <= position && target - latest.end <= late).then_some(latest)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speech_backfills_a_recent_line_and_switches_to_the_current_one() {
        let cue = |start, end, text: &str| Cue {
            start,
            end,
            source: text.into(),
            translation: String::new(),
            speaker: String::new(),
        };
        let cues = [cue(0.0, 0.4, "short"), cue(0.9, 1.4, "next")];
        assert_eq!(speech_cue(&cues, 0.8, 0.8, 0.7), Some(&cues[0]));
        assert_eq!(speech_cue(&cues, 0.9, 0.9, 0.7), Some(&cues[1]));
        assert_eq!(speech_cue(&cues, 0.8, 1.0, 0.7), Some(&cues[1]));
        assert_eq!(speech_cue(&cues, 2.2, 2.2, 0.7), None);
    }
}

pub struct Stream {
    radio: Radio,
    rate: u32,
    samples: VecDeque<f32>,
    warmup: usize,
    interval: usize,
    retry: usize,
    limit: usize,
    until_query: usize,
}

impl Stream {
    /// Push contiguous mono PCM. `end` is the time of the sample after the packet.
    pub fn push(&mut self, mut packet: &[f32], end: f64) -> Result<()> {
        while !packet.is_empty() {
            let take = packet.len().min(self.until_query);
            let excess = (self.samples.len() + take).saturating_sub(self.limit);
            self.samples.drain(..excess);
            self.samples
                .extend(packet[..take].iter().copied().map(|sample| {
                    if sample.is_finite() {
                        sample.clamp(-1.0, 1.0)
                    } else {
                        0.0
                    }
                }));
            packet = &packet[take..];
            self.until_query -= take;
            if self.until_query == 0 {
                let time = end - packet.len() as f64 / f64::from(self.rate);
                self.radio
                    .analyze(self.samples.make_contiguous(), self.rate, time)?;
                self.until_query = if self.radio.locked.is_none() || self.radio.pending.is_some() {
                    self.retry
                } else {
                    self.interval
                };
            }
        }
        Ok(())
    }

    pub fn caption(&mut self, now: f64) -> Option<Caption> {
        self.caption_with_lead(now, 0.0)
    }

    pub fn caption_with_lead(&mut self, now: f64, lead: f64) -> Option<Caption> {
        self.radio.caption(now, lead)
    }

    #[cfg(windows)]
    pub(crate) fn police_broadcast(
        &mut self,
        now: f64,
        lead: f64,
    ) -> Option<crate::police_feed::Broadcast> {
        let caption = self.caption_with_lead(now, lead)?;
        let started_at = self.radio.police.as_ref()?.feed_onset + caption.cue.start;
        Some(crate::police_feed::Broadcast::new(caption, started_at))
    }

    pub fn lyrics(&mut self, now: f64) -> Option<Lyrics> {
        self.lyrics_with_lead(now, 0.0)
    }

    pub fn lyrics_with_lead(&mut self, now: f64, lead: f64) -> Option<Lyrics> {
        self.radio.lyrics(now, lead)
    }

    pub fn police_card(&self, now: f64) -> Option<PoliceCard> {
        self.radio.police.as_ref()?.status.card(now)
    }

    #[cfg(windows)]
    pub(crate) fn set_police_idle_seconds(&mut self, seconds: u8) {
        if let Some(police) = &mut self.radio.police {
            police.status.set_idle_seconds(seconds);
        }
    }

    pub fn take_notices(&mut self) -> Vec<String> {
        self.radio
            .police
            .as_mut()
            .map(|police| std::mem::take(&mut police.notices))
            .unwrap_or_default()
    }

    /// Recognition attempts on non-silent audio since opening the stream.
    pub fn attempted_windows(&self) -> u64 {
        self.radio.attempted_windows
    }

    pub fn reset(&mut self) {
        self.samples.clear();
        self.until_query = self.warmup;
        self.radio.reset();
    }
}
