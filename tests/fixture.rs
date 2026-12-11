//! Proves a baked fixture scores cleanly through the real matcher, with no
//! external recording. If this ever goes red, recognition regressed.

use hearclear::{
    benchmark::{score_at, Labels, Outcome},
    builder::write_fixture,
    radio::Radio,
    wav::Wav,
};
use std::fs;

#[test]
fn the_baked_fixture_scores_cleanly_through_the_matcher() {
    let dir = std::env::temp_dir().join(format!("hearclear-fixture-gate-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    write_fixture(&dir, 4, 3.0).expect("fixture builds");

    let labels: Labels =
        serde_json::from_str(&fs::read_to_string(dir.join("labels.json")).unwrap()).unwrap();
    let radio = Radio::open(&dir, "zh-Hans").expect("library opens");
    let mut wav = Wav::open(&dir.join("fixture.wav")).expect("wav opens");
    let mut stream = radio.stream(wav.rate).expect("stream opens");

    let mut samples = Vec::new();
    let mut cursor = 0u64;
    let mut correct = 0u64;
    let mut wrong = 0u64;
    loop {
        wav.read(&mut samples, (wav.rate / 20).max(1) as usize).unwrap();
        if samples.is_empty() {
            break;
        }
        cursor += samples.len() as u64;
        let time = cursor as f64 / f64::from(wav.rate);
        stream.push(&samples, time).unwrap();
        let Some(index) = labels.at(time) else { continue };
        let locked = stream.locked(time);
        let observed = locked.as_ref().map(|(id, position)| (id.as_str(), *position));
        match score_at(&labels.regions[index], time, observed) {
            Outcome::Correct => correct += 1,
            Outcome::Unlabelled => {}
            _ => wrong += 1,
        }
    }
    assert!(correct > 0, "nothing scored");
    assert_eq!(wrong, 0, "{wrong} wrong ticks out of {correct} correct");
    let _ = fs::remove_dir_all(dir);
}
