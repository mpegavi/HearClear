//! The catalogue of what upstream publishes.
//!
//! GitHub's REST API allows 60 unauthenticated requests per hour per IP, and
//! a shared network burns that in minutes. The setup window then answers with a
//! bare "403" while the user cannot see what is on offer at all. So the
//! catalogue is read from the public release pages first — they are not metered
//! — and the API stays as a fallback for the details only the API carries.
//!
//! The HTTP part is behind [`Fetcher`], so the whole decision tree can be
//! tested without a network.

use crate::{
    database_version::{DatabaseVersion, BUNDLED_VERSION},
    radio::Channel,
    release_feed::{self, FeedAsset},
    Result,
};
use serde::{Deserialize, Serialize};
use std::path::Path;

const RELEASES: &str = "https://api.github.com/repos/liusihang/Veyra-LocalizationPlus/releases";
pub const FEED: &str = "https://github.com/liusihang/Veyra-LocalizationPlus/releases.atom";
pub const ASSETS: &str =
    "https://github.com/liusihang/Veyra-LocalizationPlus/releases/expanded_assets";
pub const DOWNLOADS: &str = "https://github.com/liusihang/Veyra-LocalizationPlus/releases/download";
const TAG_PREFIX: &str = "localizationplus-db-";
/// Where the last good answer is kept, so a rate-limited GitHub does not take
/// the update check away entirely.
const CACHE_FILE: &str = ".hearclear-catalog.json";

/// The four libraries the game wants.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Pack {
    Radio,
    Music,
    Npc,
    Police,
}

impl Pack {
    pub const ALL: [Self; 4] = [Self::Radio, Self::Music, Self::Npc, Self::Police];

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
            Self::Music => Channel::Music,
            Self::Npc => Channel::Npc,
            Self::Police => Channel::Police,
        }
    }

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
            Self::Music => "b8fa55e98699c6a19a0a9612b8650a69946d120b3231d70df1e56ea6a59be3d8",
            Self::Npc => "59e95a3fbc1a602ab12f02780d0c74ffccabf9b3a3e5015f47881e62a3efc991",
            Self::Police => "9b7c8893a8080e6ed0accdd86ebab10e4b767629dffe839b774e8fa066429721",
        }
    }
}

/// Only `*-Upgrade.zip` counts: the full packs are called
/// `LocalizationPlus-Database-Police-2026.12.7.zip`.
pub fn is_upgrade_asset(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".zip") && lower.contains("upgrade")
}

/// True when `candidate` is a newer upgrade than `current`. Dates are
/// `YYYY-MM-DD`, so they compare as text; a dated release always beats an
/// undated one, because the undated one came from a page we could not read.
pub fn upgrade_is_fresher(current: Option<&str>, candidate: Option<&str>) -> bool {
    match (current, candidate) {
        (None, _) => true,
        (Some(_), None) => false,
        (Some(current), Some(candidate)) => candidate > current,
    }
}

/// GitHub hands back `2026-12-07T09:12:33Z`; the setup window only needs the day.
pub fn date_of(published_at: &str) -> Option<String> {
    release_feed::date_of(published_at)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Upgrade {
    pub filename: String,
    pub digest: String,
    pub size: Option<u64>,
    pub url: String,
    pub published: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Catalog {
    pub newest: DatabaseVersion,
    pub packages: [Option<Download>; 4],
    pub upgrade: Option<Upgrade>,
    pub status: Option<String>,
    /// 只有内置兼容版可下载。
    pub offline: bool,
    /// 这份目录来自本地缓存，而不是刚刚问过 GitHub。
    pub cached: bool,
}

/// Where the catalogue text comes from. The installer answers with curl; the
/// tests answer with a page that was recorded earlier.
pub trait Fetcher {
    fn get(&mut self, url: &str) -> Result<String>;
}

impl Catalog {
    pub fn get(&self, pack: Pack) -> Option<&Download> {
        self.packages[pack as usize].as_ref()
    }

    /// 查上游的数据库发行版。
    ///
    /// `cache` 是资源目录：查到的结果会记在那里，下次即使 GitHub 拒绝查询，
    /// 也还能告诉用户现在能装哪一版。
    pub fn check(fetcher: &mut impl Fetcher, cache: Option<&Path>) -> Self {
        match Self::online(fetcher, cache) {
            Ok(catalog) => catalog,
            Err(error) => Self::fallback(error.to_string()),
        }
    }

    fn online(fetcher: &mut impl Fetcher, cache: Option<&Path>) -> Result<Self> {
        let mut problems = Vec::new();
        // 发布页先问：它不吃 GitHub 未登录时每小时 60 次的配额。
        match Self::from_feed(fetcher) {
            Ok(catalog) => {
                Self::remember(cache, &catalog);
                return Ok(catalog);
            }
            Err(error) => problems.push(format!("发布页：{error}")),
        }
        // 再问接口：它能给出版本里没有的附件摘要，但配额有限。
        match Self::from_api(fetcher) {
            Ok(catalog) => {
                Self::remember(cache, &catalog);
                return Ok(catalog);
            }
            Err(error) => problems.push(format!("接口：{error}")),
        }
        // 最后用上次记下的目录，别让一次限流把更新检查整个夺走。
        if let Some(mut catalog) = Self::recalled(cache) {
            catalog.status = Some(format!(
                "GitHub 现在查不到新版本，下面是上次记下的那一份（{}）。{}",
                catalog.published_label(),
                problems.join("；")
            ));
            return Ok(catalog);
        }
        Err(problems.join("；").into())
    }

    /// 从公开发布页读目录：`releases.atom` 给出 tag、日期和发行说明，
    /// `expanded_assets/<tag>` 给出附件名和体积。整条路不需要访问 API。
    fn from_feed(fetcher: &mut impl Fetcher) -> Result<Self> {
        let xml = fetcher.get(FEED)?;
        let releases = release_feed::parse_feed(&xml);
        if releases.is_empty() {
            return Err("发布页没有条目。".into());
        }
        let Some(database) = releases
            .iter()
            .filter(|release| release.tag.starts_with(TAG_PREFIX))
            .max_by_key(|release| version_of(&release.tag))
        else {
            return Err("发布页里没有数据库发行版。".into());
        };
        let raw = database
            .tag
            .strip_prefix(TAG_PREFIX)
            .unwrap_or_default()
            .to_string();
        let version: DatabaseVersion = raw.parse()?;
        let assets = assets_of(fetcher, &database.tag)?;
        let filenames: Vec<String> = Pack::ALL.map(|pack| pack.filename(&raw)).to_vec();
        let picked = release_feed::pick_packages(database, &assets, &filenames);
        let mut packages: [Option<Download>; 4] = [None, None, None, None];
        for (index, item) in picked.iter().enumerate() {
            let Some(item) = item else {
                continue;
            };
            packages[index] = Some(Download {
                version,
                filename: item.filename.clone(),
                digest: item.digest.clone(),
                size: item.size,
                url: format!("{DOWNLOADS}/{}/{}", database.tag, item.filename),
                published: database.published.clone(),
            });
        }
        // 增量包挂在应用发行版下（`v2.2.5.2` 这种 tag），和数据库整包不是
        // 一批，所以按发布页从新到旧找第一个带 `*-Upgrade.zip` 的发行版。
        let mut upgrade: Option<Upgrade> = None;
        for release in &releases {
            if release.tag.starts_with(TAG_PREFIX) {
                continue;
            }
            let Ok(assets) = assets_of(fetcher, &release.tag) else {
                continue;
            };
            let Some(found) =
                release_feed::pick_upgrade(release, &assets, |name| is_upgrade_asset(name))
            else {
                continue;
            };
            // 应用发行版的说明里常常不写哈希，哈希在同目录的 `SHA256SUMS.txt`。
            let digest = if found.digest.is_empty() {
                checksums_of(fetcher, &release.tag, &found.filename).unwrap_or_default()
            } else {
                found.digest.clone()
            };
            if digest.is_empty() {
                continue;
            }
            let fresher = upgrade_is_fresher(
                upgrade.as_ref().and_then(|old| old.published.as_deref()),
                release.published.as_deref(),
            );
            if fresher {
                upgrade = Some(Upgrade {
                    filename: found.filename.clone(),
                    digest,
                    size: found.size,
                    url: format!("{DOWNLOADS}/{}/{}", release.tag, found.filename),
                    published: release.published.clone(),
                });
            }
            break;
        }
        if packages.iter().all(Option::is_none) {
            return Err("发布页里没有带校验值的数据库附件。".into());
        }
        let incomplete = packages
            .iter()
            .any(|item| item.as_ref().is_none_or(|item| item.version < version));
        Ok(Self {
            newest: version,
            packages,
            upgrade,
            status: incomplete.then(|| "部分库暂缺可验证的最新附件，版本以各项标注为准。".into()),
            offline: false,
            cached: false,
        })
    }

    /// 走 API 的老路。配额只有每小时 60 次，所以只取第一页（最近 100 个
    /// 发行版），最新的数据库 tag 一定在里面。
    fn from_api(fetcher: &mut impl Fetcher) -> Result<Self> {
        let mut packages: [Option<Download>; 4] = [None, None, None, None];
        let mut upgrade: Option<Upgrade> = None;
        let mut newest = None;
        let text = fetcher.get(&format!("{RELEASES}?per_page=100&page=1"))?;
        let releases: Vec<Release> = serde_json::from_str(&text)?;
        for release in releases {
            if release.draft || release.prerelease {
                continue;
            }
            let published = release.published_at.as_deref().and_then(date_of);
            for asset in &release.assets {
                if asset.size == 0 || !is_upgrade_asset(&asset.name) {
                    continue;
                }
                let Some(digest) =
                    published_digest(&asset.name, asset.digest.as_deref(), &release.body)
                else {
                    continue;
                };
                let fresher = upgrade_is_fresher(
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
                let Some(digest) =
                    published_digest(&asset.name, asset.digest.as_deref(), &release.body)
                else {
                    continue;
                };
                *slot = Some(Download {
                    version,
                    filename: filename.clone(),
                    digest,
                    size: Some(asset.size),
                    url: format!("{DOWNLOADS}/{}/{}", release.tag_name, filename),
                    published: published.clone(),
                });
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
            status: incomplete.then(|| "部分库暂缺可验证的最新附件，版本以各项标注为准。".into()),
            offline: false,
            cached: false,
        })
    }

    fn fallback(error: String) -> Self {
        Self {
            newest: BUNDLED_VERSION,
            offline: true,
            cached: false,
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
        }
    }

    fn published_label(&self) -> String {
        self.packages
            .iter()
            .filter_map(|item| item.as_ref())
            .filter_map(|item| item.published.as_deref())
            .max()
            .unwrap_or("日期不详")
            .to_string()
    }

    fn remember(cache: Option<&Path>, catalog: &Self) {
        let Some(dir) = cache else {
            return;
        };
        let file = CacheFile {
            newest: catalog.newest.to_string(),
            packages: catalog.packages.clone(),
            upgrade: catalog.upgrade.clone(),
        };
        if let Ok(text) = serde_json::to_string_pretty(&file) {
            let _ = std::fs::write(dir.join(CACHE_FILE), text);
        }
    }

    fn recalled(cache: Option<&Path>) -> Option<Self> {
        let dir = cache?;
        let text = std::fs::read_to_string(dir.join(CACHE_FILE)).ok()?;
        let file: CacheFile = serde_json::from_str(&text).ok()?;
        let newest: DatabaseVersion = file.newest.parse().ok()?;
        Some(Self {
            newest,
            packages: file.packages,
            upgrade: file.upgrade,
            status: None,
            offline: false,
            cached: true,
        })
    }
}

/// 数据库 tag 里的版本号。
fn version_of(tag: &str) -> Option<DatabaseVersion> {
    tag.strip_prefix(TAG_PREFIX)?.parse().ok()
}

fn assets_of(fetcher: &mut impl Fetcher, tag: &str) -> Result<Vec<FeedAsset>> {
    let html = fetcher.get(&format!("{ASSETS}/{tag}"))?;
    Ok(release_feed::parse_assets(&html))
}

/// The hash of one file, taken from the `SHA256SUMS.txt` of a release.
fn checksums_of(fetcher: &mut impl Fetcher, tag: &str, filename: &str) -> Option<String> {
    let text = fetcher
        .get(&format!("{DOWNLOADS}/{tag}/SHA256SUMS.txt"))
        .ok()?;
    release_feed::digest_list(&text)
        .into_iter()
        .find(|(name, _)| name == filename)
        .map(|(_, digest)| digest)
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

/// 附件的校验值：接口给的 `digest`，或者发行说明里那一行「哈希 文件名」。
/// 两边都有却对不上，说明上游自己前后不一致，这份附件就不能用了。
fn published_digest(name: &str, api: Option<&str>, body: &str) -> Option<String> {
    let valid = |hash: &str| {
        (hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .then(|| hash.to_ascii_lowercase())
    };
    let api = api
        .and_then(|value| value.strip_prefix("sha256:"))
        .and_then(valid);
    let notes = release_feed::digest_for(body, name);
    match (api, notes) {
        (Some(api), Some(notes)) if api != notes => None,
        (api, notes) => api.or(notes),
    }
}

/// The last good answer, written next to the resources.
#[derive(Serialize, Deserialize)]
struct CacheFile {
    newest: String,
    packages: [Option<Download>; 4],
    upgrade: Option<Upgrade>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    struct Page {
        pages: HashMap<String, String>,
        asked: Vec<String>,
    }

    impl Fetcher for Page {
        fn get(&mut self, url: &str) -> Result<String> {
            self.asked.push(url.to_string());
            self.pages
                .get(url)
                .cloned()
                .ok_or_else(|| format!("no page for {url}").into())
        }
    }

    const FEED_PAGE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <entry>
    <updated>2026-12-10T05:46:50Z</updated>
    <link rel="alternate" type="text/html" href="https://github.com/owner/repo/releases/tag/v2.2.5.2"/>
    <content type="html">&lt;p&gt;应用&lt;/p&gt;</content>
  </entry>
  <entry>
    <updated>2026-12-07T11:57:22Z</updated>
    <link rel="alternate" type="text/html" href="https://github.com/owner/repo/releases/tag/localizationplus-db-2026.12.7"/>
    <content type="html">&lt;p&gt;四库&lt;/p&gt;
&lt;p&gt;752cbc5989043e1823670ee5f25161eb730424a6d623ffcccd90371cb5705186  LocalizationPlus-Database-Radio-2026.12.7.zip&lt;/p&gt;
&lt;p&gt;b8fa55e98699c6a19a0a9612b8650a69946d120b3231d70df1e56ea6a59be3d8  LocalizationPlus-Database-Music-2026.12.7.zip&lt;/p&gt;
&lt;p&gt;59e95a3fbc1a602ab12f02780d0c74ffccabf9b3a3e5015f47881e62a3efc991  LocalizationPlus-Database-NPC-2026.12.7.zip&lt;/p&gt;
&lt;p&gt;9b7c8893a8080e6ed0accdd86ebab10e4b767629dffe839b774e8fa066429721  LocalizationPlus-Database-Police-2026.12.7.zip&lt;/p&gt;</content>
  </entry>
</feed>"#;

    fn assets_page(names: &[(&str, &str)]) -> String {
        let mut html = String::new();
        for (name, size) in names {
            html.push_str(&format!(
                "<div><span><a href=\"/owner/repo/releases/download/localizationplus-db-2026.12.7/{name}\" rel=\"nofollow\"><span>{name}</span></a></span><span>{size}</span></div>\n"
            ));
        }
        html
    }

    fn pages() -> Page {
        let mut map = HashMap::new();
        map.insert(FEED.to_string(), FEED_PAGE.to_string());
        map.insert(
            format!("{ASSETS}/localizationplus-db-2026.12.7"),
            assets_page(&[
                ("LocalizationPlus-Database-Radio-2026.12.7.zip", "48.3 MB"),
                ("LocalizationPlus-Database-Music-2026.12.7.zip", "79.3 MB"),
                ("LocalizationPlus-Database-NPC-2026.12.7.zip", "34.6 MB"),
                ("LocalizationPlus-Database-Police-2026.12.7.zip", "1.87 GB"),
            ]),
        );
        Page {
            pages: map,
            asked: Vec::new(),
        }
    }

    #[test]
    fn an_upgrade_file_is_recognised_by_its_name() {
        assert!(is_upgrade_asset(
            "Veyra-LocalizationPlus-2.2.5.2-Official-2.2.5-RadioSub-Upgrade.zip"
        ));
        assert!(is_upgrade_asset("localization-db-upgrade.zip"));
        assert!(!is_upgrade_asset(
            "LocalizationPlus-Database-Police-2026.12.7.zip"
        ));
        assert!(!is_upgrade_asset("upgrade.txt"));
    }

    #[test]
    fn a_dated_release_beats_an_older_one() {
        assert!(upgrade_is_fresher(None, Some("2026-12-05")));
        assert!(upgrade_is_fresher(Some("2026-12-05"), Some("2026-12-20")));
        assert!(!upgrade_is_fresher(Some("2026-12-20"), Some("2026-12-05")));
        assert!(!upgrade_is_fresher(Some("2026-12-20"), None));
        assert!(upgrade_is_fresher(None, None));
    }

    #[test]
    fn a_timestamp_gives_the_day_only() {
        assert_eq!(
            date_of("2026-12-07T09:12:33Z").as_deref(),
            Some("2026-12-07")
        );
        assert_eq!(date_of("2026-12-7").as_deref(), None);
        assert_eq!(date_of("").as_deref(), None);
    }

    #[test]
    fn the_release_pages_answer_without_touching_the_api() {
        let mut page = pages();
        let catalog = Catalog::check(&mut page, None);
        assert!(!catalog.offline);
        assert!(!catalog.cached);
        assert_eq!(catalog.newest.to_string(), "2026.12.7");
        for pack in Pack::ALL {
            let download = catalog.get(pack).expect("每个库都要有");
            assert_eq!(download.version.to_string(), "2026.12.7");
            assert_eq!(download.digest.len(), 64);
            assert_eq!(download.published.as_deref(), Some("2026-12-07"));
        }
        assert!(page.asked.iter().all(|url| !url.contains("api.github.com")));
    }

    #[test]
    fn a_rate_limited_api_still_leaves_the_release_pages_working() {
        let mut page = pages();
        // The API is refused, the pages are not.
        page.pages.insert(RELEASES.to_string(), String::new());
        let catalog = Catalog::check(&mut page, None);
        assert!(!catalog.offline);
        assert!(catalog.get(Pack::Police).is_some());
    }

    #[test]
    fn when_nothing_answers_the_bundled_version_is_offered() {
        struct Dead;
        impl Fetcher for Dead {
            fn get(&mut self, _url: &str) -> Result<String> {
                Err("GitHub 拒绝了这次请求（403）".into())
            }
        }
        let mut dead = Dead;
        let catalog = Catalog::check(&mut dead, None);
        assert!(catalog.offline);
        assert_eq!(catalog.newest, BUNDLED_VERSION);
        for pack in Pack::ALL {
            assert_eq!(catalog.get(pack).unwrap().digest, pack.bundled_digest());
        }
        assert!(catalog.status.unwrap().contains("403"));
    }

    #[test]
    fn the_last_answer_is_kept_for_the_next_time() {
        let root = std::env::temp_dir().join(format!("hearclear-catalog-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        {
            let mut page = pages();
            let catalog = Catalog::check(&mut page, Some(&root));
            assert!(!catalog.offline);
        }
        assert!(root.join(CACHE_FILE).is_file());
        struct Dead;
        impl Fetcher for Dead {
            fn get(&mut self, _url: &str) -> Result<String> {
                Err("GitHub 拒绝了这次请求（403）".into())
            }
        }
        let mut dead = Dead;
        let catalog = Catalog::check(&mut dead, Some(&root));
        assert!(catalog.cached);
        assert!(!catalog.offline);
        assert_eq!(catalog.newest.to_string(), "2026.12.7");
        assert!(catalog.get(Pack::Music).is_some());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 用真实的上游发布页走一遍整条路（先把那四个文件下载到 `HEARCLEAR_UPSTREAM_PAGES`）。
    #[test]
    fn the_live_upstream_pages_are_understood() {
        let Ok(root) = std::env::var("HEARCLEAR_UPSTREAM_PAGES") else {
            return;
        };
        let root = std::path::PathBuf::from(root);
        struct Files {
            root: std::path::PathBuf,
            asked: Vec<String>,
        }
        impl Fetcher for Files {
            fn get(&mut self, url: &str) -> Result<String> {
                self.asked.push(url.to_string());
                let name = if url == FEED {
                    "releases.atom"
                } else if url.ends_with("/localizationplus-db-2026.12.7") {
                    "assets-db.html"
                } else if url.ends_with("/v2.2.5.2") {
                    "assets-app.html"
                } else if url.ends_with("/SHA256SUMS.txt") {
                    "SHA256SUMS.txt"
                } else {
                    return Err(format!("no fixture for {url}").into());
                };
                Ok(std::fs::read_to_string(self.root.join(name))?)
            }
        }
        let mut files = Files {
            root,
            asked: Vec::new(),
        };
        let catalog = Catalog::check(&mut files, None);
        assert!(!catalog.offline, "status: {:?}", catalog.status);
        assert_eq!(catalog.newest.to_string(), "2026.12.7");
        for pack in Pack::ALL {
            let download = catalog.get(pack).expect("四个库都要有");
            assert_eq!(download.digest.len(), 64, "{} 没有校验值", pack.label());
            assert_eq!(download.version.to_string(), "2026.12.7");
        }
        let upgrade = catalog.upgrade.expect("增量包");
        assert!(upgrade.filename.contains("Upgrade"));
        assert_eq!(
            upgrade.digest,
            "ee2b6118fca4ab3d1dd165d3032815c1a171045393a9c9f1e708eec464fd9195"
        );
        assert_eq!(upgrade.published.as_deref(), Some("2026-12-10"));
    }
}

/// How long the window waits before asking GitHub again.
pub const LIST_FRESHNESS: std::time::Duration = std::time::Duration::from_secs(180);

#[cfg(windows)]
mod probe {
    use super::{Catalog, Fetcher};
    use crate::Result;
    use std::{
        path::Path,
        process::{Command, Stdio},
    };

    struct Curl;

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
    }

    /// 查上游的目录。
    ///
    /// 先问公开发布页（它不吃 GitHub 未登录时每小时 60 次的查询配额），再问接口，
    /// 最后用上次记下的那份；全都问不到时给出内置兼容版。
    pub fn check(cache: Option<&Path>) -> Catalog {
        Catalog::check(&mut Curl, cache)
    }

    /// 把 curl 的报错翻译成人能看懂的话。
    pub fn curl_error(stderr: &[u8]) -> String {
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

    /// 一条不弹窗、只走 https 的 curl 命令。
    pub fn curl() -> Result<Command> {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
        let mut command = Command::new(crate::install::system_curl()?);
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
}

#[cfg(windows)]
pub use probe::{check as check_catalog, curl, curl_error};
