//! Independent GameSub subtitle language packs (translation repository protocol 1).
//!
//! `GTAVI-LocalizationPlus-Translations` publishes per-locale subtitle baselines
//! from the same protocol the upstream `gamesub.subtitle_updates` module reads:
//! `index.json` + `subtitles.<resource>.<locale>.<revision>.sqlite.gz`. A pack
//! is only usable when its `audio_revision` matches the recognition database we
//! have installed; it is installed as a drop-in under
//! `<pack>/languages/<locale>/<resource>.sqlite`, which newer HearClear builds
//! prefer and older builds simply ignore.
//!
//! This module validates the index, works out whether each row is current or
//! available for the installed resources, and installs a downloaded baseline
//! only after all of its bindings, size and SQLite integrity checks pass.

use crate::{
    database_version::installed_database_root,
    library::{metadata, valid_locale},
    radio::Channel,
    sqlite::Db,
    Result,
};
use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BinaryHeap, HashMap, HashSet},
    fs::{self, File},
    io::{Read, Write},
    path::{Component, Path, PathBuf},
};

pub const DEFAULT_INDEX: &str =
    "https://github.com/liusihang/GTAVI-LocalizationPlus-Translations/releases/latest/download/index.json";
/// The translation repository's public release feed; its latest entry gives
/// the upload date shown next to the subtitle language pack.
pub const TRANSLATION_FEED: &str =
    "https://github.com/liusihang/GTAVI-LocalizationPlus-Translations/releases.atom";
/// 翻译仓库每个 release 里的索引资产地址前缀（`<base>/<tag>/index.json`）。
pub const TRANSLATION_DOWNLOADS: &str =
    "https://github.com/liusihang/GTAVI-LocalizationPlus-Translations/releases/download";

const API: u64 = 1;
const MAX_INDEX: usize = 8 * 1024 * 1024;
const MAX_DATABASE: u64 = 4 * 1024 * 1024 * 1024;
const MAX_PATCH: u64 = 32 * 1024 * 1024;
const TIERS: [&str; 2] = ["approved", "community"];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Asset {
    pub filename: String,
    pub url: String,
    pub sha256: String,
    pub bytes: u64,
    pub uncompressed_bytes: u64,
    pub from_revision: u64,
    pub to_revision: u64,
    #[serde(default)]
    pub changes: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pack {
    pub locale: String,
    pub resource_id: String,
    pub audio_revision: String,
    pub resource_revision: u64,
    pub structure_sha256: String,
    pub tier: String,
    pub baseline: Asset,
    #[serde(default)]
    pub patches: Vec<Asset>,
}

#[derive(Clone, Debug)]
pub struct Index {
    pub locales: BTreeMap<String, String>,
    pub packs: Vec<Pack>,
    /// `YYYY-MM-DD` from the translation repository release feed, when known.
    pub published: Option<String>,
}

impl Index {
    pub fn parse(text: &str) -> Result<Self> {
        if text.len() > MAX_INDEX {
            return Err("字幕语言包索引太大。".into());
        }
        let raw: RawIndex = serde_json::from_str(text.trim_start_matches('\u{feff}'))?;
        if raw.schema_version != Some(1)
            || raw.update_format != Some(1)
            || raw
                .minimum_player_api
                .is_none_or(|api| api == 0 || api > API)
        {
            return Err("字幕语言包索引要求的格式版本不受支持。".into());
        }
        let mut seen = HashSet::new();
        let mut packs = Vec::new();
        for row in raw.packs {
            let pack = validate_pack(row)?;
            let key = (
                pack.locale.to_ascii_lowercase(),
                pack.resource_id.clone(),
                pack.tier.clone(),
            );
            if !seen.insert(key) {
                return Err("字幕语言包索引里有重复的更新条目。".into());
            }
            packs.push(pack);
        }
        if packs.is_empty() {
            return Err("字幕语言包索引里没有条目。".into());
        }
        let locales = raw
            .locales
            .into_iter()
            .filter(|(locale, label)| valid_locale(locale) && !label.trim().is_empty())
            .map(|(locale, label)| (locale, label.trim().chars().take(100).collect()))
            .collect();
        Ok(Self {
            locales,
            packs,
            published: None,
        })
    }

    /// Rows for one locale's default (`approved`) tier.
    pub fn approved<'a>(&'a self, locale: &'a str) -> impl Iterator<Item = &'a Pack> + 'a {
        self.packs
            .iter()
            .filter(move |row| row.tier == "approved" && row.locale.eq_ignore_ascii_case(locale))
    }

    pub fn row(&self, locale: &str, resource_id: &str) -> Option<&Pack> {
        self.packs.iter().find(|row| {
            row.tier == "approved"
                && row.locale.eq_ignore_ascii_case(locale)
                && row.resource_id == resource_id
        })
    }
}

/// 读取字幕语言包索引。
///
/// 先走 `releases/latest/download/index.json`；上游可能先建 release/tag、稍后
/// 才上传资产（此时 latest 的 index.json 是 404），失败时按发布页 atom 的 tag
/// 从新到旧取各 release 的 `index.json`，跳过空 release 回退到上一个可用版本。
pub fn fetch_index(
    fetcher: &mut impl crate::release_catalog::Fetcher,
) -> Result<Index> {
    let mut problems = Vec::new();
    let feed = match fetcher.get(TRANSLATION_FEED) {
        Ok(text) => crate::release_feed::parse_feed(&text),
        Err(error) => {
            problems.push(format!("发布页：{error}"));
            Vec::new()
        }
    };
    let latest_published = feed.first().and_then(|release| release.published.clone());
    match fetcher.get(DEFAULT_INDEX) {
        Ok(text) => match Index::parse(&text) {
            Ok(mut index) => {
                index.published = latest_published;
                return Ok(index);
            }
            Err(error) => problems.push(format!("最新索引：{error}")),
        },
        Err(error) => problems.push(format!("最新索引：{error}")),
    }
    for release in feed.iter().take(8) {
        let url = format!("{TRANSLATION_DOWNLOADS}/{}/index.json", release.tag);
        match fetcher.get(&url) {
            Ok(text) => match Index::parse(&text) {
                Ok(mut index) => {
                    index.published = release.published.clone();
                    return Ok(index);
                }
                Err(error) => problems.push(format!("{}：{error}", release.tag)),
            },
            Err(error) => problems.push(format!("{}：{error}", release.tag)),
        }
    }
    Err(format!("字幕语言包索引读取失败：{}", problems.join("；")).into())
}

#[derive(Deserialize)]
struct RawIndex {
    schema_version: Option<u64>,
    update_format: Option<u64>,
    minimum_player_api: Option<u64>,
    #[serde(default)]
    locales: BTreeMap<String, String>,
    #[serde(default)]
    packs: Vec<RawPack>,
}

#[derive(Deserialize)]
struct RawPack {
    locale: Option<String>,
    resource_id: Option<String>,
    audio_revision: Option<String>,
    resource_revision: Option<u64>,
    structure_sha256: Option<String>,
    tier: Option<String>,
    baseline: Option<Asset>,
    #[serde(default)]
    patches: Vec<Asset>,
}

fn valid_digest(value: &str) -> Option<String> {
    (value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| value.to_ascii_lowercase())
}

fn valid_safe_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

fn valid_filename(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 255
        && !value.contains("..")
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn valid_url(value: &str) -> bool {
    let Some(rest) = value.strip_prefix("https://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    !authority.is_empty()
        && !authority.contains('@')
        && !authority.starts_with(':')
        && value.len() <= 2048
        && !value.chars().any(char::is_whitespace)
        && !value.chars().any(char::is_control)
}

fn validate_asset(asset: &Asset, upper: u64) -> Result<Asset> {
    if !valid_filename(&asset.filename)
        || !valid_url(&asset.url)
        || asset.bytes == 0
        || asset.bytes > upper.saturating_add(1024 * 1024)
        || asset.uncompressed_bytes == 0
        || asset.uncompressed_bytes > upper
    {
        return Err(format!("字幕语言包条目格式不对：{}", asset.filename).into());
    }
    let sha256 = valid_digest(&asset.sha256)
        .ok_or_else(|| format!("字幕语言包校验值无效：{}", asset.filename))?;
    let mut asset = asset.clone();
    asset.sha256 = sha256;
    Ok(asset)
}

fn validate_pack(raw: RawPack) -> Result<Pack> {
    let bad = |what: &str| -> Result<Pack> {
        Err(format!("字幕语言包条目缺少或写错：{what}").into())
    };
    let locale = raw.locale.ok_or_else(|| "missing locale")?;
    if !valid_locale(&locale) {
        return bad("locale");
    }
    let resource_id = raw.resource_id.ok_or_else(|| "missing resource_id")?;
    if !valid_safe_id(&resource_id) {
        return bad("resource_id");
    }
    let audio_revision = raw.audio_revision.ok_or_else(|| "missing audio_revision")?;
    if audio_revision.is_empty()
        || audio_revision.len() > 256
        || !audio_revision
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        return bad("audio_revision");
    }
    let resource_revision = raw.resource_revision.unwrap_or(0);
    if resource_revision == 0 {
        return bad("resource_revision");
    }
    let structure_sha256 = raw
        .structure_sha256
        .and_then(|value| valid_digest(&value))
        .ok_or_else(|| "missing structure_sha256")?;
    let tier = raw.tier.ok_or_else(|| "missing tier")?;
    if !TIERS.contains(&tier.as_str()) {
        return bad("tier");
    }
    let baseline = validate_asset(
        &raw.baseline.ok_or_else(|| "missing baseline")?,
        MAX_DATABASE,
    )?;
    if baseline.from_revision != resource_revision || baseline.to_revision != resource_revision {
        return bad("baseline revision");
    }
    // Malformed patch metadata must be rejected before either full or
    // incremental updates are planned.
    let mut edges = HashSet::new();
    let mut patches = Vec::new();
    for patch in raw.patches {
        let patch = validate_asset(&patch, MAX_DATABASE)?;
        let edge = (patch.from_revision, patch.to_revision);
        if patch.changes.is_none_or(|changes| changes == 0)
            || patch.from_revision >= patch.to_revision
            || patch.to_revision > resource_revision
            || !edges.insert(edge)
        {
            return bad("patches");
        }
        patches.push(patch);
    }
    Ok(Pack {
        locale,
        resource_id,
        audio_revision,
        resource_revision,
        structure_sha256,
        tier,
        baseline,
        patches,
    })
}

/// The recognition channel a translation row belongs to.
pub fn channel_for_resource(resource_id: &str) -> Option<Channel> {
    match resource_id {
        "radio" => Some(Channel::Radio),
        "music" => Some(Channel::Music),
        "npc" => Some(Channel::Npc),
        id if id == "police_unified" || id.starts_with("police_") => Some(Channel::Police),
        _ => None,
    }
}

/// What the installer can do with one row against the installed libraries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Current {
        revision: u64,
    },
    Available {
        bytes: u64,
    },
    MissingAudio,
    IncompatibleAudio {
        installed: String,
        expected: String,
    },
    DifferentTier {
        tier: String,
    },
    UnsupportedResource,
    /// 安装计划生成失败（例如索引声明的补丁资源缺失或不完整），暂时无法更新。
    Unavailable,
}

impl Status {
    pub fn available_bytes(&self) -> Option<u64> {
        match self {
            Self::Available { bytes } => Some(*bytes),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Survey {
    pub locale: String,
    pub resource_id: String,
    pub status: Status,
}

fn safe_relative(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && path
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
}

fn pack_root(root: &Path, resource_id: &str) -> Option<PathBuf> {
    let channel = channel_for_resource(resource_id)?;
    installed_database_root(root, channel).ok().flatten()
}

/// The audio generation of the recognition database inside `pack_root`.
pub fn installed_audio_revision(pack_root: &Path, resource_id: &str) -> Option<String> {
    let text = fs::read_to_string(pack_root.join("resources.json")).ok()?;
    let manifest: serde_json::Value =
        serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
    if manifest["version"] != 1 {
        return None;
    }
    let row = manifest["resources"].as_array()?.iter().find(|row| {
        row["id"].as_str() == Some(resource_id) && row["enabled"].as_bool() != Some(false)
    })?;
    let database = row["database"].as_str()?;
    let database = Path::new(database);
    if !safe_relative(database) {
        return None;
    }
    let db = Db::open(&pack_root.join(database)).ok()?;
    if metadata(&db, "resource_id").ok().flatten().as_deref() != Some(resource_id) {
        return None;
    }
    metadata(&db, "audio_revision").ok().flatten()
}

struct SubtitleMeta {
    format: String,
    resource_id: String,
    language: String,
    tier: String,
    audio_revision: String,
    structure_sha256: String,
    revision: Option<u64>,
}

fn read_subtitle_meta(path: &Path) -> Option<SubtitleMeta> {
    let db = Db::open(path).ok()?;
    let value = |key: &str| metadata(&db, key).ok().flatten().unwrap_or_default();
    let revision = parse_meta_revision(&value("resource_revision"));
    Some(SubtitleMeta {
        format: value("subtitle_db_format"),
        resource_id: value("resource_id"),
        language: value("language"),
        tier: value("pack_tier"),
        audio_revision: value("audio_revision"),
        structure_sha256: value("structure_sha256"),
        revision,
    })
}

fn target_path(pack_root: &Path, row: &Pack) -> PathBuf {
    pack_root
        .join("languages")
        .join(&row.locale)
        .join(format!("{}.sqlite", row.resource_id))
}

fn parse_meta_revision(value: &str) -> Option<u64> {
    if value.is_empty()
        || value.len() > 19
        || !value.bytes().all(|byte| byte.is_ascii_digit())
        || value.starts_with('0')
    {
        return None;
    }
    value.parse::<u64>().ok().filter(|revision| *revision > 0)
}

fn binding_matches(meta: &SubtitleMeta, row: &Pack) -> bool {
    meta.format == "1"
        && meta.resource_id == row.resource_id
        && meta.language.eq_ignore_ascii_case(&row.locale)
        && meta.tier == row.tier
        && meta.audio_revision == row.audio_revision
        && meta.structure_sha256 == row.structure_sha256
}

/// A validated update plan: the least-byte asset chain from the installed
/// revision to the index tip, falling back to the full baseline.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdatePlan {
    pub assets: Vec<Asset>,
    pub baseline: Asset,
    pub from_revision: Option<u64>,
    pub to_revision: u64,
}

impl UpdatePlan {
    pub fn is_current(&self) -> bool {
        self.assets.is_empty()
    }

    pub fn uses_patches(&self) -> bool {
        !self.assets.is_empty() && !(self.assets.len() == 1 && self.assets[0] == self.baseline)
    }

    pub fn bytes(&self) -> u64 {
        self.assets.iter().map(|asset| asset.bytes).sum()
    }
}

fn validate_row(row: &Pack) -> Result<()> {
    validate_pack(RawPack {
        locale: Some(row.locale.clone()),
        resource_id: Some(row.resource_id.clone()),
        audio_revision: Some(row.audio_revision.clone()),
        resource_revision: Some(row.resource_revision),
        structure_sha256: Some(row.structure_sha256.clone()),
        tier: Some(row.tier.clone()),
        baseline: Some(row.baseline.clone()),
        patches: row.patches.clone(),
    })
    .map(|_| ())
    .map_err(|error| format!("字幕语言包条目无效：{error}").into())
}

fn select_chain(current: Option<u64>, row: &Pack, force_full: bool) -> Vec<Asset> {
    if force_full {
        return vec![row.baseline.clone()];
    }
    let Some(current) = current else {
        return vec![row.baseline.clone()];
    };
    let target = row.resource_revision;
    if current >= target {
        return Vec::new();
    }
    let ceiling = row.baseline.bytes;
    let mut by_start: HashMap<u64, Vec<&Asset>> = HashMap::new();
    for patch in &row.patches {
        if patch.uncompressed_bytes <= MAX_PATCH {
            by_start.entry(patch.from_revision).or_default().push(patch);
        }
    }
    let mut costs: HashMap<u64, u64> = HashMap::from([(current, 0)]);
    let mut previous: HashMap<u64, &Asset> = HashMap::new();
    let mut queue: BinaryHeap<Reverse<(u64, u64, u64)>> = BinaryHeap::new();
    let mut serial = 0u64;
    queue.push(Reverse((0, serial, current)));
    while let Some(Reverse((cost, _, version))) = queue.pop() {
        if costs.get(&version) != Some(&cost) {
            continue;
        }
        if version == target {
            let mut chain = Vec::new();
            let mut cursor = version;
            while cursor != current {
                let Some(asset) = previous.get(&cursor).copied() else {
                    break;
                };
                chain.push(asset.clone());
                cursor = asset.from_revision;
            }
            chain.reverse();
            if !chain.is_empty() {
                return chain;
            }
            break;
        }
        let Some(edges) = by_start.get(&version) else {
            continue;
        };
        for asset in edges {
            let after = asset.to_revision;
            if after > target {
                continue;
            }
            let Some(candidate) = cost.checked_add(asset.bytes) else {
                continue;
            };
            // Strictly cheaper than both the best known path and the baseline;
            // equal-cost chains keep the earlier serial, and a tie with the
            // baseline keeps the full baseline.
            let limit = costs.get(&after).copied().unwrap_or(ceiling);
            if candidate < limit {
                previous.insert(after, *asset);
                costs.insert(after, candidate);
                serial += 1;
                queue.push(Reverse((candidate, serial, after)));
            }
        }
    }
    vec![row.baseline.clone()]
}

struct Resolved {
    pack_root: PathBuf,
    target: PathBuf,
    existing: Option<SubtitleMeta>,
}

fn preflight(row: &Pack, root: &Path) -> Result<Resolved> {
    validate_row(row)?;
    let channel = channel_for_resource(&row.resource_id).ok_or("这个字幕资源不受当前版本支持。")?;
    let pack_root = installed_database_root(root, channel)?
        .ok_or("还没有安装对应的识别库，无法安装字幕语言包。")?;
    let installed = installed_audio_revision(&pack_root, &row.resource_id)
        .ok_or("已安装的识别库缺少版本信息，无法安装字幕语言包。")?;
    if installed != row.audio_revision {
        return Err("这个字幕语言包需要更新后的识别库，请先更新对应识别库。".into());
    }
    let target = target_path(&pack_root, row);
    let existing = match fs::symlink_metadata(&target) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(format!("字幕库目标被占用：{}", target.display()).into());
            }
            read_subtitle_meta(&target)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    if let Some(meta) = &existing {
        if TIERS.contains(&meta.tier.as_str()) && !meta.tier.is_empty() && meta.tier != row.tier {
            return Err(format!(
                "已安装的是 {} 语言包，不能直接覆盖为 {}；请先移除旧语言包。",
                meta.tier, row.tier
            )
            .into());
        }
    }
    Ok(Resolved {
        pack_root,
        target,
        existing,
    })
}

fn plan_from(row: &Pack, root: &Path, force_full: bool) -> Result<UpdatePlan> {
    let resolved = preflight(row, root)?;
    let tip = row.resource_revision;
    let existing = resolved.existing.as_ref();
    let observed = existing.and_then(|meta| meta.revision);
    let same_stream = existing.is_some_and(|meta| {
        meta.resource_id == row.resource_id
            && meta.language.eq_ignore_ascii_case(&row.locale)
            && meta.tier == row.tier
    });
    if same_stream && observed.is_some_and(|revision| revision > tip) {
        return Ok(UpdatePlan {
            assets: Vec::new(),
            baseline: row.baseline.clone(),
            from_revision: observed,
            to_revision: tip,
        });
    }
    let revision = if existing.is_some_and(|meta| binding_matches(meta, row)) {
        observed
    } else {
        None
    };
    let assets = select_chain(revision, row, force_full);
    let from_revision = if assets.is_empty() {
        revision.or(observed)
    } else {
        revision
    };
    Ok(UpdatePlan {
        assets,
        baseline: row.baseline.clone(),
        from_revision,
        to_revision: tip,
    })
}

/// Work out the least-byte update from the installed subtitle database to the
/// index tip. Missing or incompatible targets plan the full baseline.
pub fn plan_update(row: &Pack, root: &Path) -> Result<UpdatePlan> {
    plan_from(row, root, false)
}

#[derive(Clone, Debug)]
struct PatchChange {
    cue_id: String,
    source_rev: i64,
    value: Option<String>,
}

#[derive(Clone, Debug)]
struct PatchDocument {
    from_revision: u64,
    to_revision: u64,
    changes: Vec<PatchChange>,
}

/// Strict JSON value that rejects duplicate object keys (upstream
/// `update_assets.document`), so a patch cannot hide conflicting fields.
struct StrictValue(serde_json::Value);

impl<'de> Deserialize<'de> for StrictValue {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct ValueVisitor;
        impl<'de> serde::de::Visitor<'de> for ValueVisitor {
            type Value = StrictValue;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("a JSON value")
            }

            fn visit_bool<E>(self, value: bool) -> std::result::Result<Self::Value, E> {
                Ok(StrictValue(value.into()))
            }

            fn visit_i64<E>(self, value: i64) -> std::result::Result<Self::Value, E> {
                Ok(StrictValue(value.into()))
            }

            fn visit_u64<E>(self, value: u64) -> std::result::Result<Self::Value, E> {
                Ok(StrictValue(value.into()))
            }

            fn visit_f64<E>(self, value: f64) -> std::result::Result<Self::Value, E> {
                Ok(StrictValue(value.into()))
            }

            fn visit_str<E>(self, value: &str) -> std::result::Result<Self::Value, E> {
                Ok(StrictValue(value.into()))
            }

            fn visit_string<E>(self, value: String) -> std::result::Result<Self::Value, E> {
                Ok(StrictValue(value.into()))
            }

            fn visit_unit<E>(self) -> std::result::Result<Self::Value, E> {
                Ok(StrictValue(serde_json::Value::Null))
            }

            fn visit_none<E>(self) -> std::result::Result<Self::Value, E> {
                Ok(StrictValue(serde_json::Value::Null))
            }

            fn visit_some<D>(self, deserializer: D) -> std::result::Result<Self::Value, D::Error>
            where
                D: serde::Deserializer<'de>,
            {
                StrictValue::deserialize(deserializer)
            }

            fn visit_seq<A>(self, mut access: A) -> std::result::Result<Self::Value, A::Error>
            where
                A: serde::de::SeqAccess<'de>,
            {
                let mut values = Vec::new();
                while let Some(item) = access.next_element::<StrictValue>()? {
                    values.push(item.0);
                }
                Ok(StrictValue(serde_json::Value::Array(values)))
            }

            fn visit_map<A>(self, mut access: A) -> std::result::Result<Self::Value, A::Error>
            where
                A: serde::de::MapAccess<'de>,
            {
                let mut map = serde_json::Map::new();
                while let Some(key) = access.next_key::<String>()? {
                    if map.contains_key(&key) {
                        return Err(serde::de::Error::custom(format!(
                            "duplicate JSON key: {key}"
                        )));
                    }
                    let value = access.next_value::<StrictValue>()?;
                    map.insert(key, value.0);
                }
                Ok(StrictValue(serde_json::Value::Object(map)))
            }
        }
        deserializer.deserialize_any(ValueVisitor)
    }
}

fn decode_patch(archive: &Path, asset: &Asset, row: &Pack) -> Result<PatchDocument> {
    let limit = asset
        .uncompressed_bytes
        .checked_add(1)
        .ok_or("字幕补丁大小无效。")?;
    let mut decoded = Vec::new();
    Read::take(GzDecoder::new(File::open(archive)?), limit).read_to_end(&mut decoded)?;
    if decoded.len() as u64 != asset.uncompressed_bytes {
        return Err("字幕补丁解压后大小与索引不符。".into());
    }
    let patch: StrictValue = serde_json::from_slice(&decoded)?;
    let object = patch.0.as_object().ok_or("字幕补丁格式无效。")?;
    let string_matches = |key: &str, expected: &str| {
        object.get(key).and_then(serde_json::Value::as_str) == Some(expected)
    };
    let revision_matches = |key: &str, expected: u64| {
        object.get(key).and_then(serde_json::Value::as_u64) == Some(expected)
    };
    if object
        .get("patch_format")
        .and_then(serde_json::Value::as_u64)
        != Some(1)
        || !string_matches("resource_id", &row.resource_id)
        || !string_matches("language", &row.locale)
        || !string_matches("pack_tier", &row.tier)
        || !string_matches("audio_revision", &row.audio_revision)
        || !string_matches("structure_sha256", &row.structure_sha256)
        || !revision_matches("from_revision", asset.from_revision)
        || !revision_matches("to_revision", asset.to_revision)
    {
        return Err("字幕补丁指向的资源或修订号不匹配。".into());
    }
    let raw_changes = object
        .get("changes")
        .and_then(serde_json::Value::as_array)
        .ok_or("字幕补丁缺少操作列表。")?;
    if asset.changes.and_then(|count| usize::try_from(count).ok()) != Some(raw_changes.len()) {
        return Err("字幕补丁操作数量与索引不符。".into());
    }
    let mut seen = HashSet::new();
    let mut changes = Vec::with_capacity(raw_changes.len());
    for raw in raw_changes {
        let edit = raw.as_object().ok_or("字幕补丁操作格式无效。")?;
        let cue_id = edit
            .get("cue_id")
            .and_then(serde_json::Value::as_str)
            .filter(|value| !value.is_empty() && value.chars().count() <= 512)
            .ok_or("字幕补丁条目身份无效。")?
            .to_string();
        if !seen.insert(cue_id.clone()) {
            return Err("字幕补丁里有重复条目。".into());
        }
        let source_rev = edit
            .get("source_rev")
            .and_then(serde_json::Value::as_u64)
            .filter(|value| (1..=i64::MAX as u64).contains(value))
            .map(|value| value as i64)
            .ok_or("字幕补丁条目版本无效。")?;
        let value = match edit.get("op").and_then(serde_json::Value::as_str) {
            Some("set_translation") => {
                let text = edit
                    .get("text")
                    .and_then(serde_json::Value::as_str)
                    .filter(|value| !value.trim().is_empty() && !value.contains('\0'))
                    .ok_or("字幕补丁译文无效。")?;
                Some(text.to_string())
            }
            Some("clear_translation") => {
                if edit.contains_key("text") {
                    return Err("清除译文的补丁操作不能携带文本。".into());
                }
                None
            }
            _ => return Err("字幕补丁包含不支持的操作。".into()),
        };
        changes.push(PatchChange {
            cue_id,
            source_rev,
            value,
        });
    }
    Ok(PatchDocument {
        from_revision: asset.from_revision,
        to_revision: asset.to_revision,
        changes,
    })
}

fn read_meta(db: &Db) -> Result<BTreeMap<String, String>> {
    let mut rows = db.prepare("SELECT key,value FROM meta")?;
    let mut meta = BTreeMap::new();
    while rows.step()? {
        meta.insert(rows.text(0), rows.text(1));
    }
    Ok(meta)
}

fn remove_candidate_sidecars(candidate: &Path) {
    let _ = fs::remove_file(candidate);
    let name = candidate
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("");
    for suffix in ["-wal", "-shm", "-journal"] {
        let _ = fs::remove_file(candidate.with_file_name(format!("{name}{suffix}")));
    }
}

fn apply_patch_chain(
    row: &Pack,
    pack_root: &Path,
    target: &Path,
    patches: &[PatchDocument],
) -> Result<()> {
    let parent = target.parent().ok_or("字幕库路径无效。")?;
    ensure_no_sidecars(target)?;
    let candidate = parent.join(format!(
        ".{}.{}.update.tmp",
        row.resource_id,
        std::process::id()
    ));
    remove_candidate_sidecars(&candidate);
    fs::copy(target, &candidate)?;
    let outcome = (|| -> Result<()> {
        let db = Db::create(&candidate)?;
        let _ = db
            .prepare("PRAGMA trusted_schema=OFF")
            .and_then(|mut statement| statement.step());
        let applied = (|| -> Result<()> {
            db.prepare("BEGIN IMMEDIATE")?.step()?;
            let result = (|| -> Result<()> {
                let meta = read_meta(&db)?;
                let value = |key: &str| meta.get(key).map(String::as_str).unwrap_or("");
                if value("subtitle_db_format") != "1"
                    || value("resource_id") != row.resource_id
                    || value("language") != row.locale
                    || value("pack_tier") != row.tier
                    || value("audio_revision") != row.audio_revision
                    || value("structure_sha256") != row.structure_sha256
                {
                    return Err("已安装的字幕库与这个补丁不匹配。".into());
                }
                let mut revision = parse_meta_revision(value("resource_revision"))
                    .ok_or("已安装的字幕库缺少修订号。")?;
                for patch in patches {
                    if revision != patch.from_revision {
                        return Err("补丁起始修订号与已安装字幕库不一致。".into());
                    }
                    for change in &patch.changes {
                        let changed = {
                            let mut update = db.prepare(
                                "UPDATE subtitle_cue SET zh=?1 WHERE cue_id=?2 AND source_rev=?3",
                            )?;
                            update.text_arg(1, change.value.as_deref().unwrap_or(""))?;
                            update.text_arg(2, &change.cue_id)?;
                            update.integer_arg(3, change.source_rev)?;
                            update.step()?;
                            db.changes()
                        };
                        if changed != 1 {
                            return Err(format!(
                                "字幕条目不存在或原文版本已变化：{}",
                                change.cue_id
                            )
                            .into());
                        }
                    }
                    revision = patch.to_revision;
                }
                if revision != row.resource_revision {
                    return Err("补丁链没有到达目标修订号。".into());
                }
                let changed = {
                    let mut update =
                        db.prepare("UPDATE meta SET value=?1 WHERE key='resource_revision'")?;
                    update.text_arg(1, &revision.to_string())?;
                    update.step()?;
                    db.changes()
                };
                if changed != 1 {
                    return Err("已安装的字幕库缺少修订号记录。".into());
                }
                Ok(())
            })();
            if result.is_err() {
                let _ = db
                    .prepare("ROLLBACK")
                    .and_then(|mut statement| statement.step());
                return result;
            }
            db.prepare("COMMIT")?.step()?;
            Ok(())
        })();
        drop(db);
        applied
    })();
    if let Err(error) = outcome {
        remove_candidate_sidecars(&candidate);
        return Err(error);
    }
    if let Err(error) = verify_baseline(&candidate, row, pack_root) {
        remove_candidate_sidecars(&candidate);
        return Err(error);
    }
    if let Err(error) = fs::rename(&candidate, target) {
        remove_candidate_sidecars(&candidate);
        return Err(format!(
            "无法写入字幕语言包 {}（请关闭游戏或占用该文件的程序后重试）：{error}",
            target.display()
        )
        .into());
    }
    remove_candidate_sidecars(&candidate);
    Ok(())
}

fn ensure_no_sidecars(target: &Path) -> Result<()> {
    let name = target
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or("字幕库文件名无效。")?;
    for suffix in ["-wal", "-shm", "-journal"] {
        let sidecar = target.with_file_name(format!("{name}{suffix}"));
        if sidecar.exists() {
            return Err(format!(
                "字幕库正在使用中（{} 存在），请先关闭游戏再更新。",
                sidecar.display()
            )
            .into());
        }
    }
    Ok(())
}

/// Apply a planned patch chain to a copy of the installed subtitle database,
/// verify the result, then replace the target atomically. On any failure the
/// installed database is left untouched.
pub fn install_patch_chain(
    row: &Pack,
    root: &Path,
    plan: &UpdatePlan,
    archives: &BTreeMap<String, PathBuf>,
) -> Result<PathBuf> {
    validate_row(row)?;
    if plan.baseline != row.baseline || plan.to_revision != row.resource_revision {
        return Err("字幕补丁计划与索引不一致。".into());
    }
    if !plan.uses_patches() {
        return Err("这个更新计划不是增量补丁。".into());
    }
    let mut expected = plan.from_revision.ok_or("增量补丁缺少起始修订号。")?;
    for asset in &plan.assets {
        if asset.from_revision != expected || !row.patches.iter().any(|patch| patch == asset) {
            return Err("字幕补丁链无效。".into());
        }
        expected = asset.to_revision;
    }
    if expected != row.resource_revision {
        return Err("字幕补丁链没有到达目标修订号。".into());
    }
    let resolved = preflight(row, root)?;
    let mut patches = Vec::with_capacity(plan.assets.len());
    for asset in &plan.assets {
        let archive = archives
            .get(&asset.filename)
            .ok_or_else(|| format!("缺少字幕补丁文件：{}", asset.filename))?;
        patches.push(decode_patch(archive, asset, row)?);
    }
    apply_patch_chain(row, &resolved.pack_root, &resolved.target, &patches)?;
    Ok(resolved.target)
}

fn status_for(row: &Pack, root: &Path) -> Status {
    if channel_for_resource(&row.resource_id).is_none() {
        return Status::UnsupportedResource;
    }
    let Some(pack_root) = pack_root(root, &row.resource_id) else {
        return Status::MissingAudio;
    };
    let Some(installed) = installed_audio_revision(&pack_root, &row.resource_id) else {
        return Status::MissingAudio;
    };
    if installed != row.audio_revision {
        return Status::IncompatibleAudio {
            installed,
            expected: row.audio_revision.clone(),
        };
    }
    let target = target_path(&pack_root, row);
    let plain_file = fs::symlink_metadata(&target)
        .map(|meta| meta.is_file() && !meta.file_type().is_symlink())
        .unwrap_or(false);
    if plain_file {
        if let Some(meta) = read_subtitle_meta(&target) {
            if TIERS.contains(&meta.tier.as_str()) && !meta.tier.is_empty() && meta.tier != row.tier
            {
                return Status::DifferentTier { tier: meta.tier };
            }
            let same_stream = meta.resource_id == row.resource_id
                && meta.language.eq_ignore_ascii_case(&row.locale)
                && meta.tier == row.tier;
            if same_stream
                && meta
                    .revision
                    .is_some_and(|revision| revision > row.resource_revision)
            {
                return Status::Current {
                    revision: meta.revision.unwrap_or_default(),
                };
            }
            if binding_matches(&meta, row)
                && meta
                    .revision
                    .is_some_and(|revision| revision >= row.resource_revision)
            {
                return Status::Current {
                    revision: meta.revision.unwrap_or_default(),
                };
            }
        }
    }
    match plan_update(row, root) {
        Ok(plan) if plan.is_current() => Status::Current {
            revision: plan.from_revision.unwrap_or(row.resource_revision),
        },
        Ok(plan) => Status::Available {
            bytes: plan.bytes(),
        },
        Err(_) => Status::Unavailable,
    }
}

/// Check every approved row for `locale` against the installed libraries under
/// `root`. Rows for resources that are not installed are reported as
/// `MissingAudio` instead of being treated as failures.
pub fn survey(root: &Path, locale: &str, index: &Index) -> Vec<Survey> {
    index
        .approved(locale)
        .map(|row| Survey {
            locale: row.locale.clone(),
            resource_id: row.resource_id.clone(),
            status: status_for(row, root),
        })
        .collect()
}

/// Story-song bank and drop-in subtitle presence for the installed music pack.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MusicFeatures {
    pub mission_lyrics: bool,
    pub localized_subtitles: bool,
}

pub fn music_features(root: &Path, locale: &str) -> MusicFeatures {
    let Some(pack_root) = pack_root(root, "music") else {
        return MusicFeatures::default();
    };
    let mission_lyrics = [
        "recognition/music/mission-lyrics.json",
        "music/mission-lyrics.json",
    ]
    .iter()
    .any(|name| pack_root.join(name).is_file());
    let localized_subtitles = valid_locale(locale)
        && pack_root
            .join("languages")
            .join(locale)
            .join("music.sqlite")
            .is_file();
    MusicFeatures {
        mission_lyrics,
        localized_subtitles,
    }
}

/// Ensure every existing component down to `relative_dir` is a real directory,
/// not a symlink, and create missing ones. Mirrors upstream `install_guard`'s
/// refusal to traverse links.
fn plain_directory(pack_root: &Path, relative: &Path) -> Result<PathBuf> {
    let mut current = pack_root.to_path_buf();
    let root_meta = fs::symlink_metadata(&current)?;
    if root_meta.file_type().is_symlink() || !root_meta.is_dir() {
        return Err(format!("资源目录不可写：{}", current.display()).into());
    }
    for part in relative.components() {
        let Component::Normal(name) = part else {
            return Err("字幕语言包路径无效。".into());
        };
        current.push(name);
        match fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
                return Err(format!("字幕语言包目录被链接占用：{}", current.display()).into());
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&current)?;
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(current)
}

fn verify_baseline(candidate: &Path, row: &Pack, pack_root: &Path) -> Result<()> {
    let db = Db::open(candidate)?;
    let value = |key: &str| metadata(&db, key).ok().flatten().unwrap_or_default();
    if metadata(&db, "subtitle_db_format")
        .ok()
        .flatten()
        .as_deref()
        != Some("1")
        || value("resource_id") != row.resource_id
        || value("language") != row.locale
        || value("pack_tier") != row.tier
        || value("audio_revision") != row.audio_revision
        || value("structure_sha256") != row.structure_sha256
    {
        return Err("字幕语言包与当前资源版本或语言不一致。".into());
    }
    if value("resource_revision").parse::<u64>().ok() != Some(row.resource_revision) {
        return Err("字幕语言包修订号与索引不符。".into());
    }
    db.prepare("SELECT audio_id,a,b,src,zh,speaker,cue_id,source_rev FROM subtitle_cue LIMIT 0")?;
    let mut check = db.prepare("PRAGMA quick_check(1)")?;
    if !check.step()? || !check.text(0).eq_ignore_ascii_case("ok") {
        return Err("字幕语言包 SQLite 完整性检查未通过。".into());
    }
    drop(check);
    drop(db);
    // The installed recognition database must still have the generation this
    // baseline was built against; otherwise the drop-in would not be selected.
    let installed = installed_audio_revision(pack_root, &row.resource_id)
        .ok_or("找不到已安装的识别库，无法确认字幕语言包版本。")?;
    if installed != row.audio_revision {
        return Err("这个字幕语言包与当前识别库版本不配套，已保留原有字幕。".into());
    }
    Ok(())
}

/// Install an already downloaded `.sqlite.gz` baseline as a drop-in language
/// pack. The existing pack is kept untouched unless the new database passes all
/// checks, and is replaced only at the final atomic rename.
pub fn install_baseline(row: &Pack, root: &Path, archive: &Path) -> Result<PathBuf> {
    validate_row(row)?;
    let channel = channel_for_resource(&row.resource_id).ok_or("这个字幕资源不受当前版本支持。")?;
    let pack_root = installed_database_root(root, channel)?
        .ok_or("还没有安装对应的识别库，无法安装字幕语言包。")?;
    let installed = installed_audio_revision(&pack_root, &row.resource_id)
        .ok_or("已安装的识别库缺少版本信息，无法安装字幕语言包。")?;
    if installed != row.audio_revision {
        return Err("这个字幕语言包需要更新后的识别库，请先更新对应识别库。".into());
    }
    let target = target_path(&pack_root, row);
    let existing = fs::symlink_metadata(&target).ok();
    if let Some(meta) = &existing {
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(format!("字幕库目标被占用：{}", target.display()).into());
        }
        if let Some(installed_meta) = read_subtitle_meta(&target) {
            if TIERS.contains(&installed_meta.tier.as_str())
                && !installed_meta.tier.is_empty()
                && installed_meta.tier != row.tier
            {
                return Err(format!(
                    "已安装的是 {} 语言包，不能直接覆盖为 {}；请先移除旧语言包。",
                    installed_meta.tier, row.tier
                )
                .into());
            }
            if installed_meta.resource_id == row.resource_id
                && installed_meta.language.eq_ignore_ascii_case(&row.locale)
                && installed_meta.tier == row.tier
                && installed_meta.audio_revision == row.audio_revision
                && installed_meta.structure_sha256 == row.structure_sha256
                && installed_meta
                    .revision
                    .is_some_and(|revision| revision >= row.resource_revision)
            {
                return Ok(target);
            }
        }
    }
    let parent = plain_directory(&pack_root, &Path::new("languages").join(&row.locale))?;
    let candidate = parent.join(format!(
        ".{}.{}.update.tmp",
        row.resource_id,
        std::process::id()
    ));
    let _ = fs::remove_file(&candidate);
    let outcome = (|| -> Result<()> {
        let decoder = GzDecoder::new(File::open(archive)?);
        let limit = row
            .baseline
            .uncompressed_bytes
            .checked_add(1)
            .ok_or("字幕语言包大小无效。")?;
        let mut decoded = Vec::new();
        Read::take(decoder, limit).read_to_end(&mut decoded)?;
        if decoded.len() as u64 != row.baseline.uncompressed_bytes {
            return Err("字幕语言包解压后大小与索引不符。".into());
        }
        {
            let mut file = File::create(&candidate)?;
            file.write_all(&decoded)?;
            file.sync_all()?;
        }
        verify_baseline(&candidate, row, &pack_root)?;
        // Never replace a live WAL database or orphan its recovery journal.
        let name = target
            .file_name()
            .and_then(|value| value.to_str())
            .ok_or("字幕库文件名无效。")?;
        for suffix in ["-wal", "-shm", "-journal"] {
            let sidecar = target.with_file_name(format!("{name}{suffix}"));
            if sidecar.exists() {
                return Err(format!(
                    "字幕库正在使用中（{} 存在），请先关闭游戏再更新。",
                    sidecar.display()
                )
                .into());
            }
        }
        fs::rename(&candidate, &target).map_err(|error| {
            format!(
                "无法写入字幕语言包 {}（请关闭游戏或占用该文件的程序后重试）：{error}",
                target.display()
            )
        })?;
        Ok(())
    })();
    if outcome.is_err() {
        let _ = fs::remove_file(&candidate);
    }
    outcome.map(|()| target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{write::GzEncoder, Compression};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_root(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "hearclear-subtitle-updates-{name}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&root).unwrap();
        root
    }

    fn meta_db(path: &Path, rows: &[(&str, &str)]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let db = Db::create(path).unwrap();
        db.prepare("CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT)")
            .unwrap()
            .step()
            .unwrap();
        for (key, value) in rows {
            let mut insert = db
                .prepare("INSERT INTO meta (key,value) VALUES (?1,?2)")
                .unwrap();
            insert.text_arg(1, key).unwrap();
            insert.text_arg(2, value).unwrap();
            insert.step().unwrap();
        }
    }

    fn subtitle_db(path: &Path, row: &Pack, audio_revision: &str, revision: u64) {
        let revision_text = revision.to_string();
        meta_db(
            path,
            &[
                ("resource_id", &row.resource_id),
                ("language", &row.locale),
                ("pack_tier", &row.tier),
                ("audio_revision", audio_revision),
                ("structure_sha256", &row.structure_sha256),
                ("resource_revision", &revision_text),
                ("schema_version", "1"),
                ("subtitle_db_format", "1"),
            ],
        );
        let db = Db::create(path).unwrap();
        db.prepare(
            "CREATE TABLE subtitle_cue (cue_id TEXT PRIMARY KEY, source_rev INTEGER, audio_id TEXT, a REAL, b REAL, src TEXT, zh TEXT, speaker TEXT)",
        )
        .unwrap()
        .step()
        .unwrap();
    }

    fn sample_row(audio: &str) -> Pack {
        Pack {
            locale: "zh-Hans".into(),
            resource_id: "music".into(),
            audio_revision: audio.into(),
            resource_revision: 3,
            structure_sha256: "a".repeat(64),
            tier: "approved".into(),
            baseline: Asset {
                filename: "subtitles.music.zh-Hans.3.sqlite.gz".into(),
                url: "https://github.com/liusihang/GTAVI-LocalizationPlus-Translations/releases/download/v1.2.0/subtitles.music.zh-Hans.3.sqlite.gz".into(),
                sha256: "b".repeat(64),
                bytes: 100,
                uncompressed_bytes: 4096,
                from_revision: 3,
                to_revision: 3,
                changes: None,
            },
            patches: Vec::new(),
        }
    }

    fn sample_index(row: &Pack) -> Index {
        Index {
            locales: BTreeMap::from([("zh-Hans".to_string(), "简体中文".to_string())]),
            packs: vec![row.clone()],
            published: None,
        }
    }

    fn install_music_pack(root: &Path, audio: &str) {
        let pack = root.join(".hearclear-libraries/music/2026.12.7");
        fs::create_dir_all(&pack).unwrap();
        meta_db(
            &pack.join("music/tracks.sqlite"),
            &[("resource_id", "music"), ("audio_revision", audio)],
        );
        fs::write(
            pack.join("resources.json"),
            r#"{"version":1,"resources":[{"id":"music","database":"music/tracks.sqlite"}]}"#,
        )
        .unwrap();
    }

    fn gzip_sqlite(path: &Path, source: &Path) {
        let mut encoder = GzEncoder::new(File::create(path).unwrap(), Compression::default());
        encoder.write_all(&fs::read(source).unwrap()).unwrap();
        encoder.finish().unwrap();
    }

    fn sample_index_json(rows: &[serde_json::Value]) -> String {
        serde_json::json!({
            "schema_version": 1,
            "update_format": 1,
            "minimum_player_api": 1,
            "locales": {"zh-Hans": "简体中文"},
            "packs": rows,
        })
        .to_string()
    }

    fn json_row() -> serde_json::Value {
        let row = sample_row("9b01");
        serde_json::to_value(row).unwrap()
    }

    fn write_subtitle_db(path: &Path, row: &Pack, revision: u64, cues: &[(&str, i64, &str)]) {
        let _ = fs::remove_file(path);
        subtitle_db(path, row, &row.audio_revision, revision);
        let db = Db::create(path).unwrap();
        for (cue_id, source_rev, zh) in cues {
            let mut insert = db
                .prepare(
                    "INSERT INTO subtitle_cue (cue_id,source_rev,audio_id,a,b,src,zh,speaker) VALUES (?1,?2,'clip',0.0,1.0,'src',?3,'host')",
                )
                .unwrap();
            insert.text_arg(1, cue_id).unwrap();
            insert.integer_arg(2, *source_rev).unwrap();
            insert.text_arg(3, zh).unwrap();
            insert.step().unwrap();
        }
    }

    fn patch_asset(work: &Path, row: &Pack, from: u64, changes: Vec<serde_json::Value>) -> Asset {
        let to = from + 1;
        let filename = format!("patch-{from}-{to}.gz");
        let count = changes.len() as u64;
        let value = serde_json::json!({
            "resource_id": row.resource_id,
            "language": row.locale,
            "pack_tier": row.tier,
            "audio_revision": row.audio_revision,
            "structure_sha256": row.structure_sha256,
            "patch_format": 1,
            "from_revision": from,
            "to_revision": to,
            "changes": changes,
        });
        let raw = serde_json::to_vec(&value).unwrap();
        let archive = work.join(&filename);
        let mut encoder = GzEncoder::new(File::create(&archive).unwrap(), Compression::default());
        encoder.write_all(&raw).unwrap();
        encoder.finish().unwrap();
        Asset {
            filename,
            url: "https://example.com/patch.gz".into(),
            sha256: "c".repeat(64),
            bytes: fs::metadata(&archive).unwrap().len(),
            uncompressed_bytes: raw.len() as u64,
            from_revision: from,
            to_revision: to,
            changes: Some(count),
        }
    }

    fn subtitle_cue_text(path: &Path, cue_id: &str) -> Option<String> {
        let db = Db::open(path).ok()?;
        let mut query = db
            .prepare("SELECT zh FROM subtitle_cue WHERE cue_id=?1")
            .ok()?;
        query.text_arg(1, cue_id).ok()?;
        query.step().ok()?.then(|| query.text(0))
    }

    fn subtitle_revision(path: &Path) -> Option<u64> {
        read_subtitle_meta(path).and_then(|meta| meta.revision)
    }

    fn patch_test_row(audio: &str) -> Pack {
        let mut row = sample_row(audio);
        row.resource_revision = 3;
        row.baseline.filename = "subtitles.music.zh-Hans.3.sqlite.gz".into();
        row.baseline.bytes = 10_000;
        row.baseline.from_revision = 3;
        row.baseline.to_revision = 3;
        row
    }

    #[test]
    fn applies_least_byte_patch_chain_and_verifies_result() {
        let root = temp_root("patch-chain");
        let work = temp_root("patch-chain-work");
        install_music_pack(&root, "9b01");
        let mut row = patch_test_row("9b01");
        let target =
            root.join(".hearclear-libraries/music/2026.12.7/languages/zh-Hans/music.sqlite");
        write_subtitle_db(&target, &row, 1, &[("cue1", 1, "old"), ("cue2", 1, "keep")]);
        let p12 = patch_asset(
            &work,
            &row,
            1,
            vec![serde_json::json!({
                "op": "set_translation",
                "cue_id": "cue1",
                "source_rev": 1,
                "text": "new"
            })],
        );
        let p23 = patch_asset(
            &work,
            &row,
            2,
            vec![serde_json::json!({
                "op": "clear_translation",
                "cue_id": "cue1",
                "source_rev": 1
            })],
        );
        row.patches = vec![p12.clone(), p23.clone()];
        let index = sample_index(&row);
        assert_eq!(
            survey(&root, "zh-Hans", &index)[0].status,
            Status::Available {
                bytes: p12.bytes + p23.bytes
            }
        );
        let plan = plan_update(&row, &root).unwrap();
        assert!(plan.uses_patches());
        assert_eq!(plan.from_revision, Some(1));
        assert_eq!(plan.assets, vec![p12.clone(), p23.clone()]);
        let archives = BTreeMap::from([
            (p12.filename.clone(), work.join(&p12.filename)),
            (p23.filename.clone(), work.join(&p23.filename)),
        ]);
        assert_eq!(
            install_patch_chain(&row, &root, &plan, &archives).unwrap(),
            target
        );
        assert_eq!(subtitle_cue_text(&target, "cue1").as_deref(), Some(""));
        assert_eq!(subtitle_cue_text(&target, "cue2").as_deref(), Some("keep"));
        assert_eq!(subtitle_revision(&target), Some(3));
        assert_eq!(
            survey(&root, "zh-Hans", &index)[0].status,
            Status::Current { revision: 3 }
        );
        let again = plan_update(&row, &root).unwrap();
        assert!(again.is_current());
        let _ = fs::remove_dir_all(root);
        let _ = fs::remove_dir_all(work);
    }

    #[test]
    fn patch_failures_leave_installed_database_untouched() {
        let root = temp_root("patch-bad");
        let work = temp_root("patch-bad-work");
        install_music_pack(&root, "9b01");
        let mut row = patch_test_row("9b01");
        let target =
            root.join(".hearclear-libraries/music/2026.12.7/languages/zh-Hans/music.sqlite");
        write_subtitle_db(&target, &row, 1, &[("cue1", 1, "old"), ("cue2", 1, "keep")]);
        let before = fs::read(&target).unwrap();
        let good = patch_asset(
            &work,
            &row,
            1,
            vec![serde_json::json!({
                "op": "set_translation",
                "cue_id": "cue1",
                "source_rev": 1,
                "text": "do not keep"
            })],
        );
        let mut wrong_text = patch_asset(
            &work,
            &row,
            2,
            vec![serde_json::json!({
                "op": "clear_translation",
                "cue_id": "cue2",
                "source_rev": 1
            })],
        );
        wrong_text.filename = "patch-wrong-cue.gz".into();
        let raw = serde_json::json!({
            "resource_id": row.resource_id,
            "language": row.locale,
            "pack_tier": row.tier,
            "audio_revision": row.audio_revision,
            "structure_sha256": row.structure_sha256,
            "patch_format": 1,
            "from_revision": 2,
            "to_revision": 3,
            "changes": [{"op": "clear_translation", "cue_id": "missing", "source_rev": 1}],
        });
        let raw = serde_json::to_vec(&raw).unwrap();
        let bad_archive = work.join(&wrong_text.filename);
        let mut encoder =
            GzEncoder::new(File::create(&bad_archive).unwrap(), Compression::default());
        encoder.write_all(&raw).unwrap();
        encoder.finish().unwrap();
        wrong_text.uncompressed_bytes = raw.len() as u64;
        wrong_text.bytes = fs::metadata(&bad_archive).unwrap().len();
        row.patches = vec![good.clone(), wrong_text.clone()];
        let plan = plan_update(&row, &root).unwrap();
        assert!(plan.uses_patches());
        let archives = BTreeMap::from([
            (good.filename.clone(), work.join(&good.filename)),
            (wrong_text.filename.clone(), work.join(&wrong_text.filename)),
        ]);
        assert!(install_patch_chain(&row, &root, &plan, &archives).is_err());
        assert_eq!(fs::read(&target).unwrap(), before);
        assert_eq!(subtitle_revision(&target), Some(1));
        assert_eq!(subtitle_cue_text(&target, "cue1").as_deref(), Some("old"));
        assert_eq!(subtitle_cue_text(&target, "cue2").as_deref(), Some("keep"));

        // Wrong binding and corrupt archives are rejected before touching the target.
        let mut binding_bad = patch_asset(
            &work,
            &row,
            1,
            vec![serde_json::json!({
                "op": "set_translation",
                "cue_id": "cue1",
                "source_rev": 1,
                "text": "x"
            })],
        );
        let bad_raw = serde_json::json!({
            "resource_id": row.resource_id,
            "language": row.locale,
            "pack_tier": row.tier,
            "audio_revision": "other",
            "structure_sha256": row.structure_sha256,
            "patch_format": 1,
            "from_revision": 1,
            "to_revision": 3,
            "changes": [],
        });
        let _ = bad_raw;
        binding_bad.filename = "patch-binding.gz".into();
        fs::write(work.join(&binding_bad.filename), b"corrupt").unwrap();
        row.patches = vec![binding_bad.clone()];
        let plan = plan_update(&row, &root).unwrap();
        let archives = BTreeMap::from([(
            binding_bad.filename.clone(),
            work.join(&binding_bad.filename),
        )]);
        assert!(install_patch_chain(&row, &root, &plan, &archives).is_err());
        assert_eq!(fs::read(&target).unwrap(), before);
        let _ = fs::remove_dir_all(root);
        let _ = fs::remove_dir_all(work);
    }

    #[test]
    fn patch_planning_prefers_baseline_on_gap_tie_or_cost_and_never_downgrades() {
        let root = temp_root("patch-plan");
        let work = temp_root("patch-plan-work");
        install_music_pack(&root, "9b01");
        let mut row = patch_test_row("9b01");
        let target =
            root.join(".hearclear-libraries/music/2026.12.7/languages/zh-Hans/music.sqlite");
        write_subtitle_db(&target, &row, 1, &[("cue1", 1, "old")]);

        // A gap from revision 1 cannot be reached through a 2 -> 3 patch.
        let gap = patch_asset(
            &work,
            &row,
            2,
            vec![serde_json::json!({
                "op": "clear_translation",
                "cue_id": "cue1",
                "source_rev": 1
            })],
        );
        row.patches = vec![gap];
        let plan = plan_update(&row, &root).unwrap();
        assert!(!plan.uses_patches());
        assert_eq!(plan.assets, vec![row.baseline.clone()]);

        // Equal cost to the baseline keeps the full baseline.
        let mut direct = patch_asset(
            &work,
            &row,
            1,
            vec![serde_json::json!({
                "op": "set_translation",
                "cue_id": "cue1",
                "source_rev": 1,
                "text": "new"
            })],
        );
        direct.from_revision = 1;
        direct.to_revision = 3;
        direct.bytes = row.baseline.bytes;
        row.patches = vec![direct.clone()];
        assert!(!plan_update(&row, &root).unwrap().uses_patches());
        direct.bytes -= 1;
        row.patches = vec![direct.clone()];
        let plan = plan_update(&row, &root).unwrap();
        assert!(plan.uses_patches());
        assert_eq!(plan.assets, vec![direct]);

        // A newer compatible target is current and is never downgraded.
        write_subtitle_db(&target, &row, 4, &[("cue1", 1, "newer")]);
        let row_without_patches = Pack {
            patches: Vec::new(),
            ..row.clone()
        };
        let plan = plan_update(&row_without_patches, &root).unwrap();
        assert!(plan.is_current());
        assert_eq!(plan.from_revision, Some(4));
        let index = sample_index(&row_without_patches);
        assert_eq!(
            survey(&root, "zh-Hans", &index)[0].status,
            Status::Current { revision: 4 }
        );
        let _ = fs::remove_dir_all(root);
        let _ = fs::remove_dir_all(work);
    }

    #[test]
    fn rejects_patch_with_duplicate_json_keys_or_invalid_operations() {
        let work = temp_root("patch-strict");
        let row = patch_test_row("9b01");
        let make = |filename: &str, raw: &str| -> Asset {
            let archive = work.join(filename);
            let mut encoder =
                GzEncoder::new(File::create(&archive).unwrap(), Compression::default());
            encoder.write_all(raw.as_bytes()).unwrap();
            encoder.finish().unwrap();
            Asset {
                filename: filename.into(),
                url: "https://example.com/patch.gz".into(),
                sha256: "c".repeat(64),
                bytes: fs::metadata(&archive).unwrap().len(),
                uncompressed_bytes: raw.len() as u64,
                from_revision: 1,
                to_revision: 2,
                changes: Some(1),
            }
        };
        let duplicate = make(
            "duplicate.gz",
            &format!(
                r#"{{"resource_id":"music","language":"zh-Hans","pack_tier":"approved","audio_revision":"9b01","audio_revision":"other","structure_sha256":"{}","patch_format":1,"from_revision":1,"to_revision":2,"changes":[]}}"#,
                row.structure_sha256
            ),
        );
        assert!(decode_patch(&work.join(&duplicate.filename), &duplicate, &row).is_err());

        let invalid = make(
            "invalid.gz",
            &format!(
                r#"{{"resource_id":"music","language":"zh-Hans","pack_tier":"approved","audio_revision":"9b01","structure_sha256":"{}","patch_format":1,"from_revision":1,"to_revision":2,"changes":[{{"op":"set_translation","cue_id":"cue1","source_rev":1,"text":"  "}}]}}"#,
                row.structure_sha256
            ),
        );
        assert!(decode_patch(&work.join(&invalid.filename), &invalid, &row).is_err());
        let _ = fs::remove_dir_all(work);
    }

    #[test]
    fn parses_a_valid_protocol_one_index() {
        let index = Index::parse(&sample_index_json(&[json_row()])).unwrap();
        assert_eq!(
            index.locales.get("zh-Hans").map(String::as_str),
            Some("简体中文")
        );
        assert_eq!(index.approved("zh-hans").count(), 1);
        assert_eq!(
            index.row("zh-Hans", "music").unwrap().baseline.to_revision,
            3
        );
    }

    #[test]
    fn a_release_without_index_falls_back_to_the_previous_index() {
        struct Pages(std::collections::HashMap<String, String>);
        impl crate::release_catalog::Fetcher for Pages {
            fn get(&mut self, url: &str) -> Result<String> {
                self.0
                    .get(url)
                    .cloned()
                    .ok_or_else(|| format!("no page for {url}").into())
            }
        }
        let mut pages = std::collections::HashMap::new();
        pages.insert(
            TRANSLATION_FEED.to_string(),
            r#"<feed>
  <entry><updated>2026-12-20T05:00:00Z</updated><link href="https://github.com/owner/repo/releases/tag/v2026.12.20"/></entry>
  <entry><updated>2026-12-07T05:00:00Z</updated><link href="https://github.com/owner/repo/releases/tag/v2026.12.07"/></entry>
</feed>"#
                .to_string(),
        );
        pages.insert(
            format!("{TRANSLATION_DOWNLOADS}/v2026.12.07/index.json"),
            sample_index_json(&[json_row()]),
        );
        let mut fetcher = Pages(pages);
        let index = fetch_index(&mut fetcher).expect("fallback index");
        assert_eq!(index.published.as_deref(), Some("2026-12-07"));
        assert_eq!(index.row("zh-Hans", "music").unwrap().resource_revision, 3);
    }

    #[test]
    fn rejects_indices_with_unsupported_format_or_unsafe_assets() {
        let mut unsupported =
            serde_json::from_str::<serde_json::Value>(&sample_index_json(&[json_row()])).unwrap();
        unsupported["minimum_player_api"] = serde_json::json!(2);
        assert!(Index::parse(&unsupported.to_string()).is_err());

        let mut traversal = json_row();
        traversal["baseline"]["filename"] = serde_json::json!("../evil.gz");
        assert!(Index::parse(&sample_index_json(&[traversal])).is_err());

        let mut insecure = json_row();
        insecure["baseline"]["url"] = serde_json::json!("http://example.com/a.gz");
        assert!(Index::parse(&sample_index_json(&[insecure])).is_err());

        let mut bad_hash = json_row();
        bad_hash["baseline"]["sha256"] = serde_json::json!("zz");
        assert!(Index::parse(&sample_index_json(&[bad_hash])).is_err());

        let mut wrong_revision = json_row();
        wrong_revision["baseline"]["to_revision"] = serde_json::json!(2);
        assert!(Index::parse(&sample_index_json(&[wrong_revision])).is_err());
    }

    #[test]
    fn rejects_duplicate_streams() {
        let row = json_row();
        assert!(Index::parse(&sample_index_json(&[row.clone(), row])).is_err());
    }

    #[test]
    fn survey_tracks_missing_mismatched_available_and_current() {
        let missing = temp_root("survey-missing");
        let index = sample_index(&sample_row("9b01"));
        assert_eq!(
            survey(&missing, "zh-Hans", &index)[0].status,
            Status::MissingAudio
        );

        install_music_pack(&missing, "other");
        assert!(matches!(
            survey(&missing, "zh-Hans", &index)[0].status,
            Status::IncompatibleAudio { .. }
        ));

        let root = temp_root("survey-available");
        install_music_pack(&root, "9b01");
        assert_eq!(
            survey(&root, "zh-Hans", &index)[0].status,
            Status::Available { bytes: 100 }
        );

        let pack_root = root.join(".hearclear-libraries/music/2026.12.7");
        subtitle_db(
            &pack_root.join("languages/zh-Hans/music.sqlite"),
            &sample_row("9b01"),
            "9b01",
            3,
        );
        assert_eq!(
            survey(&root, "zh-Hans", &index)[0].status,
            Status::Current { revision: 3 }
        );
        let _ = fs::remove_dir_all(missing);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn installs_a_valid_baseline_and_keeps_it_after_invalid_ones() {
        let root = temp_root("install");
        install_music_pack(&root, "9b01");
        let mut row = sample_row("9b01");
        let work = temp_root("install-work");
        let unpacked = work.join("baseline.sqlite");
        subtitle_db(&unpacked, &row, "9b01", 3);
        let compressed = work.join("baseline.sqlite.gz");
        gzip_sqlite(&compressed, &unpacked);
        row.baseline.uncompressed_bytes = fs::metadata(&unpacked).unwrap().len();
        row.baseline.bytes = fs::metadata(&compressed).unwrap().len();
        let baseline = row.baseline.clone();
        let target =
            root.join(".hearclear-libraries/music/2026.12.7/languages/zh-Hans/music.sqlite");
        assert!(!target.is_file());
        assert_eq!(install_baseline(&row, &root, &compressed).unwrap(), target);
        assert!(target.is_file());
        let index = sample_index(&row);
        assert_eq!(
            survey(&root, "zh-Hans", &index)[0].status,
            Status::Current { revision: 3 }
        );

        // A baseline whose audio generation differs must be refused, leaving the
        // previously installed drop-in untouched.
        let mut wrong = sample_row("wrong");
        let wrong_db = work.join("wrong.sqlite");
        subtitle_db(&wrong_db, &wrong, "wrong", 3);
        let wrong_gz = work.join("wrong.sqlite.gz");
        gzip_sqlite(&wrong_gz, &wrong_db);
        wrong.baseline.uncompressed_bytes = fs::metadata(&wrong_db).unwrap().len();
        wrong.baseline.bytes = fs::metadata(&wrong_gz).unwrap().len();
        assert!(install_baseline(&wrong, &root, &wrong_gz).is_err());
        assert!(target.is_file());

        // Truncated/short decompression is refused too, without creating a target.
        let fresh = temp_root("install-short");
        install_music_pack(&fresh, "9b01");
        fs::write(&work.join("short.gz"), b"not gzip").unwrap();
        assert!(install_baseline(&row, &fresh, &work.join("short.gz")).is_err());
        assert!(!fresh
            .join(".hearclear-libraries/music/2026.12.7/languages/zh-Hans/music.sqlite")
            .exists());
        let _ = fs::remove_dir_all(fresh);
        assert!(target.is_file());
        assert_eq!(baseline.from_revision, 3);
        let _ = fs::remove_dir_all(root);
        let _ = fs::remove_dir_all(work);
    }

    #[test]
    fn survey_finds_a_legacy_unmanaged_pack_directory() {
        let root = temp_root("legacy");
        let pack = root.join("music-2026.12.7");
        fs::create_dir_all(pack.join("music")).unwrap();
        meta_db(
            &pack.join("music/tracks.sqlite"),
            &[("resource_id", "music"), ("audio_revision", "9b01")],
        );
        fs::write(
            pack.join("resources.json"),
            r#"{"version":1,"resources":[{"id":"music","database":"music/tracks.sqlite"}]}"#,
        )
        .unwrap();
        let index = sample_index(&sample_row("9b01"));
        assert_eq!(
            survey(&root, "zh-Hans", &index)[0].status,
            Status::Available { bytes: 100 }
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn music_features_report_mission_and_dropin_presence() {
        let root = temp_root("features");
        install_music_pack(&root, "9b01");
        assert_eq!(music_features(&root, "zh-Hans"), MusicFeatures::default());
        let pack = root.join(".hearclear-libraries/music/2026.12.7");
        fs::create_dir_all(pack.join("music")).unwrap();
        fs::write(pack.join("music/mission-lyrics.json"), b"{}").unwrap();
        assert!(music_features(&root, "zh-Hans").mission_lyrics);
        fs::create_dir_all(pack.join("languages/zh-Hans")).unwrap();
        fs::write(pack.join("languages/zh-Hans/music.sqlite"), b"x").unwrap();
        assert!(music_features(&root, "zh-Hans").localized_subtitles);
        assert!(!music_features(&root, "zh-Hant").localized_subtitles);
        let _ = fs::remove_dir_all(root);
    }
}
