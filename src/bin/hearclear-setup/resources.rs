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
const POLICE_PACKED: [&str; 10] = [
    ".distribution/police/unified.postings.index.json",
    ".distribution/police/unified.subtitles.zh-Hans.sqlite.zst",
    ".distribution/police/unified.track-postings.delta.zlib",
    ".distribution/police/unified.track-postings.index.json",
    ".distribution/police/unified.track-postings.offsets.npy",
    ".distribution/police/unified.tracks.sqlite.zst",
    ".distribution/police/police-metadata.sqlite.zst",
    ".distribution/resources.json",
    ".distribution/recipe.json",
    "prepare-needed.txt",
];

#[cfg(windows)]
const POLICE_CORE: [&str; 4] = [
    "police/unified.dct.entries.npy",
    "police/unified.dct.packets.bin",
    "police/unified.dct.templates.json",
    "police/unified.engine.json",
];

#[cfg(windows)]
const POLICE_EXPANDED: [&str; 7] = [
    "police/unified.tracks.sqlite",
    "police/unified.subtitles.zh-Hans.sqlite",
    "police/police-metadata.sqlite",
    "police/unified.postings.index.json",
    "police/unified.postings.counts.npy",
    "police/unified.postings.offsets.npy",
    "police/unified.postings.packed.npy",
];

#[cfg(windows)]
const POLICE_OPTIONAL: [&str; 7] = [
    "police/unified.spectral.entries.npy",
    "police/unified.spectral.packets.bin",
    "police/unified.spectral.templates.json",
    "police/unified.track-postings.index.json",
    "police/unified.track-postings.offsets.npy",
    "police/unified.track-postings.packed.npy",
    "police/police-reset-audio.sqlite",
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Pack {
    Radio,
    #[cfg(windows)]
    Music,
    #[cfg(windows)]
    Npc,
    #[cfg(windows)]
    Police,
}

impl Pack {
    #[cfg(windows)]
    pub const ALL: [Self; 4] = [Self::Radio, Self::Music, Self::Npc, Self::Police];

    #[cfg(windows)]
    pub fn label(self) -> &'static str {
        match self {
            Self::Radio => "电台 / 播客",
            Self::Music => "音乐歌词",
            Self::Npc => "NPC 对白",
            Self::Police => "警频字幕",
        }
    }

    pub fn channel(self) -> Channel {
        match self {
            Self::Radio => Channel::Radio,
            #[cfg(windows)]
            Self::Music => Channel::Music,
            #[cfg(windows)]
            Self::Npc => Channel::Npc,
            #[cfg(windows)]
            Self::Police => Channel::Police,
        }
    }

    #[cfg(windows)]
    pub fn filename(self, version: &str) -> String {
        let channel = match self {
            Self::Radio => "Radio",
            Self::Music => "Music",
            Self::Npc => "NPC",
            Self::Police => "Police",
        };
        format!("LocalizationPlus-Database-{channel}-{version}.zip")
    }

    pub fn bundled_digest(self) -> &'static str {
        match self {
            Self::Radio => "752cbc5989043e1823670ee5f25161eb730424a6d623ffcccd90371cb5705186",
            #[cfg(windows)]
            Self::Music => "b8fa55e98699c6a19a0a9612b8650a69946d120b3231d70df1e56ea6a59be3d8",
            #[cfg(windows)]
            Self::Npc => "59e95a3fbc1a602ab12f02780d0c74ffccabf9b3a3e5015f47881e62a3efc991",
            #[cfg(windows)]
            Self::Police => "9b7c8893a8080e6ed0accdd86ebab10e4b767629dffe839b774e8fa066429721",
        }
    }
}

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
        return Err("The archive does not match the bundled radio release SHA-256".into());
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
) -> Result<String> {
    use std::{process::Stdio, thread, time::Duration};

    check_cancel(cancel)?;
    if let Some(version) =
        installed_version(root, pack.channel())?.filter(|version| *version >= download.version)
    {
        return Ok(format!("{}已安装 {}。", pack.label(), version));
    }
    let destination = cache.join(&download.filename);
    let valid_cache = if destination.try_exists()? {
        status(format!("正在检查已下载的{}…", pack.label()));
        matches_download(&destination, download, cancel, &|_, _| {})?
    } else {
        false
    };

    if !valid_cache {
        fs::create_dir_all(cache)?;
        let partial = cache.join(format!("{}.partial", download.filename));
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
        if let Some(size) = download.size {
            command.arg("--max-filesize").arg(size.to_string());
        }
        let log = cache.join(format!("{}.log", download.filename));
        let mut child = command
            .arg("--output")
            .arg(&partial)
            .arg(&download.url)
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
            let size = download
                .size
                .map_or_else(String::new, |size| format!(" / {} MiB", size / 1_048_576));
            status(format!(
                "正在下载{} {}… {} MiB{size}",
                pack.label(),
                download.version,
                bytes / 1_048_576
            ));
            thread::sleep(Duration::from_millis(400));
        };
        if !exit.success() {
            let detail = fs::read_to_string(&log).unwrap_or_default();
            return Err(format!("{}下载失败（{exit}）\n{}", pack.label(), detail.trim()).into());
        }
        let label = pack.label();
        if !matches_download(&partial, download, cancel, &|read, total| {
            let total = if total == 0 {
                String::new()
            } else {
                format!(" / {} MiB", total / 1_048_576)
            };
            status(format!(
                "正在校验{label}… {} MiB{total}",
                read / 1_048_576
            ));
        })? {
            let _ = fs::remove_file(&partial);
            return Err(format!("{}的文件大小或 SHA-256 与发布记录不符。", pack.label()).into());
        }
        check_cancel(cancel)?;
        fs::rename(partial, &destination)?;
    }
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

#[cfg(windows)]
fn matches_download(
    path: &Path,
    item: &Download,
    cancel: &AtomicBool,
    progress: &dyn Fn(u64, u64),
) -> Result<bool> {
    if let Some(expected) = item.size {
        if fs::metadata(path)?.len() != expected {
            return Ok(false);
        }
    }
    Ok(sha256(path, cancel, progress)? == item.digest)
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
    // A complete file is the same size the archive declares, so it is skipped.
    if fs::metadata(&target).is_ok_and(|info| info.len() == entry.size()) {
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
    let stage = Stage::new(&parent, version)?;
    let ready = stage.ready();
    fs::create_dir_all(&ready)?;
    let mut zip = ZipArchive::new(File::open(archive)?)?;

    let mut entry = match pack {
        Pack::Radio => install_compact(&mut zip, &ready, "radio", cancel)?,
        #[cfg(windows)]
        Pack::Music => install_compact(&mut zip, &ready, "music", cancel)?,
        #[cfg(windows)]
        Pack::Npc => {
            for name in NPC_FILES {
                extract(&mut zip, &ready, name, cancel)?;
            }
            serde_json::json!({
                "id": "npc",
                "backend": "compact",
                "database": "npc/fingerprints.sqlite",
                "index": "npc/npc.postings.index.json",
                "config": "npc/engine.json",
                "conversations": "npc/conversations.json",
                "subtitles": {"default": "npc/subtitles.zh-Hans.sqlite"}
            })
        }
        #[cfg(windows)]
        Pack::Police => install_police(&mut zip, &ready, cancel, status)?,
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
    if let Err(error) = move_new(&ready, &installed) {
        if installed.join("resources.json").is_file() {
            stage.finish();
            return Ok(RadioInstall::Existing);
        }
        return Err(error.into());
    }
    // The finished tree now lives at `installed`; the staging shell is no longer
    // needed, and a stale one would make the next run look resumable.
    stage.finish();
    Ok(RadioInstall::Installed)
}

fn install_compact(
    zip: &mut ZipArchive<File>,
    ready: &Path,
    name: &str,
    cancel: &AtomicBool,
) -> Result<serde_json::Value> {
    for file in RADIO_FILES {
        extract(zip, ready, &format!("{name}/{file}"), cancel)?;
    }
    Ok(serde_json::json!({
        "id": name,
        "backend": "compact",
        "database": format!("{name}/tracks.sqlite"),
        "index": format!("{name}/postings.index.json"),
        "config": format!("{name}/engine.json"),
        "subtitles": {
            "zh-Hans": format!("{name}/subtitles.zh-Hans.sqlite"),
            "zh-Hant": format!("{name}/subtitles.zh-Hant.sqlite"),
            "default": format!("{name}/subtitles.zh-Hans.sqlite")
        }
    }))
}

#[cfg(windows)]
fn install_police(
    zip: &mut ZipArchive<File>,
    ready: &Path,
    cancel: &AtomicBool,
    status: &impl Fn(String),
) -> Result<serde_json::Value> {
    let packed = zip
        .file_names()
        .any(|name| name == "GameSub/prepare-needed.txt");
    for name in POLICE_CORE.into_iter().chain(
        if packed {
            &POLICE_PACKED[..]
        } else {
            &POLICE_EXPANDED[..]
        }
        .iter()
        .copied(),
    ) {
        extract(zip, ready, name, cancel)?;
    }
    for name in POLICE_OPTIONAL {
        if zip
            .file_names()
            .any(|path| path == format!("GameSub/{name}"))
        {
            extract(zip, ready, name, cancel)?;
        }
    }
    if packed {
        resource_prepare::restore_police(ready, cancel, status)?;
        fs::remove_dir_all(ready.join(".distribution"))?;
        fs::remove_file(ready.join("prepare-needed.txt"))?;
    }
    // The DLL receives fixed local paths. Paths embedded in an upstream manifest
    // are never used to select files on the player's computer.
    let mut entry = serde_json::json!({
        "id": "police_unified",
        "backend": "police_unified",
        "database": "police/unified.tracks.sqlite",
        "index": "police/unified.postings.index.json",
        "templates": "police/unified.dct.templates.json",
        "police_metadata": "police/police-metadata.sqlite",
        "config": "police/unified.engine.json",
        "subtitles": {"default": "police/unified.subtitles.zh-Hans.sqlite"}
    });
    if ready.join("police/unified.spectral.templates.json").is_file() {
        entry["spectral_templates"] = "police/unified.spectral.templates.json".into();
    }
    if ready.join("police/unified.track-postings.index.json").is_file() {
        entry["track_index"] = "police/unified.track-postings.index.json".into();
    }
    if ready.join("police/police-reset-audio.sqlite").is_file() {
        entry["police_reset_audio"] = "police/police-reset-audio.sqlite".into();
    }
    Ok(entry)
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
