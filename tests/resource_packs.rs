//! Local smoke tests for real downloaded radio / NPC archives.
//! Skipped unless the matching environment variable names a zip from
//! `LocalizationPlus-Database-<Channel>-*.zip`.
use hearclear::{
    radio::{Channel, Radio},
    resource_prepare::{self, NPC_PACKED},
};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};
use zip::ZipArchive;

const RADIO_FILES: [&str; 8] = [
    "engine.json",
    "postings.counts.npy",
    "postings.index.json",
    "postings.offsets.npy",
    "postings.packed.npy",
    "subtitles.zh-Hans.sqlite",
    "subtitles.zh-Hant.sqlite",
    "tracks.sqlite",
];

const NPC_FILES: [&str; 8] = [
    "npc/conversations.json",
    "npc/engine.json",
    "npc/fingerprints.sqlite",
    "npc/npc.postings.counts.npy",
    "npc/npc.postings.index.json",
    "npc/npc.postings.offsets.npy",
    "npc/npc.postings.packed.npy",
    "npc/subtitles.zh-Hans.sqlite",
];

fn extract(zip: &mut ZipArchive<File>, root: &Path, name: &str) -> io::Result<()> {
    let mut entry = zip
        .by_name(&format!("GameSub/{name}"))
        .map_err(|e| io::Error::other(e.to_string()))?;
    let target = root.join(name);
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut out = File::create(target)?;
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let read = entry.read(&mut buf)?;
        if read == 0 {
            break;
        }
        out.write_all(&buf[..read])?;
    }
    Ok(())
}

fn write_manifest(root: &Path, entry: serde_json::Value) {
    let manifest = serde_json::json!({"version": 1, "resources": [entry]});
    let mut file = File::create(root.join("resources.json")).unwrap();
    serde_json::to_writer_pretty(&mut file, &manifest).unwrap();
    writeln!(file).unwrap();
    file.sync_all().unwrap();
}

#[test]
fn the_radio_archive_installs_and_validates() {
    let Ok(archive) = std::env::var("HEARCLEAR_RADIO_PACK") else {
        eprintln!("HEARCLEAR_RADIO_PACK not set; skipping");
        return;
    };
    let dir: PathBuf = std::env::temp_dir().join(format!("scratch-radio-{}", std::process::id()));
    let ready = dir.join("ready");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&ready).unwrap();
    let mut zip = ZipArchive::new(File::open(&archive).unwrap()).unwrap();
    for file in RADIO_FILES {
        extract(&mut zip, &ready, &format!("radio/{file}")).unwrap();
    }
    drop(zip);
    write_manifest(
        &ready,
        serde_json::json!({
            "id": "radio",
            "backend": "compact",
            "database": "radio/tracks.sqlite",
            "index": "radio/postings.index.json",
            "config": "radio/engine.json",
            "subtitles": {
                "zh-Hans": "radio/subtitles.zh-Hans.sqlite",
                "zh-Hant": "radio/subtitles.zh-Hant.sqlite",
                "default": "radio/subtitles.zh-Hans.sqlite"
            }
        }),
    );
    Radio::validate_installed(&ready, "zh-Hans", Channel::Radio).unwrap();
    Radio::validate_installed(&ready, "zh-Hant", Channel::Radio).unwrap();
    // 新布局把资源放在 recognition/radio/ 下；运行期按清单路径读取，同样可用。
    fs::create_dir_all(ready.join("recognition")).unwrap();
    fs::rename(ready.join("radio"), ready.join("recognition/radio")).unwrap();
    write_manifest(
        &ready,
        serde_json::json!({
            "id": "radio",
            "backend": "compact",
            "database": "recognition/radio/tracks.sqlite",
            "index": "recognition/radio/postings.index.json",
            "config": "recognition/radio/engine.json",
            "subtitles": {
                "zh-Hans": "recognition/radio/subtitles.zh-Hans.sqlite",
                "zh-Hant": "recognition/radio/subtitles.zh-Hant.sqlite",
                "default": "recognition/radio/subtitles.zh-Hans.sqlite"
            }
        }),
    );
    Radio::validate_installed(&ready, "zh-Hans", Channel::Radio).unwrap();
    eprintln!("RADIO VALIDATE OK");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn the_npc_archive_installs_and_validates() {
    let Ok(archive) = std::env::var("HEARCLEAR_NPC_PACK") else {
        eprintln!("HEARCLEAR_NPC_PACK not set; skipping");
        return;
    };
    let dir: PathBuf = std::env::temp_dir().join(format!("scratch-npc-{}", std::process::id()));
    let ready = dir.join("ready");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&ready).unwrap();
    let mut zip = ZipArchive::new(File::open(&archive).unwrap()).unwrap();
    for file in NPC_FILES {
        extract(&mut zip, &ready, file).unwrap();
    }
    let packed = zip
        .file_names()
        .any(|name| name == "GameSub/prepare-needed.txt");
    if packed {
        for name in NPC_PACKED {
            let name = name.replace("{stem}", "npc");
            if zip
                .file_names()
                .any(|probe| probe == format!("GameSub/{name}"))
            {
                extract(&mut zip, &ready, &name).unwrap();
            } else {
                // Optional files are absent only when the zip is expanded.
                if name.starts_with(".distribution/") {
                    extract(&mut zip, &ready, &name).unwrap();
                }
            }
        }
    }
    drop(zip);
    if packed {
        let cancel = AtomicBool::new(false);
        resource_prepare::restore_npc(&ready, &cancel, &|step| eprintln!("  {step}")).unwrap();
        fs::remove_dir_all(ready.join(".distribution")).unwrap();
        fs::remove_file(ready.join("prepare-needed.txt")).unwrap();
    }
    let mut entry = serde_json::json!({
        "id": "npc",
        "backend": "compact",
        "database": "npc/fingerprints.sqlite",
        "index": "npc/npc.postings.index.json",
        "config": "npc/engine.json",
        "conversations": "npc/conversations.json",
        "subtitles": {"default": "npc/subtitles.zh-Hans.sqlite"}
    });
    if !ready.join("npc/track-postings.index.json").is_file() {
        let cancel = AtomicBool::new(false);
        resource_prepare::build_track_postings_from_compact(
            &ready.join("npc/npc.postings.index.json"),
            &ready.join("npc/track-postings.index.json"),
            &cancel,
            &|step| eprintln!("  {step}"),
        )
        .unwrap();
    }
    if ready.join("npc/track-postings.index.json").is_file() {
        entry["track_index"] = "npc/track-postings.index.json".into();
    }
    write_manifest(&ready, entry);
    Radio::validate_installed(&ready, "zh-Hans", Channel::Npc).unwrap();
    eprintln!("NPC VALIDATE OK");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn the_full_package_resources_validate() {
    let Ok(root) = std::env::var("HEARCLEAR_FULL_GAME_SUB") else {
        eprintln!("HEARCLEAR_FULL_GAME_SUB not set; skipping");
        return;
    };
    let root = PathBuf::from(root);
    Radio::validate_installed(&root, "zh-Hans", Channel::Radio).unwrap();
    Radio::validate_installed(&root, "zh-Hant", Channel::Radio).unwrap();
    Radio::validate_installed(&root, "zh-Hans", Channel::Music).unwrap();
    Radio::validate_installed(&root, "zh-Hant", Channel::Music).unwrap();
    Radio::validate_installed(&root, "zh-Hans", Channel::Police).unwrap();

    // The full package ships the NPC pack expanded without the per-track
    // index; the installer generates it, so mirror that here and point the
    // manifest at it before validating.
    let npc = root.join("npc");
    let cancelled = AtomicBool::new(false);
    let tracks = npc.join("track-postings.index.json");
    if !tracks.is_file() {
        resource_prepare::build_track_postings_from_compact(
            &npc.join("npc.postings.index.json"),
            &tracks,
            &cancelled,
            &|step| eprintln!("  {step}"),
        )
        .unwrap();
    }
    let manifest_path = root.join("resources.json");
    let mut document: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&manifest_path).unwrap()).unwrap();
    for row in document["resources"].as_array_mut().unwrap() {
        if row["id"] == "npc" {
            row["track_index"] = "npc/track-postings.index.json".into();
        }
    }
    fs::write(
        &manifest_path,
        serde_json::to_string_pretty(&document).unwrap(),
    )
    .unwrap();
    Radio::validate_installed(&root, "zh-Hans", Channel::Npc).unwrap();
    eprintln!("FULL PACKAGE RESOURCES VALIDATE OK");
}
