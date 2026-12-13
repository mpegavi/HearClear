//! 事实的寿命：一条线索从「刚刚」走到「历史」再走到「收起」，各花多久。
//!
//! 上游把这件事写成每个字段几十个常量，散在 QML 的 `isFresh()` / `freshness()`
//! 里；本项目原来用一条 18 秒的整卡寿命加几个 `_STALE_AFTER`，结果两个方向都
//! 错：瞬时动作（嫌疑人往哪走）留得太久，关键身份（叫什么、几个人）又会被
//! 整卡寿命一起收走。
//!
//! 这里把「寿命」拆成两件独立的事，与渲染层解耦：
//!
//! * **状态分档**：`Fresh`（刚刚）→ `Known`（已知）→ `Stale`（历史）→
//!   `Historical`（很久以前）→ `Hidden`（收起），由 `rule()` 给出每个字段的
//!   分界点；
//! * **前缀文字**：`可能：` 这类限定词由字段的确定性（certainty）决定，不由时间
//!   决定，所以放在 `view().label_prefix`，渲染时直接拼在正文前。
//!
//! 不知道的 target / 子类型一律走 `Rule::NEVER`（不收起、不冒充新鲜），宁可多留
//! 一条也不要把真信息按错误的寿命删掉——安全默认，见方案 §05.4。

/// 一条事实在「现在」看来处于哪一档。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Freshness {
    /// 最近一次通报就在眼前。
    Fresh,
    /// 仍然有效，但已经不是最新动静。
    Known,
    /// 该退到「历史」栏，用弱化样式显示。
    Stale,
    /// 只剩归档意义，可以只在线索面板里翻到。
    Historical,
    /// 完全收起，不再显示。
    Hidden,
}

impl Freshness {
    /// 是否仍然显示在卡片上。
    pub fn visible(self) -> bool {
        !matches!(self, Freshness::Hidden)
    }

    /// 是否应该用弱化（历史）样式绘制。
    #[cfg_attr(not(windows), allow(dead_code))] // 只有 Windows 渲染端会问
    pub fn dimmed(self) -> bool {
        matches!(self, Freshness::Stale | Freshness::Historical)
    }
}

/// 一个字段的寿命分界点，全部是「自 `observed_at` 起经过的秒数」。
///
/// `stale` / `historical` 为 `None` 表示该字段永远不会走到那一档；`hide` 为
/// `Some(x)` 表示到 x 秒直接收起（跳过历史档）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rule {
    pub fresh: f64,
    pub stale: Option<f64>,
    pub historical: Option<f64>,
    pub hide: Option<f64>,
}

impl Rule {
    /// 永远新鲜：身份、人数、案发地这类「一旦知道就一直成立」的事实。
    pub const NEVER: Rule = Rule {
        fresh: f64::INFINITY,
        stale: None,
        historical: None,
        hide: None,
    };

    /// 两档：x 秒内是新鲜，之后一直算已知（不老化、不收起）。
    pub const fn known_after(fresh: f64) -> Rule {
        Rule {
            fresh,
            stale: None,
            historical: None,
            hide: None,
        }
    }

    /// 三档：fresh 内新鲜，fresh..stale 已知，stale 之后历史，永不收起。
    pub const fn aged(fresh: f64, stale: f64) -> Rule {
        Rule {
            fresh,
            stale: Some(stale),
            historical: None,
            hide: None,
        }
    }

    /// 三档并收起：到 hide 秒直接消失（瞬时动作推荐）。
    pub const fn fading(fresh: f64, stale: f64, hide: f64) -> Rule {
        Rule {
            fresh,
            stale: Some(stale),
            historical: None,
            hide: Some(hide),
        }
    }

    /// 判定某一时刻的档位。边界用 `>=`：19.999 秒仍是 `Fresh`，恰好 20.0 秒
    /// 已经进入下一档——方案 §05.3 要求严格相等也不含糊。
    pub fn at(&self, elapsed: f64) -> Freshness {
        let elapsed = elapsed.max(0.0);
        if let Some(hide) = self.hide {
            if elapsed >= hide {
                return Freshness::Hidden;
            }
        }
        if let Some(historical) = self.historical {
            if elapsed >= historical {
                return Freshness::Historical;
            }
        }
        if let Some(stale) = self.stale {
            if elapsed >= stale {
                return Freshness::Stale;
            }
        }
        if elapsed >= self.fresh {
            return Freshness::Known;
        }
        Freshness::Fresh
    }
}

/// 某个字段此刻该怎么显示。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub state: Freshness,
    /// 显示时是否加「可能：」前缀（`certainty == possible`）。
    pub tentative: bool,
    /// 已经过了多少秒（渲染「N 秒前」用，负数按 0）。
    pub elapsed: f64,
}

impl View {
    pub fn visible(&self) -> bool {
        self.state.visible()
    }
}

/// 按字段内容挑寿命规则。
///
/// 只读 `values` 里渲染层本来就要用的键（`state` / `stage` / `role` /
/// `certainty` 等），不引入新数据。
/// 一条来自 `police_lifecycle.json` 的覆盖项：命中 target（+可选 detail）就用它
/// 替代内置规则表。方案 §05 要求「内置默认表 + 可选 JSON 覆盖」，且覆盖坏掉时
/// 安全回退到默认值，所以这里只在解析成功时写入。
#[derive(Clone, Debug, PartialEq)]
struct Override {
    target: String,
    detail: Option<String>,
    rule: Rule,
}

static OVERRIDES: std::sync::Mutex<Vec<Override>> = std::sync::Mutex::new(Vec::new());

fn overrides() -> std::sync::MutexGuard<'static, Vec<Override>> {
    match OVERRIDES.lock() {
        Ok(guard) => guard,
        // 锁中毒时沿用已装载的内容，绝不让渲染线程 panic。
        Err(poisoned) => poisoned.into_inner(),
    }
}

#[cfg_attr(not(windows), allow(dead_code))] // Windows 启动时装载覆盖
fn finite_seconds(value: &serde_json::Value) -> Option<f64> {
    value.as_f64().filter(|v| v.is_finite() && *v >= 0.0)
}

/// 校验一条覆盖项：`fresh <= stale <= hide`（存在时），时间必须是非负有限数。
#[cfg_attr(not(windows), allow(dead_code))]
fn checked_rule(entry: &serde_json::Value) -> Result<Rule, String> {
    let fresh = entry
        .get("fresh")
        .and_then(finite_seconds)
        .ok_or_else(|| "fresh 缺失或不是非负有限数".to_string())?;
    let stale = match entry.get("stale") {
        None | Some(serde_json::Value::Null) => None,
        Some(value) => {
            Some(finite_seconds(value).ok_or_else(|| "stale 不是非负有限数".to_string())?)
        }
    };
    let hide = match entry.get("hide") {
        None | Some(serde_json::Value::Null) => None,
        Some(value) => {
            Some(finite_seconds(value).ok_or_else(|| "hide 不是非负有限数".to_string())?)
        }
    };
    if let Some(stale) = stale {
        if fresh > stale {
            return Err(format!("fresh {fresh} 大于 stale {stale}"));
        }
    }
    if let Some(hide) = hide {
        let floor = stale.unwrap_or(fresh);
        if floor > hide {
            return Err(format!("stale/fresh {floor} 大于 hide {hide}"));
        }
    }
    Ok(Rule {
        fresh,
        stale,
        historical: stale,
        hide,
    })
}

/// 用一份 JSON 覆盖内置规则表，返回生效的条目数。
///
/// 形如 `{"rules":[{"target":"location","detail":"known","fresh":30,"stale":60,"hide":120}]}`；
/// 单条不合格只跳过这一条并记录告警，其余照常生效。
#[cfg_attr(not(windows), allow(dead_code))]
pub fn set_overrides(json: &str) -> Result<usize, String> {
    let document: serde_json::Value =
        serde_json::from_str(json).map_err(|error| format!("不是合法 JSON：{error}"))?;
    let entries = document
        .get("rules")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| "缺少 rules 数组".to_string())?;
    let mut loaded = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        let target = match entry.get("target").and_then(serde_json::Value::as_str) {
            Some(target) if !target.is_empty() => target.to_owned(),
            _ => {
                eprintln!("police_lifecycle.json 第 {index} 条缺少 target，跳过");
                continue;
            }
        };
        let detail = entry
            .get("detail")
            .and_then(serde_json::Value::as_str)
            .filter(|detail| !detail.is_empty())
            .map(str::to_owned);
        match checked_rule(entry) {
            Ok(rule) => loaded.push(Override {
                target,
                detail,
                rule,
            }),
            Err(reason) => eprintln!("police_lifecycle.json 第 {index} 条无效（{reason}），跳过"),
        }
    }
    let count = loaded.len();
    *overrides() = loaded;
    Ok(count)
}

/// 从配置文件装载覆盖表；文件不存在就保持内置默认。
#[cfg_attr(not(windows), allow(dead_code))]
pub fn load(path: &std::path::Path) -> Result<usize, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => set_overrides(&text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(error) => Err(format!("读取 {} 失败：{error}", path.display())),
    }
}

pub fn rule(
    target: &str,
    detail: &str,
    values: &std::collections::BTreeMap<String, String>,
) -> Rule {
    let value = |name: &str| values.get(name).map(String::as_str).unwrap_or("");
    let state = value("state");
    if let Some(rule) = overrides()
        .iter()
        .find(|entry| {
            entry.target == target
                && match &entry.detail {
                    None => true,
                    Some(want) => want == detail,
                }
        })
        .map(|entry| entry.rule)
    {
        return rule;
    }
    match target {
        // 通缉阶段的总体状态：追捕中一直在动，失去目视是「最近的旧闻」。
        "wantedPhase" => match state {
            "pursuit" => Rule::aged(30.0, 60.0),
            "visual_lost" => Rule::aged(15.0, 30.0),
            "responding" => Rule::aged(30.0, 60.0),
            "reported" => Rule::aged(30.0, 60.0),
            // heat 是「区域警戒」，属于布置层面的持续信息。
            _ => Rule::NEVER,
        },
        "visual" => match state {
            "lost" => Rule::aged(15.0, 30.0),
            _ => Rule::aged(30.0, 60.0),
        },
        "search" => match state {
            // 已经下达的搜索指令是持续状态，不会自己消失。
            "ordered" | "standdown" => Rule::aged(30.0, 90.0),
            _ => Rule::NEVER,
        },
        "location" => location_rule(detail, values),
        "mobility" => {
            // 方案 V2 §D03：整条移动事实不再按「有没有动作」整条收起——瞬时动作
            // 由组件级规则（`component_rule`）单独隐藏，车型/颜色/方式继续留着。
            if detail.contains("foot")
                && value("model").is_empty()
                && value("movementDetail").is_empty()
            {
                Rule::known_after(30.0)
            } else {
                Rule::aged(30.0, 60.0)
            }
        }
        "appearance" => {
            // 已知身份永不老化；只有外貌描述会慢慢变成旧闻。
            if !value("known").is_empty() || !value("identityConfirmed").is_empty() {
                Rule::NEVER
            } else {
                Rule::aged(120.0, 240.0)
            }
        }
        "clothing" => Rule::aged(60.0, 120.0),
        "suspects" => match state {
            "split" => Rule::aged(30.0, 60.0),
            _ => Rule::NEVER,
        },
        "threat" => match value("certainty") {
            "confirmed" => Rule::aged(60.0, 120.0),
            "possible" | "suspected" => Rule::aged(30.0, 90.0),
            _ => Rule::aged(30.0, 90.0),
        },
        "deployment" => deployment_rule(value("stage")),
        "tracker" => match state {
            "lost" => Rule::aged(15.0, 30.0),
            "active" => Rule::aged(60.0, 120.0),
            _ => Rule::aged(15.0, 30.0),
        },
        // 重大事件提醒只活几秒，由渲染层的一次性动画接管，这里只是兜底。
        "majorEvent" => Rule::fading(6.5, 20.0, 30.0),
        _ => Rule::NEVER,
    }
}

fn location_rule(detail: &str, values: &std::collections::BTreeMap<String, String>) -> Rule {
    let role = values.get("role").map(String::as_str).unwrap_or("");
    // 「可能在某处」比「确认在某处」脆得多。
    if detail.contains("possible") || role == "possible" {
        return Rule::aged(15.0, 45.0);
    }
    // 方向/路线是瞬时的：说「往北走」只在那一刻有意义。
    if role.contains("direction") || matches!(role, "lane" | "route") {
        return Rule::fading(8.0, 15.0, 20.0);
    }
    match role {
        "incident" => Rule::NEVER,
        "search_area" => Rule::aged(30.0, 90.0),
        "deployment" => Rule::aged(20.0, 45.0),
        "roadblock" | "road_closure" => Rule::aged(60.0, 120.0),
        "destination" => Rule::aged(15.0, 45.0),
        _ => Rule::aged(15.0, 30.0),
    }
}

/// 组件级寿命（方案 V2 §3.1 / §D03）。
///
/// 一条移动事实里，「正沿街逃逸」这种瞬时动作和「黑色轿跑车」这种持续描述
/// 各自的寿命差得远：动作 20 秒就该消失，车的型号颜色要到 60 秒才变旧闻。
/// 只按整条字段算寿命，要么动作留太久、要么整辆车跟着动作一起消失。
pub fn component_rule(
    target: &str,
    component: &str,
    detail: &str,
    values: &std::collections::BTreeMap<String, String>,
) -> Rule {
    match (target, component) {
        ("mobility", "action") => Rule::fading(10.0, 20.0, 20.0),
        ("mobility", _) => Rule::aged(30.0, 60.0),
        ("clothing", _) => Rule::aged(60.0, 120.0),
        ("location", "direction") => Rule::fading(8.0, 15.0, 20.0),
        ("location", "place") => location_rule(detail, values),
        _ => rule(target, detail, values),
    }
}

fn deployment_rule(stage: &str) -> Rule {
    match stage {
        // 「已到场」是支援的终点：写在卡上就一直有效。
        "on_scene" | "reported" => Rule::aged(60.0, 120.0),
        // 「在途 / 已派 / 即将到达」是过程信息，会自然过期。
        "dispatched" | "en_route" | "arriving" => Rule::aged(20.0, 45.0),
        "withdrawing" => Rule::aged(15.0, 45.0),
        "standdown" => Rule::aged(30.0, 90.0),
        // 计划阶段还没发生，太早写上去反而会误导。
        "plan" => Rule::fading(15.0, 30.0, 30.0),
        _ => Rule::aged(30.0, 90.0),
    }
}

/// 计算某个字段在 `now` 时刻的显示视图。
pub fn view(
    target: &str,
    detail: &str,
    values: &std::collections::BTreeMap<String, String>,
    observed_at: f64,
    now: f64,
) -> View {
    let elapsed = (now - observed_at).max(0.0);
    let rule = rule(target, detail, values);
    View {
        state: rule.at(elapsed),
        tentative: values.get("certainty").map(String::as_str) == Some("possible"),
        elapsed,
    }
}

/// 方案 §07.3 的时间桶：0–4.999「刚刚」；5–29.999 每 5 秒向下取整；
/// 30–59.999 每 10 秒；60–299.999 每 20 秒（`1分20秒前`）；300 秒以上按整分钟，
/// 一小时以上按整小时。负数按 0 处理（调用方保证时间有效，未知则不调用）。
/// 现在卡片只在「位置 / 支援 / 追踪」这类有独立时效意义的行上显示它（§07.2）。
#[cfg_attr(not(windows), allow(dead_code))] // 只有 Windows 渲染端会调
pub fn format_age(seconds: f64) -> String {
    let seconds = if seconds.is_finite() {
        seconds.max(0.0)
    } else {
        0.0
    };
    if seconds < 5.0 {
        return "刚刚".to_string();
    }
    if seconds < 30.0 {
        return format!("{}秒前", (seconds / 5.0).floor() as i64 * 5);
    }
    if seconds < 60.0 {
        return format!("{}秒前", (seconds / 10.0).floor() as i64 * 10);
    }
    if seconds < 300.0 {
        let bucket = (seconds / 20.0).floor() as i64 * 20;
        let minutes = bucket / 60;
        let rest = bucket % 60;
        return if rest == 0 {
            format!("{minutes}分钟前")
        } else {
            format!("{minutes}分{rest}秒前")
        };
    }
    if seconds < 3600.0 {
        return format!("{}分钟前", (seconds / 60.0).floor() as i64);
    }
    format!("{}小时前", (seconds / 3600.0).floor() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn values(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect()
    }

    /// 覆盖项必须真的改到 `rule()`，而且只改命中的 target/detail。
    #[test]
    fn a_lifecycle_override_replaces_only_the_entry_it_names() {
        let json = r#"{"rules":[
            {"target":"location","detail":"known","fresh":10,"stale":20,"hide":40},
            {"target":"tracker","fresh":5,"hide":9}
        ]}"#;
        assert_eq!(set_overrides(json).unwrap(), 2);
        let known = values(&[("role", "known")]);
        assert_eq!(rule("location", "known", &known).hide, Some(40.0));
        assert_eq!(rule("location", "historical", &known).hide, None);
        assert_eq!(rule("tracker", "", &known).hide, Some(9.0));
        // 清空后回到内置表。
        assert_eq!(set_overrides("{}").unwrap_err().contains("rules"), true);
        set_overrides(r#"{"rules":[]}"#).unwrap();
        assert!(rule("location", "known", &known).hide.is_none());
    }

    /// 坏的条目（缺 fresh、fresh > stale、负数）整条跳过，好的照常生效。
    #[test]
    fn malformed_override_entries_are_skipped_one_by_one() {
        let json = r#"{"rules":[
            {"target":"visual","fresh":40,"stale":10},
            {"target":"visual","fresh":-1},
            {"detail":"known","fresh":3},
            {"target":"search","fresh":12,"stale":30,"hide":60}
        ]}"#;
        assert_eq!(set_overrides(json).unwrap(), 1);
        let empty = values(&[]);
        assert_eq!(rule("search", "", &empty).hide, Some(60.0));
        assert_eq!(rule("visual", "", &empty).hide, None);
        set_overrides(r#"{"rules":[]}"#).unwrap();
    }

    #[test]
    fn boundaries_are_inclusive_at_the_lower_edge() {
        let rule = Rule::aged(20.0, 60.0);
        assert_eq!(rule.at(0.0), Freshness::Fresh);
        assert_eq!(rule.at(19.999), Freshness::Fresh);
        assert_eq!(rule.at(20.0), Freshness::Known);
        assert_eq!(rule.at(59.999), Freshness::Known);
        assert_eq!(rule.at(60.0), Freshness::Stale);
    }

    #[test]
    fn a_fading_rule_hides_at_its_limit_and_never_shows_a_stale_step_it_skipped() {
        let rule = Rule::fading(8.0, 15.0, 20.0);
        assert_eq!(rule.at(7.0), Freshness::Fresh);
        assert_eq!(rule.at(9.0), Freshness::Known);
        assert_eq!(rule.at(16.0), Freshness::Stale);
        assert_eq!(rule.at(20.0), Freshness::Hidden);
        assert!(!rule.at(25.0).visible());
    }

    #[test]
    fn identity_facts_never_expire() {
        let rule = Rule::NEVER;
        assert_eq!(rule.at(0.0), Freshness::Fresh);
        assert_eq!(rule.at(86_400.0), Freshness::Fresh);
        assert!(rule.at(86_400.0).visible());
    }

    #[test]
    fn direction_and_route_age_faster_than_a_confirmed_incident_place() {
        let direction = values(&[("role", "travel_direction")]);
        let incident = values(&[("role", "incident")]);
        assert_eq!(rule("location", "", &direction).at(21.0), Freshness::Hidden);
        assert_eq!(
            rule("location", "", &incident).at(86_400.0),
            Freshness::Fresh
        );
    }

    #[test]
    fn a_possible_sighting_ages_out_before_a_confirmed_one() {
        let possible = values(&[("role", "known")]);
        assert_eq!(
            rule("location", "possible", &possible).at(20.0),
            Freshness::Known
        );
        assert_eq!(
            rule("location", "possible", &possible).at(50.0),
            Freshness::Stale
        );
    }

    #[test]
    fn an_instant_movement_note_disappears_but_a_vehicle_description_does_not() {
        let action = values(&[("movementDetail", "沿街步行")]);
        let vehicle = values(&[("model", "Benefactor"), ("colorKey", "black")]);
        // 方案 V2 §D03：整条 mobility 不再随动作收起，瞬时动作交给组件级规则。
        assert_eq!(rule("mobility", "", &action).at(25.0), Freshness::Fresh);
        assert_eq!(rule("mobility", "", &vehicle).at(25.0), Freshness::Fresh);
        assert_eq!(rule("mobility", "", &vehicle).at(90.0), Freshness::Stale);
        assert_eq!(
            component_rule("mobility", "action", "", &action).at(25.0),
            Freshness::Hidden
        );
        assert_eq!(
            component_rule("mobility", "model", "", &vehicle).at(25.0),
            Freshness::Fresh
        );
    }

    #[test]
    fn unknown_targets_fall_back_to_never_hiding() {
        let empty = BTreeMap::new();
        assert_eq!(rule("mystery", "", &empty), Rule::NEVER);
        assert_eq!(rule("mystery", "", &empty).at(9_999.0), Freshness::Fresh);
    }

    #[test]
    fn an_unknown_deployment_stage_is_kept_rather_than_hidden() {
        assert_eq!(deployment_rule("plan").at(31.0), Freshness::Hidden);
        assert_eq!(deployment_rule("").at(31.0), Freshness::Known);
        assert_eq!(deployment_rule("on_scene").at(119.0), Freshness::Known);
    }

    #[test]
    fn a_possible_fact_carries_the_tentative_prefix_flag() {
        let marked = values(&[("certainty", "possible")]);
        assert!(view("threat", "", &marked, 100.0, 101.0).tentative);
        let plain = values(&[("certainty", "asserted")]);
        assert!(!view("threat", "", &plain, 100.0, 101.0).tentative);
    }

    #[test]
    fn ages_read_in_human_buckets() {
        // §07.3：0–4.999 刚刚；5–29.999 每 5 秒；30–59.999 每 10 秒；
        // 60–299.999 每 20 秒；300 以上整分钟；一小时以上整小时。
        assert_eq!(format_age(0.0), "刚刚");
        assert_eq!(format_age(4.9), "刚刚");
        assert_eq!(format_age(5.0), "5秒前");
        assert_eq!(format_age(29.9), "25秒前");
        assert_eq!(format_age(30.0), "30秒前");
        assert_eq!(format_age(59.9), "50秒前");
        assert_eq!(format_age(60.0), "1分钟前");
        assert_eq!(format_age(80.0), "1分20秒前");
        assert_eq!(format_age(299.0), "4分40秒前");
        assert_eq!(format_age(300.0), "5分钟前");
        assert_eq!(format_age(3_599.0), "59分钟前");
        assert_eq!(format_age(3_600.0), "1小时前");
        assert_eq!(format_age(-3.0), "刚刚");
    }
}
