//! 事实的寿命：一条线索从「刚刚」走到「历史」再走到「收起」，各花多久。
//!
//! 上游把这件事写成每个字段几十个常量，散在 QML 的 `isFresh()` / `freshness()`
//! 里；本项目原来用一条 18 秒的整卡寿命加几个 `_STALE_AFTER`，结果两个方向都
//! 错：瞬时动作（嫌犯往哪走）留得太久，关键身份（叫什么、几个人）又会被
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

    /// 稳定的状态名（追踪与诊断用）：同一档在日志里始终是同一个词。
    pub fn name(self) -> &'static str {
        match self {
            Freshness::Fresh => "fresh",
            Freshness::Known => "known",
            Freshness::Stale => "stale",
            Freshness::Historical => "historical",
            Freshness::Hidden => "hidden",
        }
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
    /// 永不收起：身份、人数、案发地这类「一旦知道就一直成立」的事实。
    ///
    /// 方案 V2 §4.1 要求 `NEVER` 不能永远算「刚刚」——刚知道的那几秒是新鲜的，
    /// 之后一直停在「已知」，既不弱化也不消失。
    pub const NEVER: Rule = Rule {
        fresh: 5.0,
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

    /// 规则的可读标识（追踪用，L13）。
    ///
    /// 标识 = 档位 + 生效阈值：内置表里的同名档位和 `police_lifecycle.json`
    /// 覆盖出来的同档位，只要阈值一样就是同一条规则。配合事实 id（target /
    /// detail / subject）就足以在日志里定位「这条事实按哪条规则老化」。
    pub fn id(&self) -> String {
        let mut parts = vec![format!("fresh={}", self.fresh)];
        if let Some(stale) = self.stale {
            parts.push(format!("stale={stale}"));
        }
        if let Some(historical) = self.historical {
            parts.push(format!("historical={historical}"));
        }
        if let Some(hide) = self.hide {
            parts.push(format!("hide={hide}"));
        }
        let kind = match (self.stale, self.historical, self.hide) {
            (None, None, None) => "known_after",
            (Some(_), None, None) => "aged",
            (_, None, Some(_)) => "fading",
            (_, Some(_), _) => "aged",
        };
        format!("{kind}({})", parts.join(","))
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
    /// 组件选择器（方案 V3 §06.3）：`mobility.action`、`location.direction` 等。
    component: Option<String>,
    /// 动态状态选择器，例如 `visual` 的 `state`。
    state: Option<String>,
    /// 部署阶段选择器，例如 `deployment` 的 `stage`。
    stage: Option<String>,
    rule: Rule,
}

/// 进程级覆盖表。生产只有启动时写一次；测试里改成线程局部，否则并行的
/// 用例会把别的用例装好的规则当成默认表读到。
#[cfg(not(test))]
static OVERRIDES: std::sync::Mutex<Vec<Override>> = std::sync::Mutex::new(Vec::new());

#[cfg(not(test))]
fn read_overrides<R>(read: impl FnOnce(&[Override]) -> R) -> R {
    match OVERRIDES.lock() {
        Ok(guard) => read(&guard),
        // 锁中毒时沿用已装载的内容，绝不让渲染线程 panic。
        Err(poisoned) => read(&poisoned.into_inner()),
    }
}

#[cfg(not(test))]
fn write_overrides(next: Vec<Override>) {
    match OVERRIDES.lock() {
        Ok(mut guard) => *guard = next,
        Err(poisoned) => *poisoned.into_inner() = next,
    }
}

#[cfg(test)]
thread_local! {
    static OVERRIDES: std::cell::RefCell<Vec<Override>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
fn read_overrides<R>(read: impl FnOnce(&[Override]) -> R) -> R {
    OVERRIDES.with(|slot| read(&slot.borrow()))
}

#[cfg(test)]
fn write_overrides(next: Vec<Override>) {
    OVERRIDES.with(|slot| *slot.borrow_mut() = next);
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
    // `historical` 独立解析：不跟着 `stale` 走，缺省就是「没有这一档」。
    let historical = match entry.get("historical") {
        None | Some(serde_json::Value::Null) => None,
        Some(value) => {
            Some(finite_seconds(value).ok_or_else(|| "historical 不是非负有限数".to_string())?)
        }
    };
    if let Some(stale) = stale {
        if fresh > stale {
            return Err(format!("fresh {fresh} 大于 stale {stale}"));
        }
    }
    if let (Some(stale), Some(historical)) = (stale, historical) {
        if stale > historical {
            return Err(format!("stale {stale} 大于 historical {historical}"));
        }
    }
    if let Some(hide) = hide {
        let floor = historical.or(stale).unwrap_or(fresh);
        if floor > hide {
            return Err(format!("historical/stale/fresh {floor} 大于 hide {hide}"));
        }
    }
    Ok(Rule {
        fresh,
        stale,
        historical,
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
        // 方案 V3 §06.3：可选的 component / state / stage 选择器。
        let mut selector_bad = false;
        let mut selector = |name: &str| -> Option<String> {
            match entry.get(name) {
                None | Some(serde_json::Value::Null) => None,
                Some(serde_json::Value::String(text)) if !text.is_empty() => Some(text.clone()),
                Some(_) => {
                    selector_bad = true;
                    None
                }
            }
        };
        let component = selector("component");
        let state = selector("state");
        let stage = selector("stage");
        if selector_bad {
            eprintln!(
                "police_lifecycle.json 第 {index} 条的 component/state/stage 不是非空字符串，跳过"
            );
            continue;
        }
        if loaded.iter().any(|existing: &Override| {
            existing.target == target
                && existing.detail == detail
                && existing.component == component
                && existing.state == state
                && existing.stage == stage
        }) {
            eprintln!(
                "police_lifecycle.json 第 {index} 条与前面的 {target}/{} 重复，保留前一条",
                detail.as_deref().unwrap_or("*")
            );
            continue;
        }
        match checked_rule(entry) {
            Ok(rule) => loaded.push(Override {
                target,
                detail,
                component,
                state,
                stage,
                rule,
            }),
            Err(reason) => eprintln!("police_lifecycle.json 第 {index} 条无效（{reason}），跳过"),
        }
    }
    let count = loaded.len();
    write_overrides(loaded);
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

/// 覆盖表查找（方案 V3 §06.3）。
///
/// 优先级：选择器越具体越优先——`target+detail+component+state/stage` 高于
/// 仅组件/子类型，高于 `target+detail`，高于只有 `target`。同一级重复的
/// 条目在装载时就告警并保留第一条，所以这里取最大的特异度即可，顺序不依赖
/// 数组下标。
fn override_rule(
    target: &str,
    detail: &str,
    component: Option<&str>,
    values: &std::collections::BTreeMap<String, String>,
) -> Option<Rule> {
    let value = |name: &str| values.get(name).map(String::as_str).unwrap_or("");
    read_overrides(|entries| {
        entries
            .iter()
            .filter(|entry| {
                entry.target == target
                    && entry
                        .detail
                        .as_deref()
                        .map(|want| want == detail)
                        .unwrap_or(true)
                    && entry
                        .component
                        .as_deref()
                        .map(|want| Some(want) == component)
                        .unwrap_or(true)
                    && entry
                        .state
                        .as_deref()
                        .map(|want| want == value("state"))
                        .unwrap_or(true)
                    && entry
                        .stage
                        .as_deref()
                        .map(|want| want == value("stage"))
                        .unwrap_or(true)
            })
            .max_by_key(|entry| {
                usize::from(entry.detail.is_some())
                    + usize::from(entry.component.is_some())
                    + usize::from(entry.state.is_some())
                    + usize::from(entry.stage.is_some())
            })
            .map(|entry| entry.rule)
    })
}

pub fn rule(
    target: &str,
    detail: &str,
    values: &std::collections::BTreeMap<String, String>,
) -> Rule {
    let value = |name: &str| values.get(name).map(String::as_str).unwrap_or("");
    let state = value("state");
    if let Some(rule) = override_rule(target, detail, None, values) {
        return rule;
    }
    match target {
        // 通缉阶段的总体状态：追捕中一直在动，失去目视是「最近的旧闻」。
        "wantedPhase" => match state {
            "pursuit" => Rule::aged(30.0, 60.0),
            "visual_lost" => Rule::aged(15.0, 30.0),
            "responding" => Rule::aged(30.0, 60.0),
            "reported" => Rule::aged(30.0, 60.0),
            // heat 是「区域警戒」，属于布置层面的持续信息，但也要按 §4.2 老化。
            "heat" => Rule::aged(60.0, 120.0),
            _ => Rule::NEVER,
        },
        "visual" => match state {
            // §4.2：目视 15/30、重新看到 5/30、失去目视 30/60、通报/疑似 15/30。
            "regained" => Rule::aged(5.0, 30.0),
            "lost" => Rule::aged(30.0, 60.0),
            "reported" | "suspected" => Rule::aged(15.0, 30.0),
            _ => Rule::aged(15.0, 30.0),
        },
        "search" => match state {
            "active" => Rule::aged(30.0, 90.0),
            "ordered" => Rule::aged(30.0, 60.0),
            "requested" => Rule::fading(15.0, 30.0, 30.0),
            "standdown" => Rule::fading(5.0, 10.0, 30.0),
            _ => Rule::NEVER,
        },
        "location" => location_rule(detail, values),
        "mobility" => {
            // 方案 V4 §5.3 D-04：车型、颜色、移动方式一律 30/60。
            // 旧代码用 `detail.contains("foot")` 判断徒步，但归一后的键在
            // `mode`（composer 的 `mode_word` 认 foot/on_foot），那个分支常年
            // 不命中，徒步的移动方式因此永远不历史化。现在不再按细节猜：
            // 移动方式也是移动事实的一部分，过期后统一写「最后已知移动方式」。
            Rule::aged(30.0, 60.0)
        }
        "appearance" => {
            // 方案 V4 §5.3 D-02：基础身份与外貌是持续线索，只影响可选提示，
            // 不因为时间过去就收起来（旧规则是 120/240）。
            Rule::known_after(5.0)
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
            "lost" => Rule {
                fresh: 15.0,
                stale: Some(30.0),
                historical: None,
                hide: Some(120.0),
            },
            "restored" => Rule {
                fresh: 15.0,
                stale: Some(30.0),
                historical: None,
                hide: Some(180.0),
            },
            "active" => Rule {
                fresh: 60.0,
                stale: Some(120.0),
                historical: None,
                hide: Some(300.0),
            },
            _ => Rule::aged(15.0, 30.0),
        },
        // 重大事件提醒只活几秒，由渲染层的一次性动画接管，这里只是兜底。
        "majorEvent" => Rule::fading(6.5, 20.0, 30.0),
        _ => Rule::NEVER,
    }
}

fn location_rule(detail: &str, values: &std::collections::BTreeMap<String, String>) -> Rule {
    let role = values.get("role").map(String::as_str).unwrap_or("");
    // D-01: destination has an explicit 15/45/45 lifetime even when the
    // arrival is still only possible; it must hide at 45 s. Check its slot
    // before the generic "possible" shortcut.
    let slot = super::keys::location_slot(role);
    if slot == Some("destination") {
        return Rule::fading(15.0, 45.0, 45.0);
    }
    // 「可能在某处」比「确认在某处」脆得多。
    if detail.contains("possible") || role == "possible" {
        return Rule::aged(15.0, 45.0);
    }
    // 方案 V2 §4.3：按归一后的槽位匹配，不再拿上游原始 role 字符串逐个比对。
    match slot {
        // 方向/路线是瞬时的：说「往北走」只在那一刻有意义。
        Some("travel_direction") => Rule::fading(8.0, 15.0, 20.0),
        Some("travel_route") => Rule::aged(15.0, 30.0),
        Some("possible") => Rule::aged(15.0, 45.0),
        // 案发地与「最后已知位置」一旦成立就是身份级信息。
        Some("incident") | Some("historical") => Rule::known_after(5.0),
        Some("search_area") => Rule::aged(30.0, 90.0),
        Some("deployment") => Rule::aged(20.0, 45.0),
        Some("roadblock") | Some("road_closure") => Rule::aged(60.0, 120.0),
        Some("destination") => Rule::fading(15.0, 45.0, 45.0),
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
    // 方案 V3 §D05：组件规则和事实规则走同一条覆盖表，不能各走一套。
    if let Some(rule) = override_rule(target, detail, Some(component), values) {
        return rule;
    }
    match (target, component) {
        ("mobility", "action") => Rule::fading(10.0, 20.0, 20.0),
        // 载具的其余组件跟随事实级规则（其中含徒步等特殊分支）。
        ("mobility", _) => rule(target, detail, values),
        ("clothing", _) => rule(target, detail, values),
        ("location", "direction") => Rule::fading(8.0, 15.0, 20.0),
        ("location", "place") => location_rule(detail, values),
        _ => rule(target, detail, values),
    }
}

fn deployment_rule(stage: &str) -> Rule {
    // 方案 V2 §4.2 的部署阶段表；同一行只有同阶段、同来源、同时间桶才合并。
    match stage {
        "requested" | "plan" => Rule::fading(15.0, 30.0, 30.0),
        // 命令不等于执行：更早历史化并最终从卡面收起。
        "ordered" | "authorized" => Rule {
            fresh: 20.0,
            stale: Some(45.0),
            historical: None,
            hide: Some(180.0),
        },
        // 「在途 / 已派 / 正在抵达」是过程信息，历史化后 180 秒收起。
        "dispatched" | "en_route" | "arriving" | "deploying" => Rule {
            fresh: 30.0,
            stale: Some(60.0),
            historical: None,
            hide: Some(180.0),
        },
        // 「已到场 / 已布好」是支援的终点，仍会老化，300 秒后从卡面收起。
        "on_scene" | "arrived" | "deployed" | "set" | "reported" => Rule {
            fresh: 60.0,
            stale: Some(120.0),
            historical: None,
            hide: Some(300.0),
        },
        "withdrawing" | "returning" => Rule::aged(15.0, 30.0),
        "withdrawn" => Rule::fading(5.0, 10.0, 10.0),
        "unavailable" => Rule::fading(15.0, 30.0, 30.0),
        "standdown" => Rule::aged(30.0, 90.0),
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

/// 时间列必须预留的宽度（以正文字号的 em 计）。
///
/// 时间列的文字是「刚刚」「N秒前」「N分M秒前」「N分钟前」「N小时前」这类桶
/// 文字，宽度随桶变化。渲染端按**常量**预留这一列（不随当前文字变），否则
/// 每次跳桶都会让整行宽度抖一下。这个常量必须覆盖所有可能出现的桶文字里最宽
/// 的那一个：`age_text_em` 估算最宽约 4.65 em（「1分20秒前」），5 em 留一点余量。
#[allow(dead_code)] // 只有 Windows 渲染端会调，测试里也用
pub const AGE_COLUMN_EM: f64 = 5.0;

/// 桶文字的宽度估算（em）：全角算 1.0，数字与拉丁字母算 0.55，空格算 0.3。
///
/// 这是给「预留宽度」用的估算，不是排版测量：预留只要保证不裁字，真实排版
/// 仍由渲染端按字体测量。
#[allow(dead_code)] // 只有 Windows 渲染端会调，测试里也用
pub fn age_text_em(text: &str) -> f64 {
    text.chars()
        .map(|character| match character {
            ' ' => 0.3,
            character if (character as u32) < 0x80 => 0.55,
            _ => 1.0,
        })
        .sum()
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

/// 下一次时间桶会变的音频时刻（方案 V4 §04.4）。
///
/// 时间列的文字按 `format_age` 分桶：不足 5 秒是「刚刚」，之后按 5/10/20/60/
/// 3600 秒一档。这里算的就是"下一档在什么时候开始"，让调度端知道该在哪个
/// 时刻之前把画面重画一次。
///
/// 返回的是与 `reference_at` 同一个音频时钟上的绝对时刻。
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub fn next_bucket_change(reference_at: f64, now: f64) -> Option<f64> {
    if !reference_at.is_finite() || !now.is_finite() {
        return None;
    }
    let elapsed = (now - reference_at).max(0.0);
    let step = if elapsed < 30.0 {
        // 0–5 秒与 5–30 秒都是 5 秒一档（`format_age` 的口径）。
        5.0
    } else if elapsed < 60.0 {
        10.0
    } else if elapsed < 300.0 {
        20.0
    } else if elapsed < 3600.0 {
        60.0
    } else {
        3600.0
    };
    let next = (elapsed / step).floor() * step + step;
    Some(reference_at + next)
}

/// 按给定的有效期规则，算"下一次状态会变的音频时刻"。
///
/// 阈值从事实被观察到那一刻起算（和 `view` 同一口径）。返回 None 表示这条
/// 事实不会再变（永不收起）。
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub fn next_change_from_rule(rule: &Rule, observed_at: f64, now: f64) -> Option<f64> {
    if !observed_at.is_finite() || !now.is_finite() {
        return None;
    }
    [Some(rule.fresh), rule.stale, rule.historical, rule.hide]
        .into_iter()
        .flatten()
        .map(|threshold| observed_at + threshold)
        .filter(|at| *at > now)
        .min_by(|left, right| left.total_cmp(right))
}

/// 下一次可见变化的最早音频时刻（事实级规则）。
///
/// 方案 V4 §04.4：卡面上的文字会因为事实老化而改写（"最后已知…"），也会因为
/// 到点而整条隐藏；这两种变化都要让渲染端知道什么时候该重画。
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub fn next_lifecycle_change(
    target: &str,
    detail: &str,
    values: &std::collections::BTreeMap<String, String>,
    observed_at: f64,
    now: f64,
) -> Option<f64> {
    next_change_from_rule(&rule(target, detail, values), observed_at, now)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// 覆盖表是进程级全局状态，这些用例必须串行跑，否则互相清表。
    fn override_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        match LOCK.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn values(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect()
    }

    /// 覆盖项必须真的改到 `rule()`，而且只改命中的 target/detail。
    #[test]
    fn a_lifecycle_override_replaces_only_the_entry_it_names() {
        let _guard = override_lock();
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
        let _guard = override_lock();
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

    /// 方案 V2 §4.3：更细的选择器优先，通配的 target 覆盖不能遮住 target+detail。
    #[test]
    fn a_target_only_override_does_not_shadow_a_narrower_one() {
        let _guard = override_lock();
        let json = r#"{"rules":[
            {"target":"location","fresh":99,"stale":100,"hide":101},
            {"target":"location","detail":"known","fresh":3,"stale":6,"hide":9}
        ]}"#;
        assert_eq!(set_overrides(json).unwrap(), 2);
        let known = values(&[("role", "known")]);
        assert_eq!(rule("location", "known", &known).hide, Some(9.0));
        assert_eq!(rule("location", "possible", &known).hide, Some(101.0));
        set_overrides(r#"{"rules":[]}"#).unwrap();
    }

    /// 方案 V2 §4.3：`historical` 独立解析，不再跟着 `stale` 一起写。
    #[test]
    fn historical_is_parsed_on_its_own_and_must_follow_stale() {
        let _guard = override_lock();
        let json = r#"{"rules":[
            {"target":"visual","fresh":10,"stale":20,"historical":30,"hide":40},
            {"target":"threat","fresh":10,"stale":20,"historical":15}
        ]}"#;
        assert_eq!(set_overrides(json).unwrap(), 1);
        let empty = values(&[]);
        let visual = rule("visual", "", &empty);
        assert_eq!(visual.historical, Some(30.0));
        assert_eq!(visual.at(25.0), Freshness::Stale);
        assert_eq!(visual.at(35.0), Freshness::Historical);
        // stale > historical 的那条整条跳过，回落到内置表。
        let confirmed = values(&[("certainty", "confirmed")]);
        assert_eq!(rule("threat", "", &confirmed).historical, None);
        set_overrides(r#"{"rules":[]}"#).unwrap();
    }

    /// 同等特异性的重复条目保留第一条，不依赖数组顺序漂移。
    #[test]
    fn a_duplicate_override_keeps_the_first_one() {
        let _guard = override_lock();
        let json = r#"{"rules":[
            {"target":"tracker","fresh":1,"hide":2},
            {"target":"tracker","fresh":3,"hide":4}
        ]}"#;
        assert_eq!(set_overrides(json).unwrap(), 1);
        assert_eq!(rule("tracker", "", &values(&[])).hide, Some(2.0));
        set_overrides(r#"{"rules":[]}"#).unwrap();
    }

    /// 方案 V3 §D05：组件选择器比 target 通配更细，组件规则真的生效。
    #[test]
    fn a_component_override_beats_the_target_wide_rule() {
        let _guard = override_lock();
        let json = r#"{"rules":[
            {"target":"mobility","fresh":90,"stale":120,"hide":150},
            {"target":"mobility","component":"action","fresh":1,"stale":2,"hide":3}
        ]}"#;
        assert_eq!(set_overrides(json).unwrap(), 2);
        let empty = values(&[]);
        // 组件级规则更细：瞬时动作按 3 秒收起。
        assert_eq!(
            component_rule("mobility", "action", "", &empty).hide,
            Some(3.0)
        );
        // 其它组件跟随 target 级规则。
        assert_eq!(
            component_rule("mobility", "model", "", &empty).hide,
            Some(150.0)
        );
        // 事实级规则仍然只吃 target 级覆盖：组件选择器不该改整条事实。
        assert_eq!(rule("mobility", "", &empty).hide, Some(150.0));
        set_overrides(r#"{"rules":[]}"#).unwrap();
    }

    /// 方案 V3 §06.3：`stage` 选择器只命中自己的阶段。
    #[test]
    fn a_stage_selector_only_matches_its_own_stage() {
        let _guard = override_lock();
        let json = r#"{"rules":[
            {"target":"deployment","stage":"on_scene","fresh":5,"stale":6,"hide":7}
        ]}"#;
        assert_eq!(set_overrides(json).unwrap(), 1);
        let on_scene = values(&[("stage", "on_scene")]);
        let dispatched = values(&[("stage", "dispatched")]);
        assert_eq!(rule("deployment", "", &on_scene).hide, Some(7.0));
        assert_eq!(
            rule("deployment", "", &dispatched).hide,
            Some(180.0),
            "another stage keeps the built-in rule (dispatched 30/60/180)"
        );
        set_overrides(r#"{"rules":[]}"#).unwrap();
    }

    /// 方案 V3 §06.3：选择器不是非空字符串就整条跳过，不影响其它条目。
    #[test]
    fn a_broken_selector_skips_only_its_own_entry() {
        let _guard = override_lock();
        let json = r#"{"rules":[
            {"target":"mobility","component":7,"fresh":1,"hide":2},
            {"target":"tracker","fresh":3,"hide":4}
        ]}"#;
        assert_eq!(set_overrides(json).unwrap(), 1);
        assert_eq!(rule("tracker", "", &values(&[])).hide, Some(4.0));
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
        // 方案 V2 §4.1：身份事实只在刚获得时短暂新鲜，之后一直「已知」。
        assert_eq!(rule.at(4.999), Freshness::Fresh);
        assert_eq!(rule.at(86_400.0), Freshness::Known);
        assert!(rule.at(86_400.0).visible());
    }

    #[test]
    fn direction_and_route_age_faster_than_a_confirmed_incident_place() {
        let direction = values(&[("role", "travel_direction")]);
        let incident = values(&[("role", "incident")]);
        assert_eq!(rule("location", "", &direction).at(21.0), Freshness::Hidden);
        assert_eq!(
            rule("location", "", &incident).at(86_400.0),
            Freshness::Known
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

    /// 方案 V2 §4.2 的默认表：几处最容易写错的档位各抽一条。
    #[test]
    fn the_default_rules_follow_the_published_table() {
        assert_eq!(
            rule("search", "", &values(&[("state", "active")])).at(40.0),
            Freshness::Known
        );
        assert_eq!(
            rule("search", "", &values(&[("state", "standdown")])).at(31.0),
            Freshness::Hidden
        );
        assert_eq!(
            rule("visual", "", &values(&[("state", "regained")])).at(6.0),
            Freshness::Known
        );
        assert_eq!(
            rule("wantedPhase", "", &values(&[("state", "heat")])).at(121.0),
            Freshness::Stale
        );
        assert_eq!(deployment_rule("withdrawn").at(11.0), Freshness::Hidden);
        assert_eq!(deployment_rule("ordered").at(21.0), Freshness::Known);
        assert_eq!(deployment_rule("set").at(119.0), Freshness::Known);
    }

    #[test]
    fn a_possible_destination_still_hides_after_45_seconds() {
        let possible = values(&[("role", "destination")]);
        assert_eq!(
            rule("location", "destination", &possible).at(44.0),
            Freshness::Known
        );
        assert_eq!(
            rule("location", "destination", &possible).at(45.0),
            Freshness::Hidden
        );
    }

    #[test]
    fn unknown_targets_fall_back_to_never_hiding() {
        let empty = BTreeMap::new();
        assert_eq!(rule("mystery", "", &empty), Rule::NEVER);
        assert_eq!(rule("mystery", "", &empty).at(9_999.0), Freshness::Known);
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

    #[test]
    fn every_bucket_text_fits_the_reserved_time_column() {
        // 时间列按常量预留宽度（不随当前文字变，否则每次跳桶都抖一下）。
        // 这个常量必须覆盖所有可能出现的桶文字：留窄了，「1分20秒前」这类
        // 最宽的文字会被裁掉。
        let mut widest = (0.0_f64, String::new());
        for step in 0..=4 * 60 * 60 * 2 {
            let seconds = f64::from(step) / 2.0;
            let text = format_age(seconds);
            let width = age_text_em(&text);
            if width > widest.0 {
                widest = (width, text);
            }
        }
        assert!(
            widest.0 <= AGE_COLUMN_EM,
            "the widest bucket text {:?} needs {:.2} em, more than the reserved {:.2}",
            widest.1,
            widest.0,
            AGE_COLUMN_EM
        );
    }

    #[test]
    fn the_next_bucket_lands_on_the_bucket_edge() {
        // §04.4：下一次时间桶变化就在下一档的边界上。
        assert_eq!(next_bucket_change(100.0, 100.0), Some(105.0));
        assert_eq!(next_bucket_change(100.0, 104.9), Some(105.0));
        assert_eq!(next_bucket_change(100.0, 105.0), Some(110.0));
        assert_eq!(next_bucket_change(100.0, 129.5), Some(130.0));
        assert_eq!(next_bucket_change(100.0, 130.0), Some(140.0));
        assert_eq!(next_bucket_change(100.0, 159.9), Some(160.0));
        assert_eq!(next_bucket_change(100.0, 160.0), Some(180.0));
        assert_eq!(next_bucket_change(100.0, 399.9), Some(400.0));
        assert_eq!(next_bucket_change(100.0, 400.0), Some(460.0));
        assert_eq!(next_bucket_change(100.0, 3_699.9), Some(3_700.0));
    }

    #[test]
    fn a_bucket_change_is_never_in_the_past() {
        assert_eq!(next_bucket_change(100.0, 90.0), Some(105.0));
        assert_eq!(next_bucket_change(f64::NAN, 10.0), None);
    }

    #[test]
    fn the_next_lifecycle_change_is_the_next_threshold() {
        // visual.lost：30 秒新鲜、60 秒变旧（§4.2）。
        let lost = values(&[("state", "lost")]);
        let rule = rule("visual", "", &lost);
        assert_eq!(next_change_from_rule(&rule, 100.0, 100.0), Some(130.0));
        assert_eq!(next_change_from_rule(&rule, 100.0, 120.0), Some(130.0));
        assert_eq!(next_change_from_rule(&rule, 100.0, 140.0), Some(160.0));
        // 全部阈值都过了就没有下一次变化。
        assert_eq!(next_change_from_rule(&rule, 100.0, 1_000.0), None);
        // 事实级入口和规则级入口给的是同一个答案。
        assert_eq!(
            next_lifecycle_change("visual", "", &lost, 100.0, 140.0),
            Some(160.0)
        );
    }
}
