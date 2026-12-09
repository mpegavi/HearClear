//! Versioned resource directories published atomically by the installer.

use crate::{radio::Channel, Result};
use std::{
    fmt, fs, io,
    path::{Path, PathBuf},
    str::FromStr,
};

pub const BUNDLED_VERSION: DatabaseVersion = DatabaseVersion([2026, 12, 7]);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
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

pub fn installed_version(root: &Path, channel: Channel) -> Result<Option<DatabaseVersion>> {
    if let Some((version, _)) = managed_database(root, channel)? {
        return Ok(Some(version));
    }
    let legacy = root.join(channel.install_dir());
    if channel != Channel::Radio && legacy.join("resources.json").is_file() {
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
