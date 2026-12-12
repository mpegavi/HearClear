//! 自动检查程序新版本：读公开更新源里的 `version.json`，比版本号、下载、展开。

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;

use hearclear::release_feed::{self, Manifest};
use sha2::{Digest, Sha256};

use super::resources;

/// 公开更新源（无令牌可读，不占 GitHub API 配额）。
pub const MANIFEST_URL: &str =
    "https://raw.githubusercontent.com/mpegavi/hearclear-updates/main/version.json";
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");

fn curl_text(url: &str) -> Result<String, String> {
    let output = Command::new("curl")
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
pub fn check() -> Result<Option<Manifest>, String> {
    let text = curl_text(MANIFEST_URL)?;
    let manifest = release_feed::parse_manifest(&text)
        .ok_or_else(|| "更新源里的 version.json 读不懂。".to_owned())?;
    if release_feed::is_newer(CURRENT, &manifest.version) {
        Ok(Some(manifest))
    } else {
        Ok(None)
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
pub fn download(
    manifest: &Manifest,
    cache: &Path,
    status: &dyn Fn(String),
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
    status(format!("正在下载 v{}…", manifest.version));
    let status_line = Command::new("curl")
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
        .arg(&manifest.zip)
        .status()
        .map_err(|error| format!("调用 curl 失败：{error}"))?;
    if !status_line.success() {
        let _ = std::fs::remove_file(&target);
        return Err(format!("下载失败（{status_line}）。",));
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
) -> Result<String, String> {
    let manifest = match check()? {
        Some(manifest) => manifest,
        None => return Ok(String::new()),
    };
    status(format!(
        "发现新版本 v{}（当前 {CURRENT}），正在下载…",
        manifest.version
    ));
    let zip = download(&manifest, &cache_dir(exe_dir), status)?;
    status("正在展开更新包…".to_owned());
    resources::stage_app_update(&zip, exe_dir, cancel, &|_| {})
        .map_err(|error| error.to_string())?;
    Ok(manifest.version)
}
