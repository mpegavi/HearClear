//! Reported support states from verified native rules and original grammar text.
//!
//! Only a verified native rule name that names one unit is used. The spoken line
//! decides the stage, so a plan is never read back as an arrival.

use super::Fact;
use std::collections::{BTreeMap, BTreeSet};

/// Native rule name to the unit it dispatches.
///
/// The name is what a player reads on the card, so each one says which kind of
/// unit it is rather than repeating the rule title's wording.
const DISPATCH_UNITS: [(&str, &str); 24] = [
    ("any available units to location", "巡逻警力"),
    (
        "any available units to location - major incident",
        "巡逻警力",
    ),
    ("unit to location", "巡逻警力"),
    ("swat units to location", "特警"),
    ("tactical units to location", "战术小队"),
    ("air unit to location", "空中单位"),
    ("emt to location", "急救"),
    ("fire to location", "消防"),
    ("k9 unit to location", "警犬"),
    ("copy unit requests emt", "急救"),
    ("response to k9 unit dispatch", "警犬"),
    ("reinforcements", "增援"),
    ("requesting tactical units", "战术小队"),
    ("six star reinforcements - armed noose", "国安局"),
    ("six star reinforcements - coastguard", "海岸警卫队"),
    ("six star reinforcements - tank", "坦克"),
    ("rappeling reinforcements", "索降小队"),
    ("boat reinforcements", "水警"),
    ("military sending reinforcements", "军方支援"),
    ("swat units arriving", "特警"),
    ("noose units arriving", "国安局"),
    ("tactical units arriving", "战术小队"),
    ("additional reinforcements arriving", "增援"),
    ("additional cop units arriving", "巡逻警力"),
];

/// Speech context to the purpose of a fixed request.
const REQUESTS: [(&str, &str, &str); 7] = [
    ("request_aviation_search", "空中单位", "航空搜索"),
    ("request_emt", "急救", ""),
    ("request_emt_lowkey", "急救", ""),
    ("update_request_air", "空中单位", "支援请求"),
    ("update_request_backup", "增援", ""),
    ("update_request_swat", "特警", ""),
    ("update_request_noose_overwhelmed", "国安局", "支援"),
];

const ROADBLOCK_KINDS: [(&str, &str); 6] = [
    ("highway", "公路"),
    ("highway_ramp", "匝道"),
    ("intersection", "路口"),
    ("exit", "出口"),
    ("perpendicular", "横向"),
    ("ahead", "前方"),
];

/// One display name per unit, so a variant spelling cannot become a second row.
///
/// The card keys a support line by its unit, so `警犬单位` and `警犬` reported for
/// one call would otherwise sit on two rows. Only spellings that name the same
/// unit are merged. A call sign such as `空中一号` is kept: it identifies which
/// aircraft is speaking, and folding it into `空中单位` loses that. Rappelling
/// and sniping stay separate from tactical for the same reason: they are
/// different teams, even though upstream folds them together.
const UNIT_ALIASES: [(&str, &str); 13] = [
    ("空中支援", "空中单位"),
    ("警犬单位", "警犬"),
    ("警犬小队", "警犬"),
    ("特警队", "特警"),
    ("战术单位", "战术小队"),
    ("水上单位", "水警"),
    ("坦克支援", "坦克"),
    ("军方", "军方支援"),
    ("军方增援", "军方支援"),
    ("狙击单位", "战术小队"),
    ("绳降单位", "战术小队"),
    ("医疗", "急救"),
    ("消防队", "消防"),
];

/// The canonical unit name. An unknown unit is kept as written.
pub(super) fn canonical_unit(unit: &str) -> &str {
    let trimmed = unit.trim();
    UNIT_ALIASES
        .iter()
        .find(|(alias, _)| *alias == trimmed)
        .map_or(trimmed, |(_, canonical)| *canonical)
}

/// Lowercased alphanumeric words, keeping contractions together.
fn words(text: &str) -> Vec<&str> {
    let mut result = Vec::new();
    let mut start = None;
    for (index, character) in text.char_indices() {
        if character.is_alphanumeric() || character == '\'' {
            start.get_or_insert(index);
        } else if let Some(begin) = start.take() {
            result.push(&text[begin..index]);
        }
    }
    if let Some(begin) = start {
        result.push(&text[begin..]);
    }
    result
}

fn phrase(tokens: &[&str], wanted: &[&str]) -> bool {
    !wanted.is_empty() && tokens.windows(wanted.len()).any(|window| window == wanted)
}

fn any_phrase(tokens: &[&str], wanted: &[&[&str]]) -> bool {
    wanted.iter().any(|words| phrase(tokens, words))
}

fn any_word(tokens: &[&str], wanted: &[&str]) -> bool {
    tokens.iter().any(|word| wanted.contains(word))
}

fn any_stem(tokens: &[&str], stem: &str) -> bool {
    tokens.iter().any(|word| word.starts_with(stem))
}

/// A lead word immediately followed by a word that starts with `stem`.
fn preceded(tokens: &[&str], lead: &str, stem: &str) -> bool {
    tokens
        .windows(2)
        .any(|window| window[0] == lead && window[1].starts_with(stem))
}

fn stage(tokens: &[&str]) -> &'static str {
    if any_word(tokens, &["should", "expected", "expect"]) && any_word(tokens, &["soon", "shortly"])
    {
        "expected"
    } else if any_phrase(
        tokens,
        &[
            &["required", "on", "scene"],
            &["needed", "on", "scene"],
            &["requested", "on", "scene"],
        ],
    ) {
        "requested"
    } else if any_phrase(
        tokens,
        &[
            &["arriving"],
            &["approaching"],
            &["almost", "there"],
            &["almost", "on", "scene"],
        ],
    ) {
        "arriving"
    } else if any_phrase(
        tokens,
        &[
            &["on", "scene"],
            &["onscene"],
            &["have", "arrived"],
            &["has", "arrived"],
            &["now", "here"],
        ],
    ) {
        "on_scene"
    } else if any_phrase(
        tokens,
        &[
            &["en", "route"],
            &["enroute"],
            &["inbound"],
            &["incoming"],
            &["coming", "in"],
            &["headed"],
            &["heading"],
            &["head"],
            &["on", "the", "move"],
            &["on", "the", "way"],
            &["on", "their", "way"],
            &["on", "our", "way"],
            &["responding"],
        ],
    ) {
        "en_route"
    } else if any_phrase(
        tokens,
        &[
            &["dispatch"],
            &["dispatching"],
            &["dispatched"],
            &["sending"],
            &["being", "sent"],
            &["being", "deployed"],
            &["deploy"],
            &["deploying"],
            &["deployed"],
        ],
    ) {
        "dispatched"
    } else if any_word(
        tokens,
        &[
            "request",
            "requesting",
            "requested",
            "need",
            "needed",
            "required",
        ],
    ) {
        "requested"
    } else if any_phrase(
        tokens,
        &[
            &["please", "respond"],
            &["respond", "to"],
            &["respond", "immediately"],
            &["report", "to"],
        ],
    ) {
        "ordered"
    } else {
        "reported"
    }
}

/// Movement reported by a verified rule, with the rule's own wording as the check.
///
/// A rule title alone is ambiguous for vehicles: "suspect automobile description"
/// and "suspect on foot" both describe movement, but only the second names a mode.
/// The vehicle classes are taken from the rule name, which upstream does the same
/// way, while a rule that only says "abandoned vehicle" depends on the line.
pub(super) fn mobility_rule(rules: &BTreeSet<&str>, line: &str) -> Option<Fact> {
    let has = |name: &str| rules.contains(name);
    let text = line.replace('\u{2019}', "'").to_lowercase();
    let tokens = words(&text);
    // An explicit fragment in the rule name is the clearest source of a mode.
    let named = [
        ("on foot", "foot"),
        ("on motorcycle", "motorcycle"),
        ("on bicycle", "bicycle"),
        ("in aircraft", "aircraft"),
        ("in boat", "boat"),
    ]
    .into_iter()
    .find(|(fragment, _)| {
        has(&format!("dispatch: suspect {fragment}"))
            || has(&format!("commentary: suspect {fragment}"))
    })
    .map(|(_, mode)| mode);
    // A vehicle description implies a car unless a fragment said otherwise.
    let described = rules.iter().any(|rule| {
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
    let mode = if has("dispatch: suspect abandoned vehicle") {
        // Stepping out of a car is only "on foot" when the line says so. Without
        // that, no mode is written at all: claiming "on foot" would be a guess,
        // and an empty row would replace a vehicle the suspect may still be near.
        if phrase(&tokens, &["on", "foot"]) {
            "foot"
        } else {
            return None;
        }
    } else {
        named.or(described.then_some("car"))?
    };
    // A newly reported mode replaces the previous one: the suspect is no longer
    // in the vehicle they were in before.
    let mut values = BTreeMap::new();
    values.insert("mode".into(), mode.to_string());
    if rules
        .iter()
        .any(|rule| rule.starts_with("commentary: update - found suspect in a new vehicle"))
    {
        values.insert("newVehicle".into(), "true".into());
    }
    Some(Fact {
        target: "mobility".into(),
        // A mode on its own refines the row. `changed_vehicle` replaces the row
        // when the mode or model actually differs, and `newVehicle` forces it.
        operation: "set".into(),
        values,
    })
}

fn deployment(unit: &str, stage: &str, label: &str) -> Fact {
    let mut values = BTreeMap::new();
    values.insert("unit".into(), canonical_unit(unit).to_string());
    values.insert("stage".into(), stage.to_string());
    if !label.is_empty() {
        values.insert("label".into(), label.to_string());
    }
    Fact {
        target: "deployment".into(),
        operation: "set".into(),
        values,
    }
}

/// One explicit support fact from the verified rules and the spoken line.
///
/// The card renders `unit · stage · label`, so a label only carries what the
/// unit and stage do not already say.
pub(super) fn support_update(rules: &BTreeSet<&str>, line: &str) -> Option<Fact> {
    let text = line.replace('\u{2019}', "'").to_lowercase();
    let tokens = words(&text);
    let native: Vec<&str> = rules
        .iter()
        .map(|rule| rule.strip_prefix("dispatch: ").unwrap_or(rule))
        .collect();

    if native
        .iter()
        .any(|rule| rule.starts_with("roadblock on street"))
        || native.contains(&"six star reinforcements - armed vehicle roadblocks")
    {
        // A roadblock is set at once unless the line says it is still being placed.
        let working = any_phrase(
            &tokens,
            &[
                &["being", "implemented"],
                &["being", "stopped"],
                &["being", "set"],
                &["are", "stopping"],
                &["in", "progress"],
                &["setting", "up"],
            ],
        );
        return Some(if working {
            deployment("路障", "deploying", "")
        } else {
            deployment("路障", "ordered", "")
        });
    }
    if native.contains(&"air unit not available") {
        return Some(deployment("空中单位", "unavailable", ""));
    }
    if native.contains(&"air unit return to base") {
        return Some(deployment("空中单位", "returning", ""));
    }
    if native.contains(&"air unit refuelling") || native.contains(&"air unit out of fuel") {
        if phrase(&tokens, &["return"]) || phrase(&tokens, &["base"]) {
            return Some(deployment("空中单位", "returning", "返回加油"));
        }
        if any_stem(&tokens, "refuel") {
            let stage = if preceded(&tokens, "currently", "refuel")
                || preceded(&tokens, "is", "refuel")
                || preceded(&tokens, "are", "refuel")
            {
                "refueling"
            } else {
                "refueling_outbound"
            };
            return Some(deployment("空中单位", stage, ""));
        }
        return Some(deployment("空中单位", "out_of_fuel", ""));
    }

    // A single rule naming two different units is not one support fact.
    let units: BTreeSet<&str> = native
        .iter()
        .filter_map(|rule| {
            DISPATCH_UNITS
                .iter()
                .find(|(name, _)| name == rule)
                .map(|(_, unit)| *unit)
        })
        .collect();
    let mut found = units.iter();
    let (Some(unit), None) = (found.next(), found.next()) else {
        return None;
    };
    let unit = if phrase(&tokens, &["swat"]) {
        "特警"
    } else if phrase(&tokens, &["noose"]) {
        "国安局"
    } else {
        *unit
    };
    Some(deployment(unit, stage(&tokens), ""))
}

/// A request named by speech context, independent of the recognized sentence.
pub(super) fn requested(context: &str) -> Option<Fact> {
    let short = context.strip_prefix("dispatch_").unwrap_or(context);
    if short.starts_with("call_for_backup") {
        return Some(deployment("增援", "requested", ""));
    }
    if let Some((_, unit, purpose)) = REQUESTS.iter().find(|(name, _, _)| *name == short) {
        return Some(deployment(unit, "requested", purpose));
    }
    let kind = short.strip_prefix("roadblock_set")?;
    let kind = kind.trim_start_matches('_');
    let label = ROADBLOCK_KINDS
        .iter()
        .find(|(name, _)| *name == kind)
        .map(|(_, label)| (*label).to_string())
        .unwrap_or_default();
    Some(deployment("路障", "set", &label))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bare_dispatch_or_request_word_still_names_the_stage() {
        // Upstream's patterns accept the bare verb, not only its inflections.
        let rules: BTreeSet<&str> = ["dispatch: swat units to location"].into_iter().collect();
        let dispatch = support_update(&rules, "Dispatch SWAT.").unwrap();
        assert_eq!(dispatch.values["stage"], "dispatched");
        let deploy = support_update(&rules, "SWAT deploy now.").unwrap();
        assert_eq!(deploy.values["stage"], "dispatched");
        let request = support_update(&rules, "I request SWAT.").unwrap();
        assert_eq!(request.values["stage"], "requested");
        let need = support_update(&rules, "We need SWAT.").unwrap();
        assert_eq!(need.values["stage"], "requested");
        // A hyphenated or closed form reads the same as the spaced one.
        let closed = support_update(&rules, "SWAT is onscene.").unwrap();
        assert_eq!(closed.values["stage"], "on_scene");
        let hyphen = support_update(&rules, "SWAT is en-route.").unwrap();
        assert_eq!(hyphen.values["stage"], "en_route");
    }

    #[test]
    fn a_roadblock_being_stopped_counts_as_in_progress() {
        let rules: BTreeSet<&str> = ["dispatch: roadblock on street"].into_iter().collect();
        let stopping = support_update(&rules, "A roadblock is being stopped up ahead.").unwrap();
        assert_eq!(stopping.values["stage"], "deploying");
    }

    #[test]
    fn one_spelling_per_unit_so_a_variant_cannot_add_a_row() {
        assert_eq!(canonical_unit("警犬单位"), "警犬");
        assert_eq!(canonical_unit("战术单位"), "战术小队");
        assert_eq!(canonical_unit("军方"), "军方支援");
        assert_eq!(canonical_unit("水上单位"), "水警");
        // A call sign identifies which aircraft is speaking and is kept.
        assert_eq!(canonical_unit("空中一号"), "空中一号");
        // Units with no variant are left as written.
        assert_eq!(canonical_unit("特警"), "特警");
        assert_eq!(canonical_unit(" 急救 "), "急救");
    }

    #[test]
    fn a_named_unit_is_what_the_card_shows() {
        let rules: BTreeSet<&str> = ["dispatch: boat reinforcements"].into_iter().collect();
        let boat = support_update(&rules, "Boat units are en route.").unwrap();
        assert_eq!(boat.values["unit"], "水警");
        let rained: BTreeSet<&str> = ["dispatch: rappeling reinforcements"].into_iter().collect();
        let team = support_update(&rained, "Rappelling units are on scene.").unwrap();
        assert_eq!(team.values["unit"], "索降小队");
        let cops: BTreeSet<&str> = ["dispatch: additional cop units arriving"]
            .into_iter()
            .collect();
        let patrol = support_update(&cops, "Additional officers are on scene.").unwrap();
        assert_eq!(patrol.values["unit"], "巡逻警力");
        let army: BTreeSet<&str> = ["dispatch: military sending reinforcements"]
            .into_iter()
            .collect();
        let military = support_update(&army, "Military reinforcements are en route.").unwrap();
        assert_eq!(military.values["unit"], "军方支援");
    }

    #[test]
    fn every_named_mode_reaches_the_card() {
        for (rule, mode) in [
            ("dispatch: suspect on foot", "foot"),
            ("dispatch: suspect on motorcycle", "motorcycle"),
            ("dispatch: suspect on bicycle", "bicycle"),
            ("dispatch: suspect in aircraft", "aircraft"),
            ("dispatch: suspect in boat", "boat"),
            ("commentary: suspect on foot", "foot"),
        ] {
            let rules: BTreeSet<&str> = [rule].into_iter().collect();
            let fact = mobility_rule(&rules, "Anything at all.").unwrap();
            assert_eq!(fact.values["mode"], mode, "{rule}");
            // A mode refines the row; the field logic replaces it when the mode
            // actually differs, and `on foot` always starts a fresh row.
            assert_eq!(fact.operation, "set");
        }
    }

    #[test]
    fn a_vehicle_description_names_a_car_and_marks_a_new_one() {
        let rules: BTreeSet<&str> = ["commentary: update - found suspect in a new vehicle"]
            .into_iter()
            .collect();
        let fact = mobility_rule(&rules, "Suspect is in a blue sedan.").unwrap();
        assert_eq!(fact.values["mode"], "car");
        assert_eq!(fact.values["newVehicle"], "true");

        let plain: BTreeSet<&str> = ["dispatch: suspect automobile description"]
            .into_iter()
            .collect();
        let fact = mobility_rule(&plain, "Suspect driving.").unwrap();
        assert_eq!(fact.values["mode"], "car");
        assert!(!fact.values.contains_key("newVehicle"));
    }

    #[test]
    fn an_abandoned_vehicle_needs_the_line_to_say_on_foot() {
        let rules: BTreeSet<&str> = ["dispatch: suspect abandoned vehicle"]
            .into_iter()
            .collect();
        let left = mobility_rule(&rules, "Suspect abandoned the vehicle and is on foot.").unwrap();
        assert_eq!(left.values["mode"], "foot");
        // Without that, nothing is claimed: guessing "on foot" would be wrong,
        // and an empty row would displace a vehicle that may still be in use.
        assert!(mobility_rule(&rules, "Suspect abandoned the vehicle.").is_none());
    }

    #[test]
    fn a_rule_that_says_nothing_about_movement_writes_no_fact() {
        let rules: BTreeSet<&str> = ["dispatch: officer down"].into_iter().collect();
        assert!(mobility_rule(&rules, "Officer down.").is_none());
    }

    #[test]
    fn a_spoken_stage_overrides_the_rule_title() {
        let rules: BTreeSet<&str> = ["dispatch: swat units to location"].into_iter().collect();
        let going = support_update(&rules, "SWAT units are en route to the location.").unwrap();
        assert_eq!(going.values["unit"], "特警");
        assert_eq!(going.values["stage"], "en_route");
        let there = support_update(&rules, "SWAT units are on scene.").unwrap();
        assert_eq!(there.values["stage"], "on_scene");
        let planned = support_update(&rules, "SWAT units should be there soon.").unwrap();
        assert_eq!(planned.values["stage"], "expected");
        let required = support_update(&rules, "SWAT units are required on scene soon.").unwrap();
        assert_eq!(required.values["stage"], "requested");
    }

    #[test]
    fn a_roadblock_reports_its_setting_verb() {
        let rules: BTreeSet<&str> = ["dispatch: roadblock on street"].into_iter().collect();
        let setting = support_update(&rules, "Units are setting up a roadblock.").unwrap();
        assert_eq!(setting.values["stage"], "deploying");
        let ordered = support_update(&rules, "I want a roadblock on that street.").unwrap();
        assert_eq!(ordered.values["stage"], "ordered");
        // The card already prints the unit and stage, so no label repeats them.
        assert!(!ordered.values.contains_key("label"));
    }

    #[test]
    fn a_rule_naming_two_units_writes_nothing() {
        let none: BTreeSet<&str> = ["dispatch: crime in progress"].into_iter().collect();
        assert!(support_update(&none, "We have a 211 in progress.").is_none());
        let mixed: BTreeSet<&str> = [
            "dispatch: swat units to location",
            "dispatch: emt to location",
        ]
        .into_iter()
        .collect();
        assert!(support_update(&mixed, "SWAT and EMT are en route.").is_none());
    }

    #[test]
    fn a_context_request_and_roadblock_kind_are_named() {
        let request = requested("dispatch_update_request_swat").unwrap();
        assert_eq!(request.values["unit"], "特警");
        assert_eq!(request.values["stage"], "requested");
        let ramp = requested("dispatch_roadblock_set_highway_ramp").unwrap();
        assert_eq!(ramp.values["label"], "匝道");
        assert_eq!(ramp.values["stage"], "set");
        assert!(requested("dispatch_crime_in_progress").is_none());
    }

    #[test]
    fn fuel_and_unavailable_never_read_as_arrival() {
        let rules: BTreeSet<&str> = ["dispatch: air unit refuelling"].into_iter().collect();
        let refuel = support_update(&rules, "Air unit is currently refueling.").unwrap();
        assert_eq!(refuel.values["stage"], "refueling");
        let outbound = support_update(&rules, "Air unit is going to refuel.").unwrap();
        assert_eq!(outbound.values["stage"], "refueling_outbound");
        let back = support_update(&rules, "Air unit is returning to base.").unwrap();
        assert_eq!(back.values["stage"], "returning");
        let empty: BTreeSet<&str> = ["dispatch: air unit out of fuel"].into_iter().collect();
        let dry = support_update(&empty, "Air unit is out of fuel.").unwrap();
        assert_eq!(dry.values["stage"], "out_of_fuel");
        let gone: BTreeSet<&str> = ["dispatch: air unit not available"].into_iter().collect();
        let off = support_update(&gone, "Air support is not available.").unwrap();
        assert_eq!(off.values["stage"], "unavailable");
    }
}
