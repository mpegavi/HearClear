//! The police channel is the only one that searches on its own thread. A search
//! that finishes more than a poll interval later used to be thrown away and the
//! same window submitted again, so nothing ever reached the player. This drives
//! a real search thread through a real library and expects a caption to land.

use hearclear::{
    benchmark::Labels,
    builder::write_channel_fixture,
    radio::{Channel, Radio},
    wav::Wav,
};
use std::fs;

#[test]
fn a_finished_police_search_reaches_the_player() {
    // Generous on purpose: a loaded CI box may take seconds on a cold start,
    // and this asserts "the result is delivered", not "it is delivered fast".
    const PATIENCE: f64 = 14.0;
    let dir =
        std::env::temp_dir().join(format!("hearclear-police-discovery-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    write_channel_fixture(&dir, Channel::Police, 4, 3.0).expect("fixture builds");

    let labels: Labels =
        serde_json::from_str(&fs::read_to_string(dir.join("labels.json")).unwrap()).unwrap();
    let radio =
        Radio::open_channel(&dir, "zh-Hans", Channel::Police).expect("police library opens");
    let mut wav = Wav::open(&dir.join("fixture.wav")).expect("wav opens");
    let mut stream = radio.stream(wav.rate).expect("stream opens");

    // The game hands the plugin 250 ms of audio at a time; feed it the same way
    // rather than in one burst, so the throttle sees the cadence it expects.
    let step = (wav.rate / 4).max(1) as usize;
    let mut samples = Vec::new();
    let mut cursor = 0u64;
    let mut locked_at: Vec<Option<f64>> = vec![None; labels.regions.len()];
    let mut detail = String::new();
    let mut notices: Vec<String> = Vec::new();
    loop {
        wav.read(&mut samples, step).unwrap();
        if samples.is_empty() {
            break;
        }
        cursor += samples.len() as u64;
        let time = cursor as f64 / f64::from(wav.rate);
        stream.push(&samples, time).unwrap();
        if let Some(index) = labels.at(time) {
            if let Some((_, position)) = stream.locked(time) {
                locked_at[index].get_or_insert(time);
                let _ = position;
            }
        }
        notices.extend(stream.take_notices());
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
        "the police search never reached the player in {PATIENCE:.0}s of audio; {detail}"
    );
    // The search side must actually have run, otherwise "delivered" would only
    // mean the in-thread fallback did the work.
    assert!(
        detail.contains("discovery"),
        "search thread missing: {detail}"
    );
    // Falling back to landmark-only has to be announced: the police channel is
    // supposed to confirm against a waveform reference, and a user whose bank
    // failed to load needs to see the difference in the log.
    assert!(
        notices
            .iter()
            .any(|notice| notice.contains("landmark only")),
        "silent degradation, notices were {notices:?}"
    );
}
