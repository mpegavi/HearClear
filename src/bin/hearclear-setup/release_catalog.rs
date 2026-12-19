//! The catalogue of what upstream publishes.
//!
//! The decisions live in the library (`hearclear::release_catalog`) so they can
//! be tested without a network; this file only supplies the one thing the
//! library cannot have: the HTTP request itself.

use hearclear::{release_catalog::Fetcher, Result};
use std::{
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};

pub use hearclear::release_catalog::{Catalog, Download, Upgrade};

/// How long the setup window waits before asking GitHub again.
pub const LIST_FRESHNESS: Duration = Duration::from_secs(180);

/// 设置窗口、目录探测和完整包按需提取共用的 curl 客户端。
pub(crate) struct Curl;

impl Fetcher for Curl {
    fn get(&mut self, url: &str) -> Result<String> {
        let response = curl()?
            .args([
                "--max-time",
                "15",
                "--connect-timeout",
                "5",
                "--max-filesize",
                "4194304",
            ])
            .arg(url)
            .stderr(Stdio::piped())
            .output()?;
        if !response.status.success() {
            return Err(curl_error(&response.stderr).into());
        }
        Ok(String::from_utf8_lossy(&response.stdout).into_owned())
    }

    fn size(&mut self, url: &str) -> Result<Option<u64>> {
        let response = curl()?
            .args(["--head", "--max-time", "30", "--connect-timeout", "10"])
            .arg(url)
            .stderr(Stdio::piped())
            .output()?;
        if !response.status.success() {
            return Err(curl_error(&response.stderr).into());
        }
        Ok(String::from_utf8_lossy(&response.stdout)
            .lines()
            .filter_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.trim()
                    .eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<u64>().ok())
                    .flatten()
            })
            .last())
    }

    fn range(&mut self, url: &str, first: u64, last: u64) -> Result<Vec<u8>> {
        let expected = last
            .checked_sub(first)
            .and_then(|span| span.checked_add(1))
            .ok_or("分段读取范围无效。")?;
        let response = curl()?
            .args([
                "--max-time",
                "120",
                "--connect-timeout",
                "15",
                "--max-filesize",
            ])
            .arg(expected.to_string())
            .arg("--range")
            .arg(format!("{first}-{last}"))
            .arg(url)
            .stderr(Stdio::piped())
            .output()?;
        if !response.status.success() {
            return Err(curl_error(&response.stderr).into());
        }
        if response.stdout.len() as u64 != expected {
            return Err(format!(
                "分段读取长度不符（期望 {expected} 字节，收到 {} 字节）。",
                response.stdout.len()
            )
            .into());
        }
        Ok(response.stdout)
    }
}

/// 查上游的目录。
///
/// 先问公开发布页（它不吃 GitHub 未登录时每小时 60 次的查询配额），再问
/// 接口，最后用上次记下的那份；全都问不到时给出内置兼容版。
pub fn check(cache: Option<&Path>) -> Catalog {
    Catalog::check(&mut Curl, cache)
}

/// Independent subtitle language index from the translation repository.
pub use hearclear::subtitle_updates::Index as SubtitleIndex;

pub fn subtitle_index() -> std::result::Result<SubtitleIndex, String> {
    let mut fetcher = Curl;
    let text = fetcher
        .get(hearclear::subtitle_updates::DEFAULT_INDEX)
        .map_err(|error| error.to_string())?;
    let mut index = SubtitleIndex::parse(&text).map_err(|error| error.to_string())?;
    // `index.json` 本身不带日期；翻译仓库的 release feed 最新一条就是本次上传时间。
    // 拿不到发布时间不影响语言包本身可用，只是不显示日期。
    if let Ok(feed) = fetcher.get(hearclear::subtitle_updates::TRANSLATION_FEED) {
        index.published = hearclear::release_feed::parse_feed(&feed)
            .into_iter()
            .next()
            .and_then(|release| release.published);
    }
    Ok(index)
}

/// 把 curl 的报错翻译成人能看懂的话。
fn curl_error(stderr: &[u8]) -> String {
    let message: String = String::from_utf8_lossy(stderr)
        .trim()
        .chars()
        .take(140)
        .collect();
    if message.contains("403") {
        format!(
            "GitHub 拒绝了这次请求（403）。未登录时 GitHub 的查询配额是每个 IP 每小时 60 次，\
             同一网络下的人会一起用完；过一会儿会自动恢复，也可以手动下载四库 ZIP 后本地安装。\n{message}"
        )
    } else {
        format!("GitHub 查询失败：{message}")
    }
}

pub fn curl() -> Result<Command> {
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
    let mut command = Command::new(super::resources::system_curl()?);
    command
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
            "--user-agent",
            concat!("HearClear/", env!("CARGO_PKG_VERSION")),
            "--retry",
            "2",
            "--retry-delay",
            "2",
        ])
        .stdin(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);
    Ok(command)
}
