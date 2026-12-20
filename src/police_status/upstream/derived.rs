//! 上游 QML 里的派生属性与纯函数，按 `PoliceChannelOverlay.qml` 逐条移植。

use super::model::{
    location_is_deployment, location_is_known, ClothingPerson, Deployment, Location, Mobility,
    Person, Suspects, UpstreamStatus, WantedStyle,
};
use super::scene::Color;

pub(crate) const STATUS_HORIZONTAL_PADDING: f32 = 14.0;
pub(crate) const STATUS_MIN_WIDTH: f32 = 260.0;
pub(crate) const NATIVE_MINIMAP_WIDTH: f32 = 300.0;
pub(crate) const STATUS_MAX_HEIGHT: f32 = 520.0;
pub(crate) const CLUE_ICON_SIZE: f32 = 16.0;
pub(crate) const CLUE_GAP: f32 = 6.0;
pub(crate) const SUPPORT_CHIP_HEIGHT: f32 = 22.0;
pub(crate) const SUPPORT_CHIP_GAP: f32 = 8.0;
pub(crate) const CARD_TEXT_SCALE_DELTA: f32 = 0.75;
pub(crate) const STATUS_IDLE_TIMEOUT: f64 = 30.0;
pub(crate) const FACT_EXPIRE: f32 = 45.0;
pub(crate) const DEPLOYMENT_DURATION: f64 = 20.0;
pub(crate) const DEPLOYMENT_CAPTION_TAIL: f64 = 5.0;

pub(crate) const C_PLATE_BG: Color = Color::rgba(5.0 / 255.0, 8.0 / 255.0, 10.0 / 255.0, 0.60);
pub(crate) const C_CAPTION_BG: Color = Color::rgba(5.0 / 255.0, 8.0 / 255.0, 10.0 / 255.0, 0.55);
pub(crate) const C_DIVIDER: Color = Color::rgba(1.0, 1.0, 1.0, 0.10);
pub(crate) const C_TEXT2: Color = Color::rgba(1.0, 1.0, 1.0, 0.66);
pub(crate) const C_THREAT_BG: Color = Color::rgb(0x77, 0x18, 0x18);
pub(crate) const C_WANTED_WHITE: Color = Color::rgb(0xFF, 0xFF, 0xFF);
pub(crate) const C_WANTED_GREY: Color = Color::rgb(0x99, 0x99, 0x99);
pub(crate) const C_WANTED_RED: Color = Color::rgb(0xED, 0x29, 0x39);
pub(crate) const C_SUPPORT_ALERT: Color = Color::rgb(0xD7, 0x63, 0x5F);
pub(crate) const C_WANTED_INACTIVE: Color = Color::rgb(0x3B, 0x3B, 0x3B);
pub(crate) const C_INK_PRIMARY: Color = Color::rgb(0xFF, 0xFF, 0xFF);
pub(crate) const C_INK_SECONDARY: Color = Color::rgb(0xC4, 0xC4, 0xC4);
pub(crate) const C_INK_MUTED: Color = Color::rgb(0xB5, 0xB9, 0xC0);
pub(crate) const C_INK_PROVISIONAL: Color = Color::rgb(0x7E, 0x82, 0x85);
pub(crate) const C_TRACKER: Color = Color::rgb(0xFF, 0xFF, 0xFF);
pub(crate) const C_DANGER_BG: Color = Color::rgba(0.16, 0.045, 0.045, 0.82);

/// 上游 `cardTextScale(px)`：中文卡面按字号微缩字形（0.75px 补偿）。
pub(crate) fn card_text_scale(px: f32) -> f32 {
    if px > 0.0 {
        1.0 - CARD_TEXT_SCALE_DELTA / px
    } else {
        1.0
    }
}

pub(crate) fn display_time(status_presence_exiting: bool, retained: f64, now: f64) -> f64 {
    if status_presence_exiting {
        retained
    } else {
        now
    }
}

pub(crate) fn age_sec(updated_at: f64, time: f64) -> f64 {
    time - updated_at
}

pub(crate) fn reported_at(updated_at: f64, time: f64) -> bool {
    updated_at.is_finite() && age_sec(updated_at, time) >= 0.0
}

pub(crate) fn is_fresh_enough(updated_at: f64, time: f64, max_sec: f32) -> bool {
    let age = age_sec(updated_at, time);
    age >= 0.0 && age <= f64::from(max_sec)
}

pub(crate) fn format_age(updated_at: f64, time: f64) -> String {
    let age = age_sec(updated_at, time);
    if !age.is_finite() || age < 0.0 {
        return String::new();
    }
    let seconds = age.floor() as i64;
    if seconds < 1 {
        "刚刚".to_owned()
    } else if seconds >= 60 {
        format!("{}分钟前", seconds / 60)
    } else {
        format!("{seconds}秒前")
    }
}

pub(crate) fn age_ink(updated_at: f64, time: f64) -> Color {
    let age = age_sec(updated_at, time);
    if !age.is_finite() || age < 0.0 {
        return C_INK_MUTED;
    }
    if age <= 3.0 {
        return C_INK_PRIMARY;
    }
    let grey = 255.0 - ((age - 3.0) / 27.0).min(1.0) * 102.0;
    Color::rgba(
        (grey / 255.0) as f32,
        (grey / 255.0) as f32,
        (grey / 255.0) as f32,
        1.0,
    )
}

pub(crate) fn fact_value_level(updated_at: f64, time: f64) -> f32 {
    let age = age_sec(updated_at, time);
    let fade = ((age - 3.0) / (f64::from(FACT_EXPIRE) - 3.0)).clamp(0.0, 1.0) as f32;
    (255.0 - 59.0 * fade) / 255.0
}

pub(crate) fn fact_value_ink(updated_at: f64, time: f64) -> Color {
    let level = fact_value_level(updated_at, time);
    Color::rgba(level, level, level, 1.0)
}

pub(crate) fn tint_alpha(color: Color, alpha: f32) -> Color {
    Color {
        a: alpha.clamp(0.0, 1.0),
        ..color
    }
}

pub(crate) fn vehicle_paint(key: &str) -> Option<Color> {
    Some(match key {
        "black" => Color::rgb(0xA6, 0xAA, 0xB2),
        "dark grey" => Color::rgb(0xA9, 0xAD, 0xB5),
        "grey" => Color::rgb(0xBD, 0xC1, 0xC8),
        "light grey" => Color::rgb(0xD9, 0xDC, 0xE1),
        "white" => Color::rgb(0xFA, 0xFA, 0xFA),
        "silver" => Color::rgb(0xD2, 0xD6, 0xDE),
        "dark silver" => Color::rgb(0xB2, 0xB9, 0xC6),
        "blue" => Color::rgb(0x83, 0xB9, 0xFF),
        "dark blue" => Color::rgb(0x8C, 0xA7, 0xEA),
        "light blue" => Color::rgb(0x9F, 0xD9, 0xF5),
        "green" => Color::rgb(0x90, 0xD5, 0x95),
        "bright green" => Color::rgb(0xA3, 0xEB, 0x8B),
        "red" => Color::rgb(0xF2, 0x8B, 0x86),
        "dark red" => Color::rgb(0xD6, 0x95, 0x94),
        "bright red" => Color::rgb(0xFF, 0x9E, 0x8F),
        "orange" => Color::rgb(0xF2, 0xAD, 0x71),
        "dark orange" => Color::rgb(0xDC, 0xA4, 0x78),
        "bright orange" => Color::rgb(0xFF, 0xC0, 0x78),
        "yellow" => Color::rgb(0xE8, 0xD1, 0x7A),
        "bright yellow" => Color::rgb(0xFA, 0xE7, 0x8C),
        "gold" => Color::rgb(0xDF, 0xC3, 0x84),
        "brown" => Color::rgb(0xC8, 0xA6, 0x8A),
        "beige" => Color::rgb(0xDE, 0xD0, 0xB5),
        "pink" => Color::rgb(0xF0, 0xA2, 0xC5),
        "purple" => Color::rgb(0xC6, 0xA7, 0xEB),
        _ => return None,
    })
}

pub(crate) fn clothing_ink(color_key: &str, updated_at: f64, time: f64) -> Color {
    let hue = vehicle_paint(color_key).or_else(|| match color_key {
        "khaki" => Some(Color::rgb(0xC8, 0xB8, 0x87)),
        "heather grey" => Some(Color::rgb(0xBD, 0xC1, 0xC8)),
        _ => None,
    });
    match hue {
        Some(hue) => hue.scale_rgb(fact_value_level(updated_at, time)),
        None => fact_value_ink(updated_at, time),
    }
}

pub(crate) fn mobility_color(fact: &Mobility, time: f64) -> Color {
    match vehicle_paint(&fact.color_key) {
        Some(hue) => hue.scale_rgb(fact_value_level(fact.updated_at, time)),
        None => fact_value_ink(fact.updated_at, time),
    }
}

pub(crate) fn is_airborne(fact: &Mobility) -> bool {
    fact.mode == "airborne" || fact.reported_mode == "airborne"
}

pub(crate) fn mobility_text(fact: &Mobility) -> String {
    if !fact.description.is_empty() {
        fact.description.clone()
    } else if is_airborne(fact) && fact.model.is_empty() && fact.vehicle_class.is_empty() {
        "空中移动".to_owned()
    } else if !fact.model.is_empty() {
        fact.model.clone()
    } else if !fact.vehicle_class.is_empty() {
        fact.vehicle_class.clone()
    } else if fact.mode == "foot" {
        "徒步".to_owned()
    } else {
        "未知车辆".to_owned()
    }
}

pub(crate) fn mobility_icon_name(fact: &Mobility) -> &'static str {
    if is_airborne(fact) || fact.mode == "aircraft" {
        "clue-aircraft"
    } else if fact.mode == "foot" {
        "clue-foot"
    } else if fact.mode == "boat" {
        "clue-boat"
    } else {
        "clue-vehicle"
    }
}

pub(crate) fn mobility_is_movement(fact: &Mobility) -> bool {
    fact.mode == "foot" || is_airborne(fact)
}

pub(crate) fn location_icon_name(fact: &Location) -> &'static str {
    match fact.source.as_str() {
        "cctv" => "clue-cctv",
        "tracker" => "clue-tracker",
        _ => "clue-location",
    }
}

pub(crate) fn visual_state(status: &UpstreamStatus, time: f64) -> Option<&str> {
    status
        .visual
        .as_ref()
        .filter(|visual| !visual.state.is_empty() && reported_at(visual.updated_at, time))
        .map(|visual| visual.state.as_str())
}

pub(crate) fn search_state(status: &UpstreamStatus, time: f64) -> Option<&str> {
    status
        .search
        .as_ref()
        .filter(|search| !search.state.is_empty() && reported_at(search.updated_at, time))
        .map(|search| search.state.as_str())
}

pub(crate) fn wanted_style_obj(status: &UpstreamStatus, time: f64) -> Option<&WantedStyle> {
    status
        .wanted_style
        .as_ref()
        .filter(|style| reported_at(style.updated_at, time))
}

pub(crate) fn wanted_display_state(status: &UpstreamStatus, time: f64) -> &'static str {
    if let Some(action) = status
        .action
        .as_ref()
        .filter(|action| reported_at(action.updated_at, time))
    {
        return match action.state.as_str() {
            "inactive" => "inactive",
            "heat_known" => "heat_known",
            "heat_unknown" => "heat_unknown",
            "pursuit" => "pursuit",
            "reported" => "reported",
            "responding" => "responding",
            "visual_lost" => "visual_lost",
            _ => "responding",
        };
    }
    if let Some(style) = wanted_style_obj(status, time) {
        return match style.state.as_str() {
            "inactive" => "inactive",
            "heat_known" => "heat_known",
            "heat_unknown" => "heat_unknown",
            "pursuit" => "pursuit",
            "reported" => "reported",
            "responding" => "responding",
            "visual_lost" => "visual_lost",
            _ => "responding",
        };
    }
    let visual = status.visual.as_ref();
    if visual.is_some_and(|visual| {
        reported_at(visual.updated_at, time)
            && is_fresh_enough(visual.updated_at, time, FACT_EXPIRE)
            && matches!(visual.state.as_str(), "visual" | "regained")
    }) {
        "pursuit"
    } else if visual
        .is_some_and(|visual| reported_at(visual.updated_at, time) && visual.state == "lost")
    {
        "visual_lost"
    } else if visual.is_some_and(|visual| {
        reported_at(visual.updated_at, time)
            && matches!(visual.state.as_str(), "reported" | "suspected")
    }) {
        "reported"
    } else {
        "responding"
    }
}

pub(crate) fn wanted_heat(state: &str) -> bool {
    matches!(state, "heat_known" | "heat_unknown")
}

pub(crate) fn wanted_outline(state: &str) -> bool {
    matches!(state, "reported" | "heat_unknown")
}

pub(crate) fn wanted_tone(state: &str) -> Color {
    if state == "inactive" {
        C_WANTED_INACTIVE
    } else if wanted_heat(state) {
        C_WANTED_RED
    } else if matches!(state, "pursuit" | "reported") {
        C_WANTED_WHITE
    } else {
        C_WANTED_GREY
    }
}

/// 上游 `visualIconState`：撤回阶段无图标；热度阶段用报案图标；
/// 只有报案/通缉样式且没有目视事实时退回报案图标；其余用目视状态。
pub(crate) fn visual_icon_state(status: &UpstreamStatus, time: f64) -> String {
    let display = wanted_display_state(status, time);
    if display == "inactive" {
        return String::new();
    }
    if wanted_heat(display) {
        return "reported".to_owned();
    }
    let visual = visual_state(status, time).unwrap_or("");
    if display == "reported" && visual.is_empty() {
        return "reported".to_owned();
    }
    visual.to_owned()
}

pub(crate) fn visual_state_label(status: &UpstreamStatus, time: f64) -> String {
    match visual_state(status, time) {
        Some("visual") => "目视追捕".to_owned(),
        Some("regained") => "重新目视".to_owned(),
        Some("lost") => "失去目视".to_owned(),
        Some("reported") => "接到报案".to_owned(),
        Some("suspected") => "疑似发现".to_owned(),
        _ => {
            if let Some(visual) = status.visual.as_ref().filter(|visual| {
                !visual.state.is_empty()
                    && reported_at(updated_at_of(visual.updated_at), time)
                    && !visual.detail.is_empty()
            }) {
                return visual.detail.clone();
            }
            if status.search.as_ref().is_some_and(|search| {
                !search.state.is_empty() && reported_at(search.updated_at, time)
            }) {
                if is_stand_down(status, time) {
                    "各单位撤回".to_owned()
                } else {
                    "搜索通报".to_owned()
                }
            } else {
                String::new()
            }
        }
    }
}

/// 上游 `visualHeadline` 直接取 `visualStateLabel`（过期只降亮度，不改标题）。
pub(crate) fn visual_headline(status: &UpstreamStatus, time: f64) -> String {
    visual_state_label(status, time)
}

fn updated_at_of(updated_at: f64) -> f64 {
    updated_at
}

pub(crate) fn is_stand_down(status: &UpstreamStatus, time: f64) -> bool {
    if let Some(action) = status
        .action
        .as_ref()
        .filter(|action| reported_at(action.updated_at, time))
    {
        return action.state == "inactive";
    }
    search_state(status, time) == Some("standdown")
}

pub(crate) fn is_visual_confirmed(status: &UpstreamStatus, time: f64) -> bool {
    let visual = status.visual.as_ref();
    visual.is_some_and(|visual| {
        is_fresh_enough(visual.updated_at, time, FACT_EXPIRE)
            && matches!(visual.state.as_str(), "visual" | "regained")
    })
}

pub(crate) fn is_visual_lost(status: &UpstreamStatus, time: f64) -> bool {
    visual_state(status, time) == Some("lost")
}

pub(crate) fn merge_search(status: &UpstreamStatus, time: f64) -> bool {
    visual_state(status, time).is_some()
        && search_state(status, time).is_some()
        && search_state(status, time) == Some("active")
        && visual_state(status, time) == Some("lost")
}

pub(crate) fn search_label(status: &UpstreamStatus, time: f64) -> String {
    let Some(search) = status
        .search
        .as_ref()
        .filter(|search| !search.state.is_empty() && reported_at(search.updated_at, time))
    else {
        return String::new();
    };
    match search.state.as_str() {
        "active" => "搜寻中".to_owned(),
        "ordered" => "已下达搜索指令".to_owned(),
        "standdown" => "已下达撤回指令".to_owned(),
        _ => search.label.clone(),
    }
}

/// 上游 `primaryStatusUpdatedAt`：通缉样式优先，其余用目视时间。
pub(crate) fn primary_status_updated_at(status: &UpstreamStatus, time: f64) -> f64 {
    if let Some(action) = status
        .action
        .as_ref()
        .filter(|action| reported_at(action.updated_at, time))
    {
        return action.updated_at;
    }
    let wanted = wanted_display_state(status, time);
    let visual_ok = visual_state(status, time).is_some();
    if let Some(style) = wanted_style_obj(status, time) {
        if wanted_heat(wanted) || !visual_ok {
            return style.updated_at;
        }
    }
    if visual_ok {
        status
            .visual
            .as_ref()
            .map(|visual| visual.updated_at)
            .unwrap_or(-1.0)
    } else {
        -1.0
    }
}

/// 上游 `headerLabel`。
pub(crate) fn action_label(status: &UpstreamStatus, time: f64) -> String {
    let Some(action) = status
        .action
        .as_ref()
        .filter(|action| reported_at(action.updated_at, time))
    else {
        return String::new();
    };
    let visual = visual_state(status, time).unwrap_or("");
    match action.state.as_str() {
        "heat_known" => "区域警戒 · 特征已知".to_owned(),
        "heat_unknown" => "区域警戒 · 特征未知".to_owned(),
        "inactive" => "各单位撤回".to_owned(),
        "responding" => "正在响应".to_owned(),
        "reported" => {
            if visual == "suspected" {
                "疑似发现".to_owned()
            } else {
                "接到报案".to_owned()
            }
        }
        "pursuit" => {
            if visual == "regained" {
                "重新目视".to_owned()
            } else {
                "目视追捕".to_owned()
            }
        }
        "visual_lost" => {
            if matches!(search_state(status, time), Some("active" | "ordered")) {
                "失去目视 · 搜寻中".to_owned()
            } else {
                "失去目视".to_owned()
            }
        }
        _ => action.label.clone(),
    }
}

pub(crate) fn header_label(status: &UpstreamStatus, time: f64) -> String {
    if status
        .action
        .as_ref()
        .is_some_and(|action| reported_at(action.updated_at, time))
    {
        let label = action_label(status, time);
        if !label.is_empty() {
            return label;
        }
    }
    let wanted = wanted_display_state(status, time);
    if wanted_heat(wanted) {
        return if wanted == "heat_known" {
            "区域警戒 · 特征已知".to_owned()
        } else {
            "区域警戒 · 特征未知".to_owned()
        };
    }
    let mut label = visual_headline(status, time);
    if merge_search(status, time) {
        label.push_str(" · ");
        label.push_str(&search_label(status, time));
    }
    if !label.is_empty() {
        return label;
    }
    if wanted_style_obj(status, time).is_some() {
        match wanted {
            "reported" => "接到报案".to_owned(),
            "inactive" => "未激活".to_owned(),
            _ => "正在响应".to_owned(),
        }
    } else {
        String::new()
    }
}

pub(crate) fn status_badge_key(status: &UpstreamStatus, time: f64) -> &'static str {
    let wanted = wanted_display_state(status, time);
    if wanted_heat(wanted) {
        wanted
    } else {
        match wanted {
            "pursuit" => "pursuit",
            "visual_lost" => "visual_lost",
            "reported" => "reported",
            "inactive" => "inactive",
            _ => "responding",
        }
    }
}

pub(crate) fn status_badge_text(status: &UpstreamStatus, time: f64) -> &'static str {
    match status_badge_key(status, time) {
        "pursuit" => "追捕",
        "visual_lost" => "失去目视",
        "reported" => "接到报案",
        "heat_known" | "heat_unknown" => "区域警戒",
        "inactive" => "未激活",
        _ => "正在响应",
    }
}

pub(crate) fn header_title(status: &UpstreamStatus, time: f64) -> String {
    let label = header_label(status, time);
    let badge = status_badge_text(status, time);
    if wanted_heat(wanted_display_state(status, time)) || label.starts_with(&format!("{badge} · "))
    {
        if let Some(split) = label.find(" · ") {
            return label[split + 3..].to_owned();
        }
    }
    label
}

pub(crate) fn suspect_label(fact: Option<&Suspects>) -> String {
    let Some(fact) = fact else {
        return String::new();
    };
    match fact.label.as_str() {
        "警方已确认身份" => "警方已确认身份".to_owned(),
        "嫌犯分头行动" => "嫌犯分头行动".to_owned(),
        "多名嫌犯" => "多名嫌犯".to_owned(),
        other => other.to_owned(),
    }
}

pub(crate) fn threat_label(fact: &super::model::Threat) -> String {
    match fact.label.as_str() {
        "确认持械" => "确认持械".to_owned(),
        "可能持械" => "可能持械".to_owned(),
        other => other.to_owned(),
    }
}

pub(crate) const DEPLOYMENT_ROLES_QML: [&str; 24] = [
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

pub(crate) const KNOWN_ROLES_QML: [&str; 26] = [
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

pub(crate) fn location_for_display(status: &UpstreamStatus, time: f64) -> Option<Location> {
    let fact = status
        .display_location
        .as_ref()
        .or(status.location.as_ref())?;
    if fact.place.trim().is_empty() || !reported_at(fact.updated_at, time) {
        return None;
    }
    let role = if fact.role.is_empty() {
        "reported"
    } else {
        fact.role.as_str()
    };
    let deployment = fact.kind == "deployment" || DEPLOYMENT_ROLES_QML.contains(&role);
    if !deployment && fact.kind != "known" && !KNOWN_ROLES_QML.contains(&role) {
        return None;
    }
    let visual = status.visual.as_ref();
    let direct_visual = visual.is_some_and(|visual| {
        matches!(visual.state.as_str(), "visual" | "regained")
            && visual.time_scope != "historical"
            && reported_at(visual.updated_at, time)
            && !status.wanted_style.as_ref().is_some_and(|style| {
                matches!(
                    style.state.as_str(),
                    "heat_known" | "heat_unknown" | "inactive"
                )
            })
    });
    if !deployment && direct_visual {
        let point = status.deployment_location.as_ref()?;
        if reported_at(point.updated_at, time) && !point.place.trim().is_empty() {
            let mut point = point.clone();
            point.kind = "deployment".to_owned();
            return Some(point);
        }
        return None;
    }
    let mut fact = fact.clone();
    fact.kind = if deployment { "deployment" } else { "known" }.to_owned();
    Some(fact)
}

pub(crate) fn location_kind(location: Option<&Location>, visual_lost: bool) -> &'static str {
    let Some(location) = location else {
        return "reported";
    };
    match location.role.as_str() {
        "destination" => return "destination",
        "departure_location" => return "departure_location",
        "passed" => return "passed",
        "incident" => return "incident",
        _ => {}
    }
    if location.source == "tracker" {
        "tracker"
    } else if location.source == "cctv" {
        "cctv"
    } else if visual_lost {
        "last"
    } else {
        "reported"
    }
}

fn is_identity_gender(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    if token.contains('男') || token.contains('女') {
        return true;
    }
    if lower.contains("male") || lower.contains("female") {
        return true;
    }
    let words = lower.split(|c: char| !c.is_ascii_alphanumeric());
    words
        .into_iter()
        .any(|word| matches!(word, "man" | "woman" | "male" | "female"))
}

fn is_identity_age(token: &str) -> bool {
    if token.contains("多岁")
        || token.contains('岁')
        || token.contains("年轻")
        || token.contains("中年")
        || token.contains("老年")
    {
        return true;
    }
    let lower = token.to_ascii_lowercase();
    lower.contains("young")
        || lower.contains("middle-aged")
        || lower.contains("middle aged")
        || lower.contains("elderly")
        || (lower.contains('s') && lower.chars().any(|c| c.is_ascii_digit()))
}

/// 上游 `tidyIdentity`：拆分、去重、去掉被更长词包含的短词，性别/年龄排前。
pub(crate) fn tidy_identity(text: &str) -> String {
    let mut tokens: Vec<String> = Vec::new();
    let mut current = String::new();
    for ch in text.chars() {
        if matches!(ch, '·' | ',' | '，' | '、') {
            let trimmed = current.trim();
            if !trimmed.is_empty() {
                tokens.push(trimmed.to_owned());
            }
            current.clear();
        } else {
            current.push(ch);
        }
    }
    let trimmed = current.trim();
    if !trimmed.is_empty() {
        tokens.push(trimmed.to_owned());
    }
    let kept: Vec<String> = tokens
        .iter()
        .enumerate()
        .filter(|(index, token)| {
            if tokens[..*index].iter().any(|earlier| earlier == *token) {
                return false;
            }
            !tokens.iter().any(|other| {
                other != *token && other.len() > token.len() && other.contains(token.as_str())
            })
        })
        .map(|(_, token)| token.clone())
        .collect();
    let rank = |token: &str| -> u8 {
        if is_identity_gender(token) {
            0
        } else if is_identity_age(token) {
            1
        } else {
            2
        }
    };
    let mut ordered: Vec<(usize, &String)> = kept.iter().enumerate().collect();
    ordered.sort_by_key(|(index, token)| (rank(token), *index));
    ordered
        .into_iter()
        .map(|(_, token)| token.as_str())
        .collect::<Vec<_>>()
        .join(" · ")
}

/// 上游 `appearanceText`：描述与标记以「 · 」连接，再整理身份词序。
pub(crate) fn appearance_text(item: &Person) -> String {
    let label = if !item.description.is_empty() {
        item.description.as_str()
    } else {
        item.marking.as_str()
    };
    let tidied = tidy_identity(label);
    if tidied.is_empty() && (item.known || item.identity_confirmed) {
        "已知外貌".to_owned()
    } else {
        tidied
    }
}

/// 上游 `appearanceSubjectLabel`：确认身份后显示短名或完整姓名。
pub(crate) fn appearance_subject_label(item: &Person) -> String {
    if item.identity_confirmed && !item.name.trim().is_empty() {
        if item.subject_id == "jason_duval" || item.name == "杰森·杜瓦尔" {
            return "杰森".to_owned();
        }
        if item.subject_id == "lucia_caminos" || item.name == "露西娅·卡米诺斯" {
            return "露西娅".to_owned();
        }
        return item.name.clone();
    }
    match item.subject_id.as_str() {
        "suspect_a" => "嫌犯 A".to_owned(),
        "suspect_b" => "嫌犯 B".to_owned(),
        "suspect_single" => "嫌犯".to_owned(),
        _ => "嫌疑人".to_owned(),
    }
}

pub(crate) fn is_dye_marked(item: &Person) -> bool {
    item.dye_marked || item.marking.contains("染料")
}

fn dye_level(item: &Person, time: f64) -> f32 {
    let at = item.marking_updated_at.unwrap_or(item.updated_at);
    let age = age_sec(at, time).max(0.0);
    (0.88 + 0.12 * (-age / 45.0).exp()) as f32
}

pub(crate) fn dye_title_ink(item: &Person, time: f64) -> Color {
    let level = dye_level(item, time);
    Color::rgba(level, 79.0 / 255.0 * level, 216.0 / 255.0 * level, 1.0)
}

pub(crate) fn appearance_subject_ink(item: &Person, time: f64) -> Color {
    if is_dye_marked(item) {
        return dye_title_ink(item, time);
    }
    if item.identity_confirmed {
        if item.subject_id == "lucia_caminos" {
            return Color::rgb(0x81, 0xE4, 0xE3);
        }
        if item.subject_id == "jason_duval" {
            return Color::rgb(0xF2, 0xC2, 0x6B);
        }
    }
    C_INK_SECONDARY
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ClothingRow {
    pub part: String,
    pub label: String,
    pub subject_id: String,
    pub description: String,
    pub color_key: String,
    pub color_label: String,
    pub updated_at: f64,
}

fn clothing_part_label(part: &str) -> &'static str {
    match part {
        "top" => "上装",
        "bottom" => "下装",
        "fullBody" => "全身",
        "headgear" => "头部",
        _ => "",
    }
}

pub(crate) fn clothing_rows(status: &UpstreamStatus, time: f64) -> Vec<ClothingRow> {
    let mut rows = Vec::new();
    for person in &status.clothing {
        let outfit = person
            .parts
            .get("fullBody")
            .filter(|part| reported_at(part.updated_at, time));
        let separates: Vec<&super::model::Garment> = ["top", "bottom"]
            .into_iter()
            .filter_map(|key| person.parts.get(key))
            .filter(|part| reported_at(part.updated_at, time))
            .collect();
        let use_outfit = outfit.is_some_and(|outfit| {
            separates
                .iter()
                .all(|part| part.updated_at <= outfit.updated_at)
        });
        let keys: &[&str] = if use_outfit {
            &["headgear", "fullBody"]
        } else {
            &["headgear", "top", "bottom"]
        };
        for key in keys {
            let Some(part) = person.parts.get(*key) else {
                continue;
            };
            if part.description.is_empty() || !reported_at(part.updated_at, time) {
                continue;
            }
            rows.push(ClothingRow {
                part: (*key).to_owned(),
                label: clothing_part_label(key).to_owned(),
                subject_id: person.subject_id.clone(),
                description: part.kind.clone(),
                color_key: part.color_key.clone(),
                color_label: part.color_label.clone(),
                updated_at: part.updated_at,
            });
        }
    }
    rows
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AppearanceColumn {
    pub subject_id: String,
    pub column_key: String,
    pub person: Person,
    pub rows: Vec<ClothingRow>,
    pub updated_at: f64,
}

pub(crate) fn appearance_items(status: &UpstreamStatus, time: f64) -> Vec<Person> {
    let mut people = status.people.clone();
    if people.len() < 2 {
        if let Some(legacy) = &status.appearance {
            if !people
                .iter()
                .any(|person| person.subject_id == legacy.subject_id)
            {
                people.push(legacy.clone());
            }
        }
    }
    // 去重（appearance 与 people 常相同）。
    let mut seen: Vec<(String, f64)> = Vec::new();
    people.retain(|person| {
        if person.subject_id == "suspect_c" {
            return false;
        }
        if !(reported_at(person.updated_at, time)
            && (!person.description.is_empty()
                || !person.marking.is_empty()
                || person.known
                || person.identity_confirmed))
        {
            return false;
        }
        if seen
            .iter()
            .any(|(id, at)| *id == person.subject_id && *at == person.updated_at)
        {
            return false;
        }
        seen.push((person.subject_id.clone(), person.updated_at));
        true
    });
    people
}

pub(crate) fn appearance_columns(status: &UpstreamStatus, time: f64) -> Vec<AppearanceColumn> {
    let items = appearance_items(status, time);
    let rows = clothing_rows(status, time);
    let mut columns: Vec<AppearanceColumn> = items
        .iter()
        .map(|person| AppearanceColumn {
            subject_id: person.subject_id.clone(),
            column_key: if person.subject_id != "unattributed" {
                person.subject_id.clone()
            } else {
                "unattributed:appearance".to_owned()
            },
            person: person.clone(),
            rows: Vec::new(),
            updated_at: person.updated_at,
        })
        .collect();
    let unattributed_items = items
        .iter()
        .filter(|person| person.subject_id != "unattributed")
        .count();
    for person in &status.clothing {
        let person_rows: Vec<ClothingRow> = rows
            .iter()
            .filter(|row| row.subject_id == person.subject_id)
            .cloned()
            .collect();
        if person_rows.is_empty() {
            continue;
        }
        let found = columns.iter_mut().find(|column| {
            column.subject_id == person.subject_id
                && (person.subject_id != "unattributed"
                    || unattributed_items < 2
                    || (!person.report_id.is_empty()
                        && column.person.report_id == person.report_id))
        });
        if let Some(column) = found {
            column.rows = person_rows;
        } else {
            let updated_at = person_rows
                .iter()
                .map(|row| row.updated_at)
                .fold(f64::INFINITY, f64::min);
            columns.push(AppearanceColumn {
                subject_id: person.subject_id.clone(),
                column_key: if person.subject_id != "unattributed" {
                    person.subject_id.clone()
                } else {
                    "unattributed:clothing".to_owned()
                },
                person: Person {
                    subject_id: person.subject_id.clone(),
                    name: String::new(),
                    identity_confirmed: false,
                    description: String::new(),
                    marking: String::new(),
                    marking_updated_at: None,
                    base_description_updated_at: None,
                    identity_updated_at: None,
                    known: false,
                    dye_marked: false,
                    updated_at,
                    report_id: person.report_id.clone(),
                },
                rows: person_rows,
                updated_at,
            });
        }
    }
    let rank = |id: &str| match id {
        "suspect_a" => 0,
        "suspect_b" => 1,
        "suspect_single" => 2,
        "jason_duval" => 3,
        "lucia_caminos" => 4,
        _ => 5,
    };
    columns.retain(|column| column.subject_id != "suspect_c");
    columns.sort_by_key(|column| rank(&column.subject_id));
    let generic = ["unattributed", "suspect_single", "inherit_composed_subject"];
    let mut named: Vec<&str> = Vec::new();
    for column in &columns {
        let id = column.subject_id.as_str();
        if !generic.contains(&id) && !named.contains(&id) {
            named.push(id);
        }
    }
    let several = status
        .suspects
        .as_ref()
        .filter(|suspects| reported_at(suspects.updated_at, time))
        .is_some_and(|suspects| matches!(suspects.state.as_str(), "multiple" | "split"));
    let described = columns
        .iter()
        .filter(|column| !appearance_text(&column.person).is_empty())
        .count();
    if columns.len() > 1 && !several && named.len() <= 1 && described <= 1 {
        let lead = columns
            .iter()
            .find(|column| !generic.contains(&column.subject_id.as_str()))
            .or_else(|| {
                columns
                    .iter()
                    .find(|column| !appearance_text(&column.person).is_empty())
            })
            .unwrap_or(&columns[0])
            .clone();
        let mut merged_rows: Vec<ClothingRow> = Vec::new();
        for part in ["headgear", "top", "fullBody", "bottom"] {
            let mut best: Option<&ClothingRow> = None;
            for column in &columns {
                for row in &column.rows {
                    if row.part == part && best.is_none_or(|old| row.updated_at >= old.updated_at) {
                        best = Some(row);
                    }
                }
            }
            if let Some(row) = best {
                merged_rows.push(row.clone());
            }
        }
        let mut merged = lead;
        merged.rows = merged_rows;
        if appearance_text(&merged.person).is_empty() {
            if let Some(source) = columns
                .iter()
                .find(|column| !appearance_text(&column.person).is_empty())
            {
                merged.person.description = source.person.description.clone();
                merged.person.marking = source.person.marking.clone();
            }
        }
        return vec![merged];
    }
    let mut owned: Vec<AppearanceColumn> = columns
        .iter()
        .filter(|column| {
            !(column.subject_id == "unattributed"
                && appearance_text(&column.person).is_empty()
                && !column.rows.is_empty())
        })
        .cloned()
        .collect();
    let loose: Vec<AppearanceColumn> = columns
        .iter()
        .filter(|column| {
            column.subject_id == "unattributed"
                && appearance_text(&column.person).is_empty()
                && !column.rows.is_empty()
        })
        .cloned()
        .collect();
    for column in loose {
        let at = column.updated_at;
        let before_index = owned
            .iter()
            .enumerate()
            .filter(|(_, target)| {
                !appearance_text(&target.person).is_empty()
                    && target.rows.is_empty()
                    && target.updated_at <= at
                    && at - target.updated_at <= 15.0
            })
            .max_by(|(_, left), (_, right)| left.updated_at.total_cmp(&right.updated_at))
            .map(|(index, _)| index);
        match before_index {
            Some(index) => owned[index].rows = column.rows,
            None => owned.push(column),
        }
    }
    owned.truncate(2);
    owned
}

pub(crate) fn appearance_heading_count(suspects: Option<&Suspects>) -> bool {
    suspects.is_some_and(|suspects| {
        matches!(suspects.state.as_str(), "multiple" | "split") || !suspects.label.is_empty()
    })
}

pub(crate) fn appearance_heading_text(suspects: Option<&Suspects>) -> String {
    match suspects {
        Some(suspects) => {
            if !suspects.label.is_empty() {
                suspect_label(Some(suspects))
            } else if matches!(suspects.state.as_str(), "multiple" | "split") {
                "多名嫌犯".to_owned()
            } else {
                "嫌疑人".to_owned()
            }
        }
        None => "嫌疑人".to_owned(),
    }
}

pub(crate) fn person_title_shown(
    person: &Person,
    _slot: usize,
    columns: &[AppearanceColumn],
) -> bool {
    let named = |person: &Person| {
        (person.identity_confirmed && !person.name.trim().is_empty())
            || matches!(person.subject_id.as_str(), "suspect_a" | "suspect_b")
    };
    named(person)
        || is_dye_marked(person)
        || (columns.len() > 1 && columns.iter().any(|column| named(&column.person)))
}

pub(crate) fn clothing_row_count(columns: &[AppearanceColumn]) -> usize {
    columns
        .iter()
        .map(|column| column.rows.len())
        .max()
        .unwrap_or(0)
        .min(3)
}

/// 上游 `unitKey`：把各种单位叫法统一成支持单位 id。
pub(crate) fn unit_key(unit: &str) -> &str {
    match unit {
        "警力" => "police",
        "特警" => "swat",
        "战术单位" | "战术小队" => "tactical",
        "国安局" => "noose",
        "空中单位" => "air_unit",
        "军方" | "军方增援" | "军方支援" => "military",
        "路障" | "roadblocks" => "roadblock",
        "警犬" | "警犬单位" => "k9",
        "水上单位" | "水警" => "maritime",
        "海岸警卫队" => "coast_guard",
        "坦克" | "坦克支援" => "tank",
        "增援" => "support",
        other => other,
    }
}

pub(crate) fn is_roadblock_unit(unit: &str) -> bool {
    unit_key(unit) == "roadblock"
}

pub(crate) fn visible_support_unit(item: &Deployment) -> bool {
    matches!(
        unit_key(&item.unit),
        "air_unit"
            | "swat"
            | "tactical"
            | "noose"
            | "military"
            | "tank"
            | "roadblock"
            | "k9"
            | "maritime"
            | "coast_guard"
    )
}

pub(crate) fn support_unit_name(item: &Deployment) -> String {
    match unit_key(&item.unit) {
        "air_unit" => "空中单位".to_owned(),
        "swat" => "特警".to_owned(),
        "tactical" => "战术单位".to_owned(),
        "noose" => "国安局".to_owned(),
        "military" => "军方".to_owned(),
        "tank" => "坦克".to_owned(),
        "roadblock" => "路障".to_owned(),
        "k9" => "警犬".to_owned(),
        "maritime" => "水上单位".to_owned(),
        "coast_guard" => "海岸警卫队".to_owned(),
        _ => {
            if item.unit.is_empty() {
                "支援".to_owned()
            } else {
                item.unit.clone()
            }
        }
    }
}

/// 上游 `supportPhase`。
pub(crate) fn support_phase(stage: &str, unit: &str, direction: &str) -> &'static str {
    if direction == "outbound" && !matches!(stage, "withdrawn" | "unavailable") {
        return "outbound_order";
    }
    if is_roadblock_unit(unit) && matches!(stage, "deploying" | "on_scene") {
        return "on_scene";
    }
    match stage {
        "requested" | "ordered" | "authorized" | "dispatched" | "expected" => {
            if is_roadblock_unit(unit) {
                "pending"
            } else {
                "incoming"
            }
        }
        "deploying" => {
            if is_roadblock_unit(unit) {
                "on_scene"
            } else {
                "incoming"
            }
        }
        "en_route" | "arriving" => "incoming",
        "withdrawing" | "returning" => "leaving",
        "refueling" | "unavailable" => "unavailable",
        "pending" => "pending",
        "incoming" => "incoming",
        "on_scene" => "on_scene",
        "leaving" => "leaving",
        "withdrawn" => "withdrawn",
        "reported" => "reported",
        "outbound_order" => "outbound_order",
        _ => "other",
    }
}

pub(crate) fn stage_icon_name(item: &Deployment) -> &'static str {
    match support_phase(&item.stage, &item.unit, &item.direction) {
        "incoming" => "stage-incoming",
        "on_scene" => "stage-on-scene",
        "leaving" | "withdrawn" | "outbound_order" => "stage-leaving",
        "unavailable" => "stage-unavailable",
        "deploying" => "stage-deploying",
        _ => "stage-pending",
    }
}

pub(crate) fn stage_tone(item: &Deployment) -> Color {
    match support_phase(&item.stage, &item.unit, &item.direction) {
        "on_scene" => Color::rgb(0xB5, 0x45, 0x2E),
        "leaving" | "withdrawn" | "outbound_order" => Color::rgb(0x4E, 0x6E, 0x62),
        "unavailable" => Color::rgb(0x3A, 0x3F, 0x46),
        _ => Color::rgb(0x94, 0x70, 0x1A),
    }
}

/// 上游 `stageGlyph`（旧接口保留，供非 UI 场景使用）。
pub(crate) fn stage_glyph(item: &Deployment) -> &'static str {
    match support_phase(&item.stage, &item.unit, &item.direction) {
        "pending" => "◷",
        "incoming" => "→",
        "on_scene" => "▲",
        "leaving" | "outbound_order" => "↶",
        "withdrawn" | "unavailable" => "⊘",
        "deploying" => "»",
        _ => "·",
    }
}

/// 上游 `stageLabel`。
pub(crate) fn stage_label(item: &Deployment) -> String {
    let unit = unit_key(&item.unit);
    let name = support_unit_name(item);
    let phase = support_phase(&item.stage, &item.unit, &item.direction);
    if item.additional && item.notice_only {
        return format!("请求追加{name}");
    }
    if unit == "roadblock" {
        if phase == "pending" {
            return "路障待部署".to_owned();
        }
        if phase == "on_scene" {
            return "路障已设置".to_owned();
        }
    }
    match phase {
        "outbound_order" | "leaving" => {
            if unit == "air_unit" {
                format!("{name}返航中")
            } else {
                format!("{name}撤离中")
            }
        }
        "pending" => format!("等待{name}"),
        "incoming" => format!("{name}在途"),
        "on_scene" => format!("{name}已到场"),
        "withdrawn" => format!("{name}已撤离"),
        "unavailable" => format!("{name}不可用"),
        "deploying" => format!("{name}部署中"),
        "reported" => String::new(),
        _ => {
            if !item.label.is_empty() {
                item.label.clone()
            } else {
                name
            }
        }
    }
}

pub(crate) fn support_key(item: &Deployment) -> String {
    format!(
        "{}{}",
        unit_key(&item.unit),
        if item.notice_only { ":plan" } else { "" }
    )
}

pub(crate) fn support_signature(item: &Deployment) -> String {
    format!(
        "{}:{}",
        support_key(item),
        support_phase(&item.stage, &item.unit, &item.direction)
    )
}

/// 上游 `latestStatusUpdate`：只统计会显示在状态卡上的事实。
pub(crate) fn latest_status_update(status: &UpstreamStatus, time: f64) -> f64 {
    let mut latest = -1.0_f64;
    let mut include = |stamp: f64| {
        if stamp.is_finite() && stamp >= 0.0 && stamp <= time {
            latest = latest.max(stamp);
        }
    };
    if let Some(visual) = &status.visual {
        include(visual.updated_at);
    }
    if let Some(search) = &status.search {
        include(search.updated_at);
    }
    if let Some(style) = &status.wanted_style {
        include(style.updated_at);
    }
    if let Some(action) = &status.action {
        include(action.updated_at);
    }
    if let Some(threat) = &status.threat {
        include(threat.updated_at);
    }
    if let Some(mobility) = &status.mobility {
        include(mobility.updated_at);
    }
    for location in [
        &status.display_location,
        &status.location,
        &status.known_location,
        &status.deployment_location,
    ]
    .into_iter()
    .flatten()
    {
        include(location.updated_at);
    }
    if let Some(at) = status.intelligence_update {
        include(at);
    }
    let people = input_people(status);
    for person in &people {
        if person.subject_id != "suspect_c" {
            include(person.updated_at);
            if let Some(at) = person.marking_updated_at {
                include(at);
            }
        }
    }
    for person in &status.clothing {
        if person.subject_id == "suspect_c" {
            continue;
        }
        for key in ["headgear", "top", "bottom", "fullBody"] {
            if let Some(part) = person.parts.get(key) {
                include(part.updated_at);
            }
        }
    }
    for item in status
        .deployments
        .iter()
        .chain(status.deployment_plans.iter())
    {
        if visible_support_unit(item) && item.stage != "reported" {
            include(item.updated_at);
        }
    }
    latest
}

fn input_people(status: &UpstreamStatus) -> Vec<Person> {
    let mut people = status.people.clone();
    if people.len() < 2 {
        if let Some(legacy) = &status.appearance {
            if !people
                .iter()
                .any(|person| person.subject_id == legacy.subject_id)
            {
                people.push(legacy.clone());
            }
        }
    }
    people
}

pub(crate) fn input_fact(updated_at: f64, time: f64) -> bool {
    updated_at.is_finite() && time >= updated_at
}

pub(crate) fn input_status_visible(
    status: &UpstreamStatus,
    time: f64,
    available_deployment_units: &[String],
    settled: &[Deployment],
) -> bool {
    let latest = latest_status_update(status, time);
    if latest < 0.0 || time - latest >= STATUS_IDLE_TIMEOUT {
        return false;
    }
    if let Some(visual) = &status.visual {
        if input_fact(visual.updated_at, time) && !visual.state.is_empty() {
            return true;
        }
    }
    if let Some(search) = &status.search {
        if input_fact(search.updated_at, time) && !search.state.is_empty() {
            return true;
        }
    }
    if let Some(style) = &status.wanted_style {
        if input_fact(style.updated_at, time) {
            return true;
        }
    }
    if let Some(threat) = &status.threat {
        if input_fact(threat.updated_at, time) && !threat.label.is_empty() {
            return true;
        }
    }
    if let Some(mobility) = &status.mobility {
        if input_fact(mobility.updated_at, time)
            && (!mobility.description.is_empty() || !mobility.mode.is_empty())
        {
            return true;
        }
    }
    if location_for_display(status, time).is_some() {
        return true;
    }
    if input_people(status).iter().any(|person| {
        input_fact(person.updated_at, time)
            && (!person.description.is_empty()
                || !person.marking.is_empty()
                || person.known
                || person.identity_confirmed)
    }) {
        return true;
    }
    if status.clothing.iter().any(|person| {
        person.subject_id != "suspect_c"
            && ["headgear", "top", "bottom", "fullBody"].iter().any(|key| {
                person.parts.get(*key).is_some_and(|part| {
                    input_fact(part.updated_at, time) && !part.description.is_empty()
                })
            })
    }) {
        return true;
    }
    settled.iter().any(|item| {
        available_deployment_units
            .iter()
            .any(|unit| unit_key(unit) == unit_key(&item.unit))
    })
}

/// 上游 `identityInAppearanceHeader`：外貌栏里已有确认身份时，身份徽章不再重复。
pub(crate) fn identity_in_header(status: &UpstreamStatus, time: f64) -> bool {
    appearance_items(status, time)
        .iter()
        .any(|person| person.identity_confirmed && person.name.trim().is_empty())
}

/// 上游 `showSuspectsChip`。
pub(crate) fn show_suspects_chip(_status: &UpstreamStatus, _time: f64) -> bool {
    false
}

/// 上游 `policeSuspectsChip` 的文案：有 label 用 label，否则用 ⑂/◈ 兜底。
pub(crate) fn suspects_chip_text(suspects: Option<&Suspects>) -> String {
    let Some(suspects) = suspects else {
        return String::new();
    };
    if !suspects.label.is_empty() {
        return suspects.label.clone();
    }
    match suspects.state.as_str() {
        "split" => "⑂ 嫌犯分头行动".to_owned(),
        "multiple" => "◈ 多名嫌犯".to_owned(),
        "identified" => "◈ 身份已确认".to_owned(),
        _ => String::new(),
    }
}

/// 上游 `wantedRailTone`：失去目视时按脉冲值取灰阶，停止脉冲后回到白色。
pub(crate) fn wanted_rail_tone(state: &str, pulse: f32) -> Color {
    if state == "visual_lost" {
        let level = (153.0 + 102.0 * pulse) / 255.0;
        Color::rgba(level, level, level, 1.0)
    } else {
        wanted_tone(state)
    }
}

/// 颜色过渡表：记录旧色与新色开始时刻，输出过渡中的颜色。
#[derive(Clone, Debug)]
pub(crate) struct ColorFade {
    pub from: Color,
    pub to: Color,
    pub start: f64,
    pub duration: f32,
}

impl ColorFade {
    pub fn current(&self, now: f64) -> Color {
        if self.duration <= 0.0 {
            return self.to;
        }
        let t = ((now - self.start) / f64::from(self.duration)).clamp(0.0, 1.0) as f32;
        // 上游 ColorAnimation 默认 Linear。
        self.from.mix(self.to, t)
    }
}

pub(crate) fn transition_color(
    table: &mut std::collections::BTreeMap<String, ColorFade>,
    key: &str,
    target: Color,
    now: f64,
    reduced_motion: bool,
    duration_ms: f32,
) -> Color {
    if reduced_motion {
        table.remove(key);
        return target;
    }
    match table.get_mut(key) {
        Some(fade) if fade.to == target => fade.current(now),
        Some(fade) => {
            let from = fade.current(now);
            *fade = ColorFade {
                from,
                to: target,
                start: now,
                duration: duration_ms / 1000.0,
            };
            from
        }
        None => {
            // 上游 ToneTransition 创建后立刻把 value 设为 targetColor，
            // 只有之后的换色才有颜色过渡。
            table.insert(
                key.to_owned(),
                ColorFade {
                    from: target,
                    to: target,
                    start: now,
                    duration: duration_ms / 1000.0,
                },
            );
            target
        }
    }
}

pub(crate) fn clothing_person_has_part(person: &ClothingPerson) -> bool {
    !person.parts.is_empty()
}

pub(crate) fn known_location_roles() -> (bool, bool) {
    (
        location_is_deployment("unit_destination"),
        location_is_known("reported"),
    )
}

#[cfg(test)]
mod tests {
    use super::super::model::{
        ClothingPerson, Deployment, Garment, Location, Person, UpstreamStatus, Vision, WantedStyle,
    };
    use super::*;
    use std::collections::BTreeMap;

    fn person(subject: &str, updated_at: f64) -> Person {
        Person {
            subject_id: subject.to_owned(),
            name: String::new(),
            identity_confirmed: false,
            description: "短发".to_owned(),
            marking: String::new(),
            marking_updated_at: None,
            base_description_updated_at: Some(updated_at),
            identity_updated_at: None,
            known: false,
            dye_marked: false,
            updated_at,
            report_id: String::new(),
        }
    }

    fn garment(part: &str, description: &str, updated_at: f64) -> Garment {
        Garment {
            part: part.to_owned(),
            kind: description.to_owned(),
            type_key: String::new(),
            color_key: String::new(),
            color_label: String::new(),
            description: description.to_owned(),
            updated_at,
            type_updated_at: Some(updated_at),
            color_updated_at: None,
        }
    }

    fn location(place: &str, kind: &str, role: &str, updated_at: f64) -> Location {
        Location {
            place: place.to_owned(),
            direction: String::new(),
            heading: String::new(),
            role: role.to_owned(),
            source: "officer".to_owned(),
            time_scope: "current".to_owned(),
            updated_at,
            kind: kind.to_owned(),
        }
    }

    fn deployment(unit: &str, stage: &str, direction: &str, updated_at: f64) -> Deployment {
        Deployment {
            unit: unit.to_owned(),
            stage: stage.to_owned(),
            label: String::new(),
            direction: direction.to_owned(),
            action: String::new(),
            additional: false,
            notice_only: false,
            asset_id: String::new(),
            updated_at,
        }
    }

    #[test]
    fn search_labels_match_upstream_wording_and_merge_into_the_headline() {
        use super::super::model::{Search, Vision};
        let mut status = UpstreamStatus {
            visual: Some(Vision {
                state: "lost".to_owned(),
                detail: String::new(),
                updated_at: 10.0,
                time_scope: "current".to_owned(),
            }),
            search: Some(Search {
                state: "active".to_owned(),
                label: String::new(),
                updated_at: 10.0,
            }),
            ..UpstreamStatus::default()
        };
        assert_eq!(search_label(&status, 12.0), "搜寻中");
        assert_eq!(header_label(&status, 12.0), "失去目视 · 搜寻中");
        status.search.as_mut().unwrap().state = "ordered".to_owned();
        assert_eq!(search_label(&status, 12.0), "已下达搜索指令");
        status.search.as_mut().unwrap().state = "standdown".to_owned();
        assert_eq!(search_label(&status, 12.0), "已下达撤回指令");
        status.search = None;
        status.visual.as_mut().unwrap().state = "visual".to_owned();
        assert_eq!(visual_headline(&status, 12.0), "目视追捕");
        assert_eq!(header_label(&status, 12.0), "目视追捕");
        status.visual.as_mut().unwrap().state = "regained".to_owned();
        assert_eq!(visual_headline(&status, 12.0), "重新目视");
        status.wanted_style = Some(WantedStyle {
            state: String::new(),
            updated_at: 10.0,
        });
        // 2.2.5.9 wantedStyleObj 只要求 reportedFact，不要求 state 非空。
        assert!(wanted_style_obj(&status, 12.0).is_some());
        status.visual = None;
        assert_eq!(header_label(&status, 12.0), "正在响应");
    }

    #[test]
    fn age_and_freshness_formatting_matches_upstream_buckets() {
        assert_eq!(format_age(10.0, 10.4), "刚刚");
        assert_eq!(format_age(10.0, 11.0), "1秒前");
        assert_eq!(format_age(10.0, 70.0), "1分钟前");
        assert_eq!(format_age(10.0, 9.0), "");
        assert_eq!(age_ink(10.0, 12.0), C_INK_PRIMARY);
        let dim = age_ink(10.0, 40.0);
        assert!((dim.r - 153.0 / 255.0).abs() < 0.002);
        assert_eq!(fact_value_level(10.0, 13.0), 1.0);
        let faded = fact_value_level(10.0, 55.0);
        assert!((faded - 196.0 / 255.0).abs() < 0.002);
        assert_eq!(fact_value_ink(10.0, 13.0).a, 1.0);
    }

    #[test]
    fn support_phase_glyph_and_label_cover_roadblocks_and_outbound() {
        let roadblock = deployment("路障", "deploying", "", 10.0);
        assert_eq!(
            support_phase(&roadblock.stage, &roadblock.unit, ""),
            "on_scene"
        );
        assert_eq!(stage_glyph(&roadblock), "▲");
        assert_eq!(stage_label(&roadblock), "路障已设置");

        let pending = deployment("路障", "ordered", "", 10.0);
        assert_eq!(support_phase(&pending.stage, &pending.unit, ""), "pending");
        assert_eq!(stage_glyph(&pending), "◷");
        assert_eq!(stage_label(&pending), "路障待部署");

        // 2.2.5.9：方向为 outbound 且未撤回/不可用时一律归为 outbound_order，
        // 空中单位统一显示「返航中」。
        let mut ordered = deployment("空中单位", "ordered", "outbound", 10.0);
        ordered.action = "stand_down".to_owned();
        assert_eq!(
            support_phase(&ordered.stage, &ordered.unit, &ordered.direction),
            "outbound_order"
        );
        assert_eq!(stage_glyph(&ordered), "↶");
        assert_eq!(stage_label(&ordered), "空中单位返航中");

        let mut authorized = deployment("空中单位", "authorized", "outbound", 10.0);
        authorized.action = "return_to_base".to_owned();
        assert_eq!(
            support_phase(&authorized.stage, &authorized.unit, &authorized.direction),
            "outbound_order"
        );
        assert_eq!(stage_label(&authorized), "空中单位返航中");

        let mut requested = deployment("空中单位", "requested", "outbound", 10.0);
        requested.action = "return_to_base".to_owned();
        assert_eq!(stage_label(&requested), "空中单位返航中");

        let air = deployment("空中单位", "returning", "outbound", 10.0);
        assert_eq!(
            support_phase(&air.stage, &air.unit, &air.direction),
            "outbound_order"
        );
        assert_eq!(stage_glyph(&air), "↶");
        assert_eq!(stage_label(&air), "空中单位返航中");

        // 没有 outbound 方向的 returning 才是 leaving「撤离中」。
        let ground = deployment("特警", "returning", "", 10.0);
        assert_eq!(
            support_phase(&ground.stage, &ground.unit, &ground.direction),
            "leaving"
        );
        assert_eq!(stage_label(&ground), "特警撤离中");

        // 图标资源名与阶段色也按上游 2.2.5.9。
        assert_eq!(stage_icon_name(&roadblock), "stage-on-scene");
        assert_eq!(stage_tone(&roadblock), Color::rgb(0xB5, 0x45, 0x2E));
        assert_eq!(stage_tone(&air), Color::rgb(0x4E, 0x6E, 0x62));

        let withdrawn = deployment("特警", "withdrawn", "", 10.0);
        assert_eq!(stage_glyph(&withdrawn), "⊘");
        assert_eq!(stage_label(&withdrawn), "特警已撤离");

        let unavailable = deployment("空中单位", "unavailable", "", 10.0);
        assert_eq!(stage_glyph(&unavailable), "⊘");
        assert_eq!(stage_label(&unavailable), "空中单位不可用");
        assert_eq!(stage_tone(&unavailable), Color::rgb(0x3A, 0x3F, 0x46));

        let mut additional = deployment("特警", "requested", "", 10.0);
        additional.additional = true;
        additional.notice_only = true;
        assert_eq!(stage_label(&additional), "请求追加特警");

        let additional_chip = deployment("特警", "requested", "", 10.0);
        assert_eq!(stage_label(&additional_chip), "特警在途");
    }

    #[test]
    fn wanted_fallback_states_follow_reported_visual_and_time() {
        let mut status = UpstreamStatus {
            visual: Some(Vision {
                state: "lost".to_owned(),
                detail: String::new(),
                updated_at: 20.0,
                time_scope: "current".to_owned(),
            }),
            ..UpstreamStatus::default()
        };
        assert_eq!(wanted_display_state(&status, 19.0), "responding");
        assert_eq!(wanted_display_state(&status, 20.0), "visual_lost");
        assert!(wanted_outline("reported"));
        assert!(wanted_outline("heat_unknown"));
        assert!(!wanted_outline("visual_lost"));
        assert_eq!(wanted_tone("pursuit"), C_WANTED_WHITE);
        assert_eq!(wanted_tone("heat_known"), C_WANTED_RED);
        assert_eq!(wanted_tone("inactive"), C_WANTED_INACTIVE);

        status.wanted_style = Some(WantedStyle {
            state: "inactive".to_owned(),
            updated_at: 21.0,
        });
        assert_eq!(wanted_display_state(&status, 22.0), "inactive");
    }

    #[test]
    fn clothing_rows_prefer_outfit_only_when_not_older_than_separates() {
        let mut parts = BTreeMap::new();
        parts.insert("fullBody".to_owned(), garment("fullBody", "连衣裙", 20.0));
        parts.insert("top".to_owned(), garment("top", "夹克", 10.0));
        let mut status = UpstreamStatus::default();
        status.clothing.push(ClothingPerson {
            subject_id: "first".to_owned(),
            report_id: String::new(),
            parts,
        });
        let rows = clothing_rows(&status, 30.0);
        let parts_list: Vec<&str> = rows.iter().map(|row| row.part.as_str()).collect();
        assert_eq!(parts_list, vec!["fullBody"]);

        let mut parts = BTreeMap::new();
        parts.insert("fullBody".to_owned(), garment("fullBody", "连衣裙", 10.0));
        parts.insert("top".to_owned(), garment("top", "夹克", 20.0));
        let mut status = UpstreamStatus::default();
        status.clothing.push(ClothingPerson {
            subject_id: "first".to_owned(),
            report_id: String::new(),
            parts,
        });
        let rows = clothing_rows(&status, 30.0);
        let parts_list: Vec<&str> = rows.iter().map(|row| row.part.as_str()).collect();
        assert_eq!(parts_list, vec!["top"]);
    }

    #[test]
    fn appearance_columns_sort_and_truncate_to_two() {
        let mut status = UpstreamStatus::default();
        status.people = vec![
            person("suspect_b", 10.0),
            person("suspect_a", 11.0),
            person("suspect_single", 12.0),
            person("suspect_c", 13.0),
        ];
        let columns = appearance_columns(&status, 20.0);
        let ids: Vec<&str> = columns
            .iter()
            .map(|column| column.subject_id.as_str())
            .collect();
        assert_eq!(ids, vec!["suspect_a", "suspect_b"]);
    }

    #[test]
    fn transition_color_starts_at_target_and_mixes_towards_next_target() {
        let mut table = BTreeMap::new();
        let target = Color::rgb(255, 255, 255);
        // 上游 ToneTransition 创建后直接是目标色，没有从透明淡入。
        let first = transition_color(&mut table, "key", target, 100.0, false, 250.0);
        assert_eq!(first, target);
        let same = transition_color(&mut table, "key", target, 100.125, false, 250.0);
        assert_eq!(same, target);
        let changed = transition_color(&mut table, "key", C_WANTED_RED, 101.0, false, 250.0);
        assert_eq!(changed, target);
        let mid = transition_color(&mut table, "key", C_WANTED_RED, 101.125, false, 250.0);
        assert!(
            (mid.g - target.mix(C_WANTED_RED, 0.5).g).abs() < 0.01,
            "{mid:?}"
        );
        let done = transition_color(&mut table, "key", C_WANTED_RED, 102.0, false, 250.0);
        assert!((done.g - C_WANTED_RED.g).abs() < 0.001, "{done:?}");
        assert!((done.r - C_WANTED_RED.r).abs() < 0.001, "{done:?}");
        let reduced = transition_color(&mut table, "key", C_WANTED_WHITE, 102.1, true, 250.0);
        assert_eq!(reduced, C_WANTED_WHITE);
        assert!(table.is_empty());
    }

    #[test]
    fn direct_visual_switches_location_to_deployment_point() {
        let mut status = UpstreamStatus {
            visual: Some(Vision {
                state: "visual".to_owned(),
                detail: String::new(),
                updated_at: 11.0,
                time_scope: "current".to_owned(),
            }),
            display_location: Some(location("旧码头", "known", "reported", 10.0)),
            deployment_location: Some(location("部署点", "deployment", "search_area", 9.0)),
            ..UpstreamStatus::default()
        };
        let display = location_for_display(&status, 12.0).expect("display");
        assert_eq!(display.place, "部署点");
        assert_eq!(display.kind, "deployment");

        status.wanted_style = Some(WantedStyle {
            state: "heat_known".to_owned(),
            updated_at: 12.0,
        });
        let display = location_for_display(&status, 13.0).expect("display");
        assert_eq!(display.place, "旧码头");
        assert_eq!(display.kind, "known");
    }

    #[test]
    fn latest_status_update_and_visibility_include_parts_and_respect_idle_timeout() {
        let mut parts = BTreeMap::new();
        parts.insert("top".to_owned(), garment("top", "夹克", 25.0));
        let status = UpstreamStatus {
            visual: Some(Vision {
                state: "visual".to_owned(),
                detail: String::new(),
                updated_at: 10.0,
                time_scope: "current".to_owned(),
            }),
            clothing: vec![ClothingPerson {
                subject_id: "first".to_owned(),
                report_id: String::new(),
                parts,
            }],
            ..UpstreamStatus::default()
        };
        assert_eq!(latest_status_update(&status, 30.0), 25.0);
        assert_eq!(latest_status_update(&status, 24.0), 10.0);
        assert!(input_status_visible(&status, 54.9, &[], &[]));
        assert!(!input_status_visible(&status, 55.0, &[], &[]));
        assert!(!input_status_visible(&status, 9.0, &[], &[]));

        // 上游 intelligenceUpdate 也参与最近更新时间：有效清除会延长卡片寿命。
        let mut cleared = status.clone();
        cleared.intelligence_update = Some(40.0);
        assert_eq!(latest_status_update(&cleared, 45.0), 40.0);

        // 没有可显示的目视事实（未来时间戳）时，主状态时间退回 -1。
        let future_visual = UpstreamStatus {
            visual: Some(Vision {
                state: "visual".to_owned(),
                detail: String::new(),
                updated_at: 60.0,
                time_scope: "current".to_owned(),
            }),
            ..UpstreamStatus::default()
        };
        assert_eq!(primary_status_updated_at(&future_visual, 30.0), -1.0);
    }
}
