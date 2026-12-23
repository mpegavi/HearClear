//! 网络访问：统一走系统自带的 curl。
//!
//! Windows 用系统目录里的 `curl.exe`（避开 PATH 里被塞进来的同名程序），
//! 其它平台用 `curl`。发布页查询、附件下载、按 Range 读取完整包分卷都走这里。

use std::path::PathBuf;
use std::process::Command;

pub use hearclear::release_catalog::Fetcher;

pub use hearclear::release_catalog::{Download, Upgrade};

/// curl 可执行文件的位置。
pub fn curl_program() -> PathBuf {
    #[cfg(windows)]
    if let Ok(root) = std::env::var("SystemRoot") {
        let path = PathBuf::from(root).join("System32").join("curl.exe");
        if path.is_file() {
            return path;
        }
    }
    PathBuf::from("curl")
}

/// 跑 curl 但不弹控制台窗口。
pub fn curl() -> hearclear::Result<Command> {
    let mut command = Command::new(curl_program());
    command.args([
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
        concat!("HearClear-launcher/", env!("CARGO_PKG_VERSION")),
        "--retry",
        "2",
        "--retry-delay",
        "2",
    ]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    Ok(command)
}

/// 把 curl 的报错翻译成人能看懂的话。
pub fn curl_error(stderr: &[u8]) -> String {
    let text: String = String::from_utf8_lossy(stderr)
        .trim()
        .chars()
        .take(180)
        .collect();
    if text.contains("403") {
        format!(
            "GitHub 拒绝了这次请求（403）。未登录时查询配额是每个 IP 每小时 60 次，\
             同一网络下的人会一起用完；过一会儿会自动恢复。\n{text}"
        )
    } else if text.is_empty() {
        "网络请求失败。".to_owned()
    } else {
        text
    }
}

/// 发布页、附件大小与 Range 读取的共用客户端。
pub struct Curl;

impl Fetcher for Curl {
    fn get(&mut self, url: &str) -> hearclear::Result<String> {
        let output = curl()?
            .args([
                "--max-time",
                "15",
                "--connect-timeout",
                "5",
                "--max-filesize",
                "4194304",
            ])
            .arg(url)
            .output()?;
        if !output.status.success() {
            return Err(curl_error(&output.stderr).into());
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    fn size(
        &mut self,
        url: &str,
    ) -> std::result::Result<Option<u64>, Box<dyn std::error::Error + Send + Sync>> {
        let output = curl()?
            .args(["--head", "--max-time", "30", "--connect-timeout", "10"])
            .arg(url)
            .output()?;
        if !output.status.success() {
            return Err(curl_error(&output.stderr).into());
        }
        Ok(String::from_utf8_lossy(&output.stdout)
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

    fn range(
        &mut self,
        url: &str,
        first: u64,
        last: u64,
    ) -> std::result::Result<Vec<u8>, Box<dyn std::error::Error + Send + Sync>> {
        let expected = last
            .checked_sub(first)
            .and_then(|span| span.checked_add(1))
            .ok_or("分段读取范围无效。")?;
        let output = curl()?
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
            .output()?;
        if !output.status.success() {
            return Err(curl_error(&output.stderr).into());
        }
        if output.stdout.len() as u64 != expected {
            return Err(format!(
                "分段读取长度不符（期望 {expected} 字节，收到 {} 字节）。",
                output.stdout.len()
            )
            .into());
        }
        Ok(output.stdout)
    }
}
