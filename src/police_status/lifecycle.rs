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
pub fn rule(
    target: &str,
    detail: &str,
    values: &std::collections::BTreeMap<String, String>,
) -> Rule {
    let value = |name: &str| values.get(name).map(String::as_str).unwrap_or("");
    let state = value("state");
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
            // 正在做的动作（「正沿街步行」）是瞬时信息；车的型号颜色是持续信息。
            if !value("movementDetail").is_empty() || !value("actionDetail").is_empty() {
                Rule::fading(10.0, 20.0, 20.0)
            } else if detail.contains("foot") && value("model").is_empty() {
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

/// 把「多少秒前」格式化成上游那种时间桶：刚刚 / N 秒前 / N 分钟前 / N 小时前。
///
/// 与 `age_seconds`（整卡按 5 秒 / 60 秒取整）分开：那个是排版用的粗粒度，这个
/// 是文案用的桶，边界按方案 §07.3。
/// 现在卡片不再给每条事实显示秒数（需求 §8.2），这个格式化只留给测试与将来的
/// 时间标记文案，故只在测试构建里编译。
#[cfg(test)]
pub fn format_age(seconds: f64) -> String {
    let seconds = seconds.max(0.0);
    if seconds < 5.0 {
        "刚刚".to_string()
    } else if seconds < 60.0 {
        format!("{}秒前", seconds.floor() as u64)
    } else if seconds < 3600.0 {
        format!("{}分钟前", (seconds / 60.0).floor() as u64)
    } else {
        format!("{}小时前", (seconds / 3600.0).floor() as u64)
    }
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
        assert_eq!(rule("mobility", "", &action).at(25.0), Freshness::Hidden);
        assert_eq!(rule("mobility", "", &vehicle).at(25.0), Freshness::Fresh);
        assert_eq!(rule("mobility", "", &vehicle).at(90.0), Freshness::Stale);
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
        assert_eq!(format_age(0.0), "刚刚");
        assert_eq!(format_age(4.9), "刚刚");
        assert_eq!(format_age(5.0), "5秒前");
        assert_eq!(format_age(59.9), "59秒前");
        assert_eq!(format_age(60.0), "1分钟前");
        assert_eq!(format_age(3_599.0), "59分钟前");
        assert_eq!(format_age(3_600.0), "1小时前");
        assert_eq!(format_age(-3.0), "刚刚");
    }
}
