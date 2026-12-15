//! Causal, hypothesis-directed police confirmation — a port of upstream's
//! `police_sequence.Sequence`.
//!
//! The old path is one anonymous window at a time: fingerprint votes nominate a
//! candidate, one waveform check confirms or rejects it, and every window starts
//! from scratch. This module keeps *state* per reference: it aligns once, then
//! classifies each later block of the transmission as support, contrary or masked,
//! tracks how much of the reference has actually been observed (recall), keeps a
//! per-source rarity weight, refuses to let a defeated hypothesis re-acquire the
//! display through the same prefix (`consumed_until`), and only republishes a long
//! recording when *new* aligned evidence arrives (`published_until`).
//!
//! Two references may only be shown together when a joint test proves each adds
//! independent present-time sound (`police_waveform::two_sources`, the same test
//! upstream's `_joint` implements). A competing known voice that explains the same
//! block penalises the other hypothesis rather than being silently ignored.
//!
//! Display/timing is untouched here; this only decides *which* reference is
//! confirmed and *when* it is fresh, feeding the existing caption pipeline.

use crate::police_waveform;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

/// Fingerprint frame hop (samples). Matches the landmark analyzer.
const HOP: usize = crate::fingerprint::HOP;

/// A row of the fingerprint result for one reference at one window position.
#[derive(Clone, Debug)]
pub struct Proposal {
    pub rid: i64,
    pub public: String,
    /// Reference position (seconds) at the end of the window: `end - origin`.
    pub position: f64,
    /// Distinct hash votes for this reference.
    pub count: usize,
    /// Channel view index (single-view today; kept for fidelity).
    pub view: usize,
    /// `(hash, query_frame)` hits that nominated this reference.
    pub hits: Vec<(u32, i32)>,
}

/// One query window's proposals, delivered for the audio time it covers.
#[derive(Clone, Debug)]
pub struct Arrival {
    pub stamp: f64,
    pub winlen: usize,
    pub props: Vec<Proposal>,
}

/// A confirmed reference the caption layer should show.
///
/// `public` / `view` / `hashes` 与上游 `_process` 的返回字典同字段，当前只写不读；
/// 留着是为了日志和排查时能直接对照上游输出。
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct SeqMatch {
    pub public: String,
    pub variant: String,
    pub rid: i64,
    /// Reference position (seconds) at the current audio time.
    pub position: f64,
    pub view: usize,
    pub hashes: usize,
}

/// Everything the sequence needs from the outside world. The project's
/// `police_waveform::Bank` + `Library` implement this when wired in; the tests
/// use a synthetic source.
pub trait Source {
    /// Reference PCM in the filtered (DCT) domain.
    fn reference(&mut self, rid: i64) -> Option<Arc<[f32]>>;
    /// Filter a raw query window into the same domain.
    fn filter(&self, samples: &[f32]) -> Vec<f32> {
        police_waveform::filter(samples)
    }
    fn duration(&mut self, rid: i64) -> f64;
    /// `(public id, variant id)` for a reference.
    fn identity(&mut self, rid: i64) -> (String, String);
    /// `(frame, hash)` rows of the reference index, frames are HOP units.
    fn rows(&mut self, rid: i64, first: i64, last: i64) -> Vec<(i32, u32)>;
    fn posting_count(&self, hash: u32) -> usize;
    fn posting_cap(&self) -> usize;
}

struct Params {
    sr: f64,
    block: usize,
    radius: usize,
    mode: u8,
    fresh: f64,
    window: f64,
    candidate_votes: usize,
}

/// `variant` / `first` 同上游 `_hypothesis` 的字段，当前只写不读（判定用 `blocks`
/// 与 `aligned`），保留以便对照上游日志。
#[allow(dead_code)]
#[derive(Clone, Default)]
struct Hyp {
    rid: i64,
    public: String,
    variant: String,
    view: usize,
    origin: f64,
    first: f64,
    hashes: HashSet<(i32, u32)>,
    tried: HashSet<i32>,
    blocks: HashMap<i32, (u8, f64, f64)>, // 0 positive, 1 contrary, 2 masked
    intervals: Vec<(i64, i64)>,
    aligned: Option<f64>,
    fit: (f64, f64),
    fit_corr: f64,
    last: f64,
    polarity: f64,
    /// 最近一次参考峰（overlap）复核命中的不同哈希数与它对应的音频时刻。
    /// 每窗最多用一次、只取最强的一次，绝不把多窗累加（上游 `_process` 的
    /// `spectral` / `spectrum_stamp` / `spectrum_offsets` 同口径）。
    spectral: usize,
    spectrum_stamp: f64,
    spectrum_offsets: HashSet<i64>,
    consumed_until: f64,
    published_until: f64,
}

impl Hyp {
    fn new(
        rid: i64,
        public: String,
        variant: String,
        view: usize,
        origin: f64,
        stamp: f64,
    ) -> Self {
        Self {
            rid,
            public,
            variant,
            view,
            origin,
            first: stamp,
            hashes: HashSet::new(),
            tried: HashSet::new(),
            blocks: HashMap::new(),
            intervals: Vec::new(),
            aligned: None,
            fit: (0.0, 0.0),
            fit_corr: 0.0,
            last: stamp,
            polarity: 1.0,
            spectral: 0,
            spectrum_stamp: f64::NEG_INFINITY,
            spectrum_offsets: HashSet::new(),
            consumed_until: f64::NEG_INFINITY,
            published_until: f64::NEG_INFINITY,
        }
    }
}

/// 判定证据的快照：`blocks` / `contrary` / `recall` / `spectrum` / `age` 参与打分
/// 但结果行本身不再读它们，留着方便和上游 `_process` 的输出逐项比对。
#[allow(dead_code)]
#[derive(Clone, Default, Debug)]
pub struct Row {
    pub ok: bool,
    pub score: f64,
    pub public: String,
    pub variant: String,
    pub rid: i64,
    pub origin: f64,
    pub aligned: f64,
    pub view: usize,
    pub blocks: usize,
    pub contrary: usize,
    pub hashes: usize,
    pub recall: f64,
    pub spectrum: usize,
    pub age: f64,
    pub independent_ok: bool,
    pub competitive_contradictions: usize,
    pub joint: bool,
    block_map: HashMap<i32, (u8, f64, f64)>,
}

#[derive(Clone, Default, Debug)]
pub struct Counters {
    pub nominations: usize,
    pub states: usize,
    pub blocks: usize,
    pub reused: usize,
    pub masked: usize,
    pub contrary: usize,
    pub positive: usize,
    pub late: usize,
}

fn dot(a: &[f32], b: &[f32]) -> f64 {
    a.iter()
        .zip(b)
        .map(|(x, y)| f64::from(*x) * f64::from(*y))
        .sum()
}

/// Sliding window energies of length `block` over `y`.
fn window_energy(y: &[f32], block: usize) -> Vec<f64> {
    let mut out = Vec::with_capacity(y.len().saturating_sub(block) + 1);
    if y.len() < block {
        return out;
    }
    let mut acc: f64 = y[..block]
        .iter()
        .map(|x| f64::from(*x) * f64::from(*x))
        .sum();
    out.push(acc);
    for i in block..y.len() {
        let add = f64::from(y[i]) * f64::from(y[i]);
        let sub = f64::from(y[i - block]) * f64::from(y[i - block]);
        acc += add - sub;
        out.push(acc);
    }
    out
}

/// Normalized correlation of `r` sliding across `y` (`y` is `block + 2*radius`
/// long). Returns `(lag_index, best_correlation, polarity)` when the best lag is a
/// clear peak, mirroring upstream's `correlate` / `far max` acceptance gate.
fn align_scan(y: &[f32], r: &[f32], radius: usize, sr: f64) -> Option<(usize, f64, f64)> {
    let block = r.len();
    let energy = window_energy(y, block);
    let power = dot(r, r);
    if power < 1e-8 || energy.len() < 2 * radius + 1 {
        return None;
    }
    let mut best = 0usize;
    let mut best_w = -1.0f64;
    let mut best_signed = 0.0f64;
    let mut weights = Vec::with_capacity(energy.len());
    for i in 0..=2 * radius {
        let signed: f64 = (0..block)
            .map(|j| f64::from(y[i + j]) * f64::from(r[j]))
            .sum();
        let denom = (energy[i] * power).max(1e-20).sqrt();
        let w = (signed / denom).abs();
        weights.push(w);
        if w > best_w {
            best_w = w;
            best = i;
            best_signed = signed;
        }
    }
    let far = (0.012 * sr).round() as usize;
    let far_max = weights
        .iter()
        .enumerate()
        .filter(|(i, _)| i.abs_diff(best) > far)
        .map(|(_, w)| *w)
        .fold(0.0f64, f64::max);
    if best_w < 0.31 || best_w < far_max + 0.07 {
        return None;
    }
    Some((best, best_w, if best_signed >= 0.0 { 1.0 } else { -1.0 }))
}

fn block_class(c: f64, decoy: f64) -> u8 {
    let support = c >= 0.26 && c >= decoy + 0.12;
    let contrary = c < -0.32 && -c > decoy + 0.12;
    if support {
        0
    } else if contrary {
        1
    } else {
        2
    }
}

/// `x · roll(r, shift)` where `roll` is a circular shift by `-shift` samples.
fn rolled_dot(x: &[f32], r: &[f32], shift: usize) -> f64 {
    let block = r.len();
    let mut acc = 0.0;
    for i in 0..block {
        let j = (i + block - shift % block) % block;
        acc += f64::from(x[i]) * f64::from(r[j]);
    }
    acc
}

fn decoy(x: &[f32], r: &[f32], norm: f64, sr: f64) -> f64 {
    [0.023, 0.041, 0.066]
        .map(|t| (t * sr).round() as usize)
        .iter()
        .map(|&shift| (rolled_dot(x, r, shift) / norm).abs())
        .fold(0.0, f64::max)
}

/// Classify/measure one hypothesis against the current window. Mutates the
/// hypothesis (blocks, hashes, intervals, alignment) and returns its decision row.
fn process(
    p: &Params,
    h: &mut Hyp,
    counters: &mut Counters,
    query: &[f32],
    raw: &[f32],
    analyzer: &crate::fingerprint::Analyzer,
    end: f64,
    reference: &[f32],
    by: &HashMap<u32, Vec<i32>>,
    pairs: &[(i32, u32)],
    weights: &HashMap<u32, f64>,
) -> Option<Row> {
    let sr = p.sr;
    let block = p.block;
    let radius = p.radius;
    let len = query.len() as f64;
    let start = end - len / sr;
    let ref_blocks = reference.len() / block;

    let qbase = |o: f64| -> isize { ((o - start) * sr).round() as isize };
    let lo = (((start - h.origin) * sr / block as f64).floor()).max(0.0) as i64;
    let hi = (((end - h.origin) * sr / block as f64).ceil()).min(ref_blocks as f64) as i64;

    if h.aligned.is_none() {
        let k = qbase(h.origin);
        for i in lo..hi {
            let a = i as usize * block;
            let z = a + block;
            let left = k + a as isize - radius as isize;
            let right = k + z as isize + radius as isize;
            if left < 0 || right > len as isize {
                continue;
            }
            if start + left as f64 / sr < h.consumed_until {
                h.tried.insert(i as i32);
                continue;
            }
            h.tried.insert(i as i32);
            let r = &reference[a..z];
            let y = &query[left as usize..right as usize];
            let Some((j, c, polarity)) = align_scan(y, r, radius, sr) else {
                continue;
            };
            h.aligned = Some(h.origin + (j as f64 - radius as f64) / sr);
            h.fit = (start + left as f64 / sr, start + right as f64 / sr);
            h.fit_corr = c;
            h.last = end;
            h.polarity = polarity;
            break;
        }
    }
    let aligned = h.aligned?;

    let k = qbase(aligned);
    for i in ((lo - 1).max(0))..((hi + 1).min(ref_blocks as i64)) {
        let a = i as usize * block;
        let z = a + block;
        let l = k + a as isize;
        let u = l + block as isize;
        let ts = aligned + a as f64 / sr;
        let te = aligned + z as f64 / sr;
        if l < 0 || u > len as isize || ts < h.consumed_until {
            continue;
        }
        // Never re-use the block that set the alignment fit as a holdout.
        if ts < h.fit.1 - 1e-6 && te > h.fit.0 + 1e-6 {
            continue;
        }
        if h.blocks.contains_key(&(i as i32)) {
            counters.reused += 1;
            continue;
        }
        let x = &query[l as usize..u as usize];
        let r = &reference[a..z];
        let pn = dot(r, r);
        let norm = (pn * dot(x, x)).max(1e-20).sqrt();
        let c = h.polarity * dot(x, r) / norm;
        let dec = decoy(x, r, norm, sr);
        let cls = block_class(c, dec);
        h.blocks.insert(i as i32, (cls, c, dec));
        match cls {
            0 => {
                counters.positive += 1;
                h.last = h.last.max(te);
            }
            1 => counters.contrary += 1,
            _ => counters.masked += 1,
        }
        counters.blocks += 1;
    }

    // Distinct, separated positive blocks. Adjacent blocks cannot earn unlimited
    // confidence, so a steady vowel is one interval, not five.
    let mut positive: Vec<(i32, f64)> = h
        .blocks
        .iter()
        .filter(|(_, (cls, _, _))| *cls == 0)
        .map(|(i, (_, c, dec))| (*i, c - dec))
        .collect();
    positive.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut indices = HashSet::new();
    let mut best: Vec<(i32, f64)> = Vec::new();
    for (i, s) in positive {
        if !indices.contains(&(i - 1)) && !indices.contains(&(i + 1)) {
            best.push((i, s));
            indices.insert(i);
        }
    }
    let negative = h.blocks.values().filter(|(cls, _, _)| *cls == 1).count();
    let nh = h
        .hashes
        .iter()
        .map(|(_, k)| *k)
        .collect::<HashSet<_>>()
        .len();

    // Observed reference events: union the intervals actually covered by the query
    // so a missing gap is not credited as recall.
    let dur = reference.len() as f64 / sr;
    let age = end - aligned - dur;
    let li = (((start - aligned) * sr / HOP as f64).ceil()).max(0.0) as i64;
    let ui =
        (((dur * sr / HOP as f64).floor()).min(((end - aligned) * sr / HOP as f64).floor())) as i64;
    if li < ui {
        let mut merged = h.intervals.clone();
        merged.push((li, ui));
        merged.sort();
        let mut out: Vec<(i64, i64)> = Vec::new();
        for (l, r) in merged {
            match out.last_mut() {
                Some(last) if l <= last.1 => last.1 = last.1.max(r),
                _ => out.push((l, r)),
            }
        }
        h.intervals = out;
    }
    let in_interval = |t: i32, key: u32| -> bool {
        let endp = t + (key & 63) as i32;
        h.intervals
            .iter()
            .any(|(l, r)| i64::from(t) >= *l && i64::from(endp) <= *r)
    };
    let mask = pairs
        .iter()
        .filter(|(t, key)| in_interval(*t, *key))
        .count()
        .max(1);
    let events: HashSet<(i32, u32)> = h
        .hashes
        .iter()
        .filter(|(t, key)| in_interval(*t, *key))
        .cloned()
        .collect();
    let recall = events.len() as f64 / mask as f64;
    let rarity: f64 = {
        let mut seen = HashSet::new();
        events
            .iter()
            .filter(|(_, key)| seen.insert(*key))
            .map(|(_, key)| *weights.get(key).unwrap_or(&1.0))
            .sum()
    };
    let _ = by;

    // 参考峰（overlap）复核：mode 2 时，若最近 0.45 秒内做过一次强的参考行
    // 对齐命中（>=12 个不同哈希、位置落在查询窗内），这段证据可以和声学块一起
    // 佐证同一句。每窗最多做一次、只取最强的一次，绝不把多窗累加——同一段 PCM
    // 不能反复加证据（上游 `_process` 的 `spectral` / `spectrum_stamp` /
    // `spectrum_offsets`）。用未滤波的 `raw` 做频谱，与 `overlap::verify_rows`
    // 的输入口径一致。
    if p.mode == 2 && nh >= 4 && age < 0.45 {
        let center = ((start - aligned) * sr / HOP as f64).round() as i32;
        let frames = 1 + raw.len() / HOP;
        let last_frame = center + frames as i32 - 3;
        let key = (end * sr).round() as i64;
        if !h.spectrum_offsets.contains(&key) {
            h.spectrum_offsets.insert(key);
            let rr: Vec<(i32, u32)> = pairs
                .iter()
                .copied()
                .filter(|(t, _)| *t >= center + 1 && *t <= last_frame)
                .collect();
            if let Some((origin, count, lastq)) =
                crate::overlap::verify_rows(analyzer, &rr, raw, center)
            {
                if (origin - center).abs() <= 2 && count >= 12 {
                    let acoustic_stamp = start + f64::from(lastq) * HOP as f64 / sr;
                    if end - acoustic_stamp <= 0.30 {
                        h.spectral = count;
                        h.spectrum_stamp = acoustic_stamp;
                    }
                }
            }
        }
    }
    let spec = if end - h.spectrum_stamp <= 0.45 {
        h.spectral
    } else {
        0
    };

    let strong = best.len() >= 2 && best.iter().take(2).map(|x| x.1).sum::<f64>() >= 0.50;
    // 次强的确认路径（上游 mode 2 的 `combined`）：参考峰复核给出 >=12 个哈希、
    // 至少一个正块够强，且观测到的参考事件足够多时也确认。只有声学强块不成时
    // 才会用到，精度由参考行对齐本身与下游波形复核兜底。
    let best_max = best.iter().map(|x| x.1).fold(f64::MIN, f64::max);
    let combined = p.mode == 2
        && spec >= 12
        && !best.is_empty()
        && best_max >= 0.20
        && events.len() >= 4
        && rarity >= 5.0
        && recall >= 0.025;
    // 门槛整体放宽了一档：短促的警频（2～3 秒）很难凑够 6 个不同的哈希，
    // 尾块也可能落在 0.75 秒以外，旧门限会把整句判成未确认。精度改由下游的
    // 波形复核与「必须跨窗再确认」来保证，这里先让边缘命中活下来。
    let ok = (strong || combined) && nh >= 4 && negative < 2 && end - h.last < 1.20;
    let mut score = best.iter().take(3).map(|x| x.1).sum::<f64>().min(1.0)
        + 0.25 * h.fit_corr
        + if p.mode == 2 {
            0.15 * (spec as f64 / 24.0).min(1.0) + 0.15 * (recall / 0.15).min(1.0)
        } else {
            0.0
        }
        - 0.22 * (negative.min(2) as f64);

    let independent_ok = ok;
    let mut row = Row {
        ok,
        score,
        public: h.public.clone(),
        variant: h.variant.clone(),
        rid: h.rid,
        origin: aligned,
        aligned,
        view: h.view,
        blocks: best.len(),
        contrary: negative,
        hashes: nh,
        recall,
        spectrum: spec,
        age,
        independent_ok,
        competitive_contradictions: 0,
        joint: false,
        block_map: h.blocks.clone(),
    };
    if !ok {
        score = score.min(row.score);
    }
    row.score = score;
    Some(row)
}

pub struct Sequence {
    params: Params,
    /// 参考峰（overlap）复核用的分析器；只用于 mode 2 的 `combined` 路径。
    analyzer: crate::fingerprint::Analyzer,
    // `Hyp` 是模块私有的判断单元；对外只暴露 `live()` / `counters`，
    // 免得把私有类型漏进 crate 可见的 API（`private_interfaces`）。
    states: Vec<Hyp>,
    followers: Vec<Hyp>,
    emitted: Vec<(String, f64)>,
    pub counters: Counters,
    last_origin: f64,
    decisions: VecDeque<Row>,
    source_ready: bool,
}

impl Sequence {
    pub fn new(sr: f64, mode: u8) -> Self {
        Self {
            params: Params {
                sr,
                block: (0.12 * sr).round() as usize,
                radius: (0.075 * sr).round() as usize,
                mode,
                fresh: 0.20,
                window: 2.0,
                // 提名门从 6 降到 5：短句的前几窗票数往往只到 5，卡在 6 就永远进不了序列。
                candidate_votes: 5,
            },
            analyzer: crate::fingerprint::Analyzer::new(),
            states: Vec::new(),
            followers: Vec::new(),
            emitted: Vec::new(),
            counters: Counters::default(),
            last_origin: f64::NEG_INFINITY,
            decisions: VecDeque::new(),
            source_ready: true,
        }
    }

    pub fn reset(&mut self) {
        self.states.clear();
        self.followers.clear();
        self.emitted.clear();
        self.counters = Counters::default();
        self.last_origin = f64::NEG_INFINITY;
        self.decisions.clear();
    }

    fn gather<S: Source>(
        source: &mut S,
        rid: i64,
    ) -> Option<(Arc<[f32]>, HashMap<u32, Vec<i32>>, Vec<(i32, u32)>)> {
        let reference = source.reference(rid)?;
        let pairs = source.rows(rid, 0, 100_000);
        let mut by: HashMap<u32, Vec<i32>> = HashMap::new();
        for (t, hash) in &pairs {
            by.entry(*hash).or_default().push(*t);
        }
        Some((reference, by, pairs))
    }

    fn weight<S: Source>(source: &S, hash: u32) -> f64 {
        let cap = source.posting_cap().max(1);
        let count = source.posting_count(hash);
        1.0 + (0.0f64).max(((cap + 1) as f64 / (1 + count) as f64).ln()) / (cap as f64 + 1.0).ln()
    }

    fn nominate<S: Source>(
        &mut self,
        source: &mut S,
        stamp: f64,
        props: &[Proposal],
        winlen: usize,
    ) {
        let dur = winlen as f64 / self.params.sr;
        for prop in props {
            if prop.count < self.params.candidate_votes {
                continue;
            }
            let origin = stamp - prop.position;
            if self
                .emitted
                .iter()
                .any(|(public, o)| *public == prop.public && (origin - o).abs() < 0.16)
            {
                continue;
            }
            self.counters.nominations += 1;
            let existing = self.states.iter().position(|s| {
                s.rid == prop.rid && s.view == prop.view && (s.origin - origin).abs() <= 0.075
            });
            let index = match existing {
                Some(i) => i,
                None => {
                    let (public, variant) = source.identity(prop.rid);
                    self.states.push(Hyp::new(
                        prop.rid,
                        if public.is_empty() {
                            prop.public.clone()
                        } else {
                            public
                        },
                        variant,
                        prop.view,
                        origin,
                        stamp,
                    ));
                    self.counters.states += 1;
                    self.states.len() - 1
                }
            };
            let Some((_, by, _)) = Self::gather(source, prop.rid) else {
                continue;
            };
            let d = (((prop.position - dur) * self.params.sr) / HOP as f64).round() as i32;
            let hyp = &mut self.states[index];
            for &(key, qt) in &prop.hits {
                let pos = qt + d;
                let Some(nearest) = by
                    .get(&key)
                    .and_then(|times| times.iter().min_by_key(|t| ((**t) - pos).abs()).copied())
                else {
                    continue;
                };
                if (nearest - pos).abs() <= 1
                    && hyp.origin
                        + f64::from(nearest + (key & 63) as i32) * HOP as f64 / self.params.sr
                        > hyp.consumed_until
                {
                    hyp.hashes.insert((nearest, key));
                }
            }
        }
    }

    fn duration<S: Source>(source: &mut S, rid: i64) -> f64 {
        source.duration(rid)
    }

    /// How many candidate blocks are still alive. Diagnostics only: a sequence
    /// that never keeps a state cannot confirm anything, which looks the same as
    /// "no proposals arrived" from the outside.
    pub fn live(&self) -> usize {
        self.states.len()
    }

    /// Feed one filtered query window and its proposals; return confirmed matches.
    pub fn step_many<S: Source>(
        &mut self,
        source: &mut S,
        raw_query: &[f32],
        end: f64,
        arrivals: &[Arrival],
        wall: f64,
    ) -> Vec<SeqMatch> {
        if !self.source_ready {
            return Vec::new();
        }
        let query = source.filter(raw_query);
        for arrival in arrivals {
            if end - arrival.stamp > self.params.window || arrival.stamp > end + 1e-4 {
                continue;
            }
            let props = arrival.props.clone();
            self.nominate(source, arrival.stamp, &props, arrival.winlen);
        }

        // Prune dead hypotheses.
        let mut keep = Vec::new();
        for k in 0..self.states.len() {
            let (rid, last, origin) = (
                self.states[k].rid,
                self.states[k].last,
                self.states[k].origin,
            );
            let d = Self::duration(source, rid);
            keep.push((end - last <= 1.5) && (end - origin <= d + 0.75));
        }
        let mut iter = keep.into_iter();
        self.states.retain(|_| iter.next().unwrap_or(false));
        let mut keep = Vec::new();
        for k in 0..self.followers.len() {
            let (rid, aligned) = (
                self.followers[k].rid,
                self.followers[k]
                    .aligned
                    .unwrap_or(self.followers[k].origin),
            );
            let d = Self::duration(source, rid);
            keep.push(end - aligned <= d + self.params.fresh);
        }
        let mut iter = keep.into_iter();
        self.followers.retain(|_| iter.next().unwrap_or(false));

        if self.states.is_empty() && self.followers.is_empty() {
            return Vec::new();
        }

        let analyzer = &self.analyzer;
        let mut rows: Vec<Row> = Vec::new();
        for k in 0..self.states.len() {
            let rid = self.states[k].rid;
            let Some((reference, by, pairs)) = Self::gather(source, rid) else {
                continue;
            };
            let hs = self.states[k].hashes.clone();
            let weights: HashMap<u32, f64> = hs
                .iter()
                .map(|(_, key)| (*key, Self::weight(source, *key)))
                .collect();
            if let Some(row) = process(
                &self.params,
                &mut self.states[k],
                &mut self.counters,
                &query,
                raw_query,
                analyzer,
                end,
                &reference,
                &by,
                &pairs,
                &weights,
            ) {
                rows.push(row);
            }
        }
        for k in 0..self.followers.len() {
            let rid = self.followers[k].rid;
            let Some((reference, by, pairs)) = Self::gather(source, rid) else {
                continue;
            };
            let hs = self.followers[k].hashes.clone();
            let weights: HashMap<u32, f64> = hs
                .iter()
                .map(|(_, key)| (*key, Self::weight(source, *key)))
                .collect();
            if let Some(row) = process(
                &self.params,
                &mut self.followers[k],
                &mut self.counters,
                &query,
                raw_query,
                analyzer,
                end,
                &reference,
                &by,
                &pairs,
                &weights,
            ) {
                rows.push(row);
            }
        }
        for row in &mut rows {
            row.independent_ok = row.ok;
        }

        // A competing known voice that explains the SAME present-time block, while
        // this reference predicts a different waveform there, is a real
        // contradiction — loud background alone is not.
        for a in 0..rows.len() {
            let mut penalty = 0usize;
            let Some(ref_a) = source.reference(rows[a].rid) else {
                continue;
            };
            for b in 0..rows.len() {
                if a == b || rows[b].view != rows[a].view {
                    continue;
                }
                if rows[b].public == rows[a].public
                    && (rows[b].origin - rows[a].origin).abs() < 0.16
                {
                    continue;
                }
                let Some(ref_b) = source.reference(rows[b].rid) else {
                    continue;
                };
                let mut last_i = -10i32;
                let mut disagreements = 0usize;
                let mut rb: Vec<(i32, (u8, f64, f64))> =
                    rows[b].block_map.iter().map(|(k, v)| (*k, *v)).collect();
                rb.sort_by_key(|(k, _)| *k);
                for (j, (typ, strong, dec)) in rb {
                    let tm = rows[b].aligned
                        + (f64::from(j) + 0.5) * self.params.block as f64 / self.params.sr;
                    if end - tm > 0.70
                        || j - last_i < 2
                        || typ != 0
                        || strong < 0.45
                        || strong - dec < 0.25
                    {
                        continue;
                    }
                    let pos = ((tm - rows[a].aligned) * self.params.sr
                        - self.params.block as f64 / 2.0)
                        .round() as isize;
                    let n = (pos / self.params.block as isize) as i32;
                    let Some(block) = rows[a].block_map.get(&n) else {
                        continue;
                    };
                    if block.1.abs() > 0.16
                        || pos < 0
                        || pos as usize + self.params.block > ref_a.len()
                    {
                        continue;
                    }
                    if (j as usize) * self.params.block + self.params.block > ref_b.len() {
                        continue;
                    }
                    let x = &ref_a[pos as usize..pos as usize + self.params.block];
                    let y = &ref_b
                        [j as usize * self.params.block..(j as usize + 1) * self.params.block];
                    let (px, py) = (dot(x, x), dot(y, y));
                    if px < 1e-8
                        || py < 1e-8
                        || dot(x, y).abs() / (px * py).max(1e-15).sqrt() > 0.45
                    {
                        continue;
                    }
                    disagreements += 1;
                    last_i = j;
                }
                penalty = penalty.max(disagreements.min(2));
            }
            rows[a].competitive_contradictions = penalty;
            rows[a].score -= 0.20 * penalty as f64;
            if penalty >= 2 {
                rows[a].ok = false;
            }
        }

        rows.sort_by(|a, b| b.score.total_cmp(&a.score));
        let mut distinct: Vec<Row> = Vec::new();
        for row in &rows {
            if !distinct
                .iter()
                .any(|r| r.public == row.public && (r.origin - row.origin).abs() < 0.16)
            {
                distinct.push(row.clone());
            }
        }

        let mut selected: Vec<Row> = Vec::new();
        for i in 0..distinct.len().min(6) {
            if !distinct[i].independent_ok {
                continue;
            }
            for j in (i + 1)..distinct.len().min(6) {
                if !distinct[j].independent_ok {
                    continue;
                }
                let left = &distinct[i];
                let right = &distinct[j];
                let (Some(ref_l), Some(ref_r)) =
                    (source.reference(left.rid), source.reference(right.rid))
                else {
                    continue;
                };
                if police_waveform::two_sources(
                    &query,
                    &ref_l,
                    &ref_r,
                    end - left.origin,
                    end - right.origin,
                ) {
                    let mut l = left.clone();
                    let mut r = right.clone();
                    l.joint = true;
                    r.joint = true;
                    selected = vec![l, r];
                    break;
                }
            }
            if !selected.is_empty() {
                break;
            }
        }
        if selected.is_empty() && !rows.is_empty() {
            let row = rows[0].clone();
            let rival = rows[1..]
                .iter()
                .find(|r| r.public != row.public || (r.origin - row.origin).abs() > 0.16);
            let rival_close = rival.is_some_and(|r| row.score - r.score < 0.13);
            if row.ok && !rival_close {
                selected = vec![row];
            }
        }

        let mut matches = Vec::new();
        for row in selected.clone() {
            if self
                .emitted
                .iter()
                .any(|(public, o)| *public == row.public && (row.origin - o).abs() < 0.16)
            {
                continue;
            }
            // A defeated hypothesis cannot later re-acquire the display via the
            // shared prefix that just lost this very comparison.
            for alt in &rows {
                if alt.competitive_contradictions == 0 || alt.public == row.public {
                    continue;
                }
                if selected
                    .iter()
                    .any(|s| s.rid == alt.rid && s.origin == alt.origin)
                {
                    continue;
                }
                for h in self.states.iter_mut() {
                    if h.rid == alt.rid && (h.origin - alt.origin).abs() <= 0.08 {
                        h.consumed_until = end;
                        h.blocks.clear();
                        h.hashes.clear();
                        h.intervals.clear();
                        h.fit = (0.0, 0.0);
                        h.aligned = None;
                        h.spectral = 0;
                        h.spectrum_stamp = f64::NEG_INFINITY;
                    }
                }
            }
            self.emitted.push((row.public.clone(), row.origin));
            while self.emitted.len() > 64 {
                self.emitted.remove(0);
            }
            let duration = Self::duration(source, row.rid);
            // 只有「录音刚结束不久」才放行。0.35 秒太紧——识别晚半拍就直接把整句丢掉，
            // 表现为漏识别。放宽到 1.2 秒，宁可晚一点显示，也别整句消失。
            let visible = wall - row.origin - duration <= 1.20
                && (row.origin >= self.last_origin - 0.18 || row.joint);
            if !visible {
                self.counters.late += 1;
                continue;
            }
            if !row.joint {
                self.followers.clear();
            }
            let mut winner = Hyp::new(
                row.rid,
                row.public.clone(),
                row.variant.clone(),
                row.view,
                row.origin,
                end,
            );
            winner.aligned = Some(row.aligned);
            winner.last = end;
            winner.published_until = end;
            winner.fit_corr = 0.0;
            self.followers.push(winner);
            self.last_origin = self.last_origin.max(row.origin);
            if self.decisions.len() >= 128 {
                self.decisions.pop_front();
            }
            self.decisions.push_back(row.clone());
            matches.push(SeqMatch {
                public: row.public,
                variant: row.variant,
                rid: row.rid,
                position: end - row.origin,
                view: row.view,
                hashes: row.hashes,
            });
        }
        matches
    }

    /// Re-publish a confirmed long recording only when *new* aligned evidence for
    /// it has arrived, so its next cues appear without waiting for a new window.
    pub fn continuations<S: Source>(
        &mut self,
        source: &mut S,
        raw_query: &[f32],
        end: f64,
    ) -> Vec<SeqMatch> {
        let query = source.filter(raw_query);
        let analyzer = &self.analyzer;
        let mut matches = Vec::new();
        for k in 0..self.followers.len() {
            let rid = self.followers[k].rid;
            let Some((reference, by, pairs)) = Self::gather(source, rid) else {
                continue;
            };
            let hs = self.followers[k].hashes.clone();
            let weights: HashMap<u32, f64> = hs
                .iter()
                .map(|(_, key)| (*key, Self::weight(source, *key)))
                .collect();
            let before = self.followers[k].last;
            let published = self.followers[k].published_until;
            if let Some(_row) = process(
                &self.params,
                &mut self.followers[k],
                &mut self.counters,
                &query,
                raw_query,
                analyzer,
                end,
                &reference,
                &by,
                &pairs,
                &weights,
            ) {
                let last = self.followers[k].last;
                if last > published + 1e-6 && end - last <= 0.60 && last != before {
                    self.followers[k].published_until = last;
                    matches.push(SeqMatch {
                        public: self.followers[k].public.clone(),
                        variant: self.followers[k].variant.clone(),
                        rid,
                        position: end - self.followers[k].aligned.unwrap_or(end),
                        view: self.followers[k].view,
                        hashes: 0,
                    });
                }
            }
        }
        matches
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake {
        refs: HashMap<i64, (Vec<f32>, f64, String)>,
        rows: HashMap<i64, Vec<(i32, u32)>>,
        cap: usize,
    }

    impl Source for Fake {
        fn reference(&mut self, rid: i64) -> Option<Arc<[f32]>> {
            self.refs
                .get(&rid)
                .map(|(pcm, _, _)| Arc::from(pcm.as_slice()))
        }
        fn duration(&mut self, rid: i64) -> f64 {
            self.refs.get(&rid).map(|(_, d, _)| *d).unwrap_or(0.0)
        }
        fn identity(&mut self, rid: i64) -> (String, String) {
            self.refs
                .get(&rid)
                .map(|(_, _, id)| (id.clone(), id.clone()))
                .unwrap_or_default()
        }
        fn rows(&mut self, rid: i64, _first: i64, _last: i64) -> Vec<(i32, u32)> {
            self.rows.get(&rid).cloned().unwrap_or_default()
        }
        fn posting_count(&self, _hash: u32) -> usize {
            2
        }
        fn posting_cap(&self) -> usize {
            self.cap
        }
    }

    /// Deterministic broadband pseudo-speech (seeded LCG). Aperiodic, so a
    /// shifted copy does not accidentally correlate, but a genuine window match
    /// correlates at the correct lag and nowhere else.
    fn speech(seed: f64, len: usize) -> Vec<f32> {
        let mut state = (seed as u64)
            .wrapping_mul(2862933555777941757)
            .wrapping_add(3037000493)
            | 1;
        (0..len)
            .map(|_| {
                state = state
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                ((state >> 33) as f64 / (1u64 << 31) as f64 - 0.5) as f32
            })
            .collect()
    }

    fn seeded_hyp(rid: i64, public: &str, origin: f64) -> Hyp {
        let mut h = Hyp::new(rid, public.to_string(), public.to_string(), 0, origin, 0.0);
        // Six distinct hashes so `nh >= 6` can hold once the window is matched.
        for t in 0..6 {
            h.hashes.insert((t * 4, 200 + t as u32));
        }
        h
    }

    #[test]
    fn a_matching_window_confirms_after_two_supporting_blocks() {
        let len = 11025 * 3;
        let reference = speech(1.0, len);
        let block = (0.12f64 * 11025.0).round() as usize;
        let window = reference[..(block * 20)].to_vec();
        let end = window.len() as f64 / 11025.0;

        let mut source = Fake {
            refs: [(
                9,
                (reference.clone(), len as f64 / 11025.0, "REF9".to_string()),
            )]
            .into_iter()
            .collect(),
            rows: [(9, (0..420i32).map(|t| (t, 200u32)).collect::<Vec<_>>())]
                .into_iter()
                .collect(),
            cap: 500,
        };
        let sequence = Sequence::new(11025.0, 2);
        let mut h = seeded_hyp(9, "REF9", 0.0);
        let mut counters = Counters::default();
        let (reference_pcm, by, pairs) = Sequence::gather(&mut source, 9).unwrap();
        let weights = h
            .hashes
            .iter()
            .map(|(_, key)| (*key, Sequence::weight(&source, *key)))
            .collect::<HashMap<_, _>>();
        let row = process(
            &sequence.params,
            &mut h,
            &mut counters,
            &source.filter(&window),
            &window,
            &sequence.analyzer,
            end,
            &reference_pcm,
            &by,
            &pairs,
            &weights,
        )
        .expect("a matching window should align and measure");
        assert!(row.ok, "matching window must confirm: {row:?}");
        assert!(
            row.blocks >= 2,
            "needs at least two separated positive blocks"
        );
        assert!(row.hashes >= 6);
    }

    #[test]
    fn an_unrelated_window_is_not_confirmed() {
        let len = 11025 * 3;
        let reference = speech(1.0, len);
        let block = (0.12f64 * 11025.0).round() as usize;
        // A different voice, similar length.
        let window = speech(7.0, block * 20);
        let end = window.len() as f64 / 11025.0;

        let mut source = Fake {
            refs: [(
                9,
                (reference.clone(), len as f64 / 11025.0, "REF9".to_string()),
            )]
            .into_iter()
            .collect(),
            rows: [(9, (0..420i32).map(|t| (t, 200u32)).collect::<Vec<_>>())]
                .into_iter()
                .collect(),
            cap: 500,
        };
        let sequence = Sequence::new(11025.0, 2);
        let mut h = seeded_hyp(9, "REF9", 0.0);
        let mut counters = Counters::default();
        let (reference_pcm, by, pairs) = Sequence::gather(&mut source, 9).unwrap();
        let weights = h
            .hashes
            .iter()
            .map(|(_, key)| (*key, Sequence::weight(&source, *key)))
            .collect::<HashMap<_, _>>();
        let row = process(
            &sequence.params,
            &mut h,
            &mut counters,
            &source.filter(&window),
            &window,
            &sequence.analyzer,
            end,
            &reference_pcm,
            &by,
            &pairs,
            &weights,
        );
        assert!(
            row.is_none_or(|r| !r.ok),
            "an unrelated voice must not confirm"
        );
    }

    /// 第二段音频是同一句的后半截时，序列把它认成「上一句的延续」，而不是
    /// 一条新的候选从头开始。
    ///
    /// 上游 `police_sequence.py:309` 的 `continuations`：确认过的录音留成
    /// follower，之后每一窗只要出现新的对齐证据（`last > published_until` 且
    /// `end - last <= .35`）就更新位置并重新发布，不会再走一遍确认——也不该
    /// 被当成「另一句刚开始」。这条钉的就是这个语义。
    /// 第二段音频是同一句的后半截时，序列把它认成「上一句的延续」，而不是
    /// 一条新的候选从头开始。
    ///
    /// 上游 `police_sequence.py:309` 的 `continuations`：确认过的录音留成
    /// follower，之后每一窗只要出现新的对齐证据（`last > published_until` 且
    /// `end - last <= .35`）就更新位置并重新发布，不会再走一遍确认——也不该
    /// 被当成「另一句刚刚开始」。这条钉的就是这个语义。
    #[test]
    fn a_second_stretch_of_the_same_line_continues_it_instead_of_restarting() {
        let rate = 11025.0f64;
        let len = 11025 * 6;
        // 参考与查询同处滤波域（真实 `Police::reference` 就是滤波后的 PCM）。
        let reference = police_waveform::filter(&speech(1.0, len));
        let block = (0.12 * rate).round() as usize;
        let mut source = Fake {
            refs: [(
                9,
                (reference.clone(), len as f64 / rate, "REF9".to_string()),
            )]
            .into_iter()
            .collect(),
            rows: [(9, (0..420i32).map(|t| (t, 200u32)).collect::<Vec<_>>())]
                .into_iter()
                .collect(),
            cap: 500,
        };
        let mut sequence = Sequence::new(rate, 2);

        // 前半截已经确认成一句：句首对齐在 0，最后一个确认时刻就是窗口末尾。
        let first = reference[..block * 12].to_vec();
        let end = first.len() as f64 / rate;
        let mut follower = seeded_hyp(9, "REF9", 0.0);
        follower.aligned = Some(0.0);
        follower.last = end;
        follower.published_until = end;
        sequence.followers.push(follower);

        // 紧接着的后半截：同一句还在放，位置应当往前走，而且只发布一次。
        let start = (end * rate).round() as usize;
        let second = reference[start..start + block * 12].to_vec();
        let next = end + second.len() as f64 / rate;
        let matches = sequence.continuations(&mut source, &second, next);
        assert_eq!(
            matches.len(),
            1,
            "后半截应当被认成同一条的延续：{matches:?}"
        );
        assert_eq!(matches[0].rid, 9);
        assert_eq!(matches[0].public, "REF9");
        assert!(
            matches[0].position > end,
            "延续的位置要往前走：{} 应大于 {end}",
            matches[0].position
        );
        // 同一段证据不重复发布（`published_until` 同口径）。
        assert!(
            sequence
                .continuations(&mut source, &second, next)
                .is_empty(),
            "同一段证据不该重复发布"
        );
    }

    #[test]
    fn block_classification_separates_support_from_contrary_and_noise() {
        assert_eq!(block_class(0.5, 0.1), 0);
        assert_eq!(block_class(0.30, 0.10), 0);
        // Just under support margin: masked, not support.
        assert_eq!(block_class(0.30, 0.22), 2);
        // Strong anti-correlation beyond the decoy floor is contrary.
        assert_eq!(block_class(-0.5, 0.1), 1);
        // Weak/incoherent is masked, never counted as counterevidence.
        assert_eq!(block_class(-0.2, 0.1), 2);
    }
}
