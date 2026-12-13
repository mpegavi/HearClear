//! Temporary measurement harness for the library-wide sweep. Run it with
//! `HEARCLEAR_BENCH_ROOT=/path/to/GameSub cargo test --lib bench_probe -- --nocapture`.
#![cfg(test)]

use crate::radio::Channel;
use std::time::Instant;

fn noise(seed: u64) -> Vec<f32> {
    let mut state = seed | 1;
    let mut out = Vec::new();
    while out.len() < 25909 {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let value = ((state >> 33) as f32 / u32::MAX as f32) * 2.0 - 1.0;
        // A little structure so the peak picker has something to pick.
        let tone = (out.len() as f32 * 0.05).sin() * 0.3;
        out.push(value * 0.2 + tone);
    }
    out
}

#[test]
fn measure_the_library_sweep() {
    let Ok(root) = std::env::var("HEARCLEAR_BENCH_ROOT") else {
        eprintln!("skip: HEARCLEAR_BENCH_ROOT is not set");
        return;
    };
    let started = Instant::now();
    let mut library =
        crate::library::Library::open(std::path::Path::new(&root), "zh-Hans", Channel::Music)
            .expect("the music library opens");
    eprintln!("open: {:?}", started.elapsed());
    let samples = noise(7);
    let density = library.config.density;

    let started = Instant::now();
    let hashes = crate::fingerprint::shared_hashes(&samples, density);
    eprintln!(
        "hashes: {} in {:?} ({} per frame)",
        hashes.len(),
        started.elapsed(),
        hashes.len() as f64 / (samples.len() as f64 / crate::fingerprint::HOP as f64)
    );

    // A second, different buffer: `shared_hashes` caches by content, so the
    // first call in a process is the only honest measurement of the cost.
    let cold = noise(9);
    let started = Instant::now();
    let cold_hashes = crate::fingerprint::shared_hashes(&cold, density);
    eprintln!(
        "cold hashes: {} in {:?}",
        cold_hashes.len(),
        started.elapsed()
    );

    let mut postings = Vec::new();
    let started = Instant::now();
    let mut rows = 0usize;
    let mut hits = 0usize;
    for &(_, hash) in hashes.iter() {
        library.postings(hash, &mut postings).expect("postings");
        rows += postings.len();
        if !postings.is_empty() {
            hits += 1;
        }
    }
    eprintln!(
        "sweep: {hits} hashes with rows, {rows} rows total, {:?}",
        started.elapsed()
    );

    let started = Instant::now();
    let mut buffer = Vec::new();
    for &(_, hash) in hashes.iter().take(200) {
        library.postings(hash, &mut buffer).expect("postings");
    }
    eprintln!("200 lookups: {:?}", started.elapsed());
}

/// The same sweep against a pack we built ourselves (sqlite backend) instead
/// of the upstream packer (compact backend). Run it with
/// `HEARCLEAR_BENCH_SQLITE=/path/to/dir cargo test --lib bench_probe -- --nocapture`.
#[test]
fn measure_the_sqlite_sweep() {
    let Ok(root) = std::env::var("HEARCLEAR_BENCH_SQLITE") else {
        eprintln!("skip: HEARCLEAR_BENCH_SQLITE is not set");
        return;
    };
    let mut library =
        crate::library::Library::open(std::path::Path::new(&root), "zh-Hans", Channel::Radio)
            .expect("the sqlite library opens");
    let samples = noise(7);
    let density = library.config.density;
    let hashes = crate::fingerprint::shared_hashes(&samples, density);

    let mut postings = Vec::new();
    for (label, cache_kib, mmap_bytes) in [
        ("old: 8 MB cache, no mmap", -8192i64, 0i64),
        ("default: 8 MB cache, mmap on", -8192, 1_073_741_824),
        ("tuned: 256 MB cache, mmap on", -262_144, 1_073_741_824),
    ] {
        library
            .tune_storage(cache_kib, mmap_bytes)
            .expect("tune the storage");
        // Warm the page cache the way a running session would.
        for &(_, hash) in hashes.iter() {
            library.postings(hash, &mut postings).expect("postings");
        }
        let started = Instant::now();
        let mut rows = 0usize;
        for &(_, hash) in hashes.iter() {
            library.postings(hash, &mut postings).expect("postings");
            rows += postings.len();
        }
        eprintln!("{label}: {rows} rows in {:?}", started.elapsed());
    }
}

/// The same sweep against the upstream NPC package. Run it with
/// `HEARCLEAR_BENCH_NPC=/path/to/dir cargo test --lib bench_probe -- --nocapture`.
#[test]
fn measure_the_npc_pack() {
    let Ok(root) = std::env::var("HEARCLEAR_BENCH_NPC") else {
        eprintln!("skip: HEARCLEAR_BENCH_NPC is not set");
        return;
    };
    let mut library =
        crate::library::Library::open(std::path::Path::new(&root), "zh-Hans", Channel::Npc)
            .expect("the npc library opens");
    eprintln!(
        "scope tracks: {}, tracks: {}, notice: {:?}",
        library.npc_scope.len(),
        library.tracks.len(),
        library.npc_notice
    );
    let samples = noise(11);
    let density = library.config.density;
    let hashes = crate::fingerprint::shared_hashes(&samples, density);
    let mut postings = Vec::new();
    let started = Instant::now();
    let mut rows = 0usize;
    let mut hits = 0usize;
    let mut tracks = std::collections::HashSet::new();
    for &(_, hash) in hashes.iter() {
        library.postings(hash, &mut postings).expect("postings");
        rows += postings.len();
        if !postings.is_empty() {
            hits += 1;
            for &(track, _) in postings.iter() {
                tracks.insert(track);
            }
        }
    }
    eprintln!(
        "npc sweep: {hits} hashes with rows, {rows} rows, {} distinct tracks, {:?}",
        tracks.len(),
        started.elapsed()
    );
}
