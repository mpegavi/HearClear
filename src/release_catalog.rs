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
    database_version::{same_content, DatabaseVersion, BUNDLED_VERSION},
    full_package::{self, BundlePart},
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
            Self::Radio => "电台与播客",
            Self::Music => "音乐歌词",
            Self::Npc => "NPC 对白",
            Self::Police => "警频播报",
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

    /// 完整包里识别库所在的目录名。
    pub fn folder(self) -> &'static str {
        match self {
            Self::Radio => "radio",
            Self::Music => "music",
            Self::Npc => "npc",
            Self::Police => "police",
        }
    }

    /// 独立数据库发行版 `2026.12.7` 里各库的修订号。完整包里修订号相同的库
    /// 说明自独立包以后没有变化，不需要再下载几个 GB 的完整包。
    pub fn bundled_revision(self) -> &'static str {
        match self {
            Self::Radio => "2026-12-07-snapmatic-mix-v1",
            Self::Music => "2026-12-05-csv-polish-v2-zh-Hans-zh-Hant",
            Self::Npc => "2026-12-05-street-dogwalker-v5-packed-v1",
            Self::Police => "ee1740748603203501742270f54bf848a3fbe18891996f82ebd0c83d55356d97",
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

/// 一个可安装项来自哪里：独立的数据库 ZIP，还是某个应用完整版里按需提取的资源。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Source {
    /// 上游单独发布的 `LocalizationPlus-Database-*.zip`。
    #[default]
    Independent,
    /// 应用完整版分卷 ZIP：只按 HTTP Range 取识别资源，不下载程序本体。
    Bundle { tag: String, parts: Vec<BundlePart> },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Download {
    pub version: DatabaseVersion,
    pub filename: String,
    pub digest: String,
    pub size: Option<u64>,
    /// 省空间安装需要下载的字节数（只有完整版来源能算出来；独立 zip 只能整包下载）。
    #[serde(default)]
    pub slim_size: Option<u64>,
    pub url: String,
    /// 发布日（`YYYY-MM-DD`）。上游的版本号本身就是日期，`2026.12.7` 和
    /// `2026.12.20` 放一起看不出版序，界面上要显式写清是哪天发的。
    pub published: Option<String>,
    /// 资源清单里的修订号；和已装修订相同时说明内容一致。
    #[serde(default)]
    pub revision: Option<String>,
    #[serde(default)]
    pub source: Source,
}

/// 完整版里某个识别库的修订与压缩体积。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundlePack {
    pub revision: String,
    pub size: u64,
    /// 只取文本层条目时的压缩体积（省空间安装）。
    #[serde(default)]
    pub slim_size: u64,
}

/// 最新完整版（分卷 ZIP64）里能按需提取的识别资源。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bundle {
    pub tag: String,
    pub published: Option<String>,
    pub parts: Vec<BundlePart>,
    pub packs: [Option<BundlePack>; 4],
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
    /// 最新应用完整版里按需提取的识别资源；没有完整版（或读取失败）时为空。
    pub bundle: Option<Bundle>,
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

    /// 询问远端文件的准确字节数（HEAD）。目录探测完整包分卷时需要。
    fn size(
        &mut self,
        _url: &str,
    ) -> std::result::Result<Option<u64>, Box<dyn std::error::Error + Send + Sync>> {
        Ok(None)
    }

    /// 用 HTTP Range 读取闭区间 `[first, last]` 的字节。
    fn range(
        &mut self,
        _url: &str,
        _first: u64,
        _last: u64,
    ) -> std::result::Result<Vec<u8>, Box<dyn std::error::Error + Send + Sync>> {
        Err("这个来源不支持分段读取。".into())
    }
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
        let mut databases: Vec<(DatabaseVersion, &release_feed::FeedRelease)> = releases
            .iter()
            .filter(|release| release.tag.starts_with(TAG_PREFIX))
            .filter_map(|release| Some((version_of(&release.tag)?, release)))
            .collect();
        // 上游可能先建 release/tag、稍后才上传附件；从新到旧找第一个真正带有
        // 可验证附件的数据库版本，别卡在一个空 release 上。
        databases.sort_by(|left, right| right.0.cmp(&left.0));
        let mut asset_cache: std::collections::HashMap<String, Vec<FeedAsset>> =
            std::collections::HashMap::new();
        let mut chosen: Option<(DatabaseVersion, [Option<Download>; 4])> = None;
        let mut asset_problem: Option<String> = None;
        for (version, database) in databases {
            let raw = database
                .tag
                .strip_prefix(TAG_PREFIX)
                .unwrap_or_default()
                .to_string();
            let assets = match assets_of_cached(fetcher, &database.tag, &mut asset_cache) {
                Ok(assets) => assets,
                Err(error) => {
                    asset_problem = Some(error.to_string());
                    continue;
                }
            };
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
                    slim_size: None,
                    url: format!("{DOWNLOADS}/{}/{}", database.tag, item.filename),
                    published: database.published.clone(),
                    revision: (version == BUNDLED_VERSION)
                        .then(|| Pack::ALL[index].bundled_revision().to_owned()),
                    source: Source::Independent,
                });
            }
            if packages.iter().any(Option::is_some) {
                chosen = Some((version, packages));
                break;
            }
        }
        let (version, mut packages) = match chosen {
            Some(found) => found,
            None => {
                return Err(asset_problem
                    .unwrap_or_else(|| "发布页里没有带校验值的数据库附件。".to_owned())
                    .into())
            }
        };
        // 增量包挂在应用发行版下（`v2.2.5.2` 这种 tag），和数据库整包不是
        // 一批，所以按发布页从新到旧找第一个带 `*-Upgrade.zip` 的发行版。
        let mut upgrade: Option<Upgrade> = None;
        for release in &releases {
            if release.tag.starts_with(TAG_PREFIX) {
                continue;
            }
            let Ok(assets) = assets_of_cached(fetcher, &release.tag, &mut asset_cache) else {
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
        let bundle = discover_bundle(
            fetcher,
            releases
                .iter()
                .filter(|release| {
                    !release.tag.starts_with(TAG_PREFIX) && looks_like_app_tag(&release.tag)
                })
                .map(|release| (release.tag.clone(), release.published.clone())),
            &mut asset_cache,
        );
        apply_bundle(&mut packages, bundle.as_ref());
        drop_superseded_upgrade(&mut upgrade, bundle.as_ref(), &packages);
        let incomplete = packages
            .iter()
            .any(|item| item.as_ref().is_none_or(|item| item.version < version));
        Ok(Self {
            newest: version,
            packages,
            upgrade,
            bundle,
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
        let bundle_candidates: Vec<(String, String, Vec<BundlePart>)> = releases
            .iter()
            .filter(|release| {
                !release.draft && !release.prerelease && looks_like_app_tag(&release.tag_name)
            })
            .flat_map(|release| {
                let published = release
                    .published_at
                    .as_deref()
                    .and_then(date_of)
                    .filter(|date| version_from_date(date).is_some());
                release_bundle_groups(&release.assets, &release.tag_name)
                    .into_iter()
                    .filter_map(move |parts| {
                        published
                            .clone()
                            .map(|date| (release.tag_name.clone(), date, parts))
                    })
            })
            .collect();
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
                    slim_size: None,
                    url: format!("{DOWNLOADS}/{}/{}", release.tag_name, filename),
                    published: published.clone(),
                    revision: (version == BUNDLED_VERSION)
                        .then(|| pack.bundled_revision().to_owned()),
                    source: Source::Independent,
                });
            }
        }
        let newest = newest.ok_or("未找到 LocalizationPlus 数据库发行版。")?;
        if packages.iter().all(Option::is_none) {
            return Err("资源附件缺少校验值。".into());
        }
        let bundle = discover_bundle_api(fetcher, &bundle_candidates);
        apply_bundle(&mut packages, bundle.as_ref());
        drop_superseded_upgrade(&mut upgrade, bundle.as_ref(), &packages);
        let incomplete = packages
            .iter()
            .any(|item| item.as_ref().is_none_or(|item| item.version < newest));
        Ok(Self {
            newest,
            packages,
            upgrade,
            bundle,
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
                    slim_size: None,
                    url: format!(
                        "{DOWNLOADS}/{TAG_PREFIX}2026.12.7/{}",
                        pack.filename("2026.12.7")
                    ),
                    published: None,
                    revision: Some(pack.bundled_revision().into()),
                    source: Source::Independent,
                })
            }),
            upgrade: None,
            bundle: None,
            status: Some(format!(
                "暂时查不到可用版本。可下载内置兼容版 {}。\n{error}",
                BUNDLED_VERSION
            )),
        }
    }

    fn published_label(&self) -> String {
        self.packages
            .iter()
            .filter_map(|item| item.as_ref())
            .filter(|item| matches!(item.source, Source::Independent))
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
            bundle: catalog.bundle.clone(),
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
            bundle: file.bundle,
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

/// 应用发行版的 tag（`v2.2.5.9` 这种）；数据库发行版另走一路。
fn looks_like_app_tag(tag: &str) -> bool {
    !tag.starts_with(TAG_PREFIX) && matches!(tag.as_bytes().first(), Some(b'v' | b'V'))
}

/// 把发布日 `YYYY-MM-DD` 变成安装目录用的版本号 `YYYY.M.D`。
pub fn version_from_date(date: &str) -> Option<DatabaseVersion> {
    date.replace('-', ".").parse().ok()
}

/// 已装的资源是否已经和 `download` 是同一份内容。
///
/// 版本号更大当然是；或者资源清单里的修订号相同（完整版可能只升了程序版本，
/// 识别库没变），也不用再把同样的内容装一遍；同一天发布但修订号不同则要更新。
pub fn is_current(
    download: &Download,
    installed_version: Option<DatabaseVersion>,
    installed_revision: Option<&str>,
) -> bool {
    same_content(
        installed_version,
        installed_revision,
        download.version,
        download.revision.as_deref(),
    )
}

/// 从应用完整版的附件里按分卷号分组：只认 `*.zip.001/002/...` 连续编号的
/// 完整版，按总体积从小到大排（NVIDIA 和 AMD 两个完整版的识别资源相同）。
fn split_groups(assets: &[FeedAsset]) -> Vec<Vec<FeedAsset>> {
    let mut groups: std::collections::BTreeMap<String, std::collections::BTreeMap<u32, FeedAsset>> =
        std::collections::BTreeMap::new();
    for asset in assets {
        let Some((prefix, number)) = asset.name.rsplit_once(".zip.") else {
            continue;
        };
        if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
            continue;
        }
        let Ok(index) = number.parse::<u32>() else {
            continue;
        };
        if index == 0 || !prefix.to_ascii_lowercase().contains("full") {
            continue;
        }
        groups
            .entry(prefix.to_string())
            .or_default()
            .insert(index, asset.clone());
    }
    let mut found: Vec<Vec<FeedAsset>> = Vec::new();
    for (_, parts) in groups {
        let mut ordered = Vec::new();
        for index in 1..=parts.len() as u32 {
            let Some(asset) = parts.get(&index) else {
                ordered.clear();
                break;
            };
            ordered.push(asset.clone());
        }
        if ordered.len() >= 2 {
            found.push(ordered);
        }
    }
    found.sort_by_key(|parts| {
        parts.iter().fold(0u64, |sum, asset| {
            sum.saturating_add(asset.size.unwrap_or(0))
        })
    });
    found
}

/// 找最新应用完整版，并用 Range 读中央目录和 `GameSub/resources.json`。
/// 任何一步读不到都只是没有完整包可用，不影响独立数据库发行版。
fn discover_bundle(
    fetcher: &mut impl Fetcher,
    candidates: impl Iterator<Item = (String, Option<String>)>,
    assets_cache: &mut std::collections::HashMap<String, Vec<FeedAsset>>,
) -> Option<Bundle> {
    let mut tried = 0;
    for (tag, published) in candidates {
        if tried >= 4 {
            break;
        }
        tried += 1;
        let Some(published) = published.filter(|date| version_from_date(date).is_some()) else {
            continue;
        };
        let Ok(assets) = assets_of_cached(fetcher, &tag, assets_cache) else {
            continue;
        };
        for group in split_groups(&assets) {
            if let Ok(bundle) = probe_bundle(fetcher, &tag, &published, &group) {
                return Some(bundle);
            }
        }
    }
    None
}

/// 已从 API 拿到精确分卷大小时直接探测，不再请求附件页或逐个 HEAD。
fn discover_bundle_api(
    fetcher: &mut impl Fetcher,
    candidates: &[(String, String, Vec<BundlePart>)],
) -> Option<Bundle> {
    for (tag, published, parts) in candidates.iter().take(6) {
        if let Ok(bundle) = inspect_bundle(fetcher, tag, published, parts.clone()) {
            return Some(bundle);
        }
    }
    None
}

/// 把 API 返回的附件按分卷分组；`split_groups` 已按总体积从小到大排好。
fn release_bundle_groups(assets: &[Asset], tag: &str) -> Vec<Vec<BundlePart>> {
    let feed_assets: Vec<FeedAsset> = assets
        .iter()
        .filter(|asset| asset.size > 0)
        .map(|asset| FeedAsset {
            name: asset.name.clone(),
            size: Some(asset.size),
        })
        .collect();
    split_groups(&feed_assets)
        .into_iter()
        .map(|group| {
            group
                .into_iter()
                .map(|asset| BundlePart {
                    url: format!("{DOWNLOADS}/{tag}/{}", asset.name),
                    size: asset.size.unwrap_or(0),
                    name: asset.name,
                })
                .collect()
        })
        .filter(|parts: &Vec<BundlePart>| parts.iter().all(|part| part.size > 0))
        .collect()
}

fn probe_bundle(
    fetcher: &mut impl Fetcher,
    tag: &str,
    published: &str,
    assets: &[FeedAsset],
) -> Result<Bundle> {
    let mut parts = Vec::with_capacity(assets.len());
    for asset in assets {
        let url = format!("{DOWNLOADS}/{tag}/{}", asset.name);
        let size = fetcher
            .size(&url)?
            .filter(|size| *size > 0)
            .ok_or_else(|| format!("读不到分卷 {} 的大小。", asset.name))?;
        parts.push(BundlePart {
            name: asset.name.clone(),
            url,
            size,
        });
    }
    inspect_bundle(fetcher, tag, published, parts)
}

fn inspect_bundle(
    fetcher: &mut impl Fetcher,
    tag: &str,
    published: &str,
    parts: Vec<BundlePart>,
) -> Result<Bundle> {
    let archive = full_package::RemoteArchive::open(fetcher, &parts)?;
    let text = archive.read_entry(fetcher, "GameSub/resources.json")?;
    let document: serde_json::Value = serde_json::from_slice(&text)?;
    let mut packs: [Option<BundlePack>; 4] = [None, None, None, None];
    for pack in Pack::ALL {
        let Some(revision) = full_package::resource_revision(&document, pack) else {
            continue;
        };
        let entries = full_package::pack_entries(archive.entries(), pack);
        if entries.is_empty() {
            continue;
        }
        let size = entries
            .iter()
            .fold(0u64, |total, entry| total.saturating_add(entry.compressed));
        let slim_size = entries
            .iter()
            .filter(|entry| full_package::is_slim_entry(&entry.name, pack))
            .fold(0u64, |total, entry| total.saturating_add(entry.compressed));
        packs[pack as usize] = Some(BundlePack {
            revision: revision.to_owned(),
            size,
            slim_size,
        });
    }
    if packs.iter().all(Option::is_none) {
        return Err("完整包里没有可识别的识别资源。".into());
    }
    Ok(Bundle {
        tag: tag.to_owned(),
        published: Some(published.to_owned()),
        parts,
        packs,
    })
}

/// 完整包里的某个库修订和当前独立包不同、而且完整版发布得更晚时，用它替换
/// 该库的下载项。独立数据库新版本出现后仍由独立包优先，不盲目拉完整包。
fn apply_bundle(packages: &mut [Option<Download>; 4], bundle: Option<&Bundle>) {
    let Some(bundle) = bundle else {
        return;
    };
    let Some(bundle_version) = bundle.published.as_deref().and_then(version_from_date) else {
        return;
    };
    let Some(first_part) = bundle.parts.first() else {
        return;
    };
    for pack in Pack::ALL {
        let index = pack as usize;
        let Some(item) = &bundle.packs[index] else {
            continue;
        };
        let replace = match &packages[index] {
            None => true,
            Some(current) if matches!(current.source, Source::Independent) => {
                let newer_date = match (current.published.as_deref(), bundle.published.as_deref()) {
                    (Some(old), Some(new)) => new > old,
                    (None, Some(_)) => true,
                    _ => false,
                };
                current.version == BUNDLED_VERSION
                    && pack.bundled_revision() != item.revision
                    && newer_date
                    && bundle_version > current.version
            }
            Some(_) => false,
        };
        if replace {
            packages[index] = Some(Download {
                version: bundle_version,
                filename: format!("{}-{}.bundle", bundle.tag, pack.folder()),
                digest: String::new(),
                size: Some(item.size),
                slim_size: Some(item.slim_size),
                url: format!("{DOWNLOADS}/{}/{}", bundle.tag, first_part.name),
                published: bundle.published.clone(),
                revision: Some(item.revision.clone()),
                source: Source::Bundle {
                    tag: bundle.tag.clone(),
                    parts: bundle.parts.clone(),
                },
            });
        }
    }
}

/// 完整包已经更新了警频库时，旧的 `*-Upgrade.zip` 增量补丁就被取代了，
/// 不再在设置页里提示，免得用户重复安装。
fn drop_superseded_upgrade(
    upgrade: &mut Option<Upgrade>,
    bundle: Option<&Bundle>,
    packages: &[Option<Download>; 4],
) {
    let Some(bundle) = bundle else {
        return;
    };
    let offers_police = packages[Pack::Police as usize]
        .as_ref()
        .is_some_and(|download| matches!(download.source, Source::Bundle { .. }));
    if !offers_police {
        return;
    }
    let superseded = upgrade.as_ref().is_some_and(|old| {
        match (old.published.as_deref(), bundle.published.as_deref()) {
            (_, None) => false,
            (None, Some(_)) => true,
            (Some(old), Some(new)) => old <= new,
        }
    });
    if superseded {
        *upgrade = None;
    }
}

fn assets_of(fetcher: &mut impl Fetcher, tag: &str) -> Result<Vec<FeedAsset>> {
    let html = fetcher.get(&format!("{ASSETS}/{tag}"))?;
    Ok(release_feed::parse_assets(&html))
}

fn assets_of_cached(
    fetcher: &mut impl Fetcher,
    tag: &str,
    cache: &mut std::collections::HashMap<String, Vec<FeedAsset>>,
) -> Result<Vec<FeedAsset>> {
    if let Some(assets) = cache.get(tag) {
        return Ok(assets.clone());
    }
    let assets = assets_of(fetcher, tag)?;
    cache.insert(tag.to_string(), assets.clone());
    Ok(assets)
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
    #[serde(default)]
    bundle: Option<Bundle>,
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
    fn a_database_release_without_assets_falls_back_to_the_previous_one() {
        let mut page = pages();
        let empty = r#"<entry>
    <updated>2026-12-20T05:00:00Z</updated>
    <link rel="alternate" type="text/html" href="https://github.com/owner/repo/releases/tag/localizationplus-db-2026.12.20"/>
    <content type="html">&lt;p&gt;四库&lt;/p&gt;</content>
  </entry>
  "#;
        let feed = FEED_PAGE.replacen("<entry>", &format!("{empty}<entry>"), 1);
        page.pages.insert(FEED.to_string(), feed);
        page.pages.insert(
            format!("{ASSETS}/localizationplus-db-2026.12.20"),
            String::new(),
        );
        let catalog = Catalog::check(&mut page, None);
        assert!(!catalog.offline, "status: {:?}", catalog.status);
        assert_eq!(catalog.newest.to_string(), "2026.12.7");
        for pack in Pack::ALL {
            assert_eq!(
                catalog.get(pack).expect("回退到上一版的四个库").version.to_string(),
                "2026.12.7"
            );
        }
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

    use crate::full_package;

    struct BundlePage {
        pages: HashMap<String, String>,
        parts: HashMap<String, Vec<u8>>,
    }

    impl Fetcher for BundlePage {
        fn get(&mut self, url: &str) -> Result<String> {
            self.pages
                .get(url)
                .cloned()
                .ok_or_else(|| format!("no page for {url}").into())
        }
        fn size(&mut self, url: &str) -> Result<Option<u64>> {
            Ok(self.parts.get(url).map(|body| body.len() as u64))
        }
        fn range(&mut self, url: &str, first: u64, last: u64) -> Result<Vec<u8>> {
            let body = self
                .parts
                .get(url)
                .ok_or_else(|| format!("no part {url}"))?;
            Ok(body
                .get(first as usize..=last as usize)
                .ok_or("range out of bounds")?
                .to_vec())
        }
    }

    const BUNDLE_FEED: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <entry>
    <updated>2026-12-16T16:20:56Z</updated>
    <link rel="alternate" type="text/html" href="https://github.com/owner/repo/releases/tag/v2.2.5.9"/>
    <content type="html">&lt;p&gt;完整版&lt;/p&gt;</content>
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

    fn bundle_pages() -> BundlePage {
        let files: Vec<(&str, &[u8])> = vec![
            (
                "GameSub/resources.json",
                br#"{"version":1,"resources":[
                    {"id":"radio","revision":"2026-12-07-snapmatic-mix-v1"},
                    {"id":"music","revision":"2026-12-05-csv-polish-v2-zh-Hans-zh-Hant"},
                    {"id":"npc","revision":"2026-12-05-street-dogwalker-v5-packed-v1"},
                    {"id":"police_unified","revision":"c9c53ff4116304484ac0b9423e689e4d6f33e620f801a46ae5db6e66f5bf2d25"}
                ]}"#,
            ),
            ("GameSub/radio/engine.json", b"radio"),
            ("GameSub/music/engine.json", b"music"),
            ("GameSub/npc/engine.json", b"npc"),
            ("GameSub/police/unified.engine.json", b"police"),
            (
                "GameSub/languages/zh-Hans/police_unified.sqlite",
                b"police-language",
            ),
        ];
        let (mut parts, bodies) = full_package::fixture::split_zip(&files, &[96, 192]);
        let mut part_map = HashMap::new();
        let mut html = String::new();
        for (index, (part, body)) in parts.iter_mut().zip(bodies).enumerate() {
            part.name = format!(
                "Veyra-LocalizationPlus-2.2.5.9-NVIDIA-Full-Windows-x64.zip.{:03}",
                index + 1
            );
            part.url = format!("{DOWNLOADS}/v2.2.5.9/{}", part.name);
            part_map.insert(part.url.clone(), body);
            html.push_str(&format!(
                "<div><a href=\"/o/r/releases/download/v2.2.5.9/{0}\">{0}</a><span>10.0 MB</span></div>\n",
                part.name
            ));
        }
        let mut pages = pages().pages;
        pages.insert(FEED.to_string(), BUNDLE_FEED.to_string());
        pages.insert(format!("{ASSETS}/v2.2.5.9"), html);
        BundlePage {
            pages,
            parts: part_map,
        }
    }

    #[test]
    fn a_newer_full_package_only_replaces_the_library_whose_revision_changed() {
        let mut page = bundle_pages();
        let catalog = Catalog::check(&mut page, None);
        assert!(!catalog.offline, "status: {:?}", catalog.status);
        let bundle = catalog.bundle.as_ref().expect("完整包");
        assert_eq!(bundle.tag, "v2.2.5.9");
        assert_eq!(bundle.published.as_deref(), Some("2026-12-16"));
        for pack in [Pack::Radio, Pack::Music, Pack::Npc] {
            let download = catalog.get(pack).expect("独立包");
            assert_eq!(download.version.to_string(), "2026.12.7");
            assert_eq!(download.source, Source::Independent);
        }
        let police = catalog.get(Pack::Police).expect("警频包");
        assert_eq!(police.version.to_string(), "2026.12.16");
        assert_eq!(
            police.revision.as_deref(),
            Some("c9c53ff4116304484ac0b9423e689e4d6f33e620f801a46ae5db6e66f5bf2d25")
        );
        match &police.source {
            Source::Bundle { tag, parts } => {
                assert_eq!(tag, "v2.2.5.9");
                assert_eq!(parts.len(), 3);
            }
            _ => panic!("警频应从完整包提取"),
        }
        assert!(police.size.unwrap() > 0);
        assert_eq!(police.published.as_deref(), Some("2026-12-16"));
    }

    #[test]
    fn the_api_fallback_uses_its_exact_sizes_for_the_full_package() {
        let mut bundle = bundle_pages();
        bundle.pages.remove(FEED);
        bundle
            .pages
            .remove(&format!("{ASSETS}/localizationplus-db-2026.12.7"));
        bundle.pages.remove(&format!("{ASSETS}/v2.2.5.9"));
        let app_assets: Vec<serde_json::Value> = bundle
            .parts
            .iter()
            .map(|(url, body)| {
                let name = url.rsplit('/').next().unwrap_or_default().to_string();
                serde_json::json!({"name": name, "size": body.len(), "digest": null})
            })
            .collect();
        let db_assets: Vec<serde_json::Value> = Pack::ALL
            .iter()
            .map(|pack| {
                serde_json::json!({
                    "name": pack.filename("2026.12.7"),
                    "size": 1,
                    "digest": format!("sha256:{}", pack.bundled_digest()),
                })
            })
            .collect();
        let releases = serde_json::json!([
            {
                "tag_name": "v2.2.5.9",
                "draft": false,
                "prerelease": false,
                "published_at": "2026-12-16T16:20:56Z",
                "body": "",
                "assets": app_assets,
            },
            {
                "tag_name": "localizationplus-db-2026.12.7",
                "draft": false,
                "prerelease": false,
                "published_at": "2026-12-07T11:52:17Z",
                "body": "",
                "assets": db_assets,
            }
        ]);
        bundle.pages.insert(
            format!("{RELEASES}?per_page=100&page=1"),
            releases.to_string(),
        );
        let catalog = Catalog::check(&mut bundle, None);
        assert!(!catalog.offline, "status: {:?}", catalog.status);
        assert_eq!(catalog.bundle.as_ref().expect("完整包").tag, "v2.2.5.9");
        assert!(matches!(
            catalog.get(Pack::Police).unwrap().source,
            Source::Bundle { .. }
        ));
        let radio = catalog.get(Pack::Radio).unwrap();
        assert_eq!(radio.source, Source::Independent);
        assert_eq!(radio.version.to_string(), "2026.12.7");
    }

    #[test]
    fn the_full_package_source_survives_the_catalog_cache() {
        let root = std::env::temp_dir().join(format!("hc-bundle-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut page = bundle_pages();
        let fresh = Catalog::check(&mut page, Some(&root));
        assert!(fresh.bundle.is_some());
        struct Dead;
        impl Fetcher for Dead {
            fn get(&mut self, _url: &str) -> Result<String> {
                Err("403".into())
            }
        }
        let mut dead = Dead;
        let recalled = Catalog::check(&mut dead, Some(&root));
        assert!(recalled.cached);
        let bundle = recalled.bundle.as_ref().expect("缓存的完整包");
        assert_eq!(bundle.tag, "v2.2.5.9");
        assert!(matches!(
            recalled.get(Pack::Police).unwrap().source,
            Source::Bundle { .. }
        ));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_newer_full_package_supersedes_the_old_police_upgrade() {
        let bundle = Bundle {
            tag: "v2.2.5.9".into(),
            published: Some("2026-12-16".into()),
            parts: vec![BundlePart {
                name: "pkg.zip.001".into(),
                url: "u".into(),
                size: 1,
            }],
            packs: [
                None,
                None,
                None,
                Some(BundlePack {
                    revision: "new".into(),
                    size: 123,
                    slim_size: 45,
                }),
            ],
        };
        let mut packages: [Option<Download>; 4] = [None, None, None, None];
        packages[Pack::Police as usize] = Some(Download {
            version: BUNDLED_VERSION,
            filename: "police.zip".into(),
            digest: "d".into(),
            size: None,
            slim_size: None,
            url: "u".into(),
            published: Some("2026-12-07".into()),
            revision: Some(Pack::Police.bundled_revision().into()),
            source: Source::Independent,
        });
        apply_bundle(&mut packages, Some(&bundle));
        let police = packages[Pack::Police as usize].as_ref().unwrap();
        assert_eq!(police.version.to_string(), "2026.12.16");
        assert_eq!(police.revision.as_deref(), Some("new"));
        let mut upgrade = Some(Upgrade {
            filename: "old-Upgrade.zip".into(),
            digest: "d".into(),
            size: None,
            url: "u".into(),
            published: Some("2026-12-10".into()),
        });
        drop_superseded_upgrade(&mut upgrade, Some(&bundle), &packages);
        assert!(upgrade.is_none());
    }

    #[test]
    fn a_revision_match_counts_as_current_even_with_different_dates() {
        let download = Download {
            version: "2026.12.16".parse().unwrap(),
            filename: "f".into(),
            digest: String::new(),
            size: Some(1),
            slim_size: None,
            url: "u".into(),
            published: Some("2026-12-16".into()),
            revision: Some("rev-c9".into()),
            source: Source::Bundle {
                tag: "v2.2.5.9".into(),
                parts: Vec::new(),
            },
        };
        assert!(!is_current(&download, None, None));
        assert!(!is_current(
            &download,
            Some("2026.12.7".parse().unwrap()),
            Some("rev-old")
        ));
        assert!(is_current(
            &download,
            Some("2026.12.16".parse().unwrap()),
            None
        ));
        assert!(is_current(
            &download,
            Some("2026.12.7".parse().unwrap()),
            Some("rev-c9")
        ));
        // 同一天发布但修订不同：必须继续提示更新。
        assert!(!is_current(
            &download,
            Some("2026.12.16".parse().unwrap()),
            Some("rev-old")
        ));
        // 已装版本更新（哪怕修订不同）不降级。
        assert!(is_current(
            &download,
            Some("2026.12.20".parse().unwrap()),
            Some("rev-old")
        ));
        assert_eq!(
            version_from_date("2026-12-16").unwrap().to_string(),
            "2026.12.16"
        );
        assert!(version_from_date("2026-12").is_none());
    }
    #[test]
    fn a_newer_bundle_with_the_same_police_revision_is_already_current() {
        // 上游完整包 v2.2.6.1（2026-12-24）里的警频库，和 v2.2.5.9 完整包是同修订。
        let bundle = Download {
            version: "2026.12.24".parse().unwrap(),
            filename: "v2.2.6.1-police.bundle".into(),
            digest: String::new(),
            size: Some(1),
            slim_size: None,
            url: "u".into(),
            published: Some("2026-12-24".into()),
            revision: Some("c9c53ff4".into()),
            source: Source::Bundle {
                tag: "v2.2.6.1".into(),
                parts: Vec::new(),
            },
        };
        // 从 v2.2.5.9 完整包装过同一修订：新完整版只换了程序日期，不算更新。
        assert!(is_current(
            &bundle,
            Some("2026.12.16".parse().unwrap()),
            Some("c9c53ff4")
        ));
        // 独立包 2026.12.7 的旧警频库（ee174074）是另一份内容，必须提示更新。
        assert!(!is_current(
            &bundle,
            Some("2026.12.7".parse().unwrap()),
            Some("ee174074")
        ));
        // 同一天发布但修订不同，仍要更新。
        assert!(!is_current(
            &bundle,
            Some("2026.12.24".parse().unwrap()),
            Some("old")
        ));
        // 已经装上比候选完整包更新的警频库，不降级。
        assert!(is_current(
            &bundle,
            Some("2027.1.1".parse().unwrap()),
            Some("older")
        ));
    }

}
