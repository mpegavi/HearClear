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

pub(super) fn reviewed_facts(doc: &Value, annotation: &Value) -> Vec<Fact> {
    let mut slots = Vec::new();
    verified_slots(&doc["confirmed"]["parameters"], false, &mut slots);
    let mut items: Vec<_> = annotation["effects"]
        .as_array()
        .into_iter()
        .flatten()
        .collect();
    let legacy_target = legacy_sentence_target(doc, annotation);
    items.extend(
        annotation["contextual_effects"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|effect| {
                effect["target"]
                    .as_str()
                    .is_some_and(|target| Some(target) == legacy_target)
            }),
    );
    // A named-identity event confirms its own subject even when the annotation
    // carries other effects and no refs to point at the rule.
    if annotation["review_refs"]
        .as_array()
        .is_none_or(Vec::is_empty)
    {
        if let Some(identity) = named_identity(doc, annotation) {
            if !items.contains(&identity) {
                items.push(identity);
            }
        }
    }
    // Reviewed recipes: a record built before schema 2 keeps only the native
    // branch reference. Consult the ported recipe table only when the inline
    // annotation produced nothing, and only for a hash the report verified.
    let mut owned: Vec<Value> = Vec::new();
    let mut recovered: Vec<Value> = Vec::new();
    if items.is_empty() {
        let utterance = doc["confirmed"]["utterance_en"]
            .as_str()
            .unwrap_or_default();
        for reference in annotation["review_refs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            let Some(effects) = scope::effects(doc, reference) else {
                continue;
            };
            if slots.is_empty() {
                recovered = scope::recovered_slots(reference, utterance);
            }
            owned = effects;
            break;
        }
        items.extend(owned.iter());
    }
    let slots: Vec<&Value> = if recovered.is_empty() {
        slots
    } else {
        recovered.iter().collect()
    };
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
            items.extend(branch["effects"].as_array().into_iter().flatten());
        }
    }
    items
        .into_iter()
        .flat_map(|item| facts_from_effect(item, doc, &slots))
        .collect()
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
                        "identity" | "place_name" => text.trim().to_owned(),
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
        agreed_slot(&slots, names)
            .and_then(|row| row["value_zh"].as_str().or(row["value_en"].as_str()))
            .map(|text| bare(text).to_string())
            .filter(|text| !text.is_empty())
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
        ("evidence_source", "source"),
        ("action_phase", "actionPhase"),
        ("observer_id", "observerId"),
        ("observer_scope", "observerScope"),
        ("subject_scope", "subjectScope"),
    ] {
        if let Some(text) = clean(&qualifiers[source]) {
            values.entry(key.into()).or_insert(text);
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
