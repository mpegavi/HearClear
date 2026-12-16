//! Short police lines: binary spectrum check after DCT has already missed.
//!
//! This is not a search. It only scores the nominated offset and a new tail.

use crate::{fingerprint::Analyzer, library::read_json, Result};
use flate2::read::ZlibDecoder;
#[cfg(test)]
use flate2::{write::ZlibEncoder, Compression};
use serde::Deserialize;
#[cfg(test)]
use std::io::Write;
use std::{
    collections::VecDeque,
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
    sync::{Arc, OnceLock},
};

pub const RATE: usize = 11025;
pub const SHORT_SECONDS: f64 = 2.0;
const WIDTH: usize = 176;
const HOP: usize = 220;
const GRID: usize = 22;
const BANDS: usize = 17;
const FFT: usize = 512;
const STRIDE: usize = HOP / GRID;
const GUARD: usize = 12;
const HEADER: usize = 9;
const TOLERANCE: f64 = 0.075;
const MINIMUM_OVERLAP: f64 = 1.25;

pub struct Spectrum {
    samples: usize,
    shape: Vec<[f64; 16]>,
    motion: Vec<[f64; 16]>,
    active: Vec<bool>,
}

pub struct Hit {
    pub position: f64,
    pub evidence_age: f64,
}

struct Weights {
    window: [f64; WIDTH],
    bands: [[f64; BANDS]; FFT / 2 + 1],
}

fn weights() -> &'static Weights {
    static WEIGHTS: OnceLock<Weights> = OnceLock::new();
    WEIGHTS.get_or_init(|| {
        let window = std::array::from_fn(|index| {
            0.5 - 0.5 * (std::f64::consts::TAU * (index + 1) as f64 / (WIDTH + 1) as f64).cos()
        });
        let low = (300.0_f64 / 650.0).asinh();
        let high = (3500.0_f64 / 650.0).asinh();
        let centers: [f64; BANDS] = std::array::from_fn(|index| {
            650.0 * (low + (high - low) * index as f64 / (BANDS - 1) as f64).sinh()
        });
        let minimum = 0.95 * RATE as f64 / WIDTH as f64;
        let left: [f64; BANDS] = std::array::from_fn(|index| {
            let gap = if index == 0 {
                centers[0] - 300.0
            } else {
                centers[index] - centers[index - 1]
            };
            gap.max(minimum)
        });
        let right: [f64; BANDS] = std::array::from_fn(|index| {
            let gap = if index + 1 == BANDS {
                3500.0 - centers[index]
            } else {
                centers[index + 1] - centers[index]
            };
            gap.max(minimum)
        });
        let mut bands = [[0.0; BANDS]; FFT / 2 + 1];
        for (bin, row) in bands.iter_mut().enumerate() {
            let freq = bin as f64 * RATE as f64 / FFT as f64;
            if !(220.0..=3800.0).contains(&freq) {
                continue;
            }
            for band in 0..BANDS {
                let delta = freq - centers[band];
                let width = if delta < 0.0 { left[band] } else { right[band] };
                row[band] = (1.0 - delta.abs() / width).max(0.0);
            }
        }
        for band in 0..BANDS {
            let sum: f64 = bands.iter().map(|row| row[band]).sum();
            let scale = 1.0 / sum.max(1e-9);
            for row in &mut bands {
                row[band] *= scale;
            }
        }
        Weights { window, bands }
    })
}

fn frames(analyzer: &Analyzer, samples: &[f32], step: usize) -> (Vec<[f64; BANDS]>, Vec<f64>) {
    if samples.len() < WIDTH {
        return (Vec::new(), Vec::new());
    }
    let prepared = weights();
    let mut levels = Vec::new();
    let mut energy = Vec::new();
    let mut start = 0;
    while start + WIDTH <= samples.len() {
        let mut input = [0.0; FFT];
        for (index, sample) in samples[start..start + WIDTH].iter().enumerate() {
            input[index] = f64::from(*sample) * prepared.window[index];
        }
        let power = analyzer.power(&input);
        let mut bands = [0.0; BANDS];
        for (bin, magnitude) in power.iter().enumerate() {
            for band in 0..BANDS {
                bands[band] += magnitude * prepared.bands[bin][band];
            }
        }
        energy.push(bands.iter().sum());
        levels.push(bands);
        start += step;
    }
    for row in &mut levels {
        let row_peak = row.iter().copied().fold(0.0, f64::max).max(1e-19);
        for value in row {
            *value = (10.0 * (*value).max(1e-19).log10() - 10.0 * row_peak.log10()).max(-44.0);
        }
    }
    (levels, energy)
}

fn difference(levels: &[[f64; BANDS]]) -> Vec<[f64; 16]> {
    levels
        .iter()
        .map(|row| std::array::from_fn(|band| row[band + 1] - row[band]))
        .collect()
}

fn temporal(values: &[[f64; 16]], step: usize) -> Vec<[f64; 16]> {
    let mut out = vec![[0.0; 16]; values.len()];
    for index in step..values.len() {
        for band in 0..16 {
            out[index][band] = values[index][band] - values[index - step][band];
        }
    }
    out
}

/// 把布尔掩码收成字节。只有测试里生成模板时才走这条路，游戏里只解码现成的包。
#[cfg(test)]
fn pack_bits(bits: &[bool]) -> Vec<u8> {
    let mut bytes = vec![0; bits.len().div_ceil(8)];
    for (index, bit) in bits.iter().enumerate() {
        if *bit {
            bytes[index / 8] |= 1 << (index % 8);
        }
    }
    bytes
}

fn unpack_bits(bytes: &[u8], count: usize) -> Vec<bool> {
    (0..count)
        .map(|index| {
            bytes
                .get(index / 8)
                .is_some_and(|byte| byte & (1 << (index % 8)) != 0)
        })
        .collect()
}

/// 把一段短样本收成测试用的频谱包。安装包里的模板是现成的，运行时只解码。
#[cfg(test)]
pub fn encode(samples: &[f32]) -> Result<Vec<u8>> {
    if samples.is_empty()
        || samples.len() > 3 * RATE
        || samples.iter().any(|sample| !sample.is_finite())
    {
        return Err("Invalid source for short spectral template".into());
    }
    let (levels, energy) = frames(&Analyzer::new(), samples, HOP);
    let loudest = energy.iter().copied().fold(0.0, f64::max).max(1e-19);
    let active: Vec<bool> = energy
        .iter()
        .map(|value| *value >= 1e-4 * loudest)
        .collect();
    let shape = difference(&levels);
    let motion = temporal(&shape, 1);
    let mut payload = pack_bits(&active);
    for frame in 0..shape.len() {
        let mut row = [false; 32];
        for band in 0..16 {
            row[band] = shape[frame][band] >= 0.0;
            row[16 + band] = motion[frame][band] >= 0.0;
        }
        payload.extend(pack_bits(&row));
    }
    let mut header = Vec::with_capacity(HEADER);
    header.extend(b"SPF1");
    header.extend((samples.len() as u32).to_le_bytes());
    header.push(2);
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::new(6));
    encoder.write_all(&payload)?;
    header.extend(encoder.finish()?);
    Ok(header)
}

pub fn decode(packet: &[u8]) -> Result<Spectrum> {
    if packet.len() < HEADER {
        return Err("Truncated spectral template".into());
    }
    if &packet[..4] != b"SPF1" || packet[8] != 2 {
        return Err("Invalid spectral template header".into());
    }
    let samples = u32::from_le_bytes(packet[4..8].try_into()?) as usize;
    if samples == 0 || samples > 3 * RATE {
        return Err("Invalid spectral template header".into());
    }
    let frames = if samples < WIDTH {
        0
    } else {
        1 + (samples - WIDTH) / HOP
    };
    let mask = frames.div_ceil(8);
    let expected = mask + 4 * frames;
    let mut inflater = ZlibDecoder::new(&packet[HEADER..]);
    let mut payload = Vec::new();
    (&mut inflater)
        .take(expected as u64 + 1)
        .read_to_end(&mut payload)?;
    if payload.len() != expected || inflater.total_in() != (packet.len() - HEADER) as u64 {
        return Err("Invalid spectral template payload length".into());
    }
    let active = unpack_bits(&payload[..mask], frames);
    let mut shape = Vec::with_capacity(frames);
    let mut motion = Vec::with_capacity(frames);
    for frame in 0..frames {
        let bytes = &payload[mask + frame * 4..mask + (frame + 1) * 4];
        let bits = unpack_bits(bytes, 32);
        shape.push(std::array::from_fn(
            |band| if bits[band] { 1.0 } else { -1.0 },
        ));
        motion.push(std::array::from_fn(|band| {
            if bits[16 + band] {
                1.0
            } else {
                -1.0
            }
        }));
    }
    Ok(Spectrum {
        samples,
        shape,
        motion,
        active,
    })
}

fn rounded(value: f64) -> i64 {
    let down = value.floor();
    let fraction = value - down;
    if (fraction - 0.5).abs() <= 1e-9 {
        let base = down as i64;
        if base.rem_euclid(2) == 0 {
            base
        } else {
            base + 1
        }
    } else if fraction > 0.5 {
        down as i64 + 1
    } else {
        down as i64
    }
}

fn cosine(query: &[[f64; 16]], reference: &[[f64; 16]]) -> f64 {
    let mut dot = 0.0;
    let mut left = 0.0;
    let mut right = 0.0;
    for (one, other) in query.iter().zip(reference) {
        for band in 0..16 {
            dot += one[band] * other[band];
            left += one[band] * one[band];
            right += other[band] * other[band];
        }
    }
    dot / (left * right).max(1e-10).sqrt()
}

fn centered(rows: &[[f64; 16]]) -> Vec<[f64; 16]> {
    let mut mean = [0.0; 16];
    if rows.is_empty() {
        return Vec::new();
    }
    for row in rows {
        for band in 0..16 {
            mean[band] += row[band];
        }
    }
    for value in &mut mean {
        *value /= rows.len() as f64;
    }
    rows.iter()
        .map(|row| std::array::from_fn(|band| row[band] - mean[band]))
        .collect()
}

fn score(
    qshape: &[[f64; 16]],
    qmotion: &[[f64; 16]],
    rshape: &[[f64; 16]],
    rmotion: &[[f64; 16]],
) -> f64 {
    0.22 * cosine(qshape, rshape)
        + 0.53 * cosine(&centered(qshape), &centered(rshape))
        + 0.25 * cosine(qmotion, rmotion)
}

fn gather(frames: &[[f64; 16]], indexes: &[usize]) -> Vec<[f64; 16]> {
    indexes.iter().map(|&index| frames[index]).collect()
}

fn quantile75(values: &mut [f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    values.sort_by(|left, right| left.total_cmp(right));
    let position = 0.75 * (values.len() - 1) as f64;
    let low = position.floor() as usize;
    let high = position.ceil() as usize;
    let fraction = position - low as f64;
    values[low] * (1.0 - fraction) + values[high] * fraction
}

pub fn verify(
    analyzer: &Analyzer,
    samples: &[f32],
    reference: &Spectrum,
    position: f64,
    age: f64,
) -> Option<Hit> {
    let n = samples.len() as i64;
    let radius = rounded(TOLERANCE * RATE as f64);
    let origin = rounded(position * RATE as f64) - n;
    let first = origin.max(0) + radius;
    let last = (n + origin).min(reference.samples as i64) - radius;
    let span = last - first;
    let short =
        (reference.samples as i64) < rounded((MINIMUM_OVERLAP + 2.0 * TOLERANCE) * RATE as f64);
    let minimum = if short {
        MINIMUM_OVERLAP.min((0.55 * reference.samples as f64 / RATE as f64).max(0.3))
    } else {
        MINIMUM_OVERLAP
    };
    let coverage = if reference.samples == 0 {
        0.0
    } else {
        span as f64 / reference.samples as f64
    };
    if span < rounded(minimum * RATE as f64) || (short && coverage < 0.75) {
        return None;
    }
    let frame_count = reference.active.len();
    let eligible = |row: usize| {
        let start = row as i64 * HOP as i64;
        start >= first && start + WIDTH as i64 <= last
    };
    let used: Vec<usize> = (0..frame_count)
        .filter(|&row| eligible(row) && reference.active[row])
        .collect();
    if used.len() < 8.max(rounded(0.16 * RATE as f64 / HOP as f64) as usize) {
        return None;
    }
    let (levels, power) = frames(analyzer, samples, GRID);
    let contrast = difference(&levels);
    let shape: Vec<[f64; 16]> = contrast
        .iter()
        .map(|row| std::array::from_fn(|band| (row[band] / 5.0).clamp(-1.0, 1.0)))
        .collect();
    let motion: Vec<[f64; 16]> = temporal(&contrast, STRIDE)
        .iter()
        .map(|row| std::array::from_fn(|band| (row[band] / 6.0).clamp(-1.0, 1.0)))
        .collect();
    let center = rounded(-origin as f64 / GRID as f64);
    let reach = radius / GRID as i64;
    let mut shifts = Vec::new();
    let mut indexes = Vec::new();
    for shift in center - reach..=center + reach {
        let row_index: Vec<i64> = used
            .iter()
            .map(|&row| shift + row as i64 * STRIDE as i64)
            .collect();
        if row_index
            .iter()
            .all(|&index| index >= 0 && (index as usize) < shape.len())
        {
            shifts.push(shift);
            indexes.push(
                row_index
                    .into_iter()
                    .map(|index| index as usize)
                    .collect::<Vec<_>>(),
            );
        }
    }
    if shifts.is_empty() {
        return None;
    }
    let reference_shape = gather(&reference.shape, &used);
    let reference_motion = gather(&reference.motion, &used);
    let scores: Vec<f64> = indexes
        .iter()
        .map(|index| {
            score(
                &gather(&shape, index),
                &gather(&motion, index),
                &reference_shape,
                &reference_motion,
            )
        })
        .collect();
    let best = scores
        .iter()
        .enumerate()
        .max_by(|left, right| left.1.total_cmp(right.1))?
        .0;
    let matched = scores[best];
    let shift = shifts[best];
    let aligned = (n as f64 - shift as f64 * GRID as f64) / RATE as f64;
    if (aligned - position).abs() > 0.025 {
        return None;
    }
    let all_index: Vec<i64> = (0..frame_count)
        .map(|row| shift + row as i64 * STRIDE as i64)
        .collect();
    let pool: Vec<usize> = (0..frame_count)
        .filter(|&row| {
            eligible(row) && all_index[row] >= 0 && (all_index[row] as usize) < shape.len()
        })
        .collect();
    if pool.is_empty() {
        return None;
    }
    let base: Vec<usize> = pool.iter().map(|&row| all_index[row] as usize).collect();
    let mut used_at = Vec::with_capacity(used.len());
    for row in &used {
        let Ok(index) = pool.binary_search(row) else {
            return None;
        };
        used_at.push(index);
    }
    let mut decoys = Vec::new();
    for seconds in [0.17, 0.29, 0.41, 0.57, 0.73, 0.89] {
        let offset = rounded(RATE as f64 * seconds / HOP as f64);
        let picked: Vec<usize> = used_at
            .iter()
            .map(|&at| base[(at as i64 + offset).rem_euclid(base.len() as i64) as usize])
            .collect();
        decoys.push(score(
            &gather(&shape, &picked),
            &gather(&motion, &picked),
            &reference_shape,
            &reference_motion,
        ));
    }
    let floor = quantile75(&mut decoys).max(0.0);
    let apart = rounded(0.055 * RATE as f64) as u64;
    let rival = scores
        .iter()
        .zip(&shifts)
        .filter(|(_, other)| other.abs_diff(shift) * GRID as u64 >= apart)
        .map(|(value, _)| *value)
        .fold(0.0_f64, f64::max)
        .max(0.0);
    if matched - 0.65 * floor - 0.20 * rival < 0.235 {
        return None;
    }

    // Q04: age 0 means a fresh candidate observed in the current window, not
    // an empty fresh tail. Carried candidates pass their real age; both go
    // through the same bounded fresh-tail check (at most 0.35 s).
    let fresh_age = if age.is_finite() && age > 0.0 {
        age
    } else {
        n as f64 / RATE as f64
    };
    let boundary = (n - rounded(fresh_age.min(0.35) * RATE as f64)).max(0);
    let fresh: Vec<usize> = (0..frame_count)
        .filter(|&row| {
            let sample = all_index[row] * GRID as i64;
            reference.active[row]
                && sample >= boundary + GUARD as i64
                && sample + WIDTH as i64 <= n - GUARD as i64
        })
        .collect();
    let fresh_index: Vec<usize> = fresh.iter().map(|&row| all_index[row] as usize).collect();
    let overlap =
        n.min(reference.samples as i64 + shift * GRID as i64) - boundary.max(shift * GRID as i64);
    if overlap < rounded(0.08 * RATE as f64)
        || fresh.len() < 3
        || !fresh_index
            .iter()
            .any(|&index| power.get(index).is_some_and(|value| *value > 1e-15))
    {
        return None;
    }
    let adjacent: Vec<bool> = fresh
        .iter()
        .map(|&row| fresh.binary_search(&(row.wrapping_sub(1))).is_ok())
        .collect();
    let tail = |rows: &[usize], query: &[usize]| -> f64 {
        let shape_score = cosine(&gather(&shape, query), &gather(&reference.shape, rows));
        if !adjacent.iter().any(|flag| *flag) {
            return shape_score;
        }
        let motion_query = gather(
            &motion,
            &query
                .iter()
                .enumerate()
                .filter(|(index, _)| adjacent[*index])
                .map(|(_, value)| *value)
                .collect::<Vec<_>>(),
        );
        let motion_reference = gather(
            &reference.motion,
            &rows
                .iter()
                .enumerate()
                .filter(|(index, _)| adjacent[*index])
                .map(|(_, value)| *value)
                .collect::<Vec<_>>(),
        );
        0.70 * shape_score + 0.30 * cosine(&motion_query, &motion_reference)
    };
    let correlation = tail(&fresh, &fresh_index);
    let mut floors = Vec::new();
    for seconds in [-0.81, -0.51, -0.25, -0.13, 0.13, 0.25, 0.51, 0.81] {
        let delta = rounded(seconds * RATE as f64 / HOP as f64) as isize;
        let shifted: Vec<usize> = fresh
            .iter()
            .map(|&row| row.wrapping_add_signed(delta))
            .collect();
        if shifted.first().is_some_and(|row| *row < frame_count)
            && shifted.last().is_some_and(|row| *row < frame_count)
            && shifted.iter().all(|&row| reference.active[row])
        {
            floors.push(tail(&shifted, &fresh_index));
        }
    }
    let tail_floor = if floors.is_empty() {
        0.0
    } else {
        quantile75(&mut floors).max(0.0)
    };
    if correlation - 0.70 * tail_floor < 0.225 {
        return None;
    }
    let last = *fresh_index.last()? as i64;
    Some(Hit {
        position: aligned,
        evidence_age: (n - (last * GRID as i64 + WIDTH as i64)).max(0) as f64 / RATE as f64,
    })
}

pub struct Bank {
    entries: Vec<(u32, u32, u32)>,
    packets: Option<File>,
    packet_bytes: u64,
    cache: VecDeque<(i64, Arc<Spectrum>)>,
}

impl Bank {
    pub fn open(
        path: &Path,
        resource_id: &str,
        revision: &str,
        fingerprint: &str,
        short_tracks: &[u32],
    ) -> Result<Self> {
        let manifest: Manifest = read_json(path)?;
        if manifest.format != "police-short-binary-spectrum-v1"
            || manifest.rate != RATE
            || manifest.resource_id != resource_id
            || manifest.audio_revision != revision
            || crate::library::signature_values(&manifest.fingerprint)?
                != crate::library::signature_values(fingerprint)?
            || manifest.tracks != short_tracks.len()
        {
            return Err("Spectral templates differ from the police database".into());
        }
        let stem = path
            .file_name()
            .and_then(|value| value.to_str())
            .and_then(|name| name.strip_suffix("templates.json"))
            .filter(|prefix| prefix.ends_with('.'))
            .ok_or("Expected a *.templates.json spectral bank")?;
        let entries = read_entries(
            &path.with_file_name(format!("{stem}entries.npy")),
            short_tracks,
        )?;
        let packets = File::open(path.with_file_name(format!("{stem}packets.bin")))?;
        if packets.metadata()?.len() != manifest.packet_bytes {
            return Err("Incomplete spectral packets".into());
        }
        let mut end = 0u64;
        for &(track, offset, bytes) in &entries {
            if u64::from(bytes) < HEADER as u64 || u64::from(offset) != end {
                return Err(format!("Invalid spectral template offset for track {track}").into());
            }
            end += u64::from(bytes);
        }
        if end != manifest.packet_bytes {
            return Err("Spectral template offsets do not cover the packet file".into());
        }
        Ok(Self {
            entries,
            packets: Some(packets),
            packet_bytes: manifest.packet_bytes,
            cache: VecDeque::new(),
        })
    }

    pub fn get(&mut self, track: i64) -> Result<Option<Arc<Spectrum>>> {
        if let Some(position) = self.cache.iter().position(|(id, _)| *id == track) {
            let item = self.cache.remove(position).expect("cached spectrum");
            let spectrum = Arc::clone(&item.1);
            self.cache.push_back(item);
            return Ok(Some(spectrum));
        }
        let Some(index) = self
            .entries
            .binary_search_by_key(&(track as u32), |entry| entry.0)
            .ok()
            .filter(|_| (0..=u32::MAX as i64).contains(&track))
        else {
            return Ok(None);
        };
        let (_, offset, bytes) = self.entries[index];
        let end = u64::from(offset) + u64::from(bytes);
        if end > self.packet_bytes {
            return Err("Spectral template extends past the packet file".into());
        }
        let Some(packets) = self.packets.as_mut() else {
            return Ok(None);
        };
        let mut packet = vec![0; bytes as usize];
        packets.seek(SeekFrom::Start(u64::from(offset)))?;
        packets.read_exact(&mut packet)?;
        let spectrum =
            Arc::new(decode(&packet).map_err(|error| format!("track {track}: {error}"))?);
        self.cache.push_back((track, Arc::clone(&spectrum)));
        if self.cache.len() > 32 {
            self.cache.pop_front();
        }
        Ok(Some(spectrum))
    }

    /// Test-only bank backed by already decoded short-line templates.
    #[cfg(test)]
    pub(crate) fn with_cached(tracks: Vec<(i64, Arc<Spectrum>)>) -> Self {
        Self {
            entries: Vec::new(),
            packets: None,
            packet_bytes: 0,
            cache: tracks.into(),
        }
    }
}

#[derive(Deserialize)]
struct Manifest {
    format: String,
    rate: usize,
    resource_id: String,
    audio_revision: String,
    fingerprint: String,
    tracks: usize,
    packet_bytes: u64,
}

fn read_entries(path: &Path, tracks: &[u32]) -> Result<Vec<(u32, u32, u32)>> {
    let mut file = File::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let mut magic = [0; 8];
    file.read_exact(&mut magic)?;
    if &magic[..6] != b"\x93NUMPY" {
        return Err("Invalid spectral entry index".into());
    }
    let header_len = match magic[6] {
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
        _ => return Err("Unknown spectral index version".into()),
    };
    if header_len > 16 * 1024 {
        return Err("Oversized spectral index header".into());
    }
    let mut header = vec![0; header_len];
    file.read_exact(&mut header)?;
    let header = std::str::from_utf8(&header)?;
    if !header.contains("[('track', '<u4'), ('offset', '<u4'), ('bytes', '<u4')]")
        || !header.contains("'fortran_order': False")
        || !header.contains(&format!("'shape': ({},)", tracks.len()))
    {
        return Err("Unexpected spectral entry layout".into());
    }
    let mut bytes = vec![0; tracks.len() * 12];
    file.read_exact(&mut bytes)?;
    if file.stream_position()? != file.metadata()?.len() {
        return Err("Unexpected spectral entry index length".into());
    }
    let entries: Vec<(u32, u32, u32)> = bytes
        .chunks_exact(12)
        .map(|chunk| {
            (
                u32::from_le_bytes(chunk[0..4].try_into().expect("chunk")),
                u32::from_le_bytes(chunk[4..8].try_into().expect("chunk")),
                u32::from_le_bytes(chunk[8..12].try_into().expect("chunk")),
            )
        })
        .collect();
    if entries
        .iter()
        .map(|entry| entry.0)
        .ne(tracks.iter().copied())
    {
        return Err("Spectral template tracks differ from the short recordings".into());
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(samples: usize) -> Vec<f32> {
        (0..samples)
            .map(|index| {
                let time = index as f64 / RATE as f64;
                let sweep = 380.0 * time + 700.0 * time * time;
                let gate = if (index / 900) % 2 == 0 { 1.0 } else { 0.35 };
                (gate * (std::f64::consts::TAU * sweep).sin()
                    + 0.2
                        * (std::f64::consts::TAU * (900.0 * time + 40.0 * (time * 7.0).sin()))
                            .sin()) as f32
            })
            .collect()
    }

    #[test]
    fn fresh_tail_confirms_the_seed_and_a_wrong_time_does_not() {
        let reference = tone((1.25 * RATE as f64) as usize);
        let decoded = decode(&encode(&reference).unwrap()).unwrap();
        let mut query = vec![0.0; (2.35 * RATE as f64) as usize];
        let position = 1.21;
        let copied = (position * RATE as f64).round() as usize;
        let start = query.len() - copied;
        query[start..].copy_from_slice(&reference[..copied]);
        let analyzer = Analyzer::new();
        let hit = verify(&analyzer, &query, &decoded, position, 0.25).expect("fresh tail");
        assert!((hit.position - position).abs() <= 0.025);
        assert!(hit.evidence_age <= 0.6);
        assert!(verify(&analyzer, &query, &decoded, position, 0.04).is_none());
        assert!(verify(&analyzer, &query, &decoded, position + 0.4, 0.25).is_none());
    }

    #[test]
    fn damaged_packets_are_rejected() {
        let packet = encode(&tone(RATE)).unwrap();
        assert!(decode(&packet[..8]).is_err());
        let mut bad = packet.clone();
        bad[0] = b'X';
        assert!(decode(&bad).is_err());
        assert!(decode(&packet[..packet.len() - 1]).is_err());
        assert!(encode(&vec![1.0; 4 * RATE]).is_err());
    }
}
