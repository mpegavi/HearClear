use crate::Result;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

pub(crate) const HASHES: usize = 1 << 20;

#[derive(Deserialize)]
struct Index {
    binding: Option<String>,
    signature: String,
    cap: usize,
    storage: String,
    frame_bits: u32,
    source_bytes: Option<u64>,
    source_mtime_ns: Option<u128>,
    metadata_bytes: Option<u64>,
    metadata_sha256: Option<String>,
    resource_id: Option<String>,
    audio_revision: Option<String>,
    postings_revision: Option<String>,
    #[serde(default)]
    full_postings: bool,
}

pub struct Compact {
    counts: Vec<u64>,
    offsets: Vec<u64>,
    postings: Npy,
    frame_bits: u32,
}

impl Compact {
    pub fn open(
        path: &Path,
        database: &Path,
        metadata: &crate::sqlite::Db,
        signature: &str,
        cap: usize,
    ) -> Result<Self> {
        let resolve = |leaf: &str| -> Result<PathBuf> {
            if path.is_dir() {
                return Ok(path.join(leaf));
            }
            let name = path
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap_or("");
            let prefix = name
                .strip_suffix(".index.json")
                .filter(|s| !s.is_empty())
                .ok_or("Expected a compact directory or *.index.json")?;
            Ok(path.with_file_name(format!("{prefix}.{leaf}")))
        };
        let index: Index = crate::library::read_json(&resolve("index.json")?)?;
        if crate::library::signature_values(&index.signature)?
            != crate::library::signature_values(signature)?
            || index.cap != cap
            || index.storage != "packed32"
            || !(1..32).contains(&index.frame_bits)
        {
            return Err("Incompatible compact index parameters".into());
        }

        let stat = fs::metadata(database)?;
        let valid = match index.binding.as_deref() {
            Some("metadata_sha256") => {
                if index.metadata_bytes != Some(stat.len()) {
                    false
                } else {
                    index.metadata_sha256.as_deref() == Some(&sha256(database)?)
                }
            }
            Some("resource_revision") => {
                let mut matches = index.source_bytes == Some(stat.len());
                for (key, expected) in [
                    ("resource_id", index.resource_id),
                    ("audio_revision", index.audio_revision),
                    ("postings_revision", index.postings_revision),
                ] {
                    matches &=
                        expected.is_some() && crate::library::metadata(metadata, key)? == expected;
                }
                matches
            }
            None => {
                let modified = stat
                    .modified()?
                    .duration_since(std::time::UNIX_EPOCH)?
                    .as_nanos();
                index.source_bytes == Some(stat.len()) && index.source_mtime_ns == Some(modified)
            }
            _ => return Err("Unknown compact index binding".into()),
        };
        if !valid {
            return Err("Compact index does not match its SQLite database".into());
        }

        let counts = Npy::open(&resolve("counts.npy")?, &[2, 4])?.read_all(HASHES)?;
        let offsets = Npy::open(&resolve("offsets.npy")?, &[4, 8])?.read_all(HASHES + 1)?;
        let postings = Npy::open(&resolve("packed.npy")?, &[4])?;
        if offsets[0] != 0 || offsets[HASHES] != postings.len {
            return Err("Incomplete compact postings".into());
        }
        for (hash, pair) in offsets.windows(2).enumerate() {
            let expected = if index.full_postings || counts[hash] <= cap as u64 {
                counts[hash]
            } else {
                0
            };
            if pair[1].checked_sub(pair[0]) != Some(expected) {
                return Err(format!("Invalid offsets for compact hash {hash}").into());
            }
        }
        Ok(Self {
            counts,
            offsets,
            postings,
            frame_bits: index.frame_bits,
        })
    }

    pub fn lookup(&mut self, hash: u32, cap: usize, output: &mut Vec<(i64, i64)>) -> Result<()> {
        let hash = hash as usize;
        let Some(&count) = self.counts.get(hash) else {
            return Ok(());
        };
        if count == 0 || count > cap as u64 {
            return Ok(());
        }
        let mask = (1u32 << self.frame_bits) - 1;
        let start = self.postings.data + self.offsets[hash] * 4;
        self.postings.file.seek(SeekFrom::Start(start))?;
        let mut bytes = vec![0; count as usize * 4];
        self.postings.file.read_exact(&mut bytes)?;
        output.extend(bytes.as_chunks::<4>().0.iter().map(|&bytes| {
            let packed = u32::from_le_bytes(bytes);
            (
                i64::from(packed >> self.frame_bits),
                i64::from(packed & mask),
            )
        }));
        Ok(())
    }
}

pub(crate) struct Npy {
    file: File,
    pub(crate) data: u64,
    pub(crate) len: u64,
    width: usize,
}

impl Npy {
    pub(crate) fn open(path: &Path, widths: &[usize]) -> Result<Self> {
        let mut file = File::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
        let mut magic = [0u8; 8];
        file.read_exact(&mut magic)?;
        if &magic[..6] != b"\x93NUMPY" {
            return Err(format!("{}: invalid NumPy header", path.display()).into());
        }
        let mut header_size = [0; 4];
        match magic[6] {
            1 => file.read_exact(&mut header_size[..2])?,
            2 | 3 => file.read_exact(&mut header_size)?,
            _ => return Err("Unknown NPY version".into()),
        }
        let header_size = u32::from_le_bytes(header_size) as usize;
        if header_size > 16 * 1024 {
            return Err("Oversized NPY header".into());
        }
        let mut header = vec![0; header_size];
        file.read_exact(&mut header)?;
        let header = std::str::from_utf8(&header)?;
        let field = |name| {
            header
                .split_once(name)
                .and_then(|(_, tail)| tail.split_once(':'))
                .map(|(_, value)| value.trim_start())
        };
        let descriptor = field("'descr'")
            .and_then(|value| value.strip_prefix('\''))
            .and_then(|value| value.split_once('\''))
            .map(|(value, _)| value)
            .ok_or("Missing NPY dtype")?;
        let width: usize = descriptor
            .strip_prefix("<u")
            .ok_or("Expected little-endian unsigned NPY values")?
            .parse()?;
        if !widths.contains(&width)
            || !field("'fortran_order'").is_some_and(|value| value.starts_with("False"))
        {
            return Err("Unexpected NPY layout".into());
        }
        let shape = field("'shape'")
            .and_then(|value| value.strip_prefix('('))
            .and_then(|value| value.split_once(')'))
            .map(|(value, _)| value.trim())
            .ok_or("Missing NPY shape")?;
        let len: u64 = shape
            .strip_suffix(',')
            .ok_or("Expected one-dimensional NPY array")?
            .trim()
            .parse()?;
        let data = file.stream_position()?;
        let size = len
            .checked_mul(width as u64)
            .and_then(|len| len.checked_add(data))
            .ok_or("NPY size overflow")?;
        if file.metadata()?.len() != size {
            return Err("Truncated or oversized NPY data".into());
        }
        Ok(Self {
            file,
            data,
            len,
            width,
        })
    }

    pub(crate) fn read_all(mut self, expected: usize) -> Result<Vec<u64>> {
        if self.len != expected as u64 {
            return Err("Unexpected NPY array length".into());
        }
        let mut bytes = vec![0; expected * self.width];
        self.file.read_exact(&mut bytes)?;
        Ok(bytes
            .chunks_exact(self.width)
            .map(|bytes| {
                let mut value = [0; 8];
                value[..bytes.len()].copy_from_slice(bytes);
                u64::from_le_bytes(value)
            })
            .collect())
    }
}

fn sha256(path: &Path) -> Result<String> {
    let mut input = File::open(path)?;
    let mut digest = Sha256::new();
    std::io::copy(&mut input, &mut digest)?;
    Ok(format!("{:x}", digest.finalize()))
}
