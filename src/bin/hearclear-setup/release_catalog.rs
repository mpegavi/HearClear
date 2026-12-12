use super::resources::{self, Pack};
use hearclear::{
    database_version::{DatabaseVersion, BUNDLED_VERSION},
    Result,
};
use serde::Deserialize;
use std::{
    process::{Command, Stdio},
    time::Duration,
};

const RELEASES: &str = "https://api.github.com/repos/liusihang/Veyra-LocalizationPlus/releases";
const DOWNLOADS: &str = "https://github.com/liusihang/Veyra-LocalizationPlus/releases/download";
const TAG_PREFIX: &str = "localizationplus-db-";

#[derive(Clone)]
pub struct Download {
    pub version: DatabaseVersion,
    pub filename: String,
    pub digest: String,
    pub size: Option<u64>,
    pub url: String,
    /// 发布日（`YYYY-MM-DD`）。上游的版本号本身就是日期，但 `2026.12.7` 和
    /// `2026.12.20` 放一起看不出版序，界面上要显式写清是哪天发的。
    pub published: Option<String>,
}

/// 上游的增量更新包（`*-Upgrade.zip`，解包后是 `subtitle-update/`）。
/// 它挂在应用发行版下，和数据库整包不是同一批 tag，所以单独一路查。
#[derive(Clone)]
pub struct Upgrade {
    pub filename: String,
    pub digest: String,
    pub size: Option<u64>,
    pub url: String,
    pub published: Option<String>,
}

#[derive(Clone)]
pub struct Catalog {
    pub newest: DatabaseVersion,
    pub packages: [Option<Download>; 4],
    pub upgrade: Option<Upgrade>,
    pub status: Option<String>,
    pub offline: bool,
}

impl Catalog {
    pub fn get(&self, pack: Pack) -> Option<&Download> {
        self.packages[pack as usize].as_ref()
    }

    pub fn check() -> Self {
        match Self::online() {
            Ok(catalog) => catalog,
            Err(error) => Self {
                newest: BUNDLED_VERSION,
                offline: true,
                packages: Pack::ALL.map(|pack| {
                    Some(Download {
                        version: BUNDLED_VERSION,
                        filename: pack.filename("2026.12.7"),
                        digest: pack.bundled_digest().into(),
                        size: None,
                        url: format!(
                            "{DOWNLOADS}/{TAG_PREFIX}2026.12.7/{}",
                            pack.filename("2026.12.7")
                        ),
                        published: None,
                    })
                }),
                upgrade: None,
                status: Some(format!(
                    "暂时查不到上游版本。可下载内置兼容版 {}。\n{error}",
                    BUNDLED_VERSION
                )),
            },
        }
    }

    fn online() -> Result<Self> {
        let mut packages: [Option<Download>; 4] = [None, None, None, None];
        let mut upgrade: Option<Upgrade> = None;
        let mut newest = None;
        for page in 1..=4 {
            let response = curl()?
                .args([
                    "--header",
                    "Accept: application/vnd.github+json",
                    "--max-time",
                    "12",
                    "--connect-timeout",
                    "5",
                    "--max-filesize",
                    "8388608",
                ])
                .arg(format!("{RELEASES}?per_page=100&page={page}"))
                .stderr(Stdio::piped())
                .output()?;
            if !response.status.success() {
                let message: String = String::from_utf8_lossy(&response.stderr)
                    .trim()
                    .chars()
                    .take(140)
                    .collect();
                return Err(format!("GitHub 查询失败：{message}").into());
            }
            let releases: Vec<Release> = serde_json::from_slice(&response.stdout)?;
            let end = releases.len() < 100;
            for release in releases {
                if release.draft || release.prerelease {
                    continue;
                }
                let published = release.published_at.as_deref().and_then(resources::date_of);
                // 增量包挂在应用发行版下（`v2.2.5.2` 这种 tag），和数据库整包
                // 的 `localizationplus-db-*` 不是一批，所以先扫一遍所有发行版。
                for asset in &release.assets {
                    if asset.size == 0 || !resources::is_upgrade_asset(&asset.name) {
                        continue;
                    }
                    let Some(digest) = published_digest(asset, &release.body) else {
                        continue;
                    };
                    let fresher = resources::upgrade_is_fresher(
                        upgrade.as_ref().and_then(|old| old.published.as_deref()),
                        published.as_deref(),
                    );
                    if fresher {
                        upgrade = Some(Upgrade {
                            filename: asset.name.clone(),
                            digest,
                            size: Some(asset.size),
                            url: format!("{DOWNLOADS}/{}/{}", release.tag_name, asset.name),
                            published: published.clone(),
                        });
                    }
                }
                let Some(raw) = release.tag_name.strip_prefix(TAG_PREFIX) else {
                    continue;
                };
                let Ok(version) = raw.parse::<DatabaseVersion>() else {
                    continue;
                };
                newest = Some(newest.map_or(version, |old: DatabaseVersion| old.max(version)));
                for pack in Pack::ALL {
                    let slot = &mut packages[pack as usize];
                    if slot
                        .as_ref()
                        .is_some_and(|download| download.version >= version)
                    {
                        continue;
                    }
                    let filename = pack.filename(raw);
                    let Some(asset) = release
                        .assets
                        .iter()
                        .find(|asset| asset.name == filename && asset.size > 0)
                    else {
                        continue;
                    };
                    let Some(digest) = published_digest(asset, &release.body) else {
                        continue;
                    };
                    *slot = Some(Download {
                        version,
                        url: format!("{DOWNLOADS}/{}/{filename}", release.tag_name),
                        filename,
                        digest,
                        size: Some(asset.size),
                        published: published.clone(),
                    });
                }
            }
            if end || packages.iter().all(Option::is_some) {
                break;
            }
        }
        let newest = newest.ok_or("未找到 LocalizationPlus 数据库发行版。")?;
        if packages.iter().all(Option::is_none) {
            return Err("上游附件暂缺可验证的 SHA-256。".into());
        }
        let incomplete = packages
            .iter()
            .any(|item| item.as_ref().is_none_or(|item| item.version < newest));
        Ok(Self {
            newest,
            packages,
            upgrade,
            offline: false,
            status: incomplete.then(|| "部分库暂缺可验证的最新附件，版本以各项标注为准。".into()),
        })
    }
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default, deserialize_with = "body_or_empty")]
    body: String,
    assets: Vec<Asset>,
}

fn body_or_empty<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> std::result::Result<String, D::Error> {
    Ok(Option::<String>::deserialize(input)?.unwrap_or_default())
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    size: u64,
    digest: Option<String>,
}

fn published_digest(asset: &Asset, body: &str) -> Option<String> {
    let valid = |hash: &str| {
        (hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| hash.to_ascii_lowercase())
    };
    let api = asset
        .digest
        .as_deref()
        .and_then(|s| s.strip_prefix("sha256:"))
        .and_then(valid);
    let mut from_notes = None;
    for line in body.lines() {
        let mut words = line.trim().trim_matches('`').split_whitespace();
        let Some(digest) = words.next().and_then(valid) else {
            continue;
        };
        let filename = words.next().map(|w| w.trim_start_matches('*'));
        if filename == Some(asset.name.as_str()) && words.next().is_none() {
            if from_notes.as_ref().is_some_and(|old| old != &digest) {
                return None;
            }
            from_notes = Some(digest);
        }
    }
    match (api, from_notes) {
        (Some(api), Some(notes)) if api != notes => None,
        (api, notes) => api.or(notes),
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
        ])
        .stdin(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);
    Ok(command)
}

pub const LIST_FRESHNESS: Duration = Duration::from_secs(180);
