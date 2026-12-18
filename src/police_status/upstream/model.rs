//! 上游 Veyra 状态卡的输入快照。
//!
//! 事实来源仍是 HearClear 已归并的 `Intelligence.fields`；这里按上游
//! `police_metadata.py` 的状态归约重算一份上游形状的快照：`wantedStyle` / `action`、
//! 移动与载具文字、位置投影、外观与衣着分栏、支援单位与通报。

use std::collections::{BTreeMap, BTreeSet};

use super::super::composer;
use super::{FieldKey, KnownField};

/// 上游支持单位名；HearClear 的规范名与上游略有差异，进快照前统一。
pub(crate) fn upstream_unit(unit: &str) -> &str {
    match unit {
        "战术小队" => "战术单位",
        "水警" => "水上单位",
        "军方支援" => "军方",
        other => other,
    }
}

pub(crate) fn is_visible_support_unit(unit: &str) -> bool {
    matches!(
        unit,
        "空中单位"
            | "特警"
            | "战术单位"
            | "国安局"
            | "军方"
            | "坦克"
            | "路障"
            | "警犬"
            | "水上单位"
            | "海岸警卫队"
    )
}

const DEPLOYMENT_ROLES: [&str; 24] = [
    "unit_destination",
    "police_destination",
    "deployment_destination",
    "support_destination",
    "search_area",
    "police_search_area",
    "roadblock_site",
    "business_lockdown_area",
    "unit_area",
    "police_operating_area",
    "police_road_closure",
    "police_breach_target",
    "unit_search_area",
    "unit_response_area",
    "police_watch_area",
    "police_response_site",
    "perimeter_area",
    "road_closure",
    "roadblock_location",
    "police_operation",
    "verification_area",
    "unit_position",
    "unit_location",
    "police_position",
];

const KNOWN_ROLES: [&str; 26] = [
    "reported",
    "observed",
    "last_seen",
    "last_sighting",
    "last_reported",
    "possible_sighting",
    "possible_vicinity",
    "recorded_sighting",
    "last_reported_vicinity",
    "nearby",
    "last_seen_generic_site",
    "possible_presence",
    "outside",
    "beyond",
    "suspect_at_large_area",
    "camera_sighting",
    "entered_area",
    "reported_inside",
    "caller_reported",
    "alarm_site",
    "relative_position",
    "possible_location",
    "incident",
    "incident_site",
    "last_reported_incident_site",
    "possible_incident_site",
];

fn is_deployment_role(role: &str) -> bool {
    DEPLOYMENT_ROLES.contains(&role)
}

fn is_known_role(role: &str) -> bool {
    KNOWN_ROLES.contains(&role)
}

pub(crate) fn location_is_deployment(role: &str) -> bool {
    is_deployment_role(role)
}

pub(crate) fn location_is_known(role: &str) -> bool {
    is_known_role(role)
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Vision {
    pub state: String,
    pub detail: String,
    pub updated_at: f64,
    pub time_scope: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Search {
    pub state: String,
    pub label: String,
    pub updated_at: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct WantedStyle {
    pub state: String,
    pub updated_at: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Action {
    pub state: String,
    pub label: String,
    pub updated_at: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Threat {
    pub label: String,
    pub certainty: String,
    pub updated_at: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Tracker {
    pub active: bool,
    pub state: String,
    pub label: String,
    pub has_new_location: bool,
    pub updated_at: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Mobility {
    pub mode: String,
    pub reported_mode: String,
    pub model: String,
    pub vehicle_class: String,
    pub description: String,
    pub color_key: String,
    pub color_label: String,
    pub updated_at: f64,
    pub possible: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Person {
    pub subject_id: String,
    pub name: String,
    pub identity_confirmed: bool,
    pub description: String,
    pub marking: String,
    pub marking_updated_at: Option<f64>,
    pub known: bool,
    pub dye_marked: bool,
    pub updated_at: f64,
    pub report_id: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Garment {
    pub part: String,
    pub kind: String,
    pub type_key: String,
    pub color_key: String,
    pub color_label: String,
    pub description: String,
    pub updated_at: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ClothingPerson {
    pub subject_id: String,
    pub report_id: String,
    pub parts: BTreeMap<String, Garment>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Location {
    pub place: String,
    pub direction: String,
    pub heading: String,
    pub role: String,
    pub source: String,
    pub time_scope: String,
    pub updated_at: f64,
    pub kind: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Deployment {
    pub unit: String,
    pub stage: String,
    pub label: String,
    pub direction: String,
    pub additional: bool,
    pub notice_only: bool,
    pub asset_id: String,
    pub updated_at: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Suspects {
    pub state: String,
    pub label: String,
    pub identified: bool,
    pub updated_at: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct UpstreamStatus {
    pub visual: Option<Vision>,
    pub search: Option<Search>,
    pub wanted_style: Option<WantedStyle>,
    pub action: Option<Action>,
    pub threat: Option<Threat>,
    pub tracker: Option<Tracker>,
    pub mobility: Option<Mobility>,
    pub display_location: Option<Location>,
    pub location: Option<Location>,
    pub known_location: Option<Location>,
    pub deployment_location: Option<Location>,
    pub people: Vec<Person>,
    pub appearance: Option<Person>,
    pub clothing: Vec<ClothingPerson>,
    pub deployments: Vec<Deployment>,
    pub deployment_plans: Vec<Deployment>,
    pub deployment_notice: Option<Deployment>,
    pub suspects: Option<Suspects>,
    pub intelligence_update: Option<f64>,
}

impl UpstreamStatus {
    pub(crate) fn is_empty(&self) -> bool {
        self.visual.is_none()
            && self.search.is_none()
            && self.wanted_style.is_none()
            && self.action.is_none()
            && self.threat.is_none()
            && self.tracker.is_none()
            && self.mobility.is_none()
            && self.display_location.is_none()
            && self.location.is_none()
            && self.known_location.is_none()
            && self.deployment_location.is_none()
            && self.people.is_empty()
            && self.appearance.is_none()
            && self.clothing.is_empty()
            && self.deployments.is_empty()
            && self.deployment_plans.is_empty()
            && self.deployment_notice.is_none()
            && self.suspects.is_none()
            && self.intelligence_update.is_none()
    }
}

fn get<'a>(field: &'a KnownField, key: &str) -> &'a str {
    field.value(key)
}

fn nonempty(value: &str) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn parse_bool(value: &str) -> bool {
    matches!(value.trim(), "true" | "1" | "yes")
}

fn eligible_scope(field: &KnownField) -> bool {
    !matches!(get(field, "timeScope"), "historical" | "future")
}

fn latest<'a, F>(
    fields: &'a BTreeMap<FieldKey, KnownField>,
    target: &str,
    mut accept: F,
) -> Option<(&'a FieldKey, &'a KnownField)>
where
    F: FnMut(&FieldKey, &KnownField) -> bool,
{
    fields
        .iter()
        .filter(|(key, field)| key.target == target && accept(key, field))
        .max_by(|(left_key, left), (right_key, right)| {
            left.observed_at
                .total_cmp(&right.observed_at)
                .then_with(|| right_key.detail.is_empty().cmp(&left_key.detail.is_empty()))
        })
}

fn build_visual(fields: &BTreeMap<FieldKey, KnownField>) -> Option<Vision> {
    // 优先无范围限定的目视；同一时刻再看最新观察。
    let mut best: Option<(&FieldKey, &KnownField)> = None;
    for (key, field) in fields {
        if key.target != "visual"
            || !eligible_scope(field)
            || get(field, "evidenceCertainty") == "possible"
        {
            continue;
        }
        let state = get(field, "state");
        if !matches!(
            state,
            "visual" | "regained" | "lost" | "reported" | "suspected"
        ) {
            continue;
        }
        let replace = match best {
            None => true,
            Some((best_key, best_field)) => field
                .observed_at
                .total_cmp(&best_field.observed_at)
                .then_with(|| best_key.detail.is_empty().cmp(&key.detail.is_empty()))
                .is_gt(),
        };
        if replace {
            best = Some((key, field));
        }
    }
    best.map(|(key, field)| Vision {
        state: get(field, "state").to_owned(),
        detail: nonempty(get(field, "detail"))
            .or_else(|| {
                if key.detail.is_empty() || key.detail.starts_with('|') {
                    None
                } else {
                    Some(key.detail.clone())
                }
            })
            .unwrap_or_default(),
        updated_at: field.observed_at,
        time_scope: get(field, "timeScope").to_owned(),
    })
}

fn build_search(fields: &BTreeMap<FieldKey, KnownField>) -> Option<Search> {
    latest(fields, "search", |key, field| {
        key.subject.is_empty()
            && eligible_scope(field)
            && get(field, "evidenceCertainty") != "possible"
            && matches!(get(field, "state"), "active" | "ordered" | "standdown")
    })
    .map(|(_, field)| Search {
        state: get(field, "state").to_owned(),
        label: get(field, "label").to_owned(),
        updated_at: field.observed_at,
    })
}

fn threat_label(field: &KnownField) -> Option<String> {
    let possible = get(field, "evidenceCertainty") == "possible";
    let certainty = nonempty(get(field, "certainty")).unwrap_or_else(|| "suspected".to_owned());
    let confirmed = !possible && certainty == "confirmed";
    let raw = ["label", "weapon", "weaponLabel", "description", "type"]
        .into_iter()
        .map(|name| get(field, name).trim())
        .find(|text| !text.is_empty())
        .unwrap_or("");
    if get(field, "armed") == "false" && raw.is_empty() && get(field, "certainty").is_empty() {
        return None;
    }
    if raw.is_empty() && get(field, "certainty").is_empty() && get(field, "armed").is_empty() {
        return None;
    }
    let heavy = ["重武", "RPG", "榴弹", "爆炸", "手雷", "燃烧瓶"]
        .iter()
        .any(|word| raw.contains(word) || get(field, "certainty").contains(word));
    Some(if heavy {
        "重武器".to_owned()
    } else if confirmed {
        "确认持械".to_owned()
    } else {
        "疑似持械".to_owned()
    })
}

fn build_threat(fields: &BTreeMap<FieldKey, KnownField>) -> Option<Threat> {
    // 上游 `_summarize_threats`：已确认优先，其次按更新时间取最新一条。
    fields
        .iter()
        .filter(|(key, field)| {
            key.target == "threat"
                && key.subject != "suspect_c"
                && eligible_scope(field)
                && get(field, "timeScope") != "future"
        })
        .filter_map(|(_, field)| {
            let label = threat_label(field)?;
            let possible = get(field, "evidenceCertainty") == "possible";
            let certainty =
                nonempty(get(field, "certainty")).unwrap_or_else(|| "suspected".to_owned());
            let certainty = if possible {
                "suspected".to_owned()
            } else {
                certainty
            };
            Some(Threat {
                label,
                certainty,
                updated_at: field.observed_at,
            })
        })
        .max_by(|left, right| {
            (left.certainty == "confirmed")
                .cmp(&(right.certainty == "confirmed"))
                .then_with(|| left.updated_at.total_cmp(&right.updated_at))
        })
}

fn build_tracker(fields: &BTreeMap<FieldKey, KnownField>) -> Option<Tracker> {
    latest(fields, "tracker", |_, field| eligible_scope(field)).map(|(_, field)| Tracker {
        active: get(field, "active") != "false",
        state: get(field, "state").to_owned(),
        label: get(field, "label").to_owned(),
        has_new_location: parse_bool(get(field, "hasNewLocation")),
        updated_at: field.observed_at,
    })
}

const COLOR_DESCRIPTORS: [&str; 7] = [
    "branded",
    "wrapped",
    "multi-colored",
    "brightly colored",
    "dark colored",
    "light colored",
    "multicolored",
];

fn mode_label(mode: &str) -> Option<&'static str> {
    match mode {
        "foot" => Some("徒步"),
        "motorcycle" => Some("摩托车"),
        "bicycle" => Some("自行车"),
        "aircraft" => Some("航空器"),
        "boat" => Some("船只"),
        "parachute" => Some("降落伞"),
        "swimming" => Some("游泳"),
        "train" => Some("列车"),
        "airborne" => Some("空中移动"),
        "vehicle" => Some("载具"),
        _ => None,
    }
}

fn build_mobility(fields: &BTreeMap<FieldKey, KnownField>) -> Option<Mobility> {
    let (_, field) = latest(fields, "mobility", |_, field| eligible_scope(field))?;
    let raw_mode = get(field, "mode");
    let (mode, reported_mode) = match raw_mode {
        "swimming" | "parachute" | "airborne" => ("foot".to_owned(), raw_mode.to_owned()),
        other => (other.to_owned(), String::new()),
    };
    let model = get(field, "model").to_owned();
    let vehicle_class = get(field, "vehicleClass").to_owned();
    let color_key = get(field, "colorKey").to_owned();
    let color_label = get(field, "colorLabel").to_owned();
    let movement_detail = get(field, "movementDetail").to_owned();
    let modifier = get(field, "modifier").to_owned();
    let era = get(field, "era").to_owned();
    let explicit_description = get(field, "description").to_owned();

    let name = nonempty(&model)
        .or_else(|| nonempty(&vehicle_class))
        .or_else(|| mode_label(&mode).map(str::to_owned))
        .or_else(|| nonempty(&movement_detail))
        .or_else(|| nonempty(&explicit_description))
        .unwrap_or_else(|| "未知车辆".to_owned());
    let mut parts: Vec<String> = Vec::new();
    let mut push = |text: &str| {
        let text = text.trim();
        if !text.is_empty() && !parts.iter().any(|part| part == text) {
            parts.push(text.to_owned());
        }
    };
    push(&movement_detail);
    push(&modifier);
    if COLOR_DESCRIPTORS.contains(&color_key.as_str()) {
        push(&color_label);
    }
    if !model.is_empty() {
        push(&era);
    }
    let mut description = parts.join(" · ");
    if !description.is_empty() {
        description.push_str(" · ");
    }
    description.push_str(&name);
    if get(field, "evidenceCertainty") == "possible" && !description.starts_with("可能：") {
        description = format!("可能：{description}");
    }
    if raw_mode.is_empty()
        && model.is_empty()
        && vehicle_class.is_empty()
        && explicit_description.is_empty()
        && movement_detail.is_empty()
    {
        return None;
    }
    Some(Mobility {
        mode: if raw_mode.is_empty() && model.is_empty() && vehicle_class.is_empty() {
            String::new()
        } else {
            mode
        },
        reported_mode,
        model,
        vehicle_class,
        description,
        color_key,
        color_label,
        updated_at: field.observed_at,
        possible: get(field, "evidenceCertainty") == "possible",
    })
}

fn qualify_possible(text: String, possible: bool) -> String {
    if possible && !text.is_empty() && !text.starts_with("可能") && !text.starts_with("疑似") {
        format!("可能：{text}")
    } else {
        text
    }
}

fn build_people(fields: &BTreeMap<FieldKey, KnownField>) -> Vec<Person> {
    let mut groups: BTreeMap<String, Vec<(&FieldKey, &KnownField)>> = BTreeMap::new();
    let mut order: Vec<String> = Vec::new();
    for (key, field) in fields {
        if key.target != "appearance" || !eligible_scope(field) {
            continue;
        }
        let id = if !key.subject.is_empty() {
            key.subject.clone()
        } else if !get(field, "subjectId").trim().is_empty() {
            get(field, "subjectId").trim().to_owned()
        } else {
            "unattributed".to_owned()
        };
        if id == "suspect_c" {
            continue;
        }
        if !groups.contains_key(&id) {
            order.push(id.clone());
        }
        groups.entry(id).or_default().push((key, field));
    }
    let mut people = Vec::new();
    for id in order {
        let items = &groups[&id];
        let mut name = String::new();
        let mut identity_confirmed = false;
        let mut known = false;
        let mut dye_marked = false;
        let mut marking = String::new();
        let mut marking_updated_at: Option<f64> = None;
        let mut base_description = String::new();
        let mut updated_at: Option<f64> = None;
        let mut report_id = String::new();
        let mut attributes: Vec<(u8, String, String, f64)> = Vec::new();
        for (key, field) in items {
            updated_at =
                Some(updated_at.map_or(field.observed_at, |at: f64| at.max(field.observed_at)));
            if report_id.is_empty() && !field.source.is_empty() {
                report_id = field.source.clone();
            }
            if name.is_empty() {
                name = get(field, "name").trim().to_owned();
            }
            identity_confirmed |= parse_bool(get(field, "identityConfirmed"));
            known |= parse_bool(get(field, "known"));
            dye_marked |= parse_bool(get(field, "dyeMarked"));
            let mark = get(field, "marking").trim();
            if !mark.is_empty() && marking_updated_at.is_none_or(|at| field.observed_at >= at) {
                marking = mark.to_owned();
                marking_updated_at = Some(field.observed_at);
            }
            let possible = get(field, "evidenceCertainty") == "possible";
            let attribute = get(field, "attribute").trim();
            if !attribute.is_empty() {
                if let Some(text) = composer::appearance_attribute_text_from(attribute, |name| {
                    nonempty(get(field, name))
                }) {
                    let rank = composer::appearance_attribute_rank(attribute);
                    attributes.push((
                        rank,
                        attribute.to_owned(),
                        qualify_possible(text, possible),
                        field.observed_at,
                    ));
                }
            }
            let description = get(field, "description").trim();
            if base_description.is_empty() && !description.is_empty() {
                base_description = qualify_possible(description.to_owned(), possible);
            }
            let _ = key;
        }
        attributes.sort_by(|left, right| {
            left.0
                .cmp(&right.0)
                .then_with(|| left.1.cmp(&right.1))
                .then_with(|| left.2.cmp(&right.2))
        });
        attributes.dedup_by(|left, right| left.2 == right.2);
        // 被更长属性包含的短属性删掉；性别与族裔矛盾时保留更新的那条。
        let mut dropped = vec![false; attributes.len()];
        for index in 0..attributes.len() {
            let (_, attribute, text, time) = &attributes[index];
            let gender = matches!(attribute.as_str(), "gender" | "sex");
            for other in 0..attributes.len() {
                if other == index {
                    continue;
                }
                let (_, other_attribute, other_text, other_time) = &attributes[other];
                let other_gender = matches!(other_attribute.as_str(), "gender" | "sex");
                if other_text.len() > text.len() && other_text.contains(text.as_str()) {
                    if *other_time >= *time {
                        dropped[index] = true;
                    } else {
                        dropped[other] = true;
                    }
                    continue;
                }
                let contradiction = gender != other_gender
                    && (text.contains('男') || text.contains('女'))
                    && (other_text.contains('男') || other_text.contains('女'));
                if contradiction {
                    if time > other_time {
                        dropped[other] = true;
                    } else if other_time > time {
                        dropped[index] = true;
                    } else if gender {
                        dropped[index] = true;
                    } else {
                        dropped[other] = true;
                    }
                }
            }
        }
        let kept: Vec<_> = attributes
            .iter()
            .enumerate()
            .filter(|(index, _)| !dropped[*index])
            .map(|(_, item)| item)
            .collect();
        // 上游 `_appearance_description` 用「 · 」连接；子串/矛盾项已在上面清理。
        let combined = kept
            .iter()
            .map(|(_, _, text, _)| text.as_str())
            .collect::<Vec<_>>()
            .join(" · ");
        let description = if !combined.is_empty() {
            if !base_description.is_empty()
                && !composer::appearance_description_covered(&base_description, &combined)
            {
                format!("{base_description} · {combined}")
            } else {
                combined
            }
        } else {
            base_description
        };
        let updated_at = updated_at.unwrap_or(0.0);
        if description.is_empty() && marking.is_empty() && !known && !identity_confirmed {
            continue;
        }
        people.push(Person {
            subject_id: id,
            name,
            identity_confirmed,
            description,
            marking,
            marking_updated_at,
            known,
            dye_marked,
            updated_at,
            report_id,
        });
    }
    people
}

fn build_clothing(fields: &BTreeMap<FieldKey, KnownField>) -> Vec<ClothingPerson> {
    let mut people: Vec<ClothingPerson> = Vec::new();
    for (key, field) in fields {
        if key.target != "clothing" || !eligible_scope(field) {
            continue;
        }
        let subject = if !key.subject.is_empty() {
            key.subject.clone()
        } else if !get(field, "subjectId").trim().is_empty() {
            get(field, "subjectId").trim().to_owned()
        } else {
            "unattributed".to_owned()
        };
        if subject == "suspect_c" {
            continue;
        }
        let part = nonempty(get(field, "part"))
            .or_else(|| nonempty(&key.detail))
            .unwrap_or_default();
        if !matches!(part.as_str(), "headgear" | "top" | "bottom" | "fullBody") {
            continue;
        }
        let possible = get(field, "evidenceCertainty") == "possible";
        let raw_description = get(field, "description").trim().to_owned();
        let raw_kind = nonempty(get(field, "type"))
            .or_else(|| nonempty(get(field, "typeKey")))
            .or_else(|| nonempty(&raw_description))
            .unwrap_or_default();
        let color_label = get(field, "colorLabel").trim().to_owned();
        let color_key = get(field, "colorKey").trim().to_owned();
        let mut description = String::new();
        if !color_label.is_empty() && !raw_kind.is_empty() {
            description = format!("{color_label} · {raw_kind}");
        } else if !raw_kind.is_empty() {
            description = raw_kind.clone();
        } else if !raw_description.is_empty() {
            description = raw_description.clone();
        }
        if description.is_empty() {
            continue;
        }
        let kind = qualify_possible(raw_kind, possible);
        let description = qualify_possible(description, possible);
        let garment = Garment {
            part: part.clone(),
            kind,
            type_key: get(field, "typeKey").to_owned(),
            color_key,
            color_label,
            description,
            updated_at: field.observed_at,
        };
        let report_id = field.source.clone();
        let position = people
            .iter()
            .position(|person| person.subject_id == subject);
        let person = match position {
            Some(index) => &mut people[index],
            None => {
                people.push(ClothingPerson {
                    subject_id: subject.clone(),
                    report_id,
                    parts: BTreeMap::new(),
                });
                people.last_mut().expect("just pushed")
            }
        };
        let replace = person
            .parts
            .get(&part)
            .is_none_or(|old| old.updated_at <= garment.updated_at);
        if replace {
            person.parts.insert(part, garment);
        }
    }
    people
}

fn location_kind(role: &str) -> Option<&'static str> {
    if is_deployment_role(role) {
        Some("deployment")
    } else if is_known_role(role) {
        Some("known")
    } else {
        None
    }
}

fn build_locations(
    fields: &BTreeMap<FieldKey, KnownField>,
) -> (
    Option<Location>,
    Option<Location>,
    Option<Location>,
    Option<Location>,
) {
    let mut display: Option<Location> = None;
    let mut deployment: Option<Location> = None;
    let mut known: Option<Location> = None;
    for (key, field) in fields {
        if key.target != "location" || get(field, "timeScope") == "future" {
            continue;
        }
        let place = get(field, "place").trim();
        if place.is_empty() {
            continue;
        }
        let place = qualify_possible(
            place.to_owned(),
            get(field, "evidenceCertainty") == "possible",
        );
        let role = nonempty(get(field, "role")).unwrap_or_else(|| "reported".to_owned());
        let Some(kind) = location_kind(&role) else {
            continue;
        };
        let source = nonempty(get(field, "source"))
            .or_else(|| nonempty(get(field, "evidenceSource")))
            .unwrap_or_else(|| "unknown".to_owned());
        let location = Location {
            place,
            direction: get(field, "direction").to_owned(),
            heading: get(field, "heading").to_owned(),
            role,
            source,
            time_scope: get(field, "timeScope").to_owned(),
            updated_at: field.observed_at,
            kind: kind.to_owned(),
        };
        let newer = |slot: &Option<Location>| {
            slot.as_ref()
                .is_none_or(|old| location.updated_at >= old.updated_at)
        };
        if newer(&display) {
            display = Some(location.clone());
        }
        match kind {
            "deployment" if newer(&deployment) => deployment = Some(location),
            "known" if newer(&known) => known = Some(location),
            _ => {}
        }
    }
    let location = known.clone();
    (display, location, known, deployment)
}

fn build_support(
    fields: &BTreeMap<FieldKey, KnownField>,
) -> (Vec<Deployment>, Vec<Deployment>, Option<Deployment>) {
    let mut deployments = Vec::new();
    let mut plans = Vec::new();
    for (key, field) in fields {
        if key.target != "deployment" {
            continue;
        }
        if get(field, "timeScope") == "historical" {
            continue;
        }
        let unit_raw = nonempty(get(field, "unit"))
            .or_else(|| nonempty(&key.subject))
            .unwrap_or_default();
        let unit = upstream_unit(&unit_raw).to_owned();
        if !is_visible_support_unit(&unit) {
            continue;
        }
        let mut stage = get(field, "stage").trim().to_owned();
        let direction = get(field, "direction").trim().to_owned();
        if unit == "路障" && stage == "set" {
            stage = "on_scene".to_owned();
        }
        if stage == "out_of_fuel" {
            stage = "unavailable".to_owned();
        }
        if stage == "arrived" || stage == "deployed" || stage == "assigned" {
            stage = "on_scene".to_owned();
        }
        let label = get(field, "label").to_owned();
        let item = Deployment {
            unit,
            stage,
            label,
            direction,
            additional: parse_bool(get(field, "additional")),
            notice_only: false,
            asset_id: field.source.clone(),
            updated_at: field.observed_at,
        };
        if matches!(key.detail.as_str(), "plan" | "plan_bare") {
            plans.push(item);
        } else if key.detail.is_empty() {
            deployments.push(item);
        }
    }
    // 单位通报（单个/部分）在上游是 deploymentNotice，而不是大事件卡片。
    let notice = fields
        .iter()
        .filter(|(key, field)| {
            key.target == "majorEvent"
                && get(field, "kind") == "unit_report"
                && !get(field, "unit").is_empty()
        })
        .max_by(|(_, left), (_, right)| left.observed_at.total_cmp(&right.observed_at))
        .map(|(_, field)| {
            let unit = upstream_unit(get(field, "unit")).to_owned();
            let mut stage = get(field, "stage").trim().to_owned();
            if stage == "arrived" || stage == "deployed" || stage == "set" {
                stage = "on_scene".to_owned();
            }
            if stage == "out_of_fuel" {
                stage = "unavailable".to_owned();
            }
            if unit == "路障" && stage == "set" {
                stage = "on_scene".to_owned();
            }
            Deployment {
                unit,
                stage,
                label: get(field, "label").to_owned(),
                direction: get(field, "direction").to_owned(),
                additional: parse_bool(get(field, "additional")),
                notice_only: true,
                asset_id: field.source.clone(),
                updated_at: field.observed_at,
            }
        })
        .filter(|notice| {
            is_visible_support_unit(&notice.unit)
                && !notice.stage.is_empty()
                && notice.stage != "reported"
        });
    (deployments, plans, notice)
}

fn build_suspects(fields: &BTreeMap<FieldKey, KnownField>) -> Option<Suspects> {
    latest(fields, "suspects", |key, field| {
        key.subject.is_empty()
            && eligible_scope(field)
            && matches!(get(field, "state"), "identified" | "multiple" | "split")
    })
    .map(|(_, field)| {
        let state = get(field, "state").to_owned();
        let label = nonempty(get(field, "label")).unwrap_or_else(|| match state.as_str() {
            "identified" => "身份已确认".to_owned(),
            "split" => "嫌犯分头行动".to_owned(),
            "multiple" => "多名嫌犯".to_owned(),
            _ => String::new(),
        });
        Suspects {
            identified: state == "identified",
            state,
            label,
            updated_at: field.observed_at,
        }
    })
}

fn wanted_phase(fields: &BTreeMap<FieldKey, KnownField>) -> Option<(String, f64)> {
    latest(fields, "wantedPhase", |key, field| {
        key.subject.is_empty()
            && eligible_scope(field)
            && get(field, "evidenceCertainty") != "possible"
            && matches!(
                get(field, "state"),
                "heat" | "reported" | "responding" | "pursuit" | "visual_lost" | "inactive"
            )
    })
    .map(|(_, field)| (get(field, "state").to_owned(), field.observed_at))
}

fn style_known(
    people: &[Person],
    clothing: &[ClothingPerson],
    mobility: Option<&Mobility>,
    suspects: Option<&Suspects>,
    fields: &BTreeMap<FieldKey, KnownField>,
) -> bool {
    if suspects.is_some_and(|value| value.identified || value.state == "identified") {
        return true;
    }
    let _ = people;
    for (key, field) in fields {
        if key.target == "appearance"
            && key.subject != "suspect_c"
            && eligible_scope(field)
            && get(field, "evidenceCertainty") != "possible"
            && (parse_bool(get(field, "identityConfirmed"))
                || parse_bool(get(field, "known"))
                || !get(field, "description").trim().is_empty()
                || !get(field, "marking").trim().is_empty())
        {
            return true;
        }
    }
    let _ = clothing;
    for (key, field) in fields {
        if key.target == "clothing"
            && key.subject != "suspect_c"
            && eligible_scope(field)
            && get(field, "evidenceCertainty") != "possible"
            && (!get(field, "description").trim().is_empty()
                || !get(field, "type").trim().is_empty()
                || !get(field, "typeKey").trim().is_empty())
        {
            return true;
        }
    }
    if let Some(mobility) = mobility {
        if !mobility.possible
            && mobility.mode != "foot"
            && (!mobility.model.is_empty()
                || !mobility.vehicle_class.is_empty()
                || !mobility.color_key.is_empty())
        {
            return true;
        }
    }
    false
}

fn refresh_wanted_and_action(
    mut status: UpstreamStatus,
    fields: &BTreeMap<FieldKey, KnownField>,
) -> UpstreamStatus {
    let phase = wanted_phase(fields);
    let visual_state = status
        .visual
        .as_ref()
        .map(|visual| visual.state.as_str())
        .unwrap_or("");
    let visual_at = status
        .visual
        .as_ref()
        .map(|visual| visual.updated_at)
        .unwrap_or(-1.0);
    let phase_state = phase.as_ref().map(|(state, _)| state.as_str());
    let phase_at = phase.as_ref().map(|(_, at)| *at).unwrap_or(-1.0);

    // 上游 _refresh_wanted_style：阶段不是 heat/inactive，或目视比阶段更新时，
    // 由目视状态覆盖阶段。
    let mut style_phase: Option<&str> = phase_state;
    if !matches!(style_phase, Some("heat") | Some("inactive")) || phase_at < visual_at {
        if matches!(visual_state, "visual" | "regained") {
            style_phase = Some("pursuit");
        } else if visual_state == "lost" {
            style_phase = Some("visual_lost");
        }
    }
    let known = style_known(
        &status.people,
        &status.clothing,
        status.mobility.as_ref(),
        status.suspects.as_ref(),
        fields,
    );
    let latest_trait = status
        .people
        .iter()
        .map(|person| person.updated_at)
        .chain(
            status
                .clothing
                .iter()
                .flat_map(|person| person.parts.values().map(|part| part.updated_at)),
        )
        .chain(status.mobility.iter().map(|mobility| mobility.updated_at))
        .chain(status.suspects.iter().map(|suspects| suspects.updated_at))
        .fold(-1.0_f64, f64::max);
    let mut style: Option<WantedStyle> = None;
    if let Some(phase) = style_phase {
        let style_state = match phase {
            "heat" => {
                if known {
                    "heat_known"
                } else {
                    "heat_unknown"
                }
            }
            "pursuit" if !matches!(visual_state, "visual" | "regained") => "responding",
            other => other,
        };
        let style_at = if matches!(style_state, "heat_known" | "heat_unknown") {
            phase_at.max(if known { latest_trait } else { -1.0 })
        } else {
            phase_at.max(visual_at)
        };
        style = Some(WantedStyle {
            state: style_state.to_owned(),
            updated_at: style_at,
        });
    }

    let search_state = status
        .search
        .as_ref()
        .map(|search| search.state.clone())
        .unwrap_or_default();
    let search_at = status
        .search
        .as_ref()
        .map(|search| search.updated_at)
        .unwrap_or(-1.0);
    let style_at = style.as_ref().map(|style| style.updated_at).unwrap_or(-1.0);
    let mut state = style
        .as_ref()
        .map(|style| style.state.clone())
        .unwrap_or_else(|| "responding".to_owned());
    if style.is_none() && matches!(visual_state, "reported" | "suspected") {
        state = "reported".to_owned();
    }
    if search_state == "standdown" && search_at >= visual_at.max(style_at) {
        state = "inactive".to_owned();
    }
    // 上游在 inactive 时清掉空情报；保留目视/搜索与动作本身。
    if state == "inactive" {
        status.mobility = None;
        status.display_location = None;
        status.location = None;
        status.known_location = None;
        status.deployment_location = None;
        status.people.clear();
        status.appearance = None;
        status.clothing.clear();
        status.deployments.clear();
        status.deployment_plans.clear();
        status.deployment_notice = None;
        status.threat = None;
        status.tracker = None;
    }
    if state == "pursuit" || (state != "inactive" && search_state == "standdown") {
        status.search = None;
    }
    let visual_was_regained = visual_state == "regained"
        && fields.iter().any(|(key, field)| {
            key.target == "visual"
                && get(field, "state") == "regained"
                && eligible_scope(field)
                && get(field, "evidenceCertainty") != "possible"
                && status.visual.as_ref().is_some_and(|visual| {
                    (field.observed_at - visual.updated_at).abs() < f64::EPSILON
                })
        });
    let label = match state.as_str() {
        "heat_known" => "区域警戒 · 特征已知",
        "heat_unknown" => "区域警戒 · 特征未知",
        "inactive" => "各单位撤回",
        "responding" => "正在响应",
        "reported" => "接到报案",
        "visual_lost" if matches!(search_state.as_str(), "active" | "ordered") => {
            "失去目视 · 搜寻中"
        }
        "visual_lost" => "失去目视",
        "pursuit" => {
            if visual_was_regained {
                "重新目视"
            } else {
                "目视追捕"
            }
        }
        _ => "",
    };
    let label = if state == "reported" && visual_state == "suspected" {
        "疑似发现"
    } else {
        label
    };
    let has_visual = status.visual.is_some();
    let has_search = status.search.is_some();
    let clock = if state == "inactive" || state == "visual_lost" {
        style_at.max(visual_at).max(search_at)
    } else {
        style_at.max(visual_at)
    };
    if !has_visual && !has_search && style_at < 0.0 {
        return status_with_style(status, None);
    }
    let action = Action {
        state: state.clone(),
        label: label.to_owned(),
        updated_at: clock,
    };
    status.wanted_style = Some(WantedStyle {
        state: state.clone(),
        updated_at: clock,
    });
    status.action = Some(action);
    status
}

fn status_with_style(mut status: UpstreamStatus, style: Option<WantedStyle>) -> UpstreamStatus {
    status.wanted_style = style;
    status.action = None;
    status
}

pub(crate) fn build(fields: &BTreeMap<FieldKey, KnownField>) -> UpstreamStatus {
    let visual = build_visual(fields);
    let search = build_search(fields);
    let threat = build_threat(fields);
    let tracker = build_tracker(fields);
    let mobility = build_mobility(fields);
    let (display_location, location, known_location, deployment_location) = build_locations(fields);
    let people = build_people(fields);
    let clothing = build_clothing(fields);
    let (deployments, deployment_plans, deployment_notice) = build_support(fields);
    let suspects = build_suspects(fields);
    let intelligence_update = fields
        .values()
        .map(|field| field.observed_at)
        .fold(None, |acc: Option<f64>, at| {
            Some(acc.map_or(at, |old| old.max(at)))
        });
    let appearance = people.first().cloned();
    let status = UpstreamStatus {
        visual,
        search,
        threat,
        tracker,
        mobility,
        display_location,
        location,
        known_location,
        deployment_location,
        people,
        appearance,
        clothing,
        deployments,
        deployment_plans,
        deployment_notice,
        suspects,
        intelligence_update,
        wanted_style: None,
        action: None,
    };
    refresh_wanted_and_action(status, fields)
}

/// 上游 `visual` 之外，只有这些事实会出现在支持/位置栏；保留以便测试。
#[allow(dead_code)]
pub(crate) fn location_roles() -> (BTreeSet<&'static str>, BTreeSet<&'static str>) {
    (
        DEPLOYMENT_ROLES.into_iter().collect(),
        KNOWN_ROLES.into_iter().collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(
        target: &str,
        subject: &str,
        detail: &str,
        values: &[(&str, &str)],
        at: f64,
    ) -> (FieldKey, KnownField) {
        let map: BTreeMap<String, String> = values
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect();
        (
            FieldKey {
                target: target.to_owned(),
                subject: subject.to_owned(),
                detail: detail.to_owned(),
            },
            KnownField::new(map, at, format!("asset-{at}"), at),
        )
    }

    fn collect(items: Vec<(FieldKey, KnownField)>) -> BTreeMap<FieldKey, KnownField> {
        items.into_iter().collect()
    }

    #[test]
    fn threat_without_label_uses_upstream_wording_and_certainty() {
        let fields = collect(vec![field(
            "threat",
            "second",
            "",
            &[("certainty", "confirmed"), ("armed", "true")],
            10.0,
        )]);
        let threat = build_threat(&fields).expect("threat");
        assert_eq!(threat.label, "确认持械");
        assert_eq!(threat.certainty, "confirmed");
        assert_eq!(threat.updated_at, 10.0);

        let possible = collect(vec![field(
            "threat",
            "second",
            "",
            &[
                ("certainty", "confirmed"),
                ("evidenceCertainty", "possible"),
                ("label", "重武器"),
            ],
            11.0,
        )]);
        let threat = build_threat(&possible).expect("possible threat");
        assert_eq!(threat.label, "重武器");
        assert_eq!(threat.certainty, "suspected");

        let suspected = collect(vec![field(
            "threat",
            "second",
            "",
            &[("armed", "true")],
            12.0,
        )]);
        assert_eq!(
            build_threat(&suspected).expect("suspected").label,
            "疑似持械"
        );
    }

    #[test]
    fn confirmed_threat_wins_over_newer_suspected_and_ignores_suspect_c() {
        let fields = collect(vec![
            field(
                "threat",
                "first",
                "",
                &[("certainty", "confirmed"), ("armed", "true")],
                10.0,
            ),
            field(
                "threat",
                "second",
                "",
                &[("certainty", "suspected"), ("armed", "true")],
                20.0,
            ),
            field(
                "threat",
                "suspect_c",
                "",
                &[("certainty", "confirmed"), ("label", "重武器")],
                30.0,
            ),
        ]);
        let threat = build_threat(&fields).expect("threat");
        assert_eq!(threat.certainty, "confirmed");
        assert_eq!(threat.updated_at, 10.0);
        assert_eq!(threat.label, "确认持械");
    }

    #[test]
    fn possible_appearance_attribute_and_clothing_are_qualified() {
        let fields = collect(vec![
            field(
                "appearance",
                "first",
                "age",
                &[
                    ("attribute", "age"),
                    ("description", "30多岁"),
                    ("evidenceCertainty", "possible"),
                    ("timeScope", "current"),
                ],
                10.0,
            ),
            field(
                "clothing",
                "first",
                "top",
                &[
                    ("part", "top"),
                    ("type", "夹克"),
                    ("colorLabel", "红色"),
                    ("evidenceCertainty", "possible"),
                    ("timeScope", "current"),
                ],
                11.0,
            ),
        ]);
        let status = build(&fields);
        assert_eq!(status.people.len(), 1);
        assert_eq!(status.people[0].description, "可能：30多岁");
        let garment = status.clothing[0].parts.get("top").expect("top");
        assert_eq!(garment.description, "可能：红色 · 夹克");
        assert_eq!(garment.kind, "可能：夹克");
    }

    #[test]
    fn appearance_descriptions_join_with_upstream_dot_and_keep_uncovered_base() {
        let fields = collect(vec![
            field(
                "appearance",
                "first",
                "",
                &[("description", "戴眼镜"), ("timeScope", "current")],
                10.0,
            ),
            field(
                "appearance",
                "first",
                "age",
                &[
                    ("attribute", "age"),
                    ("description", "30多岁"),
                    ("timeScope", "current"),
                ],
                11.0,
            ),
            field(
                "appearance",
                "first",
                "hair",
                &[
                    ("attribute", "hair"),
                    ("description", "短发"),
                    ("timeScope", "current"),
                ],
                12.0,
            ),
        ]);
        let status = build(&fields);
        assert_eq!(status.people[0].description, "戴眼镜 · 30多岁 · 短发");

        let covered = collect(vec![
            field(
                "appearance",
                "first",
                "",
                &[
                    ("description", "一名体型健壮的白人男性"),
                    ("timeScope", "current"),
                ],
                10.0,
            ),
            field(
                "appearance",
                "first",
                "build",
                &[
                    ("attribute", "build"),
                    ("description", "健壮"),
                    ("timeScope", "current"),
                ],
                11.0,
            ),
            field(
                "appearance",
                "first",
                "demographics",
                &[
                    ("attribute", "demographics"),
                    ("description", "白人男性"),
                    ("timeScope", "current"),
                ],
                12.0,
            ),
        ]);
        let status = build(&covered);
        assert_eq!(status.people[0].description, "健壮 · 白人男性");
    }

    #[test]
    fn possible_mobility_is_qualified_and_not_known() {
        let fields = collect(vec![field(
            "mobility",
            "",
            "",
            &[
                ("mode", "vehicle"),
                ("model", "轿车"),
                ("colorKey", "blue"),
                ("colorLabel", "蓝色"),
                ("evidenceCertainty", "possible"),
            ],
            10.0,
        )]);
        let status = build(&fields);
        let mobility = status.mobility.expect("mobility");
        assert!(mobility.possible);
        assert!(
            mobility.description.starts_with("可能："),
            "{:?}",
            mobility.description
        );
        assert!(mobility.description.contains("轿车"));
        // 普通纯色不拼进文字，只作为载具颜色高亮（上游 _mobility_description）。
        assert!(!mobility.description.contains("蓝色"));
        assert!(!style_known(
            &status.people,
            &status.clothing,
            Some(&mobility),
            status.suspects.as_ref(),
            &fields
        ));
    }

    #[test]
    fn support_builds_units_plans_and_unit_notice() {
        let fields = collect(vec![
            field(
                "deployment",
                "空中单位",
                "",
                &[
                    ("unit", "空中单位"),
                    ("stage", "en_route"),
                    ("timeScope", "current"),
                ],
                10.0,
            ),
            field(
                "deployment",
                "特警",
                "plan",
                &[
                    ("unit", "特警"),
                    ("stage", "requested"),
                    ("timeScope", "current"),
                ],
                11.0,
            ),
            field(
                "majorEvent",
                "",
                "",
                &[
                    ("kind", "unit_report"),
                    ("unit", "战术小队"),
                    ("stage", "arrived"),
                    ("label", "部分单位已到场"),
                    ("timeScope", "current"),
                ],
                12.0,
            ),
        ]);
        let status = build(&fields);
        assert_eq!(status.deployments.len(), 1);
        assert_eq!(status.deployments[0].unit, "空中单位");
        assert_eq!(status.deployments[0].stage, "en_route");
        assert_eq!(status.deployment_plans.len(), 1);
        assert_eq!(status.deployment_plans[0].unit, "特警");
        let notice = status.deployment_notice.expect("notice");
        assert_eq!(notice.unit, "战术单位");
        assert_eq!(notice.stage, "on_scene");
        assert!(notice.notice_only);
        assert_eq!(notice.label, "部分单位已到场");
    }

    #[test]
    fn wanted_and_action_follow_visual_search_and_heat() {
        let pursuit = build(&collect(vec![field(
            "visual",
            "",
            "",
            &[("state", "visual"), ("timeScope", "current")],
            10.0,
        )]));
        let action = pursuit.action.expect("action");
        assert_eq!(action.state, "pursuit");
        assert_eq!(action.label, "目视追捕");
        assert_eq!(action.updated_at, 10.0);

        let lost_searching = build(&collect(vec![
            field(
                "visual",
                "",
                "",
                &[("state", "lost"), ("timeScope", "current")],
                10.0,
            ),
            field(
                "search",
                "",
                "",
                &[("state", "active"), ("timeScope", "current")],
                12.0,
            ),
        ]));
        let action = lost_searching.action.expect("action");
        assert_eq!(action.state, "visual_lost");
        assert_eq!(action.label, "失去目视 · 搜寻中");
        assert_eq!(action.updated_at, 12.0);

        let heat_known = build(&collect(vec![
            field(
                "wantedPhase",
                "",
                "",
                &[("state", "heat"), ("timeScope", "current")],
                10.0,
            ),
            field(
                "appearance",
                "first",
                "hair",
                &[
                    ("attribute", "hair"),
                    ("description", "短发"),
                    ("timeScope", "current"),
                ],
                11.0,
            ),
        ]));
        let action = heat_known.action.expect("action");
        assert_eq!(action.state, "heat_known");
        assert_eq!(action.label, "区域警戒 · 特征已知");
        assert_eq!(action.updated_at, 11.0);

        let heat_unknown = build(&collect(vec![field(
            "wantedPhase",
            "",
            "",
            &[("state", "heat"), ("timeScope", "current")],
            10.0,
        )]));
        assert_eq!(heat_unknown.action.expect("action").state, "heat_unknown");
    }

    #[test]
    fn standdown_clears_intel_and_marks_inactive() {
        let fields = collect(vec![
            field(
                "visual",
                "",
                "",
                &[("state", "lost"), ("timeScope", "current")],
                10.0,
            ),
            field(
                "mobility",
                "",
                "",
                &[
                    ("mode", "vehicle"),
                    ("model", "轿车"),
                    ("timeScope", "current"),
                ],
                11.0,
            ),
            field(
                "appearance",
                "first",
                "hair",
                &[
                    ("attribute", "hair"),
                    ("description", "短发"),
                    ("timeScope", "current"),
                ],
                12.0,
            ),
            field(
                "search",
                "",
                "",
                &[("state", "standdown"), ("timeScope", "current")],
                20.0,
            ),
        ]);
        let status = build(&fields);
        let action = status.action.expect("action");
        assert_eq!(action.state, "inactive");
        assert_eq!(action.label, "各单位撤回");
        assert_eq!(action.updated_at, 20.0);
        assert!(status.mobility.is_none());
        assert!(status.people.is_empty());
        assert_eq!(
            status.search.as_ref().map(|search| search.state.as_str()),
            Some("standdown"),
            "inactive keeps the standdown search fact"
        );
    }

    #[test]
    fn possible_location_is_qualified() {
        let fields = collect(vec![field(
            "location",
            "",
            "known",
            &[
                ("role", "reported"),
                ("place", "东站"),
                ("evidenceCertainty", "possible"),
                ("timeScope", "current"),
            ],
            10.0,
        )]);
        let status = build(&fields);
        let location = status.display_location.expect("location");
        assert_eq!(location.place, "可能：东站");
    }
}
