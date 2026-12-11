//! Hear the game's wasted and busted stingers in audio that was already captured.
//!
//! The templates are raw PCM. Both the reference and the query pass through the
//! same two band-pass filters, then a normalized match. A miss leaves the card
//! on its normal timer.

use crate::{fingerprint::resample, sqlite::Db, Result};
use std::path::Path;

const RATE: u32 = 2400;
const LOOKBACK: f64 = 2.8;
const MIN_CORRELATION: f64 = 0.74;
const MIN_HALF: f64 = 0.72;
const MIN_CONFIRM: f64 = 0.60;
const LOW: [[f64; 6]; 3] = [
    [
        0.8670554977128987,
        -1.697267501510117,
        0.8670554977128987,
        1.0,
        -1.9269752429481688,
        0.949115414948155,
    ],
    [
        1.0,
        -1.9575073406340593,
        1.0,
        1.0,
        -1.832223552862223,
        0.9077086167399073,
    ],
    [
        1.0,
        -1.9575073406340593,
        1.0,
        1.0,
        -1.8212640785230279,
        0.8607992324903357,
    ],
];
const HIGH: [[f64; 6]; 3] = [
    [
        0.7925981468563088,
        -1.491500995857124,
        0.7925981468563088,
        1.0,
        -1.8558024371057134,
        0.9182456654249106,
    ],
    [
        1.0,
        -1.8817871348461779,
        1.0,
        1.0,
        -1.6621825769923493,
        0.8595832421227569,
    ],
    [
        1.0,
        -1.8817871348461779,
        1.0,
        1.0,
        -1.681023044111656,
        0.7866240160570204,
    ],
];

struct Template {
    event: String,
    low: Vec<f32>,
    high: Vec<f32>,
}

pub struct Hit {
    pub time: f64,
    pub event: String,
}

pub struct Detector {
    templates: Vec<Template>,
    last_hit: f64,
}

impl Detector {
    pub fn load(path: &Path) -> Result<Self> {
        let database = Db::open(path)?;
        let mut version = database.prepare("PRAGMA user_version")?;
        if !version.step()? || version.integer(0) != 1 {
            return Err("Unsupported police reset audio bank".into());
        }
        let mut rows = database.prepare(
            "SELECT id, event, rate, pcm FROM police_reset_template ORDER BY id LIMIT 5",
        )?;
        let mut templates = Vec::new();
        while rows.step()? {
            let name = rows.text(0);
            let event = rows.text(1);
            let rate = rows.integer(2);
            let pcm = rows.blob(3);
            if name.is_empty()
                || (event != "wasted" && event != "busted")
                || rate != i64::from(RATE)
                || !(RATE as usize * 2..=RATE as usize * 8).contains(&pcm.len())
                || pcm.len() % 4 != 0
            {
                return Err(format!("Invalid police reset template {name}").into());
            }
            let samples: Vec<f32> = pcm
                .chunks_exact(4)
                .map(|bytes| f32::from_le_bytes(bytes.try_into().expect("four pcm bytes")))
                .collect();
            if samples.iter().any(|sample| !sample.is_finite())
                || samples
                    .iter()
                    .fold(0.0f32, |peak, sample| peak.max(sample.abs()))
                    > 1.0
            {
                return Err(format!("Invalid police reset PCM {name}").into());
            }
            templates.push(Template::new(event, &samples)?);
        }
        if !(1..=4).contains(&templates.len()) {
            return Err("Expected 1 to 4 police reset templates".into());
        }
        Ok(Self {
            templates,
            last_hit: f64::NEG_INFINITY,
        })
    }

    pub fn observe(&mut self, samples: &[f32], rate: u32, end: f64) -> Option<Hit> {
        if rate == 0 || samples.is_empty() {
            return None;
        }
        let tail_len = ((LOOKBACK * f64::from(rate)).round() as usize).min(samples.len());
        let tail = &samples[samples.len() - tail_len..];
        let query = if rate == RATE {
            tail.to_vec()
        } else {
            resample(tail, rate, RATE)
        };
        let shortest = self
            .templates
            .iter()
            .map(|template| template.low.len())
            .min()?;
        if query.len() < shortest {
            return None;
        }
        let low = band(&query, &LOW);
        let mut high = None;
        let mut best: Option<Hit> = None;
        for template in &self.templates {
            let width = template.low.len();
            let Some((index, score)) = normalized_at(&low, &template.low) else {
                continue;
            };
            if score < MIN_CORRELATION {
                continue;
            }
            let clip = &low[index..index + width];
            let mid = width / 2;
            let left = dot_correlation(&clip[..mid], &template.low[..mid]);
            let right = dot_correlation(&clip[mid..], &template.low[mid..]);
            if left.min(right) < MIN_HALF {
                continue;
            }
            let confirm = high.get_or_insert_with(|| band(&query, &HIGH));
            let second = dot_correlation(&confirm[index..index + width], &template.high);
            if second < MIN_CONFIRM {
                continue;
            }
            let time = end - (query.len() - index - width) as f64 / f64::from(RATE);
            if time <= self.last_hit + 2.0 {
                continue;
            }
            if best.as_ref().is_none_or(|hit| time > hit.time) {
                best = Some(Hit {
                    time,
                    event: template.event.clone(),
                });
            }
        }
        if let Some(hit) = &best {
            self.last_hit = hit.time;
        }
        best
    }

    pub fn reset(&mut self) {
        self.last_hit = f64::NEG_INFINITY;
    }
}

impl Template {
    fn new(event: String, samples: &[f32]) -> Result<Self> {
        let low = band(samples, &LOW);
        let high = band(samples, &HIGH);
        if norm(&low) < 1e-4 || norm(&high) < 1e-4 {
            return Err("Silent police reset template".into());
        }
        Ok(Self { event, low, high })
    }
}

fn band(samples: &[f32], sos: &[[f64; 6]]) -> Vec<f32> {
    filtfilt(sos, samples)
}

fn filtfilt(sos: &[[f64; 6]], input: &[f32]) -> Vec<f32> {
    if input.len() < 8 {
        return input.to_vec();
    }
    let pad = (3 * (2 * sos.len() + 1)).min(input.len() - 1);
    let mut samples = odd_pad(input, pad);
    forward(sos, &mut samples);
    samples.reverse();
    forward(sos, &mut samples);
    samples.reverse();
    samples[pad..samples.len() - pad].to_vec()
}

fn odd_pad(input: &[f32], pad: usize) -> Vec<f32> {
    let mut out = Vec::with_capacity(input.len() + pad * 2);
    let first = input[0];
    let last = *input.last().expect("pad input");
    for index in (0..pad).rev() {
        let source = input[(index + 1).min(input.len() - 1)];
        out.push(2.0 * first - source);
    }
    out.extend_from_slice(input);
    for index in 0..pad {
        let source = input[input.len() - 2 - index.min(input.len() - 2)];
        out.push(2.0 * last - source);
    }
    out
}

fn forward(sos: &[[f64; 6]], samples: &mut [f32]) {
    for section in sos {
        let [b0, b1, b2, _, a1, a2] = *section;
        let (mut z1, mut z2) = (0.0, 0.0);
        for sample in samples.iter_mut() {
            let input = f64::from(*sample);
            let output = b0 * input + z1;
            z1 = b1 * input - a1 * output + z2;
            z2 = b2 * input - a2 * output;
            *sample = output as f32;
        }
    }
}

fn normalized_at(query: &[f32], reference: &[f32]) -> Option<(usize, f64)> {
    let width = reference.len();
    if query.len() < width || width == 0 {
        return None;
    }
    let reference_norm = norm(reference);
    if reference_norm < 1e-8 {
        return None;
    }
    let mut energy = vec![0.0f64; query.len() + 1];
    for (index, sample) in query.iter().enumerate() {
        energy[index + 1] = energy[index] + f64::from(*sample) * f64::from(*sample);
    }
    let mut best = (0usize, f64::NEG_INFINITY);
    for start in 0..=query.len() - width {
        let power = (energy[start + width] - energy[start]).max(1e-8).sqrt();
        let mut dot = 0.0;
        for (sample, kernel) in query[start..start + width].iter().zip(reference) {
            dot += f64::from(*sample) * f64::from(*kernel);
        }
        let score = dot / (reference_norm * power);
        if score > best.1 {
            best = (start, score);
        }
    }
    Some(best)
}

fn dot_correlation(left: &[f32], right: &[f32]) -> f64 {
    let mut dot = 0.0;
    for (left, right) in left.iter().zip(right) {
        dot += f64::from(*left) * f64::from(*right);
    }
    dot / norm(left).max(1e-8) / norm(right).max(1e-8)
}

fn norm(samples: &[f32]) -> f64 {
    samples
        .iter()
        .map(|sample| f64::from(*sample) * f64::from(*sample))
        .sum::<f64>()
        .sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(seed: u64, length: usize, scale: f32) -> Vec<f32> {
        let mut state = seed | 1;
        (0..length)
            .map(|_| {
                state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                let unit = (state >> 40) as f64 / f64::from(1u32 << 24) - 0.5;
                (unit as f32) * scale
            })
            .collect()
    }

    #[test]
    fn wasted_matches_through_noise_and_does_not_repeat_in_the_next_window() {
        let sting = noise(47, RATE as usize, 0.4);
        let mut detector = Detector {
            templates: vec![Template::new("wasted".into(), &sting).unwrap()],
            last_hit: f64::NEG_INFINITY,
        };
        let mut clip = noise(9, 2 * RATE as usize, 0.05);
        let start = RATE as usize / 2;
        for (sample, tone) in clip[start..start + sting.len()].iter_mut().zip(&sting) {
            *sample += 0.55 * tone;
        }
        let hit = detector.observe(&clip, RATE, 3.0).expect("wasted");
        assert_eq!(hit.event, "wasted");
        assert!((hit.time - 2.5).abs() < 0.05, "{}", hit.time);
        let mut extended = clip.clone();
        extended.extend(std::iter::repeat(0.0).take(RATE as usize / 4));
        assert!(detector.observe(&extended, RATE, 3.25).is_none());
        detector.reset();
        assert!(detector.observe(&clip, RATE, 3.0).is_some());
        assert!(detector
            .observe(&noise(3, 2 * RATE as usize, 0.1), RATE, 6.0)
            .is_none());
    }
}
