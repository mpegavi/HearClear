//! 自动检查程序新版本：读公开更新源里的 `version.json`，比版本号、下载、展开。

use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::time::Duration;
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

use hearclear::release_feed::{self, Manifest};
use sha2::{Digest, Sha256};

use super::resources;

/// 公开更新源（无令牌可读，不占 GitHub API 配额）。
///
/// 官方那条走 raw.githubusercontent.com，部分网络连不上，所以后面备了几条镜像，
/// 按顺序试到能用的为止。
pub const MANIFESTS: &[&str] = &[
    "https://raw.githubusercontent.com/mpegavi/hearclear-updates/main/version.json",
    "https://cdn.jsdelivr.net/gh/mpegavi/hearclear-updates@main/version.json",
    "https://ghfast.top/https://raw.githubusercontent.com/mpegavi/hearclear-updates/main/version.json",
    "https://raw.gitmirror.com/mpegavi/hearclear-updates/main/version.json",
];
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");

/// 跑 curl 但不弹控制台窗口。
///
/// 用系统目录里的 curl.exe，避开 PATH 里被塞进来的同名程序；
/// `CREATE_NO_WINDOW` 让它安安静静地跑，设置窗口旁边不会再多出 DOS 窗口。
fn curl_command() -> Command {
    let mut command = match resources::system_curl() {
        Ok(path) => Command::new(path),
        Err(_) => Command::new("curl"),
    };
    command.creation_flags(CREATE_NO_WINDOW);
    command
}

fn curl_text(url: &str) -> Result<String, String> {
    let output = curl_command()
        .args([
            "--disable",
            "--fail",
            "--silent",
            "--show-error",
            "--location",
            "--max-redirs",
            "6",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--connect-timeout",
            "15",
            "--max-time",
            "60",
            "--user-agent",
            concat!("HearClear/", env!("CARGO_PKG_VERSION")),
            url,
        ])
        .output()
        .map_err(|error| format!("调用 curl 失败：{error}"))?;
    if !output.status.success() {
        return Err(format!(
            "读取更新源失败（{}）。检查网络后重试。",
            output.status
        ));
    }
    String::from_utf8(output.stdout).map_err(|_| "更新源返回的不是文本。".to_owned())
}

/// 有更新的版本就返回清单；已经是最新返回 `Ok(None)`。
///
/// 依次试各个地址；全都不通就把每一处的失败原因都报出来，别只丢一句「失败」。
pub fn check() -> Result<Option<Manifest>, String> {
    let mut problems = Vec::new();
    let mut manifests = Vec::new();
    for url in MANIFESTS {
        match curl_text(url) {
            Ok(text) => {
                let Some(manifest) = release_feed::parse_manifest(&text) else {
                    problems.push(format!("{url}：内容读不懂"));
                    continue;
                };
                manifests.push(manifest);
            }
            Err(error) => problems.push(format!("{url}：{error}")),
        }
    }
    // 镜像可能有缓存，取各家里版本号最大的那个，别被旧缓存骗了。
    match release_feed::newest(&manifests) {
        Some(manifest) if release_feed::is_newer(CURRENT, &manifest.version) => Ok(Some(manifest)),
        Some(_) => Ok(None),
        None => Err(format!(
            "更新源都连不上：\n{}\n可以用浏览器打开 {} 手动下载。",
            problems.join("\n"),
            MANIFESTS[0]
        )),
    }
}

fn sha256_of(path: &Path) -> Result<String, String> {
    let mut file = std::fs::File::open(path).map_err(|error| error.to_string())?;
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

/// 下载安装包到 `cache`，长度与 sha256 都对得上才算成功。
///
/// 下载的同时盯着文件大小报进度：包里三十兆，界面上要看得见它一点点长大。
pub fn download(
    manifest: &Manifest,
    cache: &Path,
    status: &dyn Fn(String),
    progress: &dyn Fn(u64, u64),
) -> Result<PathBuf, String> {
    std::fs::create_dir_all(cache).map_err(|error| error.to_string())?;
    let target = cache.join(format!("HearClear-v{}-windows-x64.zip", manifest.version));
    if target.is_file() {
        if let Some(expected) = &manifest.sha256 {
            if sha256_of(&target).ok().as_deref() == Some(expected.as_str()) {
                status("安装包已在缓存里，正在展开…".to_owned());
                return Ok(target);
            }
        }
    }
    // 官方地址连不上时换镜像试，同一个文件，校验还是按长度 + sha256 走。
    let mut urls = vec![manifest.zip.clone()];
    urls.push(format!("https://ghfast.top/{}", manifest.zip));
    urls.push(format!("https://gh-proxy.com/{}", manifest.zip));
    let mut problems = Vec::new();
    let mut fetched = false;
    for url in &urls {
        status(format!("正在下载 v{}…", manifest.version));
        let mut child = curl_command()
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
                "1800",
                "--user-agent",
                concat!("HearClear/", env!("CARGO_PKG_VERSION")),
                "--output",
                &target.to_string_lossy(),
            ])
            .arg(url)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| format!("调用 curl 失败：{error}"))?;
        let outcome = loop {
            match child.try_wait() {
                Ok(Some(exit)) => break Ok(exit),
                Ok(None) => {
                    let done = std::fs::metadata(&target).map_or(0, |meta| meta.len());
                    progress(done, manifest.size.unwrap_or(0));
                    std::thread::sleep(Duration::from_millis(300));
                }
                Err(error) => break Err(format!("等待下载进程出错：{error}")),
            }
        };
        let status_line = match outcome {
            Ok(exit) => exit,
            Err(error) => {
                let _ = std::fs::remove_file(&target);
                return Err(error);
            }
        };
        if status_line.success() {
            fetched = true;
            break;
        }
        problems.push(format!("{url}：{status_line}"));
        let _ = std::fs::remove_file(&target);
    }
    if !fetched {
        return Err(format!("下载失败：\n{}", problems.join("\n")));
    }
    let length = std::fs::metadata(&target)
        .map(|meta| meta.len())
        .unwrap_or(0);
    if let Some(size) = manifest.size {
        if length != size {
            let _ = std::fs::remove_file(&target);
            return Err(format!(
                "下载到的文件是 {length} 字节，更新源说 {size} 字节，已丢弃。"
            ));
        }
    }
    if let Some(expected) = &manifest.sha256 {
        let actual = sha256_of(&target)?;
        if &actual != expected {
            let _ = std::fs::remove_file(&target);
            return Err(format!(
                "校验失败：期望 {expected}，实际 {actual}，已丢弃。"
            ));
        }
    }
    Ok(target)
}

/// 缓存目录：`%LOCALAPPDATA%\HearClear\updates`，取不到就放在程序旁边。
pub fn cache_dir(exe_dir: &Path) -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(|base| PathBuf::from(base).join("HearClear").join("updates"))
        .unwrap_or_else(|| exe_dir.join(".hearclear-updates"))
}

/// 检查 → 下载 → 展开 → 起替换脚本。返回装好的版本号。
pub fn check_and_prepare(
    exe_dir: &Path,
    cancel: &AtomicBool,
    status: &dyn Fn(String),
    progress: &dyn Fn(u64, u64),
) -> Result<String, String> {
    let manifest = match check()? {
        Some(manifest) => manifest,
        None => return Ok(String::new()),
    };
    status(format!(
        "发现新版本 v{}（当前 {CURRENT}），正在下载…",
        manifest.version
    ));
    let zip = download(&manifest, &cache_dir(exe_dir), status, progress)?;
    status("正在展开更新包…".to_owned());
    // 展开阶段没有字节数可报，进度条走「总量未知」的那条动画。
    progress(0, 0);
    resources::stage_app_update(&zip, exe_dir, cancel, &|line| status(line))
        .map_err(|error| error.to_string())?;
    progress(1, 1);
    Ok(manifest.version)
}
