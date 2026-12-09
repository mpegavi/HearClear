#[cfg(windows)]
use hearclear::{radio::Channel, resource_prepare};
use hearclear::{radio::Radio, Result};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};
use zip::ZipArchive;

const RADIO_DIR: &str = "radio-2026.12.7";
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
const POLICE_FILES: [&str; 17] = [
    ".distribution/police/unified.postings.index.json",
    ".distribution/police/unified.subtitles.zh-Hans.sqlite.zst",
    ".distribution/police/unified.track-postings.delta.zlib",
    ".distribution/police/unified.track-postings.index.json",
    ".distribution/police/unified.track-postings.offsets.npy",
    ".distribution/police/unified.tracks.sqlite.zst",
    ".distribution/police/police-metadata.sqlite.zst",
    ".distribution/resources.json",
    ".distribution/recipe.json",
    "police/unified.dct.entries.npy",
    "police/unified.dct.packets.bin",
    "police/unified.dct.templates.json",
    "police/unified.spectral.entries.npy",
    "police/unified.spectral.packets.bin",
    "police/unified.spectral.templates.json",
    "police/unified.engine.json",
    "prepare-needed.txt",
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

    #[cfg(windows)]
    pub fn option_label(self) -> &'static str {
        match self {
            Self::Radio => "电台 / 播客 · 34.6 MB · 下载并安装",
            Self::Music => "音乐歌词 · 48.3 MB · 下载并安装",
            Self::Npc => "NPC 对白 · 79.3 MB · 下载并安装",
            Self::Police => "警频字幕 · 1.87 GB · 下载并安装",
        }
    }

    #[cfg(windows)]
    fn channel(self) -> Channel {
        match self {
            Self::Radio => Channel::Radio,
            Self::Music => Channel::Music,
            Self::Npc => Channel::Npc,
            Self::Police => Channel::Police,
        }
    }

    #[cfg(windows)]
    fn filename(self) -> String {
        let channel = match self {
            Self::Radio => "Radio",
            Self::Music => "Music",
            Self::Npc => "NPC",
            Self::Police => "Police",
        };
        format!("LocalizationPlus-Database-{channel}-2026.12.7.zip")
    }

    fn digest(self) -> &'static str {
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
    if !verify(archive, Pack::Radio, &cancel)? {
        return Err("The archive does not match the upstream radio release SHA-256".into());
    }
    install_radio(archive, root, &cancel)
}

#[cfg(windows)]
pub fn fetch(
    pack: Pack,
    cache: &Path,
    root: &Path,
    cancel: &AtomicBool,
    status: &impl Fn(String),
) -> Result<String> {
    use std::{
        os::windows::process::CommandExt,
        process::{Command, Stdio},
        thread,
        time::Duration,
    };

    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

    check_cancel(cancel)?;
    if pack != Pack::Radio
        && root
            .join(pack.channel().install_dir())
            .join("resources.json")
            .is_file()
    {
        return Ok(format!("{}已安装。", pack.label()));
    }
    let filename = pack.filename();
    let destination = cache.join(&filename);
    let valid_cache = if destination.exists() {
        status(format!("正在检查已下载的{}…", pack.label()));
        verify(&destination, pack, cancel)?
    } else {
        false
    };

    if !valid_cache {
        let stage = Stage::new(cache)?;
        let partial = stage.0.join("download.zip");
        let url = format!("https://github.com/liusihang/Veyra-LocalizationPlus/releases/download/localizationplus-db-2026.12.7/{filename}");
        let mut child = Command::new(system_curl()?)
            .args([
                "--disable",
                "--fail",
                "--silent",
                "--show-error",
                "--location",
                "--max-redirs",
                "8",
                "--proto",
                "=https",
                "--proto-redir",
                "=https",
                "--connect-timeout",
                "20",
                "--retry",
                "2",
                "--max-time",
                "3600",
                "--output",
            ])
            .arg(&partial)
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(File::create(stage.0.join("curl.log"))?)
            .creation_flags(CREATE_NO_WINDOW)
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
            let mebibytes = fs::metadata(&partial).map_or(0, |info| info.len() / 1_048_576);
            status(format!("正在下载{}… {mebibytes} MiB", pack.label()));
            thread::sleep(Duration::from_millis(500));
        };
        if !exit.success() {
            let detail = fs::read_to_string(stage.0.join("curl.log")).unwrap_or_default();
            return Err(format!("{}下载失败（{exit}）\n{}", pack.label(), detail.trim()).into());
        }
        status(format!("正在校验{}…", pack.label()));
        if !verify(&partial, pack, cancel)? {
            return Err(format!("{}的 SHA-256 与发布记录不符。", pack.label()).into());
        }
        fs::rename(partial, &destination)?;
    }
    if pack == Pack::Radio {
        status("正在安装电台库…".into());
        return Ok(install_radio(&destination, root, cancel)?.summary().into());
    }
    status(format!("正在解包并安装{}…", pack.label()));
    install_extra(pack, &destination, root, cancel, status)?;
    Ok(format!("{}已安装，重启游戏后生效。", pack.label()))
}

#[cfg(windows)]
fn install_extra(
    pack: Pack,
    archive: &Path,
    root: &Path,
    cancel: &AtomicBool,
    status: &impl Fn(String),
) -> Result<()> {
    let stage = Stage::new(root)?;
    let ready = stage.0.join("ready");
    fs::create_dir(&ready)?;
    let mut zip = ZipArchive::new(File::open(archive)?)?;
    let mut extract = |name: &str| -> Result<()> {
        check_cancel(cancel)?;
        let target = ready.join(name);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let input = zip.by_name(&format!("GameSub/{name}"))?;
        let mut output = File::create(target)?;
        resource_prepare::copy_cancelled(input, &mut output, cancel)?;
        Ok(())
    };
    let entry = match pack {
        Pack::Music => {
            for name in RADIO_FILES {
                extract(&format!("music/{name}"))?;
            }
            serde_json::json!({
                "id": "music",
                "backend": "compact",
                "database": "music/tracks.sqlite",
                "index": "music/postings.index.json",
                "config": "music/engine.json",
                "subtitles": {
                    "zh-Hans": "music/subtitles.zh-Hans.sqlite",
                    "zh-Hant": "music/subtitles.zh-Hant.sqlite",
                    "default": "music/subtitles.zh-Hans.sqlite"
                }
            })
        }
        Pack::Npc => {
            for name in NPC_FILES {
                extract(name)?;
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
        Pack::Police => {
            for name in POLICE_FILES {
                extract(name)?;
            }
            resource_prepare::restore_police(&ready, cancel, status)?;
            let source: serde_json::Value =
                serde_json::from_reader(File::open(ready.join(".distribution/resources.json"))?)?;
            let entry = source["resources"]
                .as_array()
                .and_then(|resources| {
                    resources
                        .iter()
                        .find(|entry| entry["id"] == pack.channel().id())
                })
                .cloned()
                .ok_or("Police archive has no unified resource entry")?;
            fs::remove_dir_all(ready.join(".distribution"))?;
            fs::remove_file(ready.join("prepare-needed.txt"))?;
            entry
        }
        Pack::Radio => unreachable!("Radio installation uses its existing layout"),
    };
    let manifest = serde_json::json!({"version": 1, "resources": [entry]});
    let mut file = File::create(ready.join("resources.json"))?;
    serde_json::to_writer_pretty(&mut file, &manifest)?;
    writeln!(file)?;
    file.sync_all()?;
    drop(file);
    check_cancel(cancel)?;

    let installed = root.join(pack.channel().install_dir());
    if let Err(error) = move_new(&ready, &installed) {
        if !installed.join("resources.json").is_file() {
            return Err(error.into());
        }
    }
    Ok(())
}

#[cfg(windows)]
fn system_curl() -> Result<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
    let mut buffer = [0; 32768];
    let length = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    if length == 0 || length >= buffer.len() {
        return Err(io::Error::last_os_error().into());
    }
    Ok(PathBuf::from(std::ffi::OsString::from_wide(&buffer[..length])).join("curl.exe"))
}

fn verify(path: &Path, pack: Pack, cancel: &AtomicBool) -> Result<bool> {
    Ok(sha256(path, cancel)? == pack.digest())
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

fn install_radio(archive: &Path, root: &Path, cancel: &AtomicBool) -> Result<RadioInstall> {
    check_cancel(cancel)?;
    let active_resource = [
        "resources.json",
        "Radio_library_CHS.sqlite",
        "Radio_library_CHT.sqlite",
        "library.sqlite",
    ];
    for name in active_resource {
        if root.join(name).try_exists()? {
            return Ok(RadioInstall::Existing);
        }
    }
    let stage = Stage::new(root)?;
    let folder = stage.0.join(RADIO_DIR);
    fs::create_dir(&folder)?;
    let mut zip = ZipArchive::new(File::open(archive)?)?;
    for filename in RADIO_FILES {
        check_cancel(cancel)?;
        // ZIP filenames are never used as output paths. Only these pinned radio files are installed.
        let mut input = zip.by_name(&format!("GameSub/radio/{filename}"))?;
        let mut output = File::create(folder.join(filename))?;
        io::copy(&mut input, &mut output)?;
    }

    let manifest = serde_json::json!({
        "version": 1,
        "resources": [{
            "id": "radio",
            "revision": "2026.12.7",
            "backend": "compact",
            "database": format!("{RADIO_DIR}/tracks.sqlite"),
            "index": format!("{RADIO_DIR}/postings.index.json"),
            "config": format!("{RADIO_DIR}/engine.json"),
            "subtitles": {
                "zh-Hans": format!("{RADIO_DIR}/subtitles.zh-Hans.sqlite"),
                "zh-Hant": format!("{RADIO_DIR}/subtitles.zh-Hant.sqlite"),
                "default": format!("{RADIO_DIR}/subtitles.zh-Hans.sqlite"),
            }
        }]
    });
    let mut file = File::create(stage.0.join("resources.json"))?;
    serde_json::to_writer_pretty(&mut file, &manifest)?;
    writeln!(file)?;
    file.sync_all()?;
    drop(file);

    // Both databases and the index are opened with the same reader as the DLL.
    Radio::open(&stage.0, "zh-Hans")?;
    Radio::open(&stage.0, "zh-Hant")?;
    check_cancel(cancel)?;

    let installed = root.join(RADIO_DIR);
    if let Err(error) = move_new(&folder, &installed) {
        if !installed.is_dir() {
            return Err(error.into());
        }
        // A previous attempt may have published the resource files before the manifest.
        for filename in RADIO_FILES {
            if sha256(&folder.join(filename), cancel)? != sha256(&installed.join(filename), cancel)?
            {
                return Err(format!(
                    "Existing radio file differs from the release: {}",
                    installed.join(filename).display()
                )
                .into());
            }
        }
    }
    let manifest = root.join("resources.json");
    if let Err(error) = move_new(&stage.0.join("resources.json"), &manifest) {
        if error.kind() == io::ErrorKind::AlreadyExists {
            return Ok(RadioInstall::Existing);
        }
        return Err(error.into());
    }
    Ok(RadioInstall::Installed)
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
