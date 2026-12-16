//! Rebuild the flat police archive resources using the upstream distribution recipe.

use crate::{
    compact::{Npy, HASHES},
    library::read_json,
    Result,
};
use flate2::read::ZlibDecoder;
use memmap2::{Mmap, MmapMut};
use ruzstd::decoding::StreamingDecoder;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{BufReader, BufWriter, Read, Write},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

const TRACK_BLOCK: usize = 256;
/// 上游允许这四个前缀装同一份警频库（`prepare_resources.PREFIXES`）；文件内容
/// 一样，只有公共前缀不同。`npc/` 由 NPC 包自己处理，这里只认警频。
const PREFIXES: [&str; 4] = [
    "police/unified.",
    "police/dispatch.",
    "police/officers.",
    "police/supplement.",
];
use crate::compact::HASH_BITS;
/// 上游四个前缀装的是同一份警频库，文件名只差公共前缀
/// （`prepare_resources.PREFIXES`）。`{stem}` 在安装时替换成包里真正的那个。
pub const POLICE_STEMS: [&str; 4] = ["unified", "dispatch", "officers", "supplement"];
/// 打包发行版（`.distribution/`）里必须原样解出来的条目。
///
/// `police-metadata.sqlite.zst` 曾经漏在这里，`restore_police` 还原到第三张库时
/// 直接 `os error 2`，整个警频包装不上——清单必须和 `restore_police` 的 `sqlites`
/// 一一对应，改一边就要改另一边。
pub const POLICE_PACKED: [&str; 10] = [
    ".distribution/police/{stem}.postings.index.json",
    ".distribution/police/{stem}.subtitles.zh-Hans.sqlite.zst",
    ".distribution/police/{stem}.tracks.sqlite.zst",
    ".distribution/police/police-metadata.sqlite.zst",
    ".distribution/police/{stem}.track-postings.delta.zlib",
    ".distribution/police/{stem}.track-postings.index.json",
    ".distribution/police/{stem}.track-postings.offsets.npy",
    ".distribution/resources.json",
    ".distribution/recipe.json",
    "prepare-needed.txt",
];
/// NPC 打包发行版里为预生成逐轨参考索引必须原样解出来的条目。
///
/// 上游 `prepare_resources.PREFIXES` 同样包含 `npc/`；展开后得到
/// `npc/track-postings.{index.json,offsets.npy,packed.npy}`，运行时由
/// `Library::reference_rows` 直接走 `TrackPostings`，不再对大型紧凑索引做
/// 实时全库扫描（J01）。
pub const NPC_PACKED: [&str; 6] = [
    ".distribution/npc/track-postings.delta.zlib",
    ".distribution/npc/track-postings.index.json",
    ".distribution/npc/track-postings.offsets.npy",
    ".distribution/npc/postings.index.json",
    ".distribution/recipe.json",
    "prepare-needed.txt",
];

/// 已经展开成普通文件的发行版。
pub const POLICE_EXPANDED: [&str; 7] = [
    "police/{stem}.tracks.sqlite",
    "police/{stem}.subtitles.zh-Hans.sqlite",
    "police/police-metadata.sqlite",
    "police/{stem}.postings.index.json",
    "police/{stem}.postings.counts.npy",
    "police/{stem}.postings.offsets.npy",
    "police/{stem}.postings.packed.npy",
];
/// 打包版抽出来的公共核心 + 有就装的可选件。
pub const POLICE_CORE: [&str; 4] = [
    "police/{stem}.dct.entries.npy",
    "police/{stem}.dct.packets.bin",
    "police/{stem}.dct.templates.json",
    "police/{stem}.engine.json",
];
pub const POLICE_OPTIONAL: [&str; 7] = [
    "police/{stem}.spectral.entries.npy",
    "police/{stem}.spectral.packets.bin",
    "police/{stem}.spectral.templates.json",
    "police/{stem}.track-postings.index.json",
    "police/{stem}.track-postings.offsets.npy",
    "police/{stem}.track-postings.packed.npy",
    "police/police-reset-audio.sqlite",
];

/// Stable audio ids for one police bank's extracted streams.
///
/// Ports upstream `police_fingerprint.py::asset_ids`: keep the known
/// `audio_{bank}_{stream:08x}` id, and disambiguate genuine within-bank stream
/// hash collisions by appending the stream's position (`_s00017`). Only the
/// colliding ids get a suffix, so existing known ids stay stable.
pub fn police_asset_ids(bank: u32, stream_ids: &[u32]) -> Vec<String> {
    let mut counts = std::collections::HashMap::<u32, usize>::new();
    for &id in stream_ids {
        *counts.entry(id).or_default() += 1;
    }
    stream_ids
        .iter()
        .enumerate()
        .map(|(index, id)| {
            let base = format!("audio_{bank}_{id:08x}");
            if counts.get(id).copied().unwrap_or(0) > 1 {
                format!("{base}_s{index:05}")
            } else {
                base
            }
        })
        .collect()
}

const POSTINGS: [&str; 7] = [
    "track-postings.index.json",
    "track-postings.offsets.npy",
    "track-postings.packed.npy",
    "postings.index.json",
    "postings.counts.npy",
    "postings.offsets.npy",
    "postings.packed.npy",
];

#[derive(Deserialize)]
struct FileSpec {
    bytes: u64,
    sha256: String,
}

#[derive(Deserialize)]
struct Recipe {
    version: u32,
    block_tracks: usize,
    postings: BTreeMap<String, PostingSpec>,
    sqlite: BTreeMap<String, SqliteSpec>,
    manifest: FileSpec,
}

#[derive(Deserialize)]
struct PostingSpec {
    blob: FileSpec,
    files: BTreeMap<String, FileSpec>,
}

#[derive(Deserialize)]
struct SqliteSpec {
    blob: FileSpec,
    file: FileSpec,
}

#[derive(Deserialize)]
pub(crate) struct CandidateMeta {
    pub(crate) cap: u32,
    pub(crate) frame_bits: u32,
    pub(crate) source_rows: usize,
    pub(crate) stored_rows: usize,
    pub(crate) full_postings: bool,
}

/// Restore in the installer's private staging directory. Publish the finished
/// directory only after this returns successfully.
pub fn restore_police(root: &Path, cancel: &AtomicBool, status: &dyn Fn(String)) -> Result<()> {
    let payload = root.join(".distribution");
    let recipe_file = payload.join("recipe.json");
    let raw = fs::read(&recipe_file)?;
    let expected_token = format!("{:x}\n", Sha256::digest(&raw));
    if fs::read(root.join("prepare-needed.txt"))? != expected_token.as_bytes() {
        return Err("Police preparation recipe checksum differs".into());
    }
    let recipe: Recipe = serde_json::from_slice(&raw)?;
    // 包自己声明用哪个前缀；未知前缀直接拒绝，不猜。
    let prefix = recipe
        .postings
        .keys()
        .find(|key| PREFIXES.contains(&key.as_str()))
        .cloned()
        .ok_or("Police index recipe is missing")?;
    let postings = recipe
        .postings
        .get(&prefix)
        .ok_or("Police index recipe is missing")?;
    let sqlites = [
        format!("{prefix}tracks.sqlite"),
        format!("{prefix}subtitles.zh-Hans.sqlite"),
        "police/police-metadata.sqlite".to_string(),
    ];
    // 同一个配方可以同时列 npc/ 之类别的库，这里只要求警频那一套齐全。
    if recipe.version != 1
        || recipe.block_tracks != TRACK_BLOCK
        || postings.files.len() != POSTINGS.len()
        || POSTINGS
            .iter()
            .any(|name| !postings.files.contains_key(*name))
        || sqlites.iter().any(|name| !recipe.sqlite.contains_key(name))
    {
        return Err("Unsupported police distribution recipe".into());
    }

    for name in &sqlites {
        status(format!(
            "正在还原警频数据库 · {}",
            name.rsplit('/').next().unwrap_or(name)
        ));
        let spec = recipe
            .sqlite
            .get(name)
            .ok_or("Required police database not listed")?;
        let compressed = payload.join(format!("{name}.zst"));
        verify_file(&compressed, &spec.blob, cancel)?;
        let input = BufReader::new(File::open(compressed)?);
        let decoder = StreamingDecoder::new(input).map_err(|error| error.to_string())?;
        let mut output = BufWriter::new(File::create(root.join(name))?);
        let written = copy_cancelled(decoder.take(spec.file.bytes + 1), &mut output, cancel)?;
        output.flush()?;
        if written != spec.file.bytes {
            return Err(format!("Wrong size for police database {name}").into());
        }
        verify_file(&root.join(name), &spec.file, cancel)?;
    }

    status("正在重建警频音频指纹索引…".into());
    restore_postings_prefix(root, &payload, &prefix, postings, cancel)?;
    let manifest = payload.join("resources.json");
    verify_file(&manifest, &recipe.manifest, cancel)?;
    Ok(())
}

/// Copy the listed files, decode the delta blob into `track-postings.packed.npy`,
/// rebuild the candidate postings, and verify every produced file against the
/// recipe. Shared by the police (`police/{stem}.`) and NPC (`npc/`) prefixes.
fn restore_postings_prefix(
    root: &Path,
    payload: &Path,
    prefix: &str,
    postings: &PostingSpec,
    cancel: &AtomicBool,
) -> Result<()> {
    for name in [POSTINGS[0], POSTINGS[1], POSTINGS[3]] {
        let path = payload.join(format!("{prefix}{name}"));
        verify_file(&path, &postings.files[name], cancel)?;
        fs::copy(path, root.join(format!("{prefix}{name}")))?;
    }
    let blob = payload.join(format!("{prefix}track-postings.delta.zlib"));
    verify_file(&blob, &postings.blob, cancel)?;
    rebuild_indexes(root, &blob, prefix, cancel)?;
    for name in [POSTINGS[2], POSTINGS[4], POSTINGS[5], POSTINGS[6]] {
        verify_file(
            &root.join(format!("{prefix}{name}")),
            &postings.files[name],
            cancel,
        )?;
    }
    Ok(())
}

/// Expand the NPC half of a packed distribution: decode the bundled delta blob
/// into the per-track reference index ahead of time, so the runtime never has
/// to scan the large compact postings on a cache miss (J01).
///
/// Upstream's preparation recipe lists `npc/` alongside the police prefixes;
/// the NPC library database itself is shipped directly, so only the postings
/// triple is restored here.
pub fn restore_npc(root: &Path, cancel: &AtomicBool, status: &dyn Fn(String)) -> Result<()> {
    let payload = root.join(".distribution");
    let raw = fs::read(payload.join("recipe.json"))?;
    let expected_token = format!("{:x}\n", Sha256::digest(&raw));
    if fs::read(root.join("prepare-needed.txt"))? != expected_token.as_bytes() {
        return Err("NPC preparation recipe checksum differs".into());
    }
    let recipe: Recipe = serde_json::from_slice(&raw)?;
    let postings = recipe
        .postings
        .get("npc/")
        .ok_or("NPC index recipe is missing")?;
    if recipe.version != 1
        || recipe.block_tracks != TRACK_BLOCK
        || postings.files.len() != POSTINGS.len()
        || POSTINGS
            .iter()
            .any(|name| !postings.files.contains_key(*name))
    {
        return Err("Unsupported NPC distribution recipe".into());
    }
    status("正在重建 NPC 音频指纹索引…".into());
    restore_postings_prefix(root, &payload, "npc/", postings, cancel)
}

fn rebuild_indexes(root: &Path, blob: &Path, prefix: &str, cancel: &AtomicBool) -> Result<()> {
    let meta: CandidateMeta = read_json(&root.join(format!("{prefix}{}", POSTINGS[3])))?;
    let offsets = Npy::open(&root.join(format!("{prefix}{}", POSTINGS[1])), &[4])?;
    let len = usize::try_from(offsets.len)?;
    let offsets = offsets.read_all(len)?;
    if !(1..=12).contains(&meta.frame_bits)
        || meta.cap == 0
        || offsets.len() < 2
        || offsets[0] != 0
        || offsets.last().copied() != Some(meta.source_rows as u64)
        || offsets.windows(2).any(|pair| pair[0] > pair[1])
        || offsets.len() - 2 > (u32::MAX >> meta.frame_bits) as usize
    {
        return Err("Invalid police track offsets".into());
    }
    let track_path = root.join(format!("{prefix}{}", POSTINGS[2]));
    let mut track = BufWriter::new(File::create(&track_path)?);
    let track_header = write_header(&mut track, 4, meta.source_rows)?;
    let mut counts = vec![0u32; HASHES];
    {
        let mut source = BufReader::new(File::open(blob)?);
        let mut compressed = Vec::new();
        let mut decoded = Vec::new();
        let mut block = Vec::new();
        for tracks in (0..offsets.len() - 1).step_by(TRACK_BLOCK) {
            check_cancel(cancel)?;
            let end = (tracks + TRACK_BLOCK).min(offsets.len() - 1);
            let start = offsets[tracks] as usize;
            let rows = offsets[end] as usize - start;
            let expected = rows.checked_mul(4).ok_or("Police block is too large")?;
            let mut size = [0; 4];
            source.read_exact(&mut size)?;
            let size = u32::from_le_bytes(size) as usize;
            if size == 0 || size > expected + expected / 100 + 1024 {
                return Err("Invalid police compressed block size".into());
            }
            compressed.resize(size, 0);
            source.read_exact(&mut compressed)?;
            decoded.clear();
            let mut decoder = ZlibDecoder::new(compressed.as_slice());
            (&mut decoder)
                .take((expected + 1) as u64)
                .read_to_end(&mut decoded)?;
            if decoded.len() != expected || decoder.total_in() != size as u64 {
                return Err("Invalid police index block".into());
            }
            block.clear();
            for bounds in offsets[tracks..=end].windows(2) {
                let mut value = 0u32;
                for index in bounds[0] as usize - start..bounds[1] as usize - start {
                    value = value.wrapping_add(u32::from_le_bytes([
                        decoded[index],
                        decoded[index + rows],
                        decoded[index + 2 * rows],
                        decoded[index + 3 * rows],
                    ]));
                    counts[(value as usize) & (HASHES - 1)] += 1;
                    block.extend_from_slice(&value.to_le_bytes());
                }
            }
            track.write_all(&block)?;
        }
        if source.read(&mut [0u8])? != 0 {
            return Err("Trailing police index data".into());
        }
    }
    track.flush()?;
    drop(track);

    let eligible = |count| meta.full_postings || count <= meta.cap;
    let mut candidate_offsets = Vec::with_capacity(HASHES + 1);
    candidate_offsets.push(0usize);
    for &count in &counts {
        let count = if eligible(count) { count as usize } else { 0 };
        candidate_offsets.push(candidate_offsets.last().ok_or("Missing offset")? + count);
    }
    if candidate_offsets[HASHES] != meta.stored_rows {
        return Err("Police candidate posting total differs".into());
    }
    let count_width = if meta.full_postings && counts.iter().all(|&n| n <= u16::MAX as u32) {
        2
    } else {
        4
    };
    let offset_width = if meta.full_postings && meta.stored_rows <= u32::MAX as usize {
        4
    } else {
        8
    };
    write_values(
        &root.join(format!("{prefix}{}", POSTINGS[4])),
        count_width,
        counts.len(),
        counts.iter().map(|&n| u64::from(n)),
    )?;
    write_values(
        &root.join(format!("{prefix}{}", POSTINGS[5])),
        offset_width,
        candidate_offsets.len(),
        candidate_offsets.iter().map(|&n| n as u64),
    )?;

    let track_file = File::open(track_path)?;
    let mut candidate_file = OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .open(root.join(format!("{prefix}{}", POSTINGS[6])))?;
    let candidate_header = write_header(&mut candidate_file, 4, meta.stored_rows)?;
    let data_bytes = meta
        .stored_rows
        .checked_mul(4)
        .ok_or("Police candidate file is too large")?;
    candidate_file.set_len((candidate_header + data_bytes) as u64)?;

    // Both handles refer to files in private staging. No other component
    // reads or changes these files until the installer publishes the directory.
    let track_map = unsafe { Mmap::map(&track_file)? };
    let mut candidate_map = unsafe { MmapMut::map_mut(&candidate_file)? };
    let track_data = track_map
        .get(track_header..)
        .ok_or("Missing police track data")?
        .as_chunks::<4>()
        .0;
    let candidate_data = candidate_map
        .get_mut(candidate_header..)
        .ok_or("Missing police candidate data")?
        .as_chunks_mut::<4>()
        .0;
    let mut cursor = candidate_offsets[..HASHES].to_vec();
    for (id, pair) in offsets.windows(2).enumerate() {
        if id % TRACK_BLOCK == 0 {
            check_cancel(cancel)?;
        }
        for &encoded in track_data
            .get(pair[0] as usize..pair[1] as usize)
            .ok_or("Invalid police track extent")?
        {
            let value = u32::from_le_bytes(encoded);
            let hash = value as usize & (HASHES - 1);
            if !eligible(counts[hash]) {
                continue;
            }
            let frame = value >> HASH_BITS;
            let index = cursor[hash];
            if frame >= 1 << meta.frame_bits || index >= candidate_offsets[hash + 1] {
                return Err("Invalid police frame or candidate extent".into());
            }
            candidate_data[index] = ((id as u32) << meta.frame_bits | frame).to_le_bytes();
            cursor[hash] += 1;
        }
    }
    if cursor != candidate_offsets[1..] {
        return Err("Incomplete police candidate index".into());
    }
    candidate_map.flush()?;
    Ok(())
}

pub(crate) fn write_header(writer: &mut impl Write, width: usize, len: usize) -> Result<usize> {
    let header = format!("{{'descr': '<u{width}', 'fortran_order': False, 'shape': ({len},), }}");
    // NumPy's v1 writer pads one-dimensional headers to a 64-byte boundary.
    let total = (10 + header.len() + 1).next_multiple_of(64);
    let size = total - 10;
    writer.write_all(b"\x93NUMPY\x01\x00")?;
    writer.write_all(&(size as u16).to_le_bytes())?;
    writer.write_all(header.as_bytes())?;
    writer.write_all(&vec![b' '; size - header.len() - 1])?;
    writer.write_all(b"\n")?;
    Ok(total)
}

pub(crate) fn write_values(
    path: &Path,
    width: usize,
    len: usize,
    values: impl Iterator<Item = u64>,
) -> Result<()> {
    let mut output = BufWriter::new(File::create(path)?);
    write_header(&mut output, width, len)?;
    for value in values {
        output.write_all(&value.to_le_bytes()[..width])?;
    }
    output.flush()?;
    Ok(())
}

fn verify_file(path: &Path, spec: &FileSpec, cancel: &AtomicBool) -> Result<()> {
    let file = File::open(path)?;
    if file.metadata()?.len() != spec.bytes {
        return Err(format!("Incorrect police resource size: {}", path.display()).into());
    }
    let mut hash = Sha256::new();
    copy_cancelled(file, &mut hash, cancel)?;
    if format!("{:x}", hash.finalize()) != spec.sha256 {
        return Err(format!("Incorrect police resource checksum: {}", path.display()).into());
    }
    Ok(())
}

pub fn copy_cancelled(
    mut input: impl Read,
    mut output: impl Write,
    cancel: &AtomicBool,
) -> Result<u64> {
    let mut total = 0u64;
    let mut buffer = vec![0; 1024 * 1024];
    loop {
        check_cancel(cancel)?;
        let size = input.read(&mut buffer)?;
        if size == 0 {
            return Ok(total);
        }
        output.write_all(&buffer[..size])?;
        total += size as u64;
    }
}

fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        return Err("安装已取消。".into());
    }
    Ok(())
}

#[cfg(test)]
mod pack_layout_tests {
    use super::*;

    /// `restore_police` 要还原三张库，打包清单必须把它们三个 `.zst` 都带上。
    #[test]
    fn the_packed_list_carries_every_database_restore_police_writes() {
        for name in [
            "police/unified.tracks.sqlite",
            "police/unified.subtitles.zh-Hans.sqlite",
            "police/police-metadata.sqlite",
        ] {
            let prefix = name.trim_end_matches("tracks.sqlite");
            let blob = format!("{name}.zst");
            let listed = POLICE_PACKED.iter().any(|template| {
                let expanded = template.replace("{stem}", "unified");
                expanded == blob
                    // `{stem}` only labels the per-stem names; the metadata blob
                    // is fixed. Anything else must match literally.
                    || format!(".distribution/{blob}") == expanded
                    || (template.starts_with(".distribution/police/")
                        && blob.ends_with(expanded.trim_start_matches(".distribution/")))
            });
            assert!(
                listed,
                "{name}.zst 不在 POLICE_PACKED 里，restore_police 会 os error 2（prefix {prefix}）"
            );
        }
    }

    #[test]
    fn every_police_list_expands_the_stem_placeholder() {
        for list in [
            &POLICE_PACKED[..],
            &POLICE_EXPANDED[..],
            &POLICE_CORE[..],
            &POLICE_OPTIONAL[..],
        ] {
            for template in list {
                let filled = template.replace("{stem}", "unified");
                assert!(!filled.contains("{stem}"));
                assert!(!filled.is_empty());
            }
        }
    }

    #[test]
    fn npc_packed_list_carries_every_file_restore_npc_reads() {
        for name in [
            ".distribution/npc/track-postings.delta.zlib",
            ".distribution/npc/track-postings.index.json",
            ".distribution/npc/track-postings.offsets.npy",
            ".distribution/npc/postings.index.json",
            ".distribution/recipe.json",
            "prepare-needed.txt",
        ] {
            assert!(NPC_PACKED.contains(&name), "{name} missing from NPC_PACKED");
        }
    }

    #[test]
    fn asset_ids_preserve_known_ids_and_disambiguate_within_bank_collisions() {
        assert_eq!(
            police_asset_ids(3, &[0x0a, 0x2f, 0x0a]),
            vec![
                "audio_3_0000000a_s00000".to_string(),
                "audio_3_0000002f".to_string(),
                "audio_3_0000000a_s00002".to_string(),
            ]
        );
        assert_eq!(police_asset_ids(0, &[]), Vec::<String>::new());
    }
}
