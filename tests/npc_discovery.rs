//! The NPC lane searches on its own thread, like upstream: the 125 ms startup
//! tick hands its window to a worker that scans the whole library, and the
//! channel thread only re-checks what comes back against a reference. This
//! drives a real search thread through a real library and expects the line to
//! anchor — and that the job carries the scene it was captured in, without
//! which the votes spread and no window reaches the floor.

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
    // 上游的补充扫描只在 precision 模式里存在（`multi.py:107/221`）。
    stream.set_npc_mode(hearclear::NpcMode::Precision);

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
    // 扫描必须在 worker 上跑：本线程自己扫出来的锚点说明 125 ms 拍又回去干重活了。
    assert!(
        detail.contains("discovery"),
        "search thread missing: {detail}"
    );
    // 整库查询得真的投出票来（`anchors 0` 是哈希空间对不上，不是票不够）。
    let count = |field: &str| {
        detail
            .split(field)
            .nth(1)
            .and_then(|tail| tail.split_whitespace().next())
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(0)
    };
    assert!(count("anchors ") > 0, "no anchors at all: {detail}");
    // 而且 worker 的候选要被本线程用参考峰认下来，才算走到屏幕上。
    assert!(
        count("confirmed ") > 0,
        "the worker never handed back a candidate the channel thread confirmed: {detail}"
    );
    // 锚定之后会话层接手：它领先时本轨直接确认，不再整库扫（`led` 计数）。
    let after = stream.diagnostics();
    let led = after
        .split("led ")
        .nth(1)
        .and_then(|tail| tail.split_whitespace().next())
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0);
    assert!(
        led > 0,
        "the session never took over after the anchor: {after}"
    );
}
