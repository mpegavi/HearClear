//! 联调测试：用真实 v2.2.5.9 完整版分卷验证 ZIP64 中央目录与资源清单的读取。
//!
//! 只有显式设置 `HEARCLEAR_LIVE_BUNDLE_TAG=v2.2.5.9` 才会访问网络，普通测试跳过。

use hearclear::{
    full_package::{self, BundlePart, RemoteArchive},
    release_catalog::{Catalog, Fetcher, Pack, Source},
    Result,
};
use std::process::Command;

const DOWNLOADS: &str = "https://github.com/liusihang/Veyra-LocalizationPlus/releases/download";

struct Curl;

impl Curl {
    fn run(&self, args: &[String]) -> Result<Vec<u8>> {
        let output = Command::new("curl")
            .args([
                "--disable",
                "--fail",
                "--silent",
                "--show-error",
                "--location",
                "--max-redirs",
                "8",
            ])
            .args(args)
            .output()?;
        if !output.status.success() {
            return Err(format!("curl 失败：{}", String::from_utf8_lossy(&output.stderr)).into());
        }
        Ok(output.stdout)
    }
}

impl Fetcher for Curl {
    fn get(&mut self, url: &str) -> Result<String> {
        Ok(String::from_utf8_lossy(&self.run(&[url.to_owned()])?).into_owned())
    }

    fn size(&mut self, url: &str) -> Result<Option<u64>> {
        let headers = self.run(&[
            "--head".to_owned(),
            "--max-time".to_owned(),
            "30".to_owned(),
            url.to_owned(),
        ])?;
        let text = String::from_utf8_lossy(&headers);
        Ok(text
            .lines()
            .filter_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.trim()
                    .eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<u64>().ok())
                    .flatten()
            })
            .last())
    }

    fn range(&mut self, url: &str, first: u64, last: u64) -> Result<Vec<u8>> {
        let expected = last - first + 1;
        let bytes = self.run(&[
            "--max-time".to_owned(),
            "120".to_owned(),
            "--max-filesize".to_owned(),
            expected.to_string(),
            "--range".to_owned(),
            format!("{first}-{last}"),
            url.to_owned(),
        ])?;
        if bytes.len() as u64 != expected {
            return Err(format!("分段长度不符：期望 {expected}，收到 {}", bytes.len()).into());
        }
        Ok(bytes)
    }
}

#[test]
fn the_live_full_package_catalog_is_readable_by_range() {
    let Ok(tag) = std::env::var("HEARCLEAR_LIVE_BUNDLE_TAG") else {
        return;
    };
    let version = tag.trim_start_matches('v');
    let mut fetcher = Curl;
    let mut parts = Vec::new();
    for index in 1..=3 {
        let name =
            format!("Veyra-LocalizationPlus-{version}-NVIDIA-Full-Windows-x64.zip.{index:03}");
        let url = format!("{DOWNLOADS}/{tag}/{name}");
        let size = fetcher.size(&url).unwrap().expect("分卷大小");
        parts.push(BundlePart { name, url, size });
    }
    let archive = RemoteArchive::open(&mut fetcher, &parts).expect("读取中央目录");
    assert!(archive.entries().len() > 4000);
    let document = archive
        .read_entry(&mut fetcher, "GameSub/resources.json")
        .expect("读取资源清单");
    let text = String::from_utf8(document).unwrap();
    assert!(text.contains("2026-12-07-snapmatic-mix-v1"), "{text}");
    assert!(text.contains("c9c53ff4116304484ac0b9423e689e4d6f33e620f801a46ae5db6e66f5bf2d25"));

    let police = full_package::pack_entries(archive.entries(), Pack::Police);
    let police_names: Vec<&str> = police.iter().map(|entry| entry.name.as_str()).collect();
    assert!(police_names.contains(&"GameSub/police/unified.tracks.sqlite"));
    assert!(police_names.contains(&"GameSub/police/reset-audio.sqlite"));
    assert!(police_names.contains(&"GameSub/languages/zh-Hans/police_unified.sqlite"));
    assert!(!police_names
        .iter()
        .any(|name| name.contains(".distribution")));
    let police_bytes: u64 = police.iter().map(|entry| entry.compressed).sum();
    assert!(
        (3_000_000_000..4_000_000_000).contains(&police_bytes),
        "警频资源压缩体积 {police_bytes}"
    );

    let radio = full_package::pack_entries(archive.entries(), Pack::Radio);
    assert_eq!(radio.len(), 10);

    // 抽查一个真实条目：读本地文件头并完整取出（约 250 字节的 engine.json）。
    let entry = archive
        .entry("GameSub/police/unified.engine.json")
        .expect("警频配置");
    let data = archive
        .read_entry(&mut fetcher, &entry.name)
        .expect("读取小文件");
    assert!(String::from_utf8_lossy(&data).contains("max_postings"));

    // 真实 deflate 条目走一遍「压缩分片 → 流式解压 → CRC 校验」。
    let offset = archive.data_offset(&mut fetcher, entry).unwrap();
    let compressed =
        full_package::read_span(&mut fetcher, &parts, offset, entry.compressed).unwrap();
    let dir = std::env::temp_dir().join(format!("hc-live-bundle-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let piece = dir.join("0");
    std::fs::write(&piece, &compressed).unwrap();
    let target = dir.join("engine.json");
    full_package::inflate_files(
        &[piece],
        entry.method,
        entry.uncompressed,
        entry.crc32,
        &target,
        &std::sync::atomic::AtomicBool::new(false),
    )
    .expect("解压真实条目");
    assert_eq!(std::fs::read(&target).unwrap(), data);
    let _ = std::fs::remove_dir_all(&dir);

    // 最大的警频数据跨分卷边界，按需下载时必须拆成多段 Range。
    let big = archive
        .entry("GameSub/police/unified.dct.packets.bin")
        .expect("dct packets");
    let big_offset = archive.data_offset(&mut fetcher, big).unwrap();
    let pieces = full_package::range_pieces(&parts, big_offset, big.compressed).unwrap();
    assert!(pieces.len() >= 2, "跨分卷条目应当拆成多段");
}

#[test]
fn the_live_catalog_offers_the_updated_police_pack_from_the_full_package() {
    let Ok(tag) = std::env::var("HEARCLEAR_LIVE_BUNDLE_TAG") else {
        return;
    };
    let mut fetcher = Curl;
    let catalog = Catalog::check(&mut fetcher, None);
    assert!(!catalog.offline, "status: {:?}", catalog.status);
    let bundle = catalog.bundle.as_ref().expect("完整包");
    assert_eq!(bundle.tag, tag);
    // 上游会继续发新的完整版（v2.2.5.9 之后是 v2.2.6.1），只要求不早于
    // 最早带独立警频库的那个版本，具体哪天由上游决定。
    assert!(
        bundle
            .published
            .as_deref()
            .is_some_and(|date| date >= "2026-12-16"),
        "完整包发布日 {:?}",
        bundle.published
    );
    for pack in [Pack::Radio, Pack::Music, Pack::Npc] {
        let download = catalog.get(pack).expect("独立数据库包");
        assert_eq!(download.version.to_string(), "2026.12.7");
        assert_eq!(download.source, Source::Independent);
    }
    let police = catalog.get(Pack::Police).expect("警频包");
    assert!(matches!(police.source, Source::Bundle { .. }));
    assert!(
        police
            .published
            .as_deref()
            .is_some_and(|date| date >= "2026-12-16"),
        "警频完整包发布日 {:?}",
        police.published
    );
    assert_eq!(
        police.revision.as_deref(),
        Some("c9c53ff4116304484ac0b9423e689e4d6f33e620f801a46ae5db6e66f5bf2d25")
    );
    let size = police.size.unwrap();
    assert!(
        (3_000_000_000..4_000_000_000).contains(&size),
        "完整包警频体积 {size}"
    );
    assert!(catalog.upgrade.is_none(), "旧增量补丁应被完整包取代");
}
