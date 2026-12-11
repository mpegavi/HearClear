//! Read and correlate the upstream police DCT waveform bank.

use crate::{fingerprint::HOP, library::read_json, Result};
use flate2::read::ZlibDecoder;
use serde::Deserialize;
use std::{
    collections::VecDeque,
    f32::consts::PI,
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
    sync::Arc,
};

pub const RATE: usize = 11025;
const HEADER: usize = 20;
const RADIUS: usize = RATE * 75 / 1000;

#[derive(Deserialize)]
struct Manifest {
    format: String,
    filter: String,
    rate: usize,
    resource_id: String,
    audio_revision: String,
    fingerprint: String,
    max_track: usize,
    packet_bytes: u64,
}

pub struct Bank {
    entries: Vec<u8>,
    packets: File,
    packet_bytes: u64,
    full_basis: Vec<f32>,
    sparse_basis: Vec<f32>,
    cache: VecDeque<(i64, Arc<[f32]>)>,
    /// Decoded references held in the cache, in bytes.
    cache_bytes: usize,
}

/// How much decoded audio the reference cache may keep. A reference is stored
/// as a DCT-compressed packet, so decoding one costs real time — far more than
/// the correlation that follows it. The cache is keyed by track, so a budget in
/// bytes holds many short lines and a few long ones alike.
const CACHE_BYTES: usize = 64 * 1024 * 1024;

/// Put one decoded reference into the cache and drop the oldest entries until
/// the cache is back inside its byte budget.
///
/// The budget is in bytes rather than in entries: a count budget would let a
/// handful of long recordings fill the cache and evict everything else, and
/// decoding is exactly the cost the cache exists to avoid.
fn cache_admit(
    cache: &mut VecDeque<(i64, Arc<[f32]>)>,
    cache_bytes: &mut usize,
    budget: usize,
    track: i64,
    pcm: Arc<[f32]>,
) {
    *cache_bytes += pcm.len() * std::mem::size_of::<f32>();
    cache.push_back((track, Arc::clone(&pcm)));
    while *cache_bytes > budget {
        let Some((_, evicted)) = cache.pop_front() else {
            break;
        };
        *cache_bytes = cache_bytes.saturating_sub(evicted.len() * std::mem::size_of::<f32>());
    }
}

impl Bank {
    pub fn open(path: &Path, resource_id: &str, revision: &str, fingerprint: &str) -> Result<Self> {
        let manifest: Manifest = read_json(path)?;
        if manifest.format != "police-dct-templates-v1"
            || manifest.filter != "butter4-300-3500-causal-emphasis09-v1"
            || manifest.rate != RATE
            || manifest.resource_id != resource_id
            || manifest.audio_revision != revision
            || crate::library::signature_values(&manifest.fingerprint)?
                != crate::library::signature_values(fingerprint)?
            || manifest.max_track > 4_000_000
        {
            return Err("Waveform bank differs from the police database".into());
        }
        let name = path
            .file_name()
            .and_then(|value| value.to_str())
            .and_then(|s| s.strip_suffix(".templates.json"))
            .ok_or("Expected a *.templates.json waveform bank")?;
        let mut index = File::open(path.with_file_name(format!("{name}.entries.npy")))?;
        let entries = read_entries(&mut index, manifest.max_track + 1)?;
        let packets = File::open(path.with_file_name(format!("{name}.packets.bin")))?;
        if packets.metadata()?.len() != manifest.packet_bytes {
            return Err("Incomplete waveform packets".into());
        }
        Ok(Self {
            entries,
            packets,
            packet_bytes: manifest.packet_bytes,
            full_basis: basis(176),
            sparse_basis: basis(352),
            cache: VecDeque::new(),
            cache_bytes: 0,
        })
    }

    pub fn reference(&mut self, track: i64, duration: f64) -> Result<Option<Arc<[f32]>>> {
        if let Some(position) = self.cache.iter().position(|(id, _)| *id == track) {
            if let Some(item) = self.cache.remove(position) {
                let pcm = Arc::clone(&item.1);
                self.cache.push_back(item);
                return Ok(Some(pcm));
            }
        }
        let at = usize::try_from(track)?
            .checked_mul(12)
            .ok_or("Waveform entry overflow")?;
        let Some(entry) = self.entries.get(at..at + 12) else {
            return Ok(None);
        };
        let offset = u64::from_le_bytes(entry[..8].try_into()?);
        let length = u32::from_le_bytes(entry[8..].try_into()?) as usize;
        if length == 0 {
            return Ok(None);
        }
        if !(HEADER..=256 * 1024).contains(&length)
            || offset
                .checked_add(length as u64)
                .is_none_or(|end| end > self.packet_bytes)
        {
            return Err("Invalid waveform packet extent".into());
        }
        let mut packet = vec![0; length];
        self.packets.seek(SeekFrom::Start(offset))?;
        self.packets.read_exact(&mut packet)?;
        let maximum = ((duration + 1.0).min(60.0) * RATE as f64).ceil() as usize;
        let pcm = Arc::<[f32]>::from(self.decode(&packet, maximum)?);
        cache_admit(
            &mut self.cache,
            &mut self.cache_bytes,
            CACHE_BYTES,
            track,
            Arc::clone(&pcm),
        );
        Ok(Some(pcm))
    }

    fn decode(&self, packet: &[u8], max_samples: usize) -> Result<Vec<f32>> {
        let u16_at = |at| u16::from_le_bytes([packet[at], packet[at + 1]]) as usize;
        let u32_at = |at| {
            u32::from_le_bytes([packet[at], packet[at + 1], packet[at + 2], packet[at + 3]])
                as usize
        };
        let width = u16_at(6);
        let samples = u32_at(8);
        let blocks = u32_at(12);
        let keep = u16_at(16);
        let expected = if samples < 2 * RATE {
            (176, 176)
        } else {
            (352, 2)
        };
        if &packet[..6] != b"WVT1\x00\x04"
            || u16_at(18) != 4
            || samples == 0
            || samples > max_samples
            || (width, keep) != expected
            || blocks != samples.div_ceil(width)
        {
            return Err("Unsupported waveform packet header".into());
        }
        let position_bytes = if keep == width {
            0
        } else {
            (blocks * keep * 9).div_ceil(8)
        };
        let size = 4 * blocks + position_bytes + (blocks * keep).div_ceil(2);
        let mut inflater = ZlibDecoder::new(&packet[HEADER..]);
        let mut payload = Vec::with_capacity(size);
        (&mut inflater)
            .take(size as u64 + 1)
            .read_to_end(&mut payload)?;
        if payload.len() != size || inflater.total_in() != (packet.len() - HEADER) as u64 {
            return Err("Invalid waveform packet payload".into());
        }
        let positions = &payload[4 * blocks..4 * blocks + position_bytes];
        let values = &payload[4 * blocks + position_bytes..];
        let basis = if width == 176 {
            &self.full_basis
        } else {
            &self.sparse_basis
        };
        let mut pcm = vec![0.0; blocks * width];
        for (block, output) in pcm.chunks_exact_mut(width).enumerate() {
            let start = 2 * (blocks + block);
            let scale = half(u16::from_le_bytes(payload[start..start + 2].try_into()?));
            if !scale.is_finite() || scale < 0.0 {
                return Err("Invalid waveform coefficient scale".into());
            }
            let mut previous = None;
            for i in 0..keep {
                let row = block * keep + i;
                let index = if keep == width {
                    i
                } else {
                    packed(positions, row, 9)
                };
                let value = packed(values, row, 4);
                if index >= width || value > 14 || previous.is_some_and(|old| old >= index) {
                    return Err("Invalid waveform coefficient".into());
                }
                previous = Some(index);
                let strength = (value as f32 - 7.0) * scale;
                for (sample, coefficient) in output.iter_mut().zip(&basis[index * width..][..width])
                {
                    *sample += strength * coefficient;
                }
            }
        }
        pcm.truncate(samples);
        Ok(pcm)
    }
}

fn read_entries(file: &mut File, tracks: usize) -> Result<Vec<u8>> {
    let mut magic = [0; 8];
    file.read_exact(&mut magic)?;
    if &magic[..6] != b"\x93NUMPY" {
        return Err("Invalid waveform entry index".into());
    }
    let len = match magic[6] {
        1 => {
            let mut size = [0; 2];
            file.read_exact(&mut size)?;
            u16::from_le_bytes(size) as usize
        }
        2 | 3 => {
            let mut size = [0; 4];
            file.read_exact(&mut size)?;
            u32::from_le_bytes(size) as usize
        }
        _ => return Err("Unknown waveform index version".into()),
    };
    if len > 16_384 {
        return Err("Oversized waveform index header".into());
    }
    let mut header = vec![0; len];
    file.read_exact(&mut header)?;
    let header = std::str::from_utf8(&header)?;
    if !header.contains("[('offset', '<u8'), ('bytes', '<u4')]")
        || !header.contains("'fortran_order': False")
        || !header.contains(&format!("'shape': ({tracks},)"))
        || file.metadata()?.len() != file.stream_position()? + (tracks * 12) as u64
    {
        return Err("Incompatible waveform entry layout".into());
    }
    let mut entries = vec![0; tracks * 12];
    file.read_exact(&mut entries)?;
    Ok(entries)
}

fn packed(bytes: &[u8], index: usize, bits: usize) -> usize {
    let start = index * bits;
    let at = start / 8;
    let pair = usize::from(bytes[at]) | (usize::from(*bytes.get(at + 1).unwrap_or(&0)) << 8);
    (pair >> (start % 8)) & ((1 << bits) - 1)
}

fn half(raw: u16) -> f32 {
    let mantissa = f32::from(raw & 0x03ff);
    let value = match (raw >> 10) & 31 {
        0 => mantissa * 2f32.powi(-24),
        31 => f32::NAN,
        exp => (1.0 + mantissa / 1024.0) * 2f32.powi(i32::from(exp) - 15),
    };
    if raw & 0x8000 == 0 {
        value
    } else {
        -value
    }
}

fn basis(width: usize) -> Vec<f32> {
    let count = width as f32;
    (0..width)
        .flat_map(|k| {
            let scale = (if k == 0 { 1.0 } else { 2.0 } / count).sqrt();
            (0..width).map(move |i| scale * (PI * (i as f32 + 0.5) * k as f32 / count).cos())
        })
        .collect()
}

pub fn filter(samples: &[f32]) -> Vec<f32> {
    voice_band(samples, 0.9)
}

pub fn bandpass(samples: &[f32]) -> Vec<f32> {
    voice_band(samples, 0.0)
}

fn voice_band(samples: &[f32], emphasis: f64) -> Vec<f32> {
    // Fourth-order Butterworth bandpass at 300–3500 Hz (11,025 Hz), then
    // x[n] - 0.9*x[n-1]. The bank already applies this to its references.
    const SOS: [[f64; 5]; 4] = [
        [
            0.150497297140391,
            0.300994594280782,
            0.150497297140391,
            0.350344857770329,
            0.078445579863542,
        ],
        [1.0, 2.0, 1.0, 0.607062040493311, 0.517717026338521],
        [1.0, -2.0, 1.0, -1.679530365584260, 0.709937165646312],
        [1.0, -2.0, 1.0, -1.858918522518850, 0.887182671206708],
    ];
    let mut state = [[0.0; 2]; 4];
    let mut previous = 0.0;
    samples
        .iter()
        .map(|&sample| {
            let mut x = f64::from(sample);
            for ([b0, b1, b2, a1, a2], [d1, d2]) in SOS.into_iter().zip(&mut state) {
                let y = b0 * x + *d1;
                *d1 = b1 * x - a1 * y + *d2;
                *d2 = b2 * x - a2 * y;
                x = y;
            }
            let result = (x - emphasis * previous) as f32;
            previous = x;
            result
        })
        .collect()
}

/// Block length for the joint source test: 120 ms at the bank rate.
const JOINT_BLOCK: usize = RATE * 120 / 1000;
/// Two references that look alike cannot be told apart by this test.
const JOINT_RESEMBLANCE: f64 = 0.8;
/// Each source must explain independent detail in the mixed block.
const JOINT_CORRELATION: f64 = 0.28;
const JOINT_IMPROVEMENT: f64 = 0.05;
const JOINT_EXPLAINED: f64 = 0.3;
/// 支持块必须落在窗口结束前的这么多秒内，否则只是「以前重叠过」。
const JOINT_FRESH: f64 = 0.6;

fn dot_product(a: &[f32], b: &[f32]) -> f64 {
    a.iter()
        .zip(b)
        .map(|(x, y)| f64::from(*x) * f64::from(*y))
        .sum()
}

/// Whether both references are genuinely sounding in this window.
///
/// One source alone cannot pass: the gains are fitted once on one block, then
/// each source must keep explaining independent detail on later blocks. A
/// second reference that is really the same sound, or absent, fails here.
pub fn two_sources(
    query: &[f32],
    first: &[f32],
    second: &[f32],
    first_position: f64,
    second_position: f64,
) -> bool {
    let first_start = query.len() as isize - (first_position * RATE as f64).round() as isize;
    let second_start = query.len() as isize - (second_position * RATE as f64).round() as isize;
    let begin = first_start.max(second_start).max(0) as usize;
    let end = (query.len() as isize)
        .min(first_start + first.len() as isize)
        .min(second_start + second.len() as isize)
        .max(0) as usize;
    if end <= begin {
        return false;
    }
    let blocks = (end - begin) / JOINT_BLOCK;
    if blocks < 3 {
        return false;
    }
    let mut gains: Option<(f64, f64)> = None;
    let mut held = 0;
    let mut last = 0;
    for index in 0..blocks {
        let at = begin + index * JOINT_BLOCK;
        let query_block = &query[at..at + JOINT_BLOCK];
        let first_at = (at as isize - first_start) as usize;
        let second_at = (at as isize - second_start) as usize;
        if first_at + JOINT_BLOCK > first.len() || second_at + JOINT_BLOCK > second.len() {
            break;
        }
        let x = &first[first_at..first_at + JOINT_BLOCK];
        let y = &second[second_at..second_at + JOINT_BLOCK];
        let (xx, yy, xy, zz) = (
            dot_product(x, x),
            dot_product(y, y),
            dot_product(x, y),
            dot_product(query_block, query_block),
        );
        if xx.min(yy).min(zz) < 1e-8 || xy.abs() / (xx * yy).sqrt() > JOINT_RESEMBLANCE {
            continue;
        }
        let (zx, zy) = (dot_product(query_block, x), dot_product(query_block, y));
        let Some((g1, g2)) = gains else {
            // Fit both gains once, then never refit on later blocks.
            let det = xx * yy - xy * xy;
            if det.abs() < 1e-12 {
                return false;
            }
            let (g1, g2) = ((zx * yy - zy * xy) / det, (zy * xx - zx * xy) / det);
            // 反相参考拟合出来的增益会翻号：那说明它其实是同一声源被反相，
            // 不是独立的第二个源（上游 _joint 的 g*polarity>0 同义）。
            if g1 * zx <= 0.0 || g2 * zy <= 0.0 {
                gains = None;
                continue;
            }
            gains = Some((g1, g2));
            last = index;
            continue;
        };
        // Leave a block between the fit and each check so a steady vowel fails.
        if index <= last + 1 {
            continue;
        }
        let mut residual = 0.0;
        let mut first_only = 0.0;
        let mut second_only = 0.0;
        for i in 0..JOINT_BLOCK {
            let target = f64::from(query_block[i]);
            let error = target - g1 * f64::from(x[i]) - g2 * f64::from(y[i]);
            residual += error * error;
            let without_second = target - g2 * f64::from(y[i]);
            first_only += without_second * without_second;
            let without_first = target - g1 * f64::from(x[i]);
            second_only += without_first * without_first;
        }
        let improvement_first = (first_only - residual) / zz;
        let improvement_second = (second_only - residual) / zz;
        // Partial correlation removes the other reference before asking whether
        // this source explains any independent detail.
        let c1 = (zx - zy * xy / yy)
            / ((xx - xy * xy / yy) * (zz - zy * zy / yy))
                .max(1e-20)
                .sqrt();
        let c2 = (zy - zx * xy / xx)
            / ((yy - xy * xy / xx) * (zz - zx * zx / xx))
                .max(1e-20)
                .sqrt();
        if c1.min(c2) < JOINT_CORRELATION
            || improvement_first.min(improvement_second) < JOINT_IMPROVEMENT
            || 1.0 - residual / zz < JOINT_EXPLAINED
        {
            continue;
        }
        held += 1;
        last = index;
        let block_end = begin + (index + 1) * JOINT_BLOCK;
        let fresh = query.len().saturating_sub(block_end) <= (RATE as f64 * JOINT_FRESH) as usize;
        if held >= 2 && fresh {
            return true;
        }
    }
    false
}

#[derive(Clone, Copy, Debug)]
pub struct Verification {
    pub position: f64,
    pub score: f32,
}

/// 是否算「短参考」：与上游 `TargetOptions` 同口径，不足
/// `(minimum_overlap + 2*tolerance) = 1.40` 秒即为短参考。
pub fn short_reference(len: usize) -> bool {
    len < ((1.25 + 2.0 * 0.075) * RATE as f64).round() as usize
}

/// 一次波形尝试的全部中间量，成功与否都带着数字。
///
/// 只问「过没过」的时候，一个被拒的窗口和另一个被拒的窗口长得一样；本文件里
/// 每个门槛都可能单独拦住一个本该命中的句子（重叠不够、相关度太低、诱饵太平、
/// 短参考覆盖不足），把数字交出去才能知道是哪一道。
#[derive(Clone, Copy, Debug)]
pub struct Attempt {
    /// 参考落在这一窗里的重叠时长（秒），与它对应的门槛。
    pub overlap: f64,
    pub minimum: f64,
    /// 最佳对齐上的归一化相关度，与它对应的门槛。
    pub score: f32,
    pub correlation: f32,
    /// 背景（诱饵）均值与最终采用的诱饵比。
    pub decoy_floor: f32,
    pub decoy_ratio: f32,
    /// 参考被这一窗覆盖到的比例。
    pub coverage: f64,
    /// 对齐后把位置往前挪的那一点（秒）。
    pub lag: f64,
    pub short: bool,
    /// 相关度与诱饵比都过了；上游同口径的「这一窗说得通」。
    pub accepted: bool,
    /// 覆盖率够不够据此**确认**。上游对短参考只把结果当提名用
    /// （`can_confirm = not short or coverage >= .75`），长参考恒为真。
    pub can_confirm: bool,
}

impl Attempt {
    /// 一句话说清这条候选败在哪一步，给日志用。
    pub fn describe(&self) -> String {
        let stage = if self.overlap < self.minimum {
            "overlap"
        } else if self.score < self.correlation {
            "correlation"
        } else if self.decoy_floor > 0.0 && self.score < self.decoy_floor * self.decoy_ratio {
            "decoy"
        } else if self.short && !self.can_confirm {
            "coverage"
        } else {
            "accepted"
        };
        format!(
            "stage={stage} overlap={:.2}/{:.2}s corr={:.3}/{:.3} decoy={:.3}x{:.1}={:.3} cover={:.2} short={}",
            self.overlap,
            self.minimum,
            self.score,
            self.correlation,
            self.decoy_floor,
            self.decoy_ratio,
            self.decoy_floor * self.decoy_ratio,
            self.coverage,
            self.short
        )
    }
}

pub fn attempt(query: &[f32], reference: &[f32], position: f64) -> Option<Attempt> {
    let nominal_start = query.len() as isize - (position * RATE as f64).round() as isize;
    let r = RADIUS as isize;
    let first = (r - nominal_start).max(0) as usize;
    let last = (query.len() as isize - r - nominal_start).max(0) as usize;
    let last = last.min(reference.len());
    let span = last.checked_sub(first)?;
    // 判定「短参考」的口径照搬上游 TargetOptions：不足 (minimum_overlap +
    // 2*tolerance) 秒即为短参考（上游 minimum_overlap=1.25、tolerance=0.075，
    // 即 1.40 秒）。此前用固定的 2 秒，会把一批本可以走普通重叠的片段误当短参考。
    let seconds = reference.len() as f64 / RATE as f64;
    let short = reference.len() < ((1.25 + 2.0 * 0.075) * RATE as f64).round() as usize;
    // 短参考撑不起 1.25 秒的固定重叠，放宽到 min(1.25, max(0.30, 0.55*时长))。
    let minimum = if short {
        1.25f64.min(0.30f64.max(0.55 * seconds))
    } else {
        1.25
    };
    let correlation = if short { 0.55 } else { 0.16 };
    let decoy_ratio = if short { 4.0 } else { 2.5 };
    let overlap = span as f64 / RATE as f64;
    let coverage = span as f64 / reference.len() as f64;
    let rejected = |score: f32, decoy_floor: f32, lag: f64| Attempt {
        overlap,
        minimum,
        score,
        correlation,
        decoy_floor,
        decoy_ratio,
        coverage,
        lag,
        short,
        accepted: false,
        can_confirm: false,
    };
    if span < (minimum * RATE as f64).round() as usize {
        return Some(rejected(0.0, 0.0, 0.0));
    }
    let start = (nominal_start + first as isize) as usize;
    let segment = &reference[first..last];
    let compare = |lag: isize, stride| {
        let begin = (start as isize + lag) as usize;
        normalized(&query[begin..begin + span], segment, stride, 0)
    };
    let (best, _) = (-r..=r)
        .step_by(2)
        .map(|lag| (lag, compare(lag, 6)))
        .max_by(|a, b| a.1.total_cmp(&b.1))?;
    let (lag, score) = ((best - 2).max(-r)..=(best + 2).min(r))
        .map(|lag| (lag, compare(lag, 2)))
        .max_by(|a, b| a.1.total_cmp(&b.1))?;
    let begin = (start as isize + lag) as usize;
    let aligned = &query[begin..begin + span];
    let mut decoys = [0.23, 0.41, 0.67, 0.89].map(|seconds| {
        let shift = ((RATE as f64 * seconds).round() as usize) % span;
        normalized(aligned, segment, 2, shift)
    });
    decoys.sort_by(f32::total_cmp);
    let floor = ((decoys[1] + decoys[2]) * 0.5).max(0.015);
    let lag_seconds = lag as f64 / RATE as f64;
    let accepted = score >= correlation && score >= floor * decoy_ratio;
    // 上游对短参考另要 PCM 覆盖率才能确认；不够的短片段可以提名，不能确认。
    let can_confirm = !short || coverage >= 0.75;
    Some(Attempt {
        accepted,
        can_confirm,
        score,
        decoy_floor: floor,
        lag: lag_seconds,
        ..rejected(score, floor, lag_seconds)
    })
}

pub fn verify(query: &[f32], reference: &[f32], position: f64) -> Option<Verification> {
    let attempt = attempt(query, reference, position)?;
    (attempt.accepted && attempt.can_confirm).then_some(Verification {
        position: position - attempt.lag,
        score: attempt.score,
    })
}

/// 短参考的「前半拟合、后半独立打分」二次确认（照搬上游
/// `target_fingerprint.short_pair`）。
///
/// 先用参考的前半段在容差半径内重新拟合一次对齐；再用未被拟合消费到的后半段、
/// 在**固定**对齐上打分——这样后半段是独立证据，不会被拟合过程拉过去。返回
/// `None` 表示这条短片段不成立；`Some` 表示它拿到了两段独立 PCM 的一致支持。
#[derive(Debug, Clone, Copy)]
pub struct ShortPair {
    pub first_corr: f32,
    pub held_corr: f32,
    pub coverage: f32,
    pub evidence_age: f64,
    pub position: f64,
}

fn dot(a: &[f32], b: &[f32]) -> f64 {
    a.iter().zip(b).map(|(&x, &y)| x as f64 * y as f64).sum()
}

fn power(a: &[f32]) -> f64 {
    dot(a, a)
}

fn corr_abs(a: &[f32], b: &[f32]) -> f64 {
    dot(a, b).abs() / (power(a) * power(b)).max(1e-20).sqrt()
}

pub fn short_pair(
    query: &[f32],
    reference: &[f32],
    position: f64,
    full_position: f64,
    new_seconds: Option<f64>,
) -> Option<ShortPair> {
    let sr = RATE as f64;
    let q = filter(query);
    let reference = filter(reference);
    let n = reference.len();
    if n < 8 || q.len() <= n {
        return None;
    }
    let radius = (0.075 * sr).round() as isize;
    let nominal = q.len() as isize - (position * sr).round() as isize;
    let lo = (radius - nominal).max(0) as usize;
    let split = n / 2;
    let need = ((0.15 * sr).round() as usize).max((n + 3) / 4);
    let search_end = nominal + split as isize + radius;
    if split < lo || split - lo < need || search_end > q.len() as isize {
        return None;
    }
    let search_start = nominal + lo as isize - radius;
    if search_start < 0 {
        return None;
    }
    let train = &reference[lo..split];
    let search = &q[search_start as usize..search_end as usize];
    if search.len() < train.len() {
        return None;
    }
    let mut best = 0usize;
    let mut best_corr = 0f64;
    let train_power = power(train);
    for lag in 0..=(search.len() - train.len()) {
        let a = &search[lag..lag + train.len()];
        let corr = dot(a, train).abs() / (power(a) * train_power).max(1e-20).sqrt();
        if corr > best_corr {
            best_corr = corr;
            best = lag;
        }
    }
    let origin = nominal + best as isize - radius;
    let pos = (q.len() as isize - origin) as f64 / sr;
    if (pos - full_position).abs() > HOP as f64 / sr {
        return None;
    }
    // 被拟合消费到的那前半段，加上搜索窗口探过的 lag，都不能算进后半段。
    let mut hold = split.max((search_end - origin).max(0) as usize);
    if let Some(seconds) = new_seconds {
        let extra = q.len() as isize - (seconds * sr).round() as isize - origin;
        if extra > 0 {
            hold = hold.max(extra as usize);
        }
    }
    let stop = n.min((q.len() as isize - origin).max(0) as usize);
    if stop <= hold || stop - hold < need {
        return None;
    }
    let seen = (split - lo) + (stop - hold);
    if (seen as f64) < 0.75 * n as f64 {
        return None;
    }
    let total = power(&reference);
    let mut corrs = [0f64; 2];
    for (index, &(start, end)) in [(lo, split), (hold, stop)].iter().enumerate() {
        let begin = (origin + start as isize) as usize;
        let finish = (origin + end as isize) as usize;
        let a = &q[begin..finish];
        let b = &reference[start..end];
        let segment_power = power(b);
        if segment_power < 1e-12f64.max(0.02 * total) {
            return None;
        }
        let corr = corr_abs(a, b);
        let mut decoys = [0f64; 4];
        for (slot, seconds) in [0.23f64, 0.41, 0.67, 0.89].iter().enumerate() {
            let shift = ((sr * seconds).round() as usize) % b.len().max(1);
            decoys[slot] = f64::from(normalized(a, b, 1, shift));
        }
        decoys.sort_by(f64::total_cmp);
        let floor = 0.015f64.max((decoys[1] + decoys[2]) * 0.5);
        // 前半段是"搜索"：需 .55；后半段是固定对齐的续接（≥150ms），用新鲜
        // PCM 的门 .35。两段都要过短参考的诱饵比 ×4。
        let minimum = if index == 0 { 0.55f64 } else { 0.35f64 };
        if corr < minimum || corr < 4.0f64.max(2.5) * floor {
            return None;
        }
        corrs[index] = corr;
    }
    let max_abs = reference
        .iter()
        .fold(0f64, |peak, &x| peak.max((x as f64).abs()));
    let threshold = 0.02 * 1e-12f64.max(max_abs);
    let last_active = (hold..stop)
        .rev()
        .find(|&index| (reference[index] as f64).abs() >= threshold)?;
    let evidence_age =
        (((q.len() as isize - origin - hold as isize - last_active as isize - 1) as f64) / sr)
            .max(0.0);
    Some(ShortPair {
        first_corr: corrs[0] as f32,
        held_corr: corrs[1] as f32,
        coverage: seen as f32 / n as f32,
        evidence_age,
        position: pos,
    })
}

fn normalized(a: &[f32], b: &[f32], stride: usize, shift: usize) -> f32 {
    let mut dot = 0.0;
    let mut power_a = 0.0;
    let mut power_b = 0.0;
    let wrap = b.len() - shift;
    for i in (0..a.len()).step_by(stride) {
        let x = a[i];
        let y = b[if i < wrap { i + shift } else { i - wrap }];
        dot += x * y;
        power_a += x * x;
        power_b += y * y;
    }
    dot.abs() / (power_a * power_b).max(1e-20).sqrt()
}

#[cfg(test)]
mod tests {
    use super::{attempt, cache_admit, short_pair, two_sources, RATE};
    use std::{collections::VecDeque, sync::Arc};

    /// Broadband noise, so two seeds are uncorrelated but each is self-similar.
    fn noise(seed: u64, len: usize) -> Vec<f32> {
        let mut state = seed;
        (0..len)
            .map(|_| {
                state = state
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                ((state >> 40) as f64 / (1u64 << 24) as f64 - 0.5) as f32
            })
            .collect()
    }

    fn mix(first: &[f32], second: &[f32], a: f32, b: f32) -> Vec<f32> {
        first
            .iter()
            .zip(second)
            .map(|(x, y)| a * x + b * y)
            .collect()
    }

    #[test]
    fn a_short_reference_that_only_half_fits_is_a_lead_not_a_confirmation() {
        // 1.2 秒的参考，只有 0.70 秒落在窗内（覆盖率 0.58 < 0.75）。
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut noise = || {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            ((state >> 33) as f32) / ((u32::MAX >> 1) as f32) * 2.0 - 1.0
        };
        let reference: Vec<f32> = (0..(RATE * 12 / 10)).map(|_| noise() * 0.4).collect();
        let mut query = vec![0.0; RATE * 4];
        for (index, sample) in reference[..RATE * 70 / 100].iter().enumerate() {
            let at = RATE as usize * 35574 / 11025 + index;
            query[at] = *sample;
        }
        let position = (query.len() as f64 - (RATE as f64 * 35574.0 / 11025.0)) / RATE as f64;
        let attempt = attempt(&query, &reference, position).expect("the window overlaps");
        assert!(attempt.short, "a 1.2 s reference is a short one");
        assert!(attempt.coverage < 0.75);
        assert!(attempt.accepted, "the audio itself lines up");
        assert!(!attempt.can_confirm, "half a reference cannot confirm");
        assert_eq!(
            attempt.describe().split_whitespace().next(),
            Some("stage=coverage")
        );
        assert!(
            super::verify(&query, &reference, position).is_none(),
            "confirmation still needs the whole short reference in view"
        );
    }

    #[test]
    fn a_short_window_reports_the_overlap_it_could_not_reach() {
        // Two seconds of reference, half a second of query: the numbers have to
        // say "overlap", because that is a different failure from a poor match
        // and the only one a longer window can fix.
        let reference = noise(7, 2 * RATE as usize);
        let query = noise(7, RATE as usize / 2);
        let tried = attempt(&query, &reference, 0.0).expect("the geometry is valid");
        assert!(!tried.accepted);
        assert!(
            tried.describe().contains("stage=overlap"),
            "{}",
            tried.describe()
        );
        assert!(tried.minimum > tried.overlap);
    }

    #[test]
    fn a_reference_sitting_in_the_window_is_accepted_with_its_numbers() {
        // `position` is how far into the recording the window ends, so the
        // recording's start lands at `len - position*rate`. Two seconds of
        // reference ending at the window's end puts it at 2.0.
        let reference = noise(13, 2 * RATE as usize);
        let mut query = noise(3, 4 * RATE as usize);
        let start = 2 * RATE as usize;
        for (slot, sample) in reference.iter().enumerate() {
            if let Some(target) = query.get_mut(start + slot) {
                *target = *sample;
            }
        }
        let tried = attempt(&query, &reference, 2.0).expect("the geometry is valid");
        assert!(tried.accepted, "{}", tried.describe());
        assert!(
            tried.describe().contains("stage=accepted"),
            "{}",
            tried.describe()
        );
    }

    #[test]
    fn the_reference_cache_evicts_by_bytes_and_not_by_count() {
        // 每条 1 MiB，预算 2.5 MiB：装到第三条时必须把最老的一条挤出去。
        let one_mb = 1024 * 1024 / std::mem::size_of::<f32>();
        let budget = one_mb * 5 / 2 * std::mem::size_of::<f32>();
        let mut cache = VecDeque::new();
        let mut bytes = 0usize;
        for track in 0..3 {
            let pcm: Arc<[f32]> = vec![0.0; one_mb].into();
            cache_admit(&mut cache, &mut bytes, budget, track, pcm);
        }
        assert_eq!(cache.len(), 2, "the oldest reference is evicted");
        assert_eq!(cache.front().map(|(id, _)| *id), Some(1));
        assert!(bytes <= budget, "the cache stays inside its budget");
    }

    #[test]
    fn two_different_references_mixed_together_are_both_present() {
        let len = 17640;
        let first = noise(11, len);
        let second = noise(29, len);
        let query = mix(&first, &second, 0.7, 0.5);
        assert!(two_sources(&query, &first, &second, 1.6, 1.6));
    }

    #[test]
    fn one_reference_alone_is_not_a_second_source() {
        let len = 17640;
        let first = noise(11, len);
        let second = noise(29, len);
        // Only the first recording is audible; the second must not be claimed.
        assert!(!two_sources(&first, &first, &second, 1.6, 1.6));
    }

    #[test]
    fn the_same_reference_twice_is_never_two_sources() {
        let len = 17640;
        let first = noise(11, len);
        assert!(!two_sources(&first, &first, &first, 1.6, 1.6));
    }

    #[test]
    fn short_pair_confirms_a_reference_placed_in_the_query() {
        let n = 6000;
        let reference = noise(7, n);
        let start = 1000;
        let mut query = noise(3, 8000);
        query[start..start + n].copy_from_slice(&reference);
        let position = (8000 - start) as f64 / RATE as f64;
        let pair = short_pair(&query, &reference, position, position, None)
            .expect("an aligned short reference should confirm");
        assert!(pair.first_corr > 0.9, "first {}", pair.first_corr);
        assert!(pair.held_corr > 0.9, "held {}", pair.held_corr);
        assert!((pair.position - position).abs() < 0.03);
    }

    #[test]
    fn short_pair_rejects_an_unrelated_query() {
        let reference = noise(7, 6000);
        let other = noise(99, 8000);
        assert!(short_pair(&other, &reference, 0.63, 0.63, None).is_none());
    }
}
