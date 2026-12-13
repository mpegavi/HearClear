//! Offline parity against the upstream projection.
//!
//! The upstream project projects every reviewed police document into HUD facts
//! with `gamesub.police_metadata.project()`. `scripts/upstream_effects_dump.py`
//! runs that projection over the upstream fixtures and writes the result to
//! `tests/data/upstream_effects_*.json`. This module replays the very same
//! documents through our own port and compares the two fact sets.
//!
//! Two comparisons live here:
//!
//! * `every_upstream_effect_survives_our_port` compares the **effect** stage,
//!   which is the stage the upstream dump captures: `project()` returns
//!   `normalize_reviewed_effects(document, annotation["effects"])`. Comparing
//!   here proves that our recipe port binds the same facts, with the same
//!   values, as the upstream materializer.
//! * `every_upstream_fact_survives_our_port` compares the **fact** stage, the
//!   flattened form the HUD consumes. It is one step further along: our port
//!   also applies the subject-scope guard that upstream applies later in
//!   `apply_reviewed_effects`, so a few documented differences are allowed
//!   there.
//!
//! The comparison is deliberately one-sided: an upstream effect has to be
//! found in our output with the same values, while our extra keys are allowed
//! to exist. A missing or changed upstream effect fails the test; a documented
//! difference is listed in the dump file and stays visible.

use super::metadata::{normalized_effects, reviewed_effects, reviewed_facts, reviewed_facts_2_2_5};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

/// Upstream keeps the qualifiers beside the values; we fold them into the
/// values under these names.
const RENAME: [(&str, &str); 7] = [
    ("certainty", "evidenceCertainty"),
    ("evidence_source", "source"),
    ("action_phase", "actionPhase"),
    ("observer_id", "observerId"),
    ("observer_scope", "observerScope"),
    ("subject_scope", "subjectScope"),
    ("time_scope", "timeScope"),
];

fn dump(name: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("data")
        .join(name);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// The scalar values of one effect, flattened the way our port flattens them.
fn scalars(value: &Value) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Some(object) = value.as_object() else {
        return out;
    };
    for (key, item) in object {
        let text = match item {
            Value::String(text) => text.split_whitespace().collect::<Vec<_>>().join(" "),
            Value::Bool(flag) => flag.to_string(),
            Value::Number(number) => number.to_string(),
            _ => continue,
        };
        if !text.is_empty() {
            out.insert(key.clone(), text);
        }
    }
    out
}

/// What upstream expects this document to contribute.
fn expected_facts(effect: &Value) -> (String, String, BTreeMap<String, String>) {
    let target = effect["target"].as_str().unwrap_or_default().to_string();
    let operation = effect["operation"].as_str().unwrap_or("set").to_string();
    let mut values = scalars(&effect["values"]);
    for (source, name) in RENAME {
        if let Some(text) = effect["qualifiers"][source].as_str() {
            values
                .entry(name.to_string())
                .or_insert_with(|| text.to_string());
        }
    }
    (target, operation, values)
}

/// One difference between the upstream projection and our port.
#[derive(Debug, Default)]
struct Differences {
    missing: Vec<String>,
    changed: Vec<String>,
    extra: Vec<String>,
}

fn compare(case: &Value, player: bool) -> Differences {
    let document = &case["document"];
    let annotation = &document["ui_annotation"];
    let ours = if player {
        reviewed_facts(document, annotation)
    } else {
        reviewed_facts_2_2_5(document, annotation)
    };
    let mut differences = Differences::default();

    let mut used = vec![false; ours.len()];
    for effect in case["upstream_effects"].as_array().into_iter().flatten() {
        let (target, operation, values) = expected_facts(effect);
        if target.is_empty() {
            continue;
        }
        let candidate = ours.iter().enumerate().position(|(index, fact)| {
            !used[index] && fact.target == target && fact.operation == operation
        });
        let Some(index) = candidate else {
            differences
                .missing
                .push(format!("{target}/{operation} {:?}", values));
            continue;
        };
        used[index] = true;
        let fact = &ours[index];
        for (key, value) in &values {
            match fact.values.get(key) {
                Some(ours_value) if ours_value == value => {}
                Some(ours_value) => differences.changed.push(format!(
                    "{target}/{operation} {key}: upstream {value:?} vs ours {ours_value:?}"
                )),
                None => differences.missing.push(format!(
                    "{target}/{operation} {key}: upstream {value:?} is not in our values"
                )),
            }
        }
    }
    for (index, fact) in ours.iter().enumerate() {
        if !used[index] {
            differences.extra.push(format!(
                "{}/{} {:?}",
                fact.target, fact.operation, fact.values
            ));
        }
    }
    differences
}

/// The upstream effect stage: `project()` returns the normalized effects.
fn compare_effects(case: &Value, player: bool) -> Differences {
    let document = &case["document"];
    let annotation = &document["ui_annotation"];
    let ours = if player {
        normalized_effects(document, annotation)
    } else {
        reviewed_effects(document, annotation)
    };
    let mut differences = Differences::default();

    let mut used = vec![false; ours.len()];
    for effect in case["upstream_effects"].as_array().into_iter().flatten() {
        let target = effect["target"].as_str().unwrap_or_default().to_string();
        let operation = effect["operation"].as_str().unwrap_or("set").to_string();
        if target.is_empty() {
            continue;
        }
        let values = scalars(&effect["values"]);
        let qualifiers = scalars(&effect["qualifiers"]);
        let candidate = ours.iter().enumerate().position(|(index, ours_effect)| {
            !used[index]
                && ours_effect["target"].as_str() == Some(target.as_str())
                && ours_effect["operation"].as_str().unwrap_or("set") == operation
        });
        let Some(index) = candidate else {
            differences
                .missing
                .push(format!("{target}/{operation} {:?}", values));
            continue;
        };
        used[index] = true;
        let ours_effect = &ours[index];
        for (key, value) in &values {
            match scalars(&ours_effect["values"]).get(key) {
                Some(ours_value) if ours_value == value => {}
                Some(ours_value) => differences.changed.push(format!(
                    "{target}/{operation} {key}: upstream {value:?} vs ours {ours_value:?}"
                )),
                None => differences.missing.push(format!(
                    "{target}/{operation} {key}: upstream {value:?} is not in our values"
                )),
            }
        }
        let ours_qualifiers = scalars(&ours_effect["qualifiers"]);
        for (key, value) in &qualifiers {
            match ours_qualifiers.get(key) {
                Some(ours_value) if ours_value == value => {}
                Some(ours_value) => differences.changed.push(format!(
                    "{target}/{operation} qualifier {key}: upstream {value:?} vs ours {ours_value:?}"
                )),
                None => differences.missing.push(format!(
                    "{target}/{operation} qualifier {key}: upstream {value:?} is not in our qualifiers"
                )),
            }
        }
    }
    for (index, effect) in ours.iter().enumerate() {
        if !used[index] {
            differences.extra.push(format!(
                "{}/{} {:?}",
                effect["target"].as_str().unwrap_or_default(),
                effect["operation"].as_str().unwrap_or("set"),
                effect["values"]
            ));
        }
    }
    differences
}

fn report(
    _name: &str,
    differences: Differences,
    allowed: &[String],
) -> (Vec<String>, Vec<String>, Vec<String>) {
    let keep = |lines: Vec<String>| -> Vec<String> {
        lines
            .iter()
            .filter(|line| !allowed.iter().any(|rule| line.contains(rule)))
            .cloned()
            .collect()
    };
    (
        keep(differences.missing),
        keep(differences.changed),
        keep(differences.extra),
    )
}

#[test]
fn every_upstream_effect_survives_our_port() {
    for name in ["upstream_effects_2_2_5.json", "upstream_effects_lp.json"] {
        let dump = dump(name);
        let allowed: Vec<String> = dump["allowed_differences"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|value| value.as_str().map(str::to_string))
            .collect();
        let mut missing = Vec::new();
        let mut changed = Vec::new();
        let mut extra = Vec::new();
        for case in dump["cases"].as_array().into_iter().flatten() {
            let id = case["id"].as_str().unwrap_or_default();
            let differences = compare_effects(case, name.ends_with("_lp.json"));
            missing.extend(
                differences
                    .missing
                    .iter()
                    .map(|line| format!("{name} {id}: {line}")),
            );
            changed.extend(
                differences
                    .changed
                    .iter()
                    .map(|line| format!("{name} {id}: {line}")),
            );
            extra.extend(
                differences
                    .extra
                    .iter()
                    .map(|line| format!("{name} {id}: {line}")),
            );
        }
        let (unexpected_missing, unexpected_changed, unexpected_extra) = report(
            name,
            Differences {
                missing,
                changed,
                extra,
            },
            &allowed,
        );
        assert!(
            unexpected_missing.is_empty(),
            "{name}: upstream effects our port does not produce:\n{}",
            unexpected_missing.join("\n")
        );
        assert!(
            unexpected_changed.is_empty(),
            "{name}: upstream effects our port renders differently:\n{}",
            unexpected_changed.join("\n")
        );
        assert!(
            unexpected_extra.is_empty(),
            "{name}: effects we produce that upstream does not:\n{}",
            unexpected_extra.join("\n")
        );
    }
}

#[test]
fn every_upstream_fact_survives_our_port() {
    for name in ["upstream_effects_2_2_5.json", "upstream_effects_lp.json"] {
        let dump = dump(name);
        let allowed: Vec<String> = dump["allowed_differences"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|value| value.as_str().map(str::to_string))
            .collect();
        let mut missing = Vec::new();
        let mut changed = Vec::new();
        let mut extra = Vec::new();
        for case in dump["cases"].as_array().into_iter().flatten() {
            let id = case["id"].as_str().unwrap_or_default();
            let differences = compare(case, name.ends_with("_lp.json"));
            missing.extend(
                differences
                    .missing
                    .iter()
                    .map(|line| format!("{name} {id}: {line}")),
            );
            changed.extend(
                differences
                    .changed
                    .iter()
                    .map(|line| format!("{name} {id}: {line}")),
            );
            extra.extend(
                differences
                    .extra
                    .iter()
                    .map(|line| format!("{name} {id}: {line}")),
            );
        }
        let (unexpected_missing, unexpected_changed, unexpected_extra) = report(
            name,
            Differences {
                missing,
                changed,
                extra,
            },
            &allowed,
        );
        assert!(
            unexpected_missing.is_empty(),
            "{name}: upstream facts our port does not produce:\n{}",
            unexpected_missing.join("\n")
        );
        assert!(
            unexpected_changed.is_empty(),
            "{name}: upstream facts our port renders differently:\n{}",
            unexpected_changed.join("\n")
        );
        assert!(
            unexpected_extra.is_empty(),
            "{name}: facts we produce that upstream does not:\n{}",
            unexpected_extra.join("\n")
        );
    }
}

#[test]
fn diagnose_cases() {
    for name in ["upstream_effects_2_2_5.json"] {
        let dump = dump(name);
        for case in dump["cases"].as_array().into_iter().flatten() {
            let id = case["id"].as_str().unwrap_or_default();
            let document = &case["document"];
            let annotation = &document["ui_annotation"];
            let ours = reviewed_facts(document, annotation);
            println!("=== {id}");
            println!(
                "  upstream effects: {}",
                serde_json::to_string(&case["upstream_effects"]).unwrap_or_default()
            );
            println!(
                "  our facts: {:?}",
                ours.iter()
                    .map(|f| (f.target.clone(), f.operation.clone(), f.values.clone()))
                    .collect::<Vec<_>>()
            );
            println!(
                "  annotation keys: {:?}",
                annotation
                    .as_object()
                    .map(|o| o.keys().cloned().collect::<Vec<_>>())
            );
            println!(
                "  effects inline: {}",
                serde_json::to_string(&annotation["effects"]).unwrap_or_default()
            );
            println!(
                "  contextual: {}",
                serde_json::to_string(&annotation["contextual_effects"]).unwrap_or_default()
            );
            println!(
                "  review_refs: {}",
                serde_json::to_string(&annotation["review_refs"]).unwrap_or_default()
            );
        }
    }
}
