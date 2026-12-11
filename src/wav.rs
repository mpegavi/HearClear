use crate::Result;
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
};

pub struct Wav {
    file: File,
    pub rate: u32,
    channels: usize,
    remaining: u64,
}

impl Wav {
    pub fn open(path: &Path) -> Result<Self> {
        let mut file = File::open(path)?;
        let mut header = [0; 12];
        file.read_exact(&mut header)?;
        if &header[..4] != b"RIFF" || &header[8..] != b"WAVE" {
            return Err("Expected little-endian RIFF/WAVE".into());
        }
        let limit = u64::from(u32::from_le_bytes(header[4..8].try_into().unwrap())) + 8;
        if file.metadata()?.len() < limit {
            return Err("Truncated WAV container".into());
        }
        let mut format = None;
        while file.stream_position()? + 8 <= limit {
            let mut chunk = [0; 8];
            file.read_exact(&mut chunk)?;
            let length = u64::from(u32::from_le_bytes(chunk[4..].try_into().unwrap()));
            let next = file.stream_position()? + length + length % 2;
            if next > limit {
                return Err("WAV chunk exceeds the RIFF boundary".into());
            }
            if &chunk[..4] == b"fmt " && length >= 16 {
                let mut bytes = [0; 16];
                file.read_exact(&mut bytes)?;
                let value =
                    |index| usize::from(u16::from_le_bytes([bytes[index], bytes[index + 1]]));
                let channels = value(2);
                let rate = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
                if value(0) != 1
                    || value(14) != 16
                    || !(1..=2).contains(&channels)
                    || value(12) != channels * 2
                {
                    return Err("Expected 16-bit PCM WAV with one or two channels".into());
                }
                format = Some((rate, channels));
            } else if &chunk[..4] == b"data" {
                let (rate, channels) = format.ok_or("WAV data is missing its format")?;
                if length % (channels * 2) as u64 != 0 {
                    return Err("WAV contains a partial frame".into());
                }
                return Ok(Self {
                    file,
                    rate,
                    channels,
                    remaining: length,
                });
            }
            file.seek(SeekFrom::Start(next))?;
        }
        Err("WAV data chunk missing".into())
    }

    /// Length of the audio still unread, in seconds.
    ///
    /// Labels are checked against this before replaying: a region that reaches
    /// past the end would score ticks that never arrive.
    pub fn seconds(&self) -> f64 {
        self.remaining as f64 / (self.channels as f64 * 2.0 * f64::from(self.rate))
    }

    pub fn read(&mut self, output: &mut Vec<f32>, frames: usize) -> Result<()> {
        let width = self.channels * 2;
        let count = self.remaining.min(frames as u64 * width as u64) as usize;
        let mut bytes = vec![0; count];
        self.file.read_exact(&mut bytes)?;
        self.remaining -= count as u64;
        output.clear();
        output.extend(bytes.chunks_exact(width).map(|frame| {
            let sum: i32 = frame
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&value| i32::from(i16::from_le_bytes(value)))
                .sum();
            sum as f32 / (self.channels as f32 * 32768.0)
        }));
        Ok(())
    }
}

/// Write a mono, 16-bit PCM WAV. Only used to bake synthetic fixtures; the
/// runtime never writes audio.
pub fn write_pcm16(path: &Path, rate: u32, samples: &[f32]) -> Result<()> {
    use std::io::Write;
    let data_len = samples.len() * 2;
    let mut out = std::io::BufWriter::new(File::create(path)?);
    out.write_all(b"RIFF")?;
    out.write_all(&(36 + data_len as u32).to_le_bytes())?;
    out.write_all(b"WAVEfmt ")?;
    out.write_all(&16u32.to_le_bytes())?;
    out.write_all(&1u16.to_le_bytes())?;
    out.write_all(&1u16.to_le_bytes())?;
    out.write_all(&rate.to_le_bytes())?;
    out.write_all(&(rate * 2).to_le_bytes())?;
    out.write_all(&2u16.to_le_bytes())?;
    out.write_all(&16u16.to_le_bytes())?;
    out.write_all(b"data")?;
    out.write_all(&(data_len as u32).to_le_bytes())?;
    for &sample in samples {
        let clamped = (sample.clamp(-1.0, 1.0) * 32_767.0).round() as i16;
        out.write_all(&clamped.to_le_bytes())?;
    }
    out.flush()?;
    Ok(())
}
