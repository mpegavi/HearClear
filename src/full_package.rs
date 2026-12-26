//! 从上游「完整版」分卷 ZIP64 包中按需读取资源。
//!
//! 完整版把程序、界面和四个识别库放在同一个几 GB 的 ZIP 里，分成
//! `.zip.001`、`.zip.002`…… 几个分卷。资源目录和中央目录都很小，先用 HTTP
//! Range 读出来，就能知道每个库修订号、大小以及每个文件在分卷里的准确位置；
//! 真正安装时只下载所选识别库需要的条目，不必把整个程序包拖下来。
//!
//! 这里只放纯解析和校验逻辑（`Fetcher` 负责网络），所以能在所有平台上测试。

use crate::{
    release_catalog::{Fetcher, Pack},
    Result,
};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

const EOCD_SIG: &[u8; 4] = b"PK\x05\x06";
const ZIP64_LOCATOR_SIG: &[u8; 4] = b"PK\x06\x07";
const ZIP64_EOCD_SIG: &[u8; 4] = b"PK\x06\x06";
const CENTRAL_SIG: &[u8; 4] = b"PK\x01\x02";
const LOCAL_SIG: &[u8; 4] = b"PK\x03\x04";
/// 尾部搜索范围：ZIP64 中央目录写在末尾，普通 zip 的注释也远小于这个数。
const TAIL_PROBE: u64 = 200_000;
/// 中央目录上限，防止错误的偏移量让内存爆掉。
const MAX_CENTRAL_DIRECTORY: u64 = 64 << 20;
/// `read_entry` 只用于 `resources.json` 这种小文件。
const MAX_SMALL_ENTRY: u64 = 32 << 20;

/// 一个分卷文件。
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BundlePart {
    pub name: String,
    pub url: String,
    pub size: u64,
}

/// 中央目录里的一个条目。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZipEntry {
    pub name: String,
    pub method: u16,
    pub crc32: u32,
    pub compressed: u64,
    pub uncompressed: u64,
    pub header_offset: u64,
}

impl ZipEntry {
    pub fn is_directory(&self) -> bool {
        self.name.ends_with('/')
    }
}

/// 一段绝对偏移落在某个分卷里的本地范围（`start`/`end` 都是从该分卷开头
/// 算起的字节偏移，`end` 含端点，正好给 curl `--range` 用）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RangePiece {
    pub part: usize,
    pub start: u64,
    pub end: u64,
}

impl RangePiece {
    pub fn len(&self) -> u64 {
        self.end - self.start + 1
    }

    pub fn is_empty(&self) -> bool {
        false
    }
}

/// 把完整 ZIP 里的绝对区间 `[offset, offset + len)` 映射到各分卷的本地范围。
pub fn range_pieces(parts: &[BundlePart], offset: u64, len: u64) -> Result<Vec<RangePiece>> {
    if len == 0 {
        return Ok(Vec::new());
    }
    let total = total_size(parts)?;
    let end = offset
        .checked_add(len)
        .filter(|end| *end <= total)
        .ok_or("读取范围超出完整包。")?;
    let mut pieces = Vec::new();
    let mut part_start = 0u64;
    for (index, part) in parts.iter().enumerate() {
        let part_end = part_start + part.size;
        let span_start = offset.max(part_start);
        let span_end = end.min(part_end);
        if span_start < span_end {
            pieces.push(RangePiece {
                part: index,
                start: span_start - part_start,
                end: span_end - part_start - 1,
            });
        }
        if part_end >= end {
            break;
        }
        part_start = part_end;
    }
    if pieces.is_empty() {
        return Err("读取范围超出完整包。".into());
    }
    Ok(pieces)
}

fn total_size(parts: &[BundlePart]) -> Result<u64> {
    if parts.is_empty() {
        return Err("完整包没有分卷。".into());
    }
    if parts.iter().any(|part| part.size == 0) {
        return Err("完整包分卷大小无效。".into());
    }
    parts.iter().try_fold(0u64, |total, part| {
        total
            .checked_add(part.size)
            .ok_or_else(|| "完整包体积超出范围。".into())
    })
}

/// 按绝对偏移读取一段数据，跨分卷时逐段取回并拼接。
pub fn read_span<F: Fetcher + ?Sized>(
    fetcher: &mut F,
    parts: &[BundlePart],
    offset: u64,
    len: u64,
) -> Result<Vec<u8>> {
    let pieces = range_pieces(parts, offset, len)?;
    let mut out = Vec::with_capacity(len.min(64 << 20) as usize);
    for piece in pieces {
        let url = &parts[piece.part].url;
        let bytes = fetcher.range(url, piece.start, piece.end)?;
        if bytes.len() as u64 != piece.len() {
            return Err(format!(
                "完整包分卷 {} 返回的长度不对（期望 {}，收到 {}）。",
                parts[piece.part].name,
                piece.len(),
                bytes.len()
            )
            .into());
        }
        out.extend_from_slice(&bytes);
    }
    Ok(out)
}

/// 已经解析出中央目录的远端分卷 ZIP。
#[derive(Clone, Debug)]
pub struct RemoteArchive {
    parts: Vec<BundlePart>,
    total: u64,
    entries: Vec<ZipEntry>,
    by_name: BTreeMap<String, usize>,
}

impl RemoteArchive {
    /// 读取末尾记录、ZIP64 记录和中央目录。只发少量小范围请求。
    pub fn open<F: Fetcher + ?Sized>(fetcher: &mut F, parts: &[BundlePart]) -> Result<Self> {
        let total = total_size(parts)?;
        if total < 22 {
            return Err("完整包不完整。".into());
        }
        let tail_len = total.min(TAIL_PROBE);
        let tail = read_span(fetcher, parts, total - tail_len, tail_len)?;
        let eocd_pos = find_eocd(&tail).ok_or("完整包末尾找不到 ZIP 目录记录。")?;
        let eocd = &tail[eocd_pos..];
        let disk = u16_at(eocd, 4)?;
        let cd_disk = u16_at(eocd, 6)?;
        if disk != 0 || cd_disk != 0 {
            return Err("不支持带磁盘编号的分卷 ZIP。".into());
        }
        let mut cd_size = u32_at(eocd, 12)? as u64;
        let mut cd_offset = u32_at(eocd, 16)? as u64;
        let entries_on_disk = u16_at(eocd, 8)?;
        let total_entries = u16_at(eocd, 10)?;
        let needs_zip64 = cd_size == 0xFFFF_FFFF
            || cd_offset == 0xFFFF_FFFF
            || entries_on_disk == 0xFFFF
            || total_entries == 0xFFFF;
        if needs_zip64 {
            let eocd_abs = total - tail_len + eocd_pos as u64;
            if eocd_abs < 20 {
                return Err("完整包缺少 ZIP64 定位记录。".into());
            }
            let locator = read_span(fetcher, parts, eocd_abs - 20, 20)?;
            if &locator[..4] != ZIP64_LOCATOR_SIG {
                return Err("完整包缺少 ZIP64 定位记录。".into());
            }
            let record_offset = u64_at(&locator, 8)?;
            let record = read_span(fetcher, parts, record_offset, 56)?;
            if &record[..4] != ZIP64_EOCD_SIG {
                return Err("完整包的 ZIP64 目录记录损坏。".into());
            }
            cd_size = u64_at(&record, 40)?;
            cd_offset = u64_at(&record, 48)?;
        }
        if cd_size == 0 || cd_size > MAX_CENTRAL_DIRECTORY {
            return Err("完整包中央目录大小异常。".into());
        }
        if cd_offset.checked_add(cd_size).is_none_or(|end| end > total) {
            return Err("完整包中央目录超出文件范围。".into());
        }
        let directory = read_span(fetcher, parts, cd_offset, cd_size)?;
        let entries = parse_central_directory(&directory)?;
        if entries.is_empty() {
            return Err("完整包里没有任何文件。".into());
        }
        let by_name = entries
            .iter()
            .enumerate()
            .map(|(index, entry)| (entry.name.clone(), index))
            .collect();
        Ok(Self {
            parts: parts.to_vec(),
            total,
            entries,
            by_name,
        })
    }

    pub fn entries(&self) -> &[ZipEntry] {
        &self.entries
    }

    pub fn entry(&self, name: &str) -> Option<&ZipEntry> {
        self.by_name.get(name).map(|index| &self.entries[*index])
    }

    pub fn parts(&self) -> &[BundlePart] {
        &self.parts
    }

    /// 读本地文件头，算出条目压缩数据在完整 ZIP 里的起始偏移。
    pub fn data_offset<F: Fetcher + ?Sized>(
        &self,
        fetcher: &mut F,
        entry: &ZipEntry,
    ) -> Result<u64> {
        let header = read_span(fetcher, &self.parts, entry.header_offset, 30)?;
        if &header[..4] != LOCAL_SIG {
            return Err(format!("{} 的本地文件头损坏。", entry.name).into());
        }
        let name_len = u16_at(&header, 26)? as u64;
        let extra_len = u16_at(&header, 28)? as u64;
        let data_offset = entry
            .header_offset
            .checked_add(30 + name_len + extra_len)
            .ok_or("完整包条目偏移量溢出。")?;
        if data_offset
            .checked_add(entry.compressed)
            .is_none_or(|end| end > self.total)
        {
            return Err(format!("{} 的数据超出完整包范围。", entry.name).into());
        }
        Ok(data_offset)
    }

    /// 读取并校验一个小条目（例如 `GameSub/resources.json`）。
    pub fn read_entry<F: Fetcher + ?Sized>(&self, fetcher: &mut F, name: &str) -> Result<Vec<u8>> {
        let entry = self
            .entry(name)
            .ok_or_else(|| format!("完整包里没有 {name}。"))?;
        if entry.uncompressed > MAX_SMALL_ENTRY {
            return Err(format!("{name} 太大，不能一次读入内存。").into());
        }
        let data_offset = self.data_offset(fetcher, entry)?;
        let compressed = read_span(fetcher, &self.parts, data_offset, entry.compressed)?;
        let mut out = Vec::new();
        match entry.method {
            0 => out.extend_from_slice(&compressed),
            8 => {
                let decoder = flate2::read::DeflateDecoder::new(&compressed[..]);
                let mut limited = decoder.take(entry.uncompressed.saturating_add(1));
                limited.read_to_end(&mut out)?;
            }
            other => return Err(format!("完整包条目使用了不支持的压缩方式（{other}）。").into()),
        }
        let crc = crc32_bytes(&out);
        if out.len() as u64 != entry.uncompressed || crc != entry.crc32 {
            return Err(format!("{name} 的大小或 CRC 校验不符。").into());
        }
        Ok(out)
    }
}

fn find_eocd(tail: &[u8]) -> Option<usize> {
    if tail.len() < 22 {
        return None;
    }
    let mut pos = tail.len() - 22;
    loop {
        if &tail[pos..pos + 4] == EOCD_SIG {
            let comment = u16::from_le_bytes([tail[pos + 20], tail[pos + 21]]) as usize;
            if pos + 22 + comment == tail.len() {
                return Some(pos);
            }
        }
        if pos == 0 {
            return None;
        }
        pos -= 1;
    }
}

fn parse_central_directory(directory: &[u8]) -> Result<Vec<ZipEntry>> {
    let mut entries = Vec::new();
    let mut at = 0usize;
    while at + 46 <= directory.len() {
        if &directory[at..at + 4] != CENTRAL_SIG {
            break;
        }
        let method = u16_at(directory, at + 10)?;
        let crc32 = u32_at(directory, at + 16)?;
        let mut compressed = u32_at(directory, at + 20)? as u64;
        let mut uncompressed = u32_at(directory, at + 24)? as u64;
        let name_len = u16_at(directory, at + 28)? as usize;
        let extra_len = u16_at(directory, at + 30)? as usize;
        let comment_len = u16_at(directory, at + 32)? as usize;
        let mut header_offset = u32_at(directory, at + 42)? as u64;
        let name_start = at + 46;
        let extra_start = name_start + name_len;
        let end = extra_start + extra_len + comment_len;
        if end > directory.len() {
            return Err("完整包中央目录条目被截断。".into());
        }
        let name = String::from_utf8_lossy(&directory[name_start..extra_start]).into_owned();
        let extra = &directory[extra_start..extra_start + extra_len];
        if compressed == 0xFFFF_FFFF || uncompressed == 0xFFFF_FFFF || header_offset == 0xFFFF_FFFF
        {
            apply_zip64_extra(
                extra,
                &mut uncompressed,
                &mut compressed,
                &mut header_offset,
            )
            .map_err(|error| format!("{name}：{error}"))?;
        }
        entries.push(ZipEntry {
            name,
            method,
            crc32,
            compressed,
            uncompressed,
            header_offset,
        });
        at = end;
    }
    Ok(entries)
}

fn apply_zip64_extra(
    extra: &[u8],
    uncompressed: &mut u64,
    compressed: &mut u64,
    header_offset: &mut u64,
) -> Result<()> {
    let mut at = 0usize;
    while at + 4 <= extra.len() {
        let id = u16_at(extra, at)?;
        let size = u16_at(extra, at + 2)? as usize;
        let values_start = at + 4;
        let values_end = values_start + size;
        if values_end > extra.len() {
            break;
        }
        if id == 0x0001 {
            let values = &extra[values_start..values_end];
            let mut used = 0usize;
            for field in [uncompressed, compressed, header_offset] {
                if *field == 0xFFFF_FFFF {
                    if used + 8 > values.len() {
                        return Err("ZIP64 扩展字段不完整".into());
                    }
                    *field = u64_at(values, used)?;
                    used += 8;
                }
            }
            return Ok(());
        }
        at = values_end;
    }
    Err("缺少 ZIP64 扩展字段".into())
}

/// 从完整包的 `GameSub/resources.json` 里取某个识别库的修订号。
pub fn resource_revision<'a>(document: &'a serde_json::Value, pack: Pack) -> Option<&'a str> {
    document["resources"].as_array()?.iter().find_map(|row| {
        let id = row["id"].as_str()?;
        let matches =
            id == pack.channel().id() || (pack == Pack::Police && id.starts_with("police"));
        matches
            .then(|| row["revision"].as_str().filter(|text| !text.is_empty()))
            .flatten()
    })
}

/// 一个完整包条目是否属于某个识别库（含该库的 `languages/` 独立语言包）。
pub fn is_pack_file(name: &str, pack: Pack) -> bool {
    if !safe_name(name) {
        return false;
    }
    let folder = pack.folder();
    let resource_id = pack.channel().id();
    if let Some(rest) = name.strip_prefix(&format!("GameSub/{folder}/")) {
        if rest.is_empty() || rest.starts_with(".distribution/") || rest.contains("/.distribution/")
        {
            return false;
        }
        return true;
    }
    if let Some(rest) = name.strip_prefix("GameSub/languages/") {
        let Some((locale, file)) = rest.split_once('/') else {
            return false;
        };
        if locale.is_empty()
            || !locale
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        {
            return false;
        }
        return file == format!("{resource_id}.sqlite");
    }
    false
}

/// 属于 `pack` 的所有条目（保持中央目录里的顺序）。
pub fn pack_entries<'a>(entries: &'a [ZipEntry], pack: Pack) -> Vec<&'a ZipEntry> {
    entries
        .iter()
        .filter(|entry| !entry.is_directory() && is_pack_file(&entry.name, pack))
        .collect()
}

/// 识别库的安装方式：`Slim` 只装文本层（配合游戏内获取），`Full` 连指纹索引和音频模板一起装。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InstallMode {
    Slim,
    Full,
}

impl InstallMode {
    pub fn parse(value: Option<&str>) -> Self {
        match value {
            Some(text) if text.eq_ignore_ascii_case("slim") => Self::Slim,
            _ => Self::Full,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Slim => "slim",
            Self::Full => "full",
        }
    }

    pub fn is_slim(self) -> bool {
        matches!(self, Self::Slim)
    }
}

/// 这个条目是否属于「文本层」（省空间安装要的那部分）：
/// 台词与身份对照库、语言包、引擎配置、对话/警情目录。
/// 指纹索引（postings / compact / track-postings）、波形与频谱模板、警频提示音、
/// 流索引和打包还原用的 `.distribution` 都不算。
pub fn is_slim_entry(name: &str, pack: Pack) -> bool {
    if !is_pack_file(name, pack) {
        return false;
    }
    if name.starts_with("GameSub/languages/") {
        return true;
    }
    let prefix = format!("GameSub/{}/", pack.folder());
    let Some(rest) = name.strip_prefix(&prefix) else {
        return false;
    };
    if rest.is_empty() || rest.starts_with('.') || rest.contains("/.") {
        return false;
    }
    let file = rest.rsplit('/').next().unwrap_or(rest);
    let sqlite = file.ends_with(".sqlite");
    matches!(file, "resources.json" | "engine.json" | "conversations.json" | "mission-lyrics.json")
        || (file.ends_with(".engine.json"))
        || (sqlite
            && (matches!(file, "library.sqlite" | "tracks.sqlite" | "fingerprints.sqlite" | "police-metadata.sqlite")
                || file.ends_with(".tracks.sqlite")
                || file.starts_with("subtitles.")
                || file.contains(".subtitles.")))
}

/// 路径安全检查：只允许相对的、没有 `..` 的普通路径。
pub fn safe_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('/')
        && !name.contains('\\')
        && !name.contains('\0')
        && name
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

/// 把已经下载好的压缩分片按顺序解压/复制到 `target`，并核对长度与 CRC32。
pub fn inflate_files(
    inputs: &[PathBuf],
    method: u16,
    expected_size: u64,
    expected_crc: u32,
    target: &Path,
    cancel: &AtomicBool,
) -> Result<()> {
    struct Meter<W: Write> {
        inner: W,
        crc: flate2::Crc,
        written: u64,
    }
    impl<W: Write> Write for Meter<W> {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            self.inner.write_all(data)?;
            self.crc.update(data);
            self.written += data.len() as u64;
            Ok(data.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            self.inner.flush()
        }
    }

    let result = (|| -> Result<(u64, u32)> {
        let output = File::create(target)?;
        let meter = Meter {
            inner: output,
            crc: flate2::Crc::new(),
            written: 0,
        };
        let meter = match method {
            8 => {
                let mut decoder = flate2::write::DeflateDecoder::new(meter);
                copy_inputs(inputs, cancel, |chunk| decoder.write_all(chunk))?;
                decoder.finish()?
            }
            0 => {
                let mut meter = meter;
                copy_inputs(inputs, cancel, |chunk| meter.write_all(chunk))?;
                meter
            }
            other => return Err(format!("完整包条目使用了不支持的压缩方式（{other}）。").into()),
        };
        Ok((meter.written, meter.crc.sum()))
    })();
    match result {
        Ok((written, crc)) if written == expected_size && crc == expected_crc => Ok(()),
        Ok((written, crc)) => {
            let _ = std::fs::remove_file(target);
            Err(format!(
                "完整包条目校验失败（大小 {written}/{expected_size}，CRC {crc:08x}/{expected_crc:08x}）。"
            )
            .into())
        }
        Err(error) => {
            let _ = std::fs::remove_file(target);
            Err(error)
        }
    }
}

fn copy_inputs(
    inputs: &[PathBuf],
    cancel: &AtomicBool,
    mut write: impl FnMut(&[u8]) -> std::io::Result<()>,
) -> Result<()> {
    let mut buffer = vec![0u8; 1 << 20];
    for path in inputs {
        let mut file = File::open(path)?;
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err("下载已取消。".into());
            }
            let read = file.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            write(&buffer[..read])?;
        }
    }
    Ok(())
}

pub fn crc32_bytes(bytes: &[u8]) -> u32 {
    let mut crc = flate2::Crc::new();
    crc.update(bytes);
    crc.sum()
}

fn u16_at(bytes: &[u8], at: usize) -> Result<u16> {
    bytes
        .get(at..at + 2)
        .map(|slice| u16::from_le_bytes([slice[0], slice[1]]))
        .ok_or_else(|| "完整包数据被截断。".into())
}

fn u32_at(bytes: &[u8], at: usize) -> Result<u32> {
    bytes
        .get(at..at + 4)
        .map(|slice| u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
        .ok_or_else(|| "完整包数据被截断。".into())
}

fn u64_at(bytes: &[u8], at: usize) -> Result<u64> {
    let slice = bytes.get(at..at + 8).ok_or("完整包数据被截断。")?;
    Ok(u64::from_le_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
}

#[cfg(test)]
pub(crate) mod fixture {
    use super::*;

    /// 生成一个带 ZIP64 记录的 STORED zip（测试只关心目录结构），按 `split_at`
    /// 切成多个分卷，同时返回各分卷的原始字节。
    pub fn split_zip(
        files: &[(&str, &[u8])],
        split_at: &[usize],
    ) -> (Vec<BundlePart>, Vec<Vec<u8>>) {
        let mut body = Vec::new();
        let mut central = Vec::new();
        for (name, data) in files {
            let offset = body.len() as u64;
            let crc = crc32_bytes(data);
            let name_bytes = name.as_bytes();
            // local header
            body.extend_from_slice(LOCAL_SIG);
            body.extend_from_slice(&45u16.to_le_bytes()); // version
            body.extend_from_slice(&0u16.to_le_bytes()); // flags
            body.extend_from_slice(&0u16.to_le_bytes()); // stored
            body.extend_from_slice(&0u16.to_le_bytes());
            body.extend_from_slice(&0u16.to_le_bytes());
            body.extend_from_slice(&crc.to_le_bytes());
            body.extend_from_slice(&(data.len() as u32).to_le_bytes());
            body.extend_from_slice(&(data.len() as u32).to_le_bytes());
            body.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            body.extend_from_slice(&0u16.to_le_bytes());
            body.extend_from_slice(name_bytes);
            body.extend_from_slice(data);
            // central entry with ZIP64 extra for offset (forces 64-bit path)
            let mut extra = Vec::new();
            extra.extend_from_slice(&1u16.to_le_bytes());
            extra.extend_from_slice(&8u16.to_le_bytes());
            extra.extend_from_slice(&offset.to_le_bytes());
            central.extend_from_slice(CENTRAL_SIG);
            central.extend_from_slice(&45u16.to_le_bytes());
            central.extend_from_slice(&45u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&crc.to_le_bytes());
            central.extend_from_slice(&(data.len() as u32).to_le_bytes());
            central.extend_from_slice(&(data.len() as u32).to_le_bytes());
            central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            central.extend_from_slice(&(extra.len() as u16).to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
            central.extend_from_slice(name_bytes);
            central.extend_from_slice(&extra);
        }
        let cd_offset = body.len() as u64;
        body.extend_from_slice(&central);
        let cd_size = central.len() as u64;
        let zip64_record_offset = body.len() as u64;
        body.extend_from_slice(ZIP64_EOCD_SIG);
        body.extend_from_slice(&44u64.to_le_bytes());
        body.extend_from_slice(&45u16.to_le_bytes());
        body.extend_from_slice(&45u16.to_le_bytes());
        body.extend_from_slice(&0u32.to_le_bytes());
        body.extend_from_slice(&0u32.to_le_bytes());
        body.extend_from_slice(&(files.len() as u64).to_le_bytes());
        body.extend_from_slice(&(files.len() as u64).to_le_bytes());
        body.extend_from_slice(&cd_size.to_le_bytes());
        body.extend_from_slice(&cd_offset.to_le_bytes());
        body.extend_from_slice(ZIP64_LOCATOR_SIG);
        body.extend_from_slice(&0u32.to_le_bytes());
        body.extend_from_slice(&zip64_record_offset.to_le_bytes());
        body.extend_from_slice(&1u32.to_le_bytes());
        body.extend_from_slice(EOCD_SIG);
        body.extend_from_slice(&0u16.to_le_bytes());
        body.extend_from_slice(&0u16.to_le_bytes());
        body.extend_from_slice(&0xFFFFu16.to_le_bytes());
        body.extend_from_slice(&0xFFFFu16.to_le_bytes());
        body.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        body.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        body.extend_from_slice(&0u16.to_le_bytes());

        let mut cuts = split_at.to_vec();
        cuts.push(body.len());
        let mut parts = Vec::new();
        let mut bodies = Vec::new();
        let mut start = 0usize;
        for (index, end) in cuts.into_iter().enumerate() {
            let slice = body[start..end].to_vec();
            parts.push(BundlePart {
                name: format!("pkg.zip.{:03}", index + 1),
                url: format!("memory://part/{}", index + 1),
                size: slice.len() as u64,
            });
            bodies.push(slice);
            start = end;
        }
        (parts, bodies)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slim_entries_keep_text_and_identity_and_skip_fingerprints_and_audio() {
        for keep in [
            "GameSub/radio/engine.json",
            "GameSub/radio/tracks.sqlite",
            "GameSub/radio/subtitles.zh-Hans.sqlite",
            "GameSub/radio/conversations.json",
            "GameSub/music/mission-lyrics.json",
            "GameSub/npc/fingerprints.sqlite",
            "GameSub/npc/engine.json",
            "GameSub/npc/conversations.json",
            "GameSub/police/unified.engine.json",
            "GameSub/police/unified.tracks.sqlite",
            "GameSub/police/unified.subtitles.zh-Hans.sqlite",
            "GameSub/police/police-metadata.sqlite",
            "GameSub/languages/zh-Hans/police_unified.sqlite",
        ] {
            let pack = if keep.contains("/npc/") || keep.contains("/npc.") {
                Pack::Npc
            } else if keep.contains("/music/") {
                Pack::Music
            } else if keep.contains("/police/") || keep.contains("police_unified") {
                Pack::Police
            } else {
                Pack::Radio
            };
            assert!(is_slim_entry(keep, pack), "should keep {keep}");
        }
        for drop in [
            "GameSub/radio/postings.index.json",
            "GameSub/radio/postings.packed.npy",
            "GameSub/npc/npc.postings.packed.npy",
            "GameSub/npc/track-postings.packed.npy",
            "GameSub/npc/track-postings.index.json",
            "GameSub/police/unified.dct.templates.json",
            "GameSub/police/unified.dct.entries.npy",
            "GameSub/police/unified.spectral.templates.json",
            "GameSub/police/police-reset-audio.sqlite",
            "GameSub/police/unified.track-postings.packed.npy",
            "GameSub/police/.distribution/recipe.json",
        ] {
            let pack = if drop.contains("/npc/") {
                Pack::Npc
            } else if drop.contains("/police/") {
                Pack::Police
            } else {
                Pack::Radio
            };
            assert!(!is_slim_entry(drop, pack), "should skip {drop}");
        }
    }

    use std::collections::HashMap;

    struct Memory {
        parts: HashMap<String, Vec<u8>>,
        sizes: HashMap<String, u64>,
    }

    impl Memory {
        fn new(parts: &[BundlePart], bodies: &[Vec<u8>]) -> Self {
            let mut map = HashMap::new();
            let mut sizes = HashMap::new();
            for (part, body) in parts.iter().zip(bodies) {
                map.insert(part.url.clone(), body.clone());
                sizes.insert(part.url.clone(), part.size);
            }
            Self { parts: map, sizes }
        }
    }

    impl Fetcher for Memory {
        fn get(&mut self, _url: &str) -> Result<String> {
            Err("no text".into())
        }
        fn size(&mut self, url: &str) -> Result<Option<u64>> {
            Ok(self.sizes.get(url).copied())
        }
        fn range(&mut self, url: &str, first: u64, last: u64) -> Result<Vec<u8>> {
            let body = self
                .parts
                .get(url)
                .ok_or_else(|| format!("no part {url}"))?;
            let slice = body
                .get(first as usize..=last as usize)
                .ok_or("range out of bounds")?;
            Ok(slice.to_vec())
        }
    }

    fn sample() -> (Vec<BundlePart>, Vec<Vec<u8>>) {
        fixture::split_zip(
            &[
                ("GameSub/resources.json", br#"{"version":1,"resources":[{"id":"police_unified","revision":"rev-police"}]}"#),
                ("GameSub/police/unified.engine.json", b"engine"),
                ("GameSub/languages/zh-Hans/police_unified.sqlite", b"lang"),
                ("GameSub/radio/engine.json", b"radio"),
                ("app/veyra.exe", b"exe"),
            ],
            &[60, 120],
        )
    }

    #[test]
    fn the_central_directory_and_a_small_entry_are_read_across_split_parts() {
        let (parts, bodies) = sample();
        let mut memory = Memory::new(&parts, &bodies);
        let archive = RemoteArchive::open(&mut memory, &parts).unwrap();
        assert_eq!(archive.entries().len(), 5);
        assert!(archive
            .entry("GameSub/police/unified.engine.json")
            .is_some());
        let text = archive
            .read_entry(&mut memory, "GameSub/resources.json")
            .unwrap();
        assert!(String::from_utf8(text).unwrap().contains("rev-police"));
        let police = pack_entries(archive.entries(), Pack::Police);
        let names: Vec<&str> = police.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "GameSub/police/unified.engine.json",
                "GameSub/languages/zh-Hans/police_unified.sqlite"
            ]
        );
        let radio = pack_entries(archive.entries(), Pack::Radio);
        assert_eq!(radio.len(), 1);
        assert_eq!(radio[0].name, "GameSub/radio/engine.json");
    }

    #[test]
    fn an_unsupported_or_corrupted_entry_is_rejected() {
        let (parts, bodies) = sample();
        let mut memory = Memory::new(&parts, &bodies);
        let archive = RemoteArchive::open(&mut memory, &parts).unwrap();
        let entry = archive
            .entry("GameSub/police/unified.engine.json")
            .unwrap()
            .clone();
        let mut corrupted = entry.clone();
        corrupted.crc32 ^= 1;
        // 数据偏移正常，但 CRC 对不上就必须报错。
        let offset = archive.data_offset(&mut memory, &entry).unwrap();
        let compressed = read_span(&mut memory, &parts, offset, entry.compressed).unwrap();
        let path = std::env::temp_dir().join(format!("hc-fp-bad-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let cancel = AtomicBool::new(false);
        let data = path.with_extension("part");
        std::fs::write(&data, &compressed).unwrap();
        let error = inflate_files(
            &[data.clone()],
            corrupted.method,
            corrupted.uncompressed,
            corrupted.crc32,
            &path,
            &cancel,
        )
        .unwrap_err();
        assert!(error.to_string().contains("CRC") || error.to_string().contains("校验"));
        assert!(!path.exists());
        let _ = std::fs::remove_file(&data);
    }

    #[test]
    fn deflated_pieces_are_inflated_and_crc_checked() {
        let original = b"police subtitle entry repeated repeated repeated";
        let mut encoder =
            flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(original).unwrap();
        let compressed = encoder.finish().unwrap();
        let cut = compressed.len() / 2;
        let dir = std::env::temp_dir().join(format!("hc-fp-inflate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let first = dir.join("0");
        let second = dir.join("1");
        std::fs::write(&first, &compressed[..cut]).unwrap();
        std::fs::write(&second, &compressed[cut..]).unwrap();
        let target = dir.join("out");
        let cancel = AtomicBool::new(false);
        inflate_files(
            &[first, second],
            8,
            original.len() as u64,
            crc32_bytes(original),
            &target,
            &cancel,
        )
        .unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), original);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn range_pieces_cross_part_boundaries() {
        let parts = vec![
            BundlePart {
                name: "p1".into(),
                url: "u1".into(),
                size: 10,
            },
            BundlePart {
                name: "p2".into(),
                url: "u2".into(),
                size: 10,
            },
        ];
        let pieces = range_pieces(&parts, 8, 5).unwrap();
        assert_eq!(
            pieces,
            vec![
                RangePiece {
                    part: 0,
                    start: 8,
                    end: 9
                },
                RangePiece {
                    part: 1,
                    start: 0,
                    end: 2
                }
            ]
        );
        assert!(range_pieces(&parts, 19, 2).is_err());
    }

    #[test]
    fn resource_revisions_are_read_for_each_pack() {
        let document: serde_json::Value = serde_json::from_str(
            r#"{"version":1,"resources":[
                {"id":"radio","revision":"r-radio"},
                {"id":"police_unified","revision":"r-police"}
            ]}"#,
        )
        .unwrap();
        assert_eq!(resource_revision(&document, Pack::Radio), Some("r-radio"));
        assert_eq!(resource_revision(&document, Pack::Police), Some("r-police"));
        assert_eq!(resource_revision(&document, Pack::Music), None);
    }

    #[test]
    fn pack_files_include_languages_and_reject_traversal() {
        assert!(is_pack_file(
            "GameSub/police/unified.engine.json",
            Pack::Police
        ));
        assert!(is_pack_file(
            "GameSub/languages/zh-Hans/police_unified.sqlite",
            Pack::Police
        ));
        assert!(!is_pack_file(
            "GameSub/languages/zh-Hans/radio.sqlite",
            Pack::Police
        ));
        assert!(!is_pack_file(
            "GameSub/police/../police/unified.engine.json",
            Pack::Police
        ));
        assert!(!is_pack_file("GameSub/app/foo", Pack::Police));
        assert!(!is_pack_file(
            "GameSub/police/.distribution/recipe.json",
            Pack::Police
        ));
    }
}
