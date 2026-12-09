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
    time::{SystemTime, UNIX_EPOCH},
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
const POLICE_OPTIONAL: [&str; 6] = [
    "police/unified.spectral.entries.npy",
    "police/unified.spectral.packets.bin",
    "police/unified.spectral.templates.json",
    "police/unified.track-postings.index.json",
    "police/unified.track-postings.offsets.npy",
    "police/unified.track-postings.packed.npy",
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
            Self::Installed => "电台库已安装，重启游戏后生效。",
            Self::Existing => "已有电台资源，已保留现有安装。",
        }
    }
}

pub fn install_local_archive(archive: &Path, root: &Path) -> Result<RadioInstall> {
    let cancel = AtomicBool::new(false);
    if sha256(archive, &cancel)? != Pack::Radio.bundled_digest() {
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
        matches_download(&destination, download, cancel)?
    } else {
        false
    };

    if !valid_cache {
        let stage = Stage::new(cache)?;
        let partial = stage.0.join("download.zip");
        let mut command = release_catalog::curl()?;
        command.args([
            "--connect-timeout",
            "20",
            "--retry",
            "2",
            "--max-time",
            "3600",
        ]);
        if let Some(size) = download.size {
            command.arg("--max-filesize").arg(size.to_string());
        }
        let mut child = command
            .arg("--output")
            .arg(&partial)
            .arg(&download.url)
            .stdout(Stdio::null())
            .stderr(File::create(stage.0.join("curl.log"))?)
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
            let detail = fs::read_to_string(stage.0.join("curl.log")).unwrap_or_default();
            return Err(format!("{}下载失败（{exit}）\n{}", pack.label(), detail.trim()).into());
        }
        status(format!("正在校验{}…", pack.label()));
        if !matches_download(&partial, download, cancel)? {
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
    Ok(match outcome {
        RadioInstall::Installed => format!(
            "{} {} 已安装，重启游戏后生效。",
            pack.label(),
            download.version
        ),
        RadioInstall::Existing => format!("{}已有同版或更新版本。", pack.label()),
    })
}

#[cfg(windows)]
fn matches_download(path: &Path, item: &Download, cancel: &AtomicBool) -> Result<bool> {
    if let Some(expected) = item.size {
        if fs::metadata(path)?.len() != expected {
            return Ok(false);
        }
    }
    Ok(sha256(path, cancel)? == item.digest)
}

fn extract(
    zip: &mut ZipArchive<File>,
    ready: &Path,
    name: &str,
    cancel: &AtomicBool,
) -> Result<()> {
    check_cancel(cancel)?;
    let target = ready.join(name);
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let input = zip.by_name(&format!("GameSub/{name}"))?;
    let mut output = File::create(target)?;
    resource_prepare::copy_cancelled(input, &mut output, cancel)?;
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
    let stage = Stage::new(&parent)?;
    let ready = stage.0.join("ready");
    fs::create_dir(&ready)?;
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
            return Ok(RadioInstall::Existing);
        }
        return Err(error.into());
    }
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
    Ok(serde_json::json!({
        "id": "police_unified",
        "backend": "police_unified",
        "database": "police/unified.tracks.sqlite",
        "index": "police/unified.postings.index.json",
        "templates": "police/unified.dct.templates.json",
        "police_metadata": "police/police-metadata.sqlite",
        "config": "police/unified.engine.json",
        "subtitles": {"default": "police/unified.subtitles.zh-Hans.sqlite"}
    }))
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

fn sha256(path: &Path, cancel: &AtomicBool) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 256 * 1024];
    loop {
        check_cancel(cancel)?;
        let size = file.read(&mut buffer)?;
        if size == 0 {
            break;
        }
        hash.update(&buffer[..size]);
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

struct Stage(PathBuf);

impl Stage {
    fn new(parent: &Path) -> io::Result<Self> {
        fs::create_dir_all(parent)?;
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let path = parent.join(format!(".hearclear-setup-{}-{nonce}", std::process::id()));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
