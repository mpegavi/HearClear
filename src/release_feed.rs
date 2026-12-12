//! Parsers for GitHub's public release endpoints.
//!
//! The unauthenticated REST API allows 60 requests per hour per IP. A shared
//! network burns that in minutes, and the setup window then reports a bare
//! "403" while the user cannot see what is actually on offer. The Atom feed
//! and the asset fragment are served without that quota, so the catalogue is
//! read from there first and the API only stays as a fallback.
//!
//! Everything here is pure text handling, so it lives in the library and is
//! covered by tests on every platform; the installer keeps the HTTP part.

/// One entry of `releases.atom`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeedRelease {
    pub tag: String,
    /// `YYYY-MM-DD`, when the feed carries a timestamp.
    pub published: Option<String>,
    /// The release notes, flattened to plain text.
    pub body: String,
}

/// One downloadable file of a release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeedAsset {
    pub name: String,
    /// The size GitHub displays next to the file, in bytes.
    pub size: Option<u64>,
}

/// Reads the entries of a `releases.atom` document.
///
/// The feed is used as-is: entries keep the order GitHub wrote them in, which
/// is newest first.
pub fn parse_feed(xml: &str) -> Vec<FeedRelease> {
    let mut releases = Vec::new();
    for chunk in xml.split("<entry>").skip(1) {
        let Some(end) = chunk.find("</entry>") else {
            continue;
        };
        let chunk = &chunk[..end];
        let Some(tag) = chunk
            .split("releases/tag/")
            .nth(1)
            .and_then(|rest| rest.split('"').next())
            .map(str::trim)
            .filter(|tag| !tag.is_empty())
        else {
            continue;
        };
        let published = chunk
            .split_once("<updated>")
            .and_then(|(_, rest)| rest.split_once("</updated>"))
            .map(|(stamp, _)| date_of(stamp.trim()))
            .unwrap_or(None);
        let body = chunk
            .split_once("<content")
            .and_then(|(_, rest)| rest.split_once('>'))
            .and_then(|(_, rest)| rest.split_once("</content>"))
            .map(|(body, _)| html_to_text(body))
            .unwrap_or_default();
        releases.push(FeedRelease {
            tag: tag.to_string(),
            published,
            body,
        });
    }
    releases
}

/// Reads the files of a `releases/expanded_assets/<tag>` fragment.
pub fn parse_assets(html: &str) -> Vec<FeedAsset> {
    const MARKER: &str = "releases/download/";
    let mut starts = Vec::new();
    let mut at = 0;
    while let Some(found) = html[at..].find(MARKER) {
        let start = at + found;
        starts.push(start);
        at = start + MARKER.len();
    }
    let mut assets = Vec::new();
    for (index, &start) in starts.iter().enumerate() {
        let end = starts.get(index + 1).copied().unwrap_or(html.len());
        let segment = &html[start..end];
        let tail = &segment[MARKER.len()..];
        let Some((_tag, name)) = tail.split_once('/') else {
            continue;
        };
        let Some(name) = name.split('"').next().map(str::trim) else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        assets.push(FeedAsset {
            name: name.to_string(),
            size: parse_size(segment),
        });
    }
    assets
}

/// Reads a size such as `1.87 GB` into bytes.
///
/// GitHub rounds these for display, so the result is an approximation; it is
/// only used for the free-space check and the label in the window.
pub fn parse_size(text: &str) -> Option<u64> {
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if !bytes[index].is_ascii_digit() {
            index += 1;
            continue;
        }
        let start = index;
        while index < bytes.len() && (bytes[index].is_ascii_digit() || bytes[index] == b'.') {
            index += 1;
        }
        let Ok(number) = text[start..index].parse::<f64>() else {
            continue;
        };
        while index < bytes.len() && bytes[index] == b' ' {
            index += 1;
        }
        // The unit must be a whole token. Matching a lone letter turns CSS
        // classes into sizes: `class="col-md-6 ml-4"` reads as `6` + `m` and
        // every attachment ends up reported as "6.0 MB".
        let letter = |offset: usize| bytes.get(index + offset).map(u8::to_ascii_uppercase);
        let power = match letter(0) {
            Some(b'B') if !letter(1).is_some_and(|byte| byte.is_ascii_alphanumeric()) => 0,
            Some(unit @ (b'K' | b'M' | b'G' | b'T')) => {
                // `MB`/`GB` from the page, `MiB`/`GiB` from the notes.
                let plain = letter(1) == Some(b'B');
                let binary = letter(1) == Some(b'I') && letter(2) == Some(b'B');
                if !(plain || binary) {
                    continue;
                }
                match unit {
                    b'K' => 1,
                    b'M' => 2,
                    b'G' => 3,
                    _ => 4,
                }
            }
            _ => continue,
        };
        let value = number * 1024f64.powi(power as i32);
        return Some(value as u64);
    }
    None
}

/// A release file that could be matched against the notes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeedPackage {
    pub filename: String,
    pub digest: String,
    pub size: Option<u64>,
}

/// Picks the file of every library out of a release.
///
/// `filenames` is what the caller expects the files to be called; a library
/// whose file is missing, or whose hash the notes do not carry, comes back
/// empty instead of being guessed at.
pub fn pick_packages(
    release: &FeedRelease,
    assets: &[FeedAsset],
    filenames: &[String],
) -> Vec<Option<FeedPackage>> {
    filenames
        .iter()
        .map(|filename| {
            let asset = assets.iter().find(|asset| &asset.name == filename)?;
            let digest = digest_for(&release.body, filename)?;
            Some(FeedPackage {
                filename: filename.clone(),
                digest,
                size: asset.size,
            })
        })
        .collect()
}

/// Picks the incremental package out of an application release.
///
/// `wanted` decides which file names count as an incremental package; the
/// caller knows that rule, this only does the matching.
pub fn pick_upgrade(
    release: &FeedRelease,
    assets: &[FeedAsset],
    wanted: impl Fn(&str) -> bool,
) -> Option<FeedPackage> {
    let asset = assets
        .iter()
        .find(|asset| wanted(&asset.name) && asset.size.unwrap_or(0) > 0)?;
    // The notes of an application release do not always list the hashes; the
    // file `SHA256SUMS.txt` next to the archives does. The caller resolves the
    // missing half.
    let digest = digest_for(&release.body, &asset.name).unwrap_or_default();
    Some(FeedPackage {
        filename: asset.name.clone(),
        digest,
        size: asset.size,
    })
}

/// Reads a `SHA256SUMS.txt` into (file name, hash) pairs.
pub fn digest_list(text: &str) -> Vec<(String, String)> {
    let mut list = Vec::new();
    for line in text.lines() {
        let mut words = line.split_whitespace();
        let Some(hash) = words.next() else {
            continue;
        };
        if hash.len() != 64 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            continue;
        }
        let Some(name) = words.next() else {
            continue;
        };
        let name = name.trim_start_matches('*');
        list.push((name.to_string(), hash.to_ascii_lowercase()));
    }
    list
}

/// Finds the SHA-256 a release notes its files with.
///
/// The notes list one hash and one file name per line. Two different hashes
/// for the same file mean the notes disagree with themselves, and then the
/// file is not trusted at all.
pub fn digest_for(body: &str, filename: &str) -> Option<String> {
    let valid = |hash: &str| {
        (hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .then(|| hash.to_ascii_lowercase())
    };
    let mut found = None;
    for line in body.lines() {
        let mut words = line.trim().trim_matches('`').split_whitespace();
        let Some(digest) = words.next().and_then(valid) else {
            continue;
        };
        let name = words.next().map(|word| word.trim_start_matches('*'));
        if name == Some(filename) && words.next().is_none() {
            if found.as_ref().is_some_and(|old: &String| old != &digest) {
                return None;
            }
            found = Some(digest);
        }
    }
    found
}

/// Flattens the HTML of a release note into the plain text it reads as.
pub fn html_to_text(html: &str) -> String {
    let mut text = html.replace("&amp;", "\u{1}");
    for (entity, replacement) in [
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&quot;", "\""),
        ("&#39;", "'"),
        ("&apos;", "'"),
        ("&nbsp;", " "),
        ("&hellip;", "…"),
    ] {
        text = text.replace(entity, replacement);
    }
    text = text.replace("\u{1}", "&");
    let mut out = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while let Some(open) = rest.find('<') {
        out.push_str(&rest[..open]);
        let Some(close) = rest[open..].find('>') else {
            break;
        };
        let tag = &rest[open + 1..open + close];
        if tag.starts_with('/')
            || tag.starts_with("br")
            || tag.starts_with("p")
            || tag.starts_with("li")
            || tag.starts_with("div")
            || tag.starts_with("tr")
            || tag.starts_with("h")
        {
            out.push('\n');
        }
        rest = &rest[open + close + 1..];
    }
    out.push_str(rest);
    let mut lines = Vec::new();
    for line in out.lines() {
        let line = line.trim();
        if line.is_empty() && lines.last().is_some_and(|last: &String| last.is_empty()) {
            continue;
        }
        lines.push(line.to_string());
    }
    lines.join("\n")
}

/// The `YYYY-MM-DD` part of an RFC 3339 timestamp.
pub fn date_of(stamp: &str) -> Option<String> {
    let date = stamp.get(..10)?;
    let bytes = date.as_bytes();
    let shaped = bytes.len() == 10
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes
            .iter()
            .enumerate()
            .all(|(index, byte)| matches!(index, 4 | 7) || byte.is_ascii_digit());
    shaped.then(|| date.to_string())
}

/// Whether a real file length agrees with the size a release page printed.
///
/// GitHub rounds the printed size to three significant digits (`48.3 MB`,
/// `1.87 GB`), so it is an estimate, never an equality test: a 48.3 MB label
/// stands for 50 646 220 bytes but the file can be a few kilobytes shorter.
/// The digest is what actually proves a download.
pub fn size_is_plausible(actual: u64, stated: u64) -> bool {
    let slack = (stated / 200).max(64 * 1024);
    actual.abs_diff(stated) <= slack
}

#[cfg(test)]
mod plausibility {
    use super::*;

    /// The real asset fragment wraps each row in classes like
    /// `col-md-6 ml-4`; a lone `m` there used to be read as "MB", so every
    /// attachment was reported as 6.0 MB.
    #[test]
    fn a_size_comes_from_the_size_cell_not_from_the_css() {
        let html = concat!(
            r#"<div class="d-flex col-md-6 ml-4">"#,
            r#"<a href="/o/r/releases/download/tag/A.zip">A.zip</a>"#,
            r#"<span>sha256:b8fa55e98699c6a19a0a9612b8650a69946d120b3231d70df1e56ea6a59be3d8</span>"#,
            r#"<span>48.3 MB</span><span>2026-12-07T11:48:05Z</span></div>"#,
            r#"<div class="d-flex col-md-6 ml-4">"#,
            r#"<a href="/o/r/releases/download/tag/B.zip">B.zip</a>"#,
            r#"<span>1.87 GB</span></div>"#,
        );
        let assets = parse_assets(html);
        assert_eq!(assets.len(), 2);
        assert_eq!(assets[0].name, "A.zip");
        assert_eq!(assets[0].size, Some(50_646_220));
        assert_eq!(
            assets[1].size,
            Some((1.87 * 1024.0 * 1024.0 * 1024.0) as u64)
        );
    }

    #[test]
    fn a_bare_letter_is_not_a_unit() {
        assert_eq!(parse_size("col-md-6 ml-4"), None);
        assert_eq!(parse_size("0 0 16 16"), None);
        assert_eq!(parse_size("16B"), Some(16));
        assert_eq!(parse_size("512 KB"), Some(512 * 1024));
        assert_eq!(parse_size("2 TiB"), Some(2 * 1024 * 1024 * 1024 * 1024));
    }

    #[test]
    fn a_printed_size_is_compared_with_slack() {
        let stated = 50_646_220u64;
        assert!(size_is_plausible(stated, stated));
        assert!(size_is_plausible(stated - 30_000, stated));
        assert!(!size_is_plausible(6 * 1024 * 1024, stated));
        assert!(size_is_plausible(1_000, 1_000));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FEED: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <entry>
    <updated>2026-12-07T11:57:22Z</updated>
    <link rel="alternate" type="text/html" href="https://github.com/owner/repo/releases/tag/localizationplus-db-2026.12.7"/>
    <title>LocalizationPlus database v26.12.7</title>
    <content type="html">&lt;p&gt;四库数据库&lt;/p&gt;
&lt;p&gt;SHA-256&lt;/p&gt;
&lt;p&gt;752cbc5989043e1823670ee5f25161eb730424a6d623ffcccd90371cb5705186  LocalizationPlus-Database-Radio-2026.12.7.zip&lt;/p&gt;</content>
  </entry>
  <entry>
    <updated>2026-12-10T05:46:50Z</updated>
    <link rel="alternate" type="text/html" href="https://github.com/owner/repo/releases/tag/v2.2.5.2"/>
    <title>App</title>
    <content type="html">&lt;p&gt;应用&lt;/p&gt;</content>
  </entry>
</feed>"#;

    const ASSETS: &str = r#"<div>
  <span><a href="/owner/repo/releases/download/localizationplus-db-2026.12.7/LocalizationPlus-Database-Radio-2026.12.7.zip" rel="nofollow">
    <span class="text-bold">LocalizationPlus-Database-Radio-2026.12.7.zip</span>
  </a></span>
  <span class="d-flex"><span>48.3 MB</span><span>3 downloads</span></span>
  <span><a href="/owner/repo/releases/download/localizationplus-db-2026.12.7/LocalizationPlus-Database-Police-2026.12.7.zip" rel="nofollow">
    <span class="text-bold">LocalizationPlus-Database-Police-2026.12.7.zip</span>
  </a></span>
  <span class="d-flex"><span>1.87 GB</span><span>5 downloads</span></span>
</div>"#;

    #[test]
    fn the_feed_yields_the_tag_the_day_and_the_notes() {
        let releases = parse_feed(FEED);
        assert_eq!(releases.len(), 2);
        assert_eq!(releases[0].tag, "localizationplus-db-2026.12.7");
        assert_eq!(releases[0].published.as_deref(), Some("2026-12-07"));
        assert_eq!(releases[1].tag, "v2.2.5.2");
        assert!(releases[0].body.contains("四库数据库"));
    }

    #[test]
    fn the_notes_still_carry_the_hash_of_a_file() {
        let releases = parse_feed(FEED);
        let digest = digest_for(
            &releases[0].body,
            "LocalizationPlus-Database-Radio-2026.12.7.zip",
        );
        assert_eq!(
            digest.as_deref(),
            Some("752cbc5989043e1823670ee5f25161eb730424a6d623ffcccd90371cb5705186")
        );
        assert!(digest_for(&releases[0].body, "other.zip").is_none());
    }

    #[test]
    fn two_hashes_for_one_file_mean_neither_is_trusted() {
        let body = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  a.zip\n\
                    bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb  a.zip";
        assert!(digest_for(body, "a.zip").is_none());
    }

    #[test]
    fn the_asset_fragment_names_the_files_and_their_sizes() {
        let assets = parse_assets(ASSETS);
        assert_eq!(assets.len(), 2);
        assert_eq!(
            assets[0].name,
            "LocalizationPlus-Database-Radio-2026.12.7.zip"
        );
        assert_eq!(assets[0].size, Some(50_646_220));
        assert_eq!(
            assets[1].name,
            "LocalizationPlus-Database-Police-2026.12.7.zip"
        );
        assert!(assets[1].size.unwrap() > 1_800_000_000);
    }

    #[test]
    fn sizes_are_read_the_way_github_writes_them() {
        assert_eq!(parse_size("512 B"), Some(512));
        assert_eq!(parse_size("48.3 MB"), Some(50_646_220));
        assert_eq!(parse_size("1.87 GB"), Some(2_007_897_210));
        assert_eq!(parse_size("2 TiB"), Some(2 * 1024 * 1024 * 1024 * 1024));
        assert_eq!(parse_size("no size here"), None);
        assert_eq!(parse_size("2026.12.7"), None);
    }

    #[test]
    fn html_becomes_the_text_a_person_reads() {
        let text = html_to_text("&lt;p&gt;SHA-256&lt;/p&gt;&lt;p&gt;a  b.zip&lt;/p&gt;");
        assert!(text.contains("SHA-256"));
        assert!(text.contains("a  b.zip"));
        assert!(!text.contains('<'));
    }

    const UPGRADE_FEED: &str = r#"<feed><entry>
  <updated>2026-12-10T05:46:50Z</updated>
  <link href="https://github.com/owner/repo/releases/tag/v2.2.5.2"/>
  <content type="html">&lt;p&gt;aaaabbbbccccddddeeeeffff0000111122223333444455556666777788889999  Veyra-Upgrade.zip&lt;/p&gt;</content>
</entry></feed>"#;

    const UPGRADE_ASSETS: &str = r#"<div>
  <a href="/owner/repo/releases/download/v2.2.5.2/Veyra-Upgrade.zip" rel="nofollow">
    <span>Veyra-Upgrade.zip</span></a>
  <span>12.4 MB</span>
</div>"#;

    #[test]
    fn a_library_without_a_file_or_a_hash_is_left_empty() {
        let release = parse_feed(FEED).remove(0);
        let assets = parse_assets(ASSETS);
        let names = vec![
            "LocalizationPlus-Database-Radio-2026.12.7.zip".to_string(),
            "LocalizationPlus-Database-Music-2026.12.7.zip".to_string(),
        ];
        let picked = pick_packages(&release, &assets, &names);
        assert_eq!(
            picked[0].as_ref().map(|item| item.size),
            Some(Some(50_646_220))
        );
        // The music pack is not attached to this release, so it stays empty
        // instead of borrowing the radio pack's file.
        assert!(picked[1].is_none());
    }

    #[test]
    fn the_incremental_package_is_picked_with_its_hash() {
        let release = parse_feed(UPGRADE_FEED).remove(0);
        let assets = parse_assets(UPGRADE_ASSETS);
        let picked = pick_upgrade(&release, &assets, |name| name.contains("Upgrade"));
        let picked = picked.expect("升级包");
        assert_eq!(picked.filename, "Veyra-Upgrade.zip");
        assert_eq!(picked.digest.len(), 64);
        assert_eq!(picked.size, Some(13_002_342));
    }
}

/// 公开更新源里的 `version.json`。
#[derive(Debug, Clone, serde::Deserialize, PartialEq)]
pub struct Manifest {
    pub version: String,
    #[serde(default)]
    pub published: Option<String>,
    #[serde(default)]
    pub notes: Option<String>,
    pub zip: String,
    #[serde(default)]
    pub size: Option<u64>,
    #[serde(default)]
    pub sha256: Option<String>,
}

/// 解析 `version.json`；字段不全或版本号不是 `x.y.z` 一律当没有。
pub fn parse_manifest(text: &str) -> Option<Manifest> {
    let manifest: Manifest = serde_json::from_str(text).ok()?;
    if manifest
        .version
        .parse::<crate::database_version::DatabaseVersion>()
        .is_err()
    {
        return None;
    }
    if !manifest.zip.starts_with("https://") {
        return None;
    }
    Some(manifest)
}

/// `candidate` 比 `current` 新才算更新。
pub fn is_newer(current: &str, candidate: &str) -> bool {
    use crate::database_version::DatabaseVersion;
    let (Ok(current), Ok(candidate)) = (
        current.parse::<DatabaseVersion>(),
        candidate.parse::<DatabaseVersion>(),
    ) else {
        return false;
    };
    candidate > current
}

/// 多个镜像里挑版本号最大的那个。镜像可能有缓存，不能只信第一个。
pub fn newest(manifests: &[Manifest]) -> Option<Manifest> {
    let mut best: Option<&Manifest> = None;
    for manifest in manifests {
        let newer = best
            .map(|current| is_newer(&current.version, &manifest.version))
            .unwrap_or(true);
        if newer {
            best = Some(manifest);
        }
    }
    best.cloned()
}

#[cfg(test)]
mod manifest_tests {
    use super::{is_newer, newest, parse_manifest, Manifest};

    const SAMPLE: &str = r#"{
      "version": "2.2.19",
      "published": "2026-12-12",
      "notes": "https://github.com/mpegavi/HearClear/releases/tag/v2.2.19",
      "zip": "https://github.com/mpegavi/hearclear-updates/releases/download/v2.2.19/HearClear-v2.2.19-windows-x64.zip",
      "size": 30925436,
      "sha256": "f073a3c1327eddf563d845f8c29e58b955238540a4f2e80728a6e0c2b70dc40e"
    }"#;

    #[test]
    fn a_manifest_carries_the_version_and_the_zip() {
        let manifest = parse_manifest(SAMPLE).expect("应当解析成功");
        assert_eq!(manifest.version, "2.2.19");
        assert_eq!(manifest.size, Some(30_925_436));
        assert!(manifest.zip.ends_with("HearClear-v2.2.19-windows-x64.zip"));
        assert_eq!(manifest.sha256.as_deref().map(str::len), Some(64));
    }

    #[test]
    fn a_broken_manifest_is_no_manifest() {
        assert!(parse_manifest("").is_none());
        assert!(
            parse_manifest(r#"{"version":"2.2.19"}"#).is_none(),
            "缺 zip"
        );
        assert!(
            parse_manifest(r#"{"version":"latest","zip":"https://x/y.zip"}"#).is_none(),
            "版本号必须 x.y.z"
        );
        assert!(
            parse_manifest(r#"{"version":"2.2.19","zip":"http://x/y.zip"}"#).is_none(),
            "只认 https"
        );
    }

    #[test]
    fn only_a_strictly_newer_version_counts() {
        assert!(is_newer("2.2.19", "2.2.20"));
        assert!(is_newer("2.2.19", "2.3.0"));
        assert!(!is_newer("2.2.19", "2.2.19"));
        assert!(!is_newer("2.2.19", "2.2.18"));
        assert!(!is_newer("2.2.19", "nonsense"));
    }

    #[test]
    fn the_newest_manifest_wins_when_mirrors_disagree() {
        let older = Manifest {
            version: "2.2.20".to_owned(),
            published: None,
            notes: None,
            zip: "https://example.com/a.zip".to_owned(),
            size: None,
            sha256: None,
        };
        let newer = Manifest {
            version: "2.2.21".to_owned(),
            ..older.clone()
        };
        assert_eq!(
            newest(&[older.clone(), newer.clone()]).map(|m| m.version),
            Some("2.2.21".to_owned())
        );
        assert_eq!(
            newest(&[newer.clone(), older.clone()]).map(|m| m.version),
            Some("2.2.21".to_owned())
        );
        assert!(newest(&[]).is_none());
    }
}
