#[cfg(windows)]
use super::release_catalog::{self, Download};
use hearclear::{
    database_version::{installed_version, managed_path, DatabaseVersion, BUNDLED_VERSION},
    radio::{Channel, Radio},
    resource_prepare, Result,
};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};
use zip::ZipArchive;

const RADIO_FILES: [&str; 8] = [
    "engine.json",
    "postings.counts.npy",
    "postings.index.json",
    "postings.offsets.npy",
    "postings.packed.npy",
    "subtitles.zh-Hans.sqlite",
    "subtitles.zh-Hant.sqlite",
    "tracks.sqlite",
];

#[cfg(windows)]
const NPC_FILES: [&str; 8] = [
    "npc/conversations.json",
    "npc/engine.json",
    "npc/fingerprints.sqlite",
    "npc/npc.postings.counts.npy",
    "npc/npc.postings.index.json",
    "npc/npc.postings.offsets.npy",
    "npc/npc.postings.packed.npy",
    "npc/subtitles.zh-Hans.sqlite",
];

#[cfg(windows)]
use hearclear::resource_prepare::{
    NPC_PACKED, POLICE_CORE, POLICE_EXPANDED, POLICE_OPTIONAL, POLICE_PACKED, POLICE_STEMS,
};

/// The four libraries, defined once in the library so the catalogue and the
/// installer cannot drift apart.
pub use hearclear::release_catalog::Pack;

pub enum RadioInstall {
    Installed,
    Existing,
}

impl RadioInstall {
    pub fn summary(&self) -> &'static str {
        match self {
            Self::Installed => "电台库已安装。游戏已打开时，关掉再打开电台频道即可。",
            Self::Existing => "已有电台资源，已保留现有安装。",
        }
    }
}

pub fn install_local_archive(archive: &Path, root: &Path) -> Result<RadioInstall> {
    let cancel = AtomicBool::new(false);
    if sha256(archive, &cancel, &|_, _| {})? != Pack::Radio.bundled_digest() {
        return Err("这个压缩包和内置电台库的校验值不一致。".into());
    }
    install_database(
        Pack::Radio,
        archive,
        root,
        BUNDLED_VERSION,
        &cancel,
        &|_| {},
    )
}

#[cfg(windows)]
pub fn fetch(
    pack: Pack,
    download: &Download,
    cache: &Path,
    root: &Path,
    cancel: &AtomicBool,
    status: &impl Fn(String),
    progress: &impl Fn(u64, u64),
) -> Result<String> {
    check_cancel(cancel)?;
    if let Some(version) =
        installed_version(root, pack.channel())?.filter(|version| *version >= download.version)
    {
        return Ok(format!("{}已安装 {}。", pack.label(), version));
    }
    let destination = cache_archive(download, cache, cancel, pack.label(), status, progress)?;
    // 解包阶段没有字节数可报，进度条走「总量未知」的那条动画。
    progress(0, 0);
    status(format!(
        "正在解包并安装{} {}…",
        pack.label(),
        download.version
    ));
    let outcome = install_database(pack, &destination, root, download.version, cancel, status)
        .map_err(|error| format!("{} 安装失败，保留原有字幕库。\n{error}", download.version))?;
    if matches!(outcome, RadioInstall::Installed) {
        let _ = prune_older(root, pack.channel(), download.version);
    }
    Ok(match outcome {
        RadioInstall::Installed => format!(
            "{} {} 已安装。游戏已打开时，关掉再打开该频道即可。",
            pack.label(),
            download.version
        ),
        RadioInstall::Existing => format!("{}已有同版或更新版本。", pack.label()),
    })
}

/// Download and install the available independent subtitle language packs for
/// the selected language. Each baseline is a drop-in under the installed pack's
/// `languages/<locale>/` directory, so older database packs stay usable and
/// failed verification leaves the previously installed subtitle files untouched.
#[cfg(windows)]
pub fn install_subtitle_updates(
    index: &hearclear::subtitle_updates::Index,
    resource_root: &Path,
    locale: &str,
    cache: &Path,
    outdated_labels: &[&str],
    cancel: &AtomicBool,
    status: &impl Fn(String),
    progress: &impl Fn(u64, u64),
) -> Result<Vec<String>> {
    check_cancel(cancel)?;
    let surveys = hearclear::subtitle_updates::survey(resource_root, locale, index);
    let mut skipped = Vec::new();
    for survey in &surveys {
        if matches!(
            survey.status,
            hearclear::subtitle_updates::Status::IncompatibleAudio { .. }
        ) {
            skipped.push(subtitle_resource_label(&survey.resource_id));
        }
    }
    let mut installed = Vec::new();
    let mut failures = Vec::new();
    for survey in surveys {
        if survey.status.available_bytes().is_none() {
            continue;
        }
        let Some(row) = index.row(&survey.locale, &survey.resource_id) else {
            continue;
        };
        let label = subtitle_resource_label(&row.resource_id);
        let plan = match hearclear::subtitle_updates::plan_update(row, resource_root) {
            Ok(plan) => plan,
            Err(error) => {
                failures.push(format!("{label}：{error}"));
                continue;
            }
        };
        if plan.is_current() {
            continue;
        }
        let bytes = plan.bytes();
        status(format!(
            "正在更新{label}字幕语言包（{}，约 {} KB）…",
            row.locale,
            bytes.div_ceil(1024)
        ));
        progress(0, bytes);
        let mut patch_failure: Option<String> = None;
        if plan.uses_patches() {
            let mut archives = std::collections::BTreeMap::new();
            let mut downloaded = true;
            for asset in &plan.assets {
                let download = Download {
                    version: BUNDLED_VERSION,
                    filename: asset.filename.clone(),
                    digest: asset.sha256.clone(),
                    size: Some(asset.bytes),
                    url: asset.url.clone(),
                    published: None,
                };
                let patch_label = format!("{label}字幕补丁");
                match cache_archive(&download, cache, cancel, &patch_label, status, progress) {
                    Ok(archive) => {
                        archives.insert(asset.filename.clone(), archive);
                    }
                    Err(error) if cancel.load(Ordering::Relaxed) => return Err(error),
                    Err(error) => {
                        patch_failure = Some(error.to_string());
                        downloaded = false;
                        break;
                    }
                }
            }
            if downloaded {
                status(format!("正在校验并应用{label}字幕补丁…"));
                progress(0, 0);
                match hearclear::subtitle_updates::install_patch_chain(
                    row,
                    resource_root,
                    &plan,
                    &archives,
                ) {
                    Ok(_) => {
                        installed.push(format!(
                            "{label}字幕语言包已更新到修订 {}（{}，增量补丁）。游戏已打开时，关掉再打开该频道即可。",
                            row.resource_revision, row.locale
                        ));
                        continue;
                    }
                    Err(error) if cancel.load(Ordering::Relaxed) => return Err(error),
                    Err(error) => patch_failure = Some(error.to_string()),
                }
            }
        }
        if let Some(error) = &patch_failure {
            status(format!("{label}增量更新失败，改用完整语言包：{error}"));
            progress(0, 0);
        }
        let download = Download {
            version: BUNDLED_VERSION,
            filename: row.baseline.filename.clone(),
            digest: row.baseline.sha256.clone(),
            size: Some(row.baseline.bytes),
            url: row.baseline.url.clone(),
            published: None,
        };
        let archive = match cache_archive(&download, cache, cancel, &label, status, progress) {
            Ok(archive) => archive,
            Err(error) if cancel.load(Ordering::Relaxed) => return Err(error),
            Err(error) => {
                failures.push(format!("{label}：{error}"));
                continue;
            }
        };
        status(format!("正在校验并安装{label}字幕语言包…"));
        progress(0, 0);
        match hearclear::subtitle_updates::install_baseline(row, resource_root, &archive) {
            Ok(_) => installed.push(match &patch_failure {
                Some(_) => format!(
                    "{label}字幕语言包已更新到修订 {}（{}，完整语言包）。游戏已打开时，关掉再打开该频道即可。",
                    row.resource_revision, row.locale
                ),
                None => format!(
                    "{label}字幕语言包已更新到修订 {}（{}）。游戏已打开时，关掉再打开该频道即可。",
                    row.resource_revision, row.locale
                ),
            }),
            Err(error) if cancel.load(Ordering::Relaxed) => return Err(error),
            Err(error) => failures.push(match &patch_failure {
                Some(patch) => format!("{label}：{error}（增量更新：{patch}）"),
                None => format!("{label}：{error}"),
            }),
        }
    }
    if !skipped.is_empty() {
        let outdated: Vec<&str> = skipped
            .iter()
            .copied()
            .filter(|label| outdated_labels.contains(label))
            .collect();
        if let Some(note) = subtitle_skipped_text(&outdated) {
            installed.push(note);
        }
    }
    if !failures.is_empty() {
        installed.extend(failures);
        return Err(installed.join("\n").into());
    }
    Ok(installed)
}

/// 字幕语言包条目对应的识别库名称：与「资源下载」页复选框上的包名
///（`Pack::label()`）完全一致，提示「需先安装或更新识别库：…」时才对得上那一行。
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub fn subtitle_resource_label(resource_id: &str) -> &'static str {
    let pack = match hearclear::subtitle_updates::channel_for_resource(resource_id) {
        Some(Channel::Radio) => Pack::Radio,
        Some(Channel::Music) => Pack::Music,
        Some(Channel::Npc) => Pack::Npc,
        Some(Channel::Police) => Pack::Police,
        None => return "识别库",
    };
    pack.label()
}

/// 本次安装字幕语言包时被跳过的识别库说明（只有「识别库还没更新」这种情况
/// 才需要告诉用户；识别库已是最新、字幕包暂时没有对应版本时静默跳过）。
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub fn subtitle_skipped_text(outdated: &[&str]) -> Option<String> {
    if outdated.is_empty() {
        None
    } else {
        Some(format!(
            "{}字幕需要先更新识别库，本次已跳过；请更新对应识别库后再勾选字幕语言包。",
            outdated.join("、")
        ))
    }
}

/// 按识别库逐频道列出字幕语言包状态，紧跟汇总行。分组顺序固定：
/// 可更新 → 需先更新库 → 未安装 → 已是最新 → 其他；空组省略。
/// 识别库已是最新、字幕包暂时没有对应版本的行不展示，不让用户面对这类细节。
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub fn subtitle_channel_text(
    plan: &[hearclear::subtitle_updates::Survey],
    outdated: &[&str],
) -> String {
    use hearclear::subtitle_updates::Status;
    let mut groups: [Vec<&'static str>; 5] = Default::default();
    for pack in Pack::ALL {
        let label = pack.label();
        let (id, desired) = match pack {
            Pack::Radio => ("radio", Channel::Radio),
            Pack::Music => ("music", Channel::Music),
            Pack::Npc => ("npc", Channel::Npc),
            Pack::Police => ("police_unified", Channel::Police),
        };
        let Some(row) = plan.iter().find(|row| row.resource_id == id).or_else(|| {
            plan.iter().find(|row| {
                hearclear::subtitle_updates::channel_for_resource(&row.resource_id) == Some(desired)
            })
        }) else {
            continue;
        };
        let index = match row.status {
            Status::Available { .. } => 0,
            Status::IncompatibleAudio { .. } if outdated.contains(&label) => 1,
            Status::IncompatibleAudio { .. } => continue,
            Status::MissingAudio => 2,
            Status::Current { .. } => 3,
            Status::DifferentTier { .. } | Status::UnsupportedResource | Status::Unavailable => 4,
        };
        groups[index].push(label);
    }
    const NAMES: [&str; 5] = ["可更新", "需先更新库", "未安装", "已是最新", "其他"];
    groups
        .iter()
        .zip(NAMES)
        .filter(|(labels, _)| !labels.is_empty())
        .map(|(labels, name)| format!("{name}：{}", labels.join("、")))
        .collect::<Vec<_>>()
        .join(" · ")
}

/// 字幕语言包状态文字。`needs_library` 是先装好/更新对应识别库才能装的频道；
/// 识别库已是最新、字幕包暂时没有对应版本的情况不出现在这里。
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub fn subtitle_status_text(
    available: &[u64],
    needs_library: &[&str],
    current: usize,
    missing: usize,
) -> String {
    use std::fmt::Write;
    let mut detail = String::new();
    if !available.is_empty() {
        let bytes: u64 = available.iter().sum();
        let _ = write!(
            detail,
            "{} 项可更新 · {}",
            available.len(),
            size_text(bytes)
        );
        if !needs_library.is_empty() {
            let _ = write!(detail, "（{}识别库将一并更新）", needs_library.join("、"));
        }
    } else if !needs_library.is_empty() {
        let _ = write!(detail, "需先安装或更新识别库：{}", needs_library.join("、"));
    } else if current > 0 {
        let _ = write!(detail, "已是最新（{current} 项）");
    } else if missing > 0 {
        detail.push_str("安装识别库后可用");
    } else {
        detail.push_str("暂无可更新的内容");
    }
    detail
}

/// 体积写法：整库是 GB 级，字幕语言包是 MB/KB 级，统一走这一个函数。
pub fn size_text(bytes: u64) -> String {
    if bytes >= 1 << 30 {
        format!("{:.2} GB", bytes as f64 / (1u64 << 30) as f64)
    } else if bytes >= 1 << 20 {
        format!("{:.1} MB", bytes as f64 / (1u64 << 20) as f64)
    } else {
        format!("{} KB", bytes.div_ceil(1024))
    }
}

/// Download `item` into the cache (or reuse a verified copy) and hand back the path.
#[cfg(windows)]
fn cache_archive(
    item: &Download,
    cache: &Path,
    cancel: &AtomicBool,
    label: &str,
    status: &impl Fn(String),
    progress: &impl Fn(u64, u64),
) -> Result<PathBuf> {
    use std::{process::Stdio, thread, time::Duration};

    check_cancel(cancel)?;
    // 发布页上的体积是四舍五入过的展示值（`48.3 MB` 只代表约 50 646 220 字节），
    // 拿它当分段边界、上限或相等判据都会出事：一个 48 MB 的包会被说成 6 MB。
    // 先问一次真实长度（一次 HEAD），问不到才退回展示值 + 容差比较。
    let mut item = item.clone();
    if let Some(exact) = remote_size(&item.url) {
        item.size = Some(exact);
    }
    let destination = cache.join(&item.filename);
    let stamp = cache.join(format!("{}.verified", item.filename));
    let valid_cache = if destination.try_exists()? {
        status(format!("正在检查已下载的{label}…"));
        verified_download(&destination, &stamp, &item, cancel, &|read, total| {
            progress(read, total)
        })?
    } else {
        false
    };
    if valid_cache {
        return Ok(destination);
    }
    fs::create_dir_all(cache)?;
    // 2 GB 的警频包下到一半没空间，比什么都不做更糟：先问清楚。
    if let Some(size) = item.size {
        let needed = size.saturating_mul(2).saturating_add(256 << 20);
        let free = free_bytes(cache)?;
        if free < needed {
            return Err(format!(
                "磁盘空间不足：{label}需要约 {} GB（下载 + 解包），当前可用 {:.1} GB。请清理后重试。",
                needed / (1 << 30),
                free as f64 / (1u64 << 30) as f64
            )
            .into());
        }
    }
    let _ = fs::remove_file(&stamp);
    let partial = cache.join(format!("{}.partial", item.filename));
    // A 2 GB single stream keeps one connection busy for half an hour and a
    // drop costs the whole run. GitHub serves ranges, so pull four at once and
    // fall back to the single stream if anything about that fails.
    let mut fetched = false;
    if let Some(size) = item.size {
        if size >= SEGMENT_THRESHOLD {
            fetched = download_segmented(
                &item.url, &partial, size, cancel, status, progress, SEGMENTS,
            )?;
        }
    }
    if !fetched {
        let mut command = release_catalog::curl()?;
        command.args([
            "--connect-timeout",
            "20",
            "--retry",
            "2",
            "--retry-all-errors",
            "--max-time",
            "43200",
            "--speed-limit",
            "1024",
            "--speed-time",
            "30",
        ]);
        if partial.is_file() && fs::metadata(&partial).is_ok_and(|info| info.len() > 0) {
            command.args(["--continue-at", "-"]);
        }
        if let Some(size) = item.size {
            // 真实长度已问过；再留 1% 余量，免得四舍五入的展示值把好文件截断。
            let ceiling = size + (size / 100).max(1 << 20);
            command.arg("--max-filesize").arg(ceiling.to_string());
        }
        let log = cache.join(format!("{}.log", item.filename));
        let mut child = command
            .arg("--output")
            .arg(&partial)
            .arg(&item.url)
            .stdout(Stdio::null())
            .stderr(File::create(&log)?)
            .spawn()?;
        let exit = loop {
            if cancel.load(Ordering::Relaxed) {
                let _ = child.kill();
                let _ = child.wait();
                return Err("下载已取消。".into());
            }
            if let Some(exit) = child.try_wait()? {
                break exit;
            }
            let bytes = fs::metadata(&partial).map_or(0, |info| info.len());
            let size = item
                .size
                .map_or_else(String::new, |size| format!(" / {} MB", size / 1_048_576));
            progress(bytes, item.size.unwrap_or(0));
            status(format!("正在下载{label}… {} MB{size}", bytes / 1_048_576));
            thread::sleep(Duration::from_millis(400));
        };
        if !exit.success() {
            let detail = fs::read_to_string(&log).unwrap_or_default();
            return Err(format!("{label}下载失败（{exit}）\n{}", detail.trim()).into());
        }
    }
    if !matches_download(&partial, &item, cancel, &|read, total| {
        let total_text = if total == 0 {
            String::new()
        } else {
            format!(" / {} MB", total / 1_048_576)
        };
        progress(read, total);
        status(format!(
            "正在校验{label}… {} MB{total_text}",
            read / 1_048_576
        ));
    })? {
        let _ = fs::remove_file(&partial);
        return Err(format!("{label}的文件大小或校验值与发布记录不符。").into());
    }
    check_cancel(cancel)?;
    fs::rename(partial, &destination)?;
    write_stamp(&destination, &stamp, &item)?;
    Ok(destination)
}

/// A cached archive is only re-hashed when its size or mtime changed since the
/// last successful verification. Hashing 2 GB takes ~10 s, and the download
/// button is often pressed again just to finish an interrupted install.
#[cfg(windows)]
const SEGMENT_THRESHOLD: u64 = 256 << 20;
#[cfg(windows)]
const SEGMENTS: usize = 4;

/// Asks the download URL for the real file length.
///
/// The release pages only advertise a rounded size, which is fine for a label
/// and useless for range planning. `curl --head --location` walks the redirect
/// to the CDN and the last `Content-Length` is the exact byte count.
#[cfg(windows)]
fn remote_size(url: &str) -> Option<u64> {
    let output = release_catalog::curl()
        .ok()?
        .args([
            "--head",
            "--location",
            "--fail",
            "--silent",
            "--show-error",
            "--max-time",
            "60",
        ])
        .arg(url)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let headers = String::from_utf8_lossy(&output.stdout);
    headers
        .lines()
        .filter_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<u64>().ok())
                .flatten()
        })
        .last()
}

/// Pull `size` bytes as `segments` parallel range requests, then stitch them in
/// order. Returns `false` when the server or the network will not cooperate, so
/// the caller can fall back to one resumable stream.
#[cfg(windows)]
fn download_segmented(
    url: &str,
    partial: &Path,
    size: u64,
    cancel: &AtomicBool,
    status: &impl Fn(String),
    progress: &impl Fn(u64, u64),
    segments: usize,
) -> Result<bool> {
    use std::{process::Stdio, thread, time::Duration};

    let directory = partial.with_extension("parts");
    let _ = fs::remove_dir_all(&directory);
    fs::create_dir_all(&directory)?;
    let count = segments.max(1) as u64;
    let span = size.div_ceil(count);
    let mut children = Vec::new();
    for index in 0..count {
        let first = index * span;
        if first >= size {
            break;
        }
        let last = (first + span - 1).min(size - 1);
        let path = directory.join(index.to_string());
        let mut command = release_catalog::curl()?;
        command.args([
            "--connect-timeout",
            "20",
            "--max-time",
            "43200",
            "--speed-limit",
            "1024",
            "--speed-time",
            "30",
        ]);
        command
            .arg("--range")
            .arg(format!("{first}-{last}"))
            .arg("--output")
            .arg(&path)
            .arg(url)
            .stdout(Stdio::null())
            .stderr(File::create(directory.join(format!("{index}.log")))?);
        match command.spawn() {
            Ok(child) => children.push((child, path, last - first + 1)),
            Err(_) => {
                let _ = fs::remove_dir_all(&directory);
                return Ok(false);
            }
        }
    }
    if children.is_empty() {
        let _ = fs::remove_dir_all(&directory);
        return Ok(false);
    }
    let parts = children.len();
    let complete = loop {
        if cancel.load(Ordering::Relaxed) {
            for (child, _, _) in children.iter_mut() {
                let _ = child.kill();
                let _ = child.wait();
            }
            let _ = fs::remove_dir_all(&directory);
            return Err("下载已取消。".into());
        }
        let mut running = false;
        let mut failed = false;
        let mut bytes = 0u64;
        for (child, path, _) in children.iter_mut() {
            bytes += fs::metadata(&path).map_or(0, |info| info.len());
            match child.try_wait() {
                Ok(Some(exit)) if exit.success() => {}
                Ok(Some(_)) => failed = true,
                Ok(None) => running = true,
                Err(_) => failed = true,
            }
        }
        if failed {
            break false;
        }
        if !running {
            break true;
        }
        status(format!(
            "正在下载… {} / {} MB（{parts} 段并行）",
            bytes / 1_048_576,
            size / 1_048_576
        ));
        progress(bytes, size);
        thread::sleep(Duration::from_millis(400));
    };
    if !complete {
        let _ = fs::remove_dir_all(&directory);
        return Ok(false);
    }
    let mut output = File::create(partial)?;
    for (_, path, length) in children {
        if !fs::metadata(&path).is_ok_and(|info| info.len() == length) {
            drop(output);
            let _ = fs::remove_dir_all(&directory);
            let _ = fs::remove_file(partial);
            return Ok(false);
        }
        let mut input = File::open(&path)?;
        io::copy(&mut input, &mut output)?;
    }
    drop(output);
    let _ = fs::remove_dir_all(&directory);
    Ok(fs::metadata(partial)
        .is_ok_and(|info| hearclear::release_feed::size_is_plausible(info.len(), size)))
}

#[cfg(windows)]
fn verified_download(
    path: &Path,
    stamp: &Path,
    item: &Download,
    cancel: &AtomicBool,
    progress: &dyn Fn(u64, u64),
) -> Result<bool> {
    let info = fs::metadata(path)?;
    if let Some(size) = item.size {
        if !hearclear::release_feed::size_is_plausible(info.len(), size) {
            return Ok(false);
        }
    }
    if fs::read_to_string(stamp).is_ok_and(|text| text == stamp_text(&info, item)) {
        return Ok(true);
    }
    if !matches_download(path, item, cancel, progress)? {
        return Ok(false);
    }
    write_stamp(path, stamp, item)?;
    Ok(true)
}

#[cfg(windows)]
fn stamp_text(info: &std::fs::Metadata, item: &Download) -> String {
    let modified = info
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |value| value.as_nanos());
    format!("{} {} {}\n", info.len(), modified, item.digest)
}

#[cfg(windows)]
fn write_stamp(path: &Path, stamp: &Path, item: &Download) -> Result<()> {
    if let Ok(info) = fs::metadata(path) {
        fs::write(stamp, stamp_text(&info, item))?;
    }
    Ok(())
}

/// 只有 Windows 安装器会查盘；其它平台跑测试时按"空间充足"处理。
#[cfg(not(windows))]
fn free_bytes(_path: &Path) -> Result<u64> {
    Ok(u64::MAX)
}

#[cfg(windows)]
fn free_bytes(path: &Path) -> Result<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut available = 0u64;
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut available,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(available)
}

#[cfg(windows)]
fn matches_download(
    path: &Path,
    item: &Download,
    cancel: &AtomicBool,
    progress: &dyn Fn(u64, u64),
) -> Result<bool> {
    let length = fs::metadata(path)?.len();
    if item.digest.is_empty() {
        // 没有哈希可依时，体积是唯一的凭据——只要求落在四舍五入的容差内。
        return Ok(item
            .size
            .is_none_or(|expected| hearclear::release_feed::size_is_plausible(length, expected)));
    }
    if let Some(expected) = item.size {
        if !hearclear::release_feed::size_is_plausible(length, expected) {
            return Ok(false);
        }
    }
    Ok(sha256(path, cancel, progress)? == item.digest)
}

/// Apply an upstream incremental update (`subtitle-update/delta.json`) onto the
/// installed police library and publish the result as a new sibling version.
/// 9 MB of payload instead of re-downloading 2 GB.
pub fn apply_upgrade(
    package: &Path,
    directory: &Path,
    version: Option<&str>,
    cancel: &AtomicBool,
    status: &impl Fn(String),
) -> Result<String> {
    let root = hearclear::configured_resource_directory(directory)?;
    let channel = Channel::Police;
    let installed = installed_version(&root, channel)?
        .ok_or("还没有安装警频播报识别库，请先安装完整库，再用警频播报增量补丁。")?;
    let work = if package.is_dir() {
        package.to_path_buf()
    } else {
        let target = directory.join("HearClear-downloads").join("upgrade");
        let _ = fs::remove_dir_all(&target);
        fs::create_dir_all(&target)?;
        status("正在解包警频播报增量补丁…".into());
        unpack_upgrade(package, &target, cancel)?;
        target
    };
    let package_dir = hearclear::upgrade::package_root(&work);
    let delta = hearclear::upgrade::read_package(&package_dir)?;
    // 增量补丁的 baseline 是底库的 audio_revision（64 位十六进制），不是
    // 发行版本号；是否认得底库由 `hearclear::upgrade::apply` 打开底库比对
    // audio_revision 时校验，这里不再重复。
    let next: DatabaseVersion = match version {
        Some(text) => text.parse()?,
        None => {
            let parts: Vec<u32> = installed
                .to_string()
                .split('.')
                .filter_map(|part| part.parse().ok())
                .collect();
            if parts.len() != 3 {
                return Err("推算不出新版本号，请加 --version x.y.z。".into());
            }
            format!("{}.{}.{}", parts[0], parts[1], parts[2] + 1).parse()?
        }
    };
    if next <= installed {
        return Err(format!("新版本 {next} 必须高于已安装的 {installed}。").into());
    }
    let parent = managed_path(&root, channel);
    let source = parent.join(installed.to_string()).join("police");
    if !source.is_dir() {
        return Err(format!("找不到已安装的警频目录：{}", source.display()).into());
    }
    // 增量要写出新的一整套（旧的还留着），至少得有目标大小的空间；
    // 上游也是先查盘再动手（`install_police_update.py` 要求 4 GiB）。
    let needed: u64 = delta.files.values().map(|entry| entry.target.bytes).sum();
    let free = free_bytes(&parent).unwrap_or(u64::MAX);
    if free < needed + (512 << 20) {
        return Err(format!(
            "磁盘空间不足：这次更新要写出约 {:.1} GB，{} 只剩 {:.1} GB。\n请清理出空间后再试（旧版本会保留，不会删）。",
            needed as f64 / 1e9,
            parent.display(),
            free as f64 / 1e9
        )
        .into());
    }
    let building = parent.join(format!("{next}.building"));
    let _ = fs::remove_dir_all(&building);
    let dest = building.join("police");
    fs::create_dir_all(&dest)?;
    status(format!(
        "正在把警频播报识别库从 {installed} 增量更新到 {next}…"
    ));
    hearclear::upgrade::apply(&delta, &package_dir, &source, &dest, cancel, &|step| {
        status(step)
    })
    .map_err(|error| {
        let _ = fs::remove_dir_all(&building);
        error
    })?;

    // The rolling index is bound to the old library.sqlite, so a copied one
    // would sit there stale. Drop it and its bindings; `hearclear-index`
    // rebuilds it (or an upstream prebuilt index can be placed afterwards).
    let _ = fs::remove_file(dest.join("stream-index.bin"));
    let _ = fs::remove_file(dest.join("stream-index.bin.bindings.json"));

    // The manifest comes from the installed pack and only its advertised
    // version and revision change.
    let manifest = parent.join(installed.to_string()).join("resources.json");
    let mut document: serde_json::Value = serde_json::from_str(&fs::read_to_string(&manifest)?)?;
    if let Some(object) = document.as_object_mut() {
        object.insert(
            "distribution_version".into(),
            serde_json::json!(next.to_string()),
        );
        object.insert("revision".into(), serde_json::json!(delta.revision));
    }
    fs::write(
        building.join("resources.json"),
        serde_json::to_vec(&document)?,
    )?;

    status("正在校验增量更新后的资料库…".into());
    if let Err(error) = Radio::validate_installed(&building, "zh-Hans", channel) {
        let _ = fs::remove_dir_all(&building);
        return Err(format!("警频播报增量补丁校验没通过，原库保留。\n{error}").into());
    }
    fs::rename(&building, parent.join(next.to_string()))?;
    Ok(format!(
        "警频播报识别库已从 {installed} 增量更新到 {next}，旧目录保留。"
    ))
}

/// Install an upstream upgrade package found by `release_catalog`.
#[cfg(windows)]
pub fn fetch_upgrade(
    upgrade: &super::release_catalog::Upgrade,
    cache: &Path,
    directory: &Path,
    cancel: &AtomicBool,
    status: &impl Fn(String),
    progress: &impl Fn(u64, u64),
) -> Result<String> {
    let root = hearclear::configured_resource_directory(directory)?;
    let marker = cache.join(format!("{}.applied", upgrade.filename));
    if let Some(installed) = installed_version(&root, Channel::Police)? {
        if let Ok(applied) = fs::read_to_string(&marker) {
            if applied
                .trim()
                .parse::<DatabaseVersion>()
                .is_ok_and(|applied| installed >= applied)
            {
                return Ok(format!(
                    "警频播报识别库已装有 {installed}，这个警频播报增量补丁不用再装。"
                ));
            }
        }
    }
    // 走和整包同一条下载/校验/缓存路径，只是版本号对增量包没有意义。
    let item = super::release_catalog::Download {
        version: hearclear::database_version::BUNDLED_VERSION,
        filename: upgrade.filename.clone(),
        digest: upgrade.digest.clone(),
        size: upgrade.size,
        url: upgrade.url.clone(),
        published: upgrade.published.clone(),
    };
    let package = cache_archive(&item, cache, cancel, "警频播报增量补丁", status, progress)?;
    // 解包阶段没有字节数可报，进度条走「总量未知」的那条动画。
    progress(0, 0);
    let summary = apply_upgrade(&package, directory, None, cancel, status)?;
    if let Some(installed) = installed_version(&root, Channel::Police)? {
        let _ = fs::write(&marker, installed.to_string());
    }
    Ok(summary)
}

fn unpack_upgrade(archive: &Path, dest: &Path, cancel: &AtomicBool) -> Result<()> {
    let mut zip = ZipArchive::new(File::open(archive)?)?;
    for index in 0..zip.len() {
        check_cancel(cancel)?;
        let mut entry = zip.by_index(index)?;
        let Some(name) = entry.enclosed_name() else {
            continue;
        };
        let text = name.to_string_lossy().replace('\\', "/");
        let Some(relative) = text.strip_prefix("subtitle-update/") else {
            continue;
        };
        if relative.is_empty() || entry.is_dir() {
            continue;
        }
        let target = dest.join(relative);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut output = File::create(target)?;
        resource_prepare::copy_cancelled(&mut entry, &mut output, cancel)?;
    }
    Ok(())
}

/// 替换脚本：等 `HearClear-Setup.exe` 退出后覆盖文件、重启、清理自己。
///
/// 文件被游戏占着时会重试三十次；实在盖不上就留一个 `update-failed.txt`。
///
/// 单列出来是为了能在非 Windows 上测——里面全是 cmd 语法，写错一次就得等
/// 一次 Windows 构建才发现。
#[cfg_attr(not(windows), allow(dead_code))]
pub fn update_script(stage: &Path, exe_dir: &Path) -> String {
    format!(
        "@echo off\r\nsetlocal\r\nset /a tries=0\r\n:wait\r\ntasklist /FI \"IMAGENAME eq HearClear-Setup.exe\" 2>nul | find /I \"HearClear-Setup.exe\" >nul\r\nif errorlevel 1 goto apply\r\nset /a tries+=1\r\nif %tries% GEQ 600 goto giveup\r\ntimeout /t 1 /nobreak >nul\r\ngoto wait\r\n:apply\r\nset /a copies=0\r\n:copy\r\nxcopy /Y /E /I \"{stage}\\*\" \"{exe}\" >nul 2>&1\r\nif not errorlevel 1 goto done\r\nset /a copies+=1\r\nif %copies% GEQ 30 goto failed\r\ntimeout /t 2 /nobreak >nul\r\ngoto copy\r\n:failed\r\necho failed > \"{exe}\\update-failed.txt\"\r\ngoto done\r\n:done\r\nrmdir /S /Q \"{stage}\"\r\nstart \"\" \"{exe}\\HearClear-Setup.exe\"\r\ndel \"%~f0\"\r\n:giveup\r\ndel \"%~f0\"\r\n",
        stage = stage.display(),
        exe = exe_dir.display()
    )
}

/// 应用更新包时要换掉的文件（按文件名匹配，允许包内有顶层目录）。
#[cfg(windows)]
const APP_UPDATE_FILES: [&str; 5] = [
    "HearClear-Setup.exe",
    "HearClear.dll",
    "hearclear.example.json",
    "README.md",
    "LICENSE",
];

/// 把一个程序更新包展开到 `<exe 目录>/.hearclear-update/`，并写一个等待本进程
/// 退出后替换文件、重新启动的 `apply-hearclear-update.cmd`。
///
/// 正在运行的 exe/dll 不能就地覆盖，所以真正的替换发生在窗口关闭之后：
/// 脚本轮询 `HearClear-Setup.exe` 是否还在，退出后 `xcopy` 覆盖、重启、清理。
#[cfg(windows)]
pub fn stage_app_update(
    zip: &Path,
    exe_dir: &Path,
    cancel: &AtomicBool,
    status: &impl Fn(String),
) -> Result<usize> {
    let stage = exe_dir.join(".hearclear-update");
    let _ = fs::remove_dir_all(&stage);
    fs::create_dir_all(&stage)?;
    let mut archive = ZipArchive::new(File::open(zip)?)?;
    let mut written = 0usize;
    for index in 0..archive.len() {
        check_cancel(cancel)?;
        let mut entry = archive.by_index(index)?;
        if entry.is_dir() {
            continue;
        }
        let Some(name) = entry.enclosed_name() else {
            continue;
        };
        let text = name.to_string_lossy().replace('\\', "/");
        let base = text.rsplit('/').next().unwrap_or("");
        if !APP_UPDATE_FILES.contains(&base) && !text.starts_with("HearClear-fonts/") {
            continue;
        }
        let target = stage.join(&text);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut output = File::create(&target)?;
        resource_prepare::copy_cancelled(&mut entry, &mut output, cancel)?;
        written += 1;
        status(format!("正在准备 {base}…"));
    }
    if written == 0 {
        let _ = fs::remove_dir_all(&stage);
        return Err(
            "这个 zip 里没有 HearClear 的程序文件（需要 HearClear-Setup.exe / HearClear.dll）。"
                .into(),
        );
    }
    let script = exe_dir.join("apply-hearclear-update.cmd");
    let body = update_script(&stage, exe_dir);
    fs::write(&script, body)?;
    Ok(written)
}

fn prune_older(root: &Path, channel: Channel, installed: DatabaseVersion) -> Result<()> {
    let parent = hearclear::database_version::managed_path(root, channel);
    let entries = match fs::read_dir(&parent) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let Some(version) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<DatabaseVersion>().ok())
        else {
            continue;
        };
        if version < installed {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
    Ok(())
}

/// 新版扁平包把识别资源放在 `recognition/<folder>/` 下，旧包直接放在
/// `<folder>/` 下；按 zip 实际内容选择根前缀，两种布局都能安装。
fn zip_prefix(zip: &ZipArchive<File>, folder: &str) -> String {
    let probe = format!("GameSub/recognition/{folder}/");
    if zip.file_names().any(|name| name.starts_with(&probe)) {
        format!("recognition/{folder}/")
    } else {
        format!("{folder}/")
    }
}

/// 把模板里的旧布局根路径换成当前布局的根路径。
#[cfg(windows)]
fn with_prefix(name: &str, root: &str, old_root: &str) -> String {
    name.strip_prefix(old_root)
        .map_or_else(|| name.to_owned(), |tail| format!("{root}{tail}"))
}

fn extract(
    zip: &mut ZipArchive<File>,
    ready: &Path,
    name: &str,
    cancel: &AtomicBool,
) -> Result<()> {
    check_cancel(cancel)?;
    let target = ready.join(name);
    let entry = zip.by_name(&format!("GameSub/{name}"))?;
    // Resume: a retry after a cancelled run finds the files already written.
    // Upstream compares size *and* sha256 before trusting an existing output
    // (`prepare_resources.py:210-215`); a cancelled write can leave the right
    // length, so the archive's CRC32 decides here.
    let expected_crc = entry.crc32();
    if fs::metadata(&target).is_ok_and(|info| info.len() == entry.size())
        && crc32(&target)? == expected_crc
    {
        return Ok(());
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut output = File::create(target)?;
    resource_prepare::copy_cancelled(entry, &mut output, cancel)?;
    Ok(())
}

fn install_database(
    pack: Pack,
    archive: &Path,
    root: &Path,
    version: DatabaseVersion,
    cancel: &AtomicBool,
    status: &impl Fn(String),
) -> Result<RadioInstall> {
    check_cancel(cancel)?;
    let channel = pack.channel();
    if installed_version(root, channel)?.is_some_and(|current| current >= version) {
        return Ok(RadioInstall::Existing);
    }
    let parent = managed_path(root, channel);
    #[cfg(windows)]
    reject_reparse(&parent)?;
    let stage = Stage::new(&parent, version)?;
    let ready = stage.ready();
    fs::create_dir_all(&ready)?;
    let mut zip = ZipArchive::new(File::open(archive)?)?;

    let mut entry = match pack {
        Pack::Radio => install_compact(&mut zip, &ready, "radio", cancel)?,
        #[cfg(windows)]
        Pack::Music => install_compact(&mut zip, &ready, "music", cancel)?,
        #[cfg(windows)]
        Pack::Npc => install_npc(&mut zip, &ready, cancel, status)?,
        #[cfg(windows)]
        Pack::Police => install_police(&mut zip, &ready, cancel, status)?,
        // The graphical installer only runs on Windows; the command line tool
        // is used on the other platforms to test the radio archive.
        #[cfg(not(windows))]
        _ => return Err("此平台只支持安装电台库。".into()),
    };
    drop(zip);
    entry["distribution_version"] = version.to_string().into();
    let manifest = serde_json::json!({"version": 1, "resources": [entry]});
    let mut file = File::create(ready.join("resources.json"))?;
    serde_json::to_writer_pretty(&mut file, &manifest)?;
    writeln!(file)?;
    file.sync_all()?;
    drop(file);

    status("正在确认新资源可以在 HearClear 中加载…".into());
    Radio::validate_installed(&ready, "zh-Hans", channel)?;
    #[cfg(windows)]
    let bilingual = matches!(pack, Pack::Radio | Pack::Music);
    #[cfg(not(windows))]
    let bilingual = true;
    if bilingual {
        check_cancel(cancel)?;
        Radio::validate_installed(&ready, "zh-Hant", channel)?;
    }
    check_cancel(cancel)?;
    let installed = parent.join(version.to_string());
    // 上一次中断、或者旧版安装，可能留下一个同名目录却没有 resources.json。
    // Windows 上把目录改名到一个已存在的目录会直接 ERROR_ACCESS_DENIED(5)，
    // 玩家看到的就是一句"拒绝访问"，所以先把不完整的那份清掉。
    if installed.is_dir() && !installed.join("resources.json").is_file() {
        let _ = fs::remove_dir_all(&installed);
    }
    match publish(&ready, &installed) {
        Ok(Publish::Moved) => {}
        Ok(Publish::AlreadyThere) => {
            stage.finish();
            return Ok(RadioInstall::Existing);
        }
        Err(error) => {
            return Err(format!("无法写入资源目录 {}：{error}", installed.display()).into());
        }
    }
    // The finished tree now lives at `installed`; the staging shell is no longer
    // needed, and a stale one would make the next run look resumable.
    stage.finish();
    // 新版本已经装载并验证过，比它旧的目录只剩磁盘占用（一个资源包几个 GB）。
    // 清不掉不算安装失败，下次更新还会再试。
    let _ = prune_older(root, channel, version);
    Ok(RadioInstall::Installed)
}

fn install_compact(
    zip: &mut ZipArchive<File>,
    ready: &Path,
    name: &str,
    cancel: &AtomicBool,
) -> Result<serde_json::Value> {
    let root = zip_prefix(zip, name);
    for file in RADIO_FILES {
        extract(zip, ready, &format!("{root}{file}"), cancel)?;
    }
    let mut entry = serde_json::json!({
        "id": name,
        "backend": "compact",
        "database": format!("{root}tracks.sqlite"),
        "index": format!("{root}postings.index.json"),
        "config": format!("{root}engine.json"),
        "subtitles": {
            "zh-Hans": format!("{root}subtitles.zh-Hans.sqlite"),
            "zh-Hant": format!("{root}subtitles.zh-Hant.sqlite"),
            "default": format!("{root}subtitles.zh-Hans.sqlite")
        }
    });
    if name == "music" {
        // The full GameSub distribution additionally carries the story-song
        // bank and drop-in language packs. Older database-only archives omit
        // them, so extract them only when the archive actually has them.
        let mut optional = Vec::new();
        let lyrics = format!("{root}mission-lyrics.json");
        if zip
            .file_names()
            .any(|candidate| candidate == format!("GameSub/{lyrics}"))
        {
            optional.push(lyrics.clone());
        }
        for locale in ["zh-Hans", "zh-Hant"] {
            for relative in [
                format!("languages/{locale}/music.sqlite"),
                format!("recognition/languages/{locale}/music.sqlite"),
            ] {
                if zip
                    .file_names()
                    .any(|candidate| candidate == format!("GameSub/{relative}"))
                {
                    optional.push(relative);
                    break;
                }
            }
        }
        for relative in &optional {
            extract(zip, ready, relative, cancel)?;
        }
        if optional.iter().any(|relative| relative == &lyrics) {
            entry["mission_lyrics"] = lyrics.into();
        }
    }
    Ok(entry)
}

/// Install the NPC pack. A packed distribution carries the upstream
/// `track-postings.delta.zlib`; restoring it ahead of time produces the
/// per-track reference index so the runtime never scans the large compact hash
/// index for reference rows (J01). Expanded packs that already ship
/// `npc/track-postings.*` are accepted as-is and the manifest points at them.
#[cfg(windows)]
fn install_npc(
    zip: &mut ZipArchive<File>,
    ready: &Path,
    cancel: &AtomicBool,
    status: &impl Fn(String),
) -> Result<serde_json::Value> {
    let root = zip_prefix(zip, "npc");
    for name in NPC_FILES {
        let name = with_prefix(name, &root, "npc/");
        extract(zip, ready, &name, cancel)?;
    }
    let packed = zip
        .file_names()
        .any(|name| name == "GameSub/prepare-needed.txt");
    if packed {
        for name in NPC_PACKED {
            let name = if name.starts_with(".distribution/") {
                name.replacen(".distribution/npc/", &format!(".distribution/{root}"), 1)
            } else {
                (*name).to_owned()
            };
            extract(zip, ready, &name, cancel)?;
        }
        resource_prepare::restore_npc(ready, cancel, status)?;
        fs::remove_dir_all(ready.join(".distribution"))?;
        fs::remove_file(ready.join("prepare-needed.txt"))?;
    } else {
        for name in [
            "track-postings.index.json",
            "track-postings.offsets.npy",
            "track-postings.packed.npy",
        ] {
            let name = format!("{root}{name}");
            if zip
                .file_names()
                .any(|candidate| candidate == format!("GameSub/{name}"))
            {
                extract(zip, ready, &name, cancel)?;
            }
        }
    }
    let tracks = format!("{root}track-postings.index.json");
    // 官方展开版 NPC 包（如 2026.12.7）只有哈希分组的紧凑索引，没有逐录音
    // 索引；安装时一次性转置生成，运行期才不会在主线程整库扫描。
    if !ready.join(&tracks).is_file() && ready.join(format!("{root}postings.index.json")).is_file()
    {
        resource_prepare::build_track_postings_from_compact(
            &ready.join(format!("{root}npc.postings.index.json")),
            &ready.join(&tracks),
            cancel,
            status,
        )?;
    }
    let mut entry = serde_json::json!({
        "id": "npc",
        "backend": "compact",
        "database": format!("{root}fingerprints.sqlite"),
        "index": format!("{root}npc.postings.index.json"),
        "config": format!("{root}engine.json"),
        "conversations": format!("{root}conversations.json"),
        "subtitles": {"default": format!("{root}subtitles.zh-Hans.sqlite")}
    });
    if ready.join(&tracks).is_file() {
        entry["track_index"] = tracks.into();
    }
    Ok(entry)
}

#[cfg(windows)]
fn install_police(
    zip: &mut ZipArchive<File>,
    ready: &Path,
    cancel: &AtomicBool,
    status: &impl Fn(String),
) -> Result<serde_json::Value> {
    let root = zip_prefix(zip, "police");
    let stem = police_stem(zip, &root);
    let path = |template: &str| with_prefix(template, &root, "police/").replace("{stem}", stem);
    let packed = zip
        .file_names()
        .any(|name| name == "GameSub/prepare-needed.txt");
    let listed = if packed {
        &POLICE_PACKED[..]
    } else {
        &POLICE_EXPANDED[..]
    };
    let names: Vec<String> = POLICE_CORE
        .iter()
        .copied()
        .chain(listed.iter().copied())
        .map(|template| {
            if template.starts_with(".distribution/police/") {
                template
                    .replacen(".distribution/police/", &format!(".distribution/{root}"), 1)
                    .replace("{stem}", stem)
            } else {
                path(template)
            }
        })
        .collect();
    for name in &names {
        let present = zip
            .file_names()
            .any(|candidate| candidate == format!("GameSub/{name}"));
        // 新布局的数据库包可能把字幕库单独发布；缺少字幕时跳过，不阻止安装。
        if !present && name.contains(".subtitles.") {
            continue;
        }
        extract(zip, ready, name, cancel)?;
    }
    for template in POLICE_OPTIONAL {
        let name = path(template);
        if zip
            .file_names()
            .any(|candidate| candidate == format!("GameSub/{name}"))
        {
            extract(zip, ready, &name, cancel)?;
        }
    }
    if packed {
        resource_prepare::restore_police(ready, cancel, status)?;
        fs::remove_dir_all(ready.join(".distribution"))?;
        fs::remove_file(ready.join("prepare-needed.txt"))?;
    }
    // The DLL receives fixed local paths. Paths embedded in an upstream manifest
    // are never used to select files on the player's computer.
    let database = path("police/{stem}.tracks.sqlite");
    let subtitles = path("police/{stem}.subtitles.zh-Hans.sqlite");
    let mut entry = serde_json::json!({
        "id": "police_unified",
        "backend": "police_unified",
        "database": database,
        "index": path("police/{stem}.postings.index.json"),
        "templates": path("police/{stem}.dct.templates.json"),
        "police_metadata": path("police/police-metadata.sqlite"),
        "config": path("police/{stem}.engine.json"),
    });
    if ready.join(&subtitles).is_file() {
        entry["subtitles"] = serde_json::json!({"default": subtitles});
    }
    let spectral = path("police/{stem}.spectral.templates.json");
    if ready.join(&spectral).is_file() {
        entry["spectral_templates"] = spectral.into();
    }
    let tracks = path("police/{stem}.track-postings.index.json");
    if ready.join(&tracks).is_file() {
        entry["track_index"] = tracks.into();
    }
    for reset in [
        path("police/police-reset-audio.sqlite"),
        path("police/reset-audio.sqlite"),
    ] {
        if ready.join(&reset).is_file() {
            entry["police_reset_audio"] = reset.into();
            break;
        }
    }
    Ok(entry)
}

/// 包里真正的警频前缀。上游四种命名装的是同一份库，先认 `unified`，都没有才退回。
#[cfg(windows)]
fn police_stem(zip: &mut ZipArchive<File>, root: &str) -> &'static str {
    for stem in POLICE_STEMS {
        for suffix in [".tracks.sqlite", ".tracks.sqlite.zst", ".engine.json"] {
            let probe = format!("GameSub/{root}{stem}{suffix}");
            if zip.file_names().any(|name| name == probe) {
                return stem;
            }
        }
    }
    "unified"
}

#[cfg(windows)]
pub fn system_curl() -> Result<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
    let mut buffer = [0; 32768];
    let length = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    if length == 0 || length >= buffer.len() {
        return Err(io::Error::last_os_error().into());
    }
    Ok(PathBuf::from(std::ffi::OsString::from_wide(&buffer[..length])).join("curl.exe"))
}

fn sha256(path: &Path, cancel: &AtomicBool, progress: &dyn Fn(u64, u64)) -> Result<String> {
    let mut file = File::open(path)?;
    let total = file.metadata().map(|info| info.len()).unwrap_or(0);
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 256 * 1024];
    let mut read = 0u64;
    loop {
        check_cancel(cancel)?;
        let size = file.read(&mut buffer)?;
        if size == 0 {
            break;
        }
        hash.update(&buffer[..size]);
        read += size as u64;
        if read == total || read.is_multiple_of(32 * 1_048_576) {
            progress(read, total);
        }
    }
    Ok(format!("{:x}", hash.finalize()))
}

/// 已有产出按内容而不是按长度确认，避免把上次取消留下的半截文件当成完整文件。
fn crc32(path: &Path) -> Result<u32> {
    let mut file = File::open(path)?;
    let mut hasher = flate2::Crc::new();
    let mut buffer = vec![0; 256 * 1024];
    loop {
        let size = file.read(&mut buffer)?;
        if size == 0 {
            break;
        }
        hasher.update(&buffer[..size]);
    }
    Ok(hasher.sum())
}

/// 上游拒绝安装路径上的 symlink/junction（`prepare_resources.plain`）：
/// 一个指向别处的目录会把资源写到玩家预期之外的位置。
#[cfg(windows)]
fn reject_reparse(path: &Path) -> Result<()> {
    let mut current = Some(path);
    while let Some(probe) = current {
        if let Ok(meta) = fs::symlink_metadata(probe) {
            if meta.file_type().is_symlink() {
                return Err(format!("资源目录是链接，拒绝写入：{}", probe.display()).into());
            }
        }
        current = probe.parent();
    }
    Ok(())
}

enum Publish {
    Moved,
    AlreadyThere,
}

/// 把验证过的暂存树搬成正式目录。
///
/// `MoveFileW` 在"目标已经是目录""杀软/游戏正握着句柄"时会失败（5 / 183 / 32），
/// 所以先重试几次，真搬不动就退化成逐文件复制再删暂存——这条路径能跨卷，
/// 也不受 rename 的那几条限制。
fn publish(ready: &Path, installed: &Path) -> io::Result<Publish> {
    if installed.join("resources.json").is_file() {
        return Ok(Publish::AlreadyThere);
    }
    let mut last: Option<io::Error> = None;
    // 大文件（音乐字幕库 367 MB）刚写完时杀毒还在扫，句柄往往握着一个来回，
    // 所以给足 6 次、逐步拉长的退避。
    for attempt in 0..6u64 {
        match move_new(ready, installed) {
            Ok(()) => return Ok(Publish::Moved),
            Err(error) => {
                if installed.join("resources.json").is_file() {
                    return Ok(Publish::AlreadyThere);
                }
                last = Some(error);
                std::thread::sleep(std::time::Duration::from_millis(150 * (attempt + 1)));
            }
        }
    }
    if copy_tree(ready, installed).is_ok() && installed.join("resources.json").is_file() {
        let _ = fs::remove_dir_all(ready);
        return Ok(Publish::Moved);
    }
    Err(last.unwrap_or_else(|| io::Error::other("无法把新识别库写入资源目录")))
}

fn copy_tree(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

#[cfg(windows)]
fn move_new(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileW;
    let wide = |path: &Path| {
        path.as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect::<Vec<_>>()
    };
    let result = unsafe { MoveFileW(wide(from).as_ptr(), wide(to).as_ptr()) };
    if result == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn move_new(from: &Path, to: &Path) -> io::Result<()> {
    if from.is_file() {
        return fs::hard_link(from, to);
    }
    if to.try_exists()? {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "Radio destination exists",
        ));
    }
    fs::rename(from, to)
}

fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        return Err("下载已取消。".into());
    }
    Ok(())
}

/// A staging directory that survives an interrupted run.
///
/// The name is fixed per version, so a retry resumes into the same directory and
/// skips files that already extracted. `done` is set once the finished tree has
/// been moved into place; until then the directory is left alone, so a cancelled
/// run keeps its partial work instead of throwing away a large extraction.
struct Stage {
    path: PathBuf,
    done: bool,
}

impl Stage {
    fn new(parent: &Path, version: DatabaseVersion) -> io::Result<Self> {
        fs::create_dir_all(parent)?;
        let path = parent.join(format!(".hearclear-stage-{version}"));
        // An existing directory is left in place: it is this version's partial
        // work from an interrupted run, and `extract` skips what is complete.
        fs::create_dir_all(path.join("ready"))?;
        Ok(Self { path, done: false })
    }

    fn ready(&self) -> PathBuf {
        self.path.join("ready")
    }

    fn finish(mut self) {
        self.done = true;
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        if !self.done {
            return;
        }
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// 增量包应用过没有：`<cache>/<文件名>.applied` 里存的是"应用之后已装的警频版本"。
///
/// 这枚标记由 `fetch_upgrade` 在应用成功后写入，这里供界面回读——否则增量包
/// 装完了界面一点反应都没有（它改的是警频库，不是自己那一行）。
#[cfg_attr(not(windows), allow(dead_code))]
pub fn upgrade_applied(cache: &Path, filename: &str) -> Option<DatabaseVersion> {
    let text = fs::read_to_string(cache.join(format!("{filename}.applied"))).ok()?;
    text.trim().parse::<DatabaseVersion>().ok()
}

/// 一个增量包相对"当前已装的警频库"处在哪一步。
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpgradeState {
    /// 没应用过；或者应用过，但玩家后来把警频库换回了更旧的整库。
    Available,
    /// 应用过，且现在装的警频库不比它旧。
    Applied(DatabaseVersion),
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn upgrade_state(
    installed: Option<DatabaseVersion>,
    applied: Option<DatabaseVersion>,
) -> UpgradeState {
    match (installed, applied) {
        (Some(installed), Some(applied)) if installed >= applied => {
            UpgradeState::Applied(installed)
        }
        _ => UpgradeState::Available,
    }
}

#[cfg(test)]
mod tests {
    use super::{upgrade_applied, upgrade_state, UpgradeState};
    use hearclear::database_version::DatabaseVersion;
    use hearclear::release_catalog::{date_of, is_upgrade_asset, upgrade_is_fresher};
    use std::path::Path;

    fn v(text: &str) -> DatabaseVersion {
        text.parse().unwrap()
    }

    /// 应用过、警频库也确实是这一版：显示已应用。
    #[test]
    fn an_applied_upgrade_reports_the_police_version_it_produced() {
        assert_eq!(
            upgrade_state(Some(v("2026.12.8")), Some(v("2026.12.8"))),
            UpgradeState::Applied(v("2026.12.8"))
        );
    }

    /// 应用过之后玩家又装了更新的整库：仍然算已应用，别提示"再装一遍"。
    #[test]
    fn a_newer_whole_pack_keeps_the_upgrade_applied() {
        assert_eq!(
            upgrade_state(Some(v("2026.12.9")), Some(v("2026.12.8"))),
            UpgradeState::Applied(v("2026.12.9"))
        );
    }

    /// 整库被换回旧版、或者标记丢了：回到"可安装"。
    #[test]
    fn swapping_the_base_pack_back_makes_the_upgrade_available_again() {
        assert_eq!(
            upgrade_state(Some(v("2026.12.6")), Some(v("2026.12.8"))),
            UpgradeState::Available
        );
        assert_eq!(
            upgrade_state(Some(v("2026.12.8")), None),
            UpgradeState::Available
        );
        assert_eq!(
            upgrade_state(None, Some(v("2026.12.8"))),
            UpgradeState::Available
        );
    }

    /// 替换脚本必须是「等进程退出 → 覆盖 → 重启 → 清自己」，且路径都带引号。
    #[test]
    fn the_update_script_waits_then_replaces_and_restarts() {
        let script = super::update_script(
            Path::new("C:\\App\\.hearclear-update"),
            Path::new("C:\\App"),
        );
        assert!(script.starts_with("@echo off\r\n"), "要以 @echo off 开头");
        assert!(script.contains("tasklist /FI"), "要查进程还在不在");
        assert!(script.contains("goto apply"), "退出后跳到覆盖");
        assert!(script.contains("GEQ 600"), "轮询要有上限");
        assert!(
            script.contains("xcopy /Y /E /I \"C:\\App\\.hearclear-update\\*\" \"C:\\App\""),
            "覆盖命令的源和目标都要带引号：{script}"
        );
        assert!(
            script.contains("start \"\" \"C:\\App\\HearClear-Setup.exe\""),
            "要重启"
        );
        assert!(script.contains("del \"%~f0\""), "跑完删自己");
        assert!(
            script.contains("if %copies% GEQ 30 goto failed"),
            "文件被占着时要重试：{script}"
        );
        assert!(
            script.contains("update-failed.txt"),
            "实在盖不上要留个记号：{script}"
        );
        assert!(
            script.contains("if not errorlevel 1 goto done"),
            "覆盖成功才收工：{script}"
        );
    }

    /// 标记文件里放的就是那个版本号。
    #[test]
    fn the_applied_marker_reads_back_the_version_it_stored() {
        let dir = std::env::temp_dir().join(format!("hc-applied-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Pack-Upgrade.zip.applied"), " 2026.12.8\n").unwrap();
        assert_eq!(
            upgrade_applied(&dir, "Pack-Upgrade.zip"),
            Some(v("2026.12.8"))
        );
        assert_eq!(upgrade_applied(&dir, "absent.zip"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_release_timestamp_gives_up_the_day_only() {
        assert_eq!(
            date_of("2026-12-07T09:12:33Z").as_deref(),
            Some("2026-12-07")
        );
        assert_eq!(
            date_of("2026-01-31T23:59:59Z").as_deref(),
            Some("2026-01-31")
        );
    }

    #[test]
    fn only_upgrade_archives_count() {
        assert!(is_upgrade_asset(
            "Veyra-LocalizationPlus-2.2.5.2-Official-2.2.5-RadioSub-Upgrade.zip"
        ));
        assert!(!is_upgrade_asset(
            "LocalizationPlus-Database-Police-2026.12.7.zip"
        ));
        assert!(!is_upgrade_asset("upgrade.txt"));
    }

    #[test]
    fn the_newer_date_wins_and_dated_beats_undated() {
        assert!(upgrade_is_fresher(None, Some("2026-12-05")));
        assert!(upgrade_is_fresher(Some("2026-12-05"), Some("2026-12-20")));
        assert!(!upgrade_is_fresher(Some("2026-12-20"), Some("2026-12-05")));
        assert!(!upgrade_is_fresher(Some("2026-12-20"), None));
        assert!(upgrade_is_fresher(None, None));
    }

    #[test]
    fn anything_that_is_not_a_day_is_dropped() {
        assert_eq!(date_of("2026-12-07").as_deref(), Some("2026-12-07"));
        assert_eq!(date_of("2026-12-7"), None);
        assert_eq!(date_of("2026-12-7T00:00:00Z"), None);
        assert_eq!(date_of("07.12.2026"), None);
        assert_eq!(date_of(""), None);
    }

    #[test]
    fn subtitle_channel_groups_follow_resource_state() {
        use super::subtitle_channel_text;
        use hearclear::subtitle_updates::{Status, Survey};
        fn row(resource_id: &str, status: Status) -> Survey {
            Survey {
                locale: "zh-Hans".into(),
                resource_id: resource_id.into(),
                status,
            }
        }
        let plan = vec![
            row("radio", Status::Available { bytes: 1 }),
            row("music", Status::Current { revision: 7 }),
            row(
                "npc",
                Status::IncompatibleAudio {
                    installed: "a".into(),
                    expected: "b".into(),
                },
            ),
            row("police_unified", Status::MissingAudio),
        ];
        assert_eq!(
            subtitle_channel_text(&plan, &["NPC 对白"]),
            "可更新：电台与播客 · 需先更新库：NPC 对白 · 未安装：警频播报 · 已是最新：音乐歌词"
        );
        // 识别库已是最新、字幕包暂时没有对应版本时，不在频道行里出现。
        assert_eq!(
            subtitle_channel_text(&plan, &[]),
            "可更新：电台与播客 · 未安装：警频播报 · 已是最新：音乐歌词"
        );
        assert_eq!(
            subtitle_channel_text(&[row("police_legacy", Status::Available { bytes: 1 })], &[]),
            "可更新：警频播报"
        );
        assert_eq!(
            subtitle_channel_text(&[row("npc", Status::Unavailable)], &[]),
            "其他：NPC 对白"
        );
        assert_eq!(subtitle_channel_text(&[], &[]), "");
    }

    #[test]
    fn subtitle_status_text_uses_simple_library_guidance() {
        use super::{subtitle_resource_label, subtitle_status_text};
        assert_eq!(subtitle_resource_label("radio"), "电台与播客");
        assert_eq!(subtitle_resource_label("music"), "音乐歌词");
        assert_eq!(subtitle_resource_label("npc"), "NPC 对白");
        assert_eq!(subtitle_resource_label("police_unified"), "警频播报");
        assert_eq!(subtitle_resource_label("police_legacy"), "警频播报");
        assert_eq!(subtitle_resource_label("other"), "识别库");

        // 有可更新项、同时有频道需要先更新识别库：字幕勾选后库会一起更新。
        assert_eq!(
            subtitle_status_text(&[1_000_000, 2_000_000], &["警频播报"], 0, 0),
            "2 项可更新 · 2.9 MB（警频播报识别库将一并更新）"
        );
        assert_eq!(
            subtitle_status_text(&[1_048_576], &[], 0, 0),
            "1 项可更新 · 1.0 MB"
        );
        // 只有识别库没装或需要更新时，才提示先处理识别库。
        assert_eq!(
            subtitle_status_text(&[], &["警频播报"], 0, 0),
            "需先安装或更新识别库：警频播报"
        );
        // 其余频道已是最新、没有需要安装的库时，只报「已是最新」。
        assert_eq!(subtitle_status_text(&[], &[], 3, 0), "已是最新（3 项）");
        assert_eq!(subtitle_status_text(&[], &[], 0, 2), "安装识别库后可用");
        assert_eq!(subtitle_status_text(&[], &[], 0, 0), "暂无可更新的内容");
    }

    #[test]
    fn skipped_subtitle_notice_only_mentions_outdated_libraries() {
        use super::subtitle_skipped_text;
        assert_eq!(subtitle_skipped_text(&[]), None);
        assert_eq!(
            subtitle_skipped_text(&["电台与播客"]).as_deref(),
            Some(
                "电台与播客字幕需要先更新识别库，本次已跳过；请更新对应识别库后再勾选字幕语言包。"
            )
        );
    }
}
