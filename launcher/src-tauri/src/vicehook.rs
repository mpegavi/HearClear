//! 可选的游戏数据前置：ViceHook 的安装与更新。
//!
//! HearClear 本身不附带也不依赖 ViceHook；这里只在用户主动点击安装时，从官方仓库
//! `0x000NULL/vicehook` 下载最新版 zip、按发布页旁边的 `.sha256` 校验，解压后调用它自带的
//! `install.ps1`（`-Menu None -NoPrompt`，只装核心组件，不装菜单）把文件放进 mods 目录。
//! 装在和 `HearClear.dll` 同一个目录里；检测到已有安装时会记录版本，方便之后比较更新。

#![cfg_attr(not(windows), allow(dead_code, unused_imports))]

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::net::Fetcher;

pub const REPO: &str = "0x000NULL/vicehook";
const RELEASES_ATOM: &str = "https://github.com/0x000NULL/vicehook/releases.atom";
const DOWNLOAD_BASE: &str = "https://github.com/0x000NULL/vicehook/releases/download";
const DLL_NAME: &str = "ViceHook.dll";
/// 我们写入安装记录的元数据；官方安装器写的 `ViceHook-installed.json` 也会读。
const META_NAME: &str = "hearclear-vicehook.json";
const INSTALL_TIMEOUT: Duration = Duration::from_secs(240);

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Status {
    pub installed: bool,
    pub version: Option<String>,
    pub directory: String,
    pub dll: String,
    /// 文件里的导出函数是否齐全（不启动游戏就能查）。
    pub exports_ok: bool,
    /// 缺少的导出函数名。
    pub missing: Vec<String>,
    /// 文件里一共找到多少个导出函数。
    pub export_count: usize,
}

/// 打开「读取游戏状态」时游戏里会用到的导出函数。
///
/// 脚本回调（通缉星级）只需要前两个；音频探针还要内存读写那几个，
/// 那是 ViceHook 0.12 才有的。
pub const REQUIRED_EXPORTS: [&str; 9] = [
    "scriptRegister",
    "scriptWait",
    "nativeInit",
    "nativePush64",
    "nativeCall",
    "nativeExists",
    "memRead",
    "patternFind",
    "getGameImage",
];

/// 读 PE 的导出表，列出 DLL 导出的函数名。
///
/// 只用来看 ViceHook.dll 提供了哪些接口：文件在目录里不代表它就是我们需要的
/// 那一版，导出表能立刻分辨出「太旧 / 被裁剪」。
fn exported_functions(bytes: &[u8]) -> Option<Vec<String>> {
    let u16_at = |offset: usize| -> Option<u16> {
        bytes
            .get(offset..offset + 2)
            .map(|raw| u16::from_le_bytes([raw[0], raw[1]]))
    };
    let u32_at = |offset: usize| -> Option<u32> {
        bytes
            .get(offset..offset + 4)
            .map(|raw| u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]))
    };
    if bytes.get(0..2) != Some(b"MZ") {
        return None;
    }
    let header = u32_at(0x3c)? as usize;
    if bytes.get(header..header + 4) != Some(b"PE\0\0") {
        return None;
    }
    let sections = u16_at(header + 6)? as usize;
    let optional_size = u16_at(header + 20)? as usize;
    let optional = header + 24;
    let magic = u16_at(optional)?;
    let directories = optional + match magic {
        0x10b => 96,
        0x20b => 112,
        _ => return None,
    };
    let export_rva = u32_at(directories)?;
    if export_rva == 0 {
        return Some(Vec::new());
    }
    let table = optional + optional_size;
    // RVA → 文件偏移：先在节表里找它落在哪一节。
    let to_offset = |rva: u32| -> Option<usize> {
        for index in 0..sections {
            let section = table + index * 40;
            let virtual_address = u32_at(section + 12)?;
            let virtual_size = u32_at(section + 8)?;
            let raw_size = u32_at(section + 16)?;
            let raw_pointer = u32_at(section + 20)?;
            let span = virtual_size.max(raw_size);
            if rva >= virtual_address && rva < virtual_address.saturating_add(span) {
                return Some((raw_pointer + (rva - virtual_address)) as usize);
            }
        }
        None
    };
    let directory = to_offset(export_rva)?;
    let names_rva = u32_at(directory + 32)?;
    let count = u32_at(directory + 24)? as usize;
    let names = to_offset(names_rva)?;
    let mut out = Vec::with_capacity(count);
    for index in 0..count {
        let entry = names + index * 4;
        let name_rva = u32_at(entry)?;
        let start = to_offset(name_rva)?;
        let end = bytes[start..]
            .iter()
            .position(|byte| *byte == 0)
            .map(|length| start + length)
            .unwrap_or(bytes.len());
        out.push(String::from_utf8_lossy(&bytes[start..end]).into_owned());
    }
    Some(out)
}

/// 文件里的导出是否够用；读不出导出表时按「不完整」处理。
fn export_check(path: &Path) -> (bool, Vec<String>, usize) {
    let Ok(bytes) = fs::read(path) else {
        return (false, REQUIRED_EXPORTS.iter().map(|name| (*name).to_owned()).collect(), 0);
    };
    let Some(exports) = exported_functions(&bytes) else {
        return (
            false,
            REQUIRED_EXPORTS.iter().map(|name| (*name).to_owned()).collect(),
            0,
        );
    };
    let missing: Vec<String> = REQUIRED_EXPORTS
        .iter()
        .filter(|name| !exports.iter().any(|found| found == *name))
        .map(|name| (*name).to_owned())
        .collect();
    (missing.is_empty(), missing, exports.len())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub tag: String,
    pub version: String,
}

fn normalize_version(text: &str) -> Option<String> {
    let version = text.trim().trim_start_matches(['v', 'V']);
    (!version.is_empty() && version.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '+'))
        .then(|| version.to_owned())
}

/// 已安装版本：优先读我们写的元数据，其次读 ViceHook 安装器写的 `ViceHook-installed.json`。
pub fn installed_version(directory: &Path) -> Option<String> {
    for name in [META_NAME, "ViceHook-installed.json"] {
        let Ok(text) = fs::read_to_string(directory.join(name)) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        if let Some(version) = value
            .get("version")
            .and_then(serde_json::Value::as_str)
            .and_then(normalize_version)
        {
            return Some(version);
        }
    }
    None
}

pub fn status(directory: &Path) -> Status {
    let dll = directory.join(DLL_NAME);
    let installed = dll.is_file();
    let (exports_ok, missing, export_count) = if installed {
        export_check(&dll)
    } else {
        (false, Vec::new(), 0)
    };
    Status {
        installed,
        version: if installed {
            installed_version(directory)
        } else {
            None
        },
        directory: directory.to_string_lossy().into_owned(),
        dll: dll.to_string_lossy().into_owned(),
        exports_ok,
        missing,
        export_count,
    }
}

/// 从发布页 atom 里按顺序取出所有版本的 tag（最新在前）。
///
/// 上游会先建 release/tag、稍后才把 Windows 安装包传上去；只取第一条会卡在
/// 一个还没有资产的版本上，所以这里保留全部候选，由 `select_release` 逐个
/// 检查校验文件是否存在。
pub fn parse_releases_atom(text: &str) -> Vec<Release> {
    let marker = "/releases/tag/";
    let mut releases: Vec<Release> = Vec::new();
    let mut rest = text;
    while let Some(entry_start) = rest.find("<entry>") {
        let entry = &rest[entry_start..];
        let next = entry.find("</entry>").map_or(entry.len(), |end| end + "</entry>".len());
        let entry = &entry[..next];
        rest = &rest[entry_start + next..];
        let Some(start) = entry.find(marker).map(|at| at + marker.len()) else {
            continue;
        };
        let tag: String = entry[start..]
            .chars()
            .take_while(|c| !c.is_whitespace() && *c != '"' && *c != '<')
            .collect();
        let Some(version) = normalize_version(&tag) else {
            continue;
        };
        if releases.iter().any(|known| known.tag == tag) {
            continue;
        }
        releases.push(Release { tag, version });
        if releases.len() >= 12 {
            break;
        }
    }
    releases
}

/// 发布页 atom 里第一条记录的 tag（最新版，例如 `v0.31.0`）。
pub fn parse_latest_atom(text: &str) -> Option<Release> {
    parse_releases_atom(text).into_iter().next()
}

/// GitHub 对没上传的附件返回 404（curl 退出码 22 的 stderr 里会带 404）。
fn checksum_missing(error: &str) -> bool {
    error.contains("404") || error.to_ascii_lowercase().contains("not found")
}

/// 从候选版本里挑第一个带有校验文件（也就是已有 Windows 安装包）的版本。
///
/// 第一条没有附件时（上游刚打 tag、构建还没传完）继续试后面的版本；其它网络错误
/// 仍按原样报「读取校验值失败」，不把真正的网络问题吞掉。
fn select_release(
    releases: &[Release],
    mut fetch_checksum: impl FnMut(&Release) -> Result<String, String>,
) -> Result<Option<(Release, String)>, String> {
    for release in releases {
        match fetch_checksum(release) {
            Ok(text) => match parse_sha256(&text) {
                Some(expected) => return Ok(Some((release.clone(), expected))),
                None => {
                    return Err(format!("ViceHook {} 的校验文件内容读不懂。", release.version))
                }
            },
            Err(error) if checksum_missing(&error) => continue,
            Err(error) => return Err(format!("读取 ViceHook 校验值失败：{error}")),
        }
    }
    Ok(None)
}

/// 找最新一个真正带 Windows 安装包的 ViceHook 版本，并同时取回它的校验值。
fn resolve_release(report: &dyn Fn(String)) -> Result<(Release, String), String> {
    let mut fetcher = crate::net::Curl;
    let text = fetcher
        .get(RELEASES_ATOM)
        .map_err(|error| format!("检查 ViceHook 最新版本失败：{error}"))?;
    let releases = parse_releases_atom(&text);
    let Some(first) = releases.first() else {
        return Err("ViceHook 发布页内容读不懂，暂时无法获取最新版本。".to_owned());
    };
    let mut skipped = 0usize;
    let selected = select_release(&releases, |release| {
        let url = format!("{}/{}/{}", DOWNLOAD_BASE, release.tag, checksum_name(release));
        fetcher.get(&url).map_err(|error| error.to_string())
    })?;
    // 报告跳过了哪些还没有安装包的版本（例如刚打 tag、资产尚未上传）。
    for release in releases.iter().take_while(|release| {
        selected.as_ref().is_none_or(|(picked, _)| picked.tag != release.tag)
    }) {
        if skipped == 0 {
            report(format!(
                "ViceHook {} 还没有 Windows 安装包，改用上一个可用版本…",
                first.version
            ));
        }
        let _ = release;
        skipped += 1;
    }
    match selected {
        Some((release, expected)) => Ok((release, expected)),
        None => Err(format!(
            "ViceHook {} 及之前的版本都没有可下载的 Windows 安装包。",
            first.version
        )),
    }
}

fn checksum_name(release: &Release) -> String {
    format!("ViceHook-{}-windows-x64.zip.sha256", release.version)
}

/// `.sha256` 文件格式是 `<64 位十六进制> *文件名`，只取前面的摘要。
pub fn parse_sha256(text: &str) -> Option<String> {
    let hex = text.split_whitespace().next()?;
    (hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit()))
        .then(|| hex.to_ascii_lowercase())
}

fn sha256_of(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|error| error.to_string())?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1 << 20];
    loop {
        let read = file.read(&mut buffer).map_err(|error| error.to_string())?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// 下载一次 zip。返回 (错误信息, 是否 TLS/证书类失败)。
///
/// stderr 落到临时文件里：curl 的 TLS 报错全在 stderr，不收下来就只剩一个
/// 退出码，用户既看不懂也不知道该查什么。
fn download_once(
    url: &str,
    target: &Path,
    cancel: &AtomicBool,
    progress: &dyn Fn(u64, u64),
    ignore_revocation: bool,
) -> Result<(), (String, bool)> {
    let err_path = target.with_extension("curl-error.log");
    let err_file = match File::create(&err_path) {
        Ok(file) => file,
        Err(error) => {
            return Err((
                format!("无法创建下载日志文件：{error}"),
                false,
            ))
        }
    };
    let mut command = if ignore_revocation {
        crate::net::curl_ignore_revocation()
    } else {
        crate::net::curl()
    }
    .map_err(|error| (error.to_string(), false))?;
    let mut child = command
        .args([
            "--connect-timeout",
            "20",
            "--max-time",
            "600",
            "--output",
        ])
        .arg(target)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(err_file))
        .spawn()
        .map_err(|error| (format!("调用 curl 失败：{error}"), false))?;
    let outcome = loop {
        match child.try_wait() {
            Ok(Some(exit)) => break Ok(exit),
            Ok(None) => {
                if cancel.load(Ordering::Relaxed) {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = fs::remove_file(&target);
                    let _ = fs::remove_file(&err_path);
                    return Err(("已取消。".to_owned(), false));
                }
                let done = fs::metadata(&target).map_or(0, |meta| meta.len());
                progress(done, 0);
                std::thread::sleep(Duration::from_millis(300));
            }
            Err(error) => break Err(format!("等待下载进程出错：{error}")),
        }
    };
    let exit = match outcome {
        Ok(exit) => exit,
        Err(message) => {
            let _ = fs::remove_file(&target);
            let _ = fs::remove_file(&err_path);
            return Err((message, false));
        }
    };
    let stderr = fs::read(&err_path).unwrap_or_default();
    let _ = fs::remove_file(&err_path);
    if !exit.success() {
        let _ = fs::remove_file(&target);
        let code = exit.code();
        if let Some(hint) = crate::net::ssl_error_hint(code, &stderr) {
            return Err((hint, true));
        }
        let tail: String = String::from_utf8_lossy(&stderr)
            .trim()
            .chars()
            .take(180)
            .collect();
        let detail = if tail.is_empty() {
            String::new()
        } else {
            format!("\n{tail}")
        };
        return Err((
            format!("下载 ViceHook 失败（curl 退出码 {exit}）。{detail}"),
            false,
        ));
    }
    Ok(())
}

fn download_zip(
    release: &Release,
    expected: &str,
    directory: &Path,
    cancel: &AtomicBool,
    report: &dyn Fn(String),
    progress: &dyn Fn(u64, u64),
) -> Result<PathBuf, String> {
    let cache = crate::app_update::cache_dir(directory).join("vicehook");
    fs::create_dir_all(&cache).map_err(|error| format!("无法创建下载目录：{error}"))?;
    let name = format!("ViceHook-{}-windows-x64.zip", release.version);
    let target = cache.join(&name);
    let base = format!("{DOWNLOAD_BASE}/{}/{name}", release.tag);

    if target.is_file() && sha256_of(&target).ok().as_deref() == Some(expected) {
        report("安装包已在缓存里，正在展开…".to_owned());
        return Ok(target);
    }

    report(format!("正在下载 ViceHook {}（约 16 MB）…", release.version));
    // 先按常规方式下载；如果是 TLS/证书类失败，再用「不检查证书吊销」重试一次
    // （Windows 的 Schannel 常因吊销检查走不通而误报证书有问题）。
    match download_once(&base, &target, cancel, progress, false) {
        Ok(()) => {}
        Err((message, ssl)) => {
            if !ssl {
                return Err(message);
            }
            report("下载遇到 TLS/证书问题，正在用「不检查证书吊销」重试…".to_owned());
            match download_once(&base, &target, cancel, progress, true) {
                Ok(()) => {}
                Err((retry_message, _)) => return Err(retry_message),
            }
        }
    }
    let actual = sha256_of(&target)?;
    if actual != expected {
        let _ = fs::remove_file(&target);
        return Err(format!(
            "ViceHook 校验失败：期望 {expected}，实际 {actual}，已丢弃下载文件。"
        ));
    }
    Ok(target)
}

fn extract_zip(zip: &Path, dest: &Path) -> Result<(), String> {
    let file = File::open(zip).map_err(|error| format!("打不开安装包：{error}"))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|error| format!("安装包不是有效的 zip：{error}"))?;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).map_err(|error| error.to_string())?;
        let Some(relative) = entry.enclosed_name() else {
            continue;
        };
        let out = dest.join(relative);
        if entry.is_dir() {
            fs::create_dir_all(&out).map_err(|error| error.to_string())?;
            continue;
        }
        if let Some(parent) = out.parent() {
            fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        let mut output = File::create(&out).map_err(|error| error.to_string())?;
        std::io::copy(&mut entry, &mut output).map_err(|error| error.to_string())?;
    }
    Ok(())
}

/// PowerShell 单引号字符串：内部的单引号要写成两个。
fn ps_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

fn powershell_path() -> PathBuf {
    std::env::var_os("SystemRoot")
        .map(|root| {
            PathBuf::from(root)
                .join("System32")
                .join("WindowsPowerShell")
                .join("v1.0")
                .join("powershell.exe")
        })
        .unwrap_or_else(|| PathBuf::from("powershell.exe"))
}

/// 调用官方安装器把包装进 `directory`（以及它自动识别到的其它加载器 mods 目录）。
///
/// 用 `-Menu None` 只装核心组件，不改动用户已有的菜单；`-NoPrompt` 避免交互卡住。
fn run_installer(unpacked: &Path, directory: &Path, cancel: &AtomicBool) -> Result<String, String> {
    let script = unpacked.join("install.ps1");
    if !script.is_file() {
        return Err("ViceHook 安装包里没有 install.ps1，无法安装。".to_owned());
    }
    let log_path = unpacked.join("install.log");
    let log = File::create(&log_path).map_err(|error| error.to_string())?;
    let err_log = log.try_clone().map_err(|error| error.to_string())?;
    // 官方安装器自己也要联网取东西。Windows PowerShell 5.1 默认的 TLS 版本
    // 可能与现在的站点不兼容（"Could not create SSL/TLS secure channel"），
    // 所以调用前先把协议强制到 TLS 1.2。
    let command_line = format!(
        "[Net.ServicePointManager]::SecurityProtocol = \
         [Net.ServicePointManager]::SecurityProtocol -bor \
         [Net.SecurityProtocolType]::Tls12; \
         & {} -ModsFolder {} -Menu None -NoPrompt; \
         if ($LASTEXITCODE) {{ exit $LASTEXITCODE }} elseif (-not $?) {{ exit 1 }}",
        ps_quote(&script.to_string_lossy()),
        ps_quote(&directory.to_string_lossy()),
    );
    let mut command = Command::new(powershell_path());
    command
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
        ])
        .arg(&command_line)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(err_log));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = command
        .spawn()
        .map_err(|error| format!("无法运行 ViceHook 安装器：{error}"))?;
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if cancel.load(Ordering::Relaxed) || started.elapsed() > INSTALL_TIMEOUT {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(if cancel.load(Ordering::Relaxed) {
                        "已取消。".to_owned()
                    } else {
                        "ViceHook 安装器超时，已终止。".to_owned()
                    });
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            Err(error) => return Err(format!("等待 ViceHook 安装器出错：{error}")),
        }
    };
    let text = fs::read_to_string(&log_path).unwrap_or_default();
    if !status.success() {
        let tail: Vec<&str> = text.lines().rev().take(8).collect();
        let tail: Vec<&str> = tail.into_iter().rev().collect();
        let detail = if tail.is_empty() {
            String::new()
        } else {
            format!("\n{}", tail.join("\n"))
        };
        return Err(format!("ViceHook 安装器失败（退出码 {status}）。{detail}"));
    }
    let tail: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .rev()
        .take(4)
        .collect();
    Ok(tail.into_iter().rev().collect::<Vec<_>>().join(" / "))
}

fn write_meta(directory: &Path, version: &str) -> Result<(), String> {
    let meta = serde_json::json!({ "version": version, "source": REPO });
    let bytes = serde_json::to_vec_pretty(&meta).map_err(|error| error.to_string())?;
    fs::write(directory.join(META_NAME), bytes).map_err(|error| error.to_string())
}

/// 下载、校验并安装/更新 ViceHook。已经有最新版时不重复下载。
pub fn install(
    directory: &Path,
    cancel: &AtomicBool,
    report: &dyn Fn(String),
    progress: &dyn Fn(u64, u64),
) -> Result<Status, String> {
    #[cfg(not(windows))]
    {
        let _ = (directory, cancel, report, progress);
        return Err("ViceHook 是 Windows 组件，只能在 Windows 上安装。".to_owned());
    }
    #[cfg(windows)]
    {
        let current = status(directory);
        let (release, expected) = resolve_release(report)?;
        match current.version.as_deref() {
            Some(version) if previous_at_least(version, &release.version) => {
                report(format!(
                    "ViceHook {} 已是最新版本（最新 {}）。",
                    version, release.version
                ));
                return Ok(current);
            }
            Some(version) if current.installed => {
                report(format!(
                    "已安装 ViceHook {version}，正在更新到 {}…",
                    release.version
                ));
            }
            None if current.installed => {
                report(format!(
                    "检测到现有 ViceHook（版本未知），正在安装/更新到 {}…",
                    release.version
                ));
            }
            _ => report(format!("正在安装 ViceHook {}…", release.version)),
        }
        let zip = download_zip(&release, &expected, directory, cancel, report, progress)?;
        if cancel.load(Ordering::Relaxed) {
            return Err("已取消。".to_owned());
        }
        let unpacked = crate::app_update::cache_dir(directory)
            .join("vicehook")
            .join(format!("unpacked-{}", release.version));
        let _ = fs::remove_dir_all(&unpacked);
        fs::create_dir_all(&unpacked).map_err(|error| format!("无法创建临时目录：{error}"))?;
        report("正在展开 ViceHook 安装包…".to_owned());
        let result = (|| {
            extract_zip(&zip, &unpacked)?;
            report("正在运行 ViceHook 安装器（请先关闭游戏）…".to_owned());
            let summary = run_installer(&unpacked, directory, cancel)?;
            let after = status(directory);
            if !after.installed {
                let detail = if summary.is_empty() {
                    String::new()
                } else {
                    format!("\n安装器输出：{summary}")
                };
                return Err(format!(
                    "ViceHook 安装器已结束，但 mods 目录里没有找到 {DLL_NAME}。{detail}"
                ));
            }
            write_meta(directory, &release.version)?;
            Ok(after)
        })();
        let _ = fs::remove_dir_all(&unpacked);
        let after = result?;
        progress(1, 1);
        report(format!(
            "ViceHook {} 已就绪：{}",
            after.version.as_deref().unwrap_or(&release.version),
            after.directory
        ));
        Ok(after)
    }
}

/// 已有的版本是否已经不低于最新发布。版本号按数字段比较，例如 0.31.0 与 0.9.0。
fn previous_at_least(installed: &str, latest: &str) -> bool {
    fn parts(version: &str) -> Vec<u64> {
        version
            .split(|c: char| !c.is_ascii_digit())
            .filter(|part| !part.is_empty())
            .filter_map(|part| part.parse::<u64>().ok())
            .collect()
    }
    let (old, new) = (parts(installed), parts(latest));
    if old.is_empty() || new.is_empty() {
        return false;
    }
    for index in 0..old.len().max(new.len()) {
        let a = old.get(index).copied().unwrap_or(0);
        let b = new.get(index).copied().unwrap_or(0);
        if a != b {
            return a > b;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latest_tag_is_read_from_the_first_atom_entry() {
        let atom = r#"<?xml version="1.0"?>
<feed>
  <entry>
    <id>tag:github.com,2008:Repository/1/v0.31.0</id>
    <link rel="alternate" type="text/html" href="https://github.com/0x000NULL/vicehook/releases/tag/v0.31.0"/>
    <title>ViceHook 0.31.0</title>
  </entry>
  <entry>
    <link rel="alternate" type="text/html" href="https://github.com/0x000NULL/vicehook/releases/tag/v0.30.0"/>
  </entry>
</feed>"#;
        let release = parse_latest_atom(atom).expect("release");
        assert_eq!(release.tag, "v0.31.0");
        assert_eq!(release.version, "0.31.0");
        assert!(parse_latest_atom("<feed></feed>").is_none());
        let all = parse_releases_atom(atom);
        assert_eq!(all.iter().map(|r| r.tag.as_str()).collect::<Vec<_>>(), ["v0.31.0", "v0.30.0"]);
    }

    #[test]
    fn release_without_assets_falls_back_to_the_previous_one() {
        let releases = parse_releases_atom(
            r#"<feed>
  <entry><link href="https://github.com/0x000NULL/vicehook/releases/tag/v0.34.0"/></entry>
  <entry><link href="https://github.com/0x000NULL/vicehook/releases/tag/v0.33.2"/></entry>
</feed>"#,
        );
        assert_eq!(releases.len(), 2);
        let digest = "F28C4B142B94FF1127463A40EBEED7840BB9AD4F5985AED4BB51D05098B0F367 *ViceHook-0.33.2-windows-x64.zip";
        let mut tried = Vec::new();
        let picked = select_release(&releases, |release| {
            tried.push(release.tag.clone());
            if release.tag == "v0.34.0" {
                Err("curl: (22) The requested URL returned error: 404".to_owned())
            } else {
                Ok(digest.to_owned())
            }
        })
        .unwrap()
        .expect("fallback release");
        assert_eq!(tried, ["v0.34.0", "v0.33.2"]);
        assert_eq!(picked.0.version, "0.33.2");
        assert!(picked.1.starts_with("f28c4b14"));
        // 真正的网络错误不会被当成 404 吞掉
        let error = select_release(&releases, |_| Err("SSL certificate problem".to_owned())).unwrap_err();
        assert!(error.starts_with("读取 ViceHook 校验值失败："));
    }

    #[test]
    fn sha256_sidecar_takes_the_digest() {
        let digest = "F28C4B142B94FF1127463A40EBEED7840BB9AD4F5985AED4BB51D05098B0F367 *ViceHook-0.31.0-windows-x64.zip";
        assert_eq!(
            parse_sha256(digest).as_deref(),
            Some("f28c4b142b94ff1127463a40ebeed7840bb9ad4f5985aed4bb51d05098b0f367")
        );
        assert!(parse_sha256("not-a-digest *file.zip").is_none());
        assert!(parse_sha256("").is_none());
    }

    #[test]
    fn status_reads_our_meta_or_the_installer_manifest() {
        let dir = std::env::temp_dir().join(format!("hc-vicehook-status-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        assert!(!status(&dir).installed);
        fs::write(dir.join(DLL_NAME), b"dll").unwrap();
        let empty = status(&dir);
        assert!(empty.installed);
        assert_eq!(empty.version, None);

        fs::write(dir.join("ViceHook-installed.json"), r#"{"version":"0.30.0"}"#).unwrap();
        assert_eq!(status(&dir).version.as_deref(), Some("0.30.0"));
        fs::write(dir.join(META_NAME), r#"{"version":"v0.31.0"}"#).unwrap();
        assert_eq!(status(&dir).version.as_deref(), Some("0.31.0"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn version_comparison_is_numeric() {
        assert!(previous_at_least("0.31.0", "0.31.0"));
        assert!(previous_at_least("0.31.0", "0.9.0"));
        assert!(!previous_at_least("0.9.0", "0.31.0"));
        assert!(!previous_at_least("0.30.0", "0.31.0"));
        assert!(!previous_at_least("unknown", "0.31.0"));
    }

    #[test]
    fn update_urls_point_to_the_official_repository() {
        assert!(RELEASES_ATOM.starts_with("https://github.com/0x000NULL/vicehook/"));
        assert!(DOWNLOAD_BASE.starts_with("https://github.com/0x000NULL/vicehook/releases/download"));
    }
    /// 构造一个最小的 PE32+ 映像：DOS 头 + PE 头 + 一节 + 导出表。
    fn fake_pe(exports: &[&str]) -> Vec<u8> {
        let mut bytes = vec![0u8; 0x1000];
        let put16 = |bytes: &mut Vec<u8>, at: usize, value: u16| {
            bytes[at..at + 2].copy_from_slice(&value.to_le_bytes());
        };
        let put32 = |bytes: &mut Vec<u8>, at: usize, value: u32| {
            bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
        };
        bytes[0..2].copy_from_slice(b"MZ");
        let header = 0x80usize;
        put32(&mut bytes, 0x3c, header as u32);
        bytes[header..header + 4].copy_from_slice(b"PE\0\0");
        put16(&mut bytes, header + 6, 1);
        put16(&mut bytes, header + 20, 0xf0);
        let optional = header + 24;
        put16(&mut bytes, optional, 0x20b);
        let directories = optional + 112;
        put32(&mut bytes, directories, 0x1000);
        put32(&mut bytes, directories + 4, 0x100);
        let table = optional + 0xf0;
        bytes[table..table + 5].copy_from_slice(b".text");
        put32(&mut bytes, table + 8, 0x1000);
        put32(&mut bytes, table + 12, 0x1000);
        put32(&mut bytes, table + 16, 0x1000);
        put32(&mut bytes, table + 20, 0x400);
        let directory = 0x400usize;
        put32(&mut bytes, directory + 24, exports.len() as u32);
        put32(&mut bytes, directory + 32, 0x1100);
        let names = 0x1100usize - 0x1000 + 0x400;
        let strings = 0x1200usize - 0x1000 + 0x400;
        let mut cursor = strings;
        for (index, name) in exports.iter().enumerate() {
            put32(&mut bytes, names + index * 4, (cursor - 0x400 + 0x1000) as u32);
            bytes[cursor..cursor + name.len()].copy_from_slice(name.as_bytes());
            cursor += name.len() + 1;
        }
        bytes
    }

    #[test]
    fn export_table_lists_the_functions_vicehook_ships() {
        let bytes = fake_pe(&["scriptRegister", "memRead", "getHookVersion"]);
        let found = exported_functions(&bytes).expect("解析导出表");
        assert_eq!(found, ["scriptRegister", "memRead", "getHookVersion"]);
    }

    #[test]
    fn export_check_reports_missing_functions() {
        let dir = std::env::temp_dir().join(format!("hc-vicehook-exports-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ViceHook.dll");
        fs::write(&path, fake_pe(&["scriptRegister", "memRead"])).unwrap();
        let (ok, missing, count) = export_check(&path);
        assert!(!ok);
        assert_eq!(count, 2);
        assert!(missing.iter().any(|name| name == "patternFind"));
        assert!(!missing.iter().any(|name| name == "memRead"));
        fs::write(&path, b"not a pe").unwrap();
        let (ok, missing, count) = export_check(&path);
        assert!(!ok);
        assert_eq!(count, 0);
        assert_eq!(missing.len(), REQUIRED_EXPORTS.len());
        let _ = fs::remove_dir_all(&dir);
    }

}
