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
    fn a_manifest_without_its_database_is_not_a_pack() {
        let root = temp_root("missing-db");
        write_pack(&root, "police_unified", "police/unified.tracks.sqlite");
        fs::remove_file(root.join("police-db/police/unified.tracks.sqlite")).unwrap();
        assert!(unmanaged_pack(&root, Channel::Police).unwrap().is_none());
        let _ = fs::remove_dir_all(root);
    }
}
