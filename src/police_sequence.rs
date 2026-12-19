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
    /// 提名送到序列时已经晚了几秒（`end - arrival.stamp`）。上游
    /// `police_sequence.py` 的 `retrieval_lag`：晚到的结果只有按实测延迟
    /// 才给可见宽限，不能拿它当「随便晚点也算新鲜」。
    retrieval_lag: f64,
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
            retrieval_lag: 0.0,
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
    /// 拟合窗口起止（秒）。上游 `_surrounds_last` 用它判断「插话之前就已经拟合」。
    pub fit: (f64, f64),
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

/// Measure one hypothesis against the current window. Mutates the hypothesis
/// (blocks, hashes, intervals, alignment) and returns its decision row.
///
/// 上游 `_evaluate`：只算这一窗的结论，不做重试。
fn evaluate(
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
        fit: h.fit,
        block_map: h.blocks.clone(),
    };
    if !ok {
        score = score.min(row.score);
    }
    row.score = score;
    Some(row)
}

/// 上游 `_process`：先按现有对齐算一窗；没确认、又有反证或正块不够时，
/// 换一个对齐（只用还没试过的块）再算一次——早期短种子可能对在峰上差几个
/// 采样，老对齐会把后面全判成 masked，换一个对齐独立验证成功且明显更好时
/// 才替换原假设。原假设的对象留在活动列表里，状态原地更新。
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
    let row = evaluate(
        p, h, counters, query, raw, analyzer, end, reference, by, pairs, weights,
    );
    let settled = match &row {
        None => true,
        Some(row) => h.published_until >= 0.0 || (row.contrary == 0 && (row.ok || row.blocks >= 2)),
    };
    if settled {
        return row;
    }
    let Some(current) = h.aligned else {
        return row;
    };
    let mut trial = Hyp {
        aligned: None,
        fit: (0.0, 0.0),
        tried: h.tried.clone(),
        blocks: HashMap::new(),
        intervals: Vec::new(),
        spectrum_offsets: HashSet::new(),
        spectral: 0,
        spectrum_stamp: f64::NEG_INFINITY,
        last: h.first,
        ..h.clone()
    };
    let other = evaluate(
        p, &mut trial, counters, query, raw, analyzer, end, reference, by, pairs, weights,
    );
    let Some(other) = other else {
        return row;
    };
    let moved = trial
        .aligned
        .is_some_and(|aligned| (aligned - current).abs() > 1.0 / p.sr);
    let better = row
        .as_ref()
        .is_none_or(|row| !row.ok || other.score > row.score + 0.10);
    if other.ok && moved && better {
        *h = trial;
        return Some(other);
    }
    row
}

/// 上游 `cfg.fresh`（`config.py: fresh = 0.6`）：交替说话、弱声保留与
/// `police_waveform` 的联合确认用的是同一个「足够新」窗口。
const SEQUENCE_FRESH: f64 = 0.6;

/// 上游 `_alternating`：两个人交替说话时，恒增益的联合检验不成立
/// （任一时刻基本只有一个声音在响）。把对方参考投影掉以后，在每个短块上
/// 看各自有没有独立的贡献，而且两个声音的贡献都要在时间上分开出现；
/// 拟合窗口本身不计入；干净的句首/句尾正块也可以算作第二个证据块。
///
/// 只作为 `two_sources` 之后的补充路径，由调用方保证两个公开 ID 不同。
fn alternating_joint(
    p: &Params,
    query: &[f32],
    a: &Hyp,
    b: &Hyp,
    r1: &[f32],
    r2: &[f32],
    end: f64,
) -> bool {
    let (sr, block) = (p.sr, p.block);
    let size = block / 2;
    let (Some(a_aligned), Some(b_aligned)) = (a.aligned, b.aligned) else {
        return false;
    };
    if size == 0 || query.is_empty() {
        return false;
    }
    let start = end - query.len() as f64 / sr;
    let lo = (start + 0.075).max(a_aligned).max(b_aligned);
    let hi = end
        .min(a_aligned + r1.len() as f64 / sr)
        .min(b_aligned + r2.len() as f64 / sr);
    if hi <= lo {
        return false;
    }
    let mut hits: [Vec<(i64, f64)>; 2] = [Vec::new(), Vec::new()];
    let blocks = ((hi - lo) * sr / size as f64) as i64;
    for k in 0..blocks {
        let ts = lo + k as f64 * size as f64 / sr;
        let te = ts + size as f64 / sr;
        // 拟合窗口本身不能算独立证据。
        if [a, b]
            .iter()
            .any(|h| ts < h.fit.1 - 1e-6 && te > h.fit.0 + 1e-6)
        {
            continue;
        }
        let i = ((ts - a_aligned) * sr).round() as isize;
        let j = ((ts - b_aligned) * sr).round() as isize;
        let l = ((ts - start) * sr).round() as isize;
        if i < 0 || j < 0 || l < 0 {
            continue;
        }
        let (i, j, l) = (i as usize, j as usize, l as usize);
        if i + size > r1.len() || j + size > r2.len() || l + size > query.len() {
            continue;
        }
        let (x, y, z) = (&r1[i..i + size], &r2[j..j + size], &query[l..l + size]);
        let (xx, yy, xy, zz) = (dot(x, x), dot(y, y), dot(x, y), dot(z, z));
        let (zx, zy) = (dot(z, x), dot(z, y));
        if xx.min(yy).min(zz) < 1e-8 || xy * xy > 0.64 * xx * yy {
            continue;
        }
        for (lane, (polarity, power, other, direct, cross)) in
            [(a.polarity, xx, yy, zx, zy), (b.polarity, yy, xx, zy, zx)]
                .into_iter()
                .enumerate()
        {
            let unique = polarity * (direct - cross * xy / other);
            let reference_energy = power - xy * xy / other;
            if unique > 0.0
                && unique * unique >= 0.26 * 0.26 * reference_energy * zz
                && unique * unique >= 0.36 * 0.36 * reference_energy * (zz - cross * cross / other)
            {
                hits[lane].push((k, te));
            }
        }
    }
    // 两个声音都要先在共享区间里有证据。
    if hits.iter().any(Vec::is_empty) {
        return false;
    }
    // 干净的句首/句尾正块可以补第二个证据块，但必须在对方声音的范围之外。
    for (lane, (other_len, other)) in [(r2.len(), b), (r1.len(), a)].into_iter().enumerate() {
        let source = if lane == 0 { a } else { b };
        let (Some(source_aligned), Some(other_aligned)) = (source.aligned, other.aligned) else {
            continue;
        };
        let other_end = other_aligned + other_len as f64 / sr;
        for (index, (kind, corr, dec)) in source.blocks.iter() {
            if *kind != 0 || *corr < 0.38 || *corr - *dec < 0.20 {
                continue;
            }
            let t = source_aligned + f64::from(*index) * block as f64 / sr;
            if t + block as f64 / sr <= other_aligned || t >= other_end {
                hits[lane].push((
                    ((t - lo) * sr / size as f64).round() as i64,
                    t + block as f64 / sr,
                ));
            }
        }
        hits[lane].sort_by(|left, right| left.0.cmp(&right.0).then(left.1.total_cmp(&right.1)));
    }
    hits.iter().all(|lane| {
        let first = lane[0];
        let last = lane[lane.len() - 1];
        last.0 - first.0 >= 3 && end - last.1 <= SEQUENCE_FRESH
    })
}

/// 上游 `_has_distinct_audio`：被压制的弱假设，只要最近有一块与赢家
/// 不相交的声音（两块参考本身不相关），就保留它——只保留假设，不能凭它
/// 直接确认；共享前缀与赢家相关，照样会被重置。
fn has_distinct_audio<S: Source>(
    p: &Params,
    source: &mut S,
    candidate: &Hyp,
    winner: &Hyp,
    end: f64,
) -> bool {
    let (Some(candidate_aligned), Some(winner_aligned)) = (candidate.aligned, winner.aligned)
    else {
        return false;
    };
    let Some(reference) = source.reference(candidate.rid) else {
        return false;
    };
    let Some(other) = source.reference(winner.rid) else {
        return false;
    };
    let block = p.block;
    for (index, (kind, corr, dec)) in candidate.blocks.iter() {
        if *kind != 0 || *corr < 0.38 || *corr - *dec < 0.20 {
            continue;
        }
        let t = candidate_aligned + f64::from(*index) * block as f64 / p.sr;
        let j = ((t - winner_aligned) * p.sr).round() as isize;
        if end - (t + block as f64 / p.sr) > SEQUENCE_FRESH
            || j < 0
            || j as usize + block > other.len()
        {
            continue;
        }
        let start = (*index as usize) * block;
        if start + block > reference.len() {
            continue;
        }
        let x = &reference[start..start + block];
        let y = &other[j as usize..j as usize + block];
        let norm = (dot(x, x) * dot(y, y)).max(1e-20).sqrt();
        if dot(x, y).abs() < 0.25 * norm {
            return true;
        }
    }
    false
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
        lag: f64,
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
                    let mut hyp = Hyp::new(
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
                    );
                    hyp.retrieval_lag = lag;
                    self.states.push(hyp);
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

    /// 上游 `_hypothesis(row)`：结论行对应的活假设（按 rid + view + 对齐位置）。
    fn hypothesis_of(&self, row: &Row) -> Option<&Hyp> {
        self.states
            .iter()
            .chain(self.followers.iter())
            .find(|h| h.rid == row.rid && h.view == row.view && h.aligned == Some(row.origin))
    }

    /// 上游 `_process`：同一时刻最多两路真实声源（含仍在续跟的 follower）。
    /// 起新的联合确认对之前，已有 follower 必须都属于这一对；否则这一对跳过，
    /// 免得前一段的第三路声音叠在活动列表里继续累积证据。
    fn followers_allow_pair(&self, left: &Row, right: &Row) -> bool {
        self.followers.iter().all(|h| {
            h.aligned.is_some_and(|aligned| {
                (h.public == left.public && (aligned - left.origin).abs() < 0.16)
                    || (h.public == right.public && (aligned - right.origin).abs() < 0.16)
            })
        })
    }

    /// 上游 `_surrounds_last`：短促的插话可能先锁定。晚到的长句要重新拿到
    /// 显示，必须在插话开始之前就已经拟合、在上一句停止之后又有一个不相交的
    /// 正块——共享前缀不算，只有插话区间里的声音也不算。
    fn surrounds_last<S: Source>(&self, source: &mut S, row: &Row) -> bool {
        if row.fit.1 > self.last_origin {
            return false;
        }
        let Some(previous) = self.decisions.back() else {
            return false;
        };
        if previous.origin != self.last_origin || previous.public == row.public || previous.joint {
            return false;
        }
        let stopped = previous.origin + Self::duration(source, previous.rid);
        let block = self.params.block as f64 / self.params.sr;
        row.block_map.iter().any(|(index, (kind, _, _))| {
            *kind == 0 && row.origin + f64::from(*index) * block >= stopped
        })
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
            self.nominate(
                source,
                arrival.stamp,
                &props,
                arrival.winlen,
                end - arrival.stamp,
            );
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
                if !self.followers_allow_pair(left, right) {
                    continue;
                }
                let (Some(ref_l), Some(ref_r)) =
                    (source.reference(left.rid), source.reference(right.rid))
                else {
                    continue;
                };
                let mut joint = police_waveform::two_sources(
                    &query,
                    &ref_l,
                    &ref_r,
                    end - left.origin,
                    end - right.origin,
                );
                // 上游 `_joint` 的补充路径：恒增益混音检验不成、两边又不是同一句时，
                // 再按「交替说话」检验一次（各自投影掉对方之后仍有独立贡献）。
                if !joint && left.public != right.public {
                    if let (Some(a), Some(b)) = (
                        self.hypothesis_of(left).cloned(),
                        self.hypothesis_of(right).cloned(),
                    ) {
                        joint =
                            alternating_joint(&self.params, &query, &a, &b, &ref_l, &ref_r, end);
                    }
                }
                if joint {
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
            // 上游 `_process`：`winner = self._hypothesis(row)`。下面的窄声保留
            // 与可见宽限都要用赢家假设的提名时刻、检索延迟与拟合窗口。
            let winner_hyp = self.hypothesis_of(&row).cloned();
            // A defeated hypothesis cannot later re-acquire the display via the
            // shared prefix that just lost this very comparison.
            // 上游 `_has_distinct_audio`：被压制的弱假设只要最近还有一块与赢家
            // 不相交的声音，就留着——共享前缀与赢家相关，照样重置。
            let mut keep_alive: Vec<(i64, f64)> = Vec::new();
            if let Some(winner) = winner_hyp.as_ref() {
                let candidates: Vec<(i64, f64, Hyp)> = self
                    .states
                    .iter()
                    .filter(|h| {
                        rows.iter().any(|alt| {
                            alt.competitive_contradictions > 0
                                && alt.public != row.public
                                && alt.rid == h.rid
                                && (alt.origin - h.origin).abs() <= 0.08
                                && !selected
                                    .iter()
                                    .any(|s| s.rid == alt.rid && s.origin == alt.origin)
                        })
                    })
                    .map(|h| (h.rid, h.origin, h.clone()))
                    .collect();
                for (rid, origin, candidate) in &candidates {
                    if has_distinct_audio(&self.params, source, candidate, winner, end) {
                        keep_alive.push((*rid, *origin));
                    }
                }
            }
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
                        if keep_alive
                            .iter()
                            .any(|(rid, origin)| *rid == h.rid && *origin == h.origin)
                        {
                            continue;
                        }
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
            // 上游 `_process`：已经发布的那条假设从活动列表里拿走（留在
            // followers 里续跟），否则它的旧结论会留在 rows 里当「势均力敌的
            // 对手」，把后面才确认的那句挡在门外。
            self.states
                .retain(|h| !(h.public == row.public && (h.origin - row.origin).abs() < 0.16));
            while self.emitted.len() > 64 {
                self.emitted.remove(0);
            }
            let duration = Self::duration(source, row.rid);
            // 上游 `_process`：晚到的救援结果可能是在声音还在放的时候被提名的。
            // 只按实测检索延迟给宽限（0.35 + retrieval_lag，上限 0.75 秒），
            // 提名时声音已经放完的窗口不享受这份宽限。
            let mut grace = 0.35;
            if let Some(winner) = winner_hyp.as_ref() {
                if winner.first <= row.origin + duration && row.blocks >= 2 {
                    grace = (0.35 + winner.retrieval_lag).min(0.75);
                }
            }
            let revisit = self.surrounds_last(source, &row);
            let visible = wall - row.origin - duration <= grace
                && (row.origin >= self.last_origin - 0.18 || row.joint || revisit);
            if !visible {
                self.counters.late += 1;
                continue;
            }
            if !row.joint {
                self.followers.clear();
            }
            // 上游 `_process`：复用已发布的赢家假设对象（保留 blocks/hashes/fit/
            // spectral/aligned 等续跟状态），只把 `published_until` 设到它的
            // 最后一块；不能新建一个空假设，否则长句续跟和联合谱峰路径会丢证据。
            let mut winner = winner_hyp.unwrap_or_else(|| {
                let mut fallback = Hyp::new(
                    row.rid,
                    row.public.clone(),
                    row.variant.clone(),
                    row.view,
                    row.origin,
                    end,
                );
                fallback.aligned = Some(row.aligned);
                fallback.last = end;
                fallback.fit_corr = 0.0;
                fallback
            });
            winner.aligned = Some(row.aligned);
            winner.published_until = winner.last;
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

    const RUN_RATE: f64 = 11025.0;

    /// 上游测试夹具 `sig()`：宽带高斯噪声（幅度 .11），彼此不相关。
    fn sig(seed: u64, seconds: f64) -> Vec<f32> {
        speech(seed as f64, (seconds * RUN_RATE).round() as usize)
            .into_iter()
            .map(|value| value * 0.44)
            .collect()
    }

    /// 上游测试夹具的假指纹行：200 个参考帧，每个帧带低位 4 的哈希。
    fn harness_pairs() -> Vec<(i32, u32)> {
        (0..200i32)
            .map(|t| (t, ((((t * 17 + 9) as u32) << 6) | 4)))
            .collect()
    }

    fn short_names(events: &[(String, f64)]) -> Vec<&str> {
        events.iter().map(|(name, _)| name.as_str()).collect()
    }

    /// 上游 `test_police_sequence.run()` 的端口：每 125 ms 一窗（2.35 秒窗口），
    /// 按 `batches` 在指定 tick 用假指纹行提名（`(tick, 参考序号, origin)`），
    /// `delay_ticks` 让提名晚到几拍，`wall_lag` 让显示时钟比音频时钟晚几秒。
    /// 同一批提名、同一个 tick 各喂两遍：重复投递不该多出结论。
    fn run_harness(
        refs: &[Vec<f32>],
        pcm: &[f32],
        mode: u8,
        batches: &[(usize, usize, f64)],
        delay_ticks: usize,
        wall_lag: f64,
    ) -> (Vec<(String, f64)>, Sequence) {
        let pairs = harness_pairs();
        let mut refs_map = HashMap::new();
        let mut rows = HashMap::new();
        for (index, raw) in refs.iter().enumerate() {
            let rid = index as i64 + 1;
            let name = format!("{}", (b'A' + index as u8) as char);
            refs_map.insert(
                rid,
                (
                    police_waveform::filter(raw),
                    raw.len() as f64 / RUN_RATE,
                    name,
                ),
            );
            rows.insert(rid, pairs.clone());
        }
        let mut source = Fake {
            refs: refs_map,
            rows,
            cap: 1000,
        };
        let mut sequence = Sequence::new(RUN_RATE, mode);
        let mut events = Vec::new();
        let mut pending: std::collections::BTreeMap<usize, Vec<Arrival>> =
            std::collections::BTreeMap::new();
        let hop = HOP as f64;
        let ticks = (pcm.len() as f64 / RUN_RATE / 0.125).round() as usize;
        for k in 1..=ticks {
            let end = k as f64 * 0.125;
            let hi = ((end * RUN_RATE).round() as usize).min(pcm.len());
            let lo = ((end - 2.35) * RUN_RATE).round().max(0.0) as usize;
            let piece = &pcm[lo..hi];
            let mut arrivals = Vec::new();
            for &(tick, index, origin) in batches {
                if tick != k {
                    continue;
                }
                let rid = index as i64 + 1;
                let window_start = end - piece.len() as f64 / RUN_RATE;
                let shift = ((window_start - origin) * RUN_RATE / hop).round() as i32;
                let last_frame = piece.len() as f64 / hop - 5.0;
                let reference_frames = refs[index].len() as f64 / hop;
                let hits: Vec<(u32, i32)> = pairs
                    .iter()
                    .filter(|(frame, _)| {
                        let offset = frame - shift;
                        offset >= 0
                            && offset as f64 <= last_frame
                            && f64::from(*frame) < reference_frames
                    })
                    .map(|(frame, hash)| (*hash, frame - shift))
                    .collect();
                let name = format!("{}", (b'A' + index as u8) as char);
                arrivals.push(Arrival {
                    stamp: end,
                    winlen: piece.len(),
                    props: vec![Proposal {
                        rid,
                        public: name,
                        position: end - origin,
                        count: hits.len(),
                        view: 0,
                        hits,
                    }],
                });
            }
            if delay_ticks > 0 {
                pending.insert(k + delay_ticks, arrivals);
            } else {
                pending.insert(k, arrivals);
            }
            let delivered = pending.remove(&k).unwrap_or_default();
            let mut doubled = delivered.clone();
            doubled.extend(delivered.iter().cloned());
            for matched in sequence.step_many(&mut source, piece, end, &doubled, end + wall_lag) {
                events.push((matched.public, end));
            }
            for matched in sequence.step_many(&mut source, piece, end, &delivered, end + wall_lag) {
                events.push((matched.public, end));
            }
        }
        (events, sequence)
    }

    #[test]
    fn a_delayed_rescue_of_a_short_voice_does_not_replay_stale_audio() {
        // 上游 `test_delayed_rescue_of_short_voice_does_not_replay_stale_audio`：
        // 提名晚到 4 拍（0.5 秒）时，按实测检索延迟给宽限 → 照常显示；
        // 显示时钟再晚 0.4 秒（总迟到 0.775 秒）超出 0.75 上限 → 不再回放；
        // 同一时刻才提名（不是晚到）也没有 0.5 秒宽限 → 不显示。
        let a = sig(31, 1.125);
        let mut pcm = a.clone();
        pcm.resize(a.len() + RUN_RATE as usize, 0.0);
        let refs = vec![a];
        let batches = [(8usize, 0usize, 0.0f64)];
        for mode in [1u8, 2u8] {
            let (events, _) = run_harness(&refs, &pcm, mode, &batches, 4, 0.1);
            assert_eq!(short_names(&events), vec!["A"]);
            assert_eq!(events[0].1, 1.5);
            let (stale, _) = run_harness(&refs, &pcm, mode, &batches, 4, 0.4);
            assert!(
                stale.is_empty(),
                "stale audio must not be replayed: {stale:?}"
            );
            let (late, _) = run_harness(&refs, &pcm, mode, &[(12usize, 0usize, 0.0)], 0, 0.1);
            assert!(
                late.is_empty(),
                "no in-time candidate means no lag grace: {late:?}"
            );
        }
    }

    #[test]
    fn a_longer_voice_confirmed_after_a_short_interruption() {
        // 上游 `test_longer_voice_confirmed_after_short_interruption`：短插话先锁定，
        // 周围那句长录音晚到，但插话前后都有它自己的声音 → 仍能显示；
        // 插话之后只剩噪声时不能再露面。
        let a = sig(31, 2.25);
        let b = sig(97, 1.0);
        let shift = (0.5 * RUN_RATE).round() as usize;
        let mut pcm = a.clone();
        for (index, value) in b.iter().enumerate() {
            if shift + index < pcm.len() {
                pcm[shift + index] += 1.5 * value;
            }
        }
        let refs = vec![a, b.clone()];
        let batches = [(10usize, 1usize, 0.5f64), (17usize, 0usize, 0.0f64)];
        for mode in [1u8, 2u8] {
            let (events, sequence) = run_harness(&refs, &pcm, mode, &batches, 0, 0.0);
            assert_eq!(short_names(&events), vec!["B", "A"]);
            assert!((sequence.last_origin - 0.5).abs() < 1e-3);
            let mut masked = pcm.clone();
            let tail = masked.len() - (shift + b.len());
            let noise = sig(11, tail as f64 / RUN_RATE);
            masked[shift + b.len()..].copy_from_slice(&noise);
            let (events, _) = run_harness(&refs, &masked, mode, &batches, 0, 0.0);
            assert_eq!(short_names(&events), vec!["B"]);
        }
    }

    fn alt_hyp(rid: i64, public: &str) -> Hyp {
        let mut h = Hyp::new(rid, public.to_string(), public.to_string(), 0, 0.0, 0.0);
        h.aligned = Some(0.0);
        h.polarity = 1.0;
        h
    }

    /// 交替说话：两路在各自的主场时间里贡献独立声音，而且对方的范围之外
    /// 还有干净的正块充当第二个证据块。
    #[test]
    fn alternating_voices_are_joint_when_each_has_separated_fresh_evidence() {
        let rate = 11025.0;
        let params = Sequence::new(rate, 2).params;
        let len = (2.0 * rate) as usize;
        let r1 = speech(201.0, len);
        let r2 = speech(202.0, len);
        let bar = (0.24 * rate).round() as usize;
        let mix = |single: bool| -> Vec<f32> {
            (0..len)
                .map(|i| {
                    if single {
                        if (i / bar) % 2 == 0 {
                            r1[i]
                        } else {
                            0.02 * r1[i]
                        }
                    } else if (i / bar) % 2 == 0 {
                        r1[i] + 0.02 * r2[i]
                    } else {
                        0.02 * r1[i] + r2[i]
                    }
                })
                .collect()
        };
        let a = alt_hyp(1, "A");
        let b = alt_hyp(2, "B");
        assert!(
            alternating_joint(&params, &mix(false), &a, &b, &r1, &r2, 2.0),
            "交替对话应当作为联合确认"
        );
        assert!(
            !alternating_joint(&params, &mix(true), &a, &b, &r1, &r2, 2.0),
            "只有一路的声音不能借另一路假设联合确认"
        );
    }

    /// 第二路的证据必须新鲜：它最后一块正块离窗口末尾超过 0.6 秒就不能
    /// 算数——除非对方声音的范围之外还有它自己的干净正块（句尾补足）。
    #[test]
    fn a_stale_second_voice_needs_a_clean_tail_block_outside_the_other_span() {
        let rate = 11025.0;
        let params = Sequence::new(rate, 2).params;
        let r1 = speech(211.0, (2.0 * rate) as usize);
        let r2 = speech(212.0, (1.5 * rate) as usize);
        // 前 1.5 秒两路交替，之后只剩第一路。
        let len = r1.len();
        let half = (1.5 * rate) as usize;
        let bar = (0.24 * rate).round() as usize;
        let query: Vec<f32> = (0..len)
            .map(|i| {
                if i >= half {
                    r1[i]
                } else if (i / bar) % 2 == 0 {
                    r1[i] + 0.02 * r2.get(i).copied().unwrap_or(0.0)
                } else {
                    0.02 * r1[i] + r2.get(i).copied().unwrap_or(0.0)
                }
            })
            .collect();
        let mut a = alt_hyp(1, "A");
        let mut b = alt_hyp(2, "B");
        assert!(
            !alternating_joint(&params, &query, &a, &b, &r1, &r2, 2.0),
            "第二路最后一块证据离末尾超过 0.6 秒，不能联合确认"
        );
        // 第一路在第二路范围之外（1.5 秒以后）有干净正块：作为句尾补足。
        let block = params.block;
        a.blocks
            .insert((1.8 * rate / block as f64) as i32, (0, 0.9, 0.1));
        b.blocks
            .insert((0.6 * rate / block as f64) as i32, (0, 0.9, 0.1));
        assert!(
            alternating_joint(&params, &query, &a, &b, &r1, &r2, 2.0),
            "句尾干净正块可以补足第二个证据块"
        );
    }

    #[test]
    fn a_similar_prefix_then_wrong_tail_cannot_supply_an_independent_voice() {
        // 上游 `test_similar_prefix_then_wrong_tail_cannot_supply_an_independent_voice`：
        // 第二路参考的前半截与第一路完全相同（同一段声音的共享前缀），
        // 不能把它当成另一个人的独立声音来联合确认。
        let mut a = sig(304, 2.0);
        let mut b = sig(307, 2.0);
        let half = RUN_RATE as usize;
        b[..half].copy_from_slice(&a[..half]);
        for value in &mut a[half..] {
            *value *= 0.6;
        }
        let pcm = a.clone();
        let batches: Vec<(usize, usize, f64)> = [6usize, 8, 10, 12, 14, 16]
            .iter()
            .flat_map(|&t| [(t, 0usize, 0.0), (t, 1, 0.0)])
            .collect();
        let refs = vec![a, b];
        for mode in [1u8, 2u8] {
            let (events, sequence) = run_harness(&refs, &pcm, mode, &batches, 0, 0.0);
            assert_eq!(short_names(&events), vec!["A"]);
            assert!(
                !sequence.decisions.iter().any(|row| row.joint),
                "共享前缀不能作为独立声音联合确认"
            );
        }
    }

    fn pair_row(public: &str, origin: f64) -> Row {
        Row {
            ok: true,
            score: 1.0,
            public: public.to_string(),
            variant: public.to_string(),
            rid: 1,
            origin,
            aligned: origin,
            view: 0,
            blocks: 2,
            contrary: 0,
            hashes: 6,
            recall: 0.0,
            spectrum: 0,
            age: 0.0,
            independent_ok: true,
            competitive_contradictions: 0,
            joint: false,
            fit: (0.0, 0.0),
            block_map: HashMap::new(),
        }
    }

    /// 上游「最多两路同时声源（含 follower）」：已有 follower 不属于这一对时，
    /// 不能再起新的联合确认对；覆盖活动 follower 的对不受影响。
    #[test]
    fn an_unrelated_follower_blocks_a_new_joint_pair() {
        let mut sequence = Sequence::new(RUN_RATE, 2);
        let mut follower = Hyp::new(9, "OLD".to_string(), "OLD".to_string(), 0, 0.0, 0.0);
        follower.aligned = Some(0.0);
        sequence.followers.push(follower);
        let a = pair_row("A", 1.0);
        let b = pair_row("B", 1.0);
        assert!(
            !sequence.followers_allow_pair(&a, &b),
            "活动 follower 之外的第三路不能起新的联合确认对"
        );
        let old = pair_row("OLD", 0.0);
        assert!(
            sequence.followers_allow_pair(&old, &a),
            "覆盖活动 follower 的对仍然允许"
        );
        sequence.followers.clear();
        assert!(sequence.followers_allow_pair(&a, &b));
    }
}
