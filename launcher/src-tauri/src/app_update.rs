//! 程序自身更新：读公开更新源里的 `version.json`，比版本号、下载、校验摘要、展开。
//!
//! 真正的替换发生在设置程序关闭之后：`install::stage_app_update` 把新文件摊到
//! `<exe 目录>/.hearclear-update/` 并写一个 `apply-hearclear-update.cmd`，
//! 等待本进程退出后 `xcopy` 覆盖、重启。

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::net::Fetcher;
use hearclear::release_feed::{self, Manifest};
use sha2::{Digest, Sha256};

/// 公开更新源（无令牌可读，不占 GitHub API 配额）。官方那条走 raw.githubusercontent.com，
/// 部分网络连不上，所以后面备了几条镜像，按顺序试到能用的为止。
pub const MANIFESTS: &[&str] = &[
    "https://raw.githubusercontent.com/mpegavi/hearclear-mods/main/version.json",
    "https://cdn.jsdelivr.net/gh/mpegavi/hearclear-mods@main/version.json",
    "https://ghfast.top/https://raw.githubusercontent.com/mpegavi/hearclear-mods/main/version.json",
    "https://raw.gitmirror.com/mpegavi/hearclear-mods/main/version.json",
];

/// 公开更新源的发布页 atom：不经过 raw 的 5 分钟 CDN 缓存，用来及时发现新 tag。
pub const RELEASES_ATOM: &str = "https://github.com/mpegavi/hearclear-mods/releases.atom";
/// 每个镜像 release 都附有一份该版本的 `version.json` 资产，按 tag 直接取。
const RELEASE_DOWNLOAD_BASE: &str = "https://github.com/mpegavi/hearclear-mods/releases/download";

/// 当前程序版本（与主 crate 的 `Cargo.toml` 一致，由 `build.rs` 带进来）。
pub const CURRENT: &str = env!("HEARCLEAR_VERSION");

/// 读取更新源发布页 atom 里最新的合法版本 tag（`vX.Y.Z` → `vX.Y.Z` / `X.Y.Z`）。
pub fn parse_atom_release(text: &str) -> Option<(String, String)> {
    use hearclear::database_version::DatabaseVersion;
    let marker = "/releases/tag/";
    let mut best: Option<(DatabaseVersion, String, String)> = None;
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
        let version = tag.trim_start_matches('v').to_owned();
        let Ok(parsed) = version.parse::<DatabaseVersion>() else {
            continue;
        };
        if best.as_ref().is_none_or(|(current, _, _)| parsed > *current) {
            best = Some((parsed, tag, version));
        }
    }
    best.map(|(_, tag, version)| (tag, version))
}

/// 有更新的版本就返回清单；已经是最新返回 `Ok(None)`。
///
/// 依次试各个地址；全都不通就把每一处的失败原因都报出来，别只丢一句「失败」。
pub fn check() -> Result<Option<Manifest>, String> {
    let mut problems = Vec::new();
    let mut manifests = Vec::new();
    for url in MANIFESTS {
        let mut fetcher = crate::net::Curl;
        match fetcher.get(url) {
            Ok(text) => match release_feed::parse_manifest(&text) {
                Some(manifest) => manifests.push(manifest),
                None => problems.push(format!("{url}：内容读不懂")),
            },
            Err(error) => problems.push(format!("{url}：{error}")),
        }
    }
    // raw 等源有约 5 分钟缓存；再用不缓存更新源发布页 atom 找最新 tag，
    // 如果比清单里的新，就按 tag 取该 release 附带的 version.json 资产。
    let mut stale_hint: Option<String> = None;
    if let Ok(atom) = crate::net::Curl.get(RELEASES_ATOM) {
        if let Some((tag, version)) = parse_atom_release(&atom) {
            let known_newest = release_feed::newest(&manifests).map(|manifest| manifest.version);
            let atom_is_newer = known_newest
                .as_deref()
                .is_none_or(|known| release_feed::is_newer(known, &version));
            if atom_is_newer && release_feed::is_newer(CURRENT, &version) {
                let url = format!("{RELEASE_DOWNLOAD_BASE}/{tag}/version.json");
                match crate::net::Curl.get(&url) {
                    Ok(text) => {
                        if let Some(manifest) = release_feed::parse_manifest(&text) {
                            manifests.push(manifest);
                        } else {
                            problems.push(format!("{url}：内容读不懂"));
                        }
                    }
                    Err(error) => {
                        problems.push(format!("{url}：{error}"));
                        stale_hint = Some(format!(
                            "更新源已经发布 v{version}，但该版本的更新清单还没准备好，请稍后再试。"
                        ));
                    }
                }
            }
        }
    }
    // 镜像可能有缓存，取各家里版本号最大的那个，别被旧缓存骗了。
    match release_feed::newest(&manifests) {
        Some(manifest) if release_feed::is_newer(CURRENT, &manifest.version) => Ok(Some(manifest)),
        Some(_) if stale_hint.is_none() => Ok(None),
        _ => Err(stale_hint.unwrap_or_else(|| {
            format!(
                "更新源都连不上：\n{}\n可以用浏览器打开 {} 手动下载。",
                problems.join("\n"),
                MANIFESTS[0]
            )
        })),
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
    cancel: &AtomicBool,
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
        if cancel.load(Ordering::Relaxed) {
            return Err("已取消。".to_owned());
        }
        status(format!("正在下载 v{}…", manifest.version));
        let mut command = crate::net::curl().map_err(|error| error.to_string())?;
        let mut child = command
            .args([
                "--connect-timeout",
                "20",
                "--max-time",
                "1800",
                "--output",
            ])
            .arg(&target)
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| format!("调用 curl 失败：{error}"))?;
        let outcome = loop {
            match child.try_wait() {
                Ok(Some(exit)) => break Ok(exit),
                Ok(None) => {
                    if cancel.load(Ordering::Relaxed) {
                        let _ = child.kill();
                        let _ = child.wait();
                        let _ = std::fs::remove_file(&target);
                        return Err("已取消。".to_owned());
                    }
                    let done = std::fs::metadata(&target).map_or(0, |meta| meta.len());
                    progress(done, manifest.size.unwrap_or(0));
                    std::thread::sleep(Duration::from_millis(300));
                }
                Err(error) => break Err(format!("等待下载进程出错：{error}")),
            }
        };
        let exit = match outcome {
            Ok(exit) => exit,
            Err(error) => {
                let _ = std::fs::remove_file(&target);
                return Err(error);
            }
        };
        if exit.success() {
            fetched = true;
            break;
        }
        problems.push(format!("{url}：{exit}"));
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

/// 检查 → 下载 → 展开 → 写替换脚本。返回准备好的版本号；已是最新返回空串。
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
    let zip = download(&manifest, &cache_dir(exe_dir), cancel, status, progress)?;
    status("正在展开更新包…".to_owned());
    // 展开阶段没有字节数可报，进度条走「总量未知」的那条动画。
    progress(0, 0);
    crate::install::stage_app_update(&zip, exe_dir, cancel, &|line| status(line))
        .map_err(|error| error.to_string())?;
    progress(1, 1);
    Ok(manifest.version)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_urls_are_https() {
        assert!(!MANIFESTS.is_empty());
        for url in MANIFESTS {
            assert!(url.starts_with("https://"), "{url}");
        }
    }

    #[test]
    fn atom_release_picks_the_newest_valid_tag() {
        let atom = r#"<feed>
  <entry><link href="https://github.com/mpegavi/hearclear-mods/releases/tag/v3.4.12"/></entry>
  <entry><link href="https://github.com/mpegavi/hearclear-mods/releases/tag/v3.4.14"/></entry>
  <entry><link href="https://github.com/mpegavi/hearclear-mods/releases/tag/v3.4.13"/></entry>
  <entry><link href="https://github.com/mpegavi/hearclear-mods/releases/tag/not-a-version"/></entry>
</feed>"#;
        let (tag, version) = parse_atom_release(atom).expect("release");
        assert_eq!(tag, "v3.4.14");
        assert_eq!(version, "3.4.14");
        assert!(parse_atom_release("<feed></feed>").is_none());
    }

    #[test]
    fn current_version_comes_from_the_main_crate() {
        // build.rs 从主 crate 的 Cargo.toml 带回版本号：看起来像 x.y.z。
        assert!(CURRENT.split('.').count() >= 3, "{CURRENT}");
        assert!(CURRENT.chars().next().is_some_and(|c| c.is_ascii_digit()));
    }
}
