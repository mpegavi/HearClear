//! Apply an upstream data-only update (`subtitle-update/`) to an installed police pack.
//!
//! Upstream publishes two shapes of police data: the full database zip
//! (`LocalizationPlus-Database-Police-<date>.zip`, ~2 GB) and a small
//! **upgrade package** (`*-Upgrade.zip`, ~67 MB) whose `subtitle-update/`
//! directory holds a `delta.json` plus zlib payloads. The upgrade carries only
//! what changed — a few append blobs on the arrays, a handful of SQLite pages,
//! and re-serialised JSON — and is applied on top of the installed pack.
//!
//! This module mirrors `scripts/gamesub/subtitle-update/install_police_update.py`
//! exactly:
//!
//! * every `base` file is verified (size + SHA-256) before anything is written;
//! * `append` = `payload[..new_header] + base[old_header..] + payload[new_header..]`;
//! * `raw`    = the payload bytes verbatim;
//! * `pages`  = patch selected SQLite pages by page number;
//! * `rebuild`= regenerate `postings.{counts,offsets,packed}.npy` from the new
//!   `track-postings.*` arrays (`prepare_resources.rebuild_candidate`);
//! * every `target` file is verified (size + SHA-256) after it is written.
//!
//! Nothing here touches the network or the installed pack: the caller stages a
//! sibling directory and swaps it in only once [`apply`] returns.

use crate::{
    compact::Npy,
    library::read_json,
    resource_prepare::{write_header, write_values, CandidateMeta},
    Result,
};
use flate2::read::ZlibDecoder;
use memmap2::MmapMut;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, Write},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

const PAYLOAD_LIMIT: u64 = 64 << 20;
const PAGE_SIZES: [u64; 8] = [512, 1024, 2048, 4096, 8192, 16384, 32768, 65536];
/// Files whose content is produced by `rebuild`, not shipped in the payload.
const REBUILD: [&str; 3] = [
    "postings.counts.npy",
    "postings.offsets.npy",
    "postings.packed.npy",
];

#[derive(Clone, Deserialize)]
pub struct Spec {
    pub bytes: u64,
    pub sha256: String,
}

#[derive(Clone, Deserialize)]
pub struct Entry {
    pub operation: String,
    pub base: Spec,
    pub target: Spec,
    #[serde(default)]
    pub payload_bytes: u64,
    #[serde(default)]
    pub blob: Option<Spec>,
    #[serde(default)]
    pub old_header: u64,
    #[serde(default)]
    pub new_header: u64,
    #[serde(default)]
    pub page_size: Option<u64>,
}

#[derive(Deserialize)]
pub struct Package {
    pub baseline: String,
    pub revision: String,
    pub files: BTreeMap<String, Entry>,
}

/// Where a package's `delta.json` and `payload/` live.
pub fn package_root(dir: &Path) -> std::path::PathBuf {
    if dir.join("subtitle-update/delta.json").is_file() {
        dir.join("subtitle-update")
    } else {
        dir.to_path_buf()
    }
}

pub fn read_package(dir: &Path) -> Result<Package> {
    let root = package_root(dir);
    let package: Package = read_json(&root.join("delta.json"))?;
    if package.files.is_empty() {
        return Err("Upgrade package lists no files".into());
    }
    for (name, entry) in &package.files {
        let expected = expected_operation(name);
        let Some(expected) = expected else {
            return Err(format!("Unsupported upgrade file: {name}").into());
        };
        if entry.operation != expected {
            return Err(format!("Upgrade file {name} has operation {}", entry.operation).into());
        }
        if !is_rebuild(name) {
            let blob = entry
                .blob
                .as_ref()
                .ok_or_else(|| format!("Upgrade file {name} has no payload"))?;
            if blob.bytes == 0 || entry.payload_bytes == 0 || entry.payload_bytes > PAYLOAD_LIMIT {
                return Err(format!("Upgrade file {name} has an impossible payload size").into());
            }
        }
    }
    Ok(package)
}

/// 判定"这个文件由重建产生、包里没有载荷"。
///
/// 不能写成 `name.ends_with("postings.offsets.npy")`：`unified.track-postings.
/// offsets.npy` 也以它结尾，于是 track-postings 的三个 append 项会被当成重建
/// 目标跳过——文件永远不写出来，后面重建时直接找不到。
fn is_rebuild(name: &str) -> bool {
    let bare = name.trim_start_matches("police/");
    let after = bare.strip_prefix("unified.").unwrap_or(bare);
    REBUILD.contains(&after)
}

fn expected_operation(name: &str) -> Option<&'static str> {
    let bare = name.trim_start_matches("police/");
    let after = bare.strip_prefix("unified.")?;
    Some(match after {
        "dct.entries.npy"
        | "dct.packets.bin"
        | "spectral.entries.npy"
        | "spectral.packets.bin"
        | "track-postings.offsets.npy"
        | "track-postings.packed.npy" => "append",
        "dct.templates.json"
        | "spectral.templates.json"
        | "postings.index.json"
        | "track-postings.index.json" => "raw",
        "tracks.sqlite" | "subtitles.zh-Hans.sqlite" => "pages",
        "postings.counts.npy" | "postings.offsets.npy" | "postings.packed.npy" => "rebuild",
        _ => return None,
    })
}

/// Apply `package` on top of the police directory `source` (the folder holding
/// `unified.*`), writing a complete replacement into `dest`.
pub fn apply(
    package: &Package,
    package_dir: &Path,
    source: &Path,
    dest: &Path,
    cancel: &AtomicBool,
    status: &dyn Fn(String),
) -> Result<()> {
    let root = package_root(package_dir);
    let marker = read_json::<serde_json::Value>(&source.join("unified.postings.index.json"))?;
    let revision = marker
        .get("audio_revision")
        .and_then(|value| value.as_str())
        .unwrap_or_default();
    if revision != package.baseline {
        return Err(format!(
            "这份警频库的版本是 {}，增量更新要求 {}。请先装对应底库。",
            if revision.is_empty() {
                "未知"
            } else {
                revision
            },
            &package.baseline[..package.baseline.len().min(12)]
        )
        .into());
    }
    status("正在核对底库文件…".into());
    for (name, entry) in &package.files {
        verify(&source.join(name), &entry.base, cancel)?;
    }

    fs::create_dir_all(dest)?;
    status("正在为更新后的警频库留出文件…".into());
    // Everything the update does not rewrite is linked through, so the new
    // directory is complete without copying the 2.3 GB metadata database.
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let name = entry.file_name();
        let name_str = name.to_string_lossy().to_string();
        // 清单本身不能硬链接：调用方随后要覆写它，硬链接会把旧目录的清单
        // 一起改掉（同一个 inode），旧版本的版本号就被悄悄改写成了新版本。
        if package.files.contains_key(&name_str)
            || name_str == "resources-before-update.json"
            || name_str == "resources.json"
        {
            continue;
        }
        let target = dest.join(&name);
        if fs::hard_link(entry.path(), &target).is_err() {
            fs::copy(entry.path(), &target)?;
        }
    }

    let payload_dir = root.join("payload");
    for (name, entry) in &package.files {
        if is_rebuild(name) {
            continue;
        }
        check_cancel(cancel)?;
        status(format!("正在应用增量 · {name}"));
        let blob = payload_dir.join(format!("{name}.zlib"));
        apply_entry(&blob, entry, &source.join(name), &dest.join(name), cancel)?;
        verify(&dest.join(name), &entry.target, cancel)?;
    }

    status("正在重建警频索引…".into());
    rebuild(dest, cancel)?;
    for suffix in REBUILD {
        let name = format!("unified.{suffix}");
        let entry = package
            .files
            .get(&name)
            .ok_or("Upgrade package is missing its index targets")?;
        verify(&dest.join(&name), &entry.target, cancel)?;
    }
    Ok(())
}

fn apply_entry(
    blob: &Path,
    entry: &Entry,
    old: &Path,
    out: &Path,
    cancel: &AtomicBool,
) -> Result<()> {
    let spec = entry.blob.as_ref().ok_or("Upgrade entry has no payload")?;
    verify(blob, spec, cancel)?;
    let mut data = Vec::with_capacity(entry.payload_bytes as usize);
    let mut decoder = ZlibDecoder::new(File::open(blob)?);
    (&mut decoder)
        .take(entry.payload_bytes + 1)
        .read_to_end(&mut data)?;
    if data.len() as u64 != entry.payload_bytes {
        return Err("Upgrade payload decompressed to the wrong size".into());
    }
    if decoder.total_in() != spec.bytes {
        return Err("Upgrade payload left unused compressed bytes".into());
    }
    let mut file = OpenOptions::new().write(true).create_new(true).open(out)?;
    match entry.operation.as_str() {
        "raw" => file.write_all(&data)?,
        "append" => {
            let a = entry.old_header as usize;
            let b = entry.new_header as usize;
            if a > 4096 || b > data.len().min(4096) {
                return Err("Upgrade array header is out of range".into());
            }
            file.write_all(&data[..b])?;
            let mut source = File::open(old)?;
            source.seek(std::io::SeekFrom::Start(a as u64))?;
            crate::resource_prepare::copy_cancelled(&mut source, &mut file, cancel)?;
            file.write_all(&data[b..])?;
        }
        "pages" => {
            let size = entry.page_size.unwrap_or(0);
            let total = entry.target.bytes;
            if !PAGE_SIZES.contains(&size)
                || total % size != 0
                || (data.len() as u64) % (4 + size) != 0
            {
                return Err("Upgrade database pages are malformed".into());
            }
            let stride = (4 + size) as usize;
            let mut pages: BTreeMap<u32, &[u8]> = BTreeMap::new();
            for chunk in data.chunks_exact(stride) {
                let number = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                if pages.insert(number, &chunk[4..]).is_some() || u64::from(number) >= total / size
                {
                    return Err("Upgrade repeats or invents a database page".into());
                }
            }
            let mut source = File::open(old)?;
            let mut page = vec![0u8; size as usize];
            for number in 0..total / size {
                // 目标库往往比底库多出几页（新字幕），底库读到头之后的那几页
                // 必须由增量自己给出；`read_exact` 在这种情况下会直接报
                // UnexpectedEof，把整次更新打断。
                // 必须每个页号都从底库读一次，否则被增量覆盖的页不会推进
                // 读指针，后面所有未改动的页都会错位。
                let mut filled = 0usize;
                while filled < page.len() {
                    let read = source.read(&mut page[filled..])?;
                    if read == 0 {
                        break;
                    }
                    filled += read;
                }
                let row: &[u8] = match pages.get(&(number as u32)) {
                    Some(row) => row,
                    None => {
                        if filled != page.len() {
                            return Err("增量缺少数据库页".into());
                        }
                        page.as_slice()
                    }
                };
                file.write_all(row)?;
            }
        }
        other => return Err(format!("Unsupported upgrade operation: {other}").into()),
    }
    file.flush()?;
    file.sync_all()?;
    Ok(())
}

/// Rebuild `postings.{counts,offsets,packed}.npy` from the updated per-track
/// arrays in `dir`. The arithmetic is `prepare_resources.rebuild_candidate`:
/// a hash whose global count exceeds `cap` (when the index is not `full`) is
/// dropped whole, and the surviving rows are regrouped by hash preserving the
/// order they had in the track array.
fn rebuild(dir: &Path, cancel: &AtomicBool) -> Result<()> {
    let meta: CandidateMeta = read_json(&dir.join("unified.postings.index.json"))?;
    let offsets = Npy::open(&dir.join("unified.track-postings.offsets.npy"), &[4])?;
    let count = usize::try_from(offsets.values())?;
    let offsets = offsets.read_all(count)?;
    if !(1..=12).contains(&meta.frame_bits)
        || meta.cap == 0
        || offsets.len() < 2
        || offsets[0] != 0
        || offsets.last().copied() != Some(meta.source_rows as u64)
        || offsets.windows(2).any(|pair| pair[0] > pair[1])
    {
        return Err("Invalid upgrade track offsets".into());
    }
    let mut packed = Npy::open(&dir.join("unified.track-postings.packed.npy"), &[4])?;
    if packed.values() != meta.source_rows as u64 {
        return Err("Upgrade track array length differs from its index".into());
    }

    let mut counts = vec![0u32; crate::compact::HASHES];
    let mut read = 0usize;
    let total = meta.source_rows;
    while read < total {
        check_cancel(cancel)?;
        let take = (total - read).min(1 << 20);
        let chunk = packed.read_u32_range(read as u64, take)?;
        for &value in &chunk {
            counts[(value as usize) & (crate::compact::HASHES - 1)] += 1;
        }
        read += take;
    }

    let eligible = |count: u32| meta.full_postings || count <= meta.cap;
    let mut candidate = Vec::with_capacity(crate::compact::HASHES + 1);
    candidate.push(0usize);
    for &n in &counts {
        let n = if eligible(n) { n as usize } else { 0 };
        candidate.push(candidate.last().copied().ok_or("Missing offset")? + n);
    }
    if candidate[crate::compact::HASHES] != meta.stored_rows {
        return Err("Upgrade candidate row total differs from the manifest".into());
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
        &dir.join("unified.postings.counts.npy"),
        count_width,
        counts.len(),
        counts.iter().map(|&n| u64::from(n)),
    )?;
    write_values(
        &dir.join("unified.postings.offsets.npy"),
        offset_width,
        candidate.len(),
        candidate.iter().map(|&n| n as u64),
    )?;

    let out_path = dir.join("unified.postings.packed.npy");
    let mut out = OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .open(&out_path)?;
    let header = write_header(&mut out, 4, meta.stored_rows)?;
    out.set_len((header + meta.stored_rows * 4) as u64)?;
    let mut map = unsafe { MmapMut::map_mut(&out)? };
    let data: &mut [u8] = map
        .get_mut(header..)
        .ok_or("Missing upgrade candidate data")?;
    let mut cursor = candidate[..crate::compact::HASHES].to_vec();
    let tracks = offsets.len() - 1;
    let mut track = 0usize;
    while track < tracks {
        check_cancel(cancel)?;
        let last = (track + 4096).min(tracks);
        let begin = offsets[track] as usize;
        let stop = offsets[last] as usize;
        let rows = packed.read_u32_range(begin as u64, stop - begin)?;
        let mut position = 0usize;
        for id in track..last {
            let len = (offsets[id + 1] - offsets[id]) as usize;
            for &value in &rows[position..position + len] {
                let hash = value as usize & (crate::compact::HASHES - 1);
                if !eligible(counts[hash]) {
                    continue;
                }
                let slot = cursor[hash];
                if slot >= candidate[hash + 1] {
                    return Err("Upgrade candidate index overflowed".into());
                }
                let encoded = (id as u32) << meta.frame_bits | value >> crate::compact::HASH_BITS;
                data[slot * 4..slot * 4 + 4].copy_from_slice(&encoded.to_le_bytes());
                cursor[hash] = slot + 1;
            }
            position += len;
        }
        track = last;
    }
    if cursor != candidate[1..] {
        return Err("Incomplete upgrade candidate index".into());
    }
    map.flush()?;
    Ok(())
}

fn verify(path: &Path, spec: &Spec, cancel: &AtomicBool) -> Result<()> {
    let file = File::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
    if file.metadata()?.len() != spec.bytes {
        return Err(format!("{} 大小与升级清单不符。", path.display()).into());
    }
    let mut sha = Sha256::new();
    crate::resource_prepare::copy_cancelled(file, &mut sha, cancel)?;
    if format!("{:x}", sha.finalize()) != spec.sha256 {
        return Err(format!("{} 的 SHA-256 与升级清单不符。", path.display()).into());
    }
    Ok(())
}

fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        return Err("安装已取消。".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{write::ZlibEncoder, Compression};
    use std::path::{Path, PathBuf};

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hc-upgrade-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("scratch");
        dir
    }

    fn digest(path: &Path) -> (u64, String) {
        let bytes = fs::read(path).expect("read");
        (bytes.len() as u64, format!("{:x}", Sha256::digest(&bytes)))
    }

    fn spec(path: &Path) -> Spec {
        let (bytes, sha256) = digest(path);
        Spec { bytes, sha256 }
    }

    fn npy(path: &Path, values: &[u64]) {
        write_values(path, 4, values.len(), values.iter().copied()).expect("npy");
    }

    fn npy8(path: &Path, values: &[u64]) {
        write_values(path, 8, values.len(), values.iter().copied()).expect("npy");
    }

    fn payload(path: &Path, bytes: &[u8]) -> Spec {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(bytes).expect("compress");
        let blob = encoder.finish().expect("finish");
        fs::write(path, &blob).expect("payload");
        spec(path)
    }

    /// 3 行/轨 × 2 轨，哈希 1/2/3 各出现两次，cap 足够，所以 rebuilt 索引只换分组。
    fn base_pack(root: &Path, revision: &str) -> Vec<u64> {
        fs::create_dir_all(root).expect("base");
        let rows = vec![
            (1u64 << 20) | 1,
            (2 << 20) | 2,
            (3 << 20) | 1,
            (1 << 20) | 2,
            (2 << 20) | 3,
            (3 << 20) | 2,
        ];
        npy(&root.join("unified.track-postings.offsets.npy"), &[0, 3, 6]);
        npy(&root.join("unified.track-postings.packed.npy"), &rows);
        npy(&root.join("unified.postings.counts.npy"), &[9, 9, 9]);
        npy(&root.join("unified.postings.offsets.npy"), &[0, 9, 9, 9]);
        npy(&root.join("unified.postings.packed.npy"), &[9, 9, 9]);
        fs::write(
            root.join("unified.postings.index.json"),
            format!(
                "{{\"cap\":4,\"frame_bits\":10,\"source_rows\":6,\"stored_rows\":6,\
                 \"full_postings\":false,\"audio_revision\":\"{revision}\"}}"
            ),
        )
        .expect("meta");
        fs::write(root.join("unified.dct.templates.json"), b"{\"v\":1}\n").expect("raw");
        fs::write(root.join("unified.engine.json"), b"engine").expect("engine");
        rows
    }

    fn expected_index(dir: &Path) {
        // counts 1/2/3 = 2/3/1, everything else 0; rows regrouped by hash.
        let mut counts = vec![0u64; crate::compact::HASHES];
        counts[1] = 2;
        counts[2] = 3;
        counts[3] = 1;
        let mut offsets = vec![0u64; crate::compact::HASHES + 1];
        for hash in 0..crate::compact::HASHES {
            offsets[hash + 1] = offsets[hash] + counts[hash];
        }
        npy(&dir.join("counts.npy"), &counts);
        npy8(&dir.join("offsets.npy"), &offsets);
        npy(&dir.join("packed.npy"), &[1, 3, 2, 1025, 1027, 1026]);
    }

    #[test]
    fn an_upgrade_rewrites_the_files_it_names_and_rebuilds_the_index() {
        let dir = scratch("apply");
        let base = dir.join("base");
        base_pack(&base, "BASE");
        let package = dir.join("package");
        let payloads = package.join("payload");
        fs::create_dir_all(&payloads).expect("payload dir");

        let expected = dir.join("expected");
        fs::create_dir_all(&expected).expect("expected");
        expected_index(&expected);

        let raw_new = b"{\"v\":2}\n";
        fs::write(dir.join("raw.new"), raw_new).expect("raw new");
        let blob = payload(&payloads.join("unified.dct.templates.json.zlib"), raw_new);

        let offsets_in = base.join("unified.track-postings.offsets.npy");
        let _ = offsets_in;
        let mut files = serde_json::Map::new();
        for (name, source) in [
            ("unified.postings.counts.npy", "counts.npy"),
            ("unified.postings.offsets.npy", "offsets.npy"),
            ("unified.postings.packed.npy", "packed.npy"),
        ] {
            let target = spec(&expected.join(source));
            let base_spec = spec(&base.join(name));
            files.insert(
                name.to_string(),
                serde_json::json!({
                    "operation": "rebuild",
                    "base": {"bytes": base_spec.bytes, "sha256": base_spec.sha256},
                    "target": {"bytes": target.bytes, "sha256": target.sha256},
                }),
            );
        }
        let raw_base = spec(&base.join("unified.dct.templates.json"));
        let raw_target = spec(&dir.join("raw.new"));
        files.insert(
            "unified.dct.templates.json".into(),
            serde_json::json!({
                "operation": "raw",
                "base": {"bytes": raw_base.bytes, "sha256": raw_base.sha256},
                "target": {"bytes": raw_target.bytes, "sha256": raw_target.sha256},
                "payload_bytes": raw_new.len(),
                "blob": {"bytes": blob.bytes, "sha256": blob.sha256},
            }),
        );
        fs::write(
            package.join("delta.json"),
            serde_json::json!({"baseline": "BASE", "revision": "NEW", "files": files}).to_string(),
        )
        .expect("delta");

        let opened = read_package(&package).expect("package");
        let dest = dir.join("dest");
        let cancel = AtomicBool::new(false);
        apply(&opened, &package, &base, &dest, &cancel, &|_| {}).expect("apply");

        assert_eq!(
            fs::read(dest.join("unified.dct.templates.json")).unwrap(),
            raw_new
        );
        assert_eq!(
            fs::read(dest.join("unified.engine.json")).unwrap(),
            b"engine"
        );
        for (name, source) in [
            ("unified.postings.counts.npy", "counts.npy"),
            ("unified.postings.offsets.npy", "offsets.npy"),
            ("unified.postings.packed.npy", "packed.npy"),
        ] {
            assert_eq!(
                digest(&dest.join(name)),
                digest(&expected.join(source)),
                "{name} differs"
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_upgrade_refuses_a_pack_from_another_base() {
        let dir = scratch("base");
        let base = dir.join("base");
        base_pack(&base, "SOMETHING-ELSE");
        let package = dir.join("package");
        fs::create_dir_all(package.join("payload")).expect("payload");
        fs::write(
            package.join("delta.json"),
            serde_json::json!({"baseline": "BASE", "revision": "NEW", "files": {
                "unified.dct.templates.json": {
                    "operation": "raw",
                    "base": {"bytes": 8, "sha256": "0".repeat(64)},
                    "target": {"bytes": 8, "sha256": "0".repeat(64)},
                    "payload_bytes": 8,
                    "blob": {"bytes": 8, "sha256": "0".repeat(64)}
                }
            }})
            .to_string(),
        )
        .expect("delta");
        let opened = read_package(&package).expect("package");
        let error = apply(
            &opened,
            &package,
            &base,
            &dir.join("dest"),
            &AtomicBool::new(false),
            &|_| {},
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("增量更新要求"), "{error}");
        let _ = fs::remove_dir_all(&dir);
    }

    /// 对真包做几何自检：不需要 2 GB 底库，也能验证每段增量的长度算式。
    #[test]
    fn the_upstream_upgrade_package_describes_itself() {
        let Ok(dir) = std::env::var("HEARCLEAR_UPGRADE_PACKAGE") else {
            return;
        };
        let package = read_package(Path::new(&dir)).expect("package");
        assert_eq!(package.files.len(), 15);
        let root = package_root(Path::new(&dir));
        let mut appended = 0;
        for (name, entry) in &package.files {
            if entry.operation == "rebuild" {
                continue;
            }
            let blob = fs::read(root.join("payload").join(format!("{name}.zlib"))).expect("blob");
            let mut data = Vec::new();
            ZlibDecoder::new(blob.as_slice())
                .read_to_end(&mut data)
                .expect("inflate");
            assert_eq!(data.len() as u64, entry.payload_bytes, "{name}");
            match entry.operation.as_str() {
                "append" => {
                    assert_eq!(
                        entry.base.bytes - entry.old_header + entry.payload_bytes,
                        entry.target.bytes,
                        "{name}"
                    );
                    appended += 1;
                }
                "raw" => assert_eq!(entry.payload_bytes, entry.target.bytes, "{name}"),
                "pages" => {
                    let size = entry.page_size.expect("page size");
                    assert!(PAGE_SIZES.contains(&size), "{name}");
                    assert_eq!(entry.target.bytes % size, 0, "{name}");
                    assert_eq!((data.len() as u64) % (4 + size), 0, "{name}");
                    for chunk in data.chunks_exact((4 + size) as usize) {
                        let page = u32::from_le_bytes(chunk[..4].try_into().unwrap());
                        assert!((page as u64) < entry.target.bytes / size, "{name}");
                    }
                }
                other => panic!("unexpected {other}"),
            }
        }
        assert_eq!(appended, 6);
    }

    /// 端到端：用真发版整包走安装器的还原路径，再套真增量包。
    /// 需要 `HEARCLEAR_UPGRADE_E2E=<警频整包 zip>`、`HEARCLEAR_UPGRADE_PACKAGE=<升级包目录>`。
    #[test]
    fn the_real_base_package_accepts_the_real_upgrade() {
        let (Ok(archive), Ok(package_dir)) = (
            std::env::var("HEARCLEAR_UPGRADE_E2E"),
            std::env::var("HEARCLEAR_UPGRADE_PACKAGE"),
        ) else {
            return;
        };
        let dir = scratch("e2e");
        let base = dir.join("base");
        fs::create_dir_all(&base).unwrap();
        let mut zip = zip::ZipArchive::new(File::open(&archive).unwrap()).unwrap();
        for index in 0..zip.len() {
            let mut entry = zip.by_index(index).unwrap();
            let Some(name) = entry.enclosed_name() else {
                continue;
            };
            let text = name.to_string_lossy().replace('\\', "/");
            let Some(relative) = text.strip_prefix("GameSub/") else {
                continue;
            };
            if relative.is_empty() || entry.is_dir() {
                continue;
            }
            let target = base.join(relative);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            let mut out = File::create(&target).unwrap();
            std::io::copy(&mut entry, &mut out).unwrap();
        }
        let cancel = AtomicBool::new(false);
        crate::resource_prepare::restore_police(&base, &cancel, &|step| eprintln!("{step}"))
            .unwrap();
        assert!(
            base.join(".distribution").exists(),
            "还原本应保留 .distribution 供核对"
        );

        let package = read_package(Path::new(&package_dir)).unwrap();
        let police = base.join("police");
        for (name, entry) in &package.files {
            let (bytes, sha) = digest(&police.join(name));
            assert_eq!(
                (bytes, sha.as_str()),
                (entry.base.bytes, entry.base.sha256.as_str()),
                "还原后的 {name} 与增量清单的底库不符"
            );
        }
        let dest = dir.join("dest/police");
        fs::create_dir_all(&dest).unwrap();
        apply(
            &package,
            Path::new(&package_dir),
            &police,
            &dest,
            &cancel,
            &|step| eprintln!("{step}"),
        )
        .expect("真增量包应该能套在真底库上");
    }
}
