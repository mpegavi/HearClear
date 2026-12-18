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
    packets: Option<File>,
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
            packets: Some(packets),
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
        let Some(packets) = self.packets.as_mut() else {
            return Ok(None);
        };
        let mut packet = vec![0; length];
        packets.seek(SeekFrom::Start(offset))?;
        packets.read_exact(&mut packet)?;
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

    /// N05: test-only bank backed by already decoded (filtered) references.
    /// `reference` checks the cache before touching packet storage, so a
    /// synthetic bank needs no proprietary packet files.
    #[cfg(test)]
    pub(crate) fn with_cached(references: Vec<(i64, Vec<f32>)>) -> Self {
        let mut cache = VecDeque::new();
        let mut cache_bytes = 0;
        for (track, pcm) in references {
            cache_admit(
                &mut cache,
                &mut cache_bytes,
                CACHE_BYTES,
                track,
                Arc::from(pcm),
            );
        }
        Self {
            entries: Vec::new(),
            packets: None,
            packet_bytes: 0,
            full_basis: Vec::new(),
            sparse_basis: Vec::new(),
            cache,
            cache_bytes,
        }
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

/// Upstream keeps two verification standards.
///
/// The retrieval path verifies with `TargetOptions` as shipped (`correlation=.16`,
/// `decoy_ratio=2.5`). Confirming a retrieved proposal uses the stricter copy
/// (`correlation=max(.55,.16)`, `decoy_ratio=max(4.,2.5)`) — a proposal is shown
/// once, so a wrong confirmation costs more than a missed one.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Standard {
    Base,
    Candidate,
}

/// `(相关度下限, 诱饵倍数下限)`。
///
/// 两个数的分工不同：相关度是绝对量，会跟着参考音频的响度、压缩、混音版本
/// 一起漂；诱饵倍数是相对量，拿同一条参考循环平移出来的假时间当分母，只问
/// 「这一个位置比这条音频自己的其它位置强多少」，不随上述任何一项漂移。
///
/// 上游用 `.55 / 4.0` 那把尺子，是因为它手上的参考就是游戏里的原始语音文件；
/// 我们手上的参考来自资源包，与游戏实际混出来的那一路不是同一份录音。现场
/// 日志里那些**肉眼看着正确**的行稳定停在 `corr=0.44~0.49`，`decoy=0.015`
/// （也就是诱饵的 30 倍以上）——绝对量被系统性地压低了一截，相对量完全健康。
/// 所以 `Candidate` 这把尺子把绝对量降到 0.35，诱饵倍数**不降**：换错人比
/// 换掉一条更糟，而诱饵检测正是「同一句话不在这个位置」的判据。
fn thresholds(standard: Standard, short: bool) -> (f64, f64) {
    match (standard, short) {
        (Standard::Base, false) => (0.16, 2.5),
        (Standard::Base, true) => (0.55, 4.0),
        (Standard::Candidate, _) => (0.35, 4.0),
    }
}

/// In-place radix-2 FFT; `values.len()` must be a power of two.
fn transform(values: &mut [(f64, f64)]) {
    let size = values.len();
    let mut reversed = 0usize;
    for index in 1..size {
        let mut bit = size >> 1;
        while reversed & bit != 0 {
            reversed ^= bit;
            bit >>= 1;
        }
        reversed |= bit;
        if index < reversed {
            values.swap(index, reversed);
        }
    }
    let mut width = 2;
    // The rotation of a stage is the same for every group, so build it once
    // per stage with the very same recurrence the inner loop used. The
    // products therefore stay bit-identical, while the serial rotation
    // chain (four multiplies per butterfly) leaves the hot loop.
    let mut rotations: Vec<(f64, f64)> = Vec::with_capacity(size / 2);
    while width <= size {
        let angle = -2.0 * std::f64::consts::PI / width as f64;
        let (sin, cos) = angle.sin_cos();
        rotations.clear();
        let mut rotation = (1.0f64, 0.0f64);
        for _ in 0..width / 2 {
            rotations.push(rotation);
            rotation = (
                rotation.0 * cos - rotation.1 * sin,
                rotation.0 * sin + rotation.1 * cos,
            );
        }
        let mut base = 0;
        while base < size {
            for (step, &(rw, ri)) in rotations.iter().enumerate() {
                let (a, b) = (values[base + step], values[base + step + width / 2]);
                let product = (rw * b.0 - ri * b.1, rw * b.1 + ri * b.0);
                values[base + step] = (a.0 + product.0, a.1 + product.1);
                values[base + step + width / 2] = (a.0 - product.0, a.1 - product.1);
            }
            base += width;
        }
        width <<= 1;
    }
}

/// Inverse of [`transform`], scaled by `1/n`.
fn inverse(values: &mut [(f64, f64)]) {
    for value in values.iter_mut() {
        value.1 = -value.1;
    }
    transform(values);
    let scale = 1.0 / values.len() as f64;
    for value in values.iter_mut() {
        *value = (value.0 * scale, -value.1 * scale);
    }
}

/// One cached forward transform of a real slice.
///
/// The police check transforms the same two buffers over and over: the query
/// window is re-checked against every candidate of a window, and a locked
/// line is re-checked against the same reference in every following window.
/// Keeping the spectra turns those repeats into a hash plus a comparison.
struct CachedSpectrum {
    size: usize,
    len: usize,
    hash: u64,
    /// The exact input, kept so a hash hit is confirmed by content.
    source: Vec<f64>,
    values: std::sync::Arc<Vec<(f64, f64)>>,
}

/// How many spectra the cache keeps. Two of them are the live ones (the query
/// window and the reference of the line being verified); the rest absorb the
/// candidate churn of a busy window.
const SPECTRUM_CACHE_LIMIT: usize = 4;

fn spectrum_cache() -> &'static std::sync::Mutex<std::collections::VecDeque<CachedSpectrum>> {
    static CACHE: std::sync::OnceLock<
        std::sync::Mutex<std::collections::VecDeque<CachedSpectrum>>,
    > = std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::VecDeque::new()))
}

fn spectrum_hash(source: &[f64]) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for value in source {
        hash ^= value.to_bits();
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash ^ source.len() as u64
}

/// The forward transform of `source`, zero-padded to `size`.
fn spectrum_for(source: &[f64], size: usize) -> std::sync::Arc<Vec<(f64, f64)>> {
    let hash = spectrum_hash(source);
    {
        let mut cache = spectrum_cache()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if let Some(index) = cache.iter().position(|entry| {
            entry.size == size
                && entry.len == source.len()
                && entry.hash == hash
                && entry.source.as_slice() == source
        }) {
            let entry = cache.remove(index).expect("the index is in the cache");
            let values = std::sync::Arc::clone(&entry.values);
            cache.push_front(entry);
            return values;
        }
    }
    let mut values = vec![(0.0f64, 0.0f64); size];
    for (slot, value) in values.iter_mut().zip(source) {
        slot.0 = *value;
    }
    transform(&mut values);
    let values = std::sync::Arc::new(values);
    let mut cache = spectrum_cache()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    cache.push_front(CachedSpectrum {
        size,
        len: source.len(),
        hash,
        source: source.to_vec(),
        values: std::sync::Arc::clone(&values),
    });
    while cache.len() > SPECTRUM_CACHE_LIMIT {
        cache.pop_back();
    }
    values
}

/// `Σ_i test[i + lag] * reference[i]` for every lag that keeps the window inside
/// `test` — upstream's `signal.correlate(test, ref, mode='valid')`.
fn correlate(test: &[f64], reference: &[f64]) -> Vec<f64> {
    if reference.is_empty() || test.len() < reference.len() {
        return Vec::new();
    }
    // A circular convolution of size `N >= test.len()` already carries the
    // exact valid-lag values. The only indices that could alias are the ones
    // the linear convolution would have placed past `test.len()`, and those
    // land outside the reference's own range, so they contribute nothing.
    // The transform can therefore be half the size of the linear one: the
    // police check runs a 3 FFT correlation per candidate and per window.
    let size = test.len().next_power_of_two();
    let test_spectrum = spectrum_for(test, size);
    let reversed: Vec<f64> = reference.iter().rev().copied().collect();
    let reference_spectrum = spectrum_for(&reversed, size);
    let mut left = vec![(0.0f64, 0.0f64); size];
    for index in 0..size {
        let (a, b) = (test_spectrum[index], reference_spectrum[index]);
        left[index] = (a.0 * b.0 - a.1 * b.1, a.0 * b.1 + a.1 * b.0);
    }
    inverse(&mut left);
    // conv(test, reverse(reference))[reference.len() - 1 + lag]
    //   = Σ_i test[i + lag] * reference[i]
    (0..=test.len() - reference.len())
        .map(|lag| left[reference.len() - 1 + lag].0)
        .collect()
}

/// `Σ test[i + lag .. i + lag + window]²` for every lag [`correlate`] covers.
fn window_energy(test: &[f64], window: usize) -> Vec<f64> {
    let mut prefix = Vec::with_capacity(test.len() + 1);
    prefix.push(0.0);
    for &value in test {
        let last = prefix.last().copied().unwrap_or(0.0);
        prefix.push(last + value * value);
    }
    (0..=test.len().saturating_sub(window))
        .map(|lag| (prefix[lag + window] - prefix[lag]).max(1e-20))
        .collect()
}

/// Median of four decoys, exactly as `np.median` averages the middle pair.
fn median4(values: [f64; 4]) -> f64 {
    let mut sorted = values;
    sorted.sort_by(f64::total_cmp);
    (sorted[1] + sorted[2]) * 0.5
}

/// `dot(a, np.roll(b, shift))`: `np.roll` wraps, so this is a circular shift.
fn rolled_dot(a: &[f64], b: &[f64], shift: usize) -> f64 {
    if b.is_empty() {
        return 0.0;
    }
    let shift = shift % b.len();
    a.iter()
        .enumerate()
        .map(|(index, &value)| value * b[(index + b.len() - shift) % b.len()])
        .sum()
}

/// One waveform attempt, in the shape upstream's `WaveformVerifier` uses.
///
/// `query` and `reference` must already have been through [`filter`]: the bank
/// stores its references filtered, and the caller filters the window once.
/// Every lag inside the tolerance radius is scored — the search is exact, not
/// subsampled, because a 75 ms radius is only 827 samples wide.
pub fn attempt(
    query: &[f32],
    reference: &[f32],
    position: f64,
    standard: Standard,
) -> Option<Attempt> {
    let rate = RATE as f64;
    let radius = RADIUS as isize;
    // Where reference sample 0 would sit in the query; negative when the
    // reference starts before the window does.
    let origin = (position * rate).round() as isize - query.len() as isize;
    let seconds = reference.len() as f64 / rate;
    // `(minimum_overlap + 2*tolerance)` — upstream marks anything shorter short.
    let short = reference.len() < ((1.25 + 2.0 * 0.075) * rate).round() as usize;
    // A short reference cannot satisfy a fixed 1.25 s overlap; a partial view may
    // nominate it, but confirmation needs whole coverage and harder numbers.
    let minimum = if short {
        1.25f64.min(0.30f64.max(0.55 * seconds))
    } else {
        1.25
    };
    let (correlation, decoy_ratio) = thresholds(standard, short);
    // Keep a tolerance radius of slack free at both ends of the overlap so the
    // search never reads past either array.
    let first = (-origin).max(0) + radius;
    let last = (query.len() as isize).min(reference.len() as isize - origin) - radius;
    let span = (last - first).max(0);
    let overlap = span as f64 / rate;
    let coverage = span as f64 / reference.len().max(1) as f64;
    let rejected = |score: f32, floor: f32, lag: f64| Attempt {
        overlap,
        minimum,
        score,
        correlation: correlation as f32,
        decoy_floor: floor,
        decoy_ratio: decoy_ratio as f32,
        coverage,
        lag,
        short,
        accepted: false,
        can_confirm: false,
    };
    if span < (minimum * rate).round() as isize {
        return Some(rejected(0.0, 0.0, 0.0));
    }
    let reference_segment: Vec<f64> = reference
        [(origin + first) as usize..(origin + last) as usize]
        .iter()
        .map(|&value| f64::from(value))
        .collect();
    let test: Vec<f64> = query[(first - radius) as usize..(last + radius) as usize]
        .iter()
        .map(|&value| f64::from(value))
        .collect();
    let numerators = correlate(&test, &reference_segment);
    if numerators.is_empty() {
        return Some(rejected(0.0, 0.0, 0.0));
    }
    let energy = window_energy(&test, reference_segment.len());
    let power = reference_segment
        .iter()
        .map(|value| value * value)
        .sum::<f64>()
        .max(1e-20);
    let mut best = 0usize;
    let mut score = 0.0f64;
    for (lag, numerator) in numerators.iter().enumerate() {
        let denominator = (energy[lag] * power).max(1e-20).sqrt();
        if (numerator / denominator).abs() > score {
            score = (numerator / denominator).abs();
            best = lag;
        }
    }
    let lag = best as isize - radius;
    let aligned: Vec<f64> = query[(first + lag) as usize..(last + lag) as usize]
        .iter()
        .map(|&value| f64::from(value))
        .collect();
    let norm = (aligned.iter().map(|v| v * v).sum::<f64>() * power)
        .max(1e-20)
        .sqrt();
    // Same source, wrong time: circular shifts of the reference are decoys.
    let decoys = [0.23f64, 0.41, 0.67, 0.89].map(|seconds| {
        (rolled_dot(
            &aligned,
            &reference_segment,
            (rate * seconds).round() as usize,
        ) / norm)
            .abs()
    });
    let floor = median4(decoys).max(0.015);
    let accepted = score >= correlation && score >= decoy_ratio * floor;
    let can_confirm = !short || coverage >= 0.75;
    Some(Attempt {
        accepted,
        can_confirm,
        score: score as f32,
        decoy_floor: floor as f32,
        lag: lag as f64 / rate,
        ..rejected(score as f32, floor as f32, lag as f64 / rate)
    })
}

/// 「过没过」的简短形式。调用方要数字时用 [`attempt`]。
#[cfg_attr(not(test), allow(dead_code))] // 测试与诊断以外的调用方只需要结论
pub fn verify(
    query: &[f32],
    reference: &[f32],
    position: f64,
    standard: Standard,
) -> Option<Verification> {
    let attempt = attempt(query, reference, position, standard)?;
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
    /// 后半段（独立证据）在固定对齐上的相关。
    pub held_corr: f32,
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
    // `query` and `reference` arrive already filtered, exactly like [`attempt`];
    // filtering twice would apply the band and the emphasis twice.
    let q = query;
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
        held_corr: corrs[1] as f32,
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
    use super::{attempt, cache_admit, filter, short_pair, two_sources, Standard, RATE};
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
        // The reference starts inside the window and runs past its end, so the
        // window holds only part of it. Its first 827 samples fall outside the
        // tolerance radius and are trimmed, exactly as upstream trims them.
        let start = RATE as usize * 315 / 100;
        let placed = (query.len() - start).min(reference.len());
        query[start..start + placed].copy_from_slice(&reference[..placed]);
        let position = (query.len() - start) as f64 / RATE as f64;
        let attempt =
            attempt(&query, &reference, position, Standard::Base).expect("the window overlaps");
        assert!(attempt.short, "a 1.2 s reference is a short one");
        assert!(attempt.coverage < 0.75);
        assert!(attempt.accepted, "the audio itself lines up");
        assert!(!attempt.can_confirm, "half a reference cannot confirm");
        assert_eq!(
            attempt.describe().split_whitespace().next(),
            Some("stage=coverage")
        );
        assert!(
            super::verify(&query, &reference, position, Standard::Base).is_none(),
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
        let tried =
            attempt(&query, &reference, 0.0, Standard::Base).expect("the geometry is valid");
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
        let tried =
            attempt(&query, &reference, 2.0, Standard::Base).expect("the geometry is valid");
        assert!(tried.accepted, "{}", tried.describe());
        assert!(
            tried.describe().contains("stage=accepted"),
            "{}",
            tried.describe()
        );
    }

    #[test]
    fn the_search_finds_a_reference_offset_inside_the_tolerance_radius() {
        let reference = noise(31, RATE as usize * 3 / 2);
        let mut query = noise(9, 4 * RATE as usize);
        let start = 2 * RATE as usize;
        let shift = 300usize;
        query[start + shift..start + shift + reference.len()].copy_from_slice(&reference);
        // The retrieval believed the recording started 300 samples earlier.
        let tried =
            attempt(&query, &reference, 2.0, Standard::Base).expect("the geometry is valid");
        assert!(tried.accepted, "{}", tried.describe());
        assert!(
            (tried.lag - shift as f64 / RATE as f64).abs() < 2.0 / RATE as f64,
            "lag {} should be the {} samples the audio really moved",
            tried.lag,
            shift
        );
    }

    #[test]
    fn the_candidate_standard_asks_for_more_than_the_search_does() {
        // Half the energy is the reference and half is unrelated: enough for the
        // retrieval standard, not enough for a confirmation that goes on screen.
        let reference = noise(17, 2 * RATE as usize);
        let mut query = noise(5, 4 * RATE as usize);
        let start = 2 * RATE as usize;
        // 三成参考 + 一成噪声：相关度落在 Base（0.16）与 Candidate（0.35）之间。
        let mixed = mix(&reference, &noise(23, reference.len()), 0.3, 1.0);
        query[start..start + reference.len()].copy_from_slice(&mixed);
        let position = (query.len() - start) as f64 / RATE as f64;
        let base =
            attempt(&query, &reference, position, Standard::Base).expect("the geometry is valid");
        let candidate = attempt(&query, &reference, position, Standard::Candidate)
            .expect("the geometry is valid");
        assert!(
            (0.16..0.35).contains(&base.score),
            "the mixed window should land in the gap: {}",
            base.describe()
        );
        assert!(base.accepted, "{}", base.describe());
        assert!(!candidate.accepted, "{}", candidate.describe());
        assert_eq!(
            candidate.describe().split_whitespace().next(),
            Some("stage=correlation")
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
        let pair = short_pair(
            &filter(&query),
            &filter(&reference),
            position,
            position,
            None,
        )
        .expect("an aligned short reference should confirm");
        assert!(pair.held_corr > 0.9, "held {}", pair.held_corr);
        assert!(pair.evidence_age >= 0.0);
        assert!((pair.position - position).abs() < 0.03);
    }

    use super::correlate;

    /// 波形复核的相关值必须就是逐点乘积和。相关变换用了比线性卷积更小的
    /// 长度（循环卷积），这条测试把它和直接求和逐个对齐位置比一遍。
    #[test]
    fn the_correlation_matches_a_direct_dot_product() {
        let test = noise(31, 1500);
        let reference = noise(47, 900);
        let test: Vec<f64> = test.iter().map(|v| f64::from(*v)).collect();
        let reference: Vec<f64> = reference.iter().map(|v| f64::from(*v)).collect();
        let numerators = correlate(&test, &reference);
        assert_eq!(numerators.len(), test.len() - reference.len() + 1);
        for (lag, value) in numerators.iter().enumerate() {
            let direct: f64 = (0..reference.len())
                .map(|index| test[lag + index] * reference[index])
                .sum();
            assert!(
                (value - direct).abs() <= 1e-9 * direct.abs().max(1.0),
                "lag {lag}: {value} vs {direct}"
            );
        }
    }

    /// 频谱缓存只按内容取用：同一份输入必须给出同一份结果，换一份就必须换。
    #[test]
    fn the_spectrum_cache_never_serves_another_input() {
        let first = noise(5, 1200);
        let second = noise(6, 1200);
        let first: Vec<f64> = first.iter().map(|v| f64::from(*v)).collect();
        let second: Vec<f64> = second.iter().map(|v| f64::from(*v)).collect();
        let reference: Vec<f64> = noise(9, 700).iter().map(|v| f64::from(*v)).collect();
        let once = correlate(&first, &reference);
        let again = correlate(&first, &reference);
        let other = correlate(&second, &reference);
        assert_eq!(once, again, "the cached spectrum changed the answer");
        assert_ne!(once, other, "two different inputs shared a spectrum");
    }

    #[test]
    fn short_pair_rejects_an_unrelated_query() {
        let reference = noise(7, 6000);
        let other = noise(99, 8000);
        assert!(short_pair(&filter(&other), &filter(&reference), 0.63, 0.63, None).is_none());
    }
}

#[cfg(test)]
mod upstream_probe {
    use super::{Bank, RATE};
    use crate::radio::{Channel, Radio};
    use std::path::PathBuf;

    /// 打包阶段建好的会话索引，能不能真的替会话层投票。
    ///
    /// 上游包里**没有** `stream-index.bin`（那是我们自己 `hearclear-index`
    /// 的产物，见 `builder::build_pack_stream_index`），所以这个探针只在
    /// 索引已经建过之后才有意义：它断言查表命中（`session_rows > 0`）并且
    /// 会话层因此提名出了候选（`session_nominated > 0`）。索引只覆盖前 N 条
    /// 录音时，挑的参考也必须落在 N 之内——这里按 id 升序取第 50 条。
    #[test]
    fn the_packed_index_votes_for_the_line_it_was_built_from() {
        let Ok(root) = std::env::var("HEARCLEAR_UPSTREAM_POLICE") else {
            return;
        };
        let root = PathBuf::from(root);
        let library = crate::library::Library::open(&root, "zh-Hans", Channel::Police)
            .expect("the pack opens");
        let Some(index) = library.stream_index() else {
            println!("PROBE no stream-index.bin in this pack; nothing to vote with");
            return;
        };
        println!(
            "PROBE index {} tracks, {} rows",
            index.tracks(),
            index.rows()
        );
        let mut ids: Vec<(i64, f64)> = library
            .tracks
            .iter()
            .filter(|(_, info)| info.duration > 2.0)
            .map(|(&track, info)| (track, info.duration))
            .collect();
        ids.sort_unstable_by_key(|&(track, _)| track);
        let Some(&(track, duration)) = ids.get(50) else {
            return;
        };
        let path = library.waveform_path.clone().expect("a waveform bank");
        let (id, revision, signature) = library.waveform_binding().expect("a binding");
        let mut bank = Bank::open(&path, &id, &revision, &signature).expect("the bank opens");
        let pcm = bank
            .reference(track, duration)
            .expect("a reference decodes")
            .expect("the track has a reference");
        // 先直接查表：参考自己的哈希必须能在索引里指回这条录音，否则两侧坐标
        // 就不是同一套，后面的「没提名」只是它的后果。
        let mut extractor = crate::stream_extract::Extractor::new();
        let mut hashes: Vec<u32> = Vec::new();
        extractor.push(&pcm, |print| hashes.push(print.hash));
        let mut rows: Vec<(i64, i64)> = Vec::new();
        let mut hits = 0;
        for hash in &hashes {
            index.lookup(*hash, &mut rows);
            if rows.iter().any(|&(found, _)| found == track) {
                hits += 1;
            }
        }
        println!(
            "PROBE {} hashes, {hits} point back at track {track}",
            hashes.len()
        );
        assert!(hits > 0, "打包索引里查不到这条录音自己的哈希");

        let radio = Radio::open_channel(&root, "zh-Hans", Channel::Police).expect("the lane opens");
        let mut stream = radio.stream(RATE as u32).expect("a stream");
        let mut end = 0.0;
        for chunk in pcm.chunks(4096) {
            end += chunk.len() as f64 / RATE as f64;
            stream.push_views(&[chunk], end).expect("a push");
        }
        // 参考本身很短，攒不满 warmup + 一个查询窗；补静音把时间推过去，
        // 让播放线程走到那一次 `probe_with_discovery`。
        let mut pad = 0usize;
        while end < 8.0 {
            let chunk = vec![0.0f32; 4096];
            pad += 1;
            end += chunk.len() as f64 / RATE as f64;
            stream.push_views(&[&chunk], end).expect("a push");
        }
        println!("PROBE fed {pad} silent chunks to reach {end:.1}s");
        let report = stream.take_diagnostics();
        println!("PROBE {report}");
        assert!(
            report.contains("session nominated"),
            "诊断行里没有会话计数：{report}"
        );
        let nominated = report
            .split("session nominated ")
            .nth(1)
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(0);
        assert!(nominated > 0, "会话层没提名出候选：{report}");
    }

    /// 把一个上游警频包跑一遍整库扫描，并给这次扫描定一个预算。
    ///
    /// 上游包里**没有原始音频**（只有 DCT/谱压缩参考与倒排表），所以这里
    /// 喂进去的解码参考并不是现场声音：它提名不出正确的录音是意料之中的
    /// （峰值哈希与倒排不同源）。这个探针要回答的是另一个问题——
    /// **上游规模下，我们的一次整库扫描要花多久**：上游包有上百万条录音，
    /// 扫描慢了就会被 `trim` 裁掉，裁掉的窗就是「警频那句话没上屏」。
    ///
    /// 指向包根目录才跑：`HEARCLEAR_UPSTREAM_POLICE`。
    #[test]
    fn an_upstream_package_searches_within_budget() {
        let Ok(root) = std::env::var("HEARCLEAR_UPSTREAM_POLICE") else {
            return;
        };
        let root = PathBuf::from(root);
        let library = crate::library::Library::open(&root, "zh-Hans", Channel::Police)
            .expect("the pack opens");
        let path = library
            .waveform_path
            .clone()
            .expect("the upstream pack carries a waveform bank");
        let (id, revision, signature) = library.waveform_binding().expect("a binding");
        let mut bank = Bank::open(&path, &id, &revision, &signature)
            .expect("the upstream waveform bank opens");
        // 挑哪条决定测量噪声：默认取最小的那条（id 稳定，便于两次运行对比），
        // 需要指定时用 `HEARCLEAR_PROBE_TRACK`。
        let pinned = std::env::var("HEARCLEAR_PROBE_TRACK")
            .ok()
            .and_then(|value| value.parse::<i64>().ok());
        let picked = match pinned {
            Some(track) => library
                .tracks
                .get(&track)
                .map(|info| (track, info.duration)),
            None => library
                .tracks
                .iter()
                // 太短的话 warmup + 一个查询窗（1.5 + 2.35 s）根本放不下，
                // 探针会一次查询都走不到；太长又白等。取 6–20 s 里 id 最小的一条。
                .filter(|(_, info)| (6.0..=20.0).contains(&info.duration))
                .map(|(&track, info)| (track, info.duration))
                .min_by_key(|(track, _)| *track),
        };
        let (track, duration) = picked.expect("a track with a reference");
        let pcm = bank
            .reference(track, duration)
            .expect("a reference decodes")
            .expect("the track has a reference");
        // 再挑一条**不同**的录音当作下一句。第一句被认住之后播放线程会一直
        // 续跟，不会把任何窗交给搜索线程；换一句它续不上，才会真的派活——
        // 这一步就是让「整库扫描」必然发生，探针只负责量它多久。
        let second = library
            .tracks
            .iter()
            .filter(|(&other, info)| other != track && (6.0..=20.0).contains(&info.duration))
            .map(|(&other, info)| (other, info.duration))
            .min_by_key(|(other, _)| *other)
            .expect("a second track with a reference");
        let peak = pcm.iter().fold(0.0_f32, |m, v| m.max(v.abs()));
        assert!(
            peak > 0.01,
            "the upstream reference decodes to audio, not silence: peak {peak}"
        );

        println!(
            "PROBE fed track {track} id {}",
            library
                .tracks
                .get(&track)
                .map(|info| info.id.clone())
                .unwrap_or_default()
        );
        let radio = Radio::open_channel(&root, "zh-Hans", Channel::Police).expect("the lane opens");
        let mut stream = radio.stream(RATE as u32).expect("a stream");
        let mut end = 0.0;
        for chunk in pcm.chunks(4096) {
            end += chunk.len() as f64 / RATE as f64;
            stream.push_views(&[chunk], end).expect("a push");
            // 实时喂：快一百倍回放会把每一份搜索结果都变成过期结果。
            std::thread::sleep(std::time::Duration::from_secs_f64(
                chunk.len() as f64 / RATE as f64,
            ));
        }

        // 搜索在它自己的线程里跑，扫完要有人来取。持续喂静音把时间推下去，
        // 播放线程才会一轮一轮地去问。
        let next = bank
            .reference(second.0, second.1)
            .expect("the second reference decodes")
            .expect("the second track has a reference");
        println!("PROBE then fed track {} id {}", second.0, {
            library
                .tracks
                .get(&second.0)
                .map(|info| info.id.clone())
                .unwrap_or_default()
        });
        for chunk in next.chunks(4096) {
            end += chunk.len() as f64 / RATE as f64;
            stream.push_views(&[chunk], end).expect("a push");
            std::thread::sleep(std::time::Duration::from_secs_f64(
                chunk.len() as f64 / RATE as f64,
            ));
        }
        let quiet = vec![0.0_f32; 4096];
        let mut diagnostics = String::new();
        let mut windows = 0u64;
        let mut search_micros = 0u64;
        for _ in 0..160 {
            end += quiet.len() as f64 / RATE as f64;
            stream.push_views(&[&quiet], end).expect("a push");
            std::thread::sleep(std::time::Duration::from_secs_f64(
                quiet.len() as f64 / RATE as f64,
            ));
            let report = stream.take_diagnostics();
            if report.trim().is_empty() {
                continue;
            }
            diagnostics.push_str(&report);
            windows = number_after(&report, "search windows ").unwrap_or(windows);
            search_micros =
                number_after(&report, "search_ms last ").unwrap_or(search_micros) * 1000;
            if windows >= 1 {
                break;
            }
        }
        println!("diagnostics: {diagnostics}");
        assert!(
            windows >= 1,
            "the search thread never finished a sweep: {diagnostics}"
        );
        // 上游包有上百万条录音；一次整库扫描超过三秒就说明又被裁了。
        assert!(
            search_micros <= 3_000_000,
            "a full-library sweep took {} ms",
            search_micros / 1000
        );
    }

    /// 报告里 `name N` 后面那个数。
    fn number_after(report: &str, name: &str) -> Option<u64> {
        report
            .split(name)
            .skip(1)
            .next()
            .and_then(|tail| tail.split_whitespace().next())
            .and_then(|value| value.parse().ok())
    }
}
