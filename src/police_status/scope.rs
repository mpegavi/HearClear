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
    recovered: Vec<Value>,
}

fn data() -> Option<&'static Data> {
    static DATA: OnceLock<Option<Data>> = OnceLock::new();
    DATA.get_or_init(|| {
        let parsed: Value = serde_json::from_str(ASSET).ok()?;
        Some(Data {
            recipes: parsed["recipes"].as_array()?.clone(),
            branches: parsed["branches"].clone(),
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

/// The reviewed effects for a report that carries only a native branch key.
///
/// Returns `None` unless the branch resolves to an `update` recipe and the
/// report's verified hashes agree with the reference. Every effect is returned
/// as an owned copy, ready for `facts_from_effect`.
pub(super) fn effects(doc: &Value, reference: &str) -> Option<Vec<Value>> {
    let data = data()?;
    let (archive, rule, line) = split_reference(reference)?;
    let verified = doc["confirmed"]["native_rule_hashes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .any(|hash| hash.eq_ignore_ascii_case(rule));
    if !verified {
        return None;
    }
    let index = data.branches[archive][rule][line].as_u64()? as usize;
    let recipe = data.recipes.get(index)?;
    if recipe["ui_relevance"].as_str() != Some("update") {
        return None;
    }
    let effects = recipe["effects"].as_array()?;
    (!effects.is_empty()).then(|| effects.to_vec())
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
        let doc = doc_with_hashes(&[rule]);
        let effects = effects(&doc, "native:data.rpf@1ad43000:04e24135:1").expect("a recipe");
        assert_eq!(
            Value::Array(effects),
            expected["effects"],
            "the fallback must return the reviewed effects untouched"
        );
    }

    #[test]
    fn an_unverified_hash_is_refused() {
        let doc = doc_with_hashes(&["ffffffff"]);
        assert!(effects(&doc, "native:data.rpf@1ad43000:04e24135:1").is_none());
    }

    #[test]
    fn a_missing_branch_is_refused() {
        let doc = doc_with_hashes(&["04e24135"]);
        assert!(effects(&doc, "native:data.rpf@1ad43000:04e24135:99").is_none());
        assert!(effects(&doc, "data.rpf@1ad43000:04e24135:1").is_none());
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
