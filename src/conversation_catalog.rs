//! Script-constrained NPC completion from the conversation catalog.
//!
//! A topic is an ordered list of slots. Each slot names the contexts whose clips
//! can fill it, so the clip after a known line is a small closed set. Only a
//! reply the catalog names without ambiguity is ever proposed.
//!
//! The state machine below follows upstream `conversation_completion.py`'s
//! `ConversationState`: observed matches advance scenes `(topic, position)` and
//! keep speaker-voice constraints across slots; candidates cover the next three
//! slots of every live scene; prediction only crosses to the immediate next slot
//! when the role changes (same-speaker follow-ups are never guessed).

use crate::{library::Track, Result};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Slot {
    pub role: String,
    pub contexts: Vec<String>,
}

/// One slot placement of a clip: `(topic, position, role, voice)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Placement {
    pub topic: usize,
    pub position: usize,
    pub role: String,
    pub voice: String,
}

/// Which topic slot a conversation is at, and the voices already bound to each
/// role along the way. Equal placements merge their voice aliases rather than
/// choosing one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Scene {
    pub topic: usize,
    pub position: usize,
    pub voices: BTreeMap<String, BTreeSet<String>>,
}

#[derive(Clone, Debug)]
pub(crate) struct Anchor {
    pub audio_id: String,
    pub origin: f64,
    pub observed_at: f64,
    pub duration: f64,
}

/// Per-channel conversation scene state (upstream `ConversationState`).
#[derive(Clone, Debug, Default)]
pub(crate) struct ConversationState {
    pub scenes: Vec<Scene>,
    pub used_bridge: bool,
    pub suspended: bool,
    pub serial: u64,
    pub anchor: Option<Anchor>,
}

impl ConversationState {
    const MEMORY: f64 = 12.0;
    const MAX_CANDIDATES: usize = 256;

    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    pub(crate) fn live(&self, now: f64) -> bool {
        self.anchor
            .as_ref()
            .is_some_and(|anchor| (0.0..=Self::MEMORY).contains(&(now - anchor.observed_at)))
    }

    /// Record one accepted NPC match. `possible` is the clip set the scoped
    /// matcher resolved (acoustic variants with equal text), in which case the
    /// exact clips' placements are used instead of the whole acoustic group.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn observe(
        &mut self,
        catalog: &Catalog,
        track: i64,
        audio_id: &str,
        origin: f64,
        observed_at: f64,
        duration: f64,
        possible: Option<&[i64]>,
        jump: f64,
    ) {
        let placements: Vec<Placement> = match possible {
            Some(ids) if !ids.is_empty() => ids
                .iter()
                .flat_map(|id| catalog.clip_placements_for(*id).iter().cloned())
                .collect(),
            _ => catalog.placements_for(track).to_vec(),
        };
        let mut continuing: Vec<Scene> = Vec::new();
        for scene in &self.scenes {
            for placement in &placements {
                if placement.topic != scene.topic || placement.position < scene.position {
                    continue;
                }
                if let Some(allowed) = scene.voices.get(&placement.role) {
                    if !allowed.is_empty() && !allowed.contains(&placement.voice) {
                        continue;
                    }
                }
                let mut voices = scene.voices.clone();
                let mut bound = BTreeSet::new();
                bound.insert(placement.voice.clone());
                voices.insert(placement.role.clone(), bound);
                continuing.push(Scene {
                    topic: placement.topic,
                    position: placement.position,
                    voices,
                });
            }
        }
        if continuing.is_empty() {
            for placement in &placements {
                let mut voices = BTreeMap::new();
                let mut bound = BTreeSet::new();
                bound.insert(placement.voice.clone());
                voices.insert(placement.role.clone(), bound);
                continuing.push(Scene {
                    topic: placement.topic,
                    position: placement.position,
                    voices,
                });
            }
        }
        let mut merged: BTreeMap<(usize, usize), Scene> = BTreeMap::new();
        for scene in continuing {
            let key = (scene.topic, scene.position);
            if let Some(existing) = merged.get_mut(&key) {
                for (role, voices) in scene.voices {
                    existing.voices.entry(role).or_default().extend(voices);
                }
            } else {
                merged.insert(key, scene);
            }
        }
        self.scenes = if merged.len() <= 64 {
            merged.into_values().collect()
        } else {
            Vec::new()
        };
        let new_play = match &self.anchor {
            None => true,
            Some(old) => old.audio_id != audio_id || (origin - old.origin).abs() > jump,
        };
        if new_play {
            self.used_bridge = false;
            self.serial = self.serial.wrapping_add(1);
        }
        self.anchor = Some(Anchor {
            audio_id: audio_id.to_string(),
            origin,
            observed_at,
            duration,
        });
        self.suspended = false;
    }

    /// Clips that can fill `position` of `scene`, filtered by the voices bound
    /// to that slot's role.
    pub(crate) fn choices(
        &self,
        catalog: &Catalog,
        scene: &Scene,
        position: usize,
    ) -> BTreeSet<i64> {
        let mut result = BTreeSet::new();
        let Some(slots) = catalog.topics.get(scene.topic) else {
            return result;
        };
        let Some(slot) = slots.get(position) else {
            return result;
        };
        let allowed = scene.voices.get(&slot.role);
        for context in &slot.contexts {
            for &track in catalog.contexts.get(context).into_iter().flatten() {
                if let Some(allowed) = allowed {
                    if !allowed.is_empty()
                        && !allowed.contains(catalog.voice_of(track).unwrap_or(""))
                    {
                        continue;
                    }
                }
                result.insert(track);
            }
        }
        result
    }

    /// Every clip that can fill the next three slots of any live scene.
    pub(crate) fn candidates(&self, catalog: &Catalog, now: f64) -> BTreeSet<i64> {
        if !self.live(now) {
            return BTreeSet::new();
        }
        let mut result = BTreeSet::new();
        for scene in &self.scenes {
            for index in scene.position..scene.position + 3 {
                result.extend(self.choices(catalog, scene, index));
            }
        }
        if result.len() <= Self::MAX_CANDIDATES {
            result
        } else {
            BTreeSet::new()
        }
    }

    pub(crate) fn quiet(&mut self, now: f64) {
        if let Some(anchor) = &self.anchor {
            let expected_end = anchor.origin + anchor.duration;
            if now < expected_end - 0.15 {
                self.suspended = true;
            }
        }
    }

    /// Candidate clip set for a catalog prediction, or `None` when any scene
    /// has no next slot, the next slot repeats the speaker's role, or the
    /// union exceeds 256 clips.
    pub(crate) fn prediction_ids(&self, catalog: &Catalog) -> Option<BTreeSet<i64>> {
        if self.scenes.is_empty() {
            return None;
        }
        let mut ids = BTreeSet::new();
        for scene in &self.scenes {
            let slots = catalog.topics.get(scene.topic)?;
            let index = scene.position + 1;
            if index >= slots.len() {
                return None;
            }
            if slots[index].role == slots.get(scene.position)?.role {
                return None;
            }
            let choices = self.choices(catalog, scene, index);
            if choices.is_empty() {
                return None;
            }
            ids.extend(choices);
        }
        (ids.len() <= Self::MAX_CANDIDATES).then_some(ids)
    }
}

pub(crate) struct Catalog {
    topics: Vec<Vec<Slot>>,
    /// Context name to the tracks whose clip is in that context.
    contexts: HashMap<String, Vec<i64>>,
    /// Track to the voice the catalog binds to it.
    voices: HashMap<i64, String>,
    /// Track to the acoustic source it aliases, when they differ.
    acoustic: HashMap<i64, i64>,
    /// Exact clip placements (upstream `clip_placements`), used when the
    /// scoped matcher resolved a set of text-identical acoustic variants.
    clip_placements: HashMap<i64, Vec<Placement>>,
    /// Placements keyed by acoustic source (upstream `placements`), used for a
    /// single observed acoustic match.
    placements: HashMap<i64, Vec<Placement>>,
}

impl Catalog {
    pub(crate) fn load(
        path: &std::path::Path,
        tracks: &HashMap<i64, Track>,
        resource_id: Option<&str>,
        audio_revision: Option<&str>,
    ) -> Result<Self> {
        let document: Value = crate::library::read_json(path)?;
        if document["version"] != 1 {
            return Err("Unsupported NPC conversation catalog".into());
        }
        for (key, expected) in [
            ("resource_id", resource_id),
            ("audio_revision", audio_revision),
        ] {
            let Some(expected) = expected.filter(|value| !value.is_empty()) else {
                return Err(format!("Conversation {key} differs from audio resource").into());
            };
            if document[key].as_str() != Some(expected) {
                return Err(format!("Conversation {key} differs from audio resource").into());
            }
        }
        let mut by_id = HashMap::<&str, i64>::new();
        for (track, info) in tracks {
            by_id.insert(info.id.as_str(), *track);
        }
        let mut contexts = HashMap::<String, Vec<i64>>::new();
        let mut voices = HashMap::<i64, String>::new();
        let mut acoustic = HashMap::<i64, i64>::new();
        let clips = document["clips"]
            .as_object()
            .ok_or("NPC catalog has no clips")?;
        if clips.len() != by_id.len() || clips.keys().any(|id| !by_id.contains_key(id.as_str())) {
            return Err("Conversation audio IDs differ from audio resource".into());
        }
        for (audio_id, clip) in clips {
            let track = *by_id
                .get(audio_id.as_str())
                .ok_or("Conversation audio IDs differ from audio resource")?;
            let acoustic_id = clip["acoustic_id"]
                .as_str()
                .ok_or("Unknown acoustic alias in conversation catalog")?;
            let source = *by_id
                .get(acoustic_id)
                .ok_or("Unknown acoustic alias in conversation catalog")?;
            if source != track {
                acoustic.insert(track, source);
            }
            let context = clip["context"]
                .as_str()
                .ok_or("Conversation clip has no context")?;
            contexts.entry(context.to_string()).or_default().push(track);
            let voice = clip["voice"]
                .as_str()
                .ok_or("Conversation clip has no voice")?;
            voices.insert(track, voice.to_string());
        }
        for members in contexts.values_mut() {
            members.sort_unstable();
            members.dedup();
        }
        let mut topics = Vec::new();
        let mut clip_placements = HashMap::<i64, Vec<Placement>>::new();
        for (topic, row) in document["topics"]
            .as_array()
            .ok_or("NPC catalog has no topics")?
            .iter()
            .enumerate()
        {
            let slots: Vec<Slot> = row["slots"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|slot| Slot {
                    role: slot["role"].as_str().unwrap_or_default().to_string(),
                    contexts: slot["contexts"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect(),
                })
                .collect();
            if let Some(array) = row["slots"].as_array() {
                for (index, slot) in array.iter().enumerate() {
                    if slot["number"].as_i64() != Some((index + 1) as i64) {
                        return Err("Conversation slots must be consecutive".into());
                    }
                }
            }
            for (index, slot) in slots.iter().enumerate() {
                for context in &slot.contexts {
                    for &track in contexts.get(context).into_iter().flatten() {
                        let voice = voices.get(&track).cloned().unwrap_or_default();
                        clip_placements.entry(track).or_default().push(Placement {
                            topic,
                            position: index,
                            role: slot.role.clone(),
                            voice,
                        });
                    }
                }
            }
            topics.push(slots);
        }
        let mut placements = HashMap::<i64, Vec<Placement>>::new();
        for (&track, list) in &clip_placements {
            let source = acoustic.get(&track).copied().unwrap_or(track);
            placements
                .entry(source)
                .or_default()
                .extend(list.iter().cloned());
        }
        Ok(Self {
            topics,
            contexts,
            voices,
            acoustic,
            clip_placements,
            placements,
        })
    }

    pub(crate) fn clip_placements_for(&self, track: i64) -> &[Placement] {
        self.clip_placements
            .get(&track)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub(crate) fn placements_for(&self, track: i64) -> &[Placement] {
        let source = self.acoustic(track);
        self.placements
            .get(&source)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// 这句是不是一场对话的开场句：位置 0，而且同一个话题里没有别的槽位共用
    /// 这句（两个位置共用同一句池的双向闲聊，每句都是位置 0，不算开场）。
    pub(crate) fn opens_topic(&self, track: i64, placement: &Placement) -> bool {
        placement.position == 0
            && self
                .placements_for(track)
                .iter()
                .filter(|other| other.topic == placement.topic)
                .count()
                == 1
    }

    fn voice_of(&self, track: i64) -> Option<&str> {
        self.voices.get(&track).map(String::as_str)
    }

    /// Tracks that can say the next slot after `track`.
    ///
    /// `None` means the catalog does not name a single reply: a same-speaker
    /// follow-up, or two topics that disagree about what comes next.
    /// Every track that shares one acoustic source with `track`.
    ///
    /// The catalog lets a line reuse another clip's audio with different text
    /// (`acoustic_id`). Those variants are acoustically identical, so a matcher
    /// cannot tell them apart — only their text can. This returns the whole
    /// equivalence class so callers can refuse a match whose sibling variants
    /// say something different (upstream's `consensus`).
    pub(crate) fn acoustic_group(&self, track: i64) -> Vec<i64> {
        let source = *self.acoustic.get(&track).unwrap_or(&track);
        let mut group: Vec<i64> = self
            .acoustic
            .iter()
            .filter(|(_, mapped)| **mapped == source)
            .map(|(member, _)| *member)
            .collect();
        group.push(source);
        group.sort_unstable();
        group.dedup();
        group
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn replies(&self, track: i64) -> Option<Vec<i64>> {
        let placements = self.placements_for(track);
        if placements.is_empty() {
            return None;
        }
        let mut chosen: Option<Vec<i64>> = None;
        for placement in placements {
            let slots = self.topics.get(placement.topic)?;
            let here = slots.get(placement.position)?;
            let there = slots.get(placement.position + 1)?;
            // A same-speaker follow-up is not a reply.
            if there.role == here.role {
                return None;
            }
            let mut ids = Vec::new();
            for context in &there.contexts {
                for candidate in self.contexts.get(context).into_iter().flatten() {
                    ids.push(*candidate);
                }
            }
            ids.sort_unstable();
            ids.dedup();
            if ids.is_empty() {
                return None;
            }
            match &chosen {
                Some(previous) if *previous != ids => return None,
                Some(_) => {}
                None => chosen = Some(ids),
            }
        }
        chosen
    }

    /// The acoustic source a catalog alias resolves to.
    pub(crate) fn acoustic(&self, track: i64) -> i64 {
        self.acoustic.get(&track).copied().unwrap_or(track)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn load(document: Value, ids: &[&str]) -> Catalog {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        let tracks = ids
            .iter()
            .enumerate()
            .map(|(index, id)| {
                (
                    index as i64,
                    Track {
                        id: (*id).into(),
                        duration: 1.0,
                    },
                )
            })
            .collect();
        let path = std::env::temp_dir().join(format!(
            "hearclear-conversation-{}-{}.json",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        let mut document = document;
        document["resource_id"] = json!("synthetic-fixture");
        document["audio_revision"] = json!("1");
        std::fs::write(&path, document.to_string()).unwrap();
        let catalog = Catalog::load(&path, &tracks, Some("synthetic-fixture"), Some("1")).unwrap();
        let _ = std::fs::remove_file(&path);
        catalog
    }

    fn clips(entries: &[(&str, &str, &str)]) -> Value {
        let map: serde_json::Map<String, Value> = entries
            .iter()
            .map(|(id, context, voice)| {
                (
                    (*id).to_string(),
                    json!({"acoustic_id": id, "context": context, "voice": voice}),
                )
            })
            .collect();
        Value::Object(map)
    }

    fn raw_load(document: Value, ids: &[&str]) -> Result<Catalog> {
        static SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let tracks = ids
            .iter()
            .enumerate()
            .map(|(index, id)| {
                (
                    index as i64,
                    Track {
                        id: (*id).into(),
                        duration: 1.0,
                    },
                )
            })
            .collect();
        let path = std::env::temp_dir().join(format!(
            "hearclear-conversation-strict-{}-{}.json",
            std::process::id(),
            SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::write(&path, document.to_string()).unwrap();
        let result = Catalog::load(&path, &tracks, Some("res"), Some("rev"));
        let _ = std::fs::remove_file(&path);
        result
    }

    #[test]
    fn catalog_requires_matching_resource_identity_and_exact_clip_set() {
        let base = || {
            json!({
                "version": 1,
                "resource_id": "res",
                "audio_revision": "rev",
                "clips": {
                    "a": {"acoustic_id": "a", "context": "c", "voice": "v"}
                },
                "topics": []
            })
        };
        assert!(raw_load(base(), &["a"]).is_ok());
        let mut wrong_resource = base();
        wrong_resource["resource_id"] = json!("other");
        assert!(raw_load(wrong_resource, &["a"]).is_err());
        let mut wrong_revision = base();
        wrong_revision["audio_revision"] = json!("2");
        assert!(raw_load(wrong_revision, &["a"]).is_err());
        let mut missing_meta = base();
        missing_meta.as_object_mut().unwrap().remove("resource_id");
        assert!(raw_load(missing_meta, &["a"]).is_err());
        // Exact clip set: missing and extra clips both refuse.
        assert!(raw_load(base(), &["a", "b"]).is_err());
        let mut extra = base();
        extra["clips"]["b"] = json!({"acoustic_id": "b", "context": "c", "voice": "v"});
        assert!(raw_load(extra, &["a"]).is_err());
        // Unknown acoustic alias refuses.
        let mut unknown = base();
        unknown["clips"]["a"]["acoustic_id"] = json!("missing");
        assert!(raw_load(unknown, &["a"]).is_err());
    }

    #[test]
    fn the_next_slot_lists_only_other_voices() {
        let catalog = load(
            json!({
                "version": 1,
                "clips": clips(&[
                    ("setup", "greet", "ann"),
                    ("reply-a", "answer", "bob"),
                    ("reply-b", "answer", "bob")
                ]),
                "topics": [{"id": "greeting", "slots": [
                    {"number": 1, "role": "greeter", "contexts": ["greet"]},
                    {"number": 2, "role": "responder", "contexts": ["answer"]}
                ]}]
            }),
            &["setup", "reply-a", "reply-b"],
        );
        assert_eq!(catalog.replies(0), Some(vec![1, 2]));
        // A reply has nothing after it.
        assert_eq!(catalog.replies(1), None);
    }

    #[test]
    fn a_same_speaker_follow_up_is_not_a_reply() {
        let catalog = load(
            json!({
                "version": 1,
                "clips": clips(&[("one", "setup", "ann"), ("two", "same", "ann")]),
                "topics": [{"id": "monologue", "slots": [
                    {"number": 1, "role": "speaker", "contexts": ["setup"]},
                    {"number": 2, "role": "speaker", "contexts": ["same"]}
                ]}]
            }),
            &["one", "two"],
        );
        assert_eq!(catalog.replies(0), None);
    }

    #[test]
    fn two_topics_that_disagree_about_the_next_line_refuse() {
        let catalog = load(
            json!({
                "version": 1,
                "clips": clips(&[
                    ("setup", "shared", "ann"),
                    ("answer-a", "answer-a", "bob"),
                    ("answer-b", "answer-b", "bob")
                ]),
                "topics": [
                    {"id": "one", "slots": [
                        {"number": 1, "role": "greeter", "contexts": ["shared"]},
                        {"number": 2, "role": "responder", "contexts": ["answer-a"]}
                    ]},
                    {"id": "two", "slots": [
                        {"number": 1, "role": "greeter", "contexts": ["shared"]},
                        {"number": 2, "role": "responder", "contexts": ["answer-b"]}
                    ]}
                ]
            }),
            &["setup", "answer-a", "answer-b"],
        );
        assert_eq!(catalog.replies(0), None);
    }

    #[test]
    fn acoustic_group_collects_variants_that_share_one_source() {
        let document = json!({
            "version": 1,
            "clips": {
                "base": {"acoustic_id": "base", "context": "greet", "voice": "ann"},
                "variant": {"acoustic_id": "base", "context": "greet", "voice": "ann"},
                "other": {"acoustic_id": "other", "context": "greet", "voice": "bob"}
            },
            "topics": []
        });
        let catalog = load(document, &["base", "variant", "other"]);
        assert_eq!(catalog.acoustic_group(0), vec![0, 1]);
        assert_eq!(catalog.acoustic_group(1), vec![0, 1]);
        assert_eq!(catalog.acoustic_group(2), vec![2]);
    }

    fn dialogue_catalog() -> Catalog {
        load(
            json!({
                "version": 1,
                "clips": clips(&[
                    ("setup", "greet", "ann"),
                    ("reply", "answer", "bob"),
                    ("greet-ann", "greet2", "ann"),
                    ("greet-bob", "greet2", "bob"),
                    ("answer-bob", "answer2", "bob"),
                    ("answer-carol", "answer2", "carol")
                ]),
                "topics": [{"id": "chat", "slots": [
                    {"number": 1, "role": "greeter", "contexts": ["greet"]},
                    {"number": 2, "role": "responder", "contexts": ["answer"]},
                    {"number": 3, "role": "greeter", "contexts": ["greet2"]},
                    {"number": 4, "role": "responder", "contexts": ["answer2"]}
                ]}]
            }),
            &[
                "setup",
                "reply",
                "greet-ann",
                "greet-bob",
                "answer-bob",
                "answer-carol",
            ],
        )
    }

    #[test]
    fn state_advances_scenes_and_filters_candidates_by_bound_voice() {
        let catalog = dialogue_catalog();
        let mut state = ConversationState::default();
        assert!(state.candidates(&catalog, 1.0).is_empty());
        state.observe(&catalog, 0, "setup", 10.0, 12.0, 2.0, None, 0.25);
        assert!(state.live(12.0));
        assert_eq!(state.serial, 1);
        assert_eq!(state.candidates(&catalog, 12.5), BTreeSet::from([0, 1, 2]));
        // Greeter ann speaks, so the next greeter line is filtered to ann.
        assert_eq!(state.prediction_ids(&catalog), Some(BTreeSet::from([1])));
        state.observe(&catalog, 1, "reply", 13.0, 15.0, 2.0, None, 0.25);
        assert_eq!(state.serial, 2);
        assert_eq!(state.scenes.len(), 1);
        assert_eq!(state.scenes[0].position, 1);
        assert_eq!(state.prediction_ids(&catalog), Some(BTreeSet::from([2])));
        // The responder's voice (bob) is now bound too.
        state.observe(&catalog, 2, "greet-ann", 15.5, 17.0, 1.5, None, 0.25);
        assert_eq!(state.scenes[0].position, 2);
        assert_eq!(state.prediction_ids(&catalog), Some(BTreeSet::from([4])));
        // Memory bound: 12 s after the latest observation the anchor is stale.
        assert!(!state.live(29.1));
        assert!(state.candidates(&catalog, 29.1).is_empty());
        assert_eq!(state.prediction_ids(&catalog).map(|ids| ids.len()), Some(1));
    }

    #[test]
    fn state_refuses_same_speaker_follow_ups_and_handles_quiet_and_new_plays() {
        let catalog = dialogue_catalog();
        let mut state = ConversationState::default();
        state.observe(&catalog, 0, "setup", 10.0, 12.0, 3.0, None, 0.25);
        // Mid-line silence suspends prediction; silence after the line does not.
        state.quiet(13.0);
        assert!(!state.suspended);
        state.quiet(12.5);
        assert!(state.suspended);
        // Refreshing the same play keeps the single bridge allowance.
        state.used_bridge = true;
        state.observe(&catalog, 0, "setup", 10.0, 13.0, 3.0, None, 0.25);
        assert!(!state.suspended);
        assert!(state.used_bridge);
        assert_eq!(state.serial, 1);
        // A new origin (beyond jump) is a new play and earns a new bridge.
        state.observe(&catalog, 0, "setup", 10.5, 14.0, 3.0, None, 0.25);
        assert!(!state.used_bridge);
        assert_eq!(state.serial, 2);

        let monologue = load(
            json!({
                "version": 1,
                "clips": clips(&[("one", "setup", "ann"), ("two", "same", "ann")]),
                "topics": [{"id": "mono", "slots": [
                    {"number": 1, "role": "speaker", "contexts": ["setup"]},
                    {"number": 2, "role": "speaker", "contexts": ["same"]}
                ]}]
            }),
            &["one", "two"],
        );
        let mut state = ConversationState::default();
        state.observe(&monologue, 0, "one", 1.0, 2.0, 1.0, None, 0.25);
        assert_eq!(state.prediction_ids(&monologue), None);
    }

    #[test]
    fn observing_possible_variants_uses_exact_clip_placements() {
        let catalog = load(
            json!({
                "version": 1,
                "clips": {
                    "base": {"acoustic_id": "base", "context": "greet", "voice": "ann"},
                    "variant": {"acoustic_id": "base", "context": "answer", "voice": "bob"},
                    "next": {"acoustic_id": "next", "context": "close", "voice": "ann"}
                },
                "topics": [{"id": "chat", "slots": [
                    {"number": 1, "role": "greeter", "contexts": ["greet"]},
                    {"number": 2, "role": "responder", "contexts": ["answer"]},
                    {"number": 3, "role": "closer", "contexts": ["close"]},
                    {"number": 4, "role": "listener", "contexts": ["close"]}
                ]}]
            }),
            &["base", "variant", "next"],
        );
        let mut state = ConversationState::default();
        // The scoped matcher resolved the variant clip, so only its placement
        // (slot 2) advances the scene.
        state.observe(&catalog, 1, "variant", 1.0, 2.0, 1.0, Some(&[1]), 0.25);
        assert_eq!(state.scenes.len(), 1);
        assert_eq!(state.scenes[0].position, 1);
        assert_eq!(state.prediction_ids(&catalog), Some(BTreeSet::from([2])));
    }

    #[test]
    fn shared_replies_carry_every_topic_and_only_free_openers_open() {
        let catalog = load(
            json!({
                "version": 1,
                "clips": clips(&[
                    ("open-a", "greet", "ann"),
                    ("open-b", "greet-b", "ann"),
                    ("reply", "answer", "bob"),
                    ("riff-1", "riff", "ann"),
                    ("riff-2", "riff", "bob")
                ]),
                "topics": [
                    {"id": "first", "slots": [
                        {"number": 1, "role": "INITIATOR", "contexts": ["greet"]},
                        {"number": 2, "role": "RESPONDER", "contexts": ["answer"]}
                    ]},
                    {"id": "second", "slots": [
                        {"number": 1, "role": "INITIATOR", "contexts": ["greet-b"]},
                        {"number": 2, "role": "RESPONDER", "contexts": ["answer"]}
                    ]},
                    {"id": "duo", "slots": [
                        {"number": 1, "role": "INITIATOR", "contexts": ["riff"]},
                        {"number": 2, "role": "RESPONDER", "contexts": ["riff"]}
                    ]}
                ]
            }),
            &["open-a", "open-b", "reply", "riff-1", "riff-2"],
        );
        // The reply hangs off two topics so the caller can match it to whichever
        // conversation is under way.
        let reply_placements = catalog.placements_for(2);
        assert_eq!(reply_placements.len(), 2);
        assert_eq!(
            reply_placements
                .iter()
                .map(|placement| (placement.topic, placement.position))
                .collect::<Vec<_>>(),
            [(0, 1), (1, 1)]
        );
        // An opener that is the only clip of its slot opens the conversation.
        let open_a = &catalog.placements_for(0)[0];
        assert!(catalog.opens_topic(0, open_a));
        let open_b = &catalog.placements_for(1)[0];
        assert!(catalog.opens_topic(1, open_b));
        // A reply is not an opener; neither is a clip from a pool shared by both
        // slots of a duo riff (it sits at position 0 and 1 of the same topic).
        assert!(!catalog.opens_topic(2, &catalog.placements_for(2)[0]));
        let riff = &catalog.placements_for(3)[0];
        assert_eq!(riff.position, 0);
        assert_eq!(catalog.placements_for(3).len(), 2);
        assert!(!catalog.opens_topic(3, riff));
    }
}
