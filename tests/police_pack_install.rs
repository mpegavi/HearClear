use hearclear::radio::{Channel, Radio};
use hearclear::resource_prepare;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use zip::ZipArchive;

use hearclear::resource_prepare::{POLICE_CORE, POLICE_OPTIONAL, POLICE_PACKED};

fn listed(list: &[&str], stem: &str) -> Vec<String> {
    list.iter().map(|t| t.replace("{stem}", stem)).collect()
}

fn extract(zip: &mut ZipArchive<File>, ready: &Path, name: &str) -> Result<(), String> {
    let target = ready.join(name);
    let mut entry = zip
        .by_name(&format!("GameSub/{name}"))
        .map_err(|e| format!("by_name GameSub/{name}: {e}"))?;
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    }
    let mut out = File::create(&target).map_err(|e| format!("create {}: {e}", target.display()))?;
    std::io::copy(&mut entry, &mut out).map_err(|e| format!("copy {}: {e}", target.display()))?;
    Ok(())
}

#[test]
fn police_pack_install() {
    let Ok(zip_path) = std::env::var("HEARCLEAR_POLICE_PACK") else {
        eprintln!("HEARCLEAR_POLICE_PACK not set; skipping");
        return;
    };
    let root: PathBuf = std::env::temp_dir().join(format!("scratch-police-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ready = root.join("ready");
    fs::create_dir_all(&ready).unwrap();
    let mut zip = ZipArchive::new(File::open(&zip_path).unwrap()).unwrap();
    let mut names: Vec<String> = listed(&POLICE_CORE, "unified");
    names.extend(listed(&POLICE_PACKED, "unified"));
    for n in names.clone() {
        extract(&mut zip, &ready, &n).unwrap_or_else(|e| panic!("{e}"));
    }
    for t in listed(&POLICE_OPTIONAL, "unified") {
        if zip.file_names().any(|c| c == format!("GameSub/{t}")) {
            extract(&mut zip, &ready, &t).unwrap_or_else(|e| panic!("{e}"));
        }
    }
    drop(zip);
    eprintln!("extracted {} files", names.len());
    let cancel = AtomicBool::new(false);
    resource_prepare::restore_police(&ready, &cancel, &|s| eprintln!("  {s}"))
        .unwrap_or_else(|e| panic!("restore_police: {e}"));
    fs::remove_dir_all(ready.join(".distribution")).unwrap();
    fs::remove_file(ready.join("prepare-needed.txt")).unwrap();
    let entry = serde_json::json!({
        "id": "police_unified",
        "backend": "police_unified",
        "database": "police/unified.tracks.sqlite",
        "index": "police/unified.postings.index.json",
        "templates": "police/unified.dct.templates.json",
        "police_metadata": "police/police-metadata.sqlite",
        "config": "police/unified.engine.json",
        "subtitles": {"default": "police/unified.subtitles.zh-Hans.sqlite"},
        "spectral_templates": "police/unified.spectral.templates.json",
        "track_index": "police/unified.track-postings.index.json"
    });
    let manifest = serde_json::json!({"version": 1, "distribution_version": "2026.12.7", "resources": [entry]});
    let mut f = File::create(ready.join("resources.json")).unwrap();
    serde_json::to_writer_pretty(&mut f, &manifest).unwrap();
    writeln!(f).unwrap();
    drop(f);
    Radio::validate_installed(&ready, "zh-Hans", Channel::Police)
        .unwrap_or_else(|e| panic!("validate: {e}"));
    eprintln!("VALIDATE OK");
}
