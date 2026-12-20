//! 警情过期体系：事实按音频播放时钟老化，整轮警情在长时间静默后清空。
//!
//! 上游 2.2.6.1 把这套东西加在 Python 状态层（`police_metadata.py` 的
//! `PoliceState.expire` / `_expire_details` / `_activity_facts`，以及
//! `police_ui_metadata.py` 的 `expire_person_facts`），QML 渲染一行没动。
//! 本项目照着搬，落在事实仓库这一层：
//!
//! * **时钟是音频播放时钟**（`audio_now`），不是墙钟。暂停、切源、RESET/GAP
//!   照旧由 `Status::forget` 清空，这里只管「时间过去」这一件事。
//! * 位置 120 秒、载具与移动方式 180 秒、外貌与衣着 300 秒，各自有各的粒度：
//!   位置整条一起过期；载具按组件（型号 / 类别 / 颜色 / 修饰 / 年代 / 移动细节）；
//!   人物按人、按单条外貌属性、按衣着部件。
//! * 过期**从事实仓库里移除**，不是在渲染时藏起来。上游快照（`build_with`）
//!   与卡片链路（`display_card`）读的是同一份事实，两条链路的语义才一致。
//! * 过期不算新的目视：通缉样式会退回「特征未知」，但样式时钟不前移，
//!   所以卡片不会被「过期」这件事唤醒（上游 `_expire_details` 末尾的
//!   `_refresh_wanted_style(stamp)` / `_refresh_action(stamp)` 用的是样式自己的
//!   旧时钟）。
//!
//! 上游的「活动事实」= 状态字典去掉 `lastReport` / `_uiFactMeta` /
//! `_clearedFacts`。本项目的活动事实就是 `Intelligence.fields` 本身：诊断用的
//! 字段（`intelligence_update`、`wanted_style`、目视时间等）都不在里面，
//! 所以「活动事实真的变了」在本项目等价于「这条报告真的写进了事实」。

use std::collections::{BTreeMap, BTreeSet};

use super::keys;
use super::{FieldKey, KnownField};

/// 上游 `PURSUIT_IDLE_SEC`：整轮警情在播放时钟上连续 120 秒没有有效更新，
/// 就把本轮警情与识别历史一起清空。
pub(super) const PURSUIT_IDLE_SEC: f64 = 120.0;
/// 上游 `LOCATION_TTL_SEC`：位置类事实 120 秒后过期。
pub(super) const LOCATION_TTL_SEC: f64 = 120.0;
/// 上游 `MOBILITY_TTL_SEC`：载具与移动方式 180 秒后过期（按组件粒度）。
pub(super) const MOBILITY_TTL_SEC: f64 = 180.0;
/// 上游 `PERSON_TTL_SEC`：人物、外貌与衣着 300 秒后过期（按人 / 属性 / 部件）。
pub(super) const PERSON_TTL_SEC: f64 = 300.0;

/// 载具的组件（上游 `_describe_mobility` 的那一组）。
///
/// 上游的键名是 `model` / `vehicleClass` / `colorKey` / `modifier` / `era` /
/// `movementDetail`；本项目的组件名是 `color` 与 `action`（颜色与移动细节）。
/// 时钟按 `keys::component_clock` 的别名表读，两种拼法都认。
const MOBILITY_COMPONENTS: [&str; 6] = [
    "model",
    "vehicleClass",
    "color",
    "modifier",
    "era",
    "action",
];

/// 读一条 `…UpdatedAt` 时钟；没有或读不懂就退回 `fallback`。
fn stamp(values: &BTreeMap<String, String>, name: &str, fallback: f64) -> f64 {
    values
        .get(name)
        .and_then(|text| text.trim().parse::<f64>().ok())
        .filter(|time| time.is_finite())
        .unwrap_or(fallback)
}

/// 一次老化之后的变化。
pub(super) struct Pruned {
    /// 事实仓库变了（有条事实被删掉或改写）——卡面缓存要失效。
    pub facts: bool,
    /// 人物类或载具类的事实变了——通缉样式要重算。
    ///
    /// 上游 `_expire_details` 的 `changed`：位置不参与特征判断，所以过期一个
    /// 位置并不会把「已知特征」退回「未知特征」。
    pub traits: bool,
}

/// 按播放时钟把过期事实从事实仓库里移除。
pub(super) fn prune(fields: &mut BTreeMap<FieldKey, KnownField>, now: f64) -> Pruned {
    let before = fields.len();
    prune_locations(fields, now);
    let mut traits = prune_mobility(fields, now);
    traits |= prune_people(fields, now);
    traits |= prune_suspects(fields, now);
    Pruned {
        facts: fields.len() != before || traits,
        traits,
    }
}

/// 上游 `_expire_details` 的位置部分：`location` / `displayLocation` /
/// `knownLocation` / `deploymentLocation` / `destination` 统一 120 秒。
///
/// 上游那五个是同一份位置事实的五个投影；本项目把投影收进一条 `location`
/// 事实（槽位写在 `detail` 里），所以按目标整体过期即可。
fn prune_locations(fields: &mut BTreeMap<FieldKey, KnownField>, now: f64) {
    fields.retain(|key, field| {
        key.target != "location" || (now - field.observed_at) < LOCATION_TTL_SEC
    });
}

/// 上游 `_expire_details` 的载具部分：180 秒，按组件粒度。
///
/// * `modeUpdatedAt` 到期 → 整条载具消失（换车了，旧车不再描述现在）。
/// * 移动方式还在 → 只让到期的那几个组件消失，型号 / 类别 / 颜色 / 修饰 /
///   年代 / 移动细节各走各的时钟。
/// * 组件掉光之后行时钟重算：上游 `_describe_mobility` 的「行时钟 = 仍然可见的
///   最旧组件」，补报型号不能把旧涂装装成新确认。
fn prune_mobility(fields: &mut BTreeMap<FieldKey, KnownField>, now: f64) -> bool {
    let cutoff = now - MOBILITY_TTL_SEC;
    let mut changed = false;
    let mut drop: Vec<FieldKey> = Vec::new();
    for (key, field) in fields.iter_mut() {
        if key.target != "mobility" {
            continue;
        }
        let mode = stamp(&field.values, "modeUpdatedAt", field.observed_at);
        if mode <= cutoff {
            drop.push(key.clone());
            changed = true;
            continue;
        }
        let mut touched = false;
        for component in MOBILITY_COMPONENTS {
            if !keys::component_present("mobility", &field.values, component) {
                continue;
            }
            // 上游 `vehicle.get(field + 'UpdatedAt', now)`：没有时钟就当它是
            // 此刻才写的，也就是还没过期。
            let clock = keys::component_clock("mobility", &field.values, component, now);
            if clock > cutoff {
                continue;
            }
            for name in keys::component_value_keys("mobility", component) {
                field.values.remove(*name);
            }
            for name in component_aliases(component) {
                field.values.remove(*name);
            }
            field.values.remove(&keys::component_clock_key(component));
            touched = true;
        }
        if touched {
            changed = true;
            // 行时钟 = 仍然可见的最旧组件（上游 `_describe_mobility`）。
            field.observed_at = super::mobility_clock(&field.values, mode);
        }
    }
    for key in drop {
        fields.remove(&key);
    }
    changed
}

/// 组件掉期时一起清掉的别名键：英文原名与旧写法的时钟。
///
/// 上游 `_expire_details` 删的是 `field` / `field + 'En'` / `field + 'Key'` /
/// `field + 'UpdatedAt'`；本项目的组件值键由 `keys::component_value_keys`
/// 给出，英文原名与旧时钟别名在这里补齐，免得旧值换个拼法留下来。
fn component_aliases(component: &str) -> &'static [&'static str] {
    match component {
        "model" => &["modelEn", "modelKeyUpdatedAt", "modelEnUpdatedAt"],
        "vehicleClass" => &[
            "vehicleClassEn",
            "vehicleClassKeyUpdatedAt",
            "vehicleClassEnUpdatedAt",
        ],
        "color" => &[
            "colorEn",
            "colorKeyUpdatedAt",
            "colorLabelUpdatedAt",
            "colorEnUpdatedAt",
        ],
        "modifier" => &["modifierEn", "modifierUpdatedAt"],
        "era" => &["eraEn", "eraUpdatedAt"],
        "action" => &[
            "movementDetailEn",
            "movementDetailUpdatedAt",
            "actionDescriptionUpdatedAt",
            "movementUpdatedAt",
        ],
        _ => &[],
    }
}

/// 上游 `expire_person_facts`：人物、外貌属性与衣着部件各自 300 秒。
///
/// 本项目一个人散在多条事实里：基础描述与身份一条、每条外貌属性一条、
/// 每件衣着一条。所以粒度这样对齐：
///
/// * 「人」的时钟 = 该主体所有外貌事实里最新的一条；到期 → 这个人整条消失。
/// * 单条外貌属性（`detail` 非空）按它自己那条事实的时钟到期。
/// * 基础描述 / 标记 / 身份各记各的时钟（`baseDescriptionUpdatedAt` /
///   `markingUpdatedAt` / `identityUpdatedAt`），到期只掉那一维，其余留着。
/// * 衣着按部件：部件行时钟（款式与颜色里更旧的那个）到期 → 款式也到期就整件
///   消失，否则只掉颜色、款式留下。
fn prune_people(fields: &mut BTreeMap<FieldKey, KnownField>, now: f64) -> bool {
    let cutoff = now - PERSON_TTL_SEC;
    let mut changed = false;
    let mut drop: Vec<FieldKey> = Vec::new();

    // 1) 每个人的时钟：上游 `person['updatedAt']` 是这个人最后一次被更新的时刻。
    let mut person_clock: BTreeMap<String, f64> = BTreeMap::new();
    for (key, field) in fields.iter() {
        if key.target != "appearance" {
            continue;
        }
        let slot = person_clock
            .entry(key.subject.clone())
            .or_insert(f64::NEG_INFINITY);
        *slot = slot.max(field.observed_at);
    }

    // 2) 逐人处理。
    let subjects: BTreeSet<String> = person_clock.keys().cloned().collect();
    for subject in subjects {
        let clock = person_clock[&subject];
        if clock <= cutoff {
            // 上游：人整条过期 → 这个人的所有描述与衣着一起走。
            drop.extend(
                fields
                    .keys()
                    .filter(|key| key.target == "appearance" && key.subject == subject)
                    .cloned(),
            );
            changed = true;
            continue;
        }
        let owned: Vec<FieldKey> = fields
            .keys()
            .filter(|key| key.target == "appearance" && key.subject == subject)
            .cloned()
            .collect();
        for key in owned {
            let Some(field) = fields.get_mut(&key) else {
                continue;
            };
            if !key.detail.is_empty() {
                // 单条外貌属性：这条事实的时钟就是这条属性的时钟。
                if field.observed_at <= cutoff {
                    drop.push(key);
                    changed = true;
                }
                continue;
            }
            let mut touched = false;
            // 基础描述。
            if !field.value("description").is_empty() {
                let at = stamp(&field.values, "baseDescriptionUpdatedAt", field.observed_at);
                if at <= cutoff {
                    field.values.remove("description");
                    field.values.remove("descriptionEn");
                    touched = true;
                }
            }
            // 标记。
            if !field.value("marking").is_empty() || !field.value("dyeMarked").is_empty() {
                let at = stamp(&field.values, "markingUpdatedAt", field.observed_at);
                if at <= cutoff {
                    field.values.remove("marking");
                    field.values.remove("markingEn");
                    field.values.remove("dyeMarked");
                    touched = true;
                }
            }
            // 身份：名字、已确认、候选、「已知」这一徽标。
            if has_identity(field) {
                let at = stamp(&field.values, "identityUpdatedAt", field.observed_at);
                if at <= cutoff {
                    for name in [
                        "identityConfirmed",
                        "identityCandidate",
                        "known",
                        "name",
                        "nameEn",
                    ] {
                        field.values.remove(name);
                    }
                    touched = true;
                }
            }
            if touched {
                changed = true;
                // 掉空之后这条事实就没有可显示的内容了：上游那里人的描述会被
                // 重新算成空串，本项目直接把这行事实收掉。
                if keys::has_renderable_payload("appearance", &key.detail, &field.values)
                    == Some(false)
                {
                    drop.push(key);
                }
            }
        }
    }

    // 3) 衣着：按部件过期。
    let garments: Vec<FieldKey> = fields
        .keys()
        .filter(|key| key.target == "clothing")
        .cloned()
        .collect();
    for key in garments {
        let Some(field) = fields.get_mut(&key) else {
            continue;
        };
        if field.observed_at > cutoff {
            continue;
        }
        // 上游 `part.get('typeUpdatedAt', part['updatedAt'])`：款式也到期就整件
        // 消失，否则说明款式刚被重新确认过，只掉颜色。
        let type_at = stamp(&field.values, "typeUpdatedAt", field.observed_at);
        if type_at <= cutoff {
            drop.push(key);
            changed = true;
            continue;
        }
        for name in [
            "colorKey",
            "colorLabel",
            "colorEn",
            "colorLabelEn",
            "colorUpdatedAt",
            "colorKeyUpdatedAt",
            "colorLabelUpdatedAt",
        ] {
            field.values.remove(name);
        }
        // 上游 `part.update(description=part.get('type',''), updatedAt=part['typeUpdatedAt'])`。
        let kind = field.value("type").to_owned();
        field.values.insert("description".into(), kind);
        field.values.remove("descriptionUpdatedAt");
        field.observed_at = type_at;
        changed = true;
    }

    for key in drop {
        fields.remove(&key);
    }
    changed
}

/// 这条事实里有没有身份信息（名字 / 已确认 / 候选 / 「已知」）。
fn has_identity(field: &KnownField) -> bool {
    ["identityConfirmed", "identityCandidate", "known", "name"]
        .iter()
        .any(|name| !field.value(name).is_empty())
}

/// 上游 `expire_person_facts` 的嫌犯状态部分：`suspects` / `suspectCandidate`
/// 在 `state == 'identified'` 时 300 秒后过期（特征过期了，身份徽标也不能留）。
fn prune_suspects(fields: &mut BTreeMap<FieldKey, KnownField>, now: f64) -> bool {
    let cutoff = now - PERSON_TTL_SEC;
    let mut changed = false;
    fields.retain(|key, field| {
        if key.target != "suspects" || field.value("state") != "identified" {
            return true;
        }
        if field.observed_at <= cutoff {
            changed = true;
            return false;
        }
        true
    });
    changed
}
