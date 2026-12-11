//! The NPC lane searches on its own channel thread. Upstream hands those
//! 125 ms startup ticks to a worker, but our vote is single-window: on a worker
//! there is no lock and therefore no `npc_scope`, so the votes spread over the
//! whole library and nothing reaches the floor (two releases' worth of field
//! logs: 288 windows, 288 `no_candidate`). This drives the channel thread
//! through a real library and expects the line to anchor.

use hearclear::{
    benchmark::Labels,
    builder::write_channel_fixture,
    radio::{Channel, Radio},
    wav::Wav,
};
use std::fs;

#[test]
fn a_finished_npc_search_reaches_the_player() {
    // Generous on purpose: a loaded CI box may take seconds on a cold start,
    // and this asserts "the result is delivered", not "it is delivered fast".
    const PATIENCE: f64 = 14.0;
    let dir = std::env::temp_dir().join(format!("hearclear-npc-discovery-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    write_channel_fixture(&dir, Channel::Npc, 4, 3.0).expect("fixture builds");

    let labels: Labels =
        serde_json::from_str(&fs::read_to_string(dir.join("labels.json")).unwrap()).unwrap();
    let radio = Radio::open_channel(&dir, "zh-Hans", Channel::Npc).expect("npc library opens");
    let mut wav = Wav::open(&dir.join("fixture.wav")).expect("wav opens");
    let mut stream = radio.stream(wav.rate).expect("stream opens");

    // 250 ms at a time, the way the capture thread hands audio over.
    let step = (wav.rate / 4).max(1) as usize;
    let mut samples = Vec::new();
    let mut cursor = 0u64;
    let mut locked_at: Vec<Option<f64>> = vec![None; labels.regions.len()];
    let mut detail = String::new();
    loop {
        wav.read(&mut samples, step).unwrap();
        if samples.is_empty() {
            break;
        }
        cursor += samples.len() as u64;
        let time = cursor as f64 / f64::from(wav.rate);
        stream.push(&samples, time).unwrap();
        if let Some(index) = labels.at(time) {
            if stream.locked(time).is_some() {
                locked_at[index].get_or_insert(time);
            }
        }
        detail = stream.diagnostics();
        if time > PATIENCE && locked_at.iter().any(Option::is_some) {
            break;
        }
    }

    let found: Vec<usize> = locked_at
        .iter()
        .enumerate()
        .filter_map(|(index, at)| at.map(|_| index))
        .collect();
    assert!(
        !found.is_empty(),
        "the npc search never reached the player in {PATIENCE:.0}s of audio; {detail}"
    );
    // 别再把检索搬回发现线程：那边没有锁定范围，票数摊平，一窗都过不了门槛。
    assert!(
        !detail.contains("discovery"),
        "the npc lane grew a search thread again: {detail}"
    );
    // 整库查询必须真的在投票：查出来的哈希要落到锚点上，而不是「一票都没凑到」。
    let anchors = detail
        .split("anchors ")
        .nth(1)
        .and_then(|tail| tail.split_whitespace().next())
        .and_then(|count| count.parse::<u64>().ok())
        .unwrap_or(0);
    assert!(
        anchors > 0,
        "the npc query produced no anchors at all: {detail}"
    );
}
