//! 结构化事实键：位置槽位、组件切分、语义比较。
//!
//! 方案 V2 §3.3 / §3.4 / D02 / D08 / D10 的落点：
//!
//! * **位置槽位**：上游的 `role` 有几十种写法，含义却只有几类。地点、方向、
//!   路线、案发地、可能地点必须各自独立成槽，否则「方向」会覆盖「地点」，
//!   「最后目击」会覆盖「刚刚看到」。
//! * **方向与地点拆开**：一条 effect 同时带地点和方向时，拆成两条投影，
//!   共享同一次播报；只有方向没有地点时，方向照样能入库、能显示。
//! * **结构化有效性**：一条事实有没有内容可写，不再由中文字符串猜。
//! * **语义比较**：`updatedAt`、音频 ID 这类每次都变的键不算「内容变了」。

use std::collections::BTreeMap;

/// 上游 effect 里每次播报都会变、却不承载语义的键。
///
/// 这些键不能参与「内容变了吗」的判断：上游每次重算 effect 都会刷新它们，
/// 拿它们比 revision 会让同一件事反复高亮。
const NOISE_KEYS: [&str; 13] = [
    "*UpdatedAt",
    "updatedAt",
    "UpdatedAt",
    "audioId",
    "audio_id",
    "reportTime",
    "sourceFile",
    "assetId",
    "instanceId",
    "captionId",
    "schemaVersion",
    "reportId",
    // 报告实例标记：只说明「这条地点和这条方向来自同一次播报」，
    // 不承载情报含义，不该影响内容修订号。
    "reportOccurrence",
];

/// 原始语言标签：只是显示数据，不是另一份独立证据。
///
/// 上游把这些键（`modelEn`、`colorLabelEn`、`placeLabelEn` 之类）单列出来，
/// 比较事实时不拿它们当依据：换个英文写法不等于换了一条情报。
const PRESENTATION_LABELS: [&str; 13] = [
    "typeEn",
    "colorEn",
    "modelEn",
    "vehicleClassEn",
    "descriptionEn",
    "modifierEn",
    "eraEn",
    "colorLabelEn",
    "markingEn",
    "nameEn",
    "labelEn",
    "movementDetailEn",
    "placeLabelEn",
];

/// 语义内容：去掉非语义键后的值集合。
pub(super) fn semantic_values(values: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    values
        .iter()
        // `*UpdatedAt`（`modelUpdatedAt`、`colorKeyUpdatedAt`、`directionUpdatedAt`
        // 之类）是组件时钟，每次播报都会变，但一个字的含义都没变。
        .filter(|(key, _)| !NOISE_KEYS.contains(&key.as_str()) && !key.ends_with("UpdatedAt"))
        // 英文原名只是显示数据：换个写法不算内容变了，不该让卡片重新高亮。
        .filter(|(key, _)| !PRESENTATION_LABELS.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

/// 位置角色归一（方案 V2 §3.3）。
///
/// 返回的槽位就是 `FieldKey.detail` 里写的东西：
///
/// | 槽位 | 含义 |
/// |---|---|
/// | `incident` | 案发地点（一次性的、不会被新地点覆盖） |
/// | `known` | 当前有效地点（目视、报案、附近） |
/// | `historical` | 最后目击位置（独立槽，不覆盖当前地点；与已知地点老化后的「最后已知位置」区分） |
/// | `possible` | 疑似地点（独立槽，不覆盖确定地点） |
/// | `travel_direction` | 通报方向（与地点无关，独立过期） |
/// | `travel_route` | 行驶路线 / 车道（≠ 方向） |
/// | `destination` | 预计目的地 |
/// | `search_area` / `roadblock` / `road_closure` / `deployment` | 警方分组 |
///
/// 未知角色返回 `None`：宁可少一条，也不要把一条位置塞进错误的槽位。
pub(super) fn location_slot(role: &str) -> Option<&'static str> {
    match role {
        "suspect_destination" | "destination" | "intended_destination" => Some("destination"),
        "search_area" | "police_search_area" | "unit_search_area" | "police_watch_area" => {
            Some("search_area")
        }
        "roadblock_site" | "roadblock_location" => Some("roadblock"),
        "road_closure" | "police_road_closure" => Some("road_closure"),
        "unit_destination"
        | "police_destination"
        | "deployment_destination"
        | "support_destination"
        | "business_lockdown_area"
        | "unit_area"
        | "police_operating_area"
        | "police_breach_target"
        | "unit_response_area"
        | "police_response_site"
        | "police_operation"
        | "perimeter_area"
        | "verification_area"
        | "unit_position"
        | "unit_location"
        | "police_position" => Some("deployment"),
        "incident"
        | "incident_site"
        | "last_reported_incident_site"
        | "possible_incident_site"
        | "alarm_site" => Some("incident"),
        "last_seen" | "last_sighting" | "last_seen_generic_site" => Some("historical"),
        "suspect_travel_direction" | "suspect_travel_heading" | "travel_direction" => {
            Some("travel_direction")
        }
        "route" | "lane" | "travel_route" => Some("travel_route"),
        "possible_sighting" | "possible_vicinity" | "possible_location" | "possible_presence" => {
            Some("possible")
        }
        ""
        | "reported"
        | "observed"
        | "caller_reported"
        | "nearby"
        | "last_reported"
        | "recorded_sighting"
        | "last_reported_vicinity"
        | "outside"
        | "beyond"
        | "suspect_at_large_area"
        | "camera_sighting"
        | "entered_area"
        | "reported_inside"
        | "relative_position" => Some("known"),
        _ => None,
    }
}

/// 地点成分：上游可能写 `place`，也可能只写 `placeLabelEn`。
pub(super) fn place_of(values: &BTreeMap<String, String>) -> Option<String> {
    let place = values
        .get("place")
        .or_else(|| values.get("placeLabelEn"))
        .map(String::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())?;
    Some(place.to_owned())
}

/// 方向成分：`direction` 或 `heading`。
pub(super) fn direction_of(values: &BTreeMap<String, String>) -> Option<String> {
    values
        .get("direction")
        .or_else(|| values.get("heading"))
        .map(String::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// 结构化有效性（方案 V2 §3.4，方案 V3 §04.6 / D18）。
///
/// 返回 `None` 表示「这一类事实仍旧按原来的文本判断」，返回 `Some(bool)` 表示
/// 这一类已经改用结构化判断。方向可以单独成立，地点类仍需要真实地点。
///
/// 方案 V3 起这里覆盖全部会显示的事实类别：判定只看「这条事实带了哪些
/// 语义字段」，不再靠中文串拼不拼得出来——共识合并路径也走同一张表。
pub(super) fn has_renderable_payload(
    target: &str,
    detail: &str,
    values: &BTreeMap<String, String>,
) -> Option<bool> {
    let text = |name: &str| {
        values
            .get(name)
            .map(String::as_str)
            .map(str::trim)
            .is_some_and(|value| !value.is_empty())
    };
    let any = |names: &[&str]| names.iter().any(|name| text(name));
    match target {
        "location" => Some(match detail {
            "travel_direction" => direction_of(values).is_some(),
            "travel_route" => place_of(values).is_some(),
            _ => place_of(values).is_some(),
        }),
        "mobility" => Some(any(&[
            "mode",
            "reportedMode",
            "model",
            "modelKey",
            "vehicleClass",
            "vehicleClassKey",
            "colorKey",
            "colorLabel",
            "movementDetail",
            "actionDescription",
            "movement",
            "modifier",
            "era",
            "description",
            "name",
        ])),
        "clothing" => Some(any(&[
            "colorLabel",
            "colorKey",
            "type",
            "typeKey",
            "description",
            "pattern",
            "label",
        ])),
        "appearance" => Some(any(&[
            "name",
            "description",
            "demographics",
            "gender",
            "sex",
            "build",
            "age",
            "height",
            "descriptor",
            "marking",
            "dyeMarked",
            "identityConfirmed",
            "identityCandidate",
            "known",
        ])),
        "threat" => Some(any(&[
            "label",
            "weapon",
            "weaponLabel",
            "description",
            "armed",
        ])),
        "tracker" => Some(any(&[
            "state",
            "active",
            "trackedObject",
            "hasNewLocation",
            "label",
        ])),
        "suspects" => Some(any(&[
            "state", "count", "label", "name", "names", "group", "groups",
        ])),
        // 部署必须同时有单位和阶段：只有单位不知道在干什么，只有阶段不知道是谁。
        "deployment" => Some((text("unitLabel") || text("unit")) && text("stage")),
        "majorEvent" => Some(matches!(
            values.get("kind").map(String::as_str),
            Some(
                "officer_down"
                    | "officer_injured"
                    | "officer_killed"
                    | "radio_report"
                    | "unit_report"
            )
        )),
        "wantedPhase" => Some(matches!(
            values.get("state").map(String::as_str),
            Some("reported" | "responding" | "pursuit" | "visual_lost" | "heat")
        )),
        "visual" | "search" => Some(
            values
                .get("state")
                .and_then(|state| super::action_label(target, state))
                .is_some(),
        ),
        _ => None,
    }
}

/// 组件名：这个 target 下，值由哪些可以独立过期的部件组成。
///
/// 方案 V2 §3.1：方向、车型、颜色、衣着部件、瞬时动作各自有自己的时钟，
/// 一个部件过期不该把整条事实带走。
pub(super) fn component_names(
    target: &str,
    values: &BTreeMap<String, String>,
) -> Vec<&'static str> {
    let text = |name: &str| {
        values
            .get(name)
            .map(String::as_str)
            .map(str::trim)
            .is_some_and(|value| !value.is_empty())
    };
    match target {
        "mobility" => {
            let mut names = Vec::new();
            if text("mode") {
                names.push("mode");
            }
            if text("model") || text("modelKey") {
                names.push("model");
            }
            if text("vehicleClass") || text("vehicleClassKey") {
                names.push("vehicleClass");
            }
            if text("colorKey") || text("colorLabel") {
                names.push("color");
            }
            if text("modifier") {
                names.push("modifier");
            }
            if text("era") {
                names.push("era");
            }
            if text("movementDetail") || text("actionDescription") || text("movement") {
                names.push("action");
            }
            names
        }
        "clothing" => {
            let mut names = Vec::new();
            if text("type") || text("typeKey") {
                names.push("type");
            }
            if text("colorKey") || text("colorLabel") {
                names.push("color");
            }
            if text("description") {
                names.push("description");
            }
            names
        }
        "location" => {
            let mut names = Vec::new();
            if place_of(values).is_some() {
                names.push("place");
            }
            if direction_of(values).is_some() {
                names.push("direction");
            }
            names
        }
        _ => Vec::new(),
    }
}

/// 组件对应的值键：某个组件过期时要从显示值里去掉哪些键。
///
/// 方案 V3 §04.3 把别名补齐了：写时钟与读时钟必须用同一张表，否则
/// 「只报了颜色」会被当成「整辆车重新确认」。
pub(super) fn component_value_keys(target: &str, component: &str) -> &'static [&'static str] {
    match (target, component) {
        ("mobility", "mode") => &["mode", "reportedMode"],
        ("mobility", "model") => &["model", "modelKey"],
        ("mobility", "vehicleClass") => &["vehicleClass", "vehicleClassKey"],
        ("mobility", "color") => &["colorKey", "colorLabel"],
        ("mobility", "modifier") => &["modifier"],
        ("mobility", "era") => &["era"],
        ("mobility", "action") => &["movementDetail", "actionDescription", "movement"],
        ("clothing", "type") => &["type", "typeKey"],
        ("clothing", "color") => &["colorKey", "colorLabel"],
        ("clothing", "description") => &["description", "pattern"],
        ("location", "place") => &["place", "placeKey", "placeLabelEn"],
        ("location", "direction") => &["direction", "heading"],
        _ => &[],
    }
}

/// 组件的规范时钟键（方案 V3 §04.2）。
///
/// 新记录一律写这个规范键；旧记录里写的是别名键（`modelUpdatedAt`、
/// `colorKeyUpdatedAt` 之类），读取时按同一张别名表回退一次。
pub(super) fn component_clock_key(component: &str) -> String {
    format!("{component}UpdatedAt")
}

/// 组件时钟：先看规范键，再按别名回退旧记录（方案 V3 §04.3c）。
///
/// 读不到时钟时返回 `None`——上游 `fact.get(k + 'UpdatedAt')` 缺键就是没有，
/// 「没有时钟」和「时钟是某个数」是两回事（过期判定里前者按未过期处理）。
pub(super) fn component_clock_value(
    target: &str,
    values: &BTreeMap<String, String>,
    component: &str,
) -> Option<f64> {
    let parse = |text: &str| {
        text.trim()
            .parse::<f64>()
            .ok()
            .filter(|time| time.is_finite())
    };
    if let Some(time) = values
        .get(&component_clock_key(component))
        .and_then(|t| parse(t))
    {
        return Some(time);
    }
    for alias in component_value_keys(target, component) {
        let key = format!("{alias}UpdatedAt");
        if let Some(time) = values.get(&key).and_then(|t| parse(t)) {
            return Some(time);
        }
    }
    None
}

/// 组件时钟，读不到就退回 `fallback`。
pub(super) fn component_clock(
    target: &str,
    values: &BTreeMap<String, String>,
    component: &str,
    fallback: f64,
) -> f64 {
    component_clock_value(target, values, component).unwrap_or(fallback)
}

/// 组件是否在这条事实里出现过（按别名表判定，方案 V3 §04.3a）。
pub(super) fn component_present(
    target: &str,
    values: &BTreeMap<String, String>,
    component: &str,
) -> bool {
    component_value_keys(target, component).iter().any(|name| {
        values
            .get(*name)
            .map(String::as_str)
            .map(str::trim)
            .is_some_and(|value| !value.is_empty())
    })
}

/// 位置角色是不是「嫌犯侧」——只有这类角色的方向才能提升为嫌犯方向
/// （方案 V3 §04.4：警方前往某地的方向不是嫌犯方向）。
///
/// 案发地点（`incident`）不算：那是案发地的方位，不是嫌犯的移动方向。
pub(super) fn is_suspect_side_slot(slot: &str) -> bool {
    matches!(slot, "known" | "historical" | "possible" | "travel_route")
}
