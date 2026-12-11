//! The NPC lane searches on its own thread too, like upstream: the 125 ms
//! startup tick hands its window to a worker that scans the whole library, and
//! the player thread only re-checks what comes back against a reference. This
//! drives a real search thread through a real library and expects the line to
//! anchor — the path that used to stand still because the tick only re-checked
//! a seed it never had.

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
    // The scan has to have run on the search thread: a line anchor produced
    // locally would mean the 125 ms tick is back to searching by itself.
    assert!(detail.contains("discovery"), "search thread missing: {detail}");
    // And the confirmation path has to have been exercised: the worker nominates,
    // the player thread re-checks the reference and only then anchors.
    let confirmed = detail
        .split("confirmed ")
        .nth(1)
        .and_then(|tail| tail.split_whitespace().next())
        .and_then(|count| count.parse::<u64>().ok())
        .unwrap_or(0);
    assert!(
        confirmed > 0,
        "the worker never handed back a candidate the player thread confirmed: {detail}"
    );
}
