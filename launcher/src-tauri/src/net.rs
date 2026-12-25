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

/// 证书吊销检查走不通时的退路：关掉吊销检查再试一次。
///
/// Schannel 默认会查 CRL/OCSP，很多网络（公司网、杀软 HTTPS 扫描、部分宽带）
/// 直接把这个请求拦掉，于是明明证书没问题也报「证书链验证失败」。
#[cfg_attr(not(windows), allow(dead_code))]
pub fn curl_ignore_revocation() -> hearclear::Result<Command> {
    let mut command = curl()?;
    command.arg("--ssl-no-revoke");
    Ok(command)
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

/// SSL/TLS 类失败的排查提示。
///
/// Windows 上 curl 走系统自带的 Schannel：证书链验证、证书吊销检查（CRL/OCSP）
/// 和 HTTPS 中间人代理都会在这里失败，而它们的报错对普通用户来说只是天书。
/// 这里把常见的两类翻译成「发生了什么 + 怎么排查」。
pub fn ssl_error_hint(code: Option<i32>, stderr: &[u8]) -> Option<String> {
    let text: String = String::from_utf8_lossy(stderr).to_string();
    let lower = text.to_ascii_lowercase();
    let certificate = code == Some(60)
        || lower.contains("certificate")
        || lower.contains("unable to get local issuer")
        || lower.contains("schannel: cert")
        || lower.contains("revocation");
    let handshake = code == Some(35)
        || lower.contains("ssl connect error")
        || lower.contains("ssl packet length too long")
        || lower.contains("handshake")
        || lower.contains("tls connect");
    if !certificate && !handshake {
        return None;
    }
    let kind = if certificate {
        "证书链验证失败"
    } else {
        "TLS 握手失败"
    };
    let mut hint = format!(
        "网络请求失败：{kind}（curl 退出码 {}）。\n",
        code.map(|value| value.to_string())
            .unwrap_or_else(|| "未知".to_owned())
    );
    hint.push_str("常见原因与处理：\n");
    hint.push_str("· 系统日期/时间不对时证书会被判为无效，先把时间校准；\n");
    hint.push_str("· Windows 根证书库过旧、或证书吊销检查（CRL/OCSP）走不通：先更新系统，并允许吊销检查的网络访问；\n");
    hint.push_str("· 公司代理 / 杀毒软件的 HTTPS 扫描会替换证书：临时关闭，或把它的根证书装进「受信任的根证书颁发机构」；\n");
    hint.push_str("· 换手机热点或别的网络再试一次：能连上就说明当前网络在拦截 TLS。\n");
    let tail: String = text.trim().chars().take(180).collect();
    if !tail.is_empty() {
        hint.push_str(&format!("原始错误：{tail}"));
    }
    Some(hint)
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
    } else if let Some(hint) = ssl_error_hint(None, stderr) {
        hint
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

#[cfg(test)]
mod tests {
    use super::ssl_error_hint;

    /// 证书链验证失败（curl 退出码 60）要给出可操作的排查步骤。
    #[test]
    fn a_certificate_failure_gets_a_hint() {
        let hint = ssl_error_hint(
            Some(60),
            b"curl: (60) SSL certificate problem: unable to get local issuer certificate",
        )
        .expect("hint");
        assert!(hint.contains("证书链验证失败"));
        assert!(hint.contains("系统日期"));
        assert!(hint.contains("原始错误"));
    }

    /// 握手失败（curl 退出码 35）也要翻译。
    #[test]
    fn a_handshake_failure_gets_a_hint() {
        let hint = ssl_error_hint(Some(35), b"curl: (35) SSL connect error").expect("hint");
        assert!(hint.contains("TLS 握手失败"));
    }

    /// 普通错误不该被当成 SSL 问题。
    #[test]
    fn an_ordinary_error_is_not_a_hint() {
        assert!(ssl_error_hint(Some(22), b"curl: (22) HTTP response code said error: 404").is_none());
    }
}
