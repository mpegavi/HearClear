//! Versioned resource directories published atomically by the installer.

use crate::{radio::Channel, Result};
use std::{
    fmt, fs, io,
    path::{Path, PathBuf},
    str::FromStr,
};

pub const BUNDLED_VERSION: DatabaseVersion = DatabaseVersion([2026, 12, 7]);

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub struct DatabaseVersion([u32; 3]);

impl FromStr for DatabaseVersion {
    type Err = &'static str;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        let mut result = [0; 3];
        let mut parts = value.split('.');
        for field in &mut result {
            let part = parts.next().ok_or("Incomplete database version")?;
            if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) || part.len() > 4 {
                return Err("Invalid database version");
            }
            *field = part.parse().map_err(|_| "Invalid database version")?;
        }
        if parts.next().is_some() {
            return Err("Invalid database version");
        }
        Ok(Self(result))
    }
}

impl fmt::Display for DatabaseVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [a, b, c] = self.0;
        write!(f, "{a}.{b}.{c}")
    }
}

pub fn managed_path(root: &Path, channel: Channel) -> PathBuf {
    root.join(".hearclear-libraries").join(channel.id())
}

pub(crate) fn managed_database(
    root: &Path,
    channel: Channel,
) -> Result<Option<(DatabaseVersion, PathBuf)>> {
    let entries = match fs::read_dir(managed_path(root, channel)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let mut newest = None;
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let Some(version) = name
            .to_str()
            .and_then(|name| name.parse::<DatabaseVersion>().ok())
        else {
            continue;
        };
        let path = entry.path();
        if version.to_string() == name.to_string_lossy()
            && path.join("resources.json").is_file()
            && newest
                .as_ref()
                .is_none_or(|(current, _)| version > *current)
        {
            newest = Some((version, path));
        }
    }
    Ok(newest)
}

/// A police pack that is still in its sealed distribution form: the installer
/// can unpack it, but nothing can be matched against it until then. Worth
/// naming, because an unpacked directory next to the DLL otherwise looks like a
/// working install while the channel quietly matches nothing.
pub fn sealed_pack(root: &Path) -> Result<Option<PathBuf>> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(_) => return Ok(None),
    };
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') || name.starts_with("HearClear-") {
            continue;
        }
        let path = entry.path();
        if path.join(".distribution/recipe.json").is_file()
            && path.join("prepare-needed.txt").is_file()
        {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

/// Any pack directory the manager did not install, found by asking the
/// manifests themselves instead of matching a folder name.
///
/// A police library distributed as `police-db/` (or any other name) used to be
/// invisible: the loader only looked at `<channel>-<version>` and at the root
/// itself, so the channel said "loaded" while every window had nothing to match
/// against. The manifest already names the channel it carries, so read it.
/// Upstream keeps one police library under several ids (`police_unified`,
/// `police_dispatch`, `police_officers`, ...; `recognition_groups.py:15` groups
/// them by prefix), so any of them is the police channel.
fn carries_channel(id: &str, channel: Channel) -> bool {
    id == channel.id() || (channel == Channel::Police && id.starts_with("police"))
}

pub fn unmanaged_pack(root: &Path, channel: Channel) -> Result<Option<PathBuf>> {
    let mut candidates = vec![root.join(channel.install_dir()), root.to_path_buf()];
    if let Ok(entries) = fs::read_dir(root) {
        for entry in entries {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('.') || name.starts_with("HearClear-") {
                continue;
            }
            candidates.push(entry.path());
        }
    }
    // The fixed names first, then whatever else declares this channel: a pack
    // sitting under its own name is better than none at all.
    for path in candidates {
        let manifest = path.join("resources.json");
        if !manifest.is_file() {
            continue;
        }
        let Ok(source) = crate::library::read_json::<serde_json::Value>(&manifest) else {
            continue;
        };
        if source["version"] != 1 {
            continue;
        }
        let carries = source["resources"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|row| {
                row["id"]
                    .as_str()
                    .is_some_and(|id| carries_channel(id, channel))
                    && row["enabled"].as_bool().unwrap_or(true)
                    && row["database"]
                        .as_str()
                        .is_some_and(|database| path.join(database).is_file())
            });
        if carries {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

/// The directory holding the enabled pack a channel would load right now:
/// the managed version directory, a pack under its own name, or the legacy
/// fixed directory / root manifest. `None` means no installed pack was found.
pub fn installed_database_root(root: &Path, channel: Channel) -> Result<Option<PathBuf>> {
    if let Some((_, path)) = managed_database(root, channel)? {
        return Ok(Some(path));
    }
    if channel != Channel::Radio {
        if let Some(pack) = unmanaged_pack(root, channel)? {
            return Ok(Some(pack));
        }
        let legacy = root.join(channel.install_dir());
        if legacy.join("resources.json").is_file() {
            return Ok(Some(legacy));
        }
        return Ok(None);
    }
    let manifest = root.join("resources.json");
    if manifest.is_file() {
        if let Ok(source) = crate::library::read_json::<serde_json::Value>(&manifest) {
            if source["version"] == 1
                && source["resources"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|row| row["id"] == "radio")
            {
                return Ok(Some(root.to_path_buf()));
            }
        }
    }
    Ok(None)
}

pub fn installed_version(root: &Path, channel: Channel) -> Result<Option<DatabaseVersion>> {
    if let Some((version, _)) = managed_database(root, channel)? {
        return Ok(Some(version));
    }
    let legacy = root.join(channel.install_dir());
    if channel != Channel::Radio && legacy.join("resources.json").is_file() {
        return Ok(Some(BUNDLED_VERSION));
    }
    if channel != Channel::Radio && unmanaged_pack(root, channel)?.is_some() {
        return Ok(Some(BUNDLED_VERSION));
    }
    let manifest = root.join("resources.json");
    if channel == Channel::Radio && legacy.is_dir() && manifest.is_file() {
        let source: serde_json::Value = crate::library::read_json(&manifest)?;
        let installed = source["resources"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|row| {
                row["id"] == "radio"
                    && row["revision"] == "2026.12.7"
                    && row["database"] == "radio-2026.12.7/tracks.sqlite"
            });
        if installed {
            return Ok(Some(BUNDLED_VERSION));
        }
    }
    Ok(None)
}

/// 安装时写进 `resources.json` 的来源说明：独立数据库包还是完整版的哪个发行版。
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct InstallSource {
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub tag: Option<String>,
    #[serde(default)]
    pub published: Option<String>,
    #[serde(default)]
    pub revision: Option<String>,
}

/// 当前生效的那份资源的版本、修订号和来源。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledDetails {
    pub version: DatabaseVersion,
    pub revision: Option<String>,
    pub source: Option<InstallSource>,
    /// 安装方式（`slim` / `full`）；旧安装没有这个字段时视为 `full`。
    pub mode: Option<String>,
}

/// 已装内容与候选版本是否已经是同一份。
///
/// 已装版本号更高当然算更新；两边都有修订号时以修订号为准——同一天发布两个
/// 完整版时版本号相同，只有修订号能分出先后；版本号更低但修订号相同也算同一份。
/// 只要一边没有修订号，就退回按版本号比较。
pub fn same_content(
    installed_version: Option<DatabaseVersion>,
    installed_revision: Option<&str>,
    offered_version: DatabaseVersion,
    offered_revision: Option<&str>,
) -> bool {
    let Some(installed_version) = installed_version else {
        return false;
    };
    if installed_version > offered_version {
        return true;
    }
    if let (Some(offered), Some(installed)) = (
        offered_revision.filter(|text| !text.is_empty()),
        installed_revision.filter(|text| !text.is_empty()),
    ) {
        return offered == installed;
    }
    installed_version >= offered_version
}

/// 读取当前生效资源的清单。旧安装没有来源字段时只返回版本号。
pub fn installed_details(root: &Path, channel: Channel) -> Result<Option<InstalledDetails>> {
    let (version, directory) = if let Some(found) = managed_database(root, channel)? {
        found
    } else {
        let Some(directory) = installed_database_root(root, channel)? else {
            return Ok(None);
        };
        (BUNDLED_VERSION, directory)
    };
    let manifest = directory.join("resources.json");
    let Ok(document) = crate::library::read_json::<serde_json::Value>(&manifest) else {
        return Ok(Some(InstalledDetails {
            version,
            revision: None,
            source: None,
            mode: None,
        }));
    };
    let source: Option<InstallSource> = document
        .get("source")
        .cloned()
        .and_then(|value| serde_json::from_value(value).ok());
    let resource = || {
        document["resources"].as_array()?.iter().find(|row| {
            row["id"].as_str().is_some_and(|id| {
                id == channel.id() || (channel == Channel::Police && id.starts_with("police"))
            })
        })
    };
    let revision = source
        .as_ref()
        .and_then(|source| source.revision.clone())
        .or_else(|| {
            resource()?
                .get("revision")?
                .as_str()
                .filter(|revision| !revision.is_empty())
                .map(str::to_owned)
        });
    let mode = resource()
        .and_then(|row| row.get("install_mode").and_then(|value| value.as_str()))
        .or_else(|| document.get("install_mode").and_then(|value| value.as_str()))
        .map(str::to_owned);
    Ok(Some(InstalledDetails {
        version,
        revision,
        source,
        mode,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(name: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("hearclear-pack-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    fn write_pack(root: &Path, id: &str, database: &str) {
        let pack = root.join("police-db");
        fs::create_dir_all(pack.join(database).parent().unwrap()).unwrap();
        fs::write(pack.join(database), b"sqlite").unwrap();
        fs::write(
            pack.join("resources.json"),
            format!(r#"{{"version":1,"resources":[{{"id":"{id}","database":"{database}"}}]}}"#),
        )
        .unwrap();
    }

    #[test]
    fn a_pack_under_its_own_name_is_still_found() {
        let root = temp_root("own-name");
        write_pack(&root, "police_unified", "police/unified.tracks.sqlite");
        let found = unmanaged_pack(&root, Channel::Police).unwrap();
        assert_eq!(found, Some(root.join("police-db")));
        assert_eq!(
            installed_version(&root, Channel::Police).unwrap(),
            Some(BUNDLED_VERSION)
        );
        // A pack that carries police is not a pack that carries NPC lines.
        assert!(unmanaged_pack(&root, Channel::Npc).unwrap().is_none());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_sealed_pack_is_named_instead_of_ignored() {
        let root = temp_root("sealed");
        let pack = root.join("police-db");
        fs::create_dir_all(pack.join(".distribution")).unwrap();
        fs::write(pack.join(".distribution/recipe.json"), b"{}").unwrap();
        fs::write(pack.join("prepare-needed.txt"), b"token").unwrap();
        assert_eq!(sealed_pack(&root).unwrap(), Some(pack));
        assert!(sealed_pack(&temp_root("sealed-empty")).unwrap().is_none());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn installed_details_reads_the_bundle_source_and_revision() {
        let root = temp_root("details");
        let bundle_dir = root.join(".hearclear-libraries/police_unified/2026.12.16");
        fs::create_dir_all(bundle_dir.join("police")).unwrap();
        fs::write(
            bundle_dir.join("resources.json"),
            r#"{"version":1,"source":{"kind":"bundle","tag":"v2.2.5.9","published":"2026-12-16","revision":"c9c5"},"resources":[{"id":"police_unified","revision":"c9c5","database":"police/unified.tracks.sqlite"}]}"#,
        )
        .unwrap();
        fs::write(bundle_dir.join("police/unified.tracks.sqlite"), b"sqlite").unwrap();
        let details = installed_details(&root, Channel::Police)
            .unwrap()
            .expect("已安装");
        assert_eq!(details.version.to_string(), "2026.12.16");
        assert_eq!(details.revision.as_deref(), Some("c9c5"));
        assert_eq!(
            details
                .source
                .as_ref()
                .and_then(|source| source.tag.as_deref()),
            Some("v2.2.5.9")
        );

        // 没有来源字段的旧安装：只靠清单条目的修订号。
        let legacy_dir = root.join(".hearclear-libraries/police_unified/2026.12.7");
        fs::create_dir_all(legacy_dir.join("police")).unwrap();
        fs::write(
            legacy_dir.join("resources.json"),
            r#"{"version":1,"resources":[{"id":"police_unified","revision":"rev-old","database":"police/unified.tracks.sqlite"}]}"#,
        )
        .unwrap();
        fs::write(legacy_dir.join("police/unified.tracks.sqlite"), b"sqlite").unwrap();
        let _ = fs::remove_dir_all(&bundle_dir);
        let details = installed_details(&root, Channel::Police)
            .unwrap()
            .expect("旧安装");
        assert_eq!(details.version.to_string(), "2026.12.7");
        assert_eq!(details.revision.as_deref(), Some("rev-old"));
        assert!(details.source.is_none());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn same_day_revisions_are_compared_by_revision() {
        let day: DatabaseVersion = "2026.12.16".parse().unwrap();
        let older: DatabaseVersion = "2026.12.7".parse().unwrap();
        let newer: DatabaseVersion = "2026.12.20".parse().unwrap();
        // 同一天、修订不同：需要更新。
        assert!(!same_content(Some(day), Some("old"), day, Some("new")));
        assert!(same_content(Some(day), Some("new"), day, Some("new")));
        // 一边没有修订号时退回按版本号比较。
        assert!(same_content(Some(day), None, day, Some("new")));
        assert!(!same_content(None, None, day, Some("new")));
        // 版本更旧但修订号相同：内容已经是同一份。
        assert!(same_content(Some(older), Some("new"), day, Some("new")));
        assert!(!same_content(Some(older), Some("old"), day, Some("new")));
        // 已装版本更新：不降级。
        assert!(same_content(Some(newer), Some("old"), day, Some("new")));
    }

    #[test]
    fn a_manifest_without_its_database_is_not_a_pack() {
        let root = temp_root("missing-db");
        write_pack(&root, "police_unified", "police/unified.tracks.sqlite");
        fs::remove_file(root.join("police-db/police/unified.tracks.sqlite")).unwrap();
        assert!(unmanaged_pack(&root, Channel::Police).unwrap().is_none());
        let _ = fs::remove_dir_all(root);
    }
}
