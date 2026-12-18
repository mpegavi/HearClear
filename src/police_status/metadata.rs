use super::{clean, scope, Fact};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

const GARMENTS: [(&str, &[&str]); 4] = [
    ("headgear", &["headgear", "a headgear"]),
    ("top", &["clothing top type"]),
    ("bottom", &["clothing bottom type"]),
    ("fullBody", &["clothing full body type"]),
];

const NATIVE_NAMED_IDENTITIES: [(&str, &str); 4] = [
    ("dispatch: suspect known - jason duval", "jason_duval"),
    (
        "dispatch: suspect known with priors - jason duval",
        "jason_duval",
    ),
    ("dispatch: suspect known - lucia caminos", "lucia_caminos"),
    (
        "dispatch: suspect known with priors - lucia caminos",
        "lucia_caminos",
    ),
];

/// A complete "suspect known" event names the person by itself.
///
/// The reviewed identity is stored in `contextual_effects`, which normally needs
/// a review ref to reach the card. For these events the rule title already is
/// the identity, so the contextual entry is promoted when the whole document
/// agrees on one subject and the record itself was verified.
///
/// The verification check is not decoration: an unverified record would put a
/// confirmed-identity badge on the card on the strength of a rule title alone,
/// which is the same reason a suspect-down call requires a verified status.
fn named_identity<'a>(doc: &'a Value, annotation: &'a Value) -> Option<&'a Value> {
    if !super::verified_status(doc) {
        return None;
    }
    let confirmed = &doc["confirmed"];
    let subjects: BTreeSet<&str> = ["events", "grammar_expansions"]
        .into_iter()
        .flat_map(|key| confirmed[key].as_array().into_iter().flatten())
        .filter_map(|row| {
            let name = row["native_rule_name"].as_str()?;
            NATIVE_NAMED_IDENTITIES
                .iter()
                .find(|(rule, _)| *rule == name)
                .map(|(_, subject)| *subject)
        })
        .collect();
    if subjects.len() != 1 {
        return None;
    }
    let subject = *subjects.first()?;
    annotation["contextual_effects"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|item| {
            item["target"] == "appearance"
                && item["operation"].as_str().unwrap_or("set") == "set"
                && item["values"]["subjectId"] == subject
                && item["values"]["identityConfirmed"] == true
                && item["values"]["name"]
                    .as_str()
                    .is_some_and(|name| !name.trim().is_empty())
                && item["qualifiers"]["time_scope"] == "current"
                && item["qualifiers"]["certainty"] == "asserted"
        })
}

/// Reviewed utterances that report an ongoing visual pursuit in words.
const VISIBLE_FOLLOWING: [&str; 5] = [
    "speech:035162",
    "speech:030177",
    "speech:030470",
    "speech:030807",
    "speech:002158",
];

/// The subset of `VISIBLE_FOLLOWING` that talks about a person, not a vehicle.
const PERSON_FOLLOWING: [&str; 4] = [
    "speech:035162",
    "speech:030177",
    "speech:030470",
    "speech:030807",
];

/// Reviewed utterances that report a contact with a person.
const PERSON_CONTACT: [&str; 18] = [
    "speech:000459",
    "speech:003655",
    "speech:005031",
    "speech:005676",
    "speech:015124",
    "speech:019944",
    "speech:021104",
    "speech:022847",
    "speech:023591",
    "speech:029471",
    "speech:029476",
    "speech:029485",
    "speech:029490",
    "speech:029496",
    "speech:032841",
    "speech:032854",
    "speech:032860",
    "speech:021105",
];

/// Reviewed utterances whose subject is an unidentified shooter.
const UNKNOWN_SHOOTER: [&str; 3] = ["speech:000551", "speech:021844", "speech:023096"];

/// Rules that report a melee scuffle, which implies a confirmed weapon.
const MELEE_RULES: [&str; 10] = [
    "2fc5c9b8", "51c895a1", "73ec6e80", "59e083fc", "6a9e92d1", "7311ddbc", "8c5aee90", "9a388664",
    "c99bcd0c", "e76fb975",
];

/// Places too small to be worth a HUD line.
const MICRO_LOCATIONS: [&str; 15] = [
    "草丛",
    "灌木丛",
    "树林",
    "屋顶",
    "电梯内",
    "楼下",
    "楼上",
    "楼梯",
    "车后",
    "车道",
    "水里",
    "水中",
    "草地",
    "死胡同",
    "高架下",
];

/// Units the HUD can display; anything else is dropped.
const SUPPORT_UNITS: [&str; 10] = [
    "空中单位",
    "特警",
    "战术单位",
    "国安局",
    "军方",
    "坦克",
    "路障",
    "警犬",
    "水上单位",
    "海岸警卫队",
];

/// The rule hash and line index of a native branch reference.
fn native_branch(reference: &str) -> Option<(&str, u64)> {
    let rest = reference.strip_prefix("native:")?;
    let (archive_and_rule, line) = rest.rsplit_once(':')?;
    let (_, rule) = archive_and_rule.rsplit_once(':')?;
    Some((rule, line.parse::<u64>().ok()?))
}

/// A value that still points at a slot instead of naming one.
fn unbound(value: &Value) -> bool {
    match value {
        Value::Object(map) => map.contains_key("slot") || map.values().any(unbound),
        Value::Array(items) => items.iter().any(unbound),
        Value::String(text) => text == "inherit_composed_subject",
        _ => false,
    }
}

/// The place text without its leading preposition and article.
fn strip_preposition(value: &str) -> String {
    let trimmed = value.trim();
    let mut rest = trimmed;
    for preposition in ["in ", "on ", "at ", "near "] {
        if rest.len() >= preposition.len()
            && rest[..preposition.len()].eq_ignore_ascii_case(preposition)
        {
            rest = rest[preposition.len()..].trim_start();
            break;
        }
    }
    if rest.len() >= 4 && rest[..4].eq_ignore_ascii_case("the ") {
        rest = rest[4..].trim_start();
    }
    rest.to_string()
}

/// An effect the reviewed utterances imply on their own.
fn observed(target: &str, values: Value) -> Value {
    serde_json::json!({
        "target": target,
        "operation": "set",
        "values": values,
        "qualifiers": {
            "time_scope": "current",
            "certainty": "asserted",
            "evidence_source": "officer",
            "subject_scope": "suspect",
            "action_phase": "observed"
        }
    })
}

/// A stable key for one effect: the upstream `_key` of a JSON value.
fn effect_key(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let body = keys
                .into_iter()
                .map(|key| {
                    format!(
                        "{}:{}",
                        serde_json::to_string(key).unwrap_or_default(),
                        effect_key(&map[key])
                    )
                })
                .collect::<Vec<_>>()
                .join(",");
            format!("{{{body}}}")
        }
        Value::Array(items) => {
            let body = items.iter().map(effect_key).collect::<Vec<_>>().join(",");
            format!("[{body}]")
        }
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

/// The qualifiers of an effect with the reporting verb folded together.
fn merged_qualifiers(effect: &Value) -> Value {
    let mut qualifiers = effect["qualifiers"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    let phase = qualifiers
        .get("action_phase")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if phase == "reported" || phase == "observed" {
        qualifiers.insert("action_phase".into(), Value::String("reported".into()));
    }
    Value::Object(qualifiers)
}

/// The upstream `signature`: two effects that differ only in the spelling of a
/// place or in the reporting verb are the same fact.
fn effect_signature(effect: &Value) -> String {
    let mut value = effect.clone();
    if let Some(object) = value.as_object_mut() {
        object
            .entry("operation")
            .or_insert_with(|| Value::String("set".into()));
    }
    if value["target"].as_str() == Some("location") {
        if let Some(label) = value["values"]["placeLabelEn"].as_str() {
            value["values"]["placeLabelEn"] = Value::String(label.to_lowercase());
        }
    }
    if let Some(qualifiers) = value.get_mut("qualifiers").and_then(Value::as_object_mut) {
        let phase = qualifiers
            .get("action_phase")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if phase == "reported" || phase == "observed" {
            qualifiers.insert("action_phase".into(), Value::String("reported".into()));
        }
    }
    effect_key(&value)
}

/// The upstream `common_effects`: keep only the facts every branch supports.
///
/// A branch that disagrees on a field does not win: the shared fields survive
/// and the disputed ones are dropped, unless the branches name different places
/// or different vehicles, in which case the fact is dropped entirely.
fn common_effects(projections: Vec<Vec<Value>>) -> Vec<Value> {
    if projections.is_empty() {
        return Vec::new();
    }
    if projections.len() == 1 {
        return projections.into_iter().next().unwrap_or_default();
    }
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for effect in &projections[0] {
        *counts.entry(effect_signature(effect)).or_insert(0) += 1;
    }
    for effects in projections.iter().skip(1) {
        let mut other: BTreeMap<String, usize> = BTreeMap::new();
        for effect in effects {
            *other.entry(effect_signature(effect)).or_insert(0) += 1;
        }
        let mut shared: BTreeMap<String, usize> = BTreeMap::new();
        for (key, count) in &counts {
            if let Some(other_count) = other.get(key) {
                shared.insert(key.clone(), (*count).min(*other_count));
            }
        }
        counts = shared;
    }
    let mut result = Vec::new();
    let mut unmatched = Vec::new();
    for effect in &projections[0] {
        let key = effect_signature(effect);
        if counts.get(&key).copied().unwrap_or(0) > 0 {
            if let Some(count) = counts.get_mut(&key) {
                *count -= 1;
            }
            let mut shared = effect.clone();
            let mut phases: BTreeSet<String> = BTreeSet::new();
            for effects in &projections {
                for other in effects {
                    if effect_signature(other) == key {
                        if let Some(phase) = other["qualifiers"]["action_phase"].as_str() {
                            phases.insert(phase.to_string());
                        }
                    }
                }
            }
            if phases.len() > 1
                && phases
                    .iter()
                    .all(|phase| phase == "reported" || phase == "observed")
            {
                if let Some(qualifiers) =
                    shared.get_mut("qualifiers").and_then(Value::as_object_mut)
                {
                    qualifiers.insert("action_phase".into(), Value::String("reported".into()));
                }
            }
            result.push(shared);
        } else {
            unmatched.push(effect.clone());
        }
    }
    for first in unmatched {
        let target = first["target"].as_str().unwrap_or_default().to_string();
        if target != "mobility" && target != "location" {
            continue;
        }
        let mut selected = vec![first.clone()];
        let mut broken = false;
        for effects in projections.iter().skip(1) {
            let mut options: Vec<Value> = effects
                .iter()
                .filter(|effect| {
                    effect["target"].as_str() == Some(target.as_str())
                        && effect["operation"].as_str().unwrap_or("set")
                            == first["operation"].as_str().unwrap_or("set")
                        && merged_qualifiers(effect) == merged_qualifiers(&first)
                        && effect["values"]["subjectId"] == first["values"]["subjectId"]
                })
                .cloned()
                .collect();
            if target == "location" {
                let place = first["values"]["placeKey"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                let first_role = first["values"]["role"]
                    .as_str()
                    .unwrap_or("reported")
                    .to_string();
                options.retain(|effect| {
                    !place.is_empty()
                        && effect["values"]["placeKey"].as_str() == Some(place.as_str())
                        && matches!(
                            effect["values"]["role"].as_str().unwrap_or("reported"),
                            "reported" | "observed"
                        )
                        && matches!(first_role.as_str(), "reported" | "observed")
                });
            } else if let Some(mode) = first["values"]["mode"].as_str() {
                options.retain(|effect| effect["values"]["mode"].as_str() == Some(mode));
            }
            if options.len() != 1 {
                broken = true;
                break;
            }
            selected.push(options[0].clone());
        }
        if broken || selected.len() < 2 {
            continue;
        }
        let mut values = Map::new();
        for (key, value) in first["values"].as_object().into_iter().flatten() {
            if selected[1..]
                .iter()
                .all(|effect| effect["values"][key] == *value)
            {
                values.insert(key.clone(), value.clone());
            }
        }
        if target == "location" {
            if values.get("placeKey").is_none() {
                continue;
            }
            if values.get("place").is_none() {
                let fallback = first["values"]["placeLabelEn"]
                    .as_str()
                    .map(str::to_string)
                    .or_else(|| {
                        values
                            .get("placeKey")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    });
                if let Some(fallback) = fallback {
                    values.insert("place".into(), Value::String(fallback));
                }
            }
            let first_role = first["values"]["role"].as_str().unwrap_or("reported");
            if selected[1..]
                .iter()
                .any(|effect| effect["values"]["role"].as_str().unwrap_or("reported") != first_role)
            {
                values.insert("role".into(), Value::String("reported".into()));
            }
        } else if ![
            "mode",
            "model",
            "vehicleClass",
            "colorKey",
            "description",
            "modifier",
            "era",
        ]
        .iter()
        .any(|key| {
            values
                .get(*key)
                .is_some_and(|value| !value.is_null() && value != &Value::String(String::new()))
        }) {
            continue;
        }
        let mut effect = Map::new();
        effect.insert("target".into(), Value::String(target.clone()));
        effect.insert(
            "operation".into(),
            Value::String(first["operation"].as_str().unwrap_or("set").to_string()),
        );
        effect.insert("values".into(), Value::Object(values));
        effect.insert("qualifiers".into(), merged_qualifiers(&first));
        result.push(Value::Object(effect));
    }
    result
}

/// Whether the reviewed branches may be rebound on their own.
///
/// Upstream only does this for a complete proposition whose annotation is
/// accepted, has no open issue and whose branches are either linked by a rule
/// hash or tied to the source text exactly.
fn branch_consensus_allowed(doc: &Value, annotation: &Value, refs: &BTreeSet<&str>) -> bool {
    if refs.is_empty() || annotation["ui_relevance"].as_str() != Some("update") {
        return false;
    }
    let verified = super::verified_status(doc);
    let exact = scope::exact_source(annotation);
    if !(verified || exact) {
        return false;
    }
    if annotation["contextual_effects"]
        .as_array()
        .is_none_or(|rows| rows.is_empty())
    {
        return false;
    }
    if annotation["issues"]
        .as_array()
        .is_some_and(|rows| !rows.is_empty())
    {
        return false;
    }
    refs.iter().all(|reference| {
        scope::standalone(reference) && (exact || scope::hash_verified(doc, reference))
    })
}

/// The facts of every reviewed branch, bound on its own.
///
/// A branch that cannot be bound without guessing contributes nothing, exactly
/// like an upstream binding issue.
fn branch_alternatives(doc: &Value, annotation: &Value, refs: &BTreeSet<&str>) -> Vec<Vec<Value>> {
    let exact = scope::exact_source(annotation);
    if exact && refs.len() == 1 {
        return vec![annotation["contextual_effects"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|effect| !unbound(&effect["values"]))
            .cloned()
            .collect()];
    }
    let utterance = doc["confirmed"]["utterance_en"]
        .as_str()
        .unwrap_or_default();
    let mut slots = Vec::new();
    verified_slots(&doc["confirmed"]["parameters"], false, &mut slots);
    let mut alternatives = Vec::new();
    for reference in refs.iter().copied() {
        let mut facts = Vec::new();
        let Some(recipe) = scope::recipe(reference) else {
            alternatives.push(facts);
            continue;
        };
        let recovered = scope::recovered_slots(reference, utterance);
        let rows: Vec<&Value> = if recovered.is_empty() {
            slots.iter().copied().collect()
        } else {
            recovered.iter().collect()
        };
        let mut items: Vec<&Value> = recipe["effects"].as_array().into_iter().flatten().collect();
        for branch in recipe["conditional_effects"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let condition = &branch["when"]["slot_equals"];
            let actual: BTreeSet<String> = rows
                .iter()
                .filter(|row| row["slot_name"] == condition["slot"])
                .filter_map(|row| row["value_en"].as_str())
                .map(normalize)
                .collect();
            if actual.len() == 1
                && condition["values"].as_array().is_some_and(|allowed| {
                    allowed
                        .iter()
                        .filter_map(Value::as_str)
                        .map(normalize)
                        .any(|value| actual.contains(&value))
                })
            {
                items.extend(branch["effects"].as_array().into_iter().flatten());
            }
        }
        let mut broken = false;
        for item in items {
            if item["target"] == "clothing"
                && item["operation"].as_str() == Some("extract_native_clothing")
            {
                // The reviewed record only says "read the native clothing"; the
                // garment text comes from the verified slots the same way the
                // upstream `clothing_update` reads them.
                let parts = native_parts(&doc["confirmed"], &rows);
                if parts.is_empty() {
                    broken = true;
                    break;
                }
                let mut effect = item.clone();
                effect["operation"] = Value::String("set".into());
                effect["values"] = serde_json::json!({
                    "parts": Value::Object(parts),
                    "subjectId": subject_from_slots(&rows).unwrap_or("unattributed"),
                });
                facts.push(effect);
                continue;
            }
            let Some(values) = bind(&item["values"], &rows) else {
                broken = true;
                break;
            };
            let mut effect = item.clone();
            effect["values"] = values;
            if unbound(&effect["values"]) {
                continue;
            }
            if item["target"] == "location" {
                let spec = &item["values"]["place"];
                let named = spec
                    .as_object()
                    .is_some_and(|map| map.contains_key("slot") || map.contains_key("join_slots"));
                if named {
                    let mut english = spec.as_object().cloned().unwrap_or_default();
                    english.insert("language".into(), Value::String("en".into()));
                    if let Some(Value::String(label)) = bind(&Value::Object(english), &rows) {
                        let label = strip_preposition(&label);
                        if let Some(values) = effect["values"].as_object_mut() {
                            values.insert("placeKey".into(), Value::String(normalize(&label)));
                            values.insert("placeLabelEn".into(), Value::String(label));
                        }
                    }
                }
            }
            enrich_effect(&mut effect, item, &rows);
            facts.push(effect);
        }
        alternatives.push(if broken { Vec::new() } else { facts });
    }
    alternatives
}

/// The vehicle mode a slot name stands for, when it names one.
fn vehicle_slot_mode(name: &str) -> Option<&'static str> {
    match name {
        "automobile class" | "a automobile class" | "automobile model" | "a automobile model" => {
            Some("car")
        }
        "bicycle class" | "a bicycle class" => Some("bicycle"),
        "motorcycle class" | "a motorcycle class" => Some("motorcycle"),
        "aircraft class" | "a aircraft class" => Some("aircraft"),
        "boat class" | "a boat class" => Some("boat"),
        _ => None,
    }
}

/// The native vehicle leaf of one parameter, when it is unambiguous.
fn vehicle_leaf(row: &Value) -> Option<&Value> {
    fn visit<'a>(row: &'a Value, leaves: &mut Vec<&'a Value>) {
        let children = row["children"].as_array();
        let leaf = children.is_none_or(Vec::is_empty);
        if leaf && vehicle_slot_mode(row["slot_name"].as_str().unwrap_or_default()).is_some() {
            leaves.push(row);
        }
        for child in children.into_iter().flatten() {
            visit(child, leaves);
        }
    }
    let mut leaves = Vec::new();
    visit(row, &mut leaves);
    let identities: BTreeSet<(String, String)> = leaves
        .iter()
        .map(|leaf| {
            (
                leaf["slot_name"].as_str().unwrap_or_default().to_string(),
                leaf["value_en"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect();
    if identities.len() > 1 {
        return None;
    }
    leaves.first().copied()
}

/// The mode a bound `vehicleClass`/`model` slot names, when it names one mode.
fn vehicle_mode(spec: &Value, rows: &[&Value]) -> Option<&'static str> {
    let spec = if spec["vehicleClass"].is_object() {
        &spec["vehicleClass"]
    } else {
        &spec["model"]
    };
    let names: Vec<&str> = slot_names(&spec["slot"]).collect();
    let mut modes = BTreeSet::new();
    for row in rows
        .iter()
        .filter(|row| names.iter().any(|name| row["slot_name"] == *name))
    {
        if let Some(mode) = vehicle_leaf(row)
            .and_then(|leaf| vehicle_slot_mode(leaf["slot_name"].as_str().unwrap_or_default()))
        {
            modes.insert(mode);
        }
    }
    if modes.len() == 1 {
        modes.into_iter().next()
    } else {
        None
    }
}

/// The upstream `materialize_effects` value repairs, applied after binding.
fn enrich_effect(effect: &mut Value, item: &Value, rows: &[&Value]) {
    let target = item["target"].as_str().unwrap_or_default().to_string();
    let Some(values) = effect["values"].as_object_mut() else {
        return;
    };
    match target.as_str() {
        "mobility" => {
            let mode = match values
                .get("mode")
                .and_then(Value::as_str)
                .unwrap_or_default()
            {
                "on_foot" => "foot".to_string(),
                "parachuting" => "parachute".to_string(),
                other => other.to_string(),
            };
            if !mode.is_empty() {
                values.insert("mode".into(), Value::String(mode.clone()));
            }
            if matches!(mode.as_str(), "" | "unknown" | "vehicle") {
                if let Some(found) = vehicle_mode(&item["values"], rows) {
                    values.insert("mode".into(), Value::String(found.to_string()));
                }
            }
            for field in ["model", "vehicleClass"] {
                let key = format!("{field}Key");
                if values.contains_key(field) && !values.contains_key(&key) {
                    let spec = &item["values"][field];
                    let text = if spec.as_object().is_some_and(|map| map.contains_key("slot")) {
                        let mut english = spec.as_object().cloned().unwrap_or_default();
                        english.insert("language".into(), Value::String("en".into()));
                        bind(&Value::Object(english), rows)
                            .and_then(|value| value.as_str().map(str::to_lowercase))
                    } else {
                        values
                            .get(field)
                            .and_then(Value::as_str)
                            .map(str::to_lowercase)
                    };
                    if let Some(text) = text {
                        values.insert(key, Value::String(text));
                    }
                }
            }
        }
        "majorEvent" => {
            if !values.contains_key("kind") {
                let state = values
                    .get("state")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                if let Some(state) = state.filter(|state| {
                    matches!(
                        state.as_str(),
                        "officer_down"
                            | "officer_injured"
                            | "officer_killed"
                            | "radio_report"
                            | "unit_report"
                    )
                }) {
                    values.remove("state");
                    values.insert("kind".into(), Value::String(state));
                }
            }
        }
        "clothing" => {
            let spec = item["values"]["removedItem"]
                .as_object()
                .filter(|map| map.contains_key("slot"))
                .cloned();
            if let Some(mut spec) = spec {
                spec.insert("language".into(), Value::String("en".into()));
                spec.insert("transform".into(), Value::String("strip_article".into()));
                if let Some(Value::String(key)) = bind(&Value::Object(spec), rows) {
                    values.insert("removedItemKey".into(), Value::String(key.to_lowercase()));
                }
            }
        }
        _ => {}
    }
}

/// The reviewed branches, bound and intersected, when the record may use them.
fn branch_consensus(doc: &Value, annotation: &Value) -> Vec<Value> {
    let refs: BTreeSet<&str> = annotation["review_refs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if !branch_consensus_allowed(doc, annotation, &refs) {
        return Vec::new();
    }
    common_effects(branch_alternatives(doc, annotation, &refs))
}

/// The upstream `normalize_reviewed_effects`.
///
/// The reviewed annotations carry a few facts that only exist once the branches
/// are read together: who was seen, who was contacted, what the unit is doing.
fn normalize_reviewed_effects(
    _doc: &Value,
    annotation: &Value,
    mut result: Vec<Value>,
    consensus: Vec<Value>,
) -> Vec<Value> {
    let refs: BTreeSet<&str> = annotation["review_refs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    for item in consensus {
        if !result.contains(&item) {
            result.push(item);
        }
    }
    if matches!(
        annotation["ui_relevance"].as_str(),
        Some("update" | "caption_only")
    ) {
        if !refs.is_empty() && refs.iter().all(|item| VISIBLE_FOLLOWING.contains(item)) {
            let lost = result
                .iter()
                .any(|effect| effect["target"] == "visual" && effect["values"]["state"] == "lost");
            if !lost {
                let mut values = serde_json::json!({ "state": "visual" });
                if refs.iter().any(|item| PERSON_FOLLOWING.contains(item)) {
                    values["targetKind"] = Value::String("person".into());
                }
                result.push(observed("visual", values));
            }
        }
        if !refs.is_empty() && refs.iter().all(|item| PERSON_CONTACT.contains(item)) {
            result.push(observed(
                "appearance",
                serde_json::json!({
                    "subjectId": "unattributed",
                    "known": true,
                    "knowledgeKind": "person_contact"
                }),
            ));
        }
    }
    let native: BTreeSet<String> = refs
        .iter()
        .filter_map(|reference| native_branch(reference).map(|(rule, _)| rule.to_string()))
        .collect();
    let global_heat = result
        .iter()
        .any(|effect| effect["target"] == "wantedPhase" && effect["values"]["state"] == "heat");
    for item in result.iter_mut() {
        let target = item["target"].as_str().unwrap_or_default().to_string();
        let Some(object) = item.as_object_mut() else {
            continue;
        };
        if !object.get("values").is_some_and(Value::is_object) {
            object.insert("values".into(), Value::Object(Map::new()));
        }
        if !object.get("qualifiers").is_some_and(Value::is_object) {
            object.insert("qualifiers".into(), Value::Object(Map::new()));
        }
        let mut values = object["values"].as_object().cloned().unwrap_or_default();
        let mut qualifiers = object["qualifiers"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        if refs.iter().any(|item| UNKNOWN_SHOOTER.contains(item))
            && (target == "visual" || target == "threat")
        {
            qualifiers.insert("subject_scope".into(), Value::String("shooter".into()));
        }
        if native.contains("a6a3d11a")
            && matches!(target.as_str(), "visual" | "appearance" | "clear")
        {
            qualifiers.insert(
                "subject_scope".into(),
                Value::String("unidentified_driver".into()),
            );
        }
        if refs.len() == 1 && refs.contains("speech:000525") && target == "visual" {
            values.insert("observerId".into(), Value::String("air_1".into()));
        }
        if global_heat
            && target == "visual"
            && values.get("state").and_then(Value::as_str) == Some("lost")
            && !values.contains_key("observerId")
            && !qualifiers.contains_key("observer_id")
        {
            qualifiers.insert("observer_scope".into(), Value::String("all".into()));
        }
        if target == "deployment" {
            let label = values
                .get("label")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if native.len() == 1 && native.contains("0a4bfc64") {
                values.insert("additional".into(), Value::Bool(true));
            }
            if (native.len() == 1 && native.contains("f9868186"))
                || label == "空中单位奉命返航"
                || label == "空中单位奉命停止行动"
            {
                let stand_down = refs
                    .iter()
                    .any(|reference| native_branch(reference) == Some(("f9868186", 2)))
                    || label == "空中单位奉命停止行动";
                values.insert("direction".into(), Value::String("outbound".into()));
                values.insert(
                    "action".into(),
                    Value::String(
                        if stand_down {
                            "stand_down"
                        } else {
                            "return_to_base"
                        }
                        .into(),
                    ),
                );
            } else if (native.len() == 1 && native.contains("0c365c72"))
                || label == "准许脱离追捕"
                || label == "命令脱离追捕"
            {
                values.insert("direction".into(), Value::String("outbound".into()));
                values.insert("action".into(), Value::String("stand_down".into()));
            } else if matches!(
                values.get("stage").and_then(Value::as_str),
                Some("returning" | "withdrawing" | "withdrawn")
            ) {
                values.insert("direction".into(), Value::String("outbound".into()));
            }
        }
        if target == "tracker" && native.len() == 1 && native.contains("07f42b49") {
            values.insert("trackedObject".into(), Value::String("vehicle".into()));
        }
        if let Some(object) = item.as_object_mut() {
            object.insert("values".into(), Value::Object(values));
            object.insert("qualifiers".into(), Value::Object(qualifiers));
        }
    }
    // A request to confirm an action is not an order and not proof it happened.
    if !refs.is_empty()
        && refs
            .iter()
            .all(|reference| native_branch(reference) == Some(("f9868186", 4)))
    {
        result.retain(|effect| effect["target"] != "deployment");
    }
    result
}

/// The reviewed effects of a document, before they are bound and filtered.
pub(super) fn normalized_effects(doc: &Value, annotation: &Value) -> Vec<Value> {
    player_effects(doc, annotation, reviewed_effects(doc, annotation))
}

/// The reviewed-effects layer both upstream branches share. LocalizationPlus
/// adds a player-vocabulary projection on top (`player_effects`).
pub(super) fn reviewed_effects(doc: &Value, annotation: &Value) -> Vec<Value> {
    let mut items: Vec<Value> = annotation["effects"]
        .as_array()
        .into_iter()
        .flatten()
        .cloned()
        .collect();
    let consensus = branch_consensus(doc, annotation);
    if !consensus.is_empty() {
        items.extend(consensus);
    } else if let Some(target) = legacy_sentence_target(doc, annotation) {
        // Schema-1 catalogs without a usable recipe keep sentence-level entries
        // that only a complete reviewed statement may recover.
        items.extend(
            annotation["contextual_effects"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|effect| effect["target"].as_str() == Some(target))
                .cloned(),
        );
    }
    // A named-identity event confirms its own subject even when the annotation
    // carries other effects and no refs to point at the rule.
    if annotation["review_refs"]
        .as_array()
        .is_none_or(Vec::is_empty)
    {
        if let Some(identity) = named_identity(doc, annotation) {
            if !items.contains(identity) {
                items.push(identity.clone());
            }
        }
    }
    // A record built before schema 2 keeps only its branch reference. Replay the
    // ported recipe for a hash the report verified, so the card is not a title
    // with no facts.
    if items.is_empty() {
        items = recipe_effects(doc, annotation);
    }
    normalize_reviewed_effects(doc, annotation, items, Vec::new())
}

/// Legacy replay: rebuild a schema-1 record from the ported recipe table.
fn recipe_effects(doc: &Value, annotation: &Value) -> Vec<Value> {
    let utterance = doc["confirmed"]["utterance_en"]
        .as_str()
        .unwrap_or_default();
    for reference in annotation["review_refs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        if !scope::hash_verified(doc, reference) {
            continue;
        }
        let Some(recipe) = scope::recipe(reference) else {
            continue;
        };
        let mut slots = Vec::new();
        verified_slots(&doc["confirmed"]["parameters"], false, &mut slots);
        let recovered;
        let rows: Vec<&Value> = if slots.is_empty() {
            recovered = scope::recovered_slots(reference, utterance);
            recovered.iter().collect()
        } else {
            slots.iter().copied().collect()
        };
        let mut effects = Vec::new();
        for item in recipe["effects"].as_array().into_iter().flatten() {
            let Some(values) = bind(&item["values"], &rows) else {
                continue;
            };
            let mut effect = item.clone();
            effect["values"] = values;
            if unbound(&effect["values"]) {
                continue;
            }
            enrich_effect(&mut effect, item, &rows);
            effects.push(effect);
        }
        return effects;
    }
    Vec::new()
}

/// A synthesized fact with the upstream's five-key qualifier block and no
/// action phase (the player layer never claims to have observed anything).
fn synthesized(target: &str, values: Value) -> Value {
    serde_json::json!({
        "target": target,
        "operation": "set",
        "values": values,
        "qualifiers": {
            "time_scope": "current",
            "certainty": "asserted",
            "evidence_source": "officer",
            "subject_scope": "suspect",
        },
    })
}

/// The native rule names the record carries, lowercased.
fn native_names(doc: &Value) -> Vec<String> {
    let confirmed = &doc["confirmed"];
    ["events", "grammar_expansions"]
        .iter()
        .flat_map(|key| confirmed[*key].as_array().into_iter().flatten())
        .filter_map(|item| item["native_rule_name"].as_str())
        .map(str::to_lowercase)
        .collect()
}

/// The native rule hashes the record carries: from its references and its
/// confirmed list.
fn native_hashes(doc: &Value, annotation: &Value) -> BTreeSet<String> {
    let mut hashes = BTreeSet::new();
    for reference in annotation["review_refs"].as_array().into_iter().flatten() {
        if let Some((rule, _)) = reference.as_str().and_then(native_branch) {
            hashes.insert(rule.to_lowercase());
        }
    }
    for hash in doc["confirmed"]["native_rule_hashes"]
        .as_array()
        .into_iter()
        .flatten()
    {
        if let Some(hash) = hash.as_str() {
            hashes.insert(hash.to_lowercase());
        }
    }
    hashes
}

/// Whether any effect already reports an ongoing sighting.
fn sighted(effects: &[Value]) -> bool {
    effects.iter().any(|effect| {
        effect["target"] == "visual"
            && matches!(
                effect["values"]["state"].as_str(),
                Some("visual" | "regained")
            )
    })
}

fn lost_visual(effects: &[Value]) -> bool {
    effects
        .iter()
        .any(|effect| effect["target"] == "visual" && effect["values"]["state"] == "lost")
}

fn ensure_visual(effects: &mut Vec<Value>, kind: Option<&str>) {
    if sighted(effects) {
        return;
    }
    let mut values = serde_json::json!({ "state": "visual" });
    if let Some(kind) = kind {
        values["targetKind"] = Value::String(kind.into());
    }
    effects.push(synthesized("visual", values));
}

/// LocalizationPlus `normalize_player_effects`: turn accepted combat reports
/// into the player HUD vocabulary. Never invents a fact the record lacks; it
/// only drops, renames and completes what the reviewed effects already say.
fn player_effects(doc: &Value, annotation: &Value, effects: Vec<Value>) -> Vec<Value> {
    let names = native_names(doc);
    let refs: Vec<&str> = annotation["review_refs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let native = native_hashes(doc, annotation);
    let text = doc["confirmed"]["utterance_en"]
        .as_str()
        .unwrap_or_default()
        .to_lowercase()
        .replace('’', "'");
    let mut result = effects;
    let lost = refs
        .iter()
        .any(|reference| UNKNOWN_SHOOTER.contains(reference))
        || [
            "can't see",
            "cannot see",
            "lost visual",
            "no visual",
            "lost sight",
        ]
        .iter()
        .any(|needle| text.contains(needle))
        || lost_visual(&result);
    let melee = !native.is_empty()
        && native
            .iter()
            .all(|hash| MELEE_RULES.contains(&hash.as_str()));
    let vehicle_found = names
        .iter()
        .any(|name| name == "commentary: update - found suspect in a new vehicle");
    if (melee
        || refs
            .iter()
            .any(|reference| UNKNOWN_SHOOTER.contains(reference)))
        && !result.iter().any(|effect| {
            effect["target"] == "threat" && effect["values"]["certainty"] == "confirmed"
        })
    {
        result.push(synthesized(
            "threat",
            serde_json::json!({ "certainty": "confirmed", "label": "确认持械" }),
        ));
    }
    if !result.is_empty() && !lost && vehicle_found {
        // The sighting is of the vehicle, not of the person inside it.
        for effect in result.iter_mut() {
            if effect["target"] == "visual" {
                effect["values"]["targetKind"] = Value::String("vehicle".into());
            }
        }
        ensure_visual(&mut result, Some("vehicle"));
    }
    const SCENE_ACTIONS: [&str; 14] = [
        "commentary: update found suspect in a new look",
        "commentary: suspect put on a ",
        "commentary: suspect took off a ",
        "commentary: suspect has drawn ",
        "commentary: suspect has equipped heavy weapon",
        "commentary: suspect now using weapon",
        "commentary: suspect is aiming firearm",
        "commentary: suspect is firing at",
        "commentary: suspect is shooting at",
        "commentary: suspect throwing ",
        "commentary: suspect climbing ",
        "commentary: suspect jumped the fence",
        "commentary: suspect running across ",
        "commentary: suspect using a parachute",
    ];
    if !result.is_empty() && !lost && annotation["ui_relevance"] == "update" {
        if names
            .iter()
            .any(|name| SCENE_ACTIONS.iter().any(|action| name.starts_with(action)))
        {
            ensure_visual(&mut result, Some("person"));
        }
    }
    if melee && !lost {
        ensure_visual(&mut result, Some("person"));
    }
    if !result.is_empty()
        && !lost
        && names
            .iter()
            .any(|name| name.contains("transition from heat to wanted"))
    {
        result.retain(|effect| {
            !(effect["target"] == "visual"
                && matches!(
                    effect["values"]["state"].as_str(),
                    Some("reported" | "suspected")
                ))
        });
        ensure_visual(&mut result, None);
    }
    if !lost
        && !vehicle_found
        && result.iter().any(|effect| {
            matches!(
                effect["target"].as_str(),
                Some("appearance" | "clothing" | "threat")
            ) && !matches!(
                effect["qualifiers"]["subject_scope"].as_str(),
                Some("shooter" | "unidentified_driver")
            ) && effect["qualifiers"]["evidence_source"] == "officer"
                && effect["qualifiers"]["action_phase"] == "observed"
                && effect["qualifiers"]["time_scope"] == "current"
                && effect["qualifiers"]["certainty"] == "asserted"
        })
    {
        ensure_visual(&mut result, Some("person"));
    }
    if names
        .iter()
        .any(|name| name.contains("suspect abandoned vehicle"))
    {
        result.retain(|effect| effect["target"] != "mobility");
        result.push(synthesized(
            "mobility",
            serde_json::json!({ "mode": "foot" }),
        ));
    }
    if names
        .iter()
        .any(|name| name.contains("suspect runs through roadblock"))
    {
        result.push(serde_json::json!({
            "target": "deployment",
            "operation": "clear",
            "values": { "unit": "路障" },
            "qualifiers": {},
        }));
    }
    sanitize_player_effects(result, &names)
}

/// Machine translation left a few place names with English words inside the
/// Chinese label. Only the known wrong variants are replaced, keyed by the
/// normalized English place name; a reviewed translation is left untouched.
pub(super) fn repair_place_label(place: &str, english: Option<&str>) -> String {
    let key = english.map(normalize).unwrap_or_default();
    let mixed = place.chars().any(|c| c.is_ascii_alphabetic())
        && place
            .chars()
            .any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c));
    if !mixed {
        return place.to_string();
    }
    const AIRPORT: [&str; 2] = [
        "vc international airport",
        "vice city international airport",
    ];
    if AIRPORT.contains(&key.as_str()) {
        return "罪恶城国际机场".to_string();
    }
    // 复合地名（如「70号路上的罪恶城International机场」，英文 key 带 " on 70"
    // 后缀）：保留中文方位前缀，只替换混进来的机场名。
    let compound = AIRPORT.iter().any(|name| {
        key.strip_prefix(name)
            .is_some_and(|rest| rest.starts_with(' '))
    });
    if compound {
        for wrong in ["罪恶城International机场", "罪恶城 International 机场"] {
            if place.contains(wrong) {
                return place.replace(wrong, "罪恶城国际机场");
            }
        }
    }
    place.to_string()
}

/// LocalizationPlus `sanitize_player_effects`: enforce the HUD display
/// vocabulary and drop what the HUD cannot show.
fn sanitize_player_effects(effects: Vec<Value>, names: &[String]) -> Vec<Value> {
    let mut result = effects;
    for effect in result.iter_mut() {
        let target = effect["target"].as_str().unwrap_or_default().to_string();
        if target == "appearance" {
            if let Some(name) = effect["values"]["name"].as_str() {
                let name = name.trim();
                if !name.is_empty() {
                    let short = match name.to_lowercase().as_str() {
                        "杰森·杜瓦尔" | "jason duval" => Some("杰森"),
                        "露西娅·卡米诺斯" | "lucia caminos" => Some("露西娅"),
                        _ => None,
                    };
                    if let Some(short) = short {
                        effect["values"]["name"] = Value::String(short.into());
                    }
                }
            }
        }
        if target == "threat" && effect["operation"].as_str().unwrap_or("set") != "clear" {
            let label = effect["values"]["label"].as_str().unwrap_or_default();
            let heavy = ["重武", "RPG", "榴弹", "爆炸", "手雷", "燃烧瓶"]
                .iter()
                .any(|word| label.contains(word));
            effect["values"]["label"] = Value::String(if heavy {
                "重武器".into()
            } else if effect["values"]["certainty"] == "confirmed" {
                "确认持械".into()
            } else {
                "疑似持械".into()
            });
        }
        if target == "appearance"
            && effect["values"]["marking"]
                .as_str()
                .is_some_and(|marking| marking.contains("染料"))
        {
            effect["values"]["dyeMarked"] = Value::Bool(true);
            effect["values"]["marking"] = Value::String("染料包墨迹".into());
        }
        if target == "deployment" {
            let unit = effect["values"]["unit"].as_str().unwrap_or_default();
            let unit = if unit.starts_with("空中")
                || unit
                    .to_lowercase()
                    .split(|c: char| !c.is_alphanumeric())
                    .any(|word| word == "air")
            {
                "空中单位".to_string()
            } else {
                match unit {
                    "军方增援" => "军方",
                    "坦克支援" => "坦克",
                    "警犬单位" => "警犬",
                    "绳降单位" | "狙击单位" => "战术单位",
                    other => other,
                }
                .to_string()
            };
            effect["values"]["unit"] = Value::String(unit);
            if matches!(
                effect["values"]["stage"].as_str(),
                Some("returning" | "withdrawing" | "withdrawn")
            ) {
                effect["values"]["direction"] = Value::String("outbound".into());
            }
        }
        if target == "location" {
            if let Some(place) = effect["values"]["place"].as_str() {
                let place = strip_place_prefix(place);
                let english = effect["values"]["placeLabelEn"]
                    .as_str()
                    .or_else(|| effect["values"]["placeKey"].as_str());
                let place = repair_place_label(&place, english);
                if !place.is_empty() {
                    effect["values"]["place"] = Value::String(place);
                }
            }
        }
    }
    result.retain(|effect| {
        let dropped = match effect["target"].as_str() {
            Some("deployment") => {
                !SUPPORT_UNITS.contains(&effect["values"]["unit"].as_str().unwrap_or_default())
            }
            Some("location") => {
                MICRO_LOCATIONS.contains(&effect["values"]["place"].as_str().unwrap_or_default())
            }
            Some("mobility") => names.iter().any(|name| {
                name.contains("vehicle badly damaged")
                    || name.contains("suspect driving recklessly")
                    || name.contains("suspect driving against traffic")
            }),
            _ => false,
        };
        !dropped
    });
    let mut unique: Vec<Value> = Vec::new();
    for effect in result {
        if !unique.contains(&effect) {
            unique.push(effect);
        }
    }
    unique
}

/// Strip the leading preposition or locative the HUD does not show.
fn strip_place_prefix(place: &str) -> String {
    let lower = place.to_lowercase();
    for prefix in ["at the ", "at ", "在", "位于"] {
        if lower.starts_with(prefix) {
            return place[prefix.len()..].trim().to_string();
        }
    }
    place.trim().to_string()
}

pub(super) fn reviewed_facts(doc: &Value, annotation: &Value) -> Vec<Fact> {
    facts_from_effects(doc, annotation, normalized_effects(doc, annotation))
}

/// The 2.2.5 branch stops at the reviewed layer, without the player projection.
#[cfg(test)]
pub(super) fn reviewed_facts_2_2_5(doc: &Value, annotation: &Value) -> Vec<Fact> {
    facts_from_effects(doc, annotation, reviewed_effects(doc, annotation))
}

fn facts_from_effects(doc: &Value, annotation: &Value, effects: Vec<Value>) -> Vec<Fact> {
    let mut slots = Vec::new();
    verified_slots(&doc["confirmed"]["parameters"], false, &mut slots);
    let rows: Vec<&Value> = slots.iter().copied().collect();
    let mut facts: Vec<Fact> = effects
        .iter()
        .flat_map(|item| facts_from_effect(item, doc, &rows))
        .collect();
    // A reviewed branch may only state a fact when the slot it depends on says
    // so; the condition is checked against the same verified rows.
    for branch in annotation["conditional_effects"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let condition = &branch["when"]["slot_equals"];
        let actual: BTreeSet<_> = slots
            .iter()
            .filter(|row| row["slot_name"] == condition["slot"])
            .filter_map(|row| row["value_en"].as_str())
            .map(normalize)
            .collect();
        if actual.len() == 1
            && condition["values"].as_array().is_some_and(|allowed| {
                allowed
                    .iter()
                    .filter_map(Value::as_str)
                    .map(normalize)
                    .any(|v| actual.contains(&v))
            })
        {
            facts.extend(
                branch["effects"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .flat_map(|item| facts_from_effect(item, doc, &rows)),
            );
        }
    }
    facts
}

fn legacy_sentence_target(doc: &Value, annotation: &Value) -> Option<&'static str> {
    // Contextual entries in older catalogs also contain sentence fragments.
    // Recover only complete statements whose reviewed branch matches the native rule.
    if annotation["schema_version"].as_u64().unwrap_or(1) >= 2
        || annotation["issues"]
            .as_array()
            .is_some_and(|issues| !issues.is_empty())
        || !matches!(
            doc["metadata_status"].as_str(),
            Some("verified_event" | "verified_speech_context" | "verified_grammar_no_event_id")
        )
    {
        return None;
    }
    let [reference] = annotation["review_refs"].as_array()?.as_slice() else {
        return None;
    };
    let (archive_and_hash, branch) = reference
        .as_str()?
        .strip_prefix("native:")?
        .rsplit_once(':')?;
    let (_, hash) = archive_and_hash.rsplit_once(':')?;
    branch.parse::<u16>().ok()?;
    let confirmed = &doc["confirmed"];
    if !confirmed["native_rule_hashes"]
        .as_array()?
        .iter()
        .any(|value| value == hash)
    {
        return None;
    }
    let rules: BTreeSet<_> = ["events", "grammar_expansions"]
        .into_iter()
        .flat_map(|key| confirmed[key].as_array().into_iter().flatten())
        .filter_map(|row| row["native_rule_name"].as_str())
        .collect();
    if rules.len() != 1 {
        return None;
    }
    let rule = *rules.first()?;
    match rule {
        "commentary: update - found suspect in a new vehicle" => Some("mobility"),
        "dispatch: ping from super tracker"
        | "dispatch: lost tracker ping"
        | "dispatch: regained tracker ping" => Some("tracker"),
        "commentary: update found suspect in a new look dye pack" => Some("appearance"),
        "commentary: suspect armed with grenade launcher"
        | "commentary: suspect armed with rpg" => Some("threat"),
        "dispatch: cop disengage" => Some("deployment"),
        _ if rule.starts_with("dispatch: suspect hair description - ") => Some("appearance"),
        _ if rule.starts_with("commentary: update found suspect in a new look ") => {
            Some("clothing")
        }
        _ => None,
    }
}

fn verified_slots<'a>(rows: &'a Value, inherited: bool, out: &mut Vec<&'a Value>) {
    for row in rows.as_array().into_iter().flatten() {
        let verified = row["value_basis"].as_str().map_or(inherited, |basis| {
            matches!(
                basis,
                "verified_original_grammar_expansion" | "exact_resource_text_native_grammar_match"
            )
        });
        if verified {
            out.push(row);
        }
        verified_slots(&row["children"], verified, out);
    }
}

fn normalize(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

pub(super) fn bare(value: &str) -> &str {
    let value = value.trim();
    for prefix in [
        "an ", "An ", "a ", "A ", "一顶", "一条", "一个", "一件", "一套", "一辆", "一架", "一艘",
    ] {
        if let Some(value) = value.strip_prefix(prefix) {
            return value.trim();
        }
    }
    value
}

/// A vehicle name without the grammar's wrapper.
///
/// A slot binds as `在一辆轿跑内` when the line says the suspect is inside a
/// car. The row shows the car, so the verb, the article, the measure word and
/// the closing particle are removed. This mirrors upstream's `_vehicle_name`:
/// strip `(驾驶|在)?一[辆架艘台]`, then a trailing `内` when the binding started
/// with `在`, then a leading `driving`/`in` and `a`/`an`.
pub(super) fn vehicle_name(text: &str) -> String {
    let text = text.trim();
    let inside = text.starts_with("在一");
    let mut name = text;
    for verb in ["驾驶", "在", ""] {
        let Some(rest) = name.strip_prefix(verb) else {
            continue;
        };
        let Some(rest) = rest.strip_prefix('一') else {
            continue;
        };
        if let Some(rest) = rest.strip_prefix(['辆', '架', '艘', '台']) {
            name = rest;
            break;
        }
    }
    if inside {
        name = name.strip_suffix('内').unwrap_or(name);
    }
    let lowered = name.to_lowercase();
    for prefix in ["driving ", "in "].into_iter().chain([""]) {
        if lowered.starts_with(prefix) {
            let rest = &name[prefix.len()..];
            let rest_lowered = rest.to_lowercase();
            for article in ["an ", "a "] {
                if rest_lowered.starts_with(article) {
                    return rest[article.len()..].trim().to_string();
                }
            }
            return rest.trim().to_string();
        }
    }
    name.trim().to_string()
}

fn slot_names(value: &Value) -> impl Iterator<Item = &str> {
    value.as_str().into_iter().chain(
        value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str),
    )
}

fn bind(value: &Value, slots: &[&Value]) -> Option<Value> {
    if let Some(rows) = value.as_array() {
        return rows
            .iter()
            .map(|v| bind(v, slots))
            .collect::<Option<Vec<_>>>()
            .map(Value::Array);
    }
    let Some(object) = value.as_object() else {
        return Some(value.clone());
    };
    if let Some(literal) = object.get("literal") {
        return Some(literal.clone());
    }
    if let Some(names) = object.get("slot") {
        let transform = value["transform"].as_str().unwrap_or("identity");
        let english = value["language"] == "en" || transform == "color_key";
        for name in slot_names(names) {
            let mut candidates = BTreeSet::new();
            for row in slots.iter().filter(|row| row["slot_name"] == name) {
                let text = if english {
                    row["value_en"].as_str()
                } else {
                    row["value_zh"]
                        .as_str()
                        .filter(|v| !v.is_empty())
                        .or_else(|| row["value_en"].as_str())
                };
                if let Some(text) = text.filter(|v| !v.trim().is_empty()) {
                    let text = match transform {
                        "strip_article" | "vehicle_name" => bare(text).to_owned(),
                        "color_key" => normalize(bare(text)),
                        "identity" => text.trim().to_owned(),
                        "place_name" if english => text.trim().to_owned(),
                        "place_name" => repair_place_label(text.trim(), row["value_en"].as_str()),
                        _ => return None,
                    };
                    candidates.insert(text);
                }
            }
            match candidates.len() {
                0 => (),
                1 => return candidates.pop_first().map(Value::String),
                _ => return None,
            }
        }
        return object.get("default").cloned();
    }
    if let Some(names) = object.get("join_slots") {
        let mut parts = Vec::new();
        for name in slot_names(names) {
            let spec = serde_json::json!({ "slot": name, "language": value["language"] });
            if let Some(Value::String(part)) = bind(&spec, slots) {
                parts.push(part);
            }
        }
        return (!parts.is_empty())
            .then(|| Value::String(parts.join(value["separator"].as_str().unwrap_or(" · "))));
    }
    object
        .iter()
        .map(|(key, value)| Some((key.clone(), bind(value, slots)?)))
        .collect::<Option<Map<_, _>>>()
        .map(Value::Object)
}

fn subject_from_slots(slots: &[&Value]) -> Option<&'static str> {
    let mut subjects = BTreeSet::new();
    for row in slots {
        let name = row["slot_name"].as_str().unwrap_or_default();
        for (marker, id) in [
            ("first suspect", "suspect_a"),
            ("second suspect", "suspect_b"),
            ("third suspect", "suspect_c"),
        ] {
            if name.starts_with(marker) || row["subject_binding"] == id {
                subjects.insert(id);
            }
        }
        if row["subject_binding"] == "suspect_single" {
            subjects.insert("suspect_single");
        }
    }
    if subjects.len() == 1 {
        subjects.pop_first()
    } else {
        None
    }
}

fn native_parts(confirmed: &Value, slots: &[&Value]) -> Map<String, Value> {
    let utterance = normalize(confirmed["utterance_en"].as_str().unwrap_or_default());
    let words = |text: &str| {
        normalize(text)
            .split(|c: char| !c.is_alphanumeric())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let tokens = words(&utterance);
    let mut parts = Map::new();
    for (part, names) in GARMENTS {
        let garments: BTreeMap<_, _> = slots
            .iter()
            .filter_map(|row| {
                let name = row["slot_name"].as_str()?;
                let en = row["value_en"].as_str().map(bare)?;
                names.contains(&name).then(|| {
                    (
                        normalize(en),
                        row["value_zh"].as_str().map(bare).unwrap_or(en),
                    )
                })
            })
            .collect();
        if garments.len() != 1 {
            continue;
        }
        let (key, label) = garments.first_key_value().unwrap();
        let color_slot = if part == "fullBody" {
            "a clothing full body colors"
        } else {
            "a clothing colors"
        };
        let colors: BTreeSet<_> = slots
            .iter()
            .filter_map(|row| {
                let en = row["value_en"].as_str().map(bare)?;
                let direct = words(&format!("{en} {key}"));
                let colored = words(&format!("{en} colored {key}"));
                (row["slot_name"] == color_slot
                    && !direct.is_empty()
                    && (tokens.windows(direct.len()).any(|window| window == direct)
                        || tokens
                            .windows(colored.len())
                            .any(|window| window == colored)))
                .then(|| row["value_zh"].as_str().map(bare).unwrap_or(en))
            })
            .collect();
        let mut item = serde_json::json!({"type": label, "typeKey": key});
        if colors.len() == 1 {
            item["colorLabel"] = Value::from(*colors.first().unwrap());
        }
        let suffix = if part == "fullBody" {
            "full body"
        } else {
            part
        };
        let rule = format!("commentary: update found suspect in a new look {suffix}");
        if confirmed["grammar_expansions"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|entry| entry["native_rule_name"] == rule)
        {
            item["replacement"] = Value::Bool(true);
        }
        parts.insert(part.into(), item);
    }
    parts
}

/// The single verified value behind a slot name.
///
/// A sentence can name two streets, two colours or two people. Upstream keeps
/// such a slot out of the card rather than picking one, because the chosen value
/// would be a guess. Only a slot whose repeats all agree is returned.
fn agreed_slot<'a>(slots: &[&'a Value], names: &[&str]) -> Option<&'a Value> {
    let found: Vec<&'a Value> = slots
        .iter()
        .copied()
        .filter(|row| {
            row["slot_name"]
                .as_str()
                .is_some_and(|name| names.contains(&name))
        })
        .collect();
    let first = *found.first()?;
    let key = |row: &Value| {
        (
            row["value_en"].as_str().unwrap_or_default().to_string(),
            row["value_zh"].as_str().unwrap_or_default().to_string(),
        )
    };
    let agreed = key(first);
    found.iter().all(|row| key(row) == agreed).then_some(first)
}

/// A "found suspect in a new vehicle" line carries the colour, model, class,
/// modifier and era as separate verified slots. Without them the card can only
/// say "乘车", which throws away what the dispatch actually told the player.
///
/// Only a vehicle rule may produce this. The colour slot alone also appears on
/// clothing and other lines, and reading it there would invent a car.
pub(super) fn native_vehicle(confirmed: &Value, rules: &BTreeSet<&str>) -> Option<Fact> {
    let vehicle_rule = rules.iter().any(|rule| {
        rule.starts_with("dispatch: suspect automobile description")
            || rule.starts_with("commentary: update - found suspect in a new vehicle")
            || matches!(
                *rule,
                "dispatch: heat reminder suspect last seen driving"
                    | "dispatch: suspect driving a special vehicle"
                    | "dispatch: suspect in a special vehicle"
                    | "commentary: suspect heading in a vehicle"
                    | "commentary: suspect heading in a road vehicle"
            )
    });
    if !vehicle_rule {
        return None;
    }
    let mut slots = Vec::new();
    verified_slots(&confirmed["parameters"], false, &mut slots);
    let pick = |names: &[&str]| agreed_slot(&slots, names);
    let text = |row: &Value| -> String {
        row["value_zh"]
            .as_str()
            .map(bare)
            .or_else(|| row["value_en"].as_str().map(bare))
            .unwrap_or_default()
            .to_string()
    };
    let mut values = BTreeMap::new();
    // The model is the most specific name; the class is the fallback.
    if let Some(row) = pick(&["automobile model", "a automobile model"]) {
        let name = vehicle_name(&text(row));
        if !name.is_empty() {
            values.insert("model".into(), name);
            if let Some(en) = row["value_en"].as_str().map(bare) {
                values.insert("modelKey".into(), en.to_lowercase());
            }
        }
    }
    if let Some(row) = pick(&[
        "automobile class",
        "a automobile class",
        "road vehicle class",
        "a road vehicle class",
        "driving a road vehicle class",
        "in a road vehicle class",
        "motorcycle class",
        "a motorcycle class",
        "bicycle class",
        "a bicycle class",
        "aircraft class",
        "a aircraft class",
        "boat class",
        "a boat class",
        "a special vehicle",
    ]) {
        let name = vehicle_name(&text(row));
        if !name.is_empty() {
            values.insert("vehicleClass".into(), name);
            if let Some(en) = row["value_en"].as_str().map(bare) {
                values.insert("vehicleClassKey".into(), en.to_lowercase());
            }
        }
    }
    if let Some(row) = pick(&["a color", "color"]) {
        let label = text(row);
        let key = row["value_en"]
            .as_str()
            .map(bare)
            .map(str::to_lowercase)
            .unwrap_or_default();
        if !label.is_empty() {
            values.insert("colorLabel".into(), label);
        }
        if !key.is_empty() {
            values.insert("colorKey".into(), key);
        }
    }
    for (slot, field) in [("a vehicle adjective", "modifier"), ("vehicle era", "era")] {
        if let Some(row) = pick(&[slot]) {
            let value = text(row);
            if !value.is_empty() {
                values.insert(field.into(), value);
            }
        }
    }
    (!values.is_empty()).then(|| Fact {
        target: "mobility".into(),
        // The caller merges this into the movement fact, whose operation decides
        // whether the row is refined or replaced, so this one is not used.
        operation: "replace".into(),
        values,
    })
}

/// Place named by a verified rule, with the role and source the rule implies.
///
/// Native police lines mention a place as a slot; which slot name is used says
/// what the place is. A crime report names the incident site, a "heading to"
/// report names a destination, and everything else is where the suspect was
/// last reported. The source follows the same rule: a tracker or camera call
/// is not the same as an officer's own sighting.
pub(super) fn native_place(confirmed: &Value, rules: &BTreeSet<&str>) -> Option<Fact> {
    let mut slots = Vec::new();
    verified_slots(&confirmed["parameters"], false, &mut slots);
    let value = |names: &[&str]| -> Option<String> {
        agreed_slot(&slots, names).and_then(|row| {
            let text = row["value_zh"].as_str().or(row["value_en"].as_str())?;
            let text = repair_place_label(bare(text), row["value_en"].as_str());
            (!text.is_empty()).then_some(text)
        })
    };
    let place = value(&[
        "in area",
        "at location",
        "specific building with address - enterable only",
        "specific building - enterable only",
        "specific building",
        "building name on street",
        "building name",
        "street crossing",
        "street",
        "area",
    ])?;
    // Only a rule about the suspect or a crime can name a place for the card. A
    // stray place slot on an unrelated line would otherwise look like a sighting.
    let suspect = rules.iter().any(|rule| {
        rule.starts_with("commentary: suspect ")
            || rule.starts_with("commentary: tracking location")
            || rule.starts_with("dispatch: suspect spotted")
            || rule.starts_with("dispatch: last known location")
            || rule.starts_with("dispatch: ping from")
            || matches!(
                *rule,
                "commentary: lost eyes on suspect"
                    | "dispatch: copy unit lost visual"
                    | "dispatch: suspect spotted in location"
            )
            || rule.starts_with("commentary: lost visual ")
            || rule.starts_with("commentary: regained visual ")
    });
    let incident = rules.iter().any(|rule| {
        rule.starts_with("dispatch: crime ") || rule.starts_with("dispatch: reports of ")
    });
    if !suspect && !incident {
        return None;
    }
    let source = if rules
        .iter()
        .any(|rule| rule.contains("tracker") || *rule == "commentary: tracking location update")
    {
        "tracker"
    } else if rules.contains("dispatch: suspect spotted via cctv tapes") {
        "cctv"
    } else if incident || rules.contains("dispatch: last known location from caller") {
        "witness"
    } else {
        "officer"
    };
    let role = if incident {
        "incident"
    } else if rules
        .iter()
        .any(|rule| rule.contains("heading to location"))
    {
        "destination"
    } else {
        "reported"
    };
    let place = match value(&["parking structure"]) {
        Some(structure) => format!("{structure} · {place}"),
        None => place,
    };
    let mut values = BTreeMap::new();
    values.insert("place".into(), place);
    values.insert("source".into(), source.into());
    values.insert("role".into(), role.into());
    if let Some(direction) = value(&["direction bound", "direction"]) {
        values.insert("direction".into(), direction);
    }
    Some(Fact {
        target: "location".into(),
        operation: "set".into(),
        values,
    })
}

/// Physical description named by a verified rule.
///
/// The slots are the parts a dispatcher reads out: gender, age, build, height
/// and hair colour. They are joined into one line because they describe one
/// person at one moment, and only a description rule may produce them.
pub(super) fn native_appearance(confirmed: &Value, rules: &BTreeSet<&str>) -> Option<Fact> {
    let described = rules.iter().any(|rule| {
        rule.contains("suspect description")
            || rule.contains("new look")
            || rule.starts_with("dispatch: suspect hair description")
    });
    if !described {
        return None;
    }
    let mut slots = Vec::new();
    verified_slots(&confirmed["parameters"], false, &mut slots);
    let mut parts: Vec<String> = Vec::new();
    for name in [
        "a ethnicity presenting gender",
        "presenting gender",
        "ethnicity presenting gender",
        "suspect age",
        "suspect build",
        "suspect height",
        "hair color",
    ] {
        let Some(row) = agreed_slot(&slots, &[name]) else {
            continue;
        };
        let text = row["value_zh"]
            .as_str()
            .map(bare)
            .or_else(|| row["value_en"].as_str().map(bare))
            .unwrap_or_default();
        if !text.is_empty() && !parts.iter().any(|known| known == text) {
            parts.push(text.to_string());
        }
    }
    if parts.is_empty() {
        return None;
    }
    let mut values = BTreeMap::new();
    values.insert("description".into(), parts.join(" · "));
    // A description never names a person: voice and pronouns do not identify one.
    values.insert("subjectId".into(), "unattributed".into());
    Some(Fact {
        target: "appearance".into(),
        operation: "set".into(),
        values,
    })
}

pub(super) fn native_clothing(confirmed: &Value) -> Vec<Fact> {
    let mut slots = Vec::new();
    verified_slots(&confirmed["parameters"], false, &mut slots);
    let doc = serde_json::json!({"confirmed": confirmed});
    let item = serde_json::json!({"target": "clothing", "operation": "extract_native_clothing"});
    facts_from_effect(&item, &doc, &slots)
}

fn facts_from_effect(item: &Value, doc: &Value, slots: &[&Value]) -> Vec<Fact> {
    let Some(target) = item["target"].as_str() else {
        return Vec::new();
    };
    let operation = item["operation"].as_str().unwrap_or("set");
    if !matches!(
        target,
        "visual"
            | "wantedPhase"
            | "search"
            | "location"
            | "mobility"
            | "appearance"
            | "clothing"
            | "threat"
            | "suspects"
            | "deployment"
            | "majorEvent"
            | "tracker"
            | "clear"
    ) || !matches!(
        operation,
        "set" | "replace" | "clear" | "extract_native_clothing"
    ) {
        return Vec::new();
    }
    let qualifiers = &item["qualifiers"];
    let scope = qualifiers["time_scope"].as_str().unwrap_or("unspecified");
    let subject_scope = qualifiers["subject_scope"]
        .as_str()
        .or_else(|| item["subject"].as_str())
        .unwrap_or_default();
    // The card describes the suspect. Every scope upstream lists here is
    // someone else, so their looks, clothing, vehicle, and sighting are not the
    // suspect's. A missing one puts a SWAT vest on the wanted person.
    let other_actor = matches!(
        subject_scope,
        "police"
            | "police_unit"
            | "officer"
            | "support_unit"
            | "bystander"
            | "victim"
            | "civilian"
            | "speaker_officer"
            | "speaker_unit"
            | "addressed_units"
            | "addressed_police_units"
            | "responding_police_units"
            | "all_police_units"
            | "pursuit_units"
            | "canine"
            | "canine_unit"
            | "swat_officers"
            | "rappel_officers"
            | "ems"
            | "fire_department"
            | "emergency_response"
    ) || ["police_", "officer_", "support_"]
        .iter()
        .any(|prefix| subject_scope.starts_with(prefix));
    if subject_scope == "unidentified_driver"
        || (qualifiers["subject_scope"] == "shooter" && target != "threat")
        || (other_actor
            && matches!(
                target,
                "visual"
                    | "mobility"
                    | "appearance"
                    | "clothing"
                    | "tracker"
                    | "suspects"
                    | "threat"
            ))
        || (other_actor
            && target == "location"
            && !item["values"]["role"].as_str().is_some_and(|role| {
                matches!(
                    super::location_role(role),
                    Some("deployment" | "search_area" | "roadblock" | "road_closure" | "incident")
                )
            }))
        || (scope == "future" && !matches!(target, "deployment" | "search" | "location"))
        || ((target == "clear" || operation == "clear")
            && (scope == "historical" || qualifiers["certainty"] == "possible"))
    {
        return Vec::new();
    }
    let mut raw = if operation == "extract_native_clothing" && target == "clothing" {
        serde_json::json!({
            "parts": native_parts(&doc["confirmed"], slots),
            "subjectId": subject_from_slots(slots).unwrap_or("unattributed"),
        })
    } else if item["values"].is_null() {
        Value::Object(Map::new())
    } else {
        let Some(bound) = bind(&item["values"], slots) else {
            return Vec::new();
        };
        bound
    };
    let Some(raw) = raw.as_object_mut() else {
        return Vec::new();
    };
    if raw.get("subjectId").and_then(Value::as_str) == Some("inherit_composed_subject") {
        raw.insert(
            "subjectId".into(),
            Value::from(subject_from_slots(slots).unwrap_or("unattributed")),
        );
    }
    let mut values = flatten(raw);
    values.insert("timeScope".into(), scope.into());
    for (source, key) in [
        ("certainty", "evidenceCertainty"),
        // 方案 V2 §D10：`evidence_source` 是「这条消息从哪来」的限定词，和上游
        // values 里的 `source`（谁说的/什么设备看到的）不是同一个东西。两者分开
        // 存，否则一条证人转述会把「警方目视」覆盖掉。
        ("evidence_source", "evidenceSource"),
        ("action_phase", "actionPhase"),
        ("observer_id", "observerId"),
        ("observer_scope", "observerScope"),
        ("subject_scope", "subjectScope"),
    ] {
        if let Some(text) = clean(&qualifiers[source]) {
            values.entry(key.into()).or_insert(text);
        }
    }
    // 没有原始 `source` 时退回限定词，保持既有读取方（`source_word`、合并键、
    // 「目视证据」判定）的行为不变。
    if !values.contains_key("source") {
        if let Some(text) = values.get("evidenceSource").cloned() {
            values.insert("source".into(), text);
        }
    }
    let operation = if operation == "extract_native_clothing" {
        "set"
    } else {
        operation
    };
    let fact = |values| Fact {
        target: target.into(),
        operation: operation.into(),
        values,
    };
    let (group, selector) = match target {
        "clothing" => ("parts", "part"),
        "appearance" => ("attributes", "attribute"),
        _ => return vec![fact(values)],
    };
    let Some(parts) = raw.get(group) else {
        return vec![fact(values)];
    };
    let mut facts = Vec::new();
    if target == "appearance"
        && values.keys().any(|key| {
            matches!(
                key.as_str(),
                "name" | "identityConfirmed" | "description" | "marking" | "known"
            )
        })
    {
        facts.push(fact(values.clone()));
    }
    for part in slot_names(parts).chain(
        parts
            .as_object()
            .into_iter()
            .flatten()
            .map(|(key, _)| key.as_str()),
    ) {
        if target == "clothing" && !GARMENTS.iter().any(|(key, _)| *key == part) {
            continue;
        }
        let mut entry = values.clone();
        if target == "appearance" {
            for field in [
                "name",
                "identityConfirmed",
                "identityCandidate",
                "description",
                "marking",
                "known",
            ] {
                entry.remove(field);
            }
        }
        entry.insert(selector.into(), part.into());
        if let Some(fields) = parts[part].as_object() {
            entry.extend(flatten(fields));
        } else if let Some(label) = clean(&parts[part]) {
            entry.insert("description".into(), label.clone());
            if target == "clothing" {
                entry.insert("type".into(), label);
            }
        }
        facts.push(fact(entry));
    }
    facts
}

fn flatten(values: &Map<String, Value>) -> BTreeMap<String, String> {
    values
        .iter()
        .filter_map(|(key, value)| {
            let text = clean(value).or_else(|| match value {
                Value::Bool(_) | Value::Number(_) => Some(value.to_string()),
                Value::Array(items) => {
                    let list: Vec<_> = items.iter().filter_map(clean).collect();
                    (!list.is_empty()).then(|| list.join("|"))
                }
                _ => None,
            })?;
            Some((key.clone(), text))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{reviewed_facts, vehicle_name};
    use serde_json::json;

    fn legacy_report() -> serde_json::Value {
        json!({
            "metadata_status": "verified_event",
            "confirmed": {
                "native_rule_hashes": ["04e24135"],
                "utterance_en": "",
                "parameters": [{
                    "slot_name": "street",
                    "value_zh": "市中心",
                    "value_en": "Downtown",
                    "value_basis": "verified_original_grammar_expansion",
                    "children": []
                }]
            }
        })
    }

    #[test]
    fn a_reported_source_does_not_overwrite_who_saw_it() {
        // 方案 V2 §D10：`evidence_source`（消息来源限定词）与 values.source
        // （谁说的/什么看到的）分开存，互不覆盖。
        let doc = json!({"metadata_status": "verified_event", "confirmed": {}});
        let annotation = json!({
            "schema_version": 2,
            "ui_relevance": "update",
            "effects": [{
                "target": "visual",
                "operation": "set",
                "values": {"state": "reported", "source": "witness"},
                "qualifiers": {
                    "time_scope": "current",
                    "certainty": "asserted",
                    "evidence_source": "officer"
                }
            }]
        });
        let facts = reviewed_facts(&doc, &annotation);
        let fact = facts
            .iter()
            .find(|fact| fact.target == "visual")
            .expect("visual fact");
        assert_eq!(
            fact.values.get("source").map(String::as_str),
            Some("witness")
        );
        assert_eq!(
            fact.values.get("evidenceSource").map(String::as_str),
            Some("officer")
        );
    }

    #[test]
    fn a_missing_raw_source_falls_back_to_the_evidence_source() {
        let doc = json!({"metadata_status": "verified_event", "confirmed": {}});
        let annotation = json!({
            "schema_version": 2,
            "ui_relevance": "update",
            "effects": [{
                "target": "visual",
                "operation": "set",
                "values": {"state": "reported"},
                "qualifiers": {
                    "time_scope": "current",
                    "certainty": "asserted",
                    "evidence_source": "officer"
                }
            }]
        });
        let facts = reviewed_facts(&doc, &annotation);
        let fact = facts
            .iter()
            .find(|fact| fact.target == "visual")
            .expect("visual fact");
        assert_eq!(
            fact.values.get("source").map(String::as_str),
            Some("officer")
        );
    }

    #[test]
    fn a_legacy_record_recovers_its_reviewed_recipe() {
        // Schema-1 catalogs keep only the branch ref; the recipe table has to
        // supply the effects, otherwise the card is a title with no facts.
        let doc = legacy_report();
        let annotation = json!({
            "schema_version": 1,
            "review_refs": ["native:data.rpf@1ad43000:04e24135:1"]
        });
        let facts = reviewed_facts(&doc, &annotation);
        let place = facts
            .iter()
            .find(|fact| fact.target == "location")
            .and_then(|fact| fact.values.get("place"))
            .cloned();
        assert_eq!(place.as_deref(), Some("市中心"));
        assert_eq!(
            facts
                .iter()
                .find(|fact| fact.target == "location")
                .unwrap()
                .values["role"],
            "abandoned_vehicle_site"
        );
    }

    #[test]
    fn an_inline_annotation_outranks_the_recipe_table() {
        let doc = legacy_report();
        let annotation = json!({
            "schema_version": 1,
            "review_refs": ["native:data.rpf@1ad43000:04e24135:1"],
            "effects": [{
                "target": "search",
                "operation": "set",
                "values": {"state": "searching"},
                "qualifiers": {"time_scope": "current", "certainty": "asserted"}
            }]
        });
        let facts = reviewed_facts(&doc, &annotation);
        assert!(facts.iter().any(|fact| fact.target == "search"));
        assert!(!facts.iter().any(|fact| fact.target == "location"));
    }

    #[test]
    fn a_vehicle_name_keeps_only_the_name() {
        // The slot carries the sentence's wrapper around the car's name.
        for (bound, wanted) in [
            ("在一辆轿跑内", "轿跑"),
            ("一辆轿跑", "轿跑"),
            ("驾驶一辆轿跑", "轿跑"),
            ("在一艘快艇内", "快艇"),
            ("a coupe", "coupe"),
            ("an SUV", "SUV"),
            ("in a coupe", "coupe"),
            ("driving an SUV", "SUV"),
        ] {
            assert_eq!(vehicle_name(bound), wanted, "{bound}");
        }
        // A name that already stands alone is left as it is, including a
        // leading character that looks like the verb.
        for name in ["轿跑", "SUV", "在野马", "驾驶者"] {
            assert_eq!(vehicle_name(name), name, "{name}");
        }
    }
}
