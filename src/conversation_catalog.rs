//! Script-constrained NPC completion from the conversation catalog.
//!
//! A topic is an ordered list of slots. Each slot names the contexts whose clips
//! can fill it, so the clip after a known line is a small closed set. Only a
//! reply the catalog names without ambiguity is ever proposed.

use crate::{library::Track, Result};
use serde_json::Value;
use std::collections::HashMap;

pub(crate) struct Slot {
    pub role: String,
    pub contexts: Vec<String>,
}

pub(crate) struct Catalog {
    topics: Vec<Vec<Slot>>,
    /// Track to every `(topic, slot)` placement it can fill.
    placements: HashMap<i64, Vec<(usize, usize)>>,
    contexts: HashMap<String, Vec<i64>>,
    /// Track to the voice the catalog binds to it.
    voices: HashMap<i64, String>,
    /// Track to the acoustic source it aliases, when they differ.
    acoustic: HashMap<i64, i64>,
}

impl Catalog {
    pub(crate) fn load(path: &std::path::Path, tracks: &HashMap<i64, Track>) -> Result<Self> {
        let document: Value = crate::library::read_json(path)?;
        if document["version"] != 1 {
            return Err("Unsupported NPC conversation catalog".into());
        }
        let mut by_id = HashMap::<&str, i64>::new();
        for (track, info) in tracks {
            by_id.insert(info.id.as_str(), *track);
        }
        let mut contexts = HashMap::<String, Vec<i64>>::new();
        let mut voices = HashMap::<i64, String>::new();
        let mut acoustic = HashMap::<i64, i64>::new();
        for (audio_id, clip) in document["clips"]
            .as_object()
            .ok_or("NPC catalog has no clips")?
        {
            let Some(track) = by_id.get(audio_id.as_str()).copied() else {
                continue;
            };
            let source = clip["acoustic_id"]
                .as_str()
                .and_then(|id| by_id.get(id).copied())
                .unwrap_or(track);
            if source != track {
                acoustic.insert(track, source);
            }
            if let Some(context) = clip["context"].as_str() {
                contexts
                    .entry(context.to_string())
                    .or_default()
                    .push(track);
            }
            if let Some(voice) = clip["voice"].as_str() {
                voices.insert(track, voice.to_string());
            }
        }
        for members in contexts.values_mut() {
            members.sort_unstable();
            members.dedup();
        }
        let mut topics = Vec::new();
        let mut placements = HashMap::<i64, Vec<(usize, usize)>>::new();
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
            for (index, slot) in slots.iter().enumerate() {
                for context in &slot.contexts {
                    for track in contexts.get(context).into_iter().flatten() {
                        placements
                            .entry(*track)
                            .or_default()
                            .push((topic, index));
                    }
                }
            }
            topics.push(slots);
        }
        Ok(Self {
            topics,
            placements,
            contexts,
            voices,
            acoustic,
        })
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

    pub(crate) fn replies(&self, track: i64) -> Option<Vec<i64>> {
        let placements = self.placements.get(&track)?;
        let mut chosen: Option<Vec<i64>> = None;
        for (topic, index) in placements {
            let slots = self.topics.get(*topic)?;
            let here = slots.get(*index)?;
            let there = slots.get(index + 1)?;
            // A same-speaker follow-up is not a reply.
            if there.role == here.role {
                return None;
            }
            let voice = self.voices.get(&track);
            let mut ids = Vec::new();
            for context in &there.contexts {
                for candidate in self.contexts.get(context).into_iter().flatten() {
                    if voice.is_some_and(|voice| self.voices.get(candidate) == Some(voice)) {
                        continue;
                    }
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
        std::fs::write(&path, document.to_string()).unwrap();
        let catalog = Catalog::load(&path, &tracks).unwrap();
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
}
