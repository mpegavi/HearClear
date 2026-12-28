use crate::{
    compact::Compact,
    radio::{Channel, Cue, EngineConfig},
    sqlite::Db,
    Result,
};
use serde::{de::DeserializeOwned, Deserialize};
use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap},
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug)]
pub struct Track {
    pub id: String,
    pub duration: f64,
}

enum Postings {
    Sqlite,
    Compact(Compact),
    /// 省空间安装：只有文本层，没有指纹索引；指纹查询一律返回空。
    None,
}

pub struct Library {
    database: Db,
    subtitles: Option<Db>,
    postings: Postings,
    pub tracks: HashMap<i64, Track>,
    pub config: EngineConfig,
    pub waveform_path: Option<PathBuf>,
    pub police_metadata_path: Option<PathBuf>,
    pub spectral_path: Option<PathBuf>,
    pub police_reset_path: Option<PathBuf>,
    /// Where the story-song bank (`mission-lyrics.json`) lives, when present.
    mission_lyrics_path: Option<PathBuf>,
    references: References,
    pub reference_notice: Option<String>,
    /// Why the NPC conversation data could not be loaded, if it failed.
    pub npc_notice: Option<String>,
    pub npc_scope: HashMap<i64, std::collections::HashSet<i64>>,
    pub conversation: Option<crate::conversation_catalog::Catalog>,
    /// 会话层要用的参考索引（`stream_index`）：与 `stream_extract` 同一套
    /// 512/256 分帧，所以只能按这份索引投票，不能拿 `fp` 表的窗口指纹凑。
    stream: Option<crate::stream_index::References>,
    /// The stamp `stream-index.bin` must match: the pack database's size/mtime.
    police_aliases: bool,
    preferred_subtitle: bool,
    /// True when the selected subtitle database is for another locale, or
    /// there is none: only the original text is shown.
    subtitle_source_only: bool,
    /// Unified police packs keep several source recordings of one cue as
    /// separate `tracks` rows (`reference_sources`). Every variant votes for
    /// its representative — the smallest `n` of its `canonical_source_id`
    /// group — matching upstream `UnifiedCatalog.representative`/`_votes`.
    variant_representative: HashMap<i64, i64>,
    /// Variant groups (more than one member) keyed by their representative.
    variant_groups: HashMap<i64, Vec<i64>>,
    /// Internal reference identity (`source_asset_id`) per track row, for
    /// unified packs whose public `tracks.id` is the shared canonical source.
    reference_identities: HashMap<i64, String>,
    /// Raw `tracks.id` per row; for unified packs this is `variant:source`,
    /// the string upstream's stream index catalog stores.
    stream_identities: HashMap<i64, String>,
    /// 游戏音频身份（stream / wave / container / voice hash）到 track 行号的索引，
    /// 供游戏数据探针按身份直接找到字幕。
    #[allow(dead_code)]
    game_identity: crate::game_identity::GameIdentityIndex,
    /// 电台/音乐：10ms 量化的「唯一时长桶」→ track。游戏内获取的 entry hash 在
    /// 上游电台库里对不上任何字段时，按槽位时长兜底匹配长节目/歌曲（碰撞的桶为 None）。
    duration_buckets: HashMap<u32, Option<i64>>,
    /// 电台：游戏 entry hash → track。来自资源目录里上游格式的 `recordings.v1.json`，
    /// 或由游戏 `audio.rpf` 的录音元数据现算（见 `audio_rpf`）。
    radio_recordings: HashMap<u32, i64>,
    /// 电台录音哈希索引的来源或失败原因，写进日志。
    pub radio_recordings_notice: Option<String>,
    /// 警频：wave 跨 bank 撞号时的候选（规范代表行, 时长毫秒）。不撞号的 wave
    /// 走 game_identity 的 by_wave；只有撞号的才列在这里，用语音总时长挑唯一一条。
    police_wave_alternates: HashMap<u32, Vec<(i64, u32)>>,
    /// 每条 track 的 cue 缓存：`cues()` 原来是每次一条 SQLite 查询，而 NPC 的
    /// 附近字幕等热路径每拍（约 25 ms）对每条语音都查一次。`Library` 只在本频道
    /// 线程内使用，用 `RefCell` 就够了；写入后数据只读，不会失效。
    cues_cache: RefCell<HashMap<i64, Vec<Cue>>>,
}

/// 同 wave 的警频候选里，按时长挑唯一最接近的一条（150ms 容差；并列或超差返回 None）。
fn select_police_variant(candidates: &[(i64, u32)], duration_ms: u32) -> Option<i64> {
    if duration_ms == 0 || duration_ms == u32::MAX {
        return None;
    }
    let mut best: Option<(u32, i64)> = None;
    let mut tied = false;
    for &(track, ms) in candidates {
        if ms == 0 {
            continue;
        }
        let diff = ms.abs_diff(duration_ms);
        if diff > 150 {
            continue;
        }
        match best {
            None => {
                best = Some((diff, track));
                tied = false;
            }
            Some((best_diff, _)) if diff < best_diff => {
                best = Some((diff, track));
                tied = false;
            }
            Some((best_diff, _)) if diff == best_diff => tied = true,
            _ => {}
        }
    }
    (!tied).then(|| best.map(|(_, track)| track)).flatten()
}

enum References {
    None,
    Sqlite,
    Track(crate::compact::TrackIndex),
    /// Decoupled reader for the upstream `track-postings` files. Works with
    /// either postings backend, so a sqlite pack that ships a per-track index
    /// keeps a usable reference instead of dropping it.
    TrackPostings(crate::track_postings::TrackPostings),
}

#[derive(Deserialize)]
struct Manifest {
    version: u32,
    resources: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
struct Resource {
    #[serde(default = "enabled")]
    enabled: bool,
    #[serde(default = "landmark")]
    backend: String,
    database: PathBuf,
    subtitles: Option<SubtitlePaths>,
    config: Option<ConfigSource>,
    #[serde(default)]
    mission_lyrics: Option<PathBuf>,
    index: Option<PathBuf>,
    templates: Option<PathBuf>,
    police_metadata: Option<PathBuf>,
    #[serde(default)]
    spectral_templates: Option<PathBuf>,
    #[serde(default)]
    track_index: Option<PathBuf>,
    /// Explicit per-track posting files (upstream `track-postings`). When all
    /// three are present they are used as-is; when only the index is present
    /// the offsets/packed siblings are derived from its name, matching upstream
    /// `resource_files.py`. `track_index` above stays for the older single-path
    /// manifest shape.
    #[serde(default)]
    track_postings_index: Option<PathBuf>,
    #[serde(default)]
    track_postings_offsets: Option<PathBuf>,
    #[serde(default)]
    track_postings_packed: Option<PathBuf>,
    #[serde(default)]
    police_reset_audio: Option<PathBuf>,
    #[serde(default)]
    conversations: Option<PathBuf>,
    /// `slim` 表示只装了文本层（配合游戏内获取），缺指纹索引与音频模板是正常的。
    #[serde(default)]
    install_mode: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum SubtitlePaths {
    Single(PathBuf),
    Languages(BTreeMap<String, PathBuf>),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ConfigSource {
    Path(PathBuf),
    Inline(EngineConfig),
}

fn enabled() -> bool {
    true
}
fn landmark() -> String {
    "landmark".into()
}

pub fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let content =
        fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))?;
    serde_json::from_str(content.trim_start_matches('\u{feff}'))
        .map_err(|error| format!("{}: {error}", path.display()).into())
}

const LOCALE_FALLBACKS: &[(&str, &[&str])] = &[("zh-hant", &["zh-Hans"]), ("es-419", &["es"])];

pub(crate) fn valid_locale(value: &str) -> bool {
    let mut parts = value.split('-');
    let Some(first) = parts.next() else {
        return false;
    };
    if !(2..=3).contains(&first.len()) || !first.bytes().all(|byte| byte.is_ascii_alphabetic()) {
        return false;
    }
    let mut extra = 0;
    for part in parts {
        if extra >= 3
            || !(2..=8).contains(&part.len())
            || !part.bytes().all(|byte| byte.is_ascii_alphanumeric())
        {
            return false;
        }
        extra += 1;
    }
    true
}

pub(crate) fn locale_candidates(language: &str) -> Result<Vec<String>> {
    if !valid_locale(language) {
        return Err(format!("Invalid GameSub locale: {language:?}").into());
    }
    let mut candidates = vec![language.to_string()];
    if let Some((_, fallbacks)) = LOCALE_FALLBACKS
        .iter()
        .find(|(locale, _)| *locale == language.to_lowercase())
    {
        candidates.extend(fallbacks.iter().map(|fallback| (*fallback).to_string()));
    }
    Ok(candidates)
}

fn is_chinese_locale(language: &str) -> bool {
    valid_locale(language)
        && language
            .split('-')
            .next()
            .is_some_and(|base| base.eq_ignore_ascii_case("zh"))
}

/// Upstream `resources._source_only`: only the original text should be shown
/// when there is no subtitle database, or the installed one is another locale.
fn source_only(db: &Db, language: &str) -> bool {
    let installed = metadata(db, "language").ok().flatten();
    match installed {
        Some(tag) if !tag.is_empty() => {
            let tag = tag.to_lowercase();
            let candidates = locale_candidates(language).unwrap_or_default();
            !candidates
                .iter()
                .any(|candidate| candidate.to_lowercase() == tag)
        }
        _ => !is_chinese_locale(language),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SubtitleKind {
    DropIn,
    Locale,
    Default,
}

struct SubtitleOption {
    path: PathBuf,
    kind: SubtitleKind,
    locale: String,
    root: Option<PathBuf>,
    relative: Option<PathBuf>,
}

impl SubtitleOption {
    fn open(&self, database: &Db, rid: &str) -> Result<Db> {
        if matches!(self.kind, SubtitleKind::DropIn) {
            if let (Some(root), Some(relative)) = (&self.root, &self.relative) {
                let canonical_root = fs::canonicalize(root)?;
                let canonical_path = fs::canonicalize(&self.path)?;
                if canonical_path != canonical_root.join(relative) {
                    return Err(format!(
                        "{}: subtitle pack must not redirect through a link",
                        self.path.display()
                    )
                    .into());
                }
            }
        }
        let db = Db::open(&self.path)?;
        let expected = metadata(database, "resource_id")?;
        if expected.as_deref().is_none_or(|value| value.is_empty())
            || metadata(&db, "resource_id")?.as_deref() != expected.as_deref()
            || (matches!(self.kind, SubtitleKind::DropIn) && expected.as_deref() != Some(rid))
        {
            return Err(format!("{}: subtitle resource differs", self.path.display()).into());
        }
        let generation = metadata(database, "audio_revision")?;
        if generation.as_deref().is_none_or(|value| value.is_empty())
            || metadata(&db, "audio_revision")?.as_deref() != generation.as_deref()
        {
            return Err(format!("{}: subtitle audio revision differs", self.path.display()).into());
        }
        let locale = metadata(&db, "language")?;
        if matches!(self.kind, SubtitleKind::DropIn)
            && locale.as_deref().is_none_or(|value| !valid_locale(value))
        {
            return Err(format!(
                "{}: subtitle language missing or invalid",
                self.path.display()
            )
            .into());
        }
        if !self.locale.is_empty() {
            if let Some(locale) = locale.as_deref() {
                if !locale.is_empty() && locale.to_lowercase() != self.locale.to_lowercase() {
                    return Err(format!(
                        "{}: subtitle language differs from its installation directory or manifest",
                        self.path.display()
                    )
                    .into());
                }
            }
        }
        let schema = metadata(&db, "schema_version")?;
        let db_format = metadata(&db, "subtitle_db_format")?;
        if !matches!(schema.as_deref(), None | Some("1"))
            || !matches!(db_format.as_deref(), None | Some("1"))
        {
            return Err(format!(
                "{}: unsupported subtitle database format",
                self.path.display()
            )
            .into());
        }
        if db_format.as_deref() == Some("1") {
            db.prepare("SELECT cue_id,source_rev FROM subtitle_cue LIMIT 0")?;
        }
        if matches!(self.kind, SubtitleKind::DropIn) && !db.table_exists("subtitle_cue")? {
            return Err(format!("{}: subtitle_cue table missing", self.path.display()).into());
        }
        db.prepare("SELECT audio_id,a,b,src,zh,speaker FROM subtitle_cue LIMIT 0")?;
        if rid == "police_unified" && db.table_exists("subtitle_sources")? {
            db.prepare("SELECT canonical_source_id,source_asset_id FROM subtitle_sources LIMIT 0")?;
        }
        Ok(db)
    }
}

/// Upstream `resources._subtitle_options`: locale-matched drop-ins under
/// `languages/<locale>/<rid>.sqlite` first, then manifest locale entries, then
/// the manifest default.
fn subtitle_options(
    root: &Path,
    rid: &str,
    language: &str,
    configured: Option<&SubtitlePaths>,
) -> Result<Vec<SubtitleOption>> {
    let candidates = locale_candidates(language)?;
    let mut directories: HashMap<String, Vec<PathBuf>> = HashMap::new();
    let languages = root.join("languages");
    let usable = fs::symlink_metadata(&languages)
        .map(|meta| !meta.file_type().is_symlink() && meta.is_dir())
        .unwrap_or(false);
    if usable {
        if let Ok(entries) = fs::read_dir(&languages) {
            let mut dirs: Vec<(String, PathBuf)> = entries
                .filter_map(|entry| entry.ok())
                .filter_map(|entry| {
                    let name = entry.file_name().into_string().ok()?;
                    if !valid_locale(&name) {
                        return None;
                    }
                    let file_type = entry.file_type().ok()?;
                    if file_type.is_symlink() || !file_type.is_dir() {
                        return None;
                    }
                    Some((name, entry.path()))
                })
                .collect();
            dirs.sort_by(|a, b| a.0.cmp(&b.0));
            for (name, path) in dirs {
                directories
                    .entry(name.to_lowercase())
                    .or_default()
                    .push(path);
            }
        }
    }
    let mut configured_map: Vec<(String, PathBuf)> = Vec::new();
    let mut fallback: Option<PathBuf> = None;
    match configured {
        None => {}
        Some(SubtitlePaths::Single(path)) => {
            if !path.as_os_str().is_empty() {
                fallback = Some(path.clone());
            }
        }
        Some(SubtitlePaths::Languages(map)) => {
            for (key, path) in map {
                configured_map.push((key.clone(), path.clone()));
                if key == "default" {
                    fallback = Some(path.clone());
                }
            }
        }
    }
    let mut by_locale: HashMap<String, PathBuf> = HashMap::new();
    for (key, path) in &configured_map {
        if valid_locale(key) {
            by_locale.insert(key.to_lowercase(), path.clone());
        }
    }
    let safe_id = !rid.is_empty()
        && rid
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-');
    let mut options = Vec::new();
    for candidate in &candidates {
        let key = candidate.to_lowercase();
        if safe_id {
            if let Some(group) = directories.get(&key) {
                let mut sorted = group.clone();
                sorted.sort_by_key(|dir| {
                    dir.file_name()
                        .and_then(|name| name.to_str())
                        .is_none_or(|name| name != candidate)
                });
                for directory in sorted {
                    let pack = directory.join(format!("{rid}.sqlite"));
                    let present = fs::symlink_metadata(&pack)
                        .map(|meta| meta.is_file() || meta.file_type().is_symlink())
                        .unwrap_or(false);
                    if present {
                        let relative = pack.strip_prefix(root).ok().map(Path::to_path_buf);
                        options.push(SubtitleOption {
                            path: pack,
                            kind: SubtitleKind::DropIn,
                            locale: candidate.clone(),
                            root: Some(root.to_path_buf()),
                            relative,
                        });
                    }
                }
            }
        }
        let selected = configured_map
            .iter()
            .find(|(name, _)| name == candidate)
            .map(|(_, path)| path)
            .or_else(|| by_locale.get(&key));
        if let Some(path) = selected {
            if !path.as_os_str().is_empty() {
                options.push(SubtitleOption {
                    path: root.join(path),
                    kind: SubtitleKind::Locale,
                    locale: candidate.clone(),
                    root: None,
                    relative: None,
                });
            }
        }
    }
    if let Some(path) = fallback {
        if !path.as_os_str().is_empty() {
            options.push(SubtitleOption {
                path: root.join(path),
                kind: SubtitleKind::Default,
                locale: String::new(),
                root: None,
                relative: None,
            });
        }
    }
    Ok(options)
}

fn music_recording_hashes() -> &'static std::sync::Mutex<std::collections::HashSet<u32>> {
    static SET: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<u32>>> =
        std::sync::OnceLock::new();
    SET.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()))
}

/// 这个 entry hash 是不是音乐库登记过的录音（歌）。音乐库打开时登记。
pub fn is_music_recording_hash(hash: u32) -> bool {
    hash != 0
        && hash != u32::MAX
        && music_recording_hashes()
            .lock()
            .map(|set| set.contains(&hash))
            .unwrap_or(false)
}

fn resource_root(root: &Path, channel: Channel) -> Result<PathBuf> {
    if let Some((_, path)) = crate::database_version::managed_database(root, channel)? {
        return Ok(path);
    }
    if channel != Channel::Radio {
        // A pack may sit under its own name (`police-db/`), not only under the
        // versioned directory the manager writes. Ask the manifests.
        if let Some(pack) = crate::database_version::unmanaged_pack(root, channel)? {
            return Ok(pack);
        }
        if let Some(pack) = crate::database_version::sealed_pack(root)? {
            return Err(format!(
                "{} is still sealed: unpack it from HearClear-Setup before loading",
                pack.display()
            )
            .into());
        }
    }
    Ok(root.to_path_buf())
}

/// Check declarations and presence without opening large indexes.
pub fn resource_present(root: &Path, channel: Channel) -> Result<bool> {
    let root = resource_root(root, channel)?;
    let path = root.join("resources.json");
    if path.try_exists()? {
        let manifest: Manifest = read_json(&path)?;
        if manifest.version != 1 {
            return Err("Unsupported resource manifest".into());
        }
        let mut entries = manifest
            .resources
            .into_iter()
            .filter(|row| row["id"].as_str() == Some(channel.id()));
        if let Some(row) = entries.next() {
            let entry: Resource = serde_json::from_value(row)?;
            if entries.next().is_some() || !root.join(entry.database).is_file() {
                return Err("Missing database or duplicate resource entry".into());
            }
            return Ok(true);
        }
        return Ok(false);
    }
    Ok(channel == Channel::Radio
        && [
            "Radio_library_CHS.sqlite",
            "Radio_library_CHT.sqlite",
            "library.sqlite",
        ]
        .iter()
        .any(|name| root.join(name).is_file()))
}

impl Library {
    pub fn open(root: &Path, language: &str, channel: Channel) -> Result<Self> {
        Self::open_with_policy(root, language, channel, true)
    }

    /// L02: open a library for the realtime (player) thread. Its compact
    /// postings index is opened with the reference scan forbidden from the
    /// start, so opening never joins a background reference transpose and the
    /// thread never waits for one.
    pub fn open_player(root: &Path, language: &str, channel: Channel) -> Result<Self> {
        Self::open_with_policy(root, language, channel, false)
    }

    fn open_with_policy(
        root: &Path,
        language: &str,
        channel: Channel,
        allow_reference_scan: bool,
    ) -> Result<Self> {
        let root = resource_root(root, channel)?;
        let id = channel.id();
        let mut slim = false;
        let mut waveform_path = None;
        let mut police_metadata_path = None;
        let mut spectral_path = None;
        let mut police_reset_path = None;
        let mut conversations_path = None;
        let mut track_index_path = None;
        let mut track_postings_paths: Option<(PathBuf, PathBuf, PathBuf)> = None;
        let manifest_path = root.join("resources.json");
        let (database_path, subtitle_options, index, config, mission_lyrics_path) = if manifest_path
            .try_exists()?
        {
            let manifest: Manifest = read_json(&manifest_path)?;
            if manifest.version != 1 {
                return Err("Expected GameSub resource manifest version 1".into());
            }
            let mut resources = manifest.resources.into_iter().filter(|resource| {
                resource.get("id").and_then(serde_json::Value::as_str) == Some(id)
            });
            let entry: Resource = serde_json::from_value(
                resources
                    .next()
                    .ok_or_else(|| format!("No {id} resource in {}", manifest_path.display()))?,
            )?;
            if resources.next().is_some() || !entry.enabled {
                return Err(format!("Expected one enabled {id} resource").into());
            }
            slim = entry.install_mode.as_deref() == Some("slim");
            if channel == Channel::Police {
                waveform_path = entry.templates.map(|path| root.join(path));
                police_metadata_path = entry.police_metadata.map(|path| root.join(path));
                spectral_path = entry.spectral_templates.map(|path| root.join(path));
                police_reset_path = entry.police_reset_audio.map(|path| root.join(path));
            }
            // The conversation catalog is what carries the NPC text consensus and
            // the scoped conversation groups. Reading it only for the police
            // channel left every NPC package without a scope, so every NPC
            // candidate was dropped for having no text to agree with.
            if matches!(channel, Channel::Police | Channel::Npc) {
                conversations_path = entry.conversations.map(|path| root.join(path));
            }
            track_index_path = entry.track_index.map(|path| root.join(path));
            let explicit_index = entry.track_postings_index.map(|path| root.join(path));
            let explicit_offsets = entry.track_postings_offsets.map(|path| root.join(path));
            let explicit_packed = entry.track_postings_packed.map(|path| root.join(path));
            track_postings_paths = match (explicit_index, explicit_offsets, explicit_packed) {
                (Some(index), Some(offsets), Some(packed)) => Some((index, offsets, packed)),
                (Some(index), None, None) => {
                    let (offsets, packed) =
                        crate::track_postings::TrackPostings::sibling_paths(&index)?;
                    Some((index, offsets, packed))
                }
                (None, None, None) => None,
                _ => return Err(format!("{id} track postings paths are incomplete").into()),
            };
            let index = if slim {
                // 省空间安装没有指纹索引，清单里也不写 index。
                None
            } else {
                match entry.backend.as_str() {
                    "landmark" => None,
                    backend
                        if backend == "compact"
                            || (matches!(backend, "police_unified" | "police_target")
                                && channel == Channel::Police) =>
                    {
                        Some(root.join(entry.index.ok_or("Compact index path missing")?))
                    }
                    _ => {
                        return Err(format!("Unsupported {id} backend {}", entry.backend).into());
                    }
                }
            };
            let subtitle_options = subtitle_options(&root, id, language, entry.subtitles.as_ref())?;
            let mission_lyrics_path = if channel == Channel::Music {
                match &entry.mission_lyrics {
                    Some(path) if !path.as_os_str().is_empty() => Some(root.join(path)),
                    Some(_) => None,
                    None => [
                        "recognition/music/mission-lyrics.json",
                        "music/mission-lyrics.json",
                    ]
                    .iter()
                    .map(|name| root.join(name))
                    .find(|path| path.is_file()),
                }
            } else {
                None
            };
            let config = match entry.config {
                Some(ConfigSource::Path(path)) => read_json(&root.join(path))?,
                Some(ConfigSource::Inline(config)) => config,
                None => EngineConfig::default(),
            };
            (
                root.join(entry.database),
                subtitle_options,
                index,
                config,
                mission_lyrics_path,
            )
        } else if channel == Channel::Radio {
            let names = if language == "zh-Hant" {
                [
                    "Radio_library_CHT.sqlite",
                    "library.sqlite",
                    "Radio_library_CHS.sqlite",
                ]
            } else {
                [
                    "Radio_library_CHS.sqlite",
                    "library.sqlite",
                    "Radio_library_CHT.sqlite",
                ]
            };
            let mut database = None;
            for name in names {
                let path = root.join(name);
                if path.try_exists()? {
                    database = Some(path);
                    break;
                }
            }
            let config_path = root.join("engine.json");
            let config = if config_path.try_exists()? {
                read_json(&config_path)?
            } else {
                EngineConfig::default()
            };
            (
                database
                    .ok_or_else(|| format!("No GameSub radio database in {}", root.display()))?,
                Vec::new(),
                None,
                config,
                None,
            )
        } else {
            return Err(format!("No {id} resource in {}", root.display()).into());
        };
        config.validate()?;
        let database = Db::open(&database_path)?;
        database.prepare("PRAGMA cache_size=-131072")?.step()?;
        database.prepare("PRAGMA mmap_size=1073741824")?.step()?;
        let signature =
            metadata(&database, "fingerprint")?.ok_or("Missing fingerprint signature")?;
        let expected = [1.0, f64::from(config.rate), config.density, 512.0, 256.0];
        if signature_values(&signature)? != expected {
            return Err(
                format!("{id} fingerprint signature differs from engine configuration").into(),
            );
        }

        let mut postings = if slim {
            // 省空间安装没有指纹索引：不打开紧凑索引，也不查 sqlite 的 fp 表。
            Postings::None
        } else if let Some(path) = index {
            let compact = if allow_reference_scan {
                Compact::open(
                    &path,
                    &database_path,
                    &database,
                    &signature,
                    config.max_postings,
                )?
            } else {
                Compact::open_for_player(
                    &path,
                    &database_path,
                    &database,
                    &signature,
                    config.max_postings,
                )?
            };
            warm_index(&path);
            Postings::Compact(compact)
        } else {
            database.prepare("SELECT n,t FROM fp WHERE h=?1 LIMIT ?2")?;
            warm_file(&database_path, 256 << 20);
            Postings::Sqlite
        };
        let mut selected_subtitle = None;
        for option in &subtitle_options {
            if let Ok(db) = option.open(&database, id) {
                let only =
                    matches!(option.kind, SubtitleKind::Default) && source_only(&db, language);
                selected_subtitle = Some((db, only));
                break;
            }
        }
        let (subtitles, subtitle_source_only) = if let Some((db, only)) = selected_subtitle {
            db.prepare("SELECT a,b,src,zh,speaker FROM subtitle_cue WHERE audio_id=?1 ORDER BY a")?;
            (Some(db), only)
        } else {
            database.prepare("SELECT a,b,src,zh,speaker FROM cue WHERE n=?1 ORDER BY a")?;
            (None, source_only(&database, language))
        };

        let mut tracks = HashMap::new();
        let police_aliases = channel == Channel::Police
            && metadata(&database, "reference_identity")?.as_deref()
                == Some("police-unified-source-variants-v1");
        let track_query = if police_aliases {
            "SELECT t.n,r.canonical_source_id,t.duration,t.id FROM tracks t JOIN reference_sources r ON t.n=r.n"
        } else {
            "SELECT n,id,duration,id FROM tracks"
        };
        let mut stream_identities = HashMap::new();
        {
            let mut rows = database.prepare(track_query)?;
            while rows.step()? {
                let audio_id = rows.text(1);
                let duration = rows.real(2);
                if audio_id.is_empty() || !duration.is_finite() || duration <= 0.0 {
                    if channel == Channel::Radio {
                        return Err("Invalid track in radio database".into());
                    }
                    continue;
                }
                let track_row = rows.integer(0);
                let raw_id = rows.text(3);
                if !raw_id.is_empty() {
                    stream_identities.insert(track_row, raw_id);
                }
                tracks.insert(
                    track_row,
                    Track {
                        id: audio_id,
                        duration,
                    },
                );
            }
        }
        if tracks.is_empty() {
            return Err(format!("Empty GameSub {id} database").into());
        }
        let mut variant_representative = HashMap::new();
        let mut variant_groups = HashMap::new();
        let mut reference_identities = HashMap::new();
        if police_aliases {
            if let Ok(mut rows) =
                database.prepare("SELECT n, source_asset_id FROM reference_sources")
            {
                while rows.step()? {
                    let n = rows.integer(0);
                    let source = rows.text(1);
                    if tracks.contains_key(&n) && !source.is_empty() {
                        reference_identities.insert(n, source);
                    }
                }
            }
            let mut groups: HashMap<String, Vec<i64>> = HashMap::new();
            let mut rows =
                database.prepare("SELECT n, canonical_source_id FROM reference_sources")?;
            while rows.step()? {
                let n = rows.integer(0);
                let canonical = rows.text(1);
                if tracks.contains_key(&n) && !canonical.is_empty() {
                    groups.entry(canonical).or_default().push(n);
                }
            }
            for members in groups.values_mut() {
                members.sort_unstable();
                members.dedup();
                if members.len() > 1 {
                    let representative = members[0];
                    for &member in members.iter() {
                        variant_representative.insert(member, representative);
                    }
                    variant_groups.insert(representative, members.clone());
                }
            }
        }
        // Resolve the per-track posting trio: explicit manifest fields win,
        // otherwise derive the offsets/packed siblings from the legacy
        // `track_index` path. This decoupled reader works with either postings
        // backend, so a sqlite pack that ships a per-track index keeps a usable
        // reference instead of dropping it ("Track index ignored").
        let track_paths = match track_postings_paths {
            Some(triple) => Some(triple),
            None => match track_index_path.as_ref() {
                Some(index) => crate::track_postings::TrackPostings::sibling_paths(index)
                    .ok()
                    .map(|(offsets, packed)| (index.clone(), offsets, packed)),
                None => None,
            },
        };
        let (references, reference_notice) = if slim {
            (References::None, None)
        } else {
            match track_paths {
            Some((index, offsets, packed)) => {
                match crate::track_postings::TrackPostings::open(&index, &offsets, &packed) {
                    Ok(reader) => {
                        let mut notice = None;
                        if let Postings::Compact(compact) = &postings {
                            // Same-track row totals pin both indices to the same
                            // source; a mismatch means the pack is inconsistent
                            // and trusting the reader would confirm wrong peaks.
                            if let Some(rows) = compact.source_rows {
                                if reader.row_count() != rows {
                                    return Err(
                                        "Track postings row count disagrees with the candidate index"
                                            .into(),
                                    );
                                }
                            }
                            if let (Some(a), Some(b)) =
                                (reader.metadata_sha256(), compact.metadata_sha256.as_deref())
                            {
                                if a != b {
                                    notice = Some(
                                        "Track postings metadata hash differs from the candidate index"
                                            .into(),
                                    );
                                }
                            }
                        }
                        (References::TrackPostings(reader), notice)
                    }
                    // Fall back to the compact-bound reader when the files are a
                    // shape only it understands, so we never regress a pack the
                    // older `TrackIndex` could already serve.
                    Err(error) => match (&mut postings, track_index_path.as_ref()) {
                        (Postings::Compact(compact), Some(path)) => {
                            match crate::compact::TrackIndex::open(path, compact) {
                                Ok(reader) => (References::Track(reader), None),
                                Err(inner) => (
                                    References::None,
                                    Some(format!("Track index unavailable: {error}; {inner}")),
                                ),
                            }
                        }
                        _ => (
                            References::None,
                            Some(format!("Track postings unavailable: {error}")),
                        ),
                    },
                }
            }
            None => match &postings {
                Postings::Sqlite => (References::Sqlite, None),
                Postings::Compact(_) | Postings::None => (References::None, None),
            },
            }
        };
        if slim {
            waveform_path = None;
            spectral_path = None;
            police_reset_path = None;
        }
        let preferred_subtitle = match &subtitles {
            Some(db) if police_aliases => db.table_exists("subtitle_sources")?,
            _ => false,
        };
        let mut npc_notice = None;
        let npc_scope = match conversations_path.as_ref() {
            None => Default::default(),
            Some(path) => match load_npc_scope(path, &tracks) {
                Ok(scope) => scope,
                Err(error) => {
                    npc_notice = Some(format!("NPC conversation scope unavailable: {error}"));
                    Default::default()
                }
            },
        };
        let conversation = match conversations_path.as_ref() {
            None => None,
            Some(path) => match crate::conversation_catalog::Catalog::load(
                path,
                &tracks,
                metadata(&database, "resource_id")?.as_deref(),
                metadata(&database, "audio_revision")?.as_deref(),
            ) {
                Ok(catalog) => Some(catalog),
                Err(error) => {
                    // Without it the reply and text-consensus gates quietly
                    // stop working, so the reason has to reach the log.
                    npc_notice = Some(format!("NPC conversation catalog unavailable: {error}"));
                    None
                }
            },
        };
        // 会话索引：只读上游 `GSSTRM03`/`GSSTRM02`（`build_stream_police.py`
        // 预生成的索引，轨道 ID 通过字符串映射回本库行号，`.bindings.json`
        // 校验 resource_id/audio_revision）。上游资源包没带索引或索引不是
        // 上游格式/绑定不匹配时，这条加速通道保持关闭；本地旧格式不加载。
        let stream_path = root.join("stream-index.bin");
        let stream = if crate::stream_index::is_upstream(&stream_path) {
            let stream_resource = metadata(&database, "resource_id")?;
            let stream_revision = metadata(&database, "audio_revision")?;
            let mut stream_aliases: HashMap<&str, i64> =
                HashMap::with_capacity(tracks.len().saturating_mul(2));
            for (track_row, raw) in &stream_identities {
                if !raw.is_empty() {
                    stream_aliases.entry(raw.as_str()).or_insert(*track_row);
                }
            }
            for (track_row, source) in &reference_identities {
                if !source.is_empty() {
                    stream_aliases.entry(source.as_str()).or_insert(*track_row);
                }
            }
            for (track_row, track) in &tracks {
                if !track.id.is_empty() {
                    stream_aliases
                        .entry(track.id.as_str())
                        .or_insert(*track_row);
                }
            }
            let stream_context = crate::stream_index::UpstreamContext {
                resource_id: stream_resource.as_deref(),
                audio_revision: stream_revision.as_deref(),
                aliases: &stream_aliases,
                expected_tracks: tracks.len(),
            };
            crate::stream_index::References::open_any(&stream_path, None, Some(&stream_context))
        } else {
            None
        };
        let mut identity_rows = Vec::new();
        let mut duration_buckets: HashMap<u32, Option<i64>> = HashMap::new();
        if matches!(channel, Channel::Radio | Channel::Music) {
            if let Ok(mut rows) = database.prepare("SELECT n, duration, info FROM tracks") {
                while rows.step().unwrap_or(false) {
                    let track = rows.integer(0);
                    let info = serde_json::from_str::<serde_json::Value>(&rows.text(2)).ok();
                    // 优先用库里的时长估计；混合电台（mixed_radio）没有
                    // duration_estimate，但它带游戏里的实际时长 duration_seconds
                    // （字符串，例如 "7231.7175"），和探针读到的槽位时长同源。
                    let raw = info
                        .as_ref()
                        .and_then(|value| {
                            value
                                .get("duration_estimate")
                                .and_then(|v| v.as_f64())
                                .or_else(|| {
                                    value.get("duration_seconds").and_then(|v| {
                                        v.as_str()
                                            .and_then(|text| text.trim().parse::<f64>().ok())
                                            .or_else(|| v.as_f64())
                                    })
                                })
                        })
                        .unwrap_or((rows.real(1) - 0.04).max(0.0));
                    if (1.0..10800.0).contains(&raw) {
                        // 10ms 量化：游戏槽位读到的时长与库里的 duration_estimate 一致到 0.01s，
                        // 同桶多条的（时长完全相同）标成 None，不猜。
                        let bucket = (raw * 100.0).round() as u32;
                        duration_buckets
                            .entry(bucket)
                            .and_modify(|slot| *slot = None)
                            .or_insert(Some(track));
                    }
                }
            }
        }
        if let Ok(mut rows) = database.prepare("SELECT n, id, info FROM tracks") {
            while rows.step().unwrap_or(false) {
                identity_rows.push((rows.integer(0), rows.text(1), rows.text(2)));
            }
        }
        let mut radio_recordings = HashMap::new();
        let mut radio_recordings_notice = None;
        if channel == Channel::Radio {
            // 电台节目（新闻/广告/口播/台标/banter/播客）的 entry hash 不在 tracks.info
            // 里：先看资源目录有没有上游格式的 recordings.v1.json，没有就从游戏
            // audio.rpf 的录音（entry）元数据现算一份。
            let revision = metadata(&database, "audio_revision")?;
            let (map, notice) =
                crate::audio_rpf::resolve(&root, revision.as_deref(), &tracks, &identity_rows);
            radio_recordings = map;
            radio_recordings_notice = Some(notice);
        }
        let game_identity = crate::game_identity::GameIdentityIndex::build_with_canonical(
            identity_rows,
            &variant_representative,
        );
        if channel == Channel::Music {
            // 音乐库里每条录音都带 game_recording.hash：登记下来，电台频道遇到
            // 同一 entry 时就知道这是首歌，不会用「碰巧相同」的时长去配对节目。
            if let Ok(mut set) = music_recording_hashes().lock() {
                set.extend(game_identity.recording_hashes());
            }
        }
        // 警频统一库：wave 会跨 bank 撞号（同 wave 下多个 bank 是不同录音）。
        // 按 (wave, 规范代表行) 分组，只保留有多个不同代表的 wave，运行时用语音
        // 总时长（150ms 容差、唯一最近）来挑；不撞号的 wave 由身份索引直接命中。
        let mut police_wave_alternates: HashMap<u32, Vec<(i64, u32)>> = HashMap::new();
        if police_aliases {
            let mut wave_rows: Vec<(u32, i64, u32)> = Vec::new();
            for (&row, raw) in &stream_identities {
                let Some((_, wave)) = crate::game_identity::parse_audio_id(raw) else {
                    continue;
                };
                let rep = variant_representative.get(&row).copied().unwrap_or(row);
                let ms = tracks
                    .get(&rep)
                    .map(|track| (track.duration * 1000.0).round() as u32)
                    .unwrap_or(0);
                wave_rows.push((wave, rep, ms));
            }
            wave_rows.sort_unstable_by_key(|&(wave, rep, _)| (wave, rep));
            let mut at = 0usize;
            while at < wave_rows.len() {
                let wave = wave_rows[at].0;
                let mut group: Vec<(i64, u32)> = Vec::new();
                while at < wave_rows.len() && wave_rows[at].0 == wave {
                    let (_, rep, ms) = wave_rows[at];
                    if group.last().map(|&(known, _)| known) != Some(rep) {
                        group.push((rep, ms));
                    }
                    at += 1;
                }
                if group.len() > 1 {
                    police_wave_alternates.insert(wave, group);
                }
            }
        }
        Ok(Self {
            database,
            subtitles,
            postings,
            tracks,
            config,
            waveform_path,
            police_metadata_path,
            spectral_path,
            police_reset_path,
            mission_lyrics_path,
            references,
            reference_notice,
            npc_notice,
            npc_scope,
            stream_identities,
            conversation,
            stream,
            police_aliases,
            preferred_subtitle,
            subtitle_source_only,
            variant_representative,
            variant_groups,
            reference_identities,
            game_identity,
            duration_buckets,
            radio_recordings,
            radio_recordings_notice,
            police_wave_alternates,
            cues_cache: RefCell::new(HashMap::new()),
        })
    }

    /// 从字幕库元数据建好的游戏音频身份索引。
    #[allow(dead_code)]
    pub fn game_identity(&self) -> &crate::game_identity::GameIdentityIndex {
        &self.game_identity
    }

    /// 电台/音乐槽位 → track：先按身份哈希（entry/stream）找；对不上再看槽位时长。
    ///
    /// 上游电台库的 `tracks.info` 里没有游戏录音的 entry hash（只有音乐库的
    /// `game_recording.hash` 才有），所以游戏内获取只拿得到 entry/stream 时，
    /// 用槽位时长在「唯一时长桶」（10ms 量化，同桶多条的不猜）里兜底匹配节目/歌曲。
    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    /// 警频语音身份 → track：wave 不撞号时走身份索引；撞号（跨 bank 同 wave）时
    /// 用这段语音的总时长（毫秒）在候选里挑唯一最接近的一条（150ms 容差）。
    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    pub fn police_speech_track(
        &self,
        container: u32,
        wave: u32,
        voices: [u32; 2],
        context: u32,
        take: u32,
        duration_ms: u32,
    ) -> Option<i64> {
        if let Some(track) = self
            .game_identity
            .speech_track(container, wave, voices, context, take, false)
        {
            return Some(track);
        }
        if wave == 0 || wave == u32::MAX {
            return None;
        }
        let stream = wave & 0x1fff_ffff;
        let candidates = self
            .police_wave_alternates
            .get(&stream)
            .or_else(|| self.police_wave_alternates.get(&wave))?;
        if let [single] = candidates.as_slice() {
            return Some(single.0);
        }
        select_police_variant(candidates, duration_ms)
    }

    /// 电台/音乐槽位 → track：只认身份哈希（entry/stream），不用时长兜底。
    pub fn radio_track_by_hash(&self, entry_hash: u32, stream_hash: u32) -> Option<i64> {
        self.radio_track_by_hash_checked(entry_hash, stream_hash)
            .map(|(track, _)| track)
    }

    /// 电台/音乐槽位 → track，并说明这是不是「录音哈希」这种强身份。
    ///
    /// 强身份（录音哈希：电台库 `audio.rpf` 的 entry hash、音乐库的
    /// `game_recording.hash`）命中的就是这条录音本身，不需要再用时长兜底；弱身份
    /// （wave / stream / 名称哈希）才需要时长核对——短哈希偶尔会撞上别的曲目。
    pub fn radio_track_by_hash_checked(
        &self,
        entry_hash: u32,
        stream_hash: u32,
    ) -> Option<(i64, bool)> {
        if let Some(&track) = self.radio_recordings.get(&entry_hash) {
            return Some((track, true));
        }
        let identity = self.game_identity();
        if let Some(track) = identity.lookup_recording_hash(entry_hash) {
            return Some((track, true));
        }
        let weak = identity
            .lookup_any_u32(entry_hash)
            .or_else(|| identity.lookup_any_u32(stream_hash))
            .or_else(|| identity.lookup_any_u32(stream_hash & 0x1fff_ffff))?;
        Some((weak, false))
    }

    pub fn radio_track(&self, entry_hash: u32, stream_hash: u32, duration: f64) -> Option<i64> {
        self.radio_track_by_hash(entry_hash, stream_hash).or_else(|| {
            if !duration.is_finite() || !(1.0..10800.0).contains(&duration) {
                return None;
            }
            let bucket = (duration * 100.0).round() as u32;
            let track = self.duration_buckets.get(&bucket).copied().flatten()?;
            // 相邻桶里有另一条唯一曲目、或相邻桶本身就是撞号桶：说明这个时长
            // 附近有多条不同的录音，槽位读数的舍入误差就可能指到另一条上，不猜。
            // （参考实现在 50ms 桶上同样做了邻桶检查。）
            let neighbor_conflict = [bucket.checked_sub(1), bucket.checked_add(1)]
                .into_iter()
                .flatten()
                .any(|adjacent| match self.duration_buckets.get(&adjacent) {
                    Some(Some(other)) => *other != track,
                    Some(None) => true,
                    None => false,
                });
            (!neighbor_conflict).then_some(track)
        })
    }

    /// 电台节目（台标/口播/广告/新闻）的条目哈希在库里没有时，用播放条目对象里的
    /// 其他 32 位身份字段（sound/wave/stream/名称 hash）再试一次：条目里往往还带着
    /// 能对上的波形身份。音乐录音哈希不拿来当电台身份。
    pub fn radio_track_from_words(&self, words: &[u32]) -> Option<i64> {
        let identity = self.game_identity();
        words.iter().copied().find_map(|word| {
            if word == 0 || word == u32::MAX || is_music_recording_hash(word) {
                return None;
            }
            identity.lookup_any_u32(word)
        })
    }

    pub fn mission_lyrics_path(&self) -> Option<&Path> {
        self.mission_lyrics_path.as_deref()
    }

    fn localized_cues(&self, mut cues: Vec<Cue>) -> Vec<Cue> {
        if self.subtitle_source_only {
            for cue in &mut cues {
                cue.translation.clear();
            }
        }
        cues
    }

    pub fn stream_index(&self) -> Option<&crate::stream_index::References> {
        self.stream.as_ref()
    }

    /// 这个库是否带指纹索引（省空间安装只有文本层，返回 false）。
    pub fn fingerprint_ready(&self) -> bool {
        !matches!(self.postings, Postings::None)
    }

    /// Where the reference rows of a known recording come from.
    ///
    /// The NPC admission path needs them for every candidate, so this is worth
    /// naming in the log: `none` means the pack cannot confirm a known
    /// recording at all and every candidate is dropped as a missing reference.
    pub fn reference_source(&self) -> &'static str {
        match &self.references {
            References::None => match &self.postings {
                Postings::Compact(compact) if compact.serves_reference_rows() => {
                    "compact-transpose"
                }
                Postings::None => "none (text-only)",
                _ => "none",
            },
            References::Sqlite => "sqlite",
            References::Track(_) => "track-index",
            References::TrackPostings(_) => "track-postings",
        }
    }

    /// Forbid the on-demand full-library reference scan on this instance.
    ///
    /// K03: transposing one recording out of the forward index is a pass over
    /// the whole posting array. The player thread may not do that — it would
    /// stall the audio path — so a pack without a per-recording index simply
    /// has no reference rows there. Background workers keep the scan.
    pub fn forbid_full_reference_scan(&mut self) {
        if let Postings::Compact(compact) = &mut self.postings {
            compact.forbid_reference_scan();
        }
    }

    /// Reference hashes for one known recording. `None` means this library has no per-track index.
    pub fn reference_rows(
        &mut self,
        track: i64,
        first: i64,
        last: i64,
    ) -> Result<Option<Vec<(i32, u32)>>> {
        match &mut self.references {
            References::None => {
                // 没有随库附带的逐录音索引时，按上游的做法就地转置：紧凑索引
                // 按哈希分组存着全部源行，可以按需取出某一条录音的参考行
                // （上游 `compact_postings.py:162-196`）。没有这一步，紧凑版
                // 资源库的每个候选都会因为「没有参考行」被丢掉。
                if let Postings::Compact(compact) = &mut self.postings {
                    return match compact.reference_rows(track, first, last) {
                        Ok(rows) => Ok(Some(rows)),
                        Err(_) => Ok(None),
                    };
                }
                Ok(None)
            }
            References::Track(index) => index.rows(track, first, last).map(Some),
            References::TrackPostings(index) => {
                if track < 0 || track >= i64::from(index.track_count()) {
                    return Ok(Some(Vec::new()));
                }
                index.rows(track, first, last).map(|rows| {
                    Some(
                        rows.into_iter()
                            .map(|(hash, frame)| (frame, hash))
                            .collect::<Vec<(i32, u32)>>(),
                    )
                })
            }
            References::Sqlite => {
                let read = (|| -> Result<Vec<(i32, u32)>> {
                    let mut rows = self
                        .database
                        .prepare("SELECT t,h FROM fp WHERE n=?1 AND t>=?2 AND t<=?3 LIMIT 8001")?;
                    rows.integer_arg(1, track)?;
                    rows.integer_arg(2, first)?;
                    rows.integer_arg(3, last)?;
                    let mut found = Vec::new();
                    while rows.step()? {
                        let time = rows.integer(0);
                        let hash = rows.integer(1);
                        if !(0..=i64::from(i32::MAX)).contains(&time)
                            || !(0..=i64::from(u32::MAX)).contains(&hash)
                        {
                            return Err("Invalid reference fingerprint".into());
                        }
                        found.push((time as i32, hash as u32));
                    }
                    Ok(found)
                })();
                match read {
                    Ok(found) if found.len() <= 8000 => Ok(Some(found)),
                    Ok(_) => Ok(None),
                    Err(_) => {
                        self.references = References::None;
                        Ok(None)
                    }
                }
            }
        }
    }

    /// Tune the page cache and memory-mapped I/O at runtime.
    ///
    /// The sqlite backend is what a pack built by us uses. A music-sized
    /// postings table is 600 MB, and the 8 MB default cache turns every hash
    /// lookup into a disk seek: the whole-library sweep then costs seconds
    /// instead of milliseconds. The compact backend the upstream packer writes
    /// does not have this problem, which is why the two paths felt so
    /// different in the field logs.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn tune_storage(&mut self, cache_kib: i64, mmap_bytes: i64) -> Result<()> {
        self.database
            .prepare(&format!("PRAGMA cache_size={cache_kib}"))?
            .step()?;
        self.database
            .prepare(&format!("PRAGMA mmap_size={mmap_bytes}"))?
            .step()?;
        Ok(())
    }

    pub fn postings(&mut self, hash: u32, output: &mut Vec<(i64, i64)>) -> Result<()> {
        output.clear();
        match &mut self.postings {
            Postings::Compact(index) => index.lookup(hash, self.config.max_postings, output),
            Postings::Sqlite => {
                let mut rows = self
                    .database
                    .prepare("SELECT n,t FROM fp WHERE h=?1 LIMIT ?2")?;
                rows.integer_arg(1, i64::from(hash))?;
                rows.integer_arg(2, self.config.max_postings as i64 + 1)?;
                while rows.step()? {
                    let frame = rows.integer(1);
                    if !((0..=i64::from(u32::MAX)).contains(&frame)) {
                        return Err("Invalid radio posting frame".into());
                    }
                    output.push((rows.integer(0), frame));
                }
                if output.len() > self.config.max_postings {
                    output.clear();
                }
                Ok(())
            }
            Postings::None => Ok(()),
        }?;
        // Posting rows keep their actual internal variant id. Vote election
        // (`unified_fingerprint._votes`) happens once per window in the matcher
        // so variants of one source never pool their votes or hits.
        Ok(())
    }

    /// Only the postings that belong to `tracks` (sorted, deduplicated).
    ///
    /// Upstream `npc_startup.py` restricts a conversation lookup to that
    /// conversation's clips (`compact_postings.py:137-149`), and so does the
    /// `cap`: a hash is dropped because it is crowded *in this conversation*,
    /// not because it is crowded in the library.
    pub fn postings_scoped(
        &mut self,
        hash: u32,
        tracks: &[i64],
        output: &mut Vec<(i64, i64)>,
    ) -> Result<()> {
        output.clear();
        let cap = self.config.max_postings;
        match &mut self.postings {
            Postings::Compact(index) => index.lookup_scoped(hash, cap, tracks, output),
            Postings::None => Ok(()),
            Postings::Sqlite => {
                let mut rows = self
                    .database
                    .prepare("SELECT n,t FROM fp WHERE h=?1 LIMIT ?2")?;
                rows.integer_arg(1, i64::from(hash))?;
                rows.integer_arg(2, cap as i64 + 1)?;
                let mut kept = 0usize;
                while rows.step()? {
                    let track = rows.integer(0);
                    if tracks.binary_search(&track).is_err() {
                        continue;
                    }
                    let frame = rows.integer(1);
                    if !((0..=i64::from(u32::MAX)).contains(&frame)) {
                        return Err("Invalid radio posting frame".into());
                    }
                    kept += 1;
                    if kept > cap {
                        output.clear();
                        return Ok(());
                    }
                    output.push((track, frame));
                }
                Ok(())
            }
        }
    }

    /// The one short reply these tracks agree on, as `(track, duration, cues)`.
    ///
    /// Every candidate must carry identical text in both languages. Different
    /// text, missing text, or an empty cue list refuses the answer, and the
    /// first disagreement stops the scan before the rest are read.
    pub fn consensus(&self, ids: &[i64]) -> Result<Option<(i64, f64, Vec<Cue>)>> {
        if ids.is_empty() {
            return Ok(None);
        }
        let mut agreed: Option<(String, String)> = None;
        let mut ordered: Vec<(f64, i64, Vec<Cue>)> = Vec::with_capacity(ids.len());
        for id in ids {
            let Some(track) = self.tracks.get(id) else {
                return Ok(None);
            };
            let cues = self.cues(*id)?;
            let Some((source, translation)) = consensus_text(&cues) else {
                return Ok(None);
            };
            if !text_agrees(&mut agreed, &source, &translation) {
                return Ok(None);
            }
            ordered.push((track.duration, *id, cues));
        }
        // Upstream `Catalog.consensus` picks the median reading ordered by
        // `(duration, audio_id)` rather than the shortest one.
        ordered.sort_by(|left, right| {
            left.0
                .total_cmp(&right.0)
                .then_with(|| left.1.cmp(&right.1))
        });
        let index = ordered.len() / 2;
        let (duration, id, cues) = ordered.swap_remove(index);
        Ok(Some((id, duration, cues)))
    }

    pub fn cues(&self, track: i64) -> Result<Vec<Cue>> {
        // 缓存命中：clone 一份给调用方（调用方可能改写说话人字段，不能共享可变）。
        let cached = self.cues_cache.borrow().get(&track).cloned();
        if let Some(cues) = cached {
            return Ok(cues);
        }
        let cues = self.load_cues(track)?;
        const CUES_CACHE_MAX: usize = 256;
        let mut cache = self.cues_cache.borrow_mut();
        if cache.len() >= CUES_CACHE_MAX {
            cache.clear();
        }
        cache.insert(track, cues.clone());
        Ok(cues)
    }

    fn load_cues(&self, track: i64) -> Result<Vec<Cue>> {
        let Some(subtitles) = &self.subtitles else {
            let mut rows = self
                .database
                .prepare("SELECT a,b,src,zh,speaker FROM cue WHERE n=?1 ORDER BY a")?;
            rows.integer_arg(1, track)?;
            return Ok(self.localized_cues(read_cues(rows)?));
        };
        let read = |audio_id: &str| {
            let mut rows = subtitles.prepare(
                "SELECT a,b,src,zh,speaker FROM subtitle_cue WHERE audio_id=?1 ORDER BY a",
            )?;
            rows.text_arg(1, audio_id)?;
            Ok(self.localized_cues(read_cues(rows)?))
        };
        let audio_id = &self.tracks[&track].id;
        if self.preferred_subtitle {
            let mut rows = subtitles.prepare(
                "SELECT source_asset_id FROM subtitle_sources WHERE canonical_source_id=?1",
            )?;
            rows.text_arg(1, audio_id)?;
            if rows.step()? {
                let preferred = rows.text(0);
                if self.aliases(audio_id)?.contains(&preferred) {
                    return read(&preferred);
                }
            }
        }
        let canonical = read(audio_id)?;
        if !self.police_aliases || !canonical.is_empty() {
            return Ok(canonical);
        }
        let mut selected = Vec::new();
        for alias in self.aliases(audio_id)?.iter().skip(1) {
            let cues = read(alias)?;
            if !cues.is_empty() {
                if !selected.is_empty() && selected != cues {
                    return Ok(Vec::new());
                }
                selected = cues;
            }
        }
        Ok(selected)
    }

    pub(crate) fn subtitle_db_present(&self) -> bool {
        self.subtitles.is_some()
    }

    /// Raw subtitle rows by audio id, for mission song cue lookup. Unlike
    /// [`Self::cues`] this does not drop malformed rows; the mission bank
    /// validates them itself.
    pub(crate) fn cues_by_id(&self, audio_id: &str) -> Result<Vec<Cue>> {
        let Some(subtitles) = &self.subtitles else {
            return Ok(Vec::new());
        };
        let mut rows = subtitles
            .prepare("SELECT a,b,src,zh,speaker FROM subtitle_cue WHERE audio_id=?1 ORDER BY a")?;
        rows.text_arg(1, audio_id)?;
        let mut cues = Vec::new();
        while rows.step()? {
            cues.push(Cue {
                start: rows.real(0),
                end: rows.real(1),
                source: rows.text(2),
                translation: rows.text(3),
                speaker: rows.text(4),
            });
        }
        Ok(self.localized_cues(cues))
    }

    /// Music metadata by public track id, matching upstream `music.song_metadata`.
    pub(crate) fn song_metadata_by_id(
        &self,
        audio_id: &str,
    ) -> Result<Option<(String, String, f64)>> {
        let Some((track, duration)) = self
            .tracks
            .iter()
            .find(|(_, track)| track.id == audio_id)
            .map(|(&track, value)| (track, value.duration))
        else {
            return Ok(None);
        };
        let mut row = self
            .database
            .prepare("SELECT info FROM tracks WHERE n=?1")?;
        row.integer_arg(1, track)?;
        if !row.step()? {
            return Ok(None);
        }
        let Ok(info) = serde_json::from_str::<serde_json::Value>(&row.text(0)) else {
            return Ok(None);
        };
        let Some(categories) = info.get("categories").and_then(serde_json::Value::as_array) else {
            return Ok(None);
        };
        if !categories
            .iter()
            .any(|category| category.as_str() == Some("music"))
        {
            return Ok(None);
        }
        let Some(title) = info.get("title").and_then(serde_json::Value::as_str) else {
            return Ok(None);
        };
        if title.trim().is_empty() {
            return Ok(None);
        }
        let artist = match info.get("artist") {
            None => "",
            Some(serde_json::Value::String(artist)) => artist.as_str(),
            _ => return Ok(None),
        };
        Ok(Some((
            title.trim().to_string(),
            artist.trim().to_string(),
            duration,
        )))
    }

    pub fn track_title(&self, track: i64) -> Result<(String, String)> {
        let mut row = self
            .database
            .prepare("SELECT title,info FROM tracks WHERE n=?1")?;
        row.integer_arg(1, track)?;
        if !row.step()? {
            return Ok((String::new(), String::new()));
        }
        let info = serde_json::from_str::<serde_json::Value>(&row.text(1)).unwrap_or_default();
        let title = info["display_title"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or_else(|| info["title"].as_str())
            .map(String::from)
            .unwrap_or_else(|| row.text(0));
        let artist = info["artist"].as_str().unwrap_or_default().to_string();
        Ok((title, artist))
    }

    pub fn is_podcast(&self, track: i64) -> Result<bool> {
        let mut row = self
            .database
            .prepare("SELECT info FROM tracks WHERE n=?1")?;
        row.integer_arg(1, track)?;
        Ok(row.step()? && podcast_metadata(&row.text(0)))
    }

    /// Tracks that share one acoustic source with `track` (empty when there is
    /// no conversation catalog or no alias). Used for the NPC text-consensus gate.
    pub fn acoustic_group(&self, track: i64) -> Vec<i64> {
        match &self.conversation {
            Some(catalog) => catalog.acoustic_group(track),
            None => Vec::new(),
        }
    }

    /// The unified police pack's representative for a source recording: the
    /// smallest `n` of its `canonical_source_id` group. Returns `track` when
    /// the pack has no variant groups.
    pub fn canonical_track(&self, track: i64) -> i64 {
        self.variant_representative
            .get(&track)
            .copied()
            .unwrap_or(track)
    }

    /// Every source recording of the same unified police cue, in ascending
    /// `n` order, or empty when the cue has no variants.
    pub fn unified_variants(&self, track: i64) -> Vec<i64> {
        let canonical = self.canonical_track(track);
        self.variant_groups
            .get(&canonical)
            .cloned()
            .unwrap_or_default()
    }

    /// Internal reference identity (`source_asset_id`) of a unified variant
    /// row; empty when the pack has no such identity.
    pub fn reference_identity(&self, track: i64) -> String {
        self.reference_identities
            .get(&track)
            .cloned()
            .unwrap_or_default()
    }

    /// Catalog id used for a track in the upstream stream index (`tracks.id`
    /// in the database, e.g. `variant:source` for unified packs).
    pub fn stream_identity(&self, track: i64) -> String {
        self.stream_identities
            .get(&track)
            .cloned()
            .or_else(|| self.tracks.get(&track).map(|info| info.id.clone()))
            .unwrap_or_default()
    }

    pub fn has_variant_representatives(&self) -> bool {
        !self.variant_representative.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn inject_variant_groups(&mut self, groups: &[&[i64]]) {
        self.variant_representative.clear();
        self.variant_groups.clear();
        for members in groups {
            let Some(&representative) = members.iter().min() else {
                continue;
            };
            let mut sorted: Vec<i64> = members.to_vec();
            sorted.sort_unstable();
            for &member in &sorted {
                self.variant_representative.insert(member, representative);
            }
            self.variant_groups.insert(representative, sorted);
        }
    }

    pub fn aliases(&self, audio_id: &str) -> Result<Vec<String>> {
        let mut ids = vec![audio_id.to_string()];
        if self.police_aliases {
            let mut rows = self.database.prepare("SELECT source_asset_id FROM source_aliases WHERE canonical_source_id=?1 ORDER BY source_asset_id")?;
            rows.text_arg(1, audio_id)?;
            while rows.step()? {
                let id = rows.text(0);
                if id != audio_id {
                    ids.push(id);
                }
            }
        }
        Ok(ids)
    }

    pub fn waveform_binding(&self) -> Result<(String, String, String)> {
        let field = |key| -> Result<String> {
            metadata(&self.database, key)?
                .ok_or_else(|| format!("Missing waveform binding {key}").into())
        };
        Ok((
            field("resource_id")?,
            field("audio_revision")?,
            field("fingerprint")?,
        ))
    }
}

fn load_npc_scope(
    path: &Path,
    tracks: &HashMap<i64, Track>,
) -> Result<HashMap<i64, std::collections::HashSet<i64>>> {
    let document: serde_json::Value = read_json(path)?;
    if document["version"] != 1 {
        return Err("Unsupported NPC conversation catalog".into());
    }
    let mut by_id = HashMap::<&str, i64>::new();
    for (track, info) in tracks {
        by_id.insert(info.id.as_str(), *track);
    }
    let mut contexts = HashMap::<&str, Vec<i64>>::new();
    let clips = document["clips"]
        .as_object()
        .ok_or("NPC catalog has no clips")?;
    for (audio_id, clip) in clips {
        let acoustic = clip["acoustic_id"].as_str().unwrap_or(audio_id);
        let Some(track) = by_id
            .get(acoustic)
            .or_else(|| by_id.get(audio_id.as_str()))
            .copied()
        else {
            continue;
        };
        if let Some(context) = clip["context"].as_str() {
            contexts.entry(context).or_default().push(track);
        }
    }
    let mut scope: HashMap<i64, std::collections::HashSet<i64>> = HashMap::new();
    let topics = document["topics"]
        .as_array()
        .ok_or("NPC catalog has no topics")?;
    for topic in topics {
        let mut members = std::collections::HashSet::new();
        for slot in topic["slots"].as_array().into_iter().flatten() {
            for context in slot["contexts"].as_array().into_iter().flatten() {
                if let Some(name) = context.as_str() {
                    if let Some(tracks) = contexts.get(name) {
                        members.extend(tracks.iter().copied());
                    }
                }
            }
        }
        for track in &members {
            scope
                .entry(*track)
                .or_default()
                .extend(members.iter().copied());
        }
    }
    Ok(scope)
}

fn podcast_metadata(info: &str) -> bool {
    let info: serde_json::Value = serde_json::from_str(info).unwrap_or_default();
    info["source_kind"] == "podcast"
        || info["categories"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|name| name == "podcast")
        || info["refs"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|row| row["category"] == "podcast")
}

/// Normalized text content of one reading.
///
/// Upstream `ConversationCatalog._content` refuses a clip with no cues or with
/// any cue missing either the source or the translated text; otherwise both
/// languages' full cue text must normalize to the same alphanumeric lowercase
/// key across every candidate.
/// Unicode case folding for the subset Python's `str.casefold` changes beyond
/// lowercase (sharp s and final sigma; compatibility forms are handled by NFKC).
trait CaseFold {
    fn to_casefold(self) -> std::vec::IntoIter<char>;
}

impl CaseFold for char {
    fn to_casefold(self) -> std::vec::IntoIter<char> {
        match self {
            '\u{00df}' | '\u{1e9e}' => vec!['s', 's'].into_iter(),
            '\u{03c2}' => vec!['\u{03c3}'].into_iter(),
            other => other.to_lowercase().collect::<Vec<_>>().into_iter(),
        }
    }
}

fn consensus_text(cues: &[Cue]) -> Option<(String, String)> {
    if cues.is_empty() {
        return None;
    }
    if cues
        .iter()
        .any(|cue| cue.source.trim().is_empty() || cue.translation.trim().is_empty())
    {
        return None;
    }
    let text_key = |text: &str| -> String {
        use unicode_normalization::UnicodeNormalization;
        text.nfkc()
            .filter(|character| character.is_alphanumeric())
            .flat_map(char::to_casefold)
            .collect()
    };
    let source = cues
        .iter()
        .map(|cue| cue.source.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    let translation = cues
        .iter()
        .map(|cue| cue.translation.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    Some((text_key(&source), text_key(&translation)))
}

/// Whether this reading still agrees with the first one.
///
/// An all-empty reading is not an answer, and any difference refuses it. The
/// first reading becomes the reference.
fn text_agrees(agreed: &mut Option<(String, String)>, source: &str, translation: &str) -> bool {
    if source.is_empty() && translation.is_empty() {
        return false;
    }
    match agreed {
        Some((known_source, known_translation)) => {
            known_source == source && known_translation == translation
        }
        None => {
            *agreed = Some((source.to_string(), translation.to_string()));
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{consensus_text, podcast_metadata, resource_present, text_agrees, Library};
    use crate::radio::Channel;
    use std::fs;
    use std::path::{Path, PathBuf};

    fn scratch(tag: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("hearclear-res-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn resource_manifest(root: &Path, version: u32) {
        fs::write(
            root.join("resources.json"),
            format!("{{\"version\":{version},\"resources\":[]}}"),
        )
        .unwrap();
    }

    #[test]
    fn a_missing_manifest_reports_absent_instead_of_failing() {
        let root = scratch("absent");
        assert!(!resource_present(&root, Channel::Npc).unwrap());
        // 电台有旧式裸库也认。
        fs::write(root.join("library.sqlite"), b"x").unwrap();
        assert!(resource_present(&root, Channel::Radio).unwrap());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn an_unknown_manifest_version_is_rejected() {
        let root = scratch("version");
        resource_manifest(&root, 2);
        let error = resource_present(&root, Channel::Npc)
            .unwrap_err()
            .to_string();
        assert!(error.contains("Unsupported resource manifest"), "{error}");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_reply_needs_one_agreed_nonempty_text() {
        let cue = |source: &str, translation: &str| crate::radio::Cue {
            start: 0.0,
            end: 1.0,
            source: source.into(),
            translation: translation.into(),
            speaker: String::new(),
        };
        assert_eq!(
            consensus_text(&[cue("Hello, world!", "你好，世界！")]),
            Some(("helloworld".into(), "你好世界".into()))
        );
        // I09: NFKC compatibility forms and full case folding match upstream
        // `text_key` (fullwidth letters, sharp s, ligatures).
        assert_eq!(
            consensus_text(&[cue("Ｓｔｒａße ﬁle", "STRASSE FILE")]),
            Some(("strassefile".into(), "strassefile".into()))
        );
        // Every cue must carry both languages and at least one cue must exist.
        assert_eq!(consensus_text(&[]), None);
        assert_eq!(consensus_text(&[cue("", "ok")]), None);
        assert_eq!(consensus_text(&[cue("hello", " ")]), None);
        assert_eq!(
            consensus_text(&[cue("One", "一"), cue("two", "二")]),
            Some(("onetwo".into(), "一二".into()))
        );
        let mut agreed = None;
        assert!(text_agrees(&mut agreed, "好的", "ok"));
        assert!(text_agrees(&mut agreed, "好的", "ok"));
        let mut differing = agreed.clone();
        assert!(!text_agrees(&mut differing, "走吧", "ok"));
        assert!(!text_agrees(&mut differing, "好的", "let's go"));
        let mut silent = None;
        assert!(!text_agrees(&mut silent, "", ""));
    }

    #[test]
    fn police_wave_collisions_are_picked_by_duration() {
        let candidates = [(10, 2_000), (20, 3_000), (30, 5_000)];
        assert_eq!(super::select_police_variant(&candidates, 3_050), Some(20));
        assert_eq!(super::select_police_variant(&candidates, 3_150), Some(20));
        // 超过 150ms 容差、时长为 0 或并列都不猜。
        assert_eq!(super::select_police_variant(&candidates, 3_151), None);
        assert_eq!(super::select_police_variant(&candidates, 0), None);
        assert_eq!(
            super::select_police_variant(&[(10, 1_000), (20, 1_000)], 1_000),
            None
        );
    }

    #[test]
    fn radio_track_falls_back_to_unique_duration_bucket() {
        let dir = scratch("duration");
        let config = crate::radio::EngineConfig::default();
        let (_, recordings, _) = crate::builder::synthesize(5, 1.5, config.rate);
        crate::builder::build_resource(&dir, Channel::Radio, &config, &recordings).unwrap();
        // 0: 350.20s（唯一长节目，只带 duration_seconds）；1、2: 都是 47.41s（碰撞）；
        // 3: 10.06s（短广告，唯一）；4: 7231.72s（超过 2 小时的混合电台，只有 duration_seconds）。
        let db = crate::sqlite::Db::create(&dir.join("library.sqlite")).unwrap();
        for (track, duration, estimate, wave) in [
            (0, 350.25, "\"duration_seconds\":\"350.2034\"".to_string(), None),
            (1, 47.45, "\"duration_estimate\":47.41".to_string(), None),
            (2, 47.43, "\"duration_estimate\":47.41".to_string(), Some("11223344")),
            (3, 10.10, "\"duration_estimate\":10.06".to_string(), None),
            (4, 7231.7535, "\"duration_seconds\":\"7231.7175\"".to_string(), None),
        ] {
            let info = match wave {
                Some(wave) => format!(
                    "{{{estimate},\"wave_references\":[{{\"wave_hash\":\"{wave}\"}}]}}"
                ),
                None => format!("{{{estimate}}}"),
            };
            let mut row = db.prepare("UPDATE tracks SET duration=?1, info=?2 WHERE n=?3").unwrap();
            row.real_arg(1, duration).unwrap();
            row.text_arg(2, &info).unwrap();
            row.integer_arg(3, track).unwrap();
            row.step().unwrap();
        }
        drop(db);
        let library = Library::open(&dir, "zh-Hans", Channel::Radio).unwrap();
        // 哈希对不上时按时长兜底：唯一的长节目、短广告都能找到；没有
        // duration_estimate 的混合电台用游戏实际时长 duration_seconds。
        assert_eq!(library.radio_track(0xdead_beef, 0x1234, 350.20), Some(0));
        assert_eq!(library.radio_track(0xdead_beef, 0x1234, 10.06), Some(3));
        assert_eq!(library.radio_track(0xdead_beef, 0x1234, 7231.72), Some(4));
        // 同桶多条的时长不猜。
        assert_eq!(library.radio_track(0xdead_beef, 0x1234, 47.41), None);
        // 库里没有的时长当然不匹配。
        assert_eq!(library.radio_track(0xdead_beef, 0x1234, 22.45), None);
        // 条目对象里带的波形身份字段也能认出同一档节目（跳过空值）。
        assert_eq!(
            library.radio_track_from_words(&[0, u32::MAX, 0x1122_3344]),
            Some(2)
        );
        assert_eq!(library.radio_track_from_words(&[0xdead_beef]), None);
    }

    #[test]
    fn radio_recordings_json_maps_entry_hashes_to_tracks() {
        let dir = scratch("recordings-json");
        let config = crate::radio::EngineConfig::default();
        let (_, recordings, _) = crate::builder::synthesize(3, 1.5, config.rate);
        crate::builder::build_resource(&dir, Channel::Radio, &config, &recordings).unwrap();
        let (audio_id, duration) = {
            let db = crate::sqlite::Db::create(&dir.join("library.sqlite")).unwrap();
            let mut rows = db
                .prepare("SELECT id, duration FROM tracks WHERE n=1")
                .unwrap();
            assert!(rows.step().unwrap());
            (rows.text(0), rows.real(1))
        };
        let duration_ms = (duration * 1000.0).round() as i64 - 30;
        let document = serde_json::json!({
            "audio_revision": "1",
            "recordings": [{
                "entry_hash": 0x1234_5678u32,
                "duration_ms": duration_ms,
                "audio_id": audio_id,
            }]
        });
        fs::write(dir.join("recordings.v1.json"), document.to_string()).unwrap();
        let library = Library::open(&dir, "zh-Hans", Channel::Radio).unwrap();
        let notice = library.radio_recordings_notice.clone().unwrap_or_default();
        assert!(notice.contains("recordings.v1.json"), "{notice}");
        // 游戏读到的 entry hash 直接落到这份索引里的 track；其它哈希照旧回落。
        assert_eq!(library.radio_track_by_hash(0x1234_5678, 0), Some(1));
        assert_eq!(library.radio_track_by_hash(0xdead_beef, 0), None);
        // 版本对不上的表整张不用。
        let wrong = serde_json::json!({
            "audio_revision": "2",
            "recordings": [{
                "entry_hash": 0x1234_5678u32,
                "duration_ms": duration_ms,
                "audio_id": "audio_missing",
            }]
        });
        fs::write(dir.join("recordings.v1.json"), wrong.to_string()).unwrap();
        let library = Library::open(&dir, "zh-Hans", Channel::Radio).unwrap();
        assert_eq!(library.radio_track_by_hash(0x1234_5678, 0), None);
    }

    #[test]
    fn a_slim_install_opens_without_fingerprint_index() {
        let dir = scratch("slim");
        let config = crate::radio::EngineConfig::default();
        let (_, recordings, _) = crate::builder::synthesize(3, 1.5, config.rate);
        crate::builder::build_resource(&dir, Channel::Radio, &config, &recordings).unwrap();
        let manifest = serde_json::json!({
            "version": 1,
            "resources": [{
                "id": "radio",
                "backend": "compact",
                "database": "library.sqlite",
                "install_mode": "slim"
            }]
        });
        fs::write(dir.join("resources.json"), manifest.to_string()).unwrap();
        let mut library = Library::open(&dir, "zh-Hans", Channel::Radio).unwrap();
        assert!(!library.fingerprint_ready());
        let mut out = Vec::new();
        library.postings(123, &mut out).unwrap();
        assert!(out.is_empty());
        // 文本层（身份 + 台词）照常可用：游戏内获取靠它把 audio_id 对上台词。
        assert!(!library.tracks.is_empty());

        // 完整安装缺了索引仍然要报错，不能悄悄退化成无声的文本模式。
        let full = serde_json::json!({
            "version": 1,
            "resources": [{
                "id": "radio",
                "backend": "compact",
                "database": "library.sqlite",
                "index": "missing.postings.index.json"
            }]
        });
        fs::write(dir.join("resources.json"), full.to_string()).unwrap();
        assert!(Library::open(&dir, "zh-Hans", Channel::Radio).is_err());
    }

    #[test]
    fn podcasts_use_explicit_track_metadata() {
        assert!(podcast_metadata(r#"{"categories":["speech","podcast"]}"#));
        assert!(podcast_metadata(r#"{"refs":[{"category":"podcast"}]}"#));
        assert!(podcast_metadata(r#"{"source_kind":"podcast"}"#));
        assert!(!podcast_metadata(
            r#"{"title":"Podcast Hour","categories":["talk"]}"#
        ));
        assert!(!podcast_metadata(""));
    }

    #[test]
    fn unified_pack_keeps_variant_rows_independent_for_election() {
        let dir = scratch("unified");
        let config = crate::radio::EngineConfig::default();
        let (_, recordings, _) = crate::builder::synthesize(3, 1.5, config.rate);
        crate::builder::build_resource(&dir, Channel::Police, &config, &recordings).unwrap();
        let db = crate::sqlite::Db::create(&dir.join("library.sqlite")).unwrap();
        for sql in [
            "CREATE TABLE reference_sources (n INTEGER PRIMARY KEY, canonical_source_id TEXT NOT NULL, source_asset_id TEXT NOT NULL)",
            "INSERT INTO reference_sources VALUES (0,'cue-a','asset-0')",
            "INSERT INTO reference_sources VALUES (1,'cue-a','asset-1')",
            "INSERT INTO reference_sources VALUES (2,'cue-b','asset-2')",
            "INSERT INTO meta (key,value) VALUES ('reference_identity','police-unified-source-variants-v1')",
        ] {
            db.prepare(sql).unwrap().step().unwrap();
        }
        drop(db);
        let mut library = Library::open(&dir, "zh-Hans", Channel::Police).unwrap();
        assert_eq!(library.canonical_track(0), 0);
        assert_eq!(library.canonical_track(1), 0);
        assert_eq!(library.canonical_track(2), 2);
        assert_eq!(library.unified_variants(0), vec![0, 1]);
        assert_eq!(library.unified_variants(1), vec![0, 1]);
        assert!(library.unified_variants(2).is_empty());
        // The public id on both variants is the shared canonical source id.
        assert_eq!(library.tracks[&0].id, "cue-a");
        assert_eq!(library.tracks[&1].id, "cue-a");
        // Posting rows keep the actual internal variant; pooling would double
        // count two recordings of the same source and is done by election in
        // the matcher instead.
        let rows = library
            .reference_rows(1, 0, i64::MAX)
            .unwrap()
            .expect("the variant has reference rows");
        let hashes: std::collections::BTreeSet<u32> = rows.iter().map(|&(_, hash)| hash).collect();
        let mut saw_variant = false;
        let mut postings = Vec::new();
        for hash in hashes {
            library.postings(hash, &mut postings).unwrap();
            saw_variant |= postings.iter().any(|&(track, _)| track == 1);
            assert!(postings
                .iter()
                .all(|&(track, _)| track == 0 || track == 1 || track == 2));
        }
        assert!(saw_variant, "the variant row must keep its own postings");
        let _ = fs::remove_dir_all(dir);
    }
}

fn read_cues(mut rows: crate::sqlite::Statement<'_>) -> Result<Vec<Cue>> {
    let mut cues = Vec::new();
    while rows.step()? {
        let start = rows.real(0);
        let end = rows.real(1);
        if start >= 0.0 && end.is_finite() && end > start {
            cues.push(Cue {
                start,
                end,
                source: rows.text(2),
                translation: rows.text(3),
                speaker: rows.text(4),
            });
        }
    }
    Ok(cues)
}

pub fn metadata(db: &Db, key: &str) -> Result<Option<String>> {
    let mut row = db.prepare("SELECT value FROM meta WHERE key=?1")?;
    row.text_arg(1, key)?;
    Ok(row.step()?.then(|| row.text(0)))
}

pub fn signature_values(signature: &str) -> Result<[f64; 5]> {
    Ok(serde_json::from_str(signature)?)
}

/// Pull the postings files into the page cache on a background thread.
///
/// The index is memory mapped, but its pages still have to come off the disk
/// the first time they are touched. That first touch is the whole-library
/// sweep of a fresh session, which is why the field logs show a one-second
/// query right after start-up and small ones afterwards. Reading the index
/// files while the player is still loading moves that cost off the beat.
fn warm_index(path: &Path) {
    let directory = if path.is_dir() {
        Some(path.to_path_buf())
    } else {
        path.parent().map(Path::to_path_buf)
    };
    let Some(directory) = directory else { return };
    let Ok(entries) = std::fs::read_dir(&directory) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.ends_with(".npy") {
            warm_file(&entry.path(), u64::MAX);
        }
    }
}

/// Read a file into the page cache without keeping it around.
fn warm_file(path: &Path, limit: u64) {
    use std::io::Read;
    let path = path.to_path_buf();
    std::thread::Builder::new()
        .name("HearClear index warm".into())
        .spawn(move || {
            let Ok(mut file) = std::fs::File::open(&path) else {
                return;
            };
            let mut buffer = vec![0u8; 1 << 20];
            let mut read = 0u64;
            while read < limit {
                match file.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(count) => read += count as u64,
                }
            }
        })
        .ok();
}

#[cfg(test)]
mod compact_pack {
    use super::Library;
    use crate::radio::Channel;
    use crate::sqlite::Db;
    use sha2::{Digest, Sha256};
    use std::collections::BTreeMap;
    use std::fs;
    use std::io::Write;
    use std::path::Path;

    fn write_npy(path: &Path, values: &[u32], width: usize) {
        let header = format!(
            "{{'descr': '<u{width}', 'fortran_order': False, 'shape': ({},), }}",
            values.len()
        );
        let mut text = header.into_bytes();
        text.push(b'\n');
        let mut file = fs::File::create(path).unwrap();
        file.write_all(b"\x93NUMPY").unwrap();
        file.write_all(&[1, 0]).unwrap();
        file.write_all(&(text.len() as u16).to_le_bytes()).unwrap();
        file.write_all(&text).unwrap();
        for value in values {
            let bytes = value.to_le_bytes();
            file.write_all(&bytes[..width]).unwrap();
        }
    }

    /// 紧凑版资源库没有随库附带的逐录音索引时，参考行必须还能取到。
    ///
    /// 上游把已知录音的参考行从紧凑索引里就地转置出来
    /// （`compact_postings.py:162-196`）。没有这一步，紧凑包的每个候选都会
    /// 以「缺参考」被丢掉——路人于是完全不出字幕，而日志只说「没有参考」。
    #[test]
    fn a_compact_only_pack_still_serves_reference_rows() {
        let dir =
            std::env::temp_dir().join(format!("hearclear-compact-pack-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let config = crate::radio::EngineConfig::default();
        let (_, recordings, _) = crate::builder::synthesize(3, 1.5, config.rate);
        crate::builder::build_resource(&dir, Channel::Radio, &config, &recordings).unwrap();

        // 把 `fp` 表按上游紧凑打包器的口径重排成「按哈希分组」的正向索引。
        let db = Db::open(&dir.join("library.sqlite")).unwrap();
        let mut rows = db.prepare("SELECT h,n,t FROM fp").unwrap();
        let mut per_hash: BTreeMap<u32, Vec<(i64, i32)>> = BTreeMap::new();
        let mut per_track: BTreeMap<i64, usize> = BTreeMap::new();
        while rows.step().unwrap() {
            let hash = rows.integer(0) as u32;
            let track = rows.integer(1);
            let frame = rows.integer(2) as i32;
            per_hash.entry(hash).or_default().push((track, frame));
            *per_track.entry(track).or_default() += 1;
        }
        drop(rows);
        drop(db);
        assert!(!per_hash.is_empty(), "the fixture has no fingerprints");

        const FRAME_BITS: u32 = 16;
        let mut counts = vec![0u32; crate::compact::HASHES];
        let mut offsets = vec![0u64; crate::compact::HASHES + 1];
        let mut packed = Vec::new();
        for (hash, entries) in &per_hash {
            counts[*hash as usize] = entries.len() as u32;
            let mut sorted = entries.clone();
            sorted.sort_unstable();
            for (track, frame) in sorted {
                packed.push(((track as u32) << FRAME_BITS) | (frame as u32));
            }
        }
        for hash in 0..crate::compact::HASHES {
            offsets[hash + 1] = offsets[hash] + u64::from(counts[hash]);
        }
        write_npy(&dir.join("compact.counts.npy"), &counts, 4);
        write_npy(
            &dir.join("compact.offsets.npy"),
            &offsets
                .iter()
                .map(|value| *value as u32)
                .collect::<Vec<u32>>(),
            4,
        );
        write_npy(&dir.join("compact.packed.npy"), &packed, 4);

        let database_path = dir.join("library.sqlite");
        let digest = {
            use std::io::Read;
            let mut file = fs::File::open(&database_path).unwrap();
            let mut hasher = Sha256::new();
            let mut buffer = Vec::new();
            file.read_to_end(&mut buffer).unwrap();
            hasher.update(&buffer);
            format!("{:x}", hasher.finalize())
        };
        let signature = format!(
            "[{},{},{},{},{}]",
            1.0, config.rate, config.density, 512.0, 256.0
        );
        let index = serde_json::json!({
            "binding": "metadata_sha256",
            "metadata_bytes": fs::metadata(&database_path).unwrap().len(),
            "metadata_sha256": digest,
            "signature": signature,
            "cap": config.max_postings,
            "storage": "packed32",
            "frame_bits": FRAME_BITS,
            "full_postings": true,
            "source_rows": packed.len(),
        });
        fs::write(
            dir.join("compact.index.json"),
            format!("{}\n", serde_json::to_string_pretty(&index).unwrap()),
        )
        .unwrap();
        let manifest = serde_json::json!({
            "version": 1,
            "resources": [{
                "id": "radio",
                "backend": "compact",
                "database": "library.sqlite",
                "index": "compact.index.json",
            }]
        });
        fs::write(
            dir.join("resources.json"),
            format!("{}\n", serde_json::to_string_pretty(&manifest).unwrap()),
        )
        .unwrap();

        let mut library = Library::open(&dir, "zh-Hans", Channel::Radio).expect("the pack opens");
        assert_eq!(library.reference_source(), "compact-transpose");
        for (track, expected) in &per_track {
            let rows = library
                .reference_rows(*track, 0, 100_000)
                .expect("rows for a track")
                .expect("the compact index answers");
            assert_eq!(
                rows.len(),
                *expected,
                "track {track} lost rows on the way through the compact index"
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }

    /// K04：安装好的 NPC 包带上逐录音索引以后，打开就必须真的走它：
    /// `reference_source()` 是 `track-postings`，参考行来自逐录音索引，
    /// 安装自检也放行。没有它，路人候选只能靠主线程整库转置来确认（K03
    /// 已经禁止主线程做这件事）。
    #[test]
    fn k04_an_installed_npc_pack_uses_its_track_postings_index() {
        let dir = std::env::temp_dir().join(format!(
            "hearclear-npc-track-postings-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let config = crate::radio::EngineConfig::default();
        let (_, recordings, _) = crate::builder::synthesize(3, 1.5, config.rate);
        crate::builder::build_resource(&dir, Channel::Npc, &config, &recordings).unwrap();

        // 与打包器一致：把 `fp` 表按哈希分组成正向紧凑索引，同时按录音
        // 分组写出逐录音索引三件套（`npc/track-postings.*`）。
        let db = Db::open(&dir.join("library.sqlite")).unwrap();
        let mut rows = db.prepare("SELECT h,n,t FROM fp").unwrap();
        let mut per_hash: BTreeMap<u32, Vec<(i64, i32)>> = BTreeMap::new();
        let mut per_track: BTreeMap<i64, Vec<(i32, u32)>> = BTreeMap::new();
        while rows.step().unwrap() {
            let hash = rows.integer(0) as u32;
            let track = rows.integer(1);
            let frame = rows.integer(2) as i32;
            per_hash.entry(hash).or_default().push((track, frame));
            per_track.entry(track).or_default().push((frame, hash));
        }
        drop(rows);
        drop(db);
        assert!(!per_hash.is_empty(), "the fixture has no fingerprints");

        const FRAME_BITS: u32 = 16;
        let mut counts = vec![0u32; crate::compact::HASHES];
        let mut offsets = vec![0u64; crate::compact::HASHES + 1];
        let mut packed = Vec::new();
        for (hash, entries) in &per_hash {
            counts[*hash as usize] = entries.len() as u32;
            let mut sorted = entries.clone();
            sorted.sort_unstable();
            for (track, frame) in sorted {
                packed.push(((track as u32) << FRAME_BITS) | (frame as u32));
            }
        }
        for hash in 0..crate::compact::HASHES {
            offsets[hash + 1] = offsets[hash] + u64::from(counts[hash]);
        }
        write_npy(&dir.join("compact.counts.npy"), &counts, 4);
        write_npy(
            &dir.join("compact.offsets.npy"),
            &offsets
                .iter()
                .map(|value| *value as u32)
                .collect::<Vec<u32>>(),
            4,
        );
        write_npy(&dir.join("compact.packed.npy"), &packed, 4);

        // 逐录音索引：每条录音的行按 (frame, hash) 升序，打包成
        // `(frame << 20) | hash`。
        let slots = per_track.keys().copied().max().unwrap_or(-1) + 1;
        let mut track_packed = Vec::new();
        let mut track_offsets = vec![0u32];
        for track in 0..slots {
            let mut entries = per_track.get(&track).cloned().unwrap_or_default();
            entries.sort_unstable();
            for (frame, hash) in entries {
                track_packed.push(((frame as u32) << 20) | hash);
            }
            track_offsets.push(track_packed.len() as u32);
        }
        let npc_dir = dir.join("npc");
        fs::create_dir_all(&npc_dir).unwrap();
        write_npy(
            &npc_dir.join("track-postings.offsets.npy"),
            &track_offsets,
            4,
        );
        write_npy(&npc_dir.join("track-postings.packed.npy"), &track_packed, 4);
        fs::write(
            npc_dir.join("track-postings.index.json"),
            format!(
                "{{\"version\":1,\"rows\":{},\"track_slots\":{},\"maximum_frame\":651}}",
                track_packed.len(),
                slots
            ),
        )
        .unwrap();

        let database_path = dir.join("library.sqlite");
        let digest = {
            use std::io::Read;
            let mut file = fs::File::open(&database_path).unwrap();
            let mut hasher = Sha256::new();
            let mut buffer = Vec::new();
            file.read_to_end(&mut buffer).unwrap();
            hasher.update(&buffer);
            format!("{:x}", hasher.finalize())
        };
        let signature = format!(
            "[{},{},{},{},{}]",
            1.0, config.rate, config.density, 512.0, 256.0
        );
        let index = serde_json::json!({
            "binding": "metadata_sha256",
            "metadata_bytes": fs::metadata(&database_path).unwrap().len(),
            "metadata_sha256": digest,
            "signature": signature,
            "cap": config.max_postings,
            "storage": "packed32",
            "frame_bits": FRAME_BITS,
            "full_postings": true,
            "source_rows": packed.len(),
        });
        fs::write(
            dir.join("compact.index.json"),
            format!("{}\n", serde_json::to_string_pretty(&index).unwrap()),
        )
        .unwrap();
        let manifest = serde_json::json!({
            "version": 1,
            "resources": [{
                "id": "npc",
                "backend": "compact",
                "database": "library.sqlite",
                "index": "compact.index.json",
                "track_index": "npc/track-postings.index.json",
            }]
        });
        fs::write(
            dir.join("resources.json"),
            format!("{}\n", serde_json::to_string_pretty(&manifest).unwrap()),
        )
        .unwrap();

        let mut library = Library::open(&dir, "zh-Hans", Channel::Npc).expect("the pack opens");
        assert_eq!(
            library.reference_source(),
            "track-postings",
            "the installed NPC pack must actually use the per-recording index"
        );
        for (track, expected) in &per_track {
            let rows = library
                .reference_rows(*track, 0, 100_000)
                .expect("rows for a track")
                .expect("the per-recording index answers");
            assert_eq!(rows.len(), expected.len(), "track {track}");
        }
        crate::radio::Radio::validate_installed(&dir, "zh-Hans", Channel::Npc)
            .expect("the NPC pack passes the install self-check");
        let _ = fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod upstream_probe {
    use super::{Channel, Library, References};
    use std::path::PathBuf;

    /// Reads an upstream police package staged on disk.
    ///
    /// The upstream package ships a per-track forward index next to the
    /// candidate postings. This probe proves the reader takes it, because the
    /// reference confirmation is the one gate the upstream package can satisfy
    /// and ours cannot.
    ///
    /// Point `HEARCLEAR_UPSTREAM_POLICE` at the package root to run it.
    #[test]
    fn an_upstream_police_pack_exposes_its_track_index() {
        let Ok(root) = std::env::var("HEARCLEAR_UPSTREAM_POLICE") else {
            return;
        };
        let root = PathBuf::from(root);
        let mut library =
            Library::open(&root, "zh-Hans", Channel::Police).expect("the upstream pack opens");
        println!("reference notice: {:?}", library.reference_notice);
        assert!(
            matches!(
                library.references,
                References::Track(_) | References::TrackPostings(_)
            ),
            "the per-track index did not open: {:?}",
            library.reference_notice
        );
        let mut rows = 0usize;
        for track in 0..64 {
            let found = library
                .reference_rows(track, 0, 4096)
                .expect("rows for a track")
                .expect("the track index answers");
            rows += found.len();
        }
        println!("rows in the first 64 tracks: {rows}");
        assert!(rows > 0, "the per-track index returned nothing");
    }
}

#[cfg(test)]
/// 上游包的兼容性检验（env 门控：`HEARCLEAR_UPSTREAM_POLICE` 指向包根目录）。
///
/// 上游包里**没有原始音频**（只有 DCT/谱压缩参考与倒排表），所以「把现场
/// 声音喂进去」这条路在上游包里没法复现。但上游的按轨索引里存的是**原始
/// 音频的哈希**——拿它当查询、用我们自己的倒排计票去投票，正确的录音必须
/// 排第一。这是对「上游包和我们的索引口径同源」的正面检验，不需要现场
/// 音频，也不需要上游的 WAV。
#[cfg(test)]
mod upstream_compat {
    use super::Library;
    use crate::radio::Channel;
    use std::collections::{BTreeMap, BTreeSet, HashMap};
    use std::path::PathBuf;

    #[test]
    fn upstream_postings_name_the_track_the_rows_came_from() {
        let Ok(root) = std::env::var("HEARCLEAR_UPSTREAM_POLICE") else {
            return;
        };
        let root = PathBuf::from(root);
        let mut library =
            Library::open(&root, "zh-Hans", Channel::Police).expect("the upstream pack opens");
        assert!(
            library.tracks.len() > 1000,
            "the upstream pack carries the whole game: {} tracks",
            library.tracks.len()
        );

        // 找一条在按轨索引里有足够行的录音。
        let ids: Vec<i64> = library.tracks.keys().copied().take(4096).collect();
        let mut picked = None;
        for track in ids {
            if let Ok(Some(rows)) = library.reference_rows(track, 0, 100_000) {
                if rows.len() > 50 {
                    picked = Some((track, rows));
                    break;
                }
            }
        }
        let (track, rows) = picked.expect("a track with reference rows");

        // 行是（参考帧, 哈希）。把它们当查询，等于「拿这条录音自己的指纹去查
        // 整库」——正确的录音必须得票最多。
        let mut query: BTreeMap<u32, BTreeSet<i32>> = BTreeMap::new();
        for (reference, hash) in &rows {
            query.entry(*hash).or_default().insert(*reference as i32);
        }
        assert!(
            query.len() > 20,
            "the track index gave us {} distinct hashes",
            query.len()
        );

        let mut postings = Vec::new();
        let mut upper: HashMap<(i64, i64), usize> = HashMap::new();
        for (hash, times) in &query {
            library
                .postings(*hash, &mut postings)
                .expect("a postings lookup");
            for &(other, reference) in &postings {
                for &offset in times {
                    *upper
                        .entry((other, reference - i64::from(offset)))
                        .or_default() += 1;
                }
            }
        }
        assert!(
            !upper.is_empty(),
            "the upstream postings answered the query"
        );

        // 每条录音取相邻三档的最大值（上游 `rolling_votes` 的三连合并）。
        let mut best: HashMap<i64, usize> = HashMap::new();
        for (&(other, shift), &votes) in &upper {
            let merged = upper.get(&(other, shift - 1)).copied().unwrap_or(0)
                + votes
                + upper.get(&(other, shift + 1)).copied().unwrap_or(0);
            let entry = best.entry(other).or_default();
            *entry = (*entry).max(merged);
        }
        let (winner, votes) = best
            .iter()
            .max_by_key(|&(other, votes)| (*votes, std::cmp::Reverse(*other)))
            .map(|(&other, &votes)| (other, votes))
            .expect("a winner");
        assert_eq!(
            winner, track,
            "the track its own hashes came from must win: {votes} votes"
        );
        assert!(votes >= 10, "the winner needs real evidence: {votes} votes");
    }
}
