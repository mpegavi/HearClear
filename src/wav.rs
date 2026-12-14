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

/// The raw channels of a stretch of audio, kept apart instead of mixed down.
///
/// The layout is planar: `channels[channel][frame]` is the sample of that
/// channel at that frame. [`WavViews::mid`] holds the channel average the old
/// single-channel reader produced, kept next to the untouched channels so a
/// caller can hand both to the recognizer (the matcher wants the downmix as
/// its first view and every raw channel after it).
pub struct WavViews {
    /// Sample rate of the file the views came from.
    pub rate: u32,
    /// Number of frames (samples per channel) in this stretch.
    pub frames: usize,
    /// One entry per channel, in file order.
    pub channels: Vec<Vec<f32>>,
    /// The channel average, exactly what [`Wav::read`] has always returned.
    pub mid: Vec<f32>,
}

impl WavViews {
    /// How many raw channels the file carried.
    pub fn channel_count(&self) -> usize {
        self.channels.len()
    }

    /// How many frames (samples per channel) were read.
    pub fn frame_count(&self) -> usize {
        self.frames
    }

    /// One channel's raw samples, left and right untouched.
    pub fn channel(&self, index: usize) -> &[f32] {
        &self.channels[index]
    }

    /// The views in the order the matcher wants them: the downmix first, then
    /// every raw channel. A mono file contributes the downmix alone.
    pub fn views(&self) -> Vec<&[f32]> {
        let mut views = Vec::with_capacity(self.channels.len() + 1);
        views.push(self.mid.as_slice());
        if self.channels.len() > 1 {
            for channel in &self.channels {
                views.push(channel.as_slice());
            }
        }
        views
    }

    /// The same samples interleaved: frame 0's channels, then frame 1's, ...
    pub fn interleaved(&self) -> Vec<f32> {
        let mut out = Vec::with_capacity(self.frames * self.channels.len());
        for frame in 0..self.frames {
            for channel in &self.channels {
                out.push(channel[frame]);
            }
        }
        out
    }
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

    /// How many raw channels the file carries.
    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Read the next frames, keeping every channel separate.
    ///
    /// Unlike [`Wav::read`] this never mixes: each channel comes back as it
    /// was written. The downmix the old reader returned is kept alongside in
    /// [`WavViews::mid`] — the very same numbers, not a re-mix.
    pub fn read_views(&mut self, frames: usize) -> Result<WavViews> {
        let width = self.channels * 2;
        let count = self
            .remaining
            .min((frames as u64).saturating_mul(width as u64)) as usize;
        let mut bytes = vec![0; count];
        self.file.read_exact(&mut bytes)?;
        self.remaining -= count as u64;
        let frame_count = count / width;
        let mut channels: Vec<Vec<f32>> = (0..self.channels)
            .map(|_| Vec::with_capacity(frame_count))
            .collect();
        let mut mid = Vec::with_capacity(frame_count);
        for frame in bytes.chunks_exact(width) {
            let mut sum: i32 = 0;
            for (index, value) in frame.as_chunks::<2>().0.iter().enumerate() {
                let sample = i16::from_le_bytes(*value);
                sum += i32::from(sample);
                channels[index].push(f32::from(sample) / 32768.0);
            }
            mid.push(sum as f32 / (self.channels as f32 * 32768.0));
        }
        Ok(WavViews {
            rate: self.rate,
            frames: frame_count,
            channels,
            mid,
        })
    }

    /// Read everything that is left, one entry per raw channel.
    pub fn read_all_views(&mut self) -> Result<WavViews> {
        let frames = (self.remaining / (self.channels as u64 * 2)) as usize;
        self.read_views(frames)
    }

    pub fn read(&mut self, output: &mut Vec<f32>, frames: usize) -> Result<()> {
        let views = self.read_views(frames)?;
        output.clear();
        output.extend_from_slice(&views.mid);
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

/// Write a two-channel, 16-bit PCM WAV with the channels kept apart.
///
/// The interleaved layout is the one the file format wants; reading it back
/// with [`Wav::read_views`] gives the two channels on their own again.
pub fn write_pcm16_stereo(path: &Path, rate: u32, left: &[f32], right: &[f32]) -> Result<()> {
    if left.len() != right.len() {
        return Err("Stereo channels must have the same length".into());
    }
    use std::io::Write;
    let data_len = left.len() * 4;
    let mut out = std::io::BufWriter::new(File::create(path)?);
    out.write_all(b"RIFF")?;
    out.write_all(&(36 + data_len as u32).to_le_bytes())?;
    out.write_all(b"WAVEfmt ")?;
    out.write_all(&16u32.to_le_bytes())?;
    out.write_all(&1u16.to_le_bytes())?;
    out.write_all(&2u16.to_le_bytes())?;
    out.write_all(&rate.to_le_bytes())?;
    out.write_all(&(rate * 4).to_le_bytes())?;
    out.write_all(&4u16.to_le_bytes())?;
    out.write_all(&16u16.to_le_bytes())?;
    out.write_all(b"data")?;
    out.write_all(&(data_len as u32).to_le_bytes())?;
    for (&l, &r) in left.iter().zip(right) {
        let l = (l.clamp(-1.0, 1.0) * 32_767.0).round() as i16;
        let r = (r.clamp(-1.0, 1.0) * 32_767.0).round() as i16;
        out.write_all(&l.to_le_bytes())?;
        out.write_all(&r.to_le_bytes())?;
    }
    out.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn scratch(tag: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("hearclear-wav-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        path
    }

    /// A WAV header with an arbitrary channel count and bit depth, so the
    /// reader can be asked to refuse formats it must not mix silently.
    fn write_raw(path: &Path, rate: u32, channels: u16, bits: u16, frames: usize) {
        use std::io::Write;
        let width = (channels as usize) * (bits as usize) / 8;
        let data_len = frames * width;
        let mut out = std::io::BufWriter::new(File::create(path).unwrap());
        out.write_all(b"RIFF").unwrap();
        out.write_all(&(36 + data_len as u32).to_le_bytes())
            .unwrap();
        out.write_all(b"WAVEfmt ").unwrap();
        out.write_all(&16u32.to_le_bytes()).unwrap();
        out.write_all(&1u16.to_le_bytes()).unwrap();
        out.write_all(&channels.to_le_bytes()).unwrap();
        out.write_all(&rate.to_le_bytes()).unwrap();
        out.write_all(&(rate * width as u32).to_le_bytes()).unwrap();
        out.write_all(&(width as u16).to_le_bytes()).unwrap();
        out.write_all(&bits.to_le_bytes()).unwrap();
        out.write_all(b"data").unwrap();
        out.write_all(&(data_len as u32).to_le_bytes()).unwrap();
        out.write_all(&vec![0u8; data_len]).unwrap();
        out.flush().unwrap();
    }

    /// What a sample becomes once it has been through the 16-bit writer.
    fn quantized(sample: f32) -> f32 {
        f32::from((sample.clamp(-1.0, 1.0) * 32_767.0).round() as i16) / 32768.0
    }

    #[test]
    fn a_stereo_wav_reads_back_both_channels_untouched() {
        let path = scratch("stereo");
        let left = [0.25f32, -0.5, 0.75, 0.0, -1.0];
        let right = [-0.25f32, 0.5, -0.75, 1.0, 0.5];
        write_pcm16_stereo(&path, 48_000, &left, &right).unwrap();

        let mut wav = Wav::open(&path).unwrap();
        assert_eq!(wav.channels(), 2);
        let views = wav.read_all_views().unwrap();
        assert_eq!(views.channel_count(), 2);
        assert_eq!(views.frame_count(), left.len());

        // The left channel must come back as the left channel was written.
        for (index, expected) in left.iter().enumerate() {
            let expected = (expected.clamp(-1.0, 1.0) * 32_767.0).round() as i16;
            assert_eq!(
                views.channel(0)[index],
                f32::from(expected) / 32768.0,
                "left sample {index} changed"
            );
            let expected = (right[index].clamp(-1.0, 1.0) * 32_767.0).round() as i16;
            assert_eq!(
                views.channel(1)[index],
                f32::from(expected) / 32768.0,
                "right sample {index} changed"
            );
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn the_old_reader_still_returns_the_channel_average() {
        let path = scratch("average");
        let left = [0.25f32, -0.5, 0.75];
        let right = [-0.75f32, 0.5, 0.25];
        write_pcm16_stereo(&path, 16_000, &left, &right).unwrap();

        let mut wav = Wav::open(&path).unwrap();
        let mut mixed = Vec::new();
        wav.read(&mut mixed, left.len()).unwrap();
        assert_eq!(mixed.len(), left.len());
        for (index, sample) in mixed.iter().enumerate() {
            let expect = (quantized(left[index]) + quantized(right[index])) / 2.0;
            assert!(
                (sample - expect).abs() < 1e-7,
                "frame {index}: {sample} is not the average of {expect}"
            );
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn the_downmix_next_to_the_channels_is_the_same_average() {
        let path = scratch("mid");
        let left = [0.25f32, -0.5, 0.75, 0.1];
        let right = [-0.75f32, 0.5, 0.25, 0.3];
        write_pcm16_stereo(&path, 16_000, &left, &right).unwrap();

        let mut wav = Wav::open(&path).unwrap();
        let views = wav.read_all_views().unwrap();
        for (index, sample) in views.mid.iter().enumerate() {
            let expect = (quantized(left[index]) + quantized(right[index])) / 2.0;
            assert!((sample - expect).abs() < 1e-7, "mid frame {index}");
        }
        // The matcher wants the downmix first and the raw channels after it.
        let list = views.views();
        assert_eq!(list.len(), 3);
        assert_eq!(list[1], views.channel(0));
        assert_eq!(list[2], views.channel(1));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_mono_wav_reads_back_one_channel() {
        let path = scratch("mono");
        let samples = [0.1f32, -0.2, 0.3];
        write_pcm16(&path, 8_000, &samples).unwrap();

        let mut wav = Wav::open(&path).unwrap();
        assert_eq!(wav.channels(), 1);
        let views = wav.read_all_views().unwrap();
        assert_eq!(views.channel_count(), 1);
        assert_eq!(views.frame_count(), samples.len());
        // A mono file has no channel to keep apart: the downmix is the file.
        assert_eq!(views.views().len(), 1);
        assert_eq!(views.mid, views.channel(0));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_format_it_cannot_keep_apart_is_refused() {
        let path = scratch("three");
        write_raw(&path, 16_000, 3, 16, 4);
        let error = match Wav::open(&path) {
            Ok(_) => panic!("a three-channel WAV must be refused"),
            Err(error) => error.to_string(),
        };
        assert!(
            error.contains("one or two channels"),
            "unexpected error: {error}"
        );
        let _ = std::fs::remove_file(&path);

        let path = scratch("eight");
        write_raw(&path, 16_000, 1, 8, 4);
        let error = match Wav::open(&path) {
            Ok(_) => panic!("an 8-bit WAV must be refused"),
            Err(error) => error.to_string(),
        };
        assert!(error.contains("16-bit PCM"), "unexpected error: {error}");
        let _ = std::fs::remove_file(&path);
    }
}
