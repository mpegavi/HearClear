//! Ported reviewed fact recipes.
//!
//! Upstream audits 488 complete native source branches and keeps 196 accepted
//! recipes in `police_scope_recipes.py` (`RECIPES`), keyed by archive, rule hash
//! and original line index (`BRANCH_RECIPES`). Catalogs built before schema 2
//! (or any record whose annotation lost the reviewed branch) carry only the
//! `native:archive:rule:line` reference. Without the recipe table those reports
//! show a title and no facts.
//!
//! `tools/export_scope_recipes.py` turns the Python literals into the JSON asset
//! below. Slots and transforms are copied verbatim, so a recipe effect is bound
//! by the same `bind()` used for inline effects — the port cannot drift from the
//! annotation path.
//!
//! The table is a fallback, never an upgrade: `effects()` only answers when the
//! report's rule hash is one of its verified `native_rule_hashes`, and the
//! caller only asks after the annotation produced no effects of its own.

use serde_json::Value;
use std::sync::OnceLock;

const ASSET: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/police_scope_recipes.json"
));

struct Data {
    recipes: Vec<Value>,
    branches: Value,
    standalone: Value,
    recovered: Vec<Value>,
}

fn data() -> Option<&'static Data> {
    static DATA: OnceLock<Option<Data>> = OnceLock::new();
    DATA.get_or_init(|| {
        let parsed: Value = serde_json::from_str(ASSET).ok()?;
        Some(Data {
            recipes: parsed["recipes"].as_array()?.clone(),
            branches: parsed["branches"].clone(),
            standalone: parsed["standalone"].clone(),
            recovered: parsed["recovered"].as_array()?.clone(),
        })
    })
    .as_ref()
}

/// Splits `native:archive@hash:rule_hash:line` into its three lookup keys.
fn split_reference(reference: &str) -> Option<(&str, &str, &str)> {
    let rest = reference.strip_prefix("native:")?;
    let (archive_and_rule, line) = rest.rsplit_once(':')?;
    let (archive, rule) = archive_and_rule.rsplit_once(':')?;
    line.parse::<u16>().ok()?;
    Some((archive, rule, line))
}

/// Whether the annotation ties the record to the native text by an exact
/// resource-text match instead of by a rule hash.
///
/// Upstream trusts this basis without a hash check (`police_semantics.py`), and
/// the records it describes carry no `native_rule_hashes` at all.
pub(super) fn exact_source(annotation: &Value) -> bool {
    annotation["association_basis"].as_str() == Some("exact_resource_text_native_grammar_match")
}

/// Whether the branch is a standalone proposition.
///
/// Upstream only rebinds a branch that states a complete proposition; a
/// fragment never gets promoted on its own.
pub(super) fn standalone(reference: &str) -> bool {
    let Some(data) = data() else {
        return false;
    };
    let Some((archive, rule, line)) = split_reference(reference) else {
        return false;
    };
    let Ok(line) = line.parse::<u64>() else {
        return false;
    };
    data.standalone[archive][rule]
        .as_array()
        .is_some_and(|rows| rows.iter().any(|row| row.as_u64() == Some(line)))
}

/// The reviewed effects of a branch, without the hash check.
///
/// The recipe table is the reviewed ground truth for a branch; whether the
/// record may use it is decided by the caller.
pub(super) fn recipe(reference: &str) -> Option<&'static Value> {
    let data = data()?;
    let (archive, rule, line) = split_reference(reference)?;
    let index = data.branches[archive][rule][line].as_u64()? as usize;
    let recipe = data.recipes.get(index)?;
    (recipe["ui_relevance"].as_str() == Some("update")).then_some(recipe)
}

/// The rule hash a branch reference names.
pub(super) fn rule_hash(reference: &str) -> Option<&str> {
    let (_, rule, _) = split_reference(reference)?;
    Some(rule)
}

/// Whether the report's verified hashes agree with the branch reference.
pub(super) fn hash_verified(doc: &Value, reference: &str) -> bool {
    let Some(rule) = rule_hash(reference) else {
        return false;
    };
    doc["confirmed"]["native_rule_hashes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .any(|hash| hash.eq_ignore_ascii_case(rule))
}

/// Slot rows recovered for a branch whose record dropped the parameters.
///
/// Upstream stores these keyed by the branch references plus the exact English
/// utterance; both must line up before a slot is trusted.
pub(super) fn recovered_slots(reference: &str, utterance: &str) -> Vec<Value> {
    let Some(data) = data() else {
        return Vec::new();
    };
    if utterance.trim().is_empty() {
        return Vec::new();
    }
    data.recovered
        .iter()
        .find(|entry| {
            entry["text"].as_str() == Some(utterance)
                && entry["references"]
                    .as_array()
                    .is_some_and(|refs| refs.iter().any(|item| item.as_str() == Some(reference)))
        })
        .and_then(|entry| entry["parameters"][reference].as_array().cloned())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn doc_with_hashes(hashes: &[&str]) -> Value {
        json!({ "confirmed": { "native_rule_hashes": hashes } })
    }

    /// Offline cross-check of the exported table: every recipe has to stay inside
    /// the vocabulary `facts_from_effect` and `bind` actually accept. A recipe
    /// using a new target, operation or transform would otherwise be dropped
    /// silently at runtime, which is exactly the failure this port fixes.
    #[test]
    fn every_ported_recipe_is_inside_the_supported_vocabulary() {
        const TARGETS: [&str; 12] = [
            "visual",
            "wantedPhase",
            "search",
            "location",
            "mobility",
            "appearance",
            "clothing",
            "threat",
            "suspects",
            "deployment",
            "majorEvent",
            "tracker",
        ];
        const OPERATIONS: [&str; 3] = ["set", "replace", "extract_native_clothing"];
        const TRANSFORMS: [&str; 5] = [
            "identity",
            "place_name",
            "strip_article",
            "vehicle_name",
            "color_key",
        ];
        const SCOPES: [&str; 6] = [
            "current",
            "historical",
            "future",
            "event_time",
            "unspecified",
            "recent",
        ];
        const CERTAINTY: [&str; 3] = ["asserted", "possible", "confirmed"];
        let data = data().expect("the recipe asset parses");
        let mut transforms = Vec::new();
        for (index, recipe) in data.recipes.iter().enumerate() {
            assert!(
                matches!(
                    recipe["ui_relevance"].as_str(),
                    Some("update" | "ignore" | "clear")
                ),
                "recipe {index} has an unknown ui_relevance"
            );
            for effect in recipe["effects"].as_array().unwrap() {
                let target = effect["target"].as_str().unwrap_or_default();
                assert!(TARGETS.contains(&target), "recipe {index} targets {target}");
                let operation = effect["operation"].as_str().unwrap_or("set");
                assert!(
                    OPERATIONS.contains(&operation),
                    "recipe {index} uses {operation}"
                );
                let qualifiers = &effect["qualifiers"];
                if let Some(scope) = qualifiers["time_scope"].as_str() {
                    assert!(SCOPES.contains(&scope), "recipe {index} scope {scope}");
                }
                if let Some(certainty) = qualifiers["certainty"].as_str() {
                    assert!(
                        CERTAINTY.contains(&certainty),
                        "recipe {index} certainty {certainty}"
                    );
                }
                collect_transforms(&effect["values"], &mut transforms);
            }
        }
        for transform in transforms {
            assert!(
                TRANSFORMS.contains(&transform.as_str()),
                "transform {transform} is not implemented by `bind`"
            );
        }
    }

    fn collect_transforms(value: &Value, out: &mut Vec<String>) {
        match value {
            Value::Object(map) => {
                if let Some(transform) = map.get("transform").and_then(Value::as_str) {
                    out.push(transform.to_owned());
                }
                for child in map.values() {
                    collect_transforms(child, out);
                }
            }
            Value::Array(items) => {
                for item in items {
                    collect_transforms(item, out);
                }
            }
            _ => {}
        }
    }

    #[test]
    fn every_branch_points_at_a_real_recipe() {
        let data = data().expect("the recipe asset parses");
        let mut branches = 0;
        for (_, rules) in data.branches.as_object().unwrap() {
            for (_, lines) in rules.as_object().unwrap() {
                for (_, index) in lines.as_object().unwrap() {
                    let index = index.as_u64().unwrap() as usize;
                    assert!(index < data.recipes.len(), "branch points past the table");
                    branches += 1;
                }
            }
        }
        assert!(branches >= 90, "only {branches} branches resolved");
    }

    #[test]
    fn the_table_loads() {
        let data = data().expect("the recipe asset parses");
        assert_eq!(data.recipes.len(), 196);
        assert!(data.branches["data.rpf@1ad43000"].is_object());
    }

    #[test]
    fn a_verified_branch_resolves_to_its_recipe() {
        let Some(data) = data() else { return };
        let archive = "data.rpf@1ad43000";
        let rule = "04e24135";
        let index = data.branches[archive][rule]["1"].as_u64().unwrap() as usize;
        let expected = &data.recipes[index];
        let recipe = recipe("native:data.rpf@1ad43000:04e24135:1").expect("a recipe");
        assert_eq!(
            recipe["effects"],
            expected["effects"],
            "the fallback must return the reviewed effects untouched"
        );
    }

    #[test]
    fn an_unverified_hash_is_refused() {
        let doc = doc_with_hashes(&["ffffffff"]);
        assert!(!hash_verified(&doc, "native:data.rpf@1ad43000:04e24135:1"));
        let doc = doc_with_hashes(&["04e24135"]);
        assert!(hash_verified(&doc, "native:data.rpf@1ad43000:04e24135:1"));
    }

    #[test]
    fn an_exact_source_annotation_needs_no_hash() {
        let annotation = json!({ "association_basis": "exact_resource_text_native_grammar_match" });
        assert!(exact_source(&annotation));
        assert!(!exact_source(&json!({})));
    }

    #[test]
    fn a_missing_branch_is_refused() {
        assert!(recipe("native:data.rpf@1ad43000:04e24135:99").is_none());
        assert!(recipe("data.rpf@1ad43000:04e24135:1").is_none());
    }

    #[test]
    fn a_standalone_branch_is_recognised() {
        assert!(standalone("native:data.rpf@1ad43000:20aa4f5a:3"));
        assert!(!standalone("native:data.rpf@1ad43000:20aa4f5a:9"));
    }

    #[test]
    fn recovered_slots_need_the_exact_utterance() {
        let Some(data) = data() else { return };
        let Some(entry) = data.recovered.first() else {
            return;
        };
        let reference = entry["references"][0].as_str().unwrap();
        let text = entry["text"].as_str().unwrap();
        let rows = recovered_slots(reference, text);
        assert_eq!(Value::Array(rows), entry["parameters"][reference]);
        let wrong = recovered_slots(reference, "a different line");
        assert!(wrong.is_empty());
    }
}
