//! Project verified GameSub radio metadata onto the in-game status card.

// 卡面只剩一条生产链路：Windows 渲染端（`cfg(windows)`）与测试（`cfg(test)`）。
// 其余构建只保留事实归并，所以显示模型、生命周期投影和中文投影在那里没有
// 调用者——这是有意为之，不是残留代码。
#![cfg_attr(not(any(windows, test)), allow(dead_code))]

#[cfg(any(windows, test))]
mod composer;
#[cfg(any(windows, test))]
pub(crate) mod display_model;
#[cfg(any(windows, test))]
pub(crate) mod fact_view;
#[cfg(any(windows, test))]
pub(crate) mod render_policy;
#[cfg(any(windows, test))]
pub(crate) mod upstream;

mod color;
mod expiry;
mod keys;
pub(crate) mod lifecycle;
mod metadata;
#[cfg(test)]
mod parity;
mod scope;
mod support;

#[cfg(test)]
use crate::DEFAULT_POLICE_IDLE_SECONDS;
use crate::{sqlite::Db, Result};
use serde_json::Value;
#[cfg(any(windows, test))]
use std::time::Duration;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    path::Path,
    sync::{Arc, Mutex},
};

const CARD_LIFE: f64 = 18.0;
/// 卡头标题的最短驻留时长（音频秒）：连续播报让标题在两个状态之间来回跳时，
/// 先停在旧标题上，过这么久再换，免得一闪一闪。
#[cfg(any(windows, test))]
const HEADING_MIN_DWELL_SEC: f64 = 1.8;
#[cfg(test)]
const FOLLOWUP_LIFE: f64 = 5.0;
/// How long an officer-down alert holds the notice slot.
///
/// Upstream gives it 6.5 seconds before a single-unit notice may replace it,
/// so a routine "helicopter unavailable" cannot hide a person on the ground.
const OFFICER_ALERT_PRIORITY: f64 = 6.5;
#[allow(dead_code)] // 上游表里保留的数值，本端已改用生命周期规则
const SUPPORT_LIFE: f64 = 20.0;
#[cfg_attr(not(windows), allow(dead_code))] // 只有 Windows 运行时（`plugin`）调用
#[allow(dead_code)] // 上游表里保留的数值，本端已改用生命周期规则
const SUPPORT_TAIL: f64 = 5.0;
/// 支援行的绝对上限（秒，自句首起算）。
///
/// 字幕续期只允许把窗口做长到「阅读窗口」和「句尾 + 5 秒」里较大的那个；如果
/// 一条播报在音频里被反复续帧，或者下游把同一句的 `ends_at` 算错，这个上限保证
/// 支援行不会永远挂在卡上。65 秒够读完最长的一句警频，再长就没有信息意义了。
#[allow(dead_code)] // 上游表里保留的数值，本端已改用生命周期规则
const SUPPORT_HARD_CAP: f64 = 65.0;
/// 判定「同一条播报实例」时句首允许的误差（秒）。
///
/// 事实的 `observed_at` 取的是句首，字幕这一侧按 `started_at - cue.start` 反推
/// 句首，两边差几帧是正常的；差出一大截说明是另一次播放，不能算续期。
#[allow(dead_code)] // 上游表里保留的数值，本端已改用生命周期规则
const SPEECH_ONSET_SLACK: f64 = 0.16;
// 只有旧的 `search_heading` 对照路径还在用这个常量：生产标题已经改成按事实
// 自己的生命周期判定（方案 V4 §06.6 / E14）。
#[cfg(test)]
const VISUAL_STALE_AFTER: f64 = 30.0;
const FACT_HISTORY: f64 = 90.0;
const REPORT_LIMIT: usize = 128;

#[cfg(windows)]
pub(crate) fn card_review_window(idle_seconds: u8) -> Duration {
    Duration::from_secs_f64(CARD_LIFE.min(f64::from(idle_seconds)))
}

// 保留给「手动翻页 / 分页计算」；当前卡片不再自动翻页，故暂未调用。
#[cfg(any(windows, test))]
#[allow(dead_code)]
#[cfg(test)]
pub(crate) fn card_page(elapsed: Duration, page_count: usize, review_window: Duration) -> usize {
    if page_count <= 1 {
        return 0;
    }
    let page_ms = (review_window.as_millis() / page_count as u128).clamp(1_000, 7_000);
    ((elapsed.as_millis() / page_ms) % page_count as u128) as usize
}

#[cfg(windows)]
#[allow(dead_code)]
pub(crate) fn elapsed_for_page(
    page: usize,
    page_count: usize,
    review_window: Duration,
) -> Duration {
    if page_count <= 1 || page == 0 {
        return Duration::ZERO;
    }
    let page_ms = (review_window.as_millis() / page_count as u128).clamp(1_000, 7_000);
    Duration::from_millis((page as u128 * page_ms) as u64)
}

#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Card {
    pub heading: String,
    pub heading_age: Option<u32>,
    pub fields: Vec<CardField>,
    /// 当前星级（`None` = 读不到/没有悬赏）。渲染端据此给边框上色：
    /// 上游 `PoliceChannelOverlay` 的边框随通缉等级变红，等级越高越亮。
    pub stars: Option<u8>,
    /// 最近一条目视事实是不是「已失去目视」。渲染端据此让边框呼吸，
    /// 提示玩家目标跟丢了。
    pub lost: bool,
    /// 卡面上的事实是否全部/部分只是转述（未确认）。渲染端据此画虚线框。
    pub reported: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CardFieldKind {
    Event,
    Location,
    Threat,
    Mobility,
    Phase,
    Visual,
    Search,
    PoliceLocation,
    Support,
    Tracker,
    Suspects,
    Appearance,
    Clothing,
}

#[cfg(test)]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CardField {
    pub kind: CardFieldKind,
    pub value: String,
    pub age: Option<u32>,
    pub(crate) subject: Option<CardSubject>,
    pub(crate) observed_at_us: i64,
    /// 这条事实只是「转述/未确认」（`actionPhase == reported`）。
    /// 渲染端据此把边框画成虚线，与上游「已通报但未目视确认」的虚线框一致。
    pub(crate) reported: bool,
    /// 这条事实是「可能」级别（`certainty == possible`）。渲染端用未确认色
    /// #BFC4CC 画这段文字（需求 §7.6 的「未确认信息」）。
    pub(crate) muted: bool,
    /// 这条事实已经过了自己的「新鲜」窗口（`Freshness::Stale` 及以后）。
    /// 与 `muted` 分开记：一个说的是「不确定」，一个说的是「不新」；渲染端
    /// 两者都画弱化色，但语义不能混。
    pub(crate) stale: bool,
    /// 位置事实归一后的角色槽位（`known` / `travel_direction` / `search_area` …），
    /// 组合层按它给每个角色保留各自最新的一条；非位置事实为空。
    pub(crate) slot: String,
}

#[cfg(test)]
impl Card {
    fn new(heading: impl Into<String>, heading_age: Option<u32>) -> Self {
        Self {
            heading: heading.into(),
            heading_age,
            fields: Vec::new(),
            stars: None,
            lost: false,
            reported: false,
        }
    }

    fn with_fields(mut self, fields: Vec<CardField>) -> Self {
        self.fields = fields;
        self
    }

    /// Seconds on the clock are not a new fact. Paging stays on the same card.
    #[allow(dead_code)] // 旧 `Card` 兼容路径，批次 5 随 `Status::card` 删除
    pub(crate) fn same_facts(&self, other: &Self) -> bool {
        // 方案 V2 §D08：显示内容是否「同一件事」，只看文字、主体和语义状态
        // （未确认 / 已历史化）。单次确认只会推 `observed_at` 和年龄文字，
        // 不该让整卡按「内容变了」重算一遍。
        self.heading == other.heading
            && self.fields.len() == other.fields.len()
            && self.fields.iter().zip(&other.fields).all(|(left, right)| {
                left.kind == right.kind
                    && left.value == right.value
                    && left.subject == right.subject
                    && left.muted == right.muted
                    && left.stale == right.stale
            })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct CardSubject {
    pub id: String,
    pub label: String,
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
/// 卡面分区的**上下顺序**就是这个枚举的声明序（`BTreeMap` 按键排序）。
///
/// 顺序照上游 `PoliceChannelOverlay.qml` 的卡片主体：`headerRow`（目视/搜索 +
/// action 标题，`:1747-1810`）→ `mobilityBlock`（`:1961`）→ `locationBlock`
/// （`:2079`）→ `appearanceBlock`（`:2170`，威胁 chip 与身份 chip 长在它的
/// 表头里，外观/衣着在下面的 `peopleGrid`）→ 部署行 → tracker（`:1046`）。
/// 上游没有「警情提醒」这种置顶块，`majorEvent` 是独立于卡片的横幅
/// （`majorPresence`，`:254`），所以它仍然排在最前。
#[cfg(test)]
enum CardSectionKind<'a> {
    Scene,
    Suspects,
    Subject(&'a CardSubject),
    Deployments,
    Unassigned,
}

#[cfg(test)]
pub(crate) struct CardSection<'a> {
    #[allow(dead_code)] // 旧文本组合器的兼容字段
    pub label: &'a str,
    pub lines: Vec<CardLine>,
    /// 这一段的行要不要在右侧显示时间桶（方案 §07.2：只有位置 / 支援 / 追踪
    /// 这类有独立时效意义的行显示；静态人物、衣着、车辆颜色与型号不显示）。
    #[allow(dead_code)] // 旧文本组合器的兼容字段；渲染层已改吃显示模型
    pub shows_time: bool,
}

#[cfg(test)]
#[derive(Clone)]
pub(crate) struct CardLine {
    pub text: String,
    /// 语义身份（方案 V2 §7 / D14）：由「区段 + 主体 + 槽位」决定，
    /// 同一句话在不同角色下不会共用动画 ID；为空时退回按文字计算。
    pub key: String,
    pub age: Option<u32>,
    /// 需要多种颜色时按段给出；空表示整行同色，用 `text` 画。
    ///
    /// 目前只有「位置 + 载具」合成的那一行用得上：载具颜色词单独标红，
    /// 与上游 `mobilityBlock` 把 `colorLabel` 画成强调色一致。分段只是
    /// 渲染提示，`text` 始终是完整一行，渲染端画不下时可以退回单色。
    pub spans: Vec<CardSpan>,
}

#[cfg(test)]
impl CardLine {
    /// Stable identity of the visible text, for fragment-level change detection.
    ///
    /// Age ticks and a repeat of the same report leave it unchanged, so the HUD
    /// keeps the line still; a new or edited line gets a new value and can fade
    /// in or highlight once. It is derived from what is on screen, never from
    /// the clock and never from the underlying fact, so composed lines that
    /// merge several facts still compare correctly.
    #[allow(dead_code)] // 旧 `Card` 兼容路径，批次 5 删除
    pub(crate) fn revision(&self) -> u64 {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        let mut eat = |bytes: &[u8]| {
            for byte in bytes {
                hash ^= u64::from(*byte);
                hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            }
        };
        if !self.key.is_empty() {
            eat(self.key.as_bytes());
        }
        eat(self.text.as_bytes());
        for span in &self.spans {
            eat(&[u8::from(span.alert)]);
            eat(span.text.as_bytes());
        }
        hash
    }
}

#[cfg(test)]
#[derive(Clone)]
pub(crate) struct CardSpan {
    #[cfg_attr(not(windows), allow(dead_code))] // 只有渲染端（Windows）读它
    pub text: String,
    /// true = 用强调色画（渲染端的 `inks[1]`）。
    #[allow(dead_code)] // 旧 `Card` 兼容路径，批次 5 删除
    pub alert: bool,
    /// true = 这段只是「可能 / 转述」，用未确认色 #BFC4CC 画（需求 §7.6）。
    #[allow(dead_code)] // 旧 `Card` 兼容路径，批次 5 删除
    pub muted: bool,
}

#[cfg(any(windows, test))]
#[cfg(test)]
impl CardSpan {
    fn plain(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            alert: false,
            muted: false,
        }
    }
}

#[cfg(test)]
impl Card {
    #[allow(dead_code)] // 旧 `Card` 兼容路径，批次 5 删除
    pub(crate) fn sections(&self) -> Vec<CardSection<'_>> {
        composer::sections(self)
    }
}

/// Reviewed repairs for place and building names.
///
/// Keyed by `(slot_name, value_en)`. The stored Chinese for a slot is replaced
/// only when it is one of the recorded wrong variants, so a correct value is
/// never touched. The English, the evidence and the event set stay as they were.
type Glosses = BTreeMap<(String, String), (String, BTreeSet<String>)>;

/// Apply the reviewed gloss repairs to every slot in a document.
fn repair_glosses(document: &mut Value, glosses: &Glosses) {
    if glosses.is_empty() {
        return;
    }
    fn walk(value: &mut Value, glosses: &Glosses) {
        match value {
            Value::Object(map) => {
                let key = map
                    .get("slot_name")
                    .and_then(Value::as_str)
                    .zip(map.get("value_en").and_then(Value::as_str))
                    .map(|(slot, english)| (slot.to_string(), english.to_string()));
                if let Some((correct, wrong)) = key.and_then(|key| glosses.get(&key)) {
                    if map
                        .get("value_zh")
                        .and_then(Value::as_str)
                        .is_some_and(|text| wrong.contains(text))
                    {
                        map.insert("value_zh".into(), Value::from(correct.clone()));
                    }
                }
                for child in map.values_mut() {
                    walk(child, glosses);
                }
            }
            Value::Array(items) => {
                for item in items {
                    walk(item, glosses);
                }
            }
            _ => {}
        }
    }
    walk(document, glosses);
}

/// Parsed metadata documents kept in memory, keyed by asset id. The same
/// handful of recent recordings is looked up repeatedly while a card is on
/// screen; caching avoids re-running the SQLite lookup and JSON parse each
/// time. Bounded FIFO, negative results included so absent ids do not hit the
/// database again either.
const DOCUMENT_CACHE: usize = 512;

#[derive(Default)]
struct Documents {
    entries: HashMap<String, Option<Arc<Value>>>,
    order: VecDeque<String>,
}

pub struct Catalog {
    database: Db,
    reset_table: bool,
    glosses: Glosses,
    documents: Mutex<Documents>,
}

impl Catalog {
    pub fn open(path: &Path) -> Result<Self> {
        let database = Db::open(path)?;
        {
            let mut version = database.prepare("PRAGMA user_version")?;
            if !version.step()? || version.integer(0) != 3 {
                return Err("Unsupported police metadata schema".into());
            }
            database.prepare("SELECT metadata_json FROM audio_metadata WHERE asset_id=?1")?;
        }
        // The catalog is a 2+ GB read-mostly file: mmap turns each lookup into
        // a memory read instead of a pread syscall, and a 64 MiB page cache
        // keeps the hot B-tree pages resident across lookups.
        database.prepare("PRAGMA cache_size=-65536")?.step()?;
        database.prepare("PRAGMA mmap_size=1073741824")?.step()?;
        let reset_table = database.table_exists("pursuit_reset_audio")?;
        // Older catalogs have no repair table; they still load unchanged.
        let glosses = if database.table_exists("official_parameter_translations")? {
            read_glosses(&database)?
        } else {
            BTreeMap::new()
        };
        Ok(Self {
            database,
            reset_table,
            glosses,
            documents: Mutex::new(Documents::default()),
        })
    }

    fn read(&self, asset_id: &str) -> Result<Option<Report>> {
        if self.reset_table {
            let mut reset = self.database.prepare(
                "SELECT 1 FROM pursuit_reset_audio WHERE asset_id=?1 AND event='suspect_down'",
            )?;
            reset.text_arg(1, asset_id)?;
            if reset.step()? {
                return Ok(Some(Report::standdown("追捕已结束")));
            }
        }
        Ok(self
            .document(asset_id)?
            .as_deref()
            .and_then(Report::from_document))
    }

    fn document(&self, asset_id: &str) -> Result<Option<Arc<Value>>> {
        {
            let cache = self
                .documents
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(hit) = cache.entries.get(asset_id) {
                return Ok(hit.clone());
            }
        }
        let mut row = self
            .database
            .prepare("SELECT metadata_json FROM audio_metadata WHERE asset_id=?1")?;
        row.text_arg(1, asset_id)?;
        let document = if row.step()? {
            let mut document: Value = serde_json::from_str(&row.text(0))?;
            repair_glosses(&mut document, &self.glosses);
            Some(Arc::new(document))
        } else {
            None
        };
        {
            let mut cache = self
                .documents
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if !cache.entries.contains_key(asset_id) {
                while cache.entries.len() >= DOCUMENT_CACHE {
                    let Some(oldest) = cache.order.pop_front() else {
                        break;
                    };
                    cache.entries.remove(&oldest);
                }
                cache.entries.insert(asset_id.to_owned(), document.clone());
                cache.order.push_back(asset_id.to_owned());
            }
        }
        Ok(document)
    }

    pub fn speaker(&self, aliases: &[String]) -> Result<Option<&'static str>> {
        let mut selected = None;
        for id in aliases {
            let Some(doc) = self.document(id)? else {
                return Ok(None);
            };
            let role = match doc["category"].as_str() {
                Some("dispatch_central") => "调度中心",
                Some("dispatch_heli") => "空中支援",
                Some("police_radio") => "地面警员",
                _ => return Ok(None),
            };
            if selected.is_some_and(|old| old != role) {
                return Ok(None);
            }
            selected = Some(role);
        }
        Ok(selected)
    }

    fn resolve(&self, aliases: &[String]) -> Result<Option<Report>> {
        let mut reports = aliases.iter();
        let Some(id) = reports.next() else {
            return Ok(None);
        };
        let Some(mut result) = self.read(id)? else {
            return Ok(None);
        };
        for id in reports {
            let Some(next) = self.read(id)? else {
                return Ok(None);
            };
            // Shared audio can represent multiple rules; keep only what every
            // alias supports. Mobility/location merge at field level so a
            // disagreement about the model does not throw away the shared
            // colour and movement kind (需求 §4.1).
            result.facts = common_facts(&result.facts, &next.facts);
            if result.terminal != next.terminal {
                result.terminal = None;
            }
        }
        Ok(Some(result))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Fact {
    target: String,
    operation: String,
    values: BTreeMap<String, String>,
}

/// Two annotations can state one fact with a different reporting verb or label case.
/// Compare them as the same fact, keeping every field that would change the meaning.
fn fact_signature(fact: &Fact) -> Fact {
    let mut value = fact.clone();
    if value.target == "location" {
        for name in ["place", "placeLabelEn"] {
            if let Some(label) = value.values.get_mut(name) {
                *label = place_key(label);
            }
        }
    }
    let phase = value.values.get("actionPhase").map(String::as_str);
    if matches!(phase, Some("reported" | "observed")) {
        value.values.insert("actionPhase".into(), "reported".into());
    }
    value
}

#[derive(Default)]
struct Report {
    facts: Vec<Fact>,
    terminal: Option<&'static str>,
    /// Audio that produced this report. A visible matching subtitle can hold its support line.
    asset_id: String,
}

impl Report {
    fn standdown(label: &'static str) -> Self {
        Self {
            terminal: Some(label),
            ..Self::default()
        }
    }

    fn from_document(doc: &Value) -> Option<Self> {
        if !matches!(
            doc["category"].as_str(),
            Some("dispatch_central" | "dispatch_heli" | "police_radio")
        ) {
            return None;
        }
        // A suspect-down call shows the same closing card as the stingers do.
        // Only the two native rules that say so are accepted, and every hash
        // the document carries must be one of them.
        if suspect_down(doc) {
            return Some(Self::standdown("追捕已结束"));
        }
        let native = verified_status(doc);
        let annotation = &doc["ui_annotation"];
        let reviewed = annotation_accepted(annotation);
        if !native && !reviewed {
            return None;
        }
        let mut report = Self::default();
        if native {
            let confirmed = &doc["confirmed"];
            let rules = ["events", "grammar_expansions"]
                .into_iter()
                .flat_map(|key| confirmed[key].as_array().into_iter().flatten())
                .filter_map(|item| item["native_rule_name"].as_str())
                .collect::<BTreeSet<_>>();
            if !rules.is_empty() && rules.iter().all(|r| *r == "dispatch: all units stand down") {
                return Some(Self::standdown("各单位撤回"));
            }
            // 上游 2.2.5.9 `project()`：没有 `ui_annotation` 时才走原生规则投影；
            // 带 annotation 的记录只认审阅效果（被拒时直接为空），不再叠加原生事实。
            if annotation.is_null() {
                report.native_facts(&rules, confirmed);
            }
        }
        if reviewed && annotation["ui_relevance"] == "update" {
            report
                .facts
                .extend(metadata::reviewed_facts(doc, annotation));
            if native {
                let rules: Vec<_> = doc["confirmed"]["grammar_expansions"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|rule| rule["native_rule_name"].as_str())
                    .collect();
                if let Some(level) = rules
                    .first()
                    .and_then(|rule| wanted_level(rule))
                    .filter(|level| rules.iter().all(|rule| wanted_level(rule) == Some(*level)))
                {
                    for fact in report
                        .facts
                        .iter_mut()
                        .filter(|fact| fact.target == "wantedPhase")
                    {
                        fact.values
                            .entry("level".into())
                            .or_insert_with(|| level.to_string());
                    }
                }
            }
        }
        if reviewed {
            report.apply_speech_refs(annotation);
        }
        for fact in report
            .facts
            .iter_mut()
            .filter(|fact| fact.target == "location")
        {
            let Some(place) = fact.values.get("place").cloned() else {
                continue;
            };
            let english = fact
                .values
                .get("placeLabelEn")
                .or_else(|| fact.values.get("placeKey"))
                .cloned();
            let repaired = metadata::repair_place_label(&place, english.as_deref());
            if repaired != place {
                fact.values.insert("place".into(), repaired);
            }
        }
        Some(report)
    }

    /// 有些台词本身就是「我们看得见他」，只是被标成纯字幕。上游按审阅引用
    /// 逐句补目视、补「已知外貌 · 有过接触」（`police_semantics.py:108-113`）。
    fn apply_speech_refs(&mut self, annotation: &Value) {
        // Asking someone to confirm whether an order went through is neither
        // the order nor proof that it did (`police_semantics.py:148-150`).
        // When every reference of the line is that rule, whatever deployment
        // reading it produced is dropped.
        let rules: Vec<&str> = annotation["review_refs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        if !rules.is_empty()
            && rules.iter().all(|reference| {
                let parts: Vec<&str> = reference.split(':').collect();
                parts.len() == 4 && parts[2] == "f9868186" && parts[3] == "4"
            })
        {
            self.facts.retain(|fact| fact.target != "deployment");
        }
        let refs: BTreeSet<&str> = annotation["review_refs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|reference| reference.starts_with("speech:"))
            .collect();
        if refs.is_empty()
            || !matches!(
                annotation["ui_relevance"].as_str(),
                Some("update" | "caption_only")
            )
        {
            return;
        }
        let within = |group: &[&str]| refs.iter().all(|reference| group.contains(reference));
        // 同一句里明说「看不见」时，补目视会把这句话的意思反过来。
        let lost = self.facts.iter().any(|fact| {
            fact.target == "visual" && fact.values.get("state").map(String::as_str) == Some("lost")
        });
        if within(&VISIBLE_FOLLOWING) && !lost {
            let mut values = vec![("state", "visual")];
            if within(&PERSON_FOLLOWING) {
                values.push(("targetKind", "person"));
            }
            self.facts.push(synthesized("visual", &values));
        }
        if within(&PERSON_CONTACT) {
            self.facts.push(synthesized(
                "appearance",
                &[
                    ("subjectId", "unattributed"),
                    ("known", "true"),
                    ("knowledgeKind", "person_contact"),
                ],
            ));
        }
    }

    fn native_facts(&mut self, rules: &BTreeSet<&str>, confirmed: &Value) {
        let context = confirmed["speech_context_name"]
            .as_str()
            .unwrap_or_default();
        let line = confirmed["utterance_en"].as_str().unwrap_or_default();
        if let Some(fact) = support::support_update(rules, line) {
            self.facts.push(fact);
        }
        if let Some(fact) = support::requested(context) {
            self.facts.push(fact);
        }
        // Movement and vehicle detail are one row: they share a field key, so
        // writing them as two facts would let the second replace the first.
        let movement = support::mobility_rule(
            rules,
            confirmed["utterance_en"].as_str().unwrap_or_default(),
        );
        let detail = metadata::native_vehicle(confirmed, rules);
        let mut moved = movement;
        if let Some(detail) = detail {
            match &mut moved {
                Some(fact) => fact.values.extend(detail.values),
                None => moved = Some(detail),
            }
        }
        if let Some(fact) = moved {
            self.facts.push(fact);
        }
        if let Some(place) = metadata::native_place(confirmed, rules) {
            self.facts.push(place);
        }
        if let Some(look) = metadata::native_appearance(confirmed, rules) {
            self.facts.push(look);
        }
        // 一条声音可能同时对上几条规则（真实库里 3,893 条是这样，多半是
        // 「4 星 + 5 星」这类星级过渡）。逐条算出各自的事实，只保留几条规则
        // 都认同的部分——按其中任意一条去写，都是替另一条规则下结论。
        let mut per_rule: Vec<Vec<Fact>> = Vec::new();
        for rule in rules {
            per_rule.push(self.rule_facts(rule, rules, confirmed));
        }
        let common = match per_rule.len() {
            0 => Vec::new(),
            1 => per_rule.pop().unwrap_or_default(),
            _ => facts_common_to_all(&per_rule),
        };
        self.facts.extend(common);
        // 上游 `police_semantics.normalize_player_effects` 的几条合成规则：
        // 播音本身没写「看见」，但话里已经假定警员看得见目标。
        let names: Vec<String> = ["events", "grammar_expansions"]
            .into_iter()
            .flat_map(|key| confirmed[key].as_array().into_iter().flatten())
            .filter_map(|item| item["native_rule_name"].as_str())
            .map(str::to_lowercase)
            .collect();
        let hashes: Vec<&str> = confirmed["native_rule_hashes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let lost = self.facts.iter().any(|fact| {
            fact.target == "visual" && fact.values.get("state").map(String::as_str) == Some("lost")
        });
        let mut seen = self.facts.iter().any(|fact| {
            fact.target == "visual"
                && matches!(
                    fact.values.get("state").map(String::as_str),
                    Some("visual" | "regained")
                )
        });
        let melee = !hashes.is_empty() && hashes.iter().all(|hash| MELEE_RULES.contains(hash));
        if melee && !lost {
            if !seen {
                self.facts.push(synthesized(
                    "visual",
                    &[("state", "visual"), ("targetKind", "person")],
                ));
                seen = true;
            }
            // 近战规则就是「他手上有利器」，上游据此点亮确认持械。
            let armed = self.facts.iter().any(|fact| {
                fact.target == "threat"
                    && fact.values.get("certainty").map(String::as_str) == Some("confirmed")
            });
            if !armed {
                self.facts.push(synthesized(
                    "threat",
                    &[("certainty", "confirmed"), ("label", "确认持械")],
                ));
            }
        }
        if !lost && names.iter().any(|name| name == VEHICLE_FOUND_RULE) {
            // 换车播报说的是「看见他上了另一辆车」，不是「看见这个人」：
            // 标成人会误点亮「已知外貌」，并把已知位置行压掉。
            for fact in self.facts.iter_mut().filter(|fact| fact.target == "visual") {
                fact.values.insert("targetKind".into(), "vehicle".into());
            }
            if !seen {
                self.facts.push(synthesized(
                    "visual",
                    &[("state", "visual"), ("targetKind", "vehicle")],
                ));
            }
        }
        if names.iter().any(|name| name.contains(ROADBLOCK_RULE)) {
            // 嫌犯已经冲过路障，那张「路障 · 已部署」的支援行该撤下。
            let mut cleared = synthesized("deployment", &[("unit", "路障")]);
            cleared.operation = "clear".into();
            self.facts.push(cleared);
        }
    }

    /// 单条规则能写出的事实。
    fn rule_facts(&self, rule: &str, rules: &BTreeSet<&str>, confirmed: &Value) -> Vec<Fact> {
        let context = confirmed["speech_context_name"]
            .as_str()
            .unwrap_or_default();
        let mut facts = Vec::new();
        let mut add = |target: &str, operation: &str, values: &[(&str, &str)]| {
            facts.push(Fact {
                target: target.into(),
                operation: operation.into(),
                values: values
                    .iter()
                    .map(|&(key, value)| (key.into(), value.into()))
                    .collect(),
            });
        };
        // Sight reported by someone else is still a sighting, but it is not the
        // police seeing the suspect themselves. These rules carry that source in
        // the rule name, so the line can say where it came from.
        if rules.contains("dispatch: suspect spotted via cctv tapes") {
            add(
                "visual",
                "set",
                &[("state", "reported"), ("source", "cctv")],
            );
        }
        if rules
            .iter()
            .any(|rule| rule.starts_with("dispatch: possible suspect"))
        {
            add(
                "visual",
                "set",
                &[("state", "suspected"), ("source", "witness")],
            );
        }
        if rules.contains("dispatch: search around suspect vehicle") {
            add("search", "set", &[("state", "ordered")]);
        }
        // Some lines carry no rule that says "we can see them"; the speech
        // context does. Upstream reads an arrival, a wanted-suspect
        // confirmation, or a spoken "visual ID on our ..." the same way.
        let confirmed_sight = context == "dispatch_arrival_visual"
            || context.starts_with("dispatch_confirm_wanted_suspect")
            || context.starts_with("dispatch_confirm_wanted_vehicle")
            || confirmed["utterance_en"]
                .as_str()
                .is_some_and(|line| line.starts_with("Visual ID on our "))
            // 从戒严转入追捕，表示警方重新看到了目标才开始追。
            // 只写阶段会让卡片说「正在追捕」却没有任何目视信息。
            || rule.starts_with("dispatch: transition from heat to wanted ");
        // A reported loss in the same sentence still wins, so "we saw them and
        // then lost them" is not recorded as sight.
        let lost_sight = matches!(
            rule,
            "commentary: lost eyes on suspect" | "dispatch: copy unit lost visual"
        ) || rule.starts_with("commentary: lost visual ")
            || [
                "dispatch_lost_visual",
                "dispatch_lost_suspect",
                "dispatch_lost_subject",
                "dispatch_update_lost_suspect",
                "dispatch_update_lost_vehicle",
            ]
            .iter()
            .any(|prefix| context.starts_with(prefix));
        if confirmed_sight && !lost_sight {
            add(
                "visual",
                "set",
                &[("state", "visual"), ("source", "officer")],
            );
        }
        let state = if rule.starts_with("dispatch: transition from wanted to heat ")
            || matches!(
                rule,
                "commentary: lack of activity heat"
                    | "dispatch: heat reminder suspect last seen driving"
            ) {
            "heat"
        } else if rule.starts_with("dispatch: transition from heat to wanted ")
            || rule.starts_with("commentary: regained visual ")
            || rule == "dispatch: suspect spotted in location"
        {
            "pursuit"
        } else if matches!(
            rule,
            "commentary: lost eyes on suspect" | "dispatch: copy unit lost visual"
        ) || rule.starts_with("commentary: lost visual ")
            || lost_sight
        {
            "visual_lost"
        } else if rule == "dispatch: crime reported by alarm" {
            // 上游 2.2.5.9：报警器触发的报案按「失去目视」处理。
            "visual_lost"
        } else if rule.starts_with("dispatch: crime ") {
            "reported"
        } else if rule == "dispatch: response to arrival robbery in progress" {
            // Officers are on their way to a crime that is still happening.
            "responding"
        } else {
            ""
        };
        if !state.is_empty() {
            let level = wanted_level(rule)
                .map(|n| n.to_string())
                .unwrap_or_default();
            add("wantedPhase", "set", &[("state", state), ("level", &level)]);
        }
        match rule {
            "dispatch: officer down" => add("majorEvent", "set", &[("kind", "officer_down")]),
            "dispatch: lost tracker ping" => add("tracker", "set", &[("state", "lost")]),
            "dispatch: regained tracker ping" => add("tracker", "set", &[("state", "restored")]),
            "dispatch: ping from super tracker" => add("tracker", "set", &[("state", "active")]),
            "dispatch: suspect may be armed" => {
                add(
                    "threat",
                    "set",
                    &[("certainty", "suspected"), ("armed", "true")],
                );
            }
            "dispatch: suspect confirmed armed"
            | "dispatch: suspect armed and dangerous"
            | "dispatch: suspects armed and dangerous" => {
                add(
                    "threat",
                    "set",
                    &[("certainty", "confirmed"), ("armed", "true")],
                );
            }
            "dispatch: suspect confirmed heavily armed" => {
                add(
                    "threat",
                    "set",
                    &[("certainty", "confirmed"), ("label", "重武装嫌犯")],
                );
            }
            "dispatch: suspects have split up" => add("suspects", "set", &[("state", "split")]),
            "dispatch: suspect known - jason duval"
            | "dispatch: suspect known with priors - jason duval" => add(
                "suspects",
                "set",
                &[
                    ("state", "identified"),
                    ("label", "杰森"),
                    ("identified", "true"),
                ],
            ),
            "dispatch: suspect known - lucia caminos"
            | "dispatch: suspect known with priors - lucia caminos" => add(
                "suspects",
                "set",
                &[
                    ("state", "identified"),
                    ("label", "露西娅"),
                    ("identified", "true"),
                ],
            ),
            _ => {}
        }
        // 衣着槽位本身已经过核验（`verified_slots` 会过滤），所以按槽位取就够，
        // 不需要再按规则名放行。只认两个规则名会漏掉真实库里大量带衣着槽位的播报。
        facts.extend(metadata::native_clothing(confirmed));
        facts
    }
}

/// 每条规则都认同的事实，保留其中一份。
///
/// 逐条规则算出各自的事实之后，只留下几条规则都给出的事实。
/// 例如「4 星」和「5 星」两条都说出「正在追捕」，星级本身不一致，
/// 于是留下「正在追捕」而不写任何星级——凭其中一条写 4 星等于替另一条下结论。
///
/// 同一条事实出现几次也要对上：一条规则给出两份、另一条只给一份时，
/// 只留一份，不会凭空多出一条。
fn facts_common_to_all(per_rule: &[Vec<Fact>]) -> Vec<Fact> {
    let Some(first) = per_rule.first() else {
        return Vec::new();
    };
    // 星级不参与比较：同一条声音可能同时对上「4 星」和「5 星」两条规则，
    // 两条都说「正在追捕」，只是星级读不准。凭其中一条写 4 星等于替另一条下结论，
    // 所以比较时把星级放在一边，只有所有规则都读到同一个星级才补回去。
    let comparable = |fact: &Fact| {
        let mut fact = fact.clone();
        if fact.target == "wantedPhase" {
            fact.values.remove("level");
        }
        fact
    };
    // 逐条规则折进去做共识：完全一致的事实按重复计数保留，mobility/location
    // 还能做字段级合并（需求 §4.2）。
    let mut out: Vec<Fact> = first.iter().map(comparable).collect();
    for other in &per_rule[1..] {
        let stripped: Vec<Fact> = other.iter().map(comparable).collect();
        out = common_facts(&out, &stripped);
    }
    // 所有规则都读到同一个星级时才写回去。读不到一致的值就只写阶段，
    // 不猜一个数字。这里必须逐条规则收集：只看第一条的话，
    // 「4 星 + 5 星」会因为第一条只有 4 星而被当成一致。
    let mut levels: Vec<Option<String>> = Vec::new();
    for rule in per_rule {
        for fact in rule.iter().filter(|fact| fact.target == "wantedPhase") {
            levels.push(fact.values.get("level").cloned());
        }
    }
    if let Some(Some(level)) = levels
        .first()
        .cloned()
        .filter(|_| levels.iter().all(|other| *other == levels[0]))
    {
        for fact in out.iter_mut().filter(|fact| fact.target == "wantedPhase") {
            fact.values.insert("level".into(), level.to_string());
        }
    }
    out
}

/// 一条事实「归谁」的键：同一主体、同一时间/确信/来源/观察范围，才允许互相合并。
fn consensus_scope(fact: &Fact) -> (String, String, String, String, String, String, String) {
    (
        fact.target.clone(),
        fact.operation.clone(),
        fact.value("subjectId").to_string(),
        fact.value("timeScope").to_string(),
        fact.value("evidenceCertainty").to_string(),
        fact.value("source").to_string(),
        fact.value("observerScope").to_string(),
    )
}

/// 载具「种类」字段：这些字段冲突说明两条说的是不同的车，不能靠字段交集凑成一条。
const VEHICLE_KIND_FIELDS: [&str; 4] = ["mode", "reportedMode", "vehicleClass", "vehicleClassKey"];

/// 两个地点是不是同一个地方。
///
/// 先比标准化地点标识（上游的 `placeKey`）：标识相同就是同一个地方的不同
/// 叫法，凭标识合并，不靠名字相似。没有标识时才退回按名称比。
fn same_place(left: &Fact, right: &Fact) -> bool {
    let left_key = place_key(left.value("placeKey"));
    let right_key = place_key(right.value("placeKey"));
    if !left_key.is_empty() && !right_key.is_empty() {
        return left_key == right_key;
    }
    let left_place = place_key(left.value("place"));
    let right_place = place_key(right.value("place"));
    !left_place.is_empty() && left_place == right_place
}

/// 只对 mobility / location 做字段级交集（需求 §4.2 第一版范围）。
///
/// 做法与上游 `common_effects()` 一致：逐字段求交集，只有两边都说出、而且
/// 说得一致的值才写进共识；说不一致的字段丢掉这一项，不替它选一个。
/// 载具种类冲突与地点冲突是例外：那是两件不同的事，整条不作废。
fn merge_common_fact(left: &Fact, right: &Fact) -> Option<Fact> {
    if left.target != right.target || left.operation != "set" || right.operation != "set" {
        return None;
    }
    if !matches!(left.target.as_str(), "mobility" | "location") {
        return None;
    }
    if consensus_scope(left) != consensus_scope(right) {
        return None;
    }
    if left.target == "location" {
        if location_role(left.value("role"))? != location_role(right.value("role"))? {
            return None;
        }
        if !same_place(left, right) {
            return None;
        }
    }
    // 只在一边出现的字段一律丢掉：没有第二条候选支持它，就不能写进共识。
    let mut values = BTreeMap::new();
    for (name, value) in &left.values {
        let Some(other) = right.values.get(name) else {
            continue;
        };
        if other == value {
            values.insert(name.clone(), value.clone());
            continue;
        }
        if VEHICLE_KIND_FIELDS.contains(&name.as_str()) {
            // 载具种类冲突：一条说轿车、一条说摩托，这是两辆车，不能合。
            return None;
        }
        if name == "place" {
            // 标识相同、名称不同：同一个地方的两种叫法，留下先读到的那一个。
            let left_key = place_key(left.value("placeKey"));
            let right_key = place_key(right.value("placeKey"));
            if !left_key.is_empty() && left_key == right_key {
                values.insert(name.clone(), value.clone());
            }
        }
        // 型号冲突（轿车 / 跑车）：保留共同的颜色与移动方式，不替它选一个型号。
        // 其余说不一致的字段（颜色、年代、朝向、英文标签…）同样只丢这一项，
        // 保住其余共识——上游把英文原名当显示数据，不当独立证据。
    }
    let mut merged = Fact {
        target: left.target.clone(),
        operation: left.operation.clone(),
        values,
    };
    // 合出来还得说得清一件事：地点要有名字，载具要剩下一样认得出的属性。
    match merged.target.as_str() {
        "location" => {
            if merged.value("place").is_empty() {
                let fallback = merged.value("placeLabelEn").to_string();
                let fallback = if fallback.is_empty() {
                    merged.value("placeKey").to_string()
                } else {
                    fallback
                };
                if fallback.is_empty() {
                    return None;
                }
                merged.values.insert("place".into(), fallback);
            }
        }
        "mobility" => {
            if ![
                "mode",
                "model",
                "modelKey",
                "vehicleClass",
                "vehicleClassKey",
                "colorKey",
                "colorLabel",
                "description",
                "modifier",
                "era",
            ]
            .iter()
            .any(|name| !merged.value(name).is_empty())
            {
                return None;
            }
        }
        _ => {}
    }
    let key = merged.key()?;
    // 方案 V3 §04.6：共识合并路径也走结构化有效性判断，不再靠中文拼不拼得出来。
    match keys::has_renderable_payload(key.target.as_str(), key.detail.as_str(), &merged.values) {
        Some(false) => return None,
        None if field_text(&key, &merged.values).is_none() => return None,
        _ => {}
    }
    Some(merged)
}

/// 两组事实的共识：先按事实签名逐一配对，再对剩下的 mobility/location 做字段级合并。
fn common_facts(left: &[Fact], right: &[Fact]) -> Vec<Fact> {
    let mut available: Vec<Option<&Fact>> = right.iter().map(Some).collect();
    let mut out = Vec::new();
    for fact in left {
        let signature = fact_signature(fact);
        if let Some(index) = available
            .iter()
            .position(|other| other.is_some_and(|item| fact_signature(item) == signature))
        {
            available[index] = None;
            out.push(fact.clone());
            continue;
        }
        if matches!(fact.target.as_str(), "mobility" | "location") {
            // 方案 V2 §D19：多个候选都能部分配对时，取「合出来字段最多」的那条；
            // 并列第一说明两条说法一样不完备，属于歧义，宁可这次不合并，
            // 也不要按数组顺序猜一条（那会让同一份警频的两次识别给出不同结论）。
            let mut best: Option<(usize, usize)> = None;
            let mut tied = false;
            for (index, other) in available.iter().enumerate() {
                let Some(item) = other else { continue };
                let Some(merged) = merge_common_fact(fact, item) else {
                    continue;
                };
                let score = merged.values.len();
                match best {
                    None => best = Some((index, score)),
                    Some((_, current)) if score > current => {
                        best = Some((index, score));
                        tied = false;
                    }
                    Some((_, current)) if score == current => tied = true,
                    _ => {}
                }
            }
            if let Some((index, _)) = best.filter(|_| !tied) {
                let other = available[index].take().unwrap();
                if let Some(merged) = merge_common_fact(fact, other) {
                    out.push(merged);
                }
            }
        }
    }
    out
}

/// Native rule hashes and names that report a suspect going down.
const SUSPECT_DOWN_HASHES: [&str; 2] = ["42f6722a", "6ff3ab17"];
const SUSPECT_DOWN_NAMES: [&str; 2] =
    ["dispatch: one suspect down", "dispatch: final suspect down"];

pub(super) fn verified_status(doc: &Value) -> bool {
    matches!(
        doc["metadata_status"].as_str(),
        Some("verified_event" | "verified_speech_context" | "verified_grammar_no_event_id")
    )
}

/// An accepted review, with as many distinct reviewers as its policy requires.
fn annotation_accepted(annotation: &Value) -> bool {
    annotation["review_status"] == "accepted"
        && annotation["reviewers"].as_array().is_some_and(|rows| {
            rows.iter()
                .filter_map(Value::as_str)
                .collect::<BTreeSet<_>>()
                .len()
                >= if annotation["review_policy"] == "single_agent" {
                    1
                } else {
                    2
                }
        })
}

/// A native rule hash in comparable form: lowercase, without a `0x` prefix.
///
/// The archives store the same hash both ways, so comparing only the lowercase
/// form would drop a rule that carries the prefix.
fn rule_hash(value: &str) -> String {
    let lower = value.trim().to_lowercase();
    match lower.strip_prefix("0x") {
        Some(stripped) => stripped.to_owned(),
        None => lower,
    }
}

/// Whether this document is one of the two native suspect-down calls.
///
/// A document can carry several native associations, so every hash and name it
/// lists must belong to those two rules; one unrelated association refuses it.
fn suspect_down(doc: &Value) -> bool {
    if doc["category"].as_str() != Some("dispatch_central") {
        return false;
    }
    let confirmed = &doc["confirmed"];
    let annotation = &doc["ui_annotation"];
    let mut hashes: Vec<String> = confirmed["native_rule_hashes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(rule_hash)
        .collect();
    let expansions: Vec<&Value> = confirmed["grammar_expansions"]
        .as_array()
        .into_iter()
        .flatten()
        .collect();
    hashes.extend(
        expansions
            .iter()
            .filter_map(|rule| rule["native_rule_hash"].as_str())
            .map(rule_hash),
    );
    let names: BTreeSet<&str> = expansions
        .iter()
        .filter_map(|rule| rule["native_rule_name"].as_str())
        .collect();
    let verified = verified_status(doc);
    if !verified {
        // Without a verified status the reviewed branch must match the same
        // original text, and its references identify the native rule.
        if annotation["association_basis"].as_str()
            != Some("exact_resource_text_native_grammar_match")
            || !annotation_accepted(annotation)
        {
            return false;
        }
        let refs: Vec<Vec<&str>> = annotation["review_refs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|reference| reference.split(':').collect())
            .collect();
        if refs.is_empty()
            || refs
                .iter()
                .any(|parts| parts.len() != 4 || parts[0] != "native")
        {
            return false;
        }
        hashes.extend(refs.iter().map(|parts| rule_hash(parts[2])));
    }
    let known_hash = |hash: &String| SUSPECT_DOWN_HASHES.contains(&hash.as_str());
    let known_name = |name: &&str| SUSPECT_DOWN_NAMES.contains(name);
    let associated = !hashes.is_empty() || !names.is_empty();
    associated && hashes.iter().all(known_hash) && names.iter().all(known_name)
}

/// A copy of the fact with its unit in display form, when that changes it.
///
/// Writing and clearing both go through this so a variant spelling keys the
/// same row as the canonical one.
fn canonical_fact(fact: &Fact) -> Option<Fact> {
    if fact.target != "deployment" {
        return None;
    }
    let unit = fact.values.get("unit")?;
    let canonical = support::canonical_unit(unit);
    (canonical != unit).then(|| {
        let mut copy = fact.clone();
        copy.values.insert("unit".into(), canonical.into());
        copy
    })
}

/// Read the reviewed place-name repairs.
fn read_glosses(database: &Db) -> Result<Glosses> {
    let mut rows = database.prepare(
        "SELECT slot_name,value_en,value_zh,original_zh_variants_json \
         FROM official_parameter_translations",
    )?;
    let mut glosses = BTreeMap::new();
    while rows.step()? {
        let slot = rows.text(0);
        let english = rows.text(1);
        let chinese = rows.text(2);
        if slot.is_empty() || english.is_empty() || chinese.is_empty() {
            continue;
        }
        let originals: BTreeSet<String> = serde_json::from_str::<Vec<String>>(&rows.text(3))
            .unwrap_or_default()
            .into_iter()
            .collect();
        glosses.insert((slot, english), (chinese, originals));
    }
    Ok(glosses)
}

fn wanted_level(rule: &str) -> Option<u8> {
    let suffix = rule
        .strip_prefix("dispatch: transition from wanted to heat ")
        .or_else(|| rule.strip_prefix("dispatch: transition from heat to wanted "))?;
    let (level, unit) = suffix.split_once(' ')?;
    let level: u8 = level.parse().ok()?;
    (matches!(unit, "star" | "stars") && (1..=6).contains(&level)).then_some(level)
}

fn clean(value: &Value) -> Option<String> {
    let text: String = value
        .as_str()?
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(96)
        .collect();
    (!text.is_empty()).then_some(text)
}

/// 一次警频观察的解析结果。调用方据此决定是否缓存同一发生实例：只有
/// 成功或语义上确定的结果才永久（按去重窗口）结案；数据库读取错误等
/// 暂态失败保持可重试（C02）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObserveOutcome {
    /// 解析出至少一条事实或结束摘要并交给状态机。
    Accepted,
    /// Metadata 存在但 report 是合法的空报告（`no_effect`）。
    Empty,
    /// 同一发生实例已在成功去重窗口内。
    Duplicate,
    /// 超过 90 秒历史窗口的迟到报告。
    TooOld,
    /// Metadata 中查不到该资产（按当前 catalog 版本负缓存）。
    NotFound,
    /// 没有可用的 Metadata catalog（频道重启/资源更新后重新尝试）。
    NoCatalog,
}

#[cfg(any(windows, test))]
#[derive(Clone)]
struct CachedDisplay {
    generation: u64,
    built_at: f64,
    next_change_at: Option<f64>,
    trace_enabled: bool,
    card: Option<display_model::DisplayCard>,
}

/// L13：一条事实或一个组件在某一时刻的生命周期状态。
///
/// 记的是「现在按哪条规则、哪个时钟、处在哪一档」，不是卡面上显示的文字：
/// 事实被老化、组件被收起时，这里能说出它是被哪条规则收走的。
#[cfg(any(windows, test))]
#[derive(Clone, Debug, PartialEq)]
struct LifecycleState {
    freshness: lifecycle::Freshness,
    /// 生效规则的标识（档位 + 阈值）。
    rule_id: String,
    /// 这条规则的参考时刻（事实级是观察时刻，组件级是该组件的时钟）。
    reference_at: f64,
    fresh_until: f64,
    stale_at: Option<f64>,
    historical_at: Option<f64>,
    hide_at: Option<f64>,
    /// 事实被观察到 / 最后一次被确认的时刻。
    observed_at: f64,
    /// 组件名（事实级为 None）。
    component: Option<String>,
}

/// L13：状态变化的一条边沿（从哪一档到哪一档，为什么）。
#[cfg(any(windows, test))]
#[derive(Clone, Debug, PartialEq)]
struct LifecycleEdge {
    key: String,
    from: Option<lifecycle::Freshness>,
    to: Option<lifecycle::Freshness>,
    reason: &'static str,
    state: Option<LifecycleState>,
}

/// 状态变化的边沿：新增、状态改变、消失。
///
/// 纯函数，不碰全局状态——追踪写入是它的一个调用方，测试直接比对这个列表。
#[cfg(any(windows, test))]
fn lifecycle_edges(
    previous: &BTreeMap<String, LifecycleState>,
    current: &BTreeMap<String, LifecycleState>,
) -> Vec<LifecycleEdge> {
    let mut edges = Vec::new();
    for (key, state) in current {
        match previous.get(key) {
            None => edges.push(LifecycleEdge {
                key: key.clone(),
                from: None,
                to: Some(state.freshness),
                reason: "added",
                state: Some(state.clone()),
            }),
            Some(old) if old.freshness != state.freshness => edges.push(LifecycleEdge {
                key: key.clone(),
                from: Some(old.freshness),
                to: Some(state.freshness),
                reason: lifecycle_reason(old.freshness, state.freshness),
                state: Some(state.clone()),
            }),
            Some(_) => {}
        }
    }
    for (key, old) in previous {
        if !current.contains_key(key) {
            edges.push(LifecycleEdge {
                key: key.clone(),
                from: Some(old.freshness),
                to: None,
                reason: "removed",
                state: Some(old.clone()),
            });
        }
    }
    edges
}

/// 状态变化的原因（哪条阈值被跨过）。
#[cfg(any(windows, test))]
fn lifecycle_reason(from: lifecycle::Freshness, to: lifecycle::Freshness) -> &'static str {
    use lifecycle::Freshness;
    match to {
        Freshness::Known if from == Freshness::Fresh => "fresh_expired",
        Freshness::Stale => "stale_expired",
        Freshness::Historical => "historical_expired",
        Freshness::Hidden => "hide_expired",
        Freshness::Fresh => "clock_reset",
        Freshness::Known => "restored",
    }
}

#[derive(Default)]
pub struct Status {
    recent: VecDeque<(String, f64)>,
    reports: Vec<(f64, Report)>,
    checkpoint: Intelligence,
    checkpoint_at: Option<f64>,
    facts: Intelligence,
    #[allow(dead_code)] // 只在旧 `card()` 的翻页寿命里读；设置写入仍然保留
    idle_seconds: Option<u8>,
    /// Live wanted stars from the game. `None` means the level could not be read.
    wanted_stars: Option<u8>,
    /// Audio time of a wasted or busted stinger. Reports that started at or before it stay out.
    pursuit_boundary: Option<f64>,
    /// 上游 `PoliceState._idle_boundary`：整轮警情因静默被清空的那一刻。
    ///
    /// 清空之后，旧时间戳的报告不能再把这一轮重新播种——上游
    /// `apply()` 的 `stamp < self._idle_boundary` 就地拒绝。恰好落在边界上的
    /// 那一条属于新一轮，上游特意留着。
    idle_boundary: Option<f64>,
    /// 事实状态每次发生变化就递增；卡面缓存只在状态没变且还没到下一次
    /// 时间变化时复用（每 100ms 重建整张卡是热路径上最大的重复工作）。
    #[cfg(any(windows, test))]
    display_generation: u64,
    #[cfg(any(windows, test))]
    display_cache: std::sync::Mutex<Option<CachedDisplay>>,
    /// L13：上一次采样时每条事实/组件所处的生命周期档位。用来只记录
    /// 「真的变了」的边沿，而不是每 100ms 重复一次。
    #[cfg(any(windows, test))]
    lifecycle_states: std::sync::Mutex<BTreeMap<String, LifecycleState>>,
    /// 卡头标题的最短驻留（防抖）：连续播报让标题来回跳时，先停在旧标题上。
    #[cfg(any(windows, test))]
    heading_hold: Option<HeadingHold>,
}

/// 一次警情的生命周期。
///
/// 时间流逝不是结束的理由：只有明确的边界（撤回 / 追捕结束 / 疑似归零）或
/// 下一轮的第一条有效事实才会切换状态。写成显式状态机，是为了让「卡片一直
/// 挂着」变成结构上的保证，而不是靠某个 `hold` 布尔量在卡面那层兜住。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Incident {
    /// 还没听到过任何有效警情。
    #[default]
    Idle,
    /// 正在归并并展示本轮警情。
    Active,
    /// 本轮已结束，保留结束摘要，直到下一轮的第一条事实到来。
    Ended,
}

/// 卡头标题防抖用的驻留状态（只看显示，不进事实修订指纹）。
#[cfg(any(windows, test))]
#[derive(Clone)]
struct HeadingHold {
    text: String,
    tone: display_model::Tone,
    headline_at: Option<f64>,
    next_change_at: Option<f64>,
    since: f64,
}

#[derive(Clone, Default)]
struct Intelligence {
    fields: BTreeMap<FieldKey, KnownField>,
    terminal: Option<(&'static str, f64)>,
    updated: Option<f64>,
    /// 本轮警情的生命周期状态。
    incident: Incident,
    /// 本轮警情第一条事实的时刻；只用于「最后通报」这类措辞，不上界面。
    incident_start: Option<f64>,
    last_contact: Option<f64>,
    /// 最近一次「可靠目视」的时刻（方案 V4 §06.3）。
    ///
    /// 与 `last_contact` 分开：`last_contact` 也会被追捕阶段的通报刷新，
    /// 拿它当「又看到人了」会把一次阶段更新误当成重新目视。
    last_sighting: Option<f64>,
    pursuit_active: bool,
    /// Once two people, or a split, have been reported, later anonymous facts stay anonymous.
    several_people: bool,
    /// 真的描述了两个人以上，或通报过嫌犯已分散。上游把复数 "suspects" 的调度
    /// 用语也落成 `suspects: multiple`（「多名嫌犯」），那是泛指，现场可能只描述了
    /// 一个人，所以只有这里为真时才放弃「唯一的人」绑定。
    described_many: bool,
    /// The one named person anonymous appearance and clothing attach to.
    sole_person: Option<String>,
    /// 稳定的逻辑轮次 ID：只有新一轮开始（Idle/Ended → Active）才递增，
    /// 结束摘要和 `incident_start` 的时间格式化都不改写它（C03）。
    round_id: u64,
    /// 上游 `status['intelligenceUpdate']`：最近一次有效清除（clear）的时刻。
    #[cfg(any(windows, test))]
    intelligence_update: Option<f64>,
    /// 上游 `status['wantedStyle']`：上一次刷新得到的通缉样式（状态不变时沿用其时间）。
    #[cfg(any(windows, test))]
    wanted_style: Option<upstream::WantedStyle>,
    /// 上游 `PoliceState._last_activity`：最近一次「活动事实真的变了」的时刻。
    ///
    /// 只有活动事实真的变了才刷新它：重复播报、未确认的候选、纯字幕都不算，
    /// `lastReport` 那类诊断数据单独变化也不算。播放时钟上连续
    /// `expiry::PURSUIT_IDLE_SEC` 秒没有刷新，就清空整轮警情。
    last_activity: Option<f64>,
}

/// 证据来源的分类（方案 V4 §05.1 / §06）。
///
/// 上游的 `source` 只有 `officer` / `witness` / `cctv` / `tracker` 四个词，
/// 标题要区分「警方目视」和「有人打电话说看见了」，所以先归类再判定。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReportSource {
    /// 警员/调度：警方自己的观察。
    Police,
    /// 目击者、报案人。
    Witness,
    /// 监控、摄像。
    Monitor,
    /// 追踪器。
    Tracker,
    /// 没写来源。
    Unknown,
}

/// reviewed 旧格式（没有 source 限定词）按警方现场信息处理，保持老测试与
/// 已有人工审阅报告的行为；明确写了 unknown/witness/tracker 的来源不在此列。
fn is_police_visual_source(fact: &Fact) -> bool {
    fact.value("source").is_empty() || report_source(fact.value("source")) == ReportSource::Police
}

/// 把原始来源词归类。
fn report_source(raw: &str) -> ReportSource {
    let text = raw.trim().to_ascii_lowercase();
    if text.is_empty() {
        return ReportSource::Unknown;
    }
    let hit = |words: &[&str]| words.iter().any(|word| text.contains(word));
    if hit(&[
        "witness",
        "civilian",
        "bystander",
        "caller",
        "目击",
        "市民",
        "路人",
        "报案",
    ]) {
        return ReportSource::Witness;
    }
    if hit(&["cctv", "camera", "monitor", "surveillance", "监控", "摄像"]) {
        return ReportSource::Monitor;
    }
    if hit(&["tracker", "gps", "追踪", "定位"]) {
        return ReportSource::Tracker;
    }
    if hit(&[
        "officer", "police", "unit", "dispatch", "patrol", "警员", "警方", "调度",
    ]) {
        return ReportSource::Police;
    }
    ReportSource::Unknown
}

/// 一条阶段信号：状态、观测时刻、它自己的生命周期、来源。
#[derive(Clone, Debug)]
pub(crate) struct PhaseSignal {
    pub state: String,
    pub text: String,
    pub observed_at: f64,
    pub freshness: lifecycle::Freshness,
    pub source: ReportSource,
    /// 这条信号下一次新鲜/历史边界变化的音频时刻（供卡面预约重算）。
    pub next_change_at: Option<f64>,
}

impl PhaseSignal {
    /// 这条信号自己是不是已经旧了（标题要历史化）。
    pub(crate) fn is_stale(&self) -> bool {
        self.freshness.dimmed()
    }
}

/// 标题判定用的状态投影（方案 V4 §06 / E04）。
///
/// 它不是第二套状态机：每一条都取自 `self.fields` 里已经归并好的事实，而且
/// 都经过「可靠当前报告」过滤（排除未来、历史、疑似，以及已经收起的）。
#[derive(Clone, Debug, Default)]
pub(crate) struct StatusContext {
    /// 当前追捕阶段（全局）。
    pub pursuit: Option<PhaseSignal>,
    /// 全局跟丢：阶段级 `visual_lost` 或全局目视 `lost`。
    pub loss: Option<PhaseSignal>,
    /// 警方当前目视。
    pub visual: Option<PhaseSignal>,
    /// 警方重新目视。
    pub regained: Option<PhaseSignal>,
    /// 任一可靠目视（含目击者/监控），用来判断「有没有又看到人」。
    pub sighting: Option<PhaseSignal>,
    /// 搜寻（全局）。
    pub search: Option<PhaseSignal>,
    /// 区域警戒（全局）。
    pub heat: Option<PhaseSignal>,
    /// 只有目击者/监控的报告。
    pub witness_report: Option<PhaseSignal>,
    /// 来源不明或追踪器声称看到目标：是通报，不是警方目视。
    pub reported_sighting: Option<PhaseSignal>,
    /// 单位/车辆范围的跟丢：单列提示，不覆盖全局人物目视。
    pub scoped_loss: Option<PhaseSignal>,
    /// 只有疑似发现。
    pub suspected: Option<PhaseSignal>,
    /// 最近一次可靠目视的时刻。
    pub last_sighting: Option<f64>,
}

impl StatusContext {
    /// 跟丢之后有没有又看到人（方案 V4 §06.3）。
    pub(crate) fn sighted_after_loss(&self) -> bool {
        let Some(loss) = self.loss.as_ref() else {
            return false;
        };
        if self
            .last_sighting
            .is_some_and(|time| time > loss.observed_at)
        {
            return true;
        }
        self.sighting
            .as_ref()
            .is_some_and(|signal| signal.observed_at > loss.observed_at)
    }
}

/// 取更新的那条信号。
fn keep_newer(slot: &mut Option<PhaseSignal>, signal: PhaseSignal) {
    match slot {
        Some(current) if current.observed_at >= signal.observed_at => {}
        _ => *slot = Some(signal),
    }
}

#[derive(Clone, Eq, Ord, PartialEq, PartialOrd)]
struct FieldKey {
    target: String,
    subject: String,
    detail: String,
}

/// 一条被确认过的事实。
///
/// 四个时间戳各管一件不同的事，别再合并成一个「更新时间」——上游把它们分开记，
/// 就是为了让「刚才说过什么」「这条多久没变」「这条什么时候第一次出现」互不
/// 干扰（方案 §05）。
#[derive(Clone)]
#[allow(dead_code)] // 时间字段与 `revision` 下一轮接进渲染层，先保证写入正确
struct KnownField {
    values: BTreeMap<String, String>,
    observed_at: f64,
    source: String,
    /// 本字段第一次被通报的时刻（音频时钟）。
    first_seen_at: f64,
    /// 最近一次被通报确认的时刻；同一件事重复播报也会刷新。
    ///
    /// 与 `observed_at` 分开：「被提醒某个地点」不会把那个地点的观察时间变新
    /// （`observed_at` 保留原值），但它确实是被重新通报了一次。
    last_reported_at: f64,
    /// 内容最后一次真正改变的时刻；同一件事重复播报**不**刷新。
    last_changed_at: f64,
    /// 内容变化次数。片段级高亮用它判断「这一行是不是刚变过」，时间流逝不算。
    revision: u32,
}

impl KnownField {
    fn new(
        values: BTreeMap<String, String>,
        observed_at: f64,
        source: String,
        reported_at: f64,
    ) -> Self {
        Self {
            values,
            observed_at,
            source,
            first_seen_at: reported_at.min(observed_at),
            last_reported_at: reported_at,
            last_changed_at: observed_at,
            revision: 0,
        }
    }

    /// 用新的一次通报续写这条事实，同时保留它的来历时间与变化计数。
    ///
    /// 只有内容真的变了才推 `last_changed_at` 与 `revision`；同一件事再说一遍
    /// 只是 `last_reported_at` 前移，界面上不该闪一下。
    fn renewed(mut self, next: KnownField) -> Self {
        // 方案 V2 §D08：比「语义内容」，不比每次都会变的组件时钟
        // （`modelUpdatedAt` 之类）。同一件事再说一遍不该让片段重新高亮。
        let changed = keys::semantic_values(&self.values) != keys::semantic_values(&next.values);
        self.values = next.values;
        self.observed_at = next.observed_at;
        self.source = next.source;
        self.first_seen_at = self.first_seen_at.min(next.first_seen_at);
        self.last_reported_at = self.last_reported_at.max(next.last_reported_at);
        if changed {
            self.last_changed_at = next.observed_at;
            self.revision = self.revision.saturating_add(1);
        }
        self
    }
    fn value(&self, name: &str) -> &str {
        self.values
            .get(name)
            .map(String::as_str)
            .unwrap_or_default()
    }

    #[cfg(test)]
    fn definite_current_report(&self) -> bool {
        self.value("evidenceCertainty") != "possible"
            && !matches!(self.value("timeScope"), "future" | "historical")
    }
}

#[cfg(test)]
struct SearchHeading<'a> {
    text: String,
    included: [Option<&'a FieldKey>; 3],
}

/// 一条只报载具类别的「特殊载具」通报是不是在说另一辆车。
///
/// 「嫌犯开着一辆拖拉机」在元数据里是 `mode: vehicle` + 具体类别；如果卡片
/// 上还记着之前报的型号（或另一个类别），按换车处理，旧型号不再保留。
/// 只写了 `mode: vehicle` 而没有类别（「嫌犯在车里」）不算换车——那种笼统
/// 说法仍保留已知车型；同时点名型号的通报是补充说明，也不算。
fn names_another_vehicle(fact: &Fact, old: &KnownField) -> bool {
    if fact.value("mode") != "vehicle"
        || !fact.value("model").is_empty()
        || !fact.value("modelKey").is_empty()
    {
        return false;
    }
    let class = [fact.value("vehicleClassKey"), fact.value("vehicleClass")]
        .into_iter()
        .find(|value| !value.is_empty());
    let Some(class) = class else {
        return false;
    };
    let old_model = !old.value("model").is_empty() || !old.value("modelKey").is_empty();
    let old_class = [old.value("vehicleClassKey"), old.value("vehicleClass")]
        .into_iter()
        .find(|value| !value.is_empty());
    old_model || old_class.is_some_and(|old_class| old_class != class)
}

/// 播音没直接说「看见」，但事实本身是警员当场看到嫌犯
/// （`police_semantics.py:218-253`）：这类情报上游补一条目视。
/// 只有经过审阅的「新事件」才开启新一轮警情。外貌补充、一般支援、追踪器、
/// 询问、疑似报告和旧确认迟到的重放都不算。
fn fact_starts_incident(fact: &Fact) -> bool {
    if fact.operation == "clear"
        || matches!(fact.value("timeScope"), "future" | "historical")
        || fact.value("evidenceCertainty") == "possible"
    {
        return false;
    }
    match fact.target.as_str() {
        "wantedPhase" => matches!(fact.value("state"), "pursuit" | "heat" | "visual_lost"),
        "visual" => {
            matches!(fact.value("state"), "visual" | "regained") && is_police_visual_source(fact)
        }
        "location" => {
            keys::location_slot(fact.value("role")) == Some("incident")
                && report_source(fact.value("source")) == ReportSource::Police
        }
        _ => false,
    }
}

fn visual_state(fact: &Fact) -> Option<&str> {
    fact.values.get("state").map(String::as_str)
}

fn implies_sighting(report: &Report) -> bool {
    if report
        .facts
        .iter()
        .any(|fact| fact.target == "visual" && visual_state(fact) == Some("lost"))
    {
        // 刚跟丢的时候，不能再补一条「看见了」把它压掉。
        return false;
    }
    if report.facts.iter().any(|fact| {
        fact.target == "visual" && matches!(visual_state(fact), Some("visual" | "regained"))
    }) {
        return false;
    }
    report.facts.iter().any(|fact| {
        person_fact(&fact.target)
            && fact.value("source") == "officer"
            && fact.value("actionPhase") == "observed"
            && fact.value("timeScope") == "current"
            && fact.value("evidenceCertainty") == "asserted"
            && !matches!(
                fact.value("subjectScope"),
                "shooter" | "unidentified_driver"
            )
    })
}

fn person_fact(target: &str) -> bool {
    matches!(target, "appearance" | "clothing" | "threat")
}

/// Places too small to point at (`police_semantics.py:155,188`). A suspect
/// "last seen in the bushes" leaves the player with nothing to drive to, so the
/// row is dropped rather than shown.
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

/// Plain patrol strength and the other services are not backup units upstream
/// (`police_semantics.py:157,187`): the dispatch already said so in the feed,
/// and repeating it as a deployment row under the suspect crowds out the units
/// that actually arrived. Units outside this list still pass, so custom packs
/// that name their own units keep working.
const NON_SUPPORT_UNITS: [&str; 4] = ["警力", "急救", "消防", "增援"];

/// The ten melee rules upstream treats as "suspect is armed"
/// (`police_semantics. MELEE_RULES`).
const MELEE_RULES: [&str; 10] = [
    "2fc5c9b8", "51c895a1", "73ec6e80", "59e083fc", "6a9e92d1", "7311ddbc", "8c5aee90", "9a388664",
    "c99bcd0c", "e76fb975",
];

/// 审阅过的台词引用：句子本身就在说「我们在跟着他」，只是被标成纯字幕。
/// 上游按这几组引用补事实（`police_semantics.py:13-22,108-113`）。
const PERSON_FOLLOWING: [&str; 4] = [
    "speech:035162",
    "speech:030177",
    "speech:030470",
    "speech:030807",
];
const VISIBLE_FOLLOWING: [&str; 5] = [
    "speech:035162",
    "speech:030177",
    "speech:030470",
    "speech:030807",
    "speech:002158",
];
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

/// Upstream's "suspect got into another car" commentary rule
/// (`police_semantics.py:224-229`).
const VEHICLE_FOUND_RULE: &str = "commentary: update - found suspect in a new vehicle";

/// And the one that says the roadblock is behind us (`police_semantics.py:255-257`).
const ROADBLOCK_RULE: &str = "suspect runs through roadblock";

/// The short stage word a unit notice carries (`police_ui_metadata.py:899-901`).
fn stage_word(stage: &str) -> &'static str {
    match stage {
        "unavailable" => "不可用",
        "on_scene" | "arrived" | "deployed" | "set" => "已到场",
        "withdrawing" => "撤离中",
        "withdrawn" => "已撤离",
        "en_route" | "responding" => "在途",
        _ => "通报",
    }
}

fn synthesized(target: &str, state: &[(&str, &str)]) -> Fact {
    Fact {
        target: target.into(),
        operation: "set".into(),
        values: state
            .iter()
            .map(|&(key, value)| (key.into(), value.into()))
            .collect(),
    }
}

/// Whether the report puts eyes on a person (as opposed to a vehicle):
/// a visual whose target is a person, or a visual together with on-foot
/// movement in the same report (upstream `police_ui_metadata.py:524-527`).
/// 这条报告是否目视确认了人物，以及确认的是哪些主体。
///
/// 返回 `None` 表示没有人物目视；`Some(空)` 表示未限定主体的目视（例如旧的
/// 无 subjectId 事实，沿用整卡标记）；`Some([subject...])` 表示只确认了这些
/// 主体，不能把其他人物也标成「已知」。
fn observed_person_subjects(report: &Report) -> Option<Vec<String>> {
    let mut visual = false;
    let mut person = false;
    let mut on_foot = false;
    for fact in &report.facts {
        match fact.target.as_str() {
            "visual" => {
                visual = true;
                person |= matches!(
                    fact.value("targetKind"),
                    "person" | "suspect" | "individual"
                );
            }
            "mobility" => {
                on_foot |= matches!(fact.value("mode"), "foot" | "on_foot");
            }
            _ => {}
        }
    }
    if !(person || (visual && on_foot)) {
        return None;
    }
    let mut subjects: Vec<String> = Vec::new();
    let mut unscoped = false;
    for fact in &report.facts {
        let observing = match fact.target.as_str() {
            "visual" => {
                matches!(
                    fact.value("targetKind"),
                    "person" | "suspect" | "individual"
                ) || (visual && on_foot)
            }
            "mobility" if visual && on_foot => {
                matches!(fact.value("mode"), "foot" | "on_foot")
            }
            _ => false,
        };
        if !observing {
            continue;
        }
        let subject = fact.key().map(|key| key.subject).unwrap_or_default();
        if subject.is_empty() {
            unscoped = true;
        } else if !subjects.contains(&subject) {
            subjects.push(subject);
        }
    }
    if unscoped || subjects.is_empty() {
        Some(Vec::new())
    } else {
        Some(subjects)
    }
}

fn sighting(detail: &str) -> bool {
    matches!(detail, "known" | "possible" | "historical" | "incident")
}

/// Fold full-width characters to their half-width forms.
///
/// A place can bind as `１２号公路` in one alias and `12号公路` in another; they
/// are the same name. This is the part of NFKC that matters for these names:
/// the full-width ASCII block, the ideographic space, and the full-width
/// comma. Comparing without it made one place look like two.
fn width_fold(text: &str) -> String {
    text.chars()
        .map(|character| match character {
            '\u{3000}' => ' ',
            '\u{FF01}'..='\u{FF5E}' => {
                char::from_u32(character as u32 - 0xFEE0).unwrap_or(character)
            }
            other => other,
        })
        .collect()
}

/// The place name without the word that introduced it.
///
/// A slot bound as `at the Windward Islands` or `位于西风群岛` is the same place
/// as `Windward Islands`, and the row already says what the place is for. A
/// leading preposition would only repeat that. Upstream strips the same set.
fn strip_place_lead(place: &str) -> String {
    // The same four forms upstream strips, and nothing more: a longer list
    // would eat the first word of a real name.
    let mut text = place.trim();
    loop {
        let lowered = text.to_lowercase();
        let lead = ["at the ", "at ", "位于", "在"]
            .into_iter()
            .find(|prefix| lowered.starts_with(prefix));
        match lead {
            Some(prefix) => text = text[prefix.len()..].trim_start(),
            None => break,
        }
    }
    text.to_string()
}

/// 地点名末尾的句末标点去掉。
///
/// 中文库里的地点常写成整句：「在汤普森大街上的蟹蟹妈妈！」。地点在卡上
/// 是名词短语（后面还要接「（监控）」这类来源），带着句号会变成
/// 「最后已知位置：…蟹蟹妈妈！（监控）」，标点卡在词中间。
fn strip_place_tail(place: &str) -> String {
    place
        .trim()
        .trim_end_matches(&['！', '!', '。', '.'][..])
        .trim_end()
        .to_string()
}

/// 方向统一成中文说法。
///
/// 库里既有「北」也有「向北」，直接显示会出现「最后通报北」这种半截话。
pub(crate) fn normalize_direction(direction: &str) -> String {
    match direction.trim() {
        "北" => "向北".to_owned(),
        "南" => "向南".to_owned(),
        "东" => "向东".to_owned(),
        "西" => "向西".to_owned(),
        other => other.to_owned(),
    }
}

/// One place written two ways, as a key for comparing two aliases.
///
/// A grammar slot can be read as `Windward Islands` in one alias and
/// `in the Windward Islands` in another; both name the same place. Upstream
/// strips the leading preposition and article before comparing, and so does
/// this: without it the two aliases vote each other out and the card loses a
/// place both of them reported.
fn place_key(label: &str) -> String {
    let folded = width_fold(label);
    let mut words: Vec<&str> = folded.split_whitespace().collect();
    if words
        .first()
        .is_some_and(|word| matches!(word.to_lowercase().as_str(), "in" | "on" | "at" | "near"))
    {
        words.remove(0);
        if words
            .first()
            .is_some_and(|word| word.eq_ignore_ascii_case("the"))
        {
            words.remove(0);
        }
    }
    words.join(" ").to_lowercase()
}

/// The name the card calls a known suspect by.
///
/// A reviewed annotation may carry the full name while the native rule carries
/// the short one. Both name the same person, so the card uses the short form
/// whichever source wrote it, and the row cannot change wording between them.
fn short_name(name: &str) -> &str {
    match name.trim() {
        "杰森·杜瓦尔" | "jason duval" => "杰森",
        "露西娅·卡米诺斯" | "lucia caminos" => "露西娅",
        other => other,
    }
}

fn subject_id(id: &str) -> &str {
    match id {
        "unassigned" | "unknown" | "unattributed" => "",
        "suspect" => "suspect_single",
        "first" => "suspect_a",
        "second" => "suspect_b",
        "third" => "suspect_c",
        _ => id,
    }
}

fn location_role(role: &str) -> Option<&'static str> {
    // 方案 V2 §3.3：角色归一只有一份实现，槽位表在 `keys` 里。
    keys::location_slot(role)
}

/// 方案 V3 §04.4：方向统一入槽。
///
/// 一条 effect 同时带地点和方向时拆成两条结构化事实——地点（去掉方向）与
/// 方向（归一到 `travel_direction`），共享同一次播报与同一个主体。这样
/// 「地点 · 向北」不会变成两条互相矛盾的方向，方向也能按自己的 20 秒窗口
/// 单独过期。只有方向没有地点的通报直接归一：方向不要求有地点。
///
/// 警方一侧的方向（`unit_*`/`police_*` 角色）留在原地，不提升为嫌犯方向；
/// 案发地点（`incident`）带方向时也不拆——那是案发地的方位，不是嫌犯动态。
fn direction_fact(fact: &Fact, text: String) -> Fact {
    let mut values = fact.values.clone();
    values.insert("direction".into(), text);
    values.remove("place");
    values.remove("placeKey");
    values.remove("placeLabelEn");
    values.insert("role".into(), "suspect_travel_direction".into());
    // 独立方向与「地点 + 方向」不是同一次播报，不能在显示层合并。
    // 已经带标记的（由地点拆分出来的方向）保留原标记。
    values
        .entry("reportOccurrence".into())
        .or_insert_with(|| "direction".into());
    Fact {
        target: fact.target.clone(),
        operation: fact.operation.clone(),
        values,
    }
}

fn split_location(fact: &Fact) -> Vec<Fact> {
    let Some(slot) = keys::location_slot(fact.value("role")) else {
        return vec![fact.clone()];
    };
    if slot == "travel_direction" {
        // 上游把方向文字写在 `place` 里的时候也认；归一之后它只带方向。
        let Some(text) = keys::direction_of(&fact.values).or_else(|| keys::place_of(&fact.values))
        else {
            return vec![fact.clone()];
        };
        return vec![direction_fact(fact, text)];
    }
    if !keys::is_suspect_side_slot(slot) {
        return vec![fact.clone()];
    }
    let Some(text) = keys::direction_of(&fact.values) else {
        return vec![fact.clone()];
    };
    // A route report that carries a real direction but no place is a suspect
    // travel direction, not an empty location row. Only the explicit suspect
    // side (route included) converts; police destinations never do.
    if keys::place_of(&fact.values).is_none() {
        if slot == "travel_route" {
            return vec![direction_fact(fact, text)];
        }
        return vec![fact.clone()];
    }
    let place_text = keys::place_of(&fact.values).expect("checked above");
    let occurrence = format!("inline|{place_text}");
    let mut place_values = fact.values.clone();
    place_values.remove("direction");
    place_values.remove("heading");
    place_values.insert("reportOccurrence".into(), occurrence.clone());
    let mut direction_values = fact.values.clone();
    direction_values.remove("place");
    direction_values.remove("placeKey");
    direction_values.remove("placeLabelEn");
    direction_values.insert("direction".into(), text);
    direction_values.insert("role".into(), "suspect_travel_direction".into());
    direction_values.insert("reportOccurrence".into(), occurrence);
    vec![
        Fact {
            target: fact.target.clone(),
            operation: fact.operation.clone(),
            values: place_values,
        },
        Fact {
            target: fact.target.clone(),
            operation: fact.operation.clone(),
            values: direction_values,
        },
    ]
}

impl Fact {
    fn value(&self, name: &str) -> &str {
        self.values
            .get(name)
            .map(String::as_str)
            .unwrap_or_default()
    }

    fn key(&self) -> Option<FieldKey> {
        let subject = match self.target.as_str() {
            "deployment" => self.value("unit"),
            // A tracker's identity is the tracker id, not whichever suspect a
            // report happened to attach it to. Same id always overwrites its
            // previous state; different ids stay independent lines.
            "tracker" if !self.value("trackerId").is_empty() => "",
            _ => subject_id(self.value("subjectId")),
        };
        let detail: String = match self.target.as_str() {
            "location" => {
                // 方案 V2 §3.3：角色先归一到槽位，再按确定性细分。
                let slot = keys::location_slot(self.value("role"))?;
                match slot {
                    "known"
                        if self.value("evidenceCertainty") == "possible"
                            || self.value("role").starts_with("possible_") =>
                    {
                        "possible".to_owned()
                    }
                    "known" if self.value("timeScope") == "historical" => "historical".to_owned(),
                    slot => slot.to_owned(),
                }
            }
            "clothing" => self.value("part").to_owned(),
            "appearance" => self.value("attribute").to_owned(),
            "visual" => {
                // A vehicle-scoped loss is not the person sighting: it keeps
                // its own slot so it cannot overwrite what officers see of the
                // suspect. An observer-scoped loss likewise stays a unit loss.
                let detail = match self.value("subjectScope") {
                    "suspect_vehicle" | "vehicle" => {
                        format!("vehicle:{}", self.value("observerId"))
                    }
                    "" | "all" | "person" | "suspect" | "unassigned" => {
                        self.value("observerId").to_string()
                    }
                    scope => format!("{scope}:{}", self.value("observerId")),
                };
                // A witness/monitor/tracker/unknown sighting is not the same
                // observation stream as an officer's own eyes. Keep it in its
                // own slot so it cannot overwrite (or erase) a police visual.
                let source = self.value("source");
                if source.is_empty() || report_source(source) == ReportSource::Police {
                    detail
                } else {
                    let label = match report_source(source) {
                        ReportSource::Witness => "witness",
                        ReportSource::Monitor => "monitor",
                        ReportSource::Tracker => "tracker",
                        ReportSource::Unknown | ReportSource::Police => "unknown",
                    };
                    format!("{detail}|source={label}")
                }
            }
            "tracker" => self.value("trackerId").to_owned(),
            "deployment" => match self.value("instanceScope") {
                "single_unspecified" | "multiple_subset" => self.value("instanceScope").to_owned(),
                _ => String::new(),
            },
            _ => String::new(),
        };
        Some(FieldKey {
            target: self.target.clone(),
            subject: subject.into(),
            detail,
        })
    }

    fn is_terminal(&self) -> bool {
        let whole_clear = self.target == "clear"
            && (self.value("all") == "true"
                || self
                    .value("scope")
                    .split('|')
                    .any(|scope| matches!(scope, "all" | "pursuit" | "all_police_hud")));
        whole_clear
            || (self.target == "wantedPhase"
                && matches!(self.value("state"), "standdown" | "inactive")
                && self.value("timeScope") != "future"
                && self.value("evidenceCertainty") != "possible")
    }

    fn starts_pursuit(&self) -> bool {
        self.target == "wantedPhase"
            && self.operation != "clear"
            && matches!(self.value("state"), "pursuit" | "heat" | "visual_lost")
            && !matches!(self.value("timeScope"), "future" | "historical")
            && self.value("evidenceCertainty") != "possible"
    }
}

impl Status {
    #[cfg(test)]
    fn idle_timeout(&self) -> f64 {
        f64::from(self.idle_seconds.unwrap_or(DEFAULT_POLICE_IDLE_SECONDS))
    }

    /// 采集流断开之后，把卡片上的一切事实忘掉。
    ///
    /// 断开的含义是：之后的音频没法再归到断开前屏幕上那几句播报上。
    /// 字幕那边早就这么做了，卡片原先却留着——断线后屏幕上还挂着断开前
    /// 那一刻的情报，玩家会把它当成正在进行的状态。
    ///
    /// 逐个字段清掉的原因：
    ///
    /// - `recent` / `reports`：去重记录和可重放的报告窗口，留着会让断线前的声音
    ///   在断线后被当成「已经见过」，也可能让它们重新参与重放。
    /// - `checkpoint` / `checkpoint_at`：已经结算的旧事实快照，是上面重放的起点。
    /// - `facts`：当前显示的事实本体。
    /// - `pursuit_boundary`：追捕结束的时间线，属于上一段音频。
    /// - `wanted_stars`：星级是每帧重读的，清掉让下一份报告重新写入。
    ///
    /// **`idle_seconds` 故意不清**：那是用户设置（警情卡翻页时长），不是情报。
    /// 清掉会悄悄把翻页节奏重置回默认值。
    pub fn forget(&mut self) {
        self.clear_state("capture_reset");
    }

    /// 消星（ViceHook 读到通缉等级归零）：整轮追捕结束，卡片事实、重放窗口
    /// 和去重记录都清掉，下一轮追捕从头开始。
    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    pub fn clear_pursuit(&mut self) {
        self.clear_state("wanted_cleared");
    }

    fn clear_state(&mut self, reason: &str) {
        self.invalidate_display();
        #[cfg(any(windows, test))]
        {
            self.heading_hold = None;
        }
        let cleared = self.facts.fields.len();
        let round = self.facts.logical_round_id();
        self.recent.clear();
        self.reports.clear();
        self.checkpoint = Intelligence::default();
        self.checkpoint_at = None;
        self.facts = Intelligence::default();
        self.pursuit_boundary = None;
        // 采集时间线重来，静默清空的边界也跟着作废：否则新时间线上早于旧
        // 边界的报告会被一直拒绝。
        self.idle_boundary = None;
        self.wanted_stars = None;
        if crate::trace::is_enabled() {
            crate::trace::emit(
                "police.incident",
                serde_json::json!({
                    "channel": "police",
                    "action": "reset",
                    "reason": reason,
                    "incident_id": round,
                    "display_epoch": reason,
                    "facts_cleared": cleared,
                    "caption_cleared": true,
                    "audio_time": null,
                }),
            );
        }
    }

    #[cfg(any(windows, test))]
    pub fn set_idle_seconds(&mut self, seconds: u8) {
        self.idle_seconds = Some(seconds);
    }

    /// `Some(0)` closes the card. `Some(1..=6)` keeps it up until the stars
    /// disappear. `None` leaves the idle timeout in charge.
    /// Drop pursuit facts that started at or before the stinger. A later broadcast can still open a new card.
    pub fn end_pursuit(&mut self, stamp: f64) -> bool {
        if !stamp.is_finite()
            || self.pursuit_boundary.is_some_and(|bound| stamp <= bound)
            || self.idle_boundary.is_some_and(|bound| stamp < bound)
        {
            return false;
        }
        self.invalidate_display();
        #[cfg(any(windows, test))]
        {
            self.heading_hold = None;
        }
        let cleared = self.facts.fields.len();
        let round_id = self.facts.round_id;
        self.pursuit_boundary = Some(stamp);
        // 上游 `end_pursuit` 走 `__init__`，静默清空的边界（`_idle_boundary`）
        // 一并归零：追捕结束之后从头计。
        self.idle_boundary = None;
        self.reports.retain(|(onset, _)| *onset > stamp);
        // 方案 V3 §05.2：结束快照要进检查点，否则后续重放会把「追捕已结束」
        // 这句摘要洗掉，卡片变成空白。
        let mut ended = Intelligence {
            round_id,
            ..Default::default()
        };
        ended.terminal = Some(("追捕已结束", stamp));
        ended.incident = Incident::Ended;
        ended.updated = Some(stamp);
        ended.incident_start = Some(stamp);
        ended.trace_incident("end", stamp, "pursuit_stinger", cleared);
        self.checkpoint = ended.clone();
        self.checkpoint_at = Some(stamp);
        self.facts = ended;
        for (time, report) in &self.reports {
            self.facts.apply(report, *time);
        }
        true
    }

    fn invalidate_display(&mut self) {
        #[cfg(any(windows, test))]
        {
            self.display_generation = self.display_generation.wrapping_add(1);
        }
    }

    #[cfg_attr(not(windows), allow(dead_code))] // 只有 Windows 运行时（`plugin`）调用
    pub fn set_wanted_stars(&mut self, stars: Option<u8>) {
        self.wanted_stars = stars.filter(|level| *level <= 6);
    }

    /// 检查 `(id, onset)` 是否该被去重窗口拒绝；返回拒绝原因。
    fn observe_rejection(&mut self, id: &str, onset: f64, now: f64) -> Option<&'static str> {
        self.recent.retain(|(_, time)| now - time < FACT_HISTORY);
        if now - onset >= FACT_HISTORY {
            return Some("too_old");
        }
        if self
            .recent
            .iter()
            .any(|(seen, time)| seen == id && (onset - time).abs() < 0.65)
        {
            return Some("duplicate");
        }
        None
    }

    /// 只有成功解析出报告的实例才进入去重窗口；查找失败/无 Metadata 保持可重试。
    fn remember_report(&mut self, id: &str, onset: f64) {
        self.recent.push_back((id.to_string(), onset));
        if self.recent.len() > REPORT_LIMIT {
            self.recent.pop_front();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn trace_report(
        &self,
        id: &str,
        onset: f64,
        now: f64,
        outcome: &str,
        aliases: usize,
        facts: usize,
        accepted: bool,
        terminal: bool,
    ) {
        if !crate::trace::is_enabled() {
            return;
        }
        crate::trace::emit(
            "police.report",
            serde_json::json!({
                "channel": "police",
                "report_id": format!("rep-{id}@{onset:.3}"),
                "occurrence_id": format!("occ-{id}@{onset:.3}"),
                "audio_id": id,
                "onset": onset,
                "confirmed_at": now,
                "lookup": outcome,
                "alias_count": aliases,
                "fact_count": facts,
                "accepted": accepted,
                "terminal": terminal,
                "audio_time": now,
            }),
        );
    }

    #[cfg(test)]
    pub fn observe(
        &mut self,
        catalog: Option<&Catalog>,
        id: &str,
        onset: f64,
        now: f64,
        aliases: impl FnOnce() -> Result<Vec<String>>,
    ) -> Result<()> {
        self.observe_outcome(catalog, id, onset, now, aliases)
            .map(|_| ())
    }

    /// 与 `observe` 相同，但把解析结果告诉调用方（见 `ObserveOutcome`）。
    pub fn observe_outcome(
        &mut self,
        catalog: Option<&Catalog>,
        id: &str,
        onset: f64,
        now: f64,
        aliases: impl FnOnce() -> Result<Vec<String>>,
    ) -> Result<ObserveOutcome> {
        if let Some(reason) = self.observe_rejection(id, onset, now) {
            self.trace_report(id, onset, now, reason, 0, 0, false, false);
            return Ok(if reason == "duplicate" {
                ObserveOutcome::Duplicate
            } else {
                ObserveOutcome::TooOld
            });
        }
        let (report, alias_count, outcome) = match catalog {
            Some(catalog) => {
                let aliases = match aliases() {
                    Ok(aliases) => aliases,
                    Err(error) => {
                        self.trace_report(id, onset, now, "read_error", 0, 0, false, false);
                        return Err(error);
                    }
                };
                let alias_count = aliases.len();
                match catalog.resolve(&aliases) {
                    Ok(Some(report)) => {
                        let empty = report.facts.is_empty() && report.terminal.is_none();
                        let outcome = if empty { "empty" } else { "found" };
                        (Some(report), alias_count, outcome)
                    }
                    Ok(None) => (None, alias_count, "not_found"),
                    Err(error) => {
                        self.trace_report(
                            id,
                            onset,
                            now,
                            "read_error",
                            alias_count,
                            0,
                            false,
                            false,
                        );
                        return Err(error);
                    }
                }
            }
            None => (None, 0, "no_catalog"),
        };
        match report {
            Some(mut report) => {
                let empty = report.facts.is_empty() && report.terminal.is_none();
                let facts = report.facts.len();
                let terminal = report.terminal.is_some();
                report.asset_id = id.to_string();
                // 只有真正解析出报告的发生实例才进去重窗口。
                self.remember_report(id, onset);
                self.trace_report(id, onset, now, outcome, alias_count, facts, true, terminal);
                self.apply(report, onset, now);
                Ok(if empty {
                    ObserveOutcome::Empty
                } else {
                    ObserveOutcome::Accepted
                })
            }
            None => {
                self.trace_report(id, onset, now, outcome, alias_count, 0, false, false);
                Ok(if outcome == "no_catalog" {
                    ObserveOutcome::NoCatalog
                } else {
                    ObserveOutcome::NotFound
                })
            }
        }
    }

    fn fact_key_id(key: &FieldKey) -> String {
        if key.subject.is_empty() {
            format!("{}/{}", key.target, key.detail)
        } else {
            format!("{}/{}/{}", key.target, key.detail, key.subject)
        }
    }

    fn emit_fact_deltas(
        &self,
        before: &BTreeMap<FieldKey, KnownField>,
        report_id: &str,
        onset: f64,
        now: f64,
    ) {
        if !crate::trace::is_enabled() {
            return;
        }
        let incident_id = self.facts.logical_round_id();
        for (key, field) in &self.facts.fields {
            let base = |op: &str, old: Option<&KnownField>, field: &KnownField| {
                let mut object = serde_json::Map::new();
                object.insert("channel".into(), serde_json::json!("police"));
                object.insert("report_id".into(), serde_json::json!(report_id));
                object.insert("incident_id".into(), serde_json::json!(incident_id));
                object.insert("fact_key".into(), serde_json::json!(Self::fact_key_id(key)));
                object.insert("target".into(), serde_json::json!(key.target));
                object.insert("detail".into(), serde_json::json!(key.detail));
                object.insert("subject".into(), serde_json::json!(key.subject));
                object.insert("op".into(), serde_json::json!(op));
                object.insert(
                    "before".into(),
                    old.map(|old| serde_json::json!(old.values))
                        .unwrap_or(Value::Null),
                );
                object.insert("after".into(), serde_json::json!(field.values));
                object.insert("observed_at".into(), serde_json::json!(field.observed_at));
                object.insert(
                    "last_reported_at".into(),
                    serde_json::json!(field.last_reported_at),
                );
                object.insert(
                    "last_changed_at".into(),
                    serde_json::json!(field.last_changed_at),
                );
                object.insert("revision".into(), serde_json::json!(field.revision));
                object.insert("applied_at".into(), serde_json::json!(now));
                object.insert("audio_time".into(), serde_json::json!(onset));
                Value::Object(object)
            };
            match before.get(key) {
                None => crate::trace::emit("police.fact_delta", base("ADD", None, field)),
                Some(old) if old.values != field.values => {
                    crate::trace::emit("police.fact_delta", base("UPDATE", Some(old), field))
                }
                Some(old)
                    if old.last_reported_at != field.last_reported_at
                        || old.revision != field.revision =>
                {
                    let mut event = base("RECONFIRM", Some(old), field);
                    if let Value::Object(object) = &mut event {
                        object.insert("level_hint".into(), serde_json::json!("debug"));
                    }
                    crate::trace::debug("police.fact_delta", event);
                }
                Some(_) => {}
            }
        }
        for (key, old) in before {
            if !self.facts.fields.contains_key(key) {
                let mut object = serde_json::Map::new();
                object.insert("channel".into(), serde_json::json!("police"));
                object.insert("report_id".into(), serde_json::json!(report_id));
                object.insert("incident_id".into(), serde_json::json!(incident_id));
                object.insert("fact_key".into(), serde_json::json!(Self::fact_key_id(key)));
                object.insert("target".into(), serde_json::json!(key.target));
                object.insert("detail".into(), serde_json::json!(key.detail));
                object.insert("subject".into(), serde_json::json!(key.subject));
                object.insert("op".into(), serde_json::json!("CLEAR"));
                object.insert("before".into(), serde_json::json!(old.values));
                object.insert("after".into(), Value::Null);
                object.insert("applied_at".into(), serde_json::json!(now));
                object.insert("audio_time".into(), serde_json::json!(onset));
                crate::trace::emit("police.fact_delta", Value::Object(object));
            }
        }
    }

    fn apply(&mut self, report: Report, onset: f64, now: f64) {
        self.invalidate_display();
        let report_id = format!("rep-{}@{:.3}", report.asset_id, onset);
        if report.facts.is_empty() && report.terminal.is_none() {
            if crate::trace::is_enabled() {
                crate::trace::emit(
                    "police.report",
                    serde_json::json!({
                        "channel": "police",
                        "report_id": report_id,
                        "audio_id": report.asset_id,
                        "onset": onset,
                        "lookup": "empty",
                        "accepted": false,
                        "outcome": "no_effect",
                        "audio_time": onset,
                    }),
                );
            }
            return;
        }
        if self.pursuit_boundary.is_some_and(|bound| onset <= bound)
            || self.checkpoint_at.is_some_and(|time| onset <= time)
            || self.idle_boundary.is_some_and(|bound| onset < bound)
        {
            if crate::trace::is_enabled() {
                let outcome = if self.pursuit_boundary.is_some_and(|bound| onset <= bound) {
                    "before_boundary"
                } else if self.idle_boundary.is_some_and(|bound| onset < bound) {
                    "before_idle_boundary"
                } else {
                    "before_checkpoint"
                };
                crate::trace::emit(
                    "police.report",
                    serde_json::json!({
                        "channel": "police",
                        "report_id": report_id,
                        "audio_id": report.asset_id,
                        "onset": onset,
                        "accepted": false,
                        "outcome": outcome,
                        "audio_time": onset,
                    }),
                );
            }
            return;
        }
        let tracing = crate::trace::is_enabled();
        let before_fields = tracing.then(|| self.facts.fields.clone());
        // 上游 `apply` 的 `_check_idle(stamp)`：整轮静默到期就在这条报告之前先
        // 清空，随后这条报告就是新一轮的第一条（恰好落在边界上的那条属于
        // 新的一轮，上游特意留着）。
        let clock = now.max(onset);
        self.check_idle(clock);
        let index = self.reports.partition_point(|(time, _)| *time <= onset);
        self.reports.insert(index, (onset, report));
        let settled = self
            .reports
            .partition_point(|(time, _)| now - time >= FACT_HISTORY)
            .max(self.reports.len().saturating_sub(REPORT_LIMIT));
        for (time, report) in self.reports.drain(..settled) {
            self.checkpoint.apply(&report, time);
            self.checkpoint_at = Some(time);
        }
        // Recognition may finish out of order when several units are speaking.
        // Replay bounded recent reports so each field follows the audio timeline.
        self.facts.clone_from(&self.checkpoint);
        for (time, report) in &self.reports {
            self.facts.apply(report, *time);
        }
        if let Some(before) = before_fields {
            self.emit_fact_deltas(&before, &report_id, onset, now);
            crate::trace::debug(
                "police.replay",
                serde_json::json!({
                    "channel": "police",
                    "report_id": report_id,
                    "audio_time": onset,
                    "replay_from": self.reports.first().map(|(time, _)| *time),
                    "replayed_count": self.reports.len(),
                    "settled_count": settled,
                    "checkpoint_at": self.checkpoint_at,
                    "incident_id": self.facts.logical_round_id(),
                    "fields_before": before.len(),
                    "fields_after": self.facts.fields.len(),
                }),
            );
        }
        // 上游 `_reduce` 在合并前先按播放时钟老化一次，迟到重放之后再按当前
        // 时钟老化一次：迟到的频道重放不能把已经过期的事实重新播种。这里在
        // 重放之后老化，效果与上游一致（本项目每次合并都会重放整个窗口，
        // 过期的事实会被重放带回来，所以老化必须落在重放之后）。
        // 星级还在时保留事实（和 `expire` 同一口径），只靠生命周期改写措辞。
        if !self.wanted_stars_active() {
            self.expire_details(clock);
        }
    }

    /// 上游 `PoliceState.expire`：按音频播放时钟推进过期。
    ///
    /// 渲染端每拍都要取一次快照（上游是每 250 ms 一次 `expire(now)`），这里
    /// 就是「没有识别通道发布时，时钟照样往前走」的那一跳。返回值为真表示
    /// 这一跳里整轮警情被清空了（上游的 `idle_timeout`）。
    pub fn expire(&mut self, now: f64) -> bool {
        if !now.is_finite() {
            return false;
        }
        if self.check_idle(now) {
            return true;
        }
        if !self.wanted_stars_active() {
            self.expire_details(now);
        }
        false
    }

    /// ViceHook 读到通缉星级还在（1..=6）。这时整轮不清空，也不按硬寿命
    /// 移除位置/载具/人物事实：卡片保留「最后已知」信息直到消星为止；
    /// 各条事实的生命周期展示规则照常把它们标成历史措辞。
    fn wanted_stars_active(&self) -> bool {
        self.wanted_stars
            .is_some_and(|level| (1..=6).contains(&level))
    }

    /// 上游 `_check_idle`：整轮警情在播放时钟上静默够久就清空。
    ///
    /// 触发时清掉的不只是事实：识别历史（`reports`）、检查点、去重窗口一起
    /// 清，否则旧时间戳的频道重放还能把这一轮重新播种。清空之后留下
    /// `idle_boundary`：比它早的报告一律拒绝，恰好落在边界上的那条属于新
    /// 的一轮。
    fn check_idle(&mut self, now: f64) -> bool {
        // ViceHook 读到星级还在（1..=6）：整轮不按静默清空，卡片保留到消星
        // 为止；消星那一下由 `Stream::set_wanted_stars` 的边沿清场处理。
        if self.wanted_stars_active() {
            return false;
        }
        let Some(last) = self.facts.last_activity else {
            return false;
        };
        let deadline = last + expiry::PURSUIT_IDLE_SEC;
        if now < deadline {
            return false;
        }
        self.idle_reset(deadline);
        true
    }

    /// 上游 `PoliceState.__init__(after=...)`：清空整轮警情与识别历史。
    fn idle_reset(&mut self, deadline: f64) {
        #[cfg(any(windows, test))]
        {
            self.heading_hold = None;
        }
        let cleared = self.facts.fields.len();
        let round = self.facts.logical_round_id();
        let round_id = self.facts.round_id;
        self.invalidate_display();
        self.recent.clear();
        self.reports.clear();
        self.checkpoint = Intelligence::default();
        self.checkpoint_at = None;
        self.facts = Intelligence::default();
        // 静默清空结束的是一轮：新一轮拿一个新的逻辑轮次 ID。
        self.facts.round_id = round_id.wrapping_add(1);
        self.idle_boundary = Some(deadline);
        if crate::trace::is_enabled() {
            crate::trace::emit(
                "police.incident",
                serde_json::json!({
                    "channel": "police",
                    "action": "reset",
                    "reason": "idle_timeout",
                    "incident_id": round,
                    "display_epoch": "idle_timeout",
                    "facts_cleared": cleared,
                    "caption_cleared": false,
                    "audio_time": deadline,
                }),
            );
        }
    }

    /// 上游 `_expire_details`：把过期事实从事实仓库里移除，并重算通缉样式。
    fn expire_details(&mut self, now: f64) {
        if self.facts.fields.is_empty() {
            return;
        }
        let pruned = expiry::prune(&mut self.facts.fields, now);
        if !pruned.facts {
            return;
        }
        self.invalidate_display();
        if !pruned.traits {
            return;
        }
        // 过期不是新的目视，不能唤醒卡片。样式时钟用上一次样式自己的时刻
        // （上游 `stamp = status['wantedStyle']['updatedAt']`），所以「已知
        // 特征」退回「未知特征」时，样式并没有变新。
        #[cfg(any(windows, test))]
        self.refresh_wanted_style();
    }

    /// 事实变了之后重算通缉样式（上游 `_refresh_wanted_style` + `_refresh_action`）。
    #[cfg(any(windows, test))]
    fn refresh_wanted_style(&mut self) {
        let Some(previous) = self.facts.wanted_style.clone() else {
            return;
        };
        let stamp = previous.updated_at;
        let status = upstream::build_with_stamp(
            &self.facts.fields,
            self.facts.intelligence_update,
            Some(&previous),
            Some(stamp),
        );
        self.facts.wanted_style = status.wanted_style.clone();
    }

    #[cfg(test)]
    pub fn card(&mut self, now: f64) -> Option<Card> {
        // 与上游快照、显示模型同一条链路：取快照之前先按播放时钟老化事实。
        self.expire(now);
        let mut card = self.build_card(now)?;
        // 边框的两种状态：通缉等级（越高越红）与「已失去目视」（呼吸）。
        // 都是渲染提示，不参与 `same_facts`，所以不会影响分页。
        card.stars = self.wanted_stars.filter(|level| (1..=6).contains(level));
        card.lost = self.facts.sight_lost();
        card.reported = !card.fields.is_empty() && card.fields.iter().all(|field| field.reported);
        Some(card)
    }

    /// 显示模型入口（方案 V3 §07）。
    ///
    /// 渲染端最终只消费这个返回值：`FactView` → `DisplayCard`。旧的 `card()`
    /// 保留给还没有迁移的路径，两条链路的语义必须一致（回归测试盯这一点）。
    /// 上游 Veyra 状态卡快照（外观设置为 `upstream` 时使用）。
    ///
    /// `now` 是音频播放时钟。上游 `live.py` 的 `snapshot()` 就是先
    /// `police_state.expire(now)` 再取快照，所以这里同样在取快照之前把过期
    /// 的事实从事实仓库里移除：上游快照与卡片链路看到的是同一份事实。
    #[cfg(any(windows, test))]
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn upstream_status(&mut self, now: f64) -> Option<upstream::UpstreamStatus> {
        self.expire(now);
        let status = upstream::build_with(
            &self.facts.fields,
            self.facts.intelligence_update,
            self.facts.wanted_style.as_ref(),
        );
        (!status.is_empty()).then_some(status)
    }

    #[cfg(any(windows, test))]
    #[allow(dead_code)]
    pub fn display_card(&mut self, now: f64) -> Option<display_model::DisplayCard> {
        // 与上游快照同一条链路：取快照之前先按播放时钟老化事实。
        self.expire(now);
        // L13：生命周期边沿每拍都要看，所以放在缓存判断之前——缓存命中也要
        // 知道有没有事实/组件在这 100ms 里过期了。
        self.trace_lifecycle_edges(now);
        let trace_enabled = crate::trace::is_enabled();
        if now.is_finite() {
            let cached = self
                .display_cache
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if let Some(cached) = cached.as_ref() {
                if cached.generation == self.display_generation
                    && cached.trace_enabled == trace_enabled
                    && now >= cached.built_at
                    && cached.next_change_at.is_none_or(|at| at > now)
                {
                    return cached.card.clone();
                }
            }
        }
        let card = self.facts.display_card(now, &mut self.heading_hold);
        let next_change_at = card.as_ref().and_then(|card| card.next_temporal_change_at);
        if now.is_finite() {
            let mut cached = self
                .display_cache
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            *cached = Some(CachedDisplay {
                generation: self.display_generation,
                built_at: now,
                next_change_at,
                trace_enabled,
                card: card.clone(),
            });
        }
        card
    }

    /// L13：采样每条事实与每个组件此刻所处的生命周期档位。
    ///
    /// 事实级用整条规则的档位（组件齐全的事实按裁剪后的值算，组件全过期时
    /// 视为收起）；组件级用各自的规则与各自的时钟——「正沿街逃逸」20 秒
    /// 过期并不代表「黑色轿跑车」也过期。
    #[cfg(any(windows, test))]
    fn lifecycle_snapshot(&self, now: f64) -> BTreeMap<String, LifecycleState> {
        let mut states = BTreeMap::new();
        for (key, field) in &self.facts.fields {
            let fact_id = Self::fact_key_id(key);
            let rule = lifecycle::rule(&key.target, &key.detail, &field.values);
            let slice = component_slice(key, &field.values, field.observed_at, now);
            let freshness = match &slice {
                Some(slice) => {
                    lifecycle::view(&key.target, &key.detail, slice, field.observed_at, now).state
                }
                None => lifecycle::Freshness::Hidden,
            };
            states.insert(
                fact_id.clone(),
                LifecycleState {
                    freshness,
                    rule_id: rule.id(),
                    reference_at: field.observed_at,
                    fresh_until: field.observed_at + rule.fresh,
                    stale_at: rule.stale.map(|stale| field.observed_at + stale),
                    historical_at: rule.historical.map(|value| field.observed_at + value),
                    hide_at: rule.hide.map(|hide| field.observed_at + hide),
                    observed_at: field.observed_at,
                    component: None,
                },
            );
            for (component, state) in component_states(key, &field.values, field.observed_at, now) {
                let clock = keys::component_clock(
                    &key.target,
                    &field.values,
                    &component,
                    field.observed_at,
                );
                let rule =
                    lifecycle::component_rule(&key.target, &component, &key.detail, &field.values);
                states.insert(
                    format!("{fact_id}#{component}"),
                    LifecycleState {
                        freshness: state,
                        rule_id: rule.id(),
                        reference_at: clock,
                        fresh_until: clock + rule.fresh,
                        stale_at: rule.stale.map(|stale| clock + stale),
                        historical_at: rule.historical.map(|value| clock + value),
                        hide_at: rule.hide.map(|hide| clock + hide),
                        observed_at: field.observed_at,
                        component: Some(component),
                    },
                );
            }
        }
        states
    }

    /// L13：输出生命周期状态变化的边沿（只在真的变了的时候写一行）。
    #[cfg(any(windows, test))]
    fn trace_lifecycle_edges(&self, now: f64) {
        if !crate::trace::is_enabled() {
            return;
        }
        let current = self.lifecycle_snapshot(now);
        let edges = {
            let mut previous = self
                .lifecycle_states
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let edges = lifecycle_edges(&previous, &current);
            *previous = current;
            edges
        };
        for edge in edges {
            let Some(state) = edge.state else { continue };
            let fact_id = edge.key.split('#').next().unwrap_or_default();
            crate::trace::emit(
                "police.lifecycle",
                serde_json::json!({
                    "channel": "police",
                    "fact_id": fact_id,
                    "component_id": state.component,
                    "rule_id": state.rule_id,
                    "reference_at": state.reference_at,
                    "fresh_until": state.fresh_until,
                    "stale_at": state.stale_at,
                    "historical_at": state.historical_at,
                    "hide_at": state.hide_at,
                    "from": edge.from.map(|freshness| freshness.name()),
                    "to": edge.to.map(|freshness| freshness.name()),
                    "observed_at": state.observed_at,
                    "changed_at": now,
                    "reason": edge.reason,
                    "audio_time": now,
                }),
            );
        }
    }

    #[cfg(test)]
    fn build_card(&self, now: f64) -> Option<Card> {
        // 卡片保留到下一次更新：不再按「无更新寿命」收起，也不再因为星级归零
        // 就直接消失。警情本身就是低频信息，收起之后玩家再想确认「刚才说谁」
        // 已经没地方看了；这一条跟警频字幕的 `PERSIST_LINE` 是同一个决定。
        //
        // 长会话不会因此堆事实：`fields` 是按 `FieldKey` 归并的 map（同一目标、
        // 同一主体、同一细节只会被新值覆盖），部署行由自己的阶段寿命收口，
        // 所以留下来的永远是「最后一版」而不是历史全量。
        if let Some(card) = self.facts.ending(now) {
            // 结束通告一直留到下一轮的第一条有效事实（`Intelligence::apply`
            // 已经在那一刻清掉了 `terminal`）。一句无关播报不会把它洗掉。
            return Some(card);
        }
        let hold = true;
        // 方案 V2 §3.6 / D12：没有有效事实的播报不该单独撑出一张「收到警频通报」。
        // 卡上只显示真正读出来的情报，以及上一轮留下的结束摘要。
        self.facts.card(now, self.idle_timeout(), hold)
    }
}

/// 标题的主状态：去掉「 · 副标题」后的那一段，用来区分「换了状态」和「同一状态改措辞」。
#[cfg(any(windows, test))]
fn heading_family(text: &str) -> &str {
    text.split(" · ").next().unwrap_or(text).trim()
}

/// 标题防抖：新标题和当前标题不同时，当前标题至少显示 `HEADING_MIN_DWELL_SEC`
/// 才换；到点前先沿用旧标题，并把「到点」作为下一次重绘的时刻交回去。
///
/// 结束摘要和兜底标题不参与防抖——它们是真实的状态结束，等一秒半反而像卡住了。
/// 历史化标题（`上次通报：…`）也立即换，免得老化被推迟。
#[cfg(any(windows, test))]
fn settle_heading(
    hold: &mut Option<HeadingHold>,
    fresh: composer::Heading,
    now: f64,
) -> (composer::Heading, Option<f64>) {
    if fresh.neutral || fresh.tone == display_model::Tone::Ended {
        *hold = None;
        return (fresh, None);
    }
    if let Some(previous) = hold.as_ref() {
        if previous.text == fresh.text {
            // 同一标题：刷新它自己的时间/下一变化，首次出现时刻保持不变。
            if let Some(previous) = hold.as_mut() {
                previous.tone = fresh.tone;
                previous.headline_at = fresh.headline_at;
                previous.next_change_at = fresh.next_change_at;
            }
            return (fresh, None);
        }
        // 同一主状态下的措辞/阶段变化（「失去目视 · 请求搜寻」→「失去目视 · 已下令搜寻」、
        // 「区域警戒 · 目标特征未知」→「区域警戒」）立即生效；只有真换了状态才驻留。
        let same_family = heading_family(&previous.text) == heading_family(&fresh.text);
        if !same_family
            && fresh.tone != display_model::Tone::Historical
            && now < previous.since + HEADING_MIN_DWELL_SEC
        {
            let until = previous.since + HEADING_MIN_DWELL_SEC;
            let held = composer::Heading {
                text: previous.text.clone(),
                tone: previous.tone,
                last_report_at: fresh.last_report_at,
                headline_at: previous.headline_at,
                next_change_at: previous.next_change_at,
                neutral: false,
            };
            return (held, Some(until));
        }
    }
    *hold = Some(HeadingHold {
        text: fresh.text.clone(),
        tone: fresh.tone,
        headline_at: fresh.headline_at,
        next_change_at: fresh.next_change_at,
        since: now,
    });
    (fresh, None)
}

impl Intelligence {
    /// 最近一条目视事实（`visual` 的 `state`）是不是「已失去目视」。
    ///
    /// 再看到目标会写一条新的 `visual` 事实，这条自然翻回 false——所以它不需要
    /// 额外的过期时间，事实表里留下的永远是最后一版。
    #[cfg(test)]
    fn sight_lost(&self) -> bool {
        self.fields
            .iter()
            .filter(|(key, _)| key.target == "visual")
            .max_by(|(_, left), (_, right)| left.observed_at.total_cmp(&right.observed_at))
            .is_some_and(|(_, field)| field.value("state") == "lost")
    }

    /// 结构化事实视图（方案 V3 §04 / §07）。
    ///
    /// 这一层是「事实 → 卡面」之间唯一的中间表示：它带的是结构化字段（目标、
    /// 细节、主体、槽位、确定度、证据来源、时间范围、三个时钟、生命周期状态），
    /// 中文只是这些字段的一个投影。组合器从此不再从中文反解语义。
    #[cfg(any(windows, test))]
    #[allow(dead_code)]
    fn fact_views(&self, now: f64) -> Vec<fact_view::FactView> {
        self.fields
            .iter()
            .filter_map(|(key, field)| {
                // 方案 V4 §5.4 / E19：先定显示类别，再判断结构化有效性，
                // 最后才生成文字。旧顺序把 `field_text` 放在最前面，中文兜底
                // 失败就会把一条结构化完好的事实一起丢掉。
                let kind = display_kind(key)?;
                // 组件级寿命先裁剪：过期组件不在视图里（方案 §04.2）。
                let slice = component_slice(key, &field.values, field.observed_at, now)?;
                // 上游 `police_metadata.py:604-608`：`suspect_c` 是六星通缉那一栏，
                // 不是人物描述，别让它占一行。
                if matches!(kind, CardFieldKind::Appearance | CardFieldKind::Clothing)
                    && key.subject == "suspect_c"
                {
                    return None;
                }
                // 结构化有效性：有明确规则的事实由结构化字段决定生死；没有规则的
                // 类别退回文字兜底，兜底为空就不上卡（禁止空行）。
                let payload = keys::has_renderable_payload(&key.target, &key.detail, &slice);
                if payload == Some(false) {
                    return None;
                }
                let text = field_text(key, &slice).unwrap_or_default();
                if payload.is_none() && text.trim().is_empty() {
                    return None;
                }
                let freshness =
                    lifecycle::view(&key.target, &key.detail, &slice, field.observed_at, now);
                let subject = self.subject_of(key, kind);
                Some(fact_view::FactView {
                    target: key.target.clone(),
                    detail: key.detail.clone(),
                    subject_id: key.subject.clone(),
                    subject,
                    slot: if key.target == "location" {
                        key.detail.clone()
                    } else {
                        String::new()
                    },
                    kind,
                    values: slice.clone(),
                    text,
                    observed_at: field.observed_at,
                    last_reported_at: field.last_reported_at,
                    last_changed_at: field.last_changed_at,
                    revision: field.revision,
                    report_source: field.source.clone(),
                    freshness: freshness.state,
                    certainty_profile: fact_view::certainty_profile(&slice),
                    evidence_source: fact_view::certainty_profile(&slice).source,
                    time_scope: slice.get("timeScope").cloned().unwrap_or_default(),
                    action_phase: slice.get("actionPhase").cloned().unwrap_or_default(),
                    reported: slice.get("actionPhase").map(String::as_str) == Some("reported"),
                    age_seconds: Some(age_seconds(now, field.observed_at)),
                    components: component_states(key, &field.values, field.observed_at, now),
                    component_revisions: component_revisions(key, &field.values),
                    component_clocks: component_clocks(key, &field.values, field.observed_at),
                })
            })
            .collect()
    }

    /// 标题判定用的状态投影（方案 V4 §06 / E04）。
    ///
    /// 只收「可靠、当前、还在显示」的事实：未来的命令、历史叙述、疑似发现和
    /// 已经收起的事实都不参与当前状态的升级——否则一句「可能在北边」就能把
    /// 标题改成跟丢，或者一句「已经在追捕了」永远压在「重新目视」上。
    ///
    /// 这里不新建状态机，也不改任何事实：全部读数都来自 `self.fields` 里已经
    /// 归并好的字段，生命周期用 `lifecycle::view` 现算，所以自定义有效期会
    /// 立刻反映到标题上（§06.6 / E14）。
    #[cfg(any(windows, test))]
    #[allow(dead_code)]
    pub(crate) fn status_context(&self, now: f64) -> StatusContext {
        let mut context = StatusContext {
            last_sighting: self.last_sighting,
            ..StatusContext::default()
        };
        for (key, field) in &self.fields {
            if matches!(field.value("timeScope"), "future" | "historical") {
                continue;
            }
            let freshness = lifecycle::view(
                &key.target,
                &key.detail,
                &field.values,
                field.observed_at,
                now,
            )
            .state;
            if !freshness.visible() {
                continue;
            }
            let possible = field.value("evidenceCertainty") == "possible";
            let state = field.value("state").to_owned();
            let visual_scope = key.detail.split("|source=").next().unwrap_or("");
            // 与上面的 freshness 用同一条生命周期规则，保证标题到点变历史/
            // 收起时渲染端能在正确的时刻重新取模型。
            let next_change_at = lifecycle::next_change_from_rule(
                &lifecycle::rule(&key.target, &key.detail, &field.values),
                field.observed_at,
                now,
            );
            let signal = || {
                let mut text = field_text(key, &field.values).unwrap_or_default();
                if key.target == "visual" && state == "lost" && !visual_scope.is_empty() {
                    if visual_scope.starts_with("vehicle:") {
                        text = "失去车辆目视".to_owned();
                    } else {
                        text = "单位失去目视".to_owned();
                    }
                }
                PhaseSignal {
                    state: state.clone(),
                    text,
                    observed_at: field.observed_at,
                    freshness,
                    source: report_source(field.value("source")),
                    next_change_at,
                }
            };
            match key.target.as_str() {
                "visual" => match state.as_str() {
                    "visual" | "regained" => {
                        if possible {
                            keep_newer(&mut context.suspected, signal());
                            continue;
                        }
                        // A vehicle-scoped visual is not eyes on the suspect.
                        if visual_scope.starts_with("vehicle:") {
                            continue;
                        }
                        let mut signal = signal();
                        if field.value("source").is_empty() {
                            signal.source = ReportSource::Police;
                        }
                        match signal.source {
                            ReportSource::Police => {
                                keep_newer(&mut context.sighting, signal.clone());
                                keep_newer(&mut context.visual, signal.clone());
                                if state == "regained" {
                                    keep_newer(&mut context.regained, signal);
                                }
                            }
                            ReportSource::Witness | ReportSource::Monitor => {
                                keep_newer(&mut context.witness_report, signal);
                            }
                            ReportSource::Tracker | ReportSource::Unknown => {
                                keep_newer(&mut context.reported_sighting, signal);
                            }
                        }
                    }
                    // 单个观察者说跟丢不算全局跟丢（§06.3）。只有全局、无主体、
                    // 无观察者/范围限定的 lost 才是全局跟丢；车辆或单位范围的
                    // 跟丢单独记录，绝不清除人物目视。
                    "lost" if !possible => {
                        if !key.subject.is_empty() {
                            // 单个观察者跟丢：不进全局。
                        } else if visual_scope.is_empty() {
                            if report_source(field.value("source")) != ReportSource::Police
                                && !field.value("source").is_empty()
                            {
                                continue;
                            }
                            keep_newer(&mut context.loss, signal());
                        } else {
                            keep_newer(&mut context.scoped_loss, signal());
                        }
                    }
                    "suspected" | "reported" => keep_newer(&mut context.suspected, signal()),
                    _ => {}
                },
                "wantedPhase" if key.subject.is_empty() && !possible => match state.as_str() {
                    "pursuit" => keep_newer(&mut context.pursuit, signal()),
                    "visual_lost" => keep_newer(&mut context.loss, signal()),
                    "heat" => keep_newer(&mut context.heat, signal()),
                    _ => {}
                },
                "search" if key.subject.is_empty() && !possible => {
                    keep_newer(&mut context.search, signal());
                }
                _ => {}
            }
        }
        context
    }

    /// 主体显示名（身份已确认的名字优先）。
    #[cfg(any(windows, test))]
    #[allow(dead_code)]
    fn subject_of(&self, key: &FieldKey, kind: CardFieldKind) -> Option<CardSubject> {
        if key.subject.is_empty() || kind == CardFieldKind::Support {
            return None;
        }
        let label = match key.subject.as_str() {
            "suspect_a" => "嫌犯 A".to_owned(),
            "suspect_b" => "嫌犯 B".to_owned(),
            "suspect_c" => "嫌犯 C".to_owned(),
            subject => self
                .fields
                .get(&FieldKey {
                    target: "appearance".into(),
                    subject: subject.into(),
                    detail: String::new(),
                })
                .and_then(|person| {
                    (person.values.get("identityConfirmed").map(String::as_str) == Some("true"))
                        .then(|| person.values.get("name").cloned())
                        .flatten()
                })
                .unwrap_or_default(),
        };
        Some(CardSubject {
            id: key.subject.clone(),
            label: if label.is_empty() {
                "嫌犯（未具名）".to_owned()
            } else {
                label
            },
        })
    }

    /// 卡头的显示模型：标题 + 块。
    ///
    /// 方案 V3 §07：这是卡面唯一的生产链路——`Status` → `FactView` → 组合器 →
    /// `DisplayCard`。渲染端只消费 `DisplayCard`。
    #[cfg(any(windows, test))]
    #[allow(dead_code)]
    pub(crate) fn display_card(
        &self,
        now: f64,
        heading_hold: &mut Option<HeadingHold>,
    ) -> Option<display_model::DisplayCard> {
        if let Some((label, time)) = self.terminal {
            *heading_hold = None;
            // 结束摘要（「追捕已结束」/「各单位撤回」）只停留一小会儿，
            // 底部显示「即将收起 · Ns」倒计时，然后自动淡出。
            let until = time + composer::TERMINAL_HOLD_SEC;
            if now >= until {
                return None;
            }
            let heading = composer::Heading {
                text: label.to_owned(),
                tone: display_model::Tone::Ended,
                last_report_at: Some(time),
                headline_at: Some(time),
                next_change_at: None,
                neutral: false,
            };
            let mut card = composer::compose(&[], &heading, &self.incident_epoch(), now);
            card.collapse_at = Some(until);
            card.next_temporal_change_at = Some(
                card.next_temporal_change_at
                    .map_or(until, |at| at.min(until)),
            );
            card.fact_revision = self.fact_revision();
            self.trace_display_card(&card, &heading, now);
            return Some(card);
        }
        let views = self.fact_views(now);
        if views.is_empty() {
            *heading_hold = None;
            // 只剩重大事件、事件也已过期：整张卡转成「重大事件 · 已归档」，
            // 停留几秒再淡出，不再毫无预兆地直接消失。
            if let Some((text, observed_at)) = self.archived_event(now) {
                let hidden_at = observed_at
                    + lifecycle::rule("majorEvent", "", &BTreeMap::new())
                        .hide
                        .unwrap_or(30.0);
                if now >= hidden_at && now < hidden_at + composer::ARCHIVE_EVENT_HOLD_SEC {
                    let heading = composer::Heading {
                        text: "重大事件 · 已归档".to_owned(),
                        tone: display_model::Tone::Ended,
                        last_report_at: Some(observed_at),
                        headline_at: Some(observed_at),
                        next_change_at: None,
                        neutral: false,
                    };
                    let mut card = composer::archived_event_card(
                        &text,
                        observed_at,
                        &heading,
                        &self.incident_epoch(),
                        now,
                    );
                    card.fact_revision = self.fact_revision();
                    self.trace_display_card(&card, &heading, now);
                    return Some(card);
                }
            }
            return None;
        }
        let traits = traits_known(&self.fields, now);
        let context = self.status_context(now);
        let mut heading = composer::heading(&context, traits, self.updated);
        // 只剩重大事件时，卡头直接写「重大事件」而不是兜底的「警情动态」；
        // 30 秒后自然过渡到「重大事件 · 已归档」。
        if heading.neutral
            && !views.is_empty()
            && views.iter().all(|view| view.kind == CardFieldKind::Event)
        {
            let tone = views
                .iter()
                .map(composer::event_tone)
                .max_by_key(|tone| match tone {
                    display_model::Tone::ThreatConfirmed => 3,
                    display_model::Tone::ThreatPossible => 2,
                    display_model::Tone::Historical => 0,
                    _ => 1,
                })
                .unwrap_or(display_model::Tone::Reported);
            heading = composer::Heading {
                text: "重大事件".to_owned(),
                tone,
                last_report_at: heading.last_report_at,
                headline_at: heading.headline_at,
                next_change_at: heading.next_change_at,
                neutral: false,
            };
        }
        let (heading, hold_until) = settle_heading(heading_hold, heading, now);
        let mut card = composer::compose(&views, &heading, &self.incident_epoch(), now);
        if let Some(until) = hold_until {
            card.next_temporal_change_at = Some(
                card.next_temporal_change_at
                    .map_or(until, |at| at.min(until)),
            );
        }
        // 重大事件 30 秒过期收起后不再占一块，改成标题下的「此前 · …」一行小字。
        // 只有当前没有在显示的 Event 行时才补，免得同一件事出现两次。
        if views.iter().all(|view| view.kind != CardFieldKind::Event) {
            if let Some((text, observed_at)) = self.archived_event(now) {
                let hidden_at = observed_at
                    + lifecycle::rule("majorEvent", "", &BTreeMap::new())
                        .hide
                        .unwrap_or(30.0);
                let until = hidden_at + composer::ARCHIVED_EVENT_NOTE_LIFE_SEC;
                if now < until {
                    card.heading.spans.push(composer::archived_event_note(&text));
                    card.next_temporal_change_at = Some(
                        card.next_temporal_change_at
                            .map_or(until, |at| at.min(until)),
                    );
                }
            }
        }
        // 空标题卡兜底：没有任何阶段/目视信号，只有兜底标题「警情动态」，
        // 正文又全被生命周期或渲染规则挡掉时，不显示一张只有四个字的卡。
        if heading.neutral && card.blocks.is_empty() {
            *heading_hold = None;
            return None;
        }
        card.fact_revision = self.fact_revision();
        self.trace_card_projection(&views, &card, now);
        self.trace_display_card(&card, &heading, now);
        Some(card)
    }

    /// 逐条事实的投影结论（L17）。
    ///
    /// 卡上现在有哪些行是 `card.model`（L16）给的；但「某条事实为什么没上卡」
    /// 只能在这里回答：每条事实要么进了标题、要么上了卡、要么被某一条规则
    /// 挡掉（生命周期到期、没有可显示类别、没有可渲染内容、文字为空）。
    #[cfg(any(windows, test))]
    fn projection_report(
        &self,
        views: &[fact_view::FactView],
        card: &display_model::DisplayCard,
        now: f64,
    ) -> Vec<display_model::Projection> {
        // 卡上真正出现过的事实：片段的 `fact_refs` 就是它们的身份。
        let mut projected: BTreeSet<&str> = BTreeSet::new();
        collect_span_refs(&card.heading.spans, &mut projected);
        for block in &card.blocks {
            for line in &block.lines {
                collect_span_refs(&line.spans, &mut projected);
            }
            for person in &block.people {
                for line in &person.lines {
                    collect_span_refs(&line.spans, &mut projected);
                }
            }
        }
        let visible: BTreeMap<String, &fact_view::FactView> =
            views.iter().map(|view| (view.fact_id(), view)).collect();
        let mut report = Vec::new();
        for (key, field) in &self.fields {
            let fact_id = Status::fact_key_id(key);
            let kind = display_kind(key);
            let kind_name = kind.map(card_kind_name).unwrap_or("none");
            let (decision, reason, freshness, text) = match visible.get(&fact_id) {
                Some(view) => {
                    let text = composer::fact_text(view);
                    let freshness = view.freshness.name();
                    if matches!(
                        view.kind,
                        CardFieldKind::Phase | CardFieldKind::Visual | CardFieldKind::Search
                    ) {
                        // 这些事实只驱动卡头，不占正文行。
                        ("heading", "heading", freshness, text)
                    } else if projected.contains(fact_id.as_str()) {
                        ("projected", "projected", freshness, text)
                    } else if text.trim().is_empty() {
                        ("filtered", "empty_text", freshness, String::new())
                    } else {
                        // 有文字却没上卡：块级归并（同一句里的多个部署点）或
                        // 高度裁剪把它折进了「还有 N 条」。
                        ("filtered", "not_rendered", freshness, text)
                    }
                }
                None => {
                    let slice = component_slice(key, &field.values, field.observed_at, now);
                    // 没上卡不等于已经过期：档位要按它自己的规则算，别一律写成
                    // 「hidden」——否则日志里会把「没有可渲染内容」误读成过期。
                    let freshness = match slice.as_ref() {
                        Some(slice) => {
                            lifecycle::view(&key.target, &key.detail, slice, field.observed_at, now)
                                .state
                                .name()
                        }
                        None => "hidden",
                    };
                    let reason = if kind.is_none() {
                        "unknown_kind"
                    } else if slice.is_none() {
                        "expired"
                    } else if keys::has_renderable_payload(
                        &key.target,
                        &key.detail,
                        slice.as_ref().expect("checked above"),
                    ) == Some(false)
                    {
                        "no_payload"
                    } else {
                        "empty_text"
                    };
                    ("filtered", reason, freshness, String::new())
                }
            };
            report.push(display_model::Projection {
                fact_id,
                kind: kind_name,
                decision,
                reason,
                freshness,
                observed_at: field.observed_at,
                text,
            });
        }
        report
    }

    /// L17：把投影结论写进追踪（只在追踪开启时才算）。
    #[cfg(any(windows, test))]
    fn trace_card_projection(
        &self,
        views: &[fact_view::FactView],
        card: &display_model::DisplayCard,
        now: f64,
    ) {
        if !crate::trace::is_enabled() {
            return;
        }
        for projection in self.projection_report(views, card, now) {
            crate::trace::emit_once(
                &format!(
                    "card.projection:{}:{}",
                    card.incident_epoch, projection.fact_id
                ),
                "card.projection",
                serde_json::json!({
                    "channel": "police",
                    "display_epoch": card.incident_epoch,
                    "fact_id": projection.fact_id,
                    "kind": projection.kind,
                    "decision": projection.decision,
                    "reason": projection.reason,
                    "freshness": projection.freshness,
                    "observed_at": projection.observed_at,
                    "text": projection.text,
                    "audio_time": now,
                }),
            );
        }
    }

    /// 已经过期收起的重大事件：返回（文字，首次出现时刻）。
    ///
    /// `majorEvent` 事实本身不按时间从仓库里删（只有整轮静默才清空），只是
    /// 生命周期在 30 秒后把它隐藏。这里把隐藏的那条找回来，供「此前 · …」
    /// 小字和「已归档」卡使用；有更新的就取最新的一条。
    #[cfg(any(windows, test))]
    fn archived_event(&self, now: f64) -> Option<(String, f64)> {
        let mut latest: Option<(String, f64)> = None;
        for (key, field) in &self.fields {
            if key.target != "majorEvent" {
                continue;
            }
            let freshness = lifecycle::view(
                &key.target,
                &key.detail,
                &field.values,
                field.observed_at,
                now,
            );
            if freshness.state != lifecycle::Freshness::Hidden {
                continue;
            }
            let Some(text) = field_text(key, &field.values) else {
                continue;
            };
            let text = text.trim().to_owned();
            if text.is_empty() {
                continue;
            }
            if latest
                .as_ref()
                .is_none_or(|(_, at)| field.observed_at > *at)
            {
                latest = Some((text, field.observed_at));
            }
        }
        latest
    }

    /// 输入事实的真实语义修订指纹：覆盖所有尚未被删除的事实（包括因自然
    /// 老化/组件过期而暂时不显示的），不包含时间时钟，所以重复报告同内容、
    /// 时间推进和组件自然隐藏都不会改变它；事实增删改或换轮才改变（C07）。
    #[cfg(any(windows, test))]
    #[allow(dead_code)]
    fn fact_revision(&self) -> u64 {
        fn mix(hash: &mut u64, bytes: &[u8]) {
            for byte in bytes {
                *hash ^= u64::from(*byte);
                *hash = hash.wrapping_mul(0x100_0000_01b3);
            }
        }
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        mix(&mut hash, &self.round_id.to_le_bytes());
        mix(&mut hash, format!("{:?}", self.incident).as_bytes());
        if let Some((label, time)) = &self.terminal {
            mix(&mut hash, label.as_bytes());
            mix(&mut hash, &time.to_bits().to_le_bytes());
        }
        for (key, field) in &self.fields {
            mix(&mut hash, key.target.as_bytes());
            mix(&mut hash, &[0]);
            mix(&mut hash, key.detail.as_bytes());
            mix(&mut hash, &[0]);
            mix(&mut hash, key.subject.as_bytes());
            mix(&mut hash, &[1]);
            for (name, value) in &field.values {
                mix(&mut hash, name.as_bytes());
                mix(&mut hash, &[0]);
                mix(&mut hash, value.as_bytes());
                mix(&mut hash, &[1]);
            }
        }
        hash.max(1)
    }

    /// L14/L16：标题与卡面模型变化时输出一次（同一轮内签名不变不重复）。
    #[cfg(any(windows, test))]
    #[allow(dead_code)]
    fn trace_display_card(
        &self,
        card: &display_model::DisplayCard,
        heading: &composer::Heading,
        now: f64,
    ) {
        if !crate::trace::is_enabled() {
            return;
        }
        let line_ids: Vec<String> = card
            .blocks
            .iter()
            .flat_map(|block| {
                block.lines.iter().map(|line| line.id.clone()).chain(
                    block
                        .people
                        .iter()
                        .flat_map(|person| person.lines.iter().map(|line| line.id.clone())),
                )
            })
            .collect();
        let heading_text: String = card
            .heading
            .spans
            .iter()
            .map(|span| span.text.as_str())
            .collect();
        crate::trace::emit_once(
            &format!("police.heading:{}", card.incident_epoch),
            "police.heading",
            serde_json::json!({
                "channel": "police",
                "incident_id": self.logical_round_id(),
                "display_epoch": card.incident_epoch,
                "title": heading_text,
                "tone": format!("{:?}", heading.tone),
                "headline_at": heading.headline_at,
                "last_effective_report_at": heading.last_report_at,
                "heading_time": card.heading.time.as_ref().map(|time| time.bucket_text.clone()),
                "heading_reference_at": card.heading.time.as_ref().map(|time| time.reference_at),
                "audio_time": now,
            }),
        );
        crate::trace::emit_once(
            &format!("card.model:{}", card.incident_epoch),
            "card.model",
            serde_json::json!({
                "channel": "police",
                "incident_id": self.logical_round_id(),
                "display_epoch": card.incident_epoch,
                "built_at": card.built_at,
                "heading": heading_text,
                "heading_time": card.heading.time.as_ref().map(|time| time.bucket_text.clone()),
                "line_ids": line_ids,
                "lines": card.line_texts(),
                "semantic_signature": card.semantic_signature().to_string(),
                "visible_signature": card.visible_signature().to_string(),
                "temporal_signature": card.temporal_signature().to_string(),
                "layout_signature": card.layout_signature().to_string(),
                "next_change_at": card.next_temporal_change_at,
                "audio_time": now,
            }),
        );
    }

    /// 本轮警情的标识：同一轮里不变，换轮就变。
    #[cfg(any(windows, test))]
    #[allow(dead_code)]
    fn incident_epoch(&self) -> String {
        format!("incident-{:.3}", self.incident_start.unwrap_or_default())
    }

    #[cfg(test)]
    fn ending(&self, now: f64) -> Option<Card> {
        let (label, time) = self.terminal?;
        // 结束通告（追捕已结束 / 各单位撤回）保留到下一轮的第一条事实。
        (self.incident == Incident::Ended).then(|| Card::new(label, Some(age_seconds(now, time))))
    }

    /// 开启新一轮之前清场：活动事实、摘要、主体归并状态全部重置。
    fn reset_incident(&mut self, onset: f64) {
        self.fields.clear();
        self.terminal = None;
        self.updated = None;
        self.last_contact = None;
        self.last_sighting = None;
        self.pursuit_active = false;
        self.several_people = false;
        self.described_many = false;
        self.sole_person = None;
        self.incident = Incident::Active;
        self.incident_start = Some(onset);
        self.round_id = self.round_id.wrapping_add(1);
        #[cfg(any(windows, test))]
        {
            self.wanted_style = None;
        }
    }

    fn logical_round_id(&self) -> String {
        format!("round-{:03}", self.round_id)
    }

    fn trace_incident(&self, action: &str, onset: f64, trigger: &str, cleared: usize) {
        if !crate::trace::is_enabled() {
            return;
        }
        // Replay applies recent reports again whenever a new one arrives. The
        // state transition itself is identical, so key it by the event identity
        // and let emit_once suppress the recomputed duplicate rows.
        let key = format!(
            "police.incident:{action}:{}:{onset:.3}:{trigger}",
            self.logical_round_id()
        );
        crate::trace::emit_once(
            &key,
            "police.incident",
            serde_json::json!({
                "channel": "police",
                "action": action,
                "reason": trigger,
                "incident_id": self.logical_round_id(),
                "display_epoch": format!("incident-{:.3}", self.incident_start.unwrap_or_default()),
                "onset": onset,
                "trigger_report_id": trigger,
                "facts_cleared": cleared,
                "retained_terminal": self.terminal.is_some(),
                "audio_time": onset,
            }),
        );
    }

    /// 这次播报算不算「新的一轮警情」。
    ///
    /// 可靠的新事件（追捕/警戒阶段、警方当场目视、有现场角色的报案）才开启
    /// 新一轮。但警情播报会被游戏反复重播：同一句「区域警戒」几分钟后又播
    /// 一次，内容和卡片上已有的完全一样——那是重播，不是新事件。重播不该把
    /// 整张卡清空（新事件才清），所以这里比一次内容：状态/等级（或地点）与
    /// 已有事实不同才算新事件。
    fn starts_new_incident(&self, fact: &Fact) -> bool {
        if !fact_starts_incident(fact) {
            return false;
        }
        let Some(mut key) = fact.key() else {
            return true;
        };
        self.bind_subject(&mut key);
        let stored = match fact.target.as_str() {
            // 目视事实的键里带来源与观察者后缀，同一个人可能有多条；比最近的一条。
            "visual" => self
                .fields
                .iter()
                .filter(|(field, _)| field.target == "visual" && field.subject == key.subject)
                .max_by(|(_, left), (_, right)| {
                    left.observed_at
                        .partial_cmp(&right.observed_at)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .map(|(_, stored)| stored),
            _ => self.fields.get(&key),
        };
        let Some(stored) = stored else {
            return true;
        };
        // 只比内容本身：播报的来源限定词（转述/警员/时间范围）每次可能不同，
        // 那不是新事件。
        let compared: &[&str] = match fact.target.as_str() {
            "wantedPhase" => &["state", "level"],
            "visual" => &["state", "subjectScope"],
            _ => &["place", "placeKey"],
        };
        compared
            .iter()
            .any(|name| stored.value(name) != fact.value(name))
    }

    fn apply(&mut self, report: &Report, onset: f64) {
        let terminal = report.terminal.or_else(|| {
            report
                .facts
                .iter()
                .any(Fact::is_terminal)
                .then_some("各单位撤回")
        });
        if let Some(label) = terminal {
            // 结束：清掉活动事实，留下结束摘要。摘要一直显示到下一轮。
            let cleared = self.fields.len();
            self.fields.clear();
            self.terminal = Some((label, onset));
            self.updated = Some(onset);
            self.incident = Incident::Ended;
            self.incident_start = Some(onset);
            self.last_contact = None;
            self.last_sighting = None;
            self.pursuit_active = false;
            self.several_people = false;
            self.described_many = false;
            self.sole_person = None;
            // 上游全体清除会清空 status 并记下 intelligenceUpdate 时刻。
            #[cfg(any(windows, test))]
            {
                self.intelligence_update = Some(onset);
                self.wanted_style = None;
            }
            // 上游把全体清除也算一次活动事实变化（状态被清掉了），所以它同样
            // 续期 `_last_activity`；本来就没有事实可言时不算。
            if cleared > 0 {
                self.last_activity =
                    Some(self.last_activity.map_or(onset, |old: f64| old.max(onset)));
            }
            self.trace_incident("end", onset, &report.asset_id, cleared);
            return;
        }
        if report.facts.is_empty() {
            return;
        }
        // 先留一份快照：若这条播报一条有效事实都落不下（全被作用域/白名单
        // 过滤掉），就把状态整份还原——一句无关播报不能把上一轮的结束摘要
        // 或已掌握的情报洗掉（需求 §5.2）。
        let before = self.clone();
        // 上一轮已结束。只有可靠的新事件证据（新的追捕/警戒阶段、警方当场
        // 目视或有现场角色的新报案）才开启新一轮；普通的外貌补充、支援、
        // 追踪器或疑似通报留在结束摘要之外，不复活旧事实，也不继承旧轮。
        if self.incident == Incident::Ended {
            if !report
                .facts
                .iter()
                .any(|fact| self.starts_new_incident(fact))
            {
                self.trace_incident("ignored_after_end", onset, &report.asset_id, 0);
                return;
            }
            self.reset_incident(onset);
            self.trace_incident("open", onset, &report.asset_id, 0);
        } else if self.incident == Incident::Active
            && report
                .facts
                .iter()
                .any(|fact| self.starts_new_incident(fact))
            && self
                .updated
                .is_some_and(|updated| onset - updated >= FACT_HISTORY)
        {
            // 上一轮没有明确的结束播报，但已经超过历史窗口；新的可靠警情
            // 事件（追捕/警戒阶段、警方目视、现场地点）开启新一轮，清掉
            // 上一轮残留的人物/载具/主体归并状态。
            let cleared = self.fields.len();
            self.reset_incident(onset);
            self.trace_incident("open", onset, &report.asset_id, cleared);
        }
        if report.facts.iter().any(Fact::starts_pursuit) {
            self.pursuit_active = true;
        }
        self.note_people(report);
        if let Some(subject) = self.sole_person.clone() {
            self.bind_anonymous(&subject);
        }
        let mut touched = false;
        for fact in &report.facts {
            if self.apply_fact(fact, onset, &report.asset_id) {
                touched = true;
                self.terminal = None;
                self.updated = Some(onset);
            }
        }
        // 播音没直接说「看见」，但写着的事实是警员当场看到嫌犯身上的东西。
        // 上游据此补一条目视（`police_semantics.py:218-253`），卡头才会写
        // 「警方发现目标」，已知位置行也才会被目视压掉。
        if implies_sighting(report)
            && self.apply_fact(
                &synthesized("visual", &[("state", "visual"), ("targetKind", "person")]),
                onset,
                &report.asset_id,
            )
        {
            touched = true;
            self.terminal = None;
            self.updated = Some(onset);
        }
        if !touched {
            *self = before;
            return;
        }
        // 上游 `_reduce`：活动事实真的变了才刷新 `_last_activity`。重复播报、
        // 未确认的候选、纯字幕都不会走到这里（`touched` 为假），诊断数据
        // `lastReport` 单独变化也不算。时钟只前进不后退。
        self.last_activity = Some(self.last_activity.map_or(onset, |old: f64| old.max(onset)));
        let was_idle = self.incident == Incident::Idle;
        self.incident = Incident::Active;
        self.incident_start.get_or_insert(onset);
        if was_idle {
            self.round_id = self.round_id.max(1);
            self.trace_incident("open", onset, &report.asset_id, 0);
        }
        // Seeing the person (a visual of a person, or a visual plus on-foot in
        // the same report) is what makes the appearance "known" upstream
        // (`police_ui_metadata.py:524-527`), which lights the heat card's
        // "known appearance" badge. Without this the `known` branch never fires.
        if let Some(subjects) = observed_person_subjects(report) {
            self.mark_appearance_known(&subjects, onset);
        }
        #[cfg(any(windows, test))]
        {
            self.wanted_style =
                upstream::next_wanted_style(&self.fields, self.wanted_style.as_ref(), onset);
        }
    }

    /// 把被目视确认的主体的外貌标成「已知」；其它主体保持未确认。
    fn mark_appearance_known(&mut self, subjects: &[String], onset: f64) {
        let scoped = !subjects.is_empty();
        let mut marked = false;
        for (key, field) in &mut self.fields {
            if key.target != "appearance" || field.value("evidenceCertainty") == "possible" {
                continue;
            }
            if scoped && !subjects.iter().any(|subject| subject == &key.subject) {
                continue;
            }
            field.values.insert("known".into(), "true".into());
            // 上游 `_contact` 里的 `_appearanceKnowledge[subject]` 记的是「这次
            // 目视确认了这个人的特征」，它有自己的时钟，300 秒后过期。
            field
                .values
                .insert("identityUpdatedAt".into(), onset.to_string());
            marked = true;
        }
        if marked {
            return;
        }
        let subject = if scoped {
            if subjects.len() != 1 {
                return;
            }
            subjects[0].clone()
        } else {
            self.sole_person.clone().unwrap_or_default()
        };
        let key = FieldKey {
            target: "appearance".into(),
            subject,
            detail: String::new(),
        };
        let mut values = BTreeMap::new();
        values.insert("known".into(), "true".into());
        values.insert("identityUpdatedAt".into(), onset.to_string());
        self.fields
            .insert(key, KnownField::new(values, onset, String::new(), onset));
    }

    #[cfg(test)]
    fn life(&self, idle_timeout: f64) -> f64 {
        if self.pursuit_active {
            idle_timeout
        } else {
            CARD_LIFE
        }
    }

    /// 通缉星级仍显示时，卡片一直保留，不按「无更新寿命」收起。
    ///
    /// 「星级消失」以警频里最近一次 `wantedPhase`（正在追捕 / 跟丢目视）携带的
    /// 星级为准：只要它还带着 1..=6 星，卡片就不因长时间没有新情报而淡出；
    /// 直到出现 standdown / heat / clear 这类把星级撤掉或降级的情报，才恢复
    /// 正常的无更新寿命。之所以从情报里取而不是读游戏实时星级，是因为音频线程
    /// 不能安全调用游戏的 wanted 原生（见 `wanted::player_stars`），实时读数暂时
    /// 拿不到，而警频广播本身就带着「N 星」。
    #[cfg(test)]
    fn star_hold(&self) -> bool {
        self.fields.iter().any(|(key, field)| {
            key.target == "wantedPhase"
                && key.subject.is_empty()
                && key.detail.is_empty()
                && field.definite_current_report()
                && matches!(field.value("state"), "pursuit" | "visual_lost")
                && wanted_stars(&field.values).is_some()
        })
    }

    fn note_people(&mut self, report: &Report) {
        let state = |wanted: &str| {
            report
                .facts
                .iter()
                .any(|fact| fact.target == "suspects" && fact.value("state") == wanted)
        };
        if state("multiple") || state("split") {
            self.several_people = true;
        }
        let mut named = BTreeSet::new();
        for key in self.fields.keys() {
            if person_fact(&key.target) && !key.subject.is_empty() {
                named.insert(key.subject.clone());
            }
        }
        for fact in &report.facts {
            if fact.operation == "clear" || !person_fact(&fact.target) {
                continue;
            }
            let id = subject_id(fact.value("subjectId"));
            if !id.is_empty() {
                named.insert(id.to_string());
            }
        }
        if named.len() > 1 {
            self.several_people = true;
            self.described_many = true;
        }
        // 上游把复数 "suspects" 的调度用语（「多名嫌犯」）也落成 suspects: multiple，
        // 那只是泛指，不等于已经描述了第二个人；只有嫌犯已分散、或真的描述了两个
        // 以上主体时，后来的未归属外貌/衣着才不再归到唯一的人身上。
        if state("split") {
            self.described_many = true;
        }
        self.sole_person =
            (!self.described_many && named.len() == 1).then(|| named.into_iter().next().unwrap());
    }

    /// Anonymous appearance, clothing, and threat follow the only named person. Each stored fact keeps its own time.
    fn bind_anonymous(&mut self, subject: &str) {
        let keys: Vec<FieldKey> = self
            .fields
            .keys()
            .filter(|key| key.subject.is_empty() && person_fact(&key.target))
            .cloned()
            .collect();
        for key in keys {
            let Some(anonymous) = self.fields.remove(&key) else {
                continue;
            };
            let mut bound = key;
            bound.subject = subject.to_string();
            match self.fields.remove(&bound) {
                Some(existing) if existing.observed_at > anonymous.observed_at => {
                    self.fields.insert(bound, existing);
                }
                Some(mut existing) => {
                    let observed_at = anonymous.observed_at;
                    let mut values = std::mem::take(&mut existing.values);
                    values.extend(anonymous.values);
                    let source = if anonymous.source.is_empty() {
                        existing.source.clone()
                    } else {
                        anonymous.source
                    };
                    let merged =
                        existing.renewed(KnownField::new(values, observed_at, source, observed_at));
                    self.fields.insert(bound, merged);
                }
                None => {
                    self.fields.insert(bound, anonymous);
                }
            }
        }
    }

    /// C06：事实被作用域/白名单/无效内容过滤时记录原因（Debug 模式）。
    fn trace_suppressed(&self, reason: &str, fact: &Fact, key: Option<&FieldKey>) {
        if !crate::trace::is_debug() {
            return;
        }
        let (target, detail, subject) = key
            .map(|key| {
                (
                    key.target.as_str(),
                    key.detail.as_str(),
                    key.subject.as_str(),
                )
            })
            .unwrap_or((fact.target.as_str(), "", ""));
        crate::trace::debug(
            "police.fact_suppressed",
            serde_json::json!({
                "channel": "police",
                "reason": reason,
                "target": target,
                "detail": detail,
                "subject": subject,
                "values": fact.values,
            }),
        );
    }

    fn bind_subject(&self, key: &mut FieldKey) {
        if key.subject.is_empty() && person_fact(&key.target) {
            if let Some(subject) = &self.sole_person {
                key.subject = subject.clone();
            }
        }
    }

    fn apply_fact(&mut self, fact: &Fact, onset: f64, asset: &str) -> bool {
        if fact.target == "clear" || fact.operation == "clear" {
            let applied = self.clear_fact(fact);
            #[cfg(any(windows, test))]
            if applied {
                self.intelligence_update = Some(onset);
            }
            return applied;
        }
        // 方案 V2 §3.3：地点与方向拆成两条投影，各自进各自的槽位。
        if fact.target == "location" {
            let parts = split_location(fact);
            // 只有在真的改写了内容时才走拆分子事实的路径；否则继续用原事实，
            // 避免「方向已归一」的分支原地递归。
            if parts
                .iter()
                .any(|part| part.values != fact.values || part.target != fact.target)
            {
                let mut applied = false;
                for part in &parts {
                    applied |= self.apply_fact(part, onset, asset);
                }
                return applied;
            }
        }
        // One display name per unit, whatever source wrote it, so a variant
        // spelling cannot key a second support row. Only support facts carry a
        // unit, so nothing else is copied.
        let renamed = canonical_fact(fact);
        let fact = renamed.as_ref().unwrap_or(fact);
        let Some(mut key) = fact.key() else {
            self.trace_suppressed("unsupported_category", fact, None);
            return false;
        };
        self.bind_subject(&mut key);
        // A spot no bigger than a room is not a place to look
        // (`police_semantics.py:155,188`). The name has to be the micro place
        // itself: a stairwell, a rooftop car park and a car park under the
        // overpass are all worth driving to, and upstream compares the whole
        // name rather than looking for the word inside it.
        if key.target == "location"
            && MICRO_LOCATIONS
                .iter()
                .any(|word| strip_place_lead(fact.value("place")) == *word)
        {
            self.trace_suppressed("micro_location", fact, Some(&key));
            return false;
        }
        // Patrol strength and the other services are not backup units; the
        // dispatch line already carried them, and repeating them under the
        // suspect buries the units that actually arrived
        // (`police_semantics.py:157,187`).
        if key.target == "deployment"
            && NON_SUPPORT_UNITS
                .iter()
                .any(|unit| key.subject.contains(unit))
        {
            self.trace_suppressed("non_support_unit", fact, Some(&key));
            return false;
        }
        // A report about one aircraft, or about some of a fleet, is a notice
        // rather than a deployment: upstream turns it into the big event
        // banner and keeps it out of the support rows
        // (`police_ui_metadata.py:892-903`). One disabled helicopter says
        // nothing about where the rest of the air unit is.
        if key.target == "deployment" {
            let scope = fact.value("instanceScope");
            if matches!(scope, "single_unspecified" | "multiple_subset") {
                let label = fact.values.get("label").cloned().unwrap_or_else(|| {
                    let prefix = if scope == "multiple_subset" {
                        "部分"
                    } else {
                        "单个"
                    };
                    format!("{prefix}{}{}", key.subject, stage_word(fact.value("stage")))
                });
                let mut notice = synthesized(
                    "majorEvent",
                    &[("kind", "unit_report"), ("label", label.as_str())],
                );
                // 上游状态卡把单位通报还原成支援横幅；保留单位与阶段。
                notice.values.insert("unit".into(), key.subject.clone());
                notice
                    .values
                    .insert("stage".into(), fact.value("stage").to_owned());
                if !fact.value("direction").is_empty() {
                    notice
                        .values
                        .insert("direction".into(), fact.value("direction").to_owned());
                }
                return self.apply_fact(&notice, onset, asset);
            }
        }
        // One threat line, and never one for the third suspect
        // (`police_ui_metadata.py:530-536,950-960`).
        if key.target == "threat" && key.subject == "suspect_c" {
            self.trace_suppressed("third_suspect", fact, Some(&key));
            return false;
        }
        // An unowned tracker effect must not be pinned on a random person when
        // several are on scene: upstream drops it rather than showing an
        // anonymous trace row (`police_ui_metadata.py:395-403`).
        if key.target == "tracker"
            && key.subject.is_empty()
            && matches!(fact.value("trackedObject"), "person" | "suspect")
            && self.several_people
        {
            self.trace_suppressed("unowned_tracker", fact, Some(&key));
            return false;
        }
        if key.target == "deployment" {
            if let Some(previous) = self.fields.get(&key) {
                let old = previous.values.get("stage").map(String::as_str);
                let new = fact.value("stage");
                let action = fact.value("action");
                // A unit already on scene stays there. A later request does not put it back in transit.
                // A return or stand-down order still updates that unit.
                // A plan for more, or recalled, units is not a new observation
                // of where the units already sent actually are
                // (`police_ui_metadata.py:912-919`). The dispatched stages
                // count too: a unit already en route still says so when a
                // second call asks for another one, instead of the plan
                // overwriting it with another request.
                if matches!(
                    old,
                    Some(
                        "dispatched"
                            | "assigned"
                            | "en_route"
                            | "responding"
                            | "arriving"
                            | "on_scene"
                            | "arrived"
                            | "deploying"
                            | "deployed"
                            | "set"
                    )
                ) && matches!(new, "requested" | "ordered" | "authorized" | "expected")
                    && !matches!(action, "return_to_base" | "stand_down")
                {
                    // The unit keeps the row it already has; the call becomes
                    // the plan line instead of overwriting it. With nothing
                    // said about what is being planned, there is no line to
                    // write, so the bare request is dropped.
                    if fact.values.contains_key("label") || !action.is_empty() {
                        key.detail = "plan".into();
                    } else {
                        return false;
                    }
                }
            }
        }
        let state = fact.value("state");
        let time = fact.value("timeScope");
        let possible = fact.value("evidenceCertainty") == "possible";
        if time == "future"
            && ((fact.target == "location" && key.detail != "destination")
                || (fact.target == "deployment"
                    && !matches!(
                        fact.value("stage"),
                        "requested" | "ordered" | "authorized" | "expected"
                    ))
                || (fact.target == "search" && !matches!(state, "requested" | "ordered")))
            || (time == "historical"
                && matches!(
                    fact.target.as_str(),
                    "wantedPhase" | "visual" | "search" | "deployment" | "tracker" | "suspects"
                ))
            || (possible && fact.target == "wantedPhase")
        {
            return false;
        }
        if key.target == "deployment" {
            let stage = fact.value("stage");
            if key.subject.is_empty() || (stage == "reported" && key.detail.is_empty()) {
                return false;
            }
            if matches!(stage, "requested" | "ordered" | "authorized" | "expected")
                && key.detail.is_empty()
            {
                // A bare plan has nothing to add to the stage word, so it is
                // kept apart from a plan that came with its own wording.
                key.detail = "plan_bare".into();
            }
        }
        // A unit notice must not bury an officer-down alert that has just been
        // raised. Upstream keeps the officer alert for 6.5 seconds; a disabled
        // helicopter is not more urgent than an officer on the ground.
        if key.target == "majorEvent" && fact.value("kind") == "unit_report" {
            if let Some(old) = self.fields.get(&key) {
                let kind = old.values.get("kind").map(String::as_str);
                if matches!(
                    kind,
                    Some("officer_down" | "officer_injured" | "officer_killed")
                ) && onset - old.observed_at < OFFICER_ALERT_PRIORITY
                {
                    return false;
                }
            }
        }
        // The alert is one fixed notice, not a stream of updates. Upstream keeps
        // the time it first appeared, so repeating the same call does not
        // restart its own clock.
        let alert_at = match self.fields.get(&key) {
            Some(old)
                if key.target == "majorEvent"
                    && old.values.get("kind") == fact.values.get("kind") =>
            {
                old.observed_at
            }
            _ => onset,
        };
        let previous = self.fields.get(&key);
        if previous.is_some_and(|old| {
            let value = |key: &str| old.values.get(key).map(String::as_str);
            time == "historical"
                || (possible
                    && (value("evidenceCertainty") == Some("asserted")
                        || value("certainty") == Some("confirmed")
                        || value("identityConfirmed") == Some("true")))
                || (key.target == "threat"
                    && value("certainty") == Some("confirmed")
                    && fact.value("certainty") == "suspected")
                || (key.target == "visual"
                    && matches!(state, "reported" | "suspected")
                    && matches!(value("state"), Some("visual" | "regained" | "lost")))
                || (key.target == "suspects"
                    && state == "multiple"
                    && matches!(value("state"), Some("identified" | "split")))
        }) {
            return false;
        }

        // 「嫌犯开着一辆拖拉机」这类通报只点名了载具类别，而且用的是笼统的
        // vehicle 移动方式：它说的是另一辆车，不是给旧车补一条说明。上游
        // （Veyra 2.2.5 `police_metadata.py::_mobility`）在移动方式从具体类型
        // 变成 vehicle 时整条替换，旧型号随之作废；这里按同一口径换车，卡片
        // 只显示新报的类别，而不是让旧型号把类别藏起来。
        let replaced_vehicle = key.target == "mobility"
            && previous
                .is_some_and(|old| old.observed_at < onset && names_another_vehicle(fact, old));
        let changed_vehicle = key.target == "mobility"
            && (fact.operation == "replace"
                || fact.value("newVehicle") == "true"
                || matches!(fact.value("mode"), "foot" | "on_foot")
                || replaced_vehicle
                || previous.is_some_and(|old| {
                    old.observed_at < onset && {
                        [
                            "modelKey",
                            "model",
                            "vehicleClassKey",
                            "vehicleClass",
                            "colorKey",
                            "mode",
                        ]
                        .into_iter()
                        .any(|name| {
                            let new = fact.value(name);
                            !new.is_empty()
                                && new != "vehicle"
                                && old
                                    .values
                                    .get(name)
                                    .is_some_and(|old| old != new && old != "vehicle")
                        })
                    }
                }));
        let changed_place = key.target == "location"
            && previous.is_some_and(|old| {
                ["place", "placeLabelEn"].into_iter().any(|name| {
                    let new = fact.value(name);
                    !new.is_empty() && old.values.get(name).is_some_and(|old| old != new)
                })
            });
        let replaced_garment = key.target == "clothing"
            && (fact.value("replacement") == "true"
                || previous.is_some_and(|old| {
                    let new = garment_type(&fact.values);
                    !new.is_empty() && garment_type(&old.values) != new
                }));
        let mut values = if fact.operation == "replace"
            || changed_vehicle
            || changed_place
            || replaced_garment
        {
            BTreeMap::new()
        } else {
            previous.map_or_else(BTreeMap::new, |old| old.values.clone())
        };
        values.extend(fact.values.clone());
        // Seeing the suspect again after losing them is not a first sighting:
        // upstream rewrites the state so the card says the pursuit picked them
        // back up (`police_ui_metadata.py:508-512`).
        if key.target == "visual"
            && state == "visual"
            && previous
                .and_then(|old| old.values.get("state"))
                .map(String::as_str)
                == Some("lost")
        {
            values.insert("state".into(), "regained".into());
        }
        // A fact whose certainty is only possible says so in its own text, the
        // way upstream qualifies it. The location row already carries a 疑似
        // role and the notice slot its own hedge; the rest have none.
        if possible {
            let marked = match key.target.as_str() {
                "appearance" | "clothing" => &["description", "type", "marking"][..],
                "mobility" => &["model", "vehicleClass", "description"][..],
                _ => &[][..],
            };
            for name in marked {
                let hedgeable = values.get(*name).is_some_and(|text| {
                    !text.is_empty() && !text.starts_with("可能") && !text.starts_with("疑似")
                });
                if hedgeable {
                    let text = format!("可能：{}", values[*name]);
                    values.insert((*name).into(), text);
                }
            }
        }
        // "The suspect is in a vehicle" must not turn a known motorcycle,
        // boat, or bicycle into the vague word. Upstream keeps the specific
        // kind unless the report explicitly replaces the vehicle.
        if key.target == "mobility"
            && fact.operation != "replace"
            && !replaced_vehicle
            && fact.value("mode") == "vehicle"
        {
            if let Some(mode) = previous
                .and_then(|old| old.values.get("mode"))
                .filter(|old| {
                    matches!(
                        old.as_str(),
                        "car" | "bicycle" | "motorcycle" | "boat" | "aircraft" | "train"
                    )
                })
            {
                values.insert("mode".into(), mode.clone());
            }
        }
        if key.target == "appearance" {
            if let Some(name) = values.get("name").map(String::as_str) {
                let short = short_name(name);
                if short != name {
                    values.insert("name".into(), short.to_string());
                }
            }
        }
        if key.target == "location"
            && fact.value("place").is_empty()
            && fact.value("placeLabelEn").is_empty()
        {
            if let Some(source) = previous.and_then(|old| old.values.get("source")) {
                values.insert("source".into(), source.clone());
            }
        }
        if key.target == "visual" && possible && matches!(state, "visual" | "regained") {
            values.insert("state".into(), "suspected".into());
        }
        if key.target == "appearance" && possible && fact.value("identityConfirmed") == "true" {
            values.remove("identityConfirmed");
            values.insert("identityCandidate".into(), "true".into());
        }
        // 方案 V2 §3.4：结构化有效性检查取代「拼不出文字就没有事实」。
        // 方向可以单独成立，地点类仍需要真实地点，其余类别沿用原来的判断。
        match keys::has_renderable_payload(key.target.as_str(), key.detail.as_str(), &values) {
            Some(false) => {
                self.trace_suppressed("no_renderable_payload", fact, Some(&key));
                return false;
            }
            None if field_text(&key, &values).is_none() => {
                self.trace_suppressed("unsupported_value", fact, Some(&key));
                return false;
            }
            _ => {}
        }
        if (key.target == "wantedPhase" && state == "heat")
            || (key.target == "visual" && state == "lost" && fact.value("observerScope") == "all")
        {
            self.fields.retain(|field, previous| {
                field.target != "visual" || previous.observed_at >= onset
            });
        }
        if changed_vehicle && time != "historical" {
            self.fields.retain(|field, value| {
                field.target != "tracker"
                    || field.subject != key.subject
                    || value.observed_at == onset
                    || matches!(
                        value.values.get("trackedObject").map(String::as_str),
                        Some("person" | "suspect")
                    )
            });
        }
        if replaced_garment && key.detail == "fullBody" {
            self.fields.retain(|field, _| {
                field.target != "clothing"
                    || field.subject != key.subject
                    || !matches!(field.detail.as_str(), "top" | "bottom")
            });
        }
        if key.target == "clothing" && key.subject.is_empty() {
            self.fields.retain(|field, value| {
                field.target != "clothing"
                    || !field.subject.is_empty()
                    || value.observed_at == onset
            });
        }
        if key.target == "deployment" && key.detail.is_empty() {
            self.fields.retain(|field, _| {
                field.target != "deployment"
                    || field.subject != key.subject
                    || !matches!(field.detail.as_str(), "plan" | "plan_bare")
            });
        }
        if (key.target == "visual" && !possible && matches!(state, "visual" | "regained"))
            || (key.target == "wantedPhase" && key.subject.is_empty() && state == "pursuit")
        {
            self.last_contact = Some(onset);
        }
        if key.target == "visual"
            && !possible
            && matches!(state, "visual" | "regained")
            && is_police_visual_source(fact)
        {
            self.last_sighting = Some(onset);
        }
        // 方案 V3 §D08：`KnownField.source` 只放「这条事实出自哪一次播报」
        // （音频实例 ID）；证据来源（警员 / 目击者 / 监控）走 `values["source"]`，
        // 两者语义不同，不能互相顶替。
        let source = asset.to_string();
        // A reminder of a place the card already has carries that place's own
        // time. Upstream copies the known location's `updatedAt` for exactly
        // this reason: being reminded of a sighting does not make it recent.
        let reminder_at = match self.fields.iter().find(|(field, stored)| {
            field.target == "location"
                && field.subject == key.subject
                && sighting(&field.detail)
                && stored.observed_at < onset
                && stored.values.get("place") == fact.values.get("place")
                && fact
                    .values
                    .get("place")
                    .is_some_and(|place| !place.is_empty())
        }) {
            Some((_, stored)) if time == "historical" => stored.observed_at,
            _ => onset,
        };
        // A vehicle row describes one car, so its clock is the oldest part it
        // shows. Upstream keeps a stamp per component for this reason: a later
        // line that only names the paint must not make the car look new.
        // 方案 V3 §04.3：组件时钟按「这条报告真正提到了哪些组件」写。
        // 只报了颜色的那次播报不会把车型的时钟顶新，只报了位置的那次也不会
        // 让旧方向重新变新。写入用规范键（`modelUpdatedAt`），读取用同一张
        // 别名表（`keys::component_clock`），两边永远对称。
        for component in keys::component_names(&key.target, &fact.values) {
            if keys::component_present(&key.target, &fact.values, component) {
                values.insert(keys::component_clock_key(component), onset.to_string());
            }
        }
        // 上游 `police_ui_metadata.py:988-999`：基础描述、标记、身份各记各的
        // 时钟，这样它们能各自过期——描述过期了，名字与「已知」徽标还在。
        // 本项目把外貌属性拆成了各自一条事实（`detail` 就是属性名），属性的
        // 时钟就是那条事实自己的时钟，所以这里只管基础身份那一条。
        if key.target == "appearance" && key.detail.is_empty() {
            if !fact.value("description").is_empty() {
                values.insert("baseDescriptionUpdatedAt".into(), onset.to_string());
            }
            if !fact.value("marking").is_empty()
                || matches!(fact.value("dyeMarked"), "true" | "1" | "yes")
            {
                values.insert("markingUpdatedAt".into(), onset.to_string());
            }
            if ["name", "identityConfirmed", "identityCandidate", "known"]
                .iter()
                .any(|name| !fact.value(name).is_empty())
            {
                values.insert("identityUpdatedAt".into(), onset.to_string());
            }
        }
        let observed_at = if key.target == "majorEvent" {
            alert_at
        } else if key.target == "mobility" {
            mobility_clock(&values, onset)
        } else if key.target == "clothing" {
            // One garment is one item, like one car: its clock is the older of
            // the type and the colour that describes it. Upstream stamps each
            // part this way, so naming the paint of a jacket reported a minute
            // ago does not restart the row's clock.
            garment_clock(&values, onset)
        } else {
            reminder_at
        };
        let next = KnownField::new(values, observed_at, source, onset);
        let stored = match self.fields.get(&key) {
            Some(existing) => existing.clone().renewed(next),
            None => next,
        };
        self.fields.insert(key, stored);
        true
    }

    fn clear_fact(&mut self, fact: &Fact) -> bool {
        let renamed = canonical_fact(fact);
        let fact = renamed.as_ref().unwrap_or(fact);
        let Some(mut key) = fact.key() else {
            return false;
        };
        self.bind_subject(&mut key);
        let scopes = fact.value("scope");
        if fact.value("reference").starts_with("speaker_") {
            return false;
        }
        let mut changed = false;
        self.fields.retain(|field, stored| {
            let scope = |target| {
                if scopes.is_empty() {
                    key.target == target
                } else {
                    scopes.split('|').any(|scope| scope == target)
                }
            };
            let candidate_visual = field.target == "visual"
                && (scope("suspected_visual") || scope("visual.candidate_match"))
                && matches!(
                    stored.values.get("state").map(String::as_str),
                    Some("reported" | "suspected")
                );
            let detail = fact.target == "location" && fact.value("role").is_empty()
                || key.detail.is_empty()
                || field.detail == key.detail;
            let item = fact.value("removedItemKey");
            let item = if item.is_empty() {
                fact.value("removedItem")
            } else {
                item
            };
            let scoped = scope(field.target.as_str()) && detail;
            // A retraction that names no unit cannot erase another unit's live
            // sight: one unit reporting it lost the suspect says nothing about
            // what the others can see.
            let unbound_live_sight = field.target == "visual"
                && key.subject.is_empty()
                && fact.value("subjectId").is_empty()
                && matches!(
                    stored.values.get("state").map(String::as_str),
                    Some("visual" | "regained")
                );
            let remove = (scoped || candidate_visual)
                && !unbound_live_sight
                && (key.subject.is_empty() && fact.value("subjectId").is_empty()
                    || field.subject == key.subject)
                && (item.is_empty()
                    || ["type", "typeKey"].into_iter().any(|name| {
                        stored.values.get(name).is_some_and(|value| {
                            metadata::bare(value).to_lowercase()
                                == metadata::bare(item).to_lowercase()
                        })
                    }));
            changed |= remove;
            !remove
        });
        for (scope, name) in [
            ("appearance.name", "name"),
            ("appearance.identityConfirmed", "identityConfirmed"),
        ] {
            if scopes.split('|').any(|part| part == scope) {
                for (field, stored) in &mut self.fields {
                    if field.target == "appearance" && field.subject == key.subject {
                        changed |= stored.values.remove(name).is_some();
                    }
                }
            }
        }
        changed
    }

    #[cfg(test)]
    fn search_heading(&self, now: f64, life: f64, hold: bool) -> Option<SearchHeading<'_>> {
        let general = |target: &str| {
            self.fields.iter().find(|(key, field)| {
                key.target == target
                    && key.subject.is_empty()
                    && key.detail.is_empty()
                    && field.definite_current_report()
            })
        };
        let (search_key, search) = general("search")?;
        if search.value("state") != "active" || (!hold && now - search.observed_at >= life) {
            return None;
        }
        let phase = general("wantedPhase");
        if phase.is_some_and(|(_, field)| field.value("state") == "heat") {
            return None;
        }
        let phase_loss = phase.filter(|(_, field)| field.value("state") == "visual_lost");
        let visual_loss = general("visual").filter(|(_, field)| field.value("state") == "lost");
        let (_, loss) = phase_loss
            .into_iter()
            .chain(visual_loss)
            .max_by(|(_, a), (_, b)| a.observed_at.total_cmp(&b.observed_at))?;
        if self
            .last_contact
            .is_some_and(|time| time > search.observed_at || time > loss.observed_at)
            || self.fields.iter().any(|(key, field)| {
                key.target == "visual"
                    && field.observed_at >= loss.observed_at
                    && matches!(field.value("state"), "visual" | "regained")
                    && field.definite_current_report()
            })
        {
            return None;
        }

        let summarized_phase =
            phase.filter(|(_, field)| matches!(field.value("state"), "pursuit" | "visual_lost"));
        let stars = summarized_phase.and_then(|(_, field)| wanted_stars(&field.values));
        let text = if now - loss.observed_at >= VISUAL_STALE_AFTER {
            "正在搜寻 · 此前失去目视"
        } else {
            "失去目视 · 正在搜寻"
        };
        // 需求 §7.1：不再把通缉星级写进标题（星级只用来给边框/标题上色）。
        let _ = stars;
        let text = text.to_owned();
        Some(SearchHeading {
            text,
            included: [
                Some(search_key),
                visual_loss.map(|(key, _)| key),
                summarized_phase.map(|(key, _)| key),
            ],
        })
    }

    #[cfg(test)]
    fn card(&self, now: f64, idle_timeout: f64, hold: bool) -> Option<Card> {
        // 星级还在（正在追捕 / 跟丢 1..=6 星）就不按无更新寿命收起，
        // 保留到星级消失为止。
        let hold = hold || self.star_hold();
        let age = self.updated.map_or(f64::INFINITY, |time| now - time);
        if let Some((label, time)) = self.terminal {
            if age < FOLLOWUP_LIFE {
                return Some(Card::new(label, Some(age_seconds(now, time))));
            }
        }
        let life = self.life(idle_timeout);
        if !hold && age >= life {
            return None;
        }
        let search_heading = self.search_heading(now, life, hold);
        // The heat label needs the whole card, not one field: a name, a
        // description, a garment or a described vehicle all count as detail.
        let traits = traits_known(&self.fields, now);
        let entries: Vec<_> = self
            .fields
            .iter()
            .filter(|(_key, value)| {
                hold || self.pursuit_active || now - value.observed_at < FACT_HISTORY
            })
            .filter_map(|(key, field)| {
                // 字段级寿命 + 组件级寿命：方向、瞬时动作这类信息过了自己的窗口
                // 就从显示里去掉，同一行的车型/颜色/地点照常保留（方案 §3.1 / §D03）。
                let slice = component_slice(key, &field.values, field.observed_at, now)?;
                let mut text = field_text(key, &slice)?;
                if key.target == "wantedPhase" && field.value("state") == "heat" {
                    // V6 G10：有可见有效特征时标题简化为「区域警戒」，不再重复
                    // 已掌握特征的说明；没有可显示特征时仍明确提示未知。
                    text = if traits {
                        "区域警戒".to_owned()
                    } else {
                        "区域警戒 · 目标特征未知".to_owned()
                    };
                    // 需求 §7.1：标题不再带「N 星」。
                } else if key.target == "visual"
                    || (key.target == "wantedPhase" && field.value("state") == "visual_lost")
                {
                    text = visual_age_label(&text, now, field.observed_at);
                }
                Some((key, field, text))
            })
            .collect();
        let phase = entries
            .iter()
            .filter(|(key, _, _)| {
                matches!(key.target.as_str(), "wantedPhase" | "visual" | "search")
            })
            .max_by(|(a, a_field, _), (b, b_field, _)| {
                let rank = |key: &FieldKey, field: &KnownField| match key.target.as_str() {
                    "visual"
                        if matches!(
                            field.values.get("state").map(String::as_str),
                            Some("visual" | "regained")
                        ) =>
                    {
                        2
                    }
                    "wantedPhase" => 1,
                    _ => 0,
                };
                rank(a, a_field)
                    .cmp(&rank(b, b_field))
                    .then_with(|| a_field.observed_at.total_cmp(&b_field.observed_at))
            });
        // Only an asserted sighting supersedes an older one. A "possible"
        // report is a lead, not a correction: it must not erase the place the
        // police actually have.
        // 方案 V3 §04.5 / D09：目视时间按主体算——A 的新目视不能把 B 的旧目视
        // 藏起来，疑似地点也不能盖掉已经确认的地点。
        let mut newest_by_subject: BTreeMap<&str, f64> = BTreeMap::new();
        for (key, field, _) in entries.iter() {
            if key.target == "location"
                && sighting(&key.detail)
                && field.values.get("evidenceCertainty").map(String::as_str) != Some("possible")
            {
                let slot = newest_by_subject
                    .entry(key.subject.as_str())
                    .or_insert(f64::MIN);
                *slot = slot.max(field.observed_at);
            }
        }
        // 方案 V3 §04.4：方向是独立事实，显示层再按主体合回地点行。
        // 只有同一次播报（共享 reportOccurrence）里的地点与方向才合并；
        // 独立的方向播报保持自己一行。
        let mut directions: BTreeMap<&str, Vec<(String, String)>> = BTreeMap::new();
        for (key, field, text) in entries.iter() {
            if key.target == "location" && key.detail == "travel_direction" {
                let direction = text
                    .strip_prefix("通报方向：")
                    .unwrap_or(text.as_str())
                    .trim()
                    .to_owned();
                let occurrence = field
                    .values
                    .get("reportOccurrence")
                    .cloned()
                    .unwrap_or_default();
                directions
                    .entry(key.subject.as_str())
                    .or_default()
                    .push((direction, occurrence));
            }
        }
        let mut place_occurrences: BTreeMap<&str, Vec<String>> = BTreeMap::new();
        for (key, field, _) in entries.iter() {
            if key.target == "location" && key.detail != "travel_direction" {
                if let Some(occurrence) = field.values.get("reportOccurrence") {
                    place_occurrences
                        .entry(key.subject.as_str())
                        .or_default()
                        .push(occurrence.clone());
                }
            }
        }
        // 某个方向事实是否已经被同一次播报的地点行吸收。
        let merged_into_place = |subject: &str, occurrence: &str| -> bool {
            occurrence.starts_with("inline|")
                && place_occurrences
                    .get(subject)
                    .is_some_and(|list| list.iter().any(|item| item == occurrence))
        };
        let _direct_visual = entries.iter().any(|(key, field, _)| {
            key.target == "visual"
                && matches!(
                    field.values.get("state").map(String::as_str),
                    Some("visual" | "regained")
                )
                && field.values.get("evidenceCertainty").map(String::as_str) != Some("possible")
        });
        // A sighting that is newer than the loss ends both the loss and the
        // search it caused: the card cannot say "发现目标" in the heading and
        // still list "跟丢目标" and "正在搜寻" underneath. A search ordered after
        // the sighting is a new action and stays.
        let sighted_at = entries
            .iter()
            .filter(|(key, field, _)| {
                key.target == "visual"
                    && matches!(
                        field.values.get("state").map(String::as_str),
                        Some("visual" | "regained")
                    )
                    && field.values.get("evidenceCertainty").map(String::as_str) != Some("possible")
            })
            .map(|(_, field, _)| field.observed_at)
            .reduce(f64::max);
        let superseded = |key: &FieldKey, field: &KnownField| {
            let Some(sighted_at) = sighted_at else {
                return false;
            };
            field.observed_at <= sighted_at
                && ((key.target == "wantedPhase"
                    && matches!(field.value("state"), "visual_lost" | "lost"))
                    || key.target == "search")
        };
        let mut fields: Vec<_> = entries
            .iter()
            .filter(|(key, field, _)| !superseded(key, field))
            .filter_map(|(key, field, value)| {
                // 方案 V3 §04.4：方向事实已经合进同一次播报的地点行，就不再
                // 单独出现一行；独立的方向播报保持自己一行。
                if key.target == "location"
                    && key.detail == "travel_direction"
                    && merged_into_place(
                        key.subject.as_str(),
                        field
                            .values
                            .get("reportOccurrence")
                            .map(String::as_str)
                            .unwrap_or_default(),
                    )
                {
                    return None;
                }
                let mut value: String = match &search_heading {
                    Some(heading) if heading.included.contains(&Some(*key)) => {
                        match key.target.as_str() {
                            "visual" | "search" => {
                                reported_action_detail(key, &field.values)?.to_owned()
                            }
                            _ => return None,
                        }
                    }
                    None if phase.is_some_and(|(title, _, _)| title == key) => return None,
                    _ => value.to_owned(),
                };
                // 方案 V3 §04.4：同一次播报里的方向合回地点行，插在来源括号之前。
                if key.target == "location" && key.detail != "travel_direction" {
                    let occurrence = field
                        .values
                        .get("reportOccurrence")
                        .map(String::as_str)
                        .unwrap_or_default();
                    let place_text = field
                        .values
                        .get("place")
                        .or_else(|| field.values.get("placeLabelEn"))
                        .map(|text| strip_place_lead(text))
                        .unwrap_or_default();
                    let direction = directions
                        .get(key.subject.as_str())
                        .and_then(|list| {
                            list.iter().find(|(text, direction_occurrence)| {
                                direction_occurrence == occurrence
                                    && direction_occurrence.starts_with("inline|")
                                    && text.trim() != place_text.trim()
                            })
                        })
                        .map(|(text, _)| text.clone());
                    if let Some(direction) = direction {
                        value = insert_direction(&value, &direction);
                    }
                }
                let kind = display_kind(key)?;
                // 上游 `police_metadata.py:604-608`：`suspect_c` 是六星通缉那一栏，
                // 不是人物描述，从外观/衣着里剔除，免得渲染出「嫌犯 C」占位行。
                if matches!(kind, CardFieldKind::Appearance | CardFieldKind::Clothing)
                    && key.subject == "suspect_c"
                {
                    return None;
                }
                if kind == CardFieldKind::Location
                    && sighting(&key.detail)
                    && newest_by_subject
                        .get(key.subject.as_str())
                        .is_some_and(|time| field.observed_at < *time)
                {
                    return None;
                }
                let person = match key.subject.as_str() {
                    "suspect_a" => "嫌犯 A",
                    "suspect_b" => "嫌犯 B",
                    "suspect_c" => "嫌犯 C",
                    subject if !subject.is_empty() && key.target != "deployment" => self
                        .fields
                        .get(&FieldKey {
                            target: "appearance".into(),
                            subject: subject.into(),
                            detail: String::new(),
                        })
                        .and_then(|person| {
                            (person.values.get("identityConfirmed").map(String::as_str)
                                == Some("true"))
                            .then(|| person.values.get("name").map(String::as_str))
                            .flatten()
                        })
                        .unwrap_or_default(),
                    _ => "",
                };
                let subject =
                    (!key.subject.is_empty() && kind != CardFieldKind::Support).then(|| {
                        CardSubject {
                            id: key.subject.clone(),
                            label: if person.is_empty() {
                                "嫌犯（未具名）"
                            } else {
                                person
                            }
                            .into(),
                        }
                    });
                let in_person_section = matches!(
                    kind,
                    CardFieldKind::Suspects
                        | CardFieldKind::Appearance
                        | CardFieldKind::Clothing
                        | CardFieldKind::Threat
                );
                let value = if person.is_empty() || in_person_section {
                    value.to_owned()
                } else {
                    format!("{person} · {value}")
                };
                let priority = match kind {
                    CardFieldKind::PoliceLocation => match key.detail.as_str() {
                        "search_area" => 0,
                        "roadblock" | "road_closure" => 1,
                        _ => 2,
                    },
                    CardFieldKind::Support => match field.value("stage") {
                        "on_scene" | "deployed" | "set" | "arrived" => 0,
                        "en_route" | "responding" | "arriving" | "deploying" => 1,
                        "requested" | "ordered" | "authorized" | "dispatched" | "expected" => 2,
                        _ => 3,
                    },
                    CardFieldKind::Location if key.detail == "known" => 0,
                    CardFieldKind::Location if key.detail == "historical" => 2,
                    _ => 1,
                };
                Some((
                    CardField {
                        kind,
                        value,
                        age: Some(age_seconds(now, field.observed_at)),
                        subject,
                        slot: if key.target == "location" {
                            key.detail.clone()
                        } else {
                            String::new()
                        },
                        observed_at_us: (field.observed_at * 1_000_000.0).round() as i64,
                        reported: field.value("actionPhase") == "reported",
                        muted: field.value("evidenceCertainty") == "possible",
                        stale: lifecycle::view(
                            &key.target,
                            &key.detail,
                            &field.values,
                            field.observed_at,
                            now,
                        )
                        .state
                        .dimmed(),
                    },
                    priority,
                ))
            })
            .collect();
        fields.sort_by_key(|(field, priority)| (field.kind as u8, *priority, field.age));
        let fields: Vec<_> = fields.into_iter().map(|(field, _)| field).collect();
        // 方案 V2 §7.1 / D05：卡头时间是「最后一次被接受的有效情报通报」，
        // 不是某条阶段事实自己的观察时间（阶段行会更旧）。
        let heading_age = self.updated.map(|time| age_seconds(now, time));
        if let Some(heading) = search_heading {
            return Some(Card::new(heading.text, heading_age).with_fields(fields));
        }
        if phase.is_none() && fields.is_empty() {
            return None;
        }
        Some(
            Card::new(
                phase.map_or_else(|| "警情动态".into(), |(_, _, text)| text.clone()),
                heading_age
                    // 没有任何有效通报时间时（只剩收口的部署行），退回内容里最新的年龄。
                    .or_else(|| fields.iter().filter_map(|field| field.age).min()),
            )
            .with_fields(fields),
        )
    }
}

#[cfg(test)]
fn visual_age_label(text: &str, now: f64, observed_at: f64) -> String {
    if now - observed_at >= VISUAL_STALE_AFTER
        && !text.starts_with("上次通报")
        && !text.starts_with("最后通报")
        && !text.starts_with("最后已知")
    {
        format!("上次通报 · {text}")
    } else {
        text.into()
    }
}

#[cfg(test)]
fn wanted_stars(values: &BTreeMap<String, String>) -> Option<u8> {
    values
        .get("level")
        .or_else(|| values.get("stars"))?
        .parse::<u8>()
        .ok()
        .filter(|level| (1..=6).contains(level))
}

fn reported_action_detail<'a>(
    key: &FieldKey,
    values: &'a BTreeMap<String, String>,
) -> Option<&'a str> {
    let detail = ["detail", "label"]
        .into_iter()
        .find_map(|name| values.get(name))?;
    let state = values.get("state").map(String::as_str).unwrap_or_default();
    let standard_label = action_label(&key.target, state);
    let repeated = matches!(
        detail.as_str(),
        "目视发现" | "恢复目视" | "重新目视" | "失去目视" | "继续搜索" | "搜寻中"
    );
    (!repeated && standard_label != Some(detail.as_str())).then_some(detail)
}

fn action_label(target: &str, state: &str) -> Option<&'static str> {
    Some(match (target, state) {
        ("visual", "visual") => "警方发现目标",
        ("visual", "regained") => "警方重新发现目标",
        ("visual", "lost") => "失去目视",
        ("visual", "reported") => "收到目击报告",
        ("visual", "suspected") => "疑似发现",
        ("search", "active") => "正在搜寻",
        ("search", "ordered") => "已下令搜寻",
        ("search", "requested") => "请求搜寻",
        ("search", "standdown") => "搜寻已停止",
        _ => return None,
    })
}

fn age_seconds(now: f64, time: f64) -> u32 {
    let seconds = (now - time).max(0.0) as u32;
    let step = if seconds >= 60 { 60 } else { 5 };
    seconds / step * step
}

/// The clock of a vehicle row: the oldest part it currently displays.
///
/// A car is named by its model, and the paint, modifier and era refine it. The
/// row is as old as the oldest of those, so a supplement cannot make an older
/// description look freshly confirmed.
/// 方案 V2 §3.1 / §D03：按组件切出仍然可显示的 values。
///
/// 整条字段先过一遍字段级寿命；再做组件级过滤——瞬时动作到 20 秒就从显示的
/// values 里去掉，同一行的车型/颜色/方式照常留着。全部组件都过期才返回 `None`。
fn component_slice(
    key: &FieldKey,
    values: &BTreeMap<String, String>,
    observed_at: f64,
    now: f64,
) -> Option<BTreeMap<String, String>> {
    let components = keys::component_names(&key.target, values);
    if components.is_empty() {
        // 没有组件结构的字段（例如威胁、目视状态）整条按事实规则判断。
        return lifecycle::view(&key.target, &key.detail, values, observed_at, now)
            .visible()
            .then(|| values.clone());
    }
    let mut slice = values.clone();
    let mut shown = false;
    for component in components {
        let owned = keys::component_value_keys(&key.target, component);
        let present = owned.iter().any(|name| {
            values
                .get(*name)
                .is_some_and(|text| !text.trim().is_empty())
        });
        if !present {
            continue;
        }
        let stamp = keys::component_clock(&key.target, values, component, observed_at);
        if lifecycle::component_rule(&key.target, component, &key.detail, values)
            .at(now - stamp)
            .visible()
        {
            shown = true;
        } else {
            for name in owned {
                slice.remove(*name);
            }
        }
    }
    // 方案 V3 §D05：事实级收起不再先于组件判断——只要还有组件活着，这条
    // 事实就留着；全部组件都过期才真的收起。
    shown.then_some(slice)
}

/// 每个组件此刻的生命周期状态（§04.2 / E12）。
///
/// 组件时钟各自独立：`mobility.action` 20 秒就收，车型与颜色按事实级规则走，
/// 所以「车还写着，但『正在行驶』已经不再说」是正常状态，不是矛盾。
fn component_states(
    key: &FieldKey,
    values: &BTreeMap<String, String>,
    observed_at: f64,
    now: f64,
) -> Vec<(String, lifecycle::Freshness)> {
    keys::component_names(&key.target, values)
        .into_iter()
        .filter_map(|component| {
            let owned = keys::component_value_keys(&key.target, component);
            let present = owned.iter().any(|name| {
                values
                    .get(*name)
                    .is_some_and(|text| !text.trim().is_empty())
            });
            if !present {
                return None;
            }
            let stamp = keys::component_clock(&key.target, values, component, observed_at);
            let rule = lifecycle::component_rule(&key.target, component, &key.detail, values);
            Some((component.to_owned(), rule.at((now - stamp).max(0.0))))
        })
        .collect()
}

/// 每个组件的规范时钟（与 `component_slice` / `component_states` 同一口径）。
fn component_clocks(
    key: &FieldKey,
    values: &BTreeMap<String, String>,
    observed_at: f64,
) -> Vec<(String, f64)> {
    keys::component_names(&key.target, values)
        .into_iter()
        .map(|component| {
            (
                component.to_owned(),
                keys::component_clock(&key.target, values, component, observed_at),
            )
        })
        .collect()
}

/// 每个组件的内容修订号（U04）：只看组件值键的语义内容，不含组件时钟。
///
/// 时钟刷新、同一内容重新通报、老化都不改变指纹；只有组件值真的变化才变。
fn component_revisions(key: &FieldKey, values: &BTreeMap<String, String>) -> Vec<(String, u32)> {
    keys::component_names(&key.target, values)
        .into_iter()
        .map(|component| {
            let mut hash: u32 = 0x811c_9dc5;
            for name in keys::component_value_keys(&key.target, component) {
                let value = values.get(*name).map(String::as_str).unwrap_or("");
                for byte in name.as_bytes().iter().chain(value.as_bytes()) {
                    hash ^= u32::from(*byte);
                    hash = hash.wrapping_mul(0x0100_0193);
                }
            }
            (component.to_owned(), hash.max(1))
        })
        .collect()
}

fn mobility_clock(values: &BTreeMap<String, String>, fallback: f64) -> f64 {
    // 方案 V3 §04.3：行时钟 = 行里仍然显示的那些组件里最旧的一个。
    // 组件按别名表判定（`model`/`modelKey`、`colorKey`/`colorLabel`…），
    // 读取也走同一张表，旧记录里的 `colorKeyUpdatedAt` 依然认。
    // 上游 2.2.6.1 的 `_describe_mobility` 把移动细节（`movementDetail`，本项目
    // 的 `action` 组件）也算进行时钟，这里一并还原：只补一句「正沿街逃逸」
    // 不能把旧车型的时钟顶新。
    let mut clock = fallback;
    let mut any = false;
    for component in [
        "model",
        "vehicleClass",
        "color",
        "modifier",
        "era",
        "action",
    ] {
        if !keys::component_present("mobility", values, component) {
            continue;
        }
        let stamp = keys::component_clock("mobility", values, component, fallback);
        clock = if any { clock.min(stamp) } else { stamp };
        any = true;
    }
    if any {
        clock
    } else {
        fallback
    }
}

/// The clock of one garment row: this report, or the paint it still shows.
///
/// Upstream stamps a part with `min(stamp, colorUpdatedAt)`. Repeating a jacket
/// without naming its colour therefore keeps the colour's own time, and the row
/// does not look freshly confirmed. This matches it, so a restatement cannot
/// make an old description look new.
fn garment_clock(values: &BTreeMap<String, String>, onset: f64) -> f64 {
    // 上游：衣着行时钟 = min(本次播报时刻, 颜色时钟)。款式自己的时钟属于
    // 组件可见性，不参与整行时钟，否则只补颜色的播报会把旧款式拖成旧行。
    let mut clock = onset;
    if keys::component_present("clothing", values, "color") {
        clock = clock.min(keys::component_clock("clothing", values, "color", onset));
    }
    clock
}

fn garment_type(values: &BTreeMap<String, String>) -> &str {
    values
        .get("typeKey")
        .or_else(|| values.get("type"))
        .map(String::as_str)
        .unwrap_or_default()
}

/// Whether the card already holds identifying detail about the suspects.
///
/// Upstream derives this from the whole status rather than from one field: a
/// name, a description, a marking, a garment, or a described vehicle all count.
/// A suspect at six stars is excluded because that entry is the wanted level,
/// not a description.
fn traits_known(fields: &BTreeMap<FieldKey, KnownField>, now: f64) -> bool {
    let reliable = |field: &KnownField| field.value("evidenceCertainty") != "possible";
    fields.iter().any(|(key, field)| {
        if !reliable(field) || key.subject == "suspect_c" {
            return false;
        }
        // 方案 V4 §06.4：已经失效的特征不计入「已掌握目标特征」。
        // 失效 = 已经收起、或者讲的是未来/过去的事（那不是当前特征）。
        if matches!(field.value("timeScope"), "future" | "historical") {
            return false;
        }
        if !lifecycle::view(
            &key.target,
            &key.detail,
            &field.values,
            field.observed_at,
            now,
        )
        .state
        .visible()
        {
            return false;
        }
        match key.target.as_str() {
            "suspects" => field.value("state") == "identified",
            "appearance" => ["description", "marking", "known", "identityConfirmed"]
                .into_iter()
                .any(|name| !field.value(name).is_empty()),
            "clothing" => !field.value("description").is_empty() || !field.value("type").is_empty(),
            "mobility" => {
                !matches!(field.value("mode"), "foot" | "on_foot")
                    && (["model", "vehicleClass"]
                        .into_iter()
                        .any(|name| !field.value(name).is_empty())
                        || ["colorLabel", "colorKey"]
                            .into_iter()
                            .any(|name| color::localize_color(field.value(name)).is_some()))
            }
            _ => false,
        }
    })
}

/// 把方向插进地点文字里（方案 V3 §04.4）。
///
/// 方向是独立事实，显示时再合回同主体的地点行；插在来源括号之前，
/// 读起来还是「地点 · 向北（目击者）」。
#[cfg(test)]
fn insert_direction(text: &str, direction: &str) -> String {
    let direction = direction.trim();
    if direction.is_empty() {
        return text.to_owned();
    }
    match text.rfind('（') {
        Some(index) => format!("{} · {}{}", &text[..index], direction, &text[index..]),
        None => format!("{text} · {direction}"),
    }
}

/// 事实目标 → 显示类别（方案 V3 §07.1 的映射表）。
///
/// 警方位置与嫌犯位置是两个类别：警方的搜寻范围、路障、部署点归 `PoliceLocation`，
/// 其余位置归 `Location`。
fn display_kind(key: &FieldKey) -> Option<CardFieldKind> {
    Some(match key.target.as_str() {
        "majorEvent" => CardFieldKind::Event,
        "visual" => CardFieldKind::Visual,
        "wantedPhase" => CardFieldKind::Phase,
        "search" => CardFieldKind::Search,
        "mobility" => CardFieldKind::Mobility,
        "location"
            if matches!(
                key.detail.as_str(),
                "search_area" | "roadblock" | "road_closure" | "deployment"
            ) =>
        {
            CardFieldKind::PoliceLocation
        }
        "location" => CardFieldKind::Location,
        "suspects" => CardFieldKind::Suspects,
        "appearance" => CardFieldKind::Appearance,
        "clothing" => CardFieldKind::Clothing,
        "threat" => CardFieldKind::Threat,
        "tracker" => CardFieldKind::Tracker,
        "deployment" => CardFieldKind::Support,
        _ => return None,
    })
}

/// 把片段引用的事实身份收进集合（片段的 `fact_refs` 就是事实身份）。
#[cfg(any(windows, test))]
fn collect_span_refs<'a>(spans: &'a [display_model::DisplaySpan], out: &mut BTreeSet<&'a str>) {
    for span in spans {
        for id in &span.fact_refs {
            out.insert(id.as_str());
        }
    }
}

/// 显示类别的稳定名字（追踪里用英文小写，避免跟着界面文案变）。
#[cfg(any(windows, test))]
fn card_kind_name(kind: CardFieldKind) -> &'static str {
    match kind {
        CardFieldKind::Event => "event",
        CardFieldKind::Location => "location",
        CardFieldKind::Threat => "threat",
        CardFieldKind::Mobility => "mobility",
        CardFieldKind::Phase => "phase",
        CardFieldKind::Visual => "visual",
        CardFieldKind::Search => "search",
        CardFieldKind::PoliceLocation => "police_location",
        CardFieldKind::Support => "support",
        CardFieldKind::Tracker => "tracker",
        CardFieldKind::Suspects => "suspects",
        CardFieldKind::Appearance => "appearance",
        CardFieldKind::Clothing => "clothing",
    }
}

/// 判断 tracker label 是否只是规范 state 的同义重复。
fn tracker_label_redundant(label: &str, lost: bool, state: &str, has_new: bool) -> bool {
    let compact: String = label
        .chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '·' | '，' | ',' | '。' | '；' | ';'))
        .collect();
    let mentions_tracker = compact.contains("追踪") || compact.contains("信号");
    if lost
        && mentions_tracker
        && (compact.contains("丢失")
            || compact.contains("中断")
            || compact.contains("失去")
            || compact.contains("不可用"))
    {
        return true;
    }
    if !lost && state == "restored" && mentions_tracker && compact.contains("恢复") {
        return true;
    }
    if !lost
        && (state == "active" || compact.contains("信号正常"))
        && mentions_tracker
        && (compact.contains("正常") || compact.contains("活跃"))
    {
        return true;
    }
    if !lost
        && state.is_empty()
        && (compact == "追踪器通报"
            || compact == "收到追踪器通报"
            || compact == "追踪器信号"
            || compact == "追踪器")
    {
        return true;
    }
    if has_new && compact.contains("新定位") && !compact.contains("旧") {
        return true;
    }
    if !lost
        && matches!(state, "active" | "restored")
        && mentions_tracker
        && matches!(
            compact.as_str(),
            "追踪器通报" | "收到追踪器通报" | "追踪器信号" | "追踪器"
        )
    {
        return true;
    }
    if compact == "追踪器信号恢复"
        || compact == "追踪器信号丢失"
        || compact == "追踪器信号正常"
        || compact == "信号丢失"
        || compact == "信号恢复"
        || compact == "信号正常"
    {
        return true;
    }
    false
}

fn field_text(key: &FieldKey, values: &BTreeMap<String, String>) -> Option<String> {
    let value = |key: &str| values.get(key).map(String::as_str);
    let join = |keys: &[&str]| {
        let mut fields = Vec::new();
        for &key in keys {
            if let Some(text) = value(key) {
                if !fields.contains(&text) {
                    fields.push(text);
                }
            }
        }
        (!fields.is_empty()).then(|| fields.join(" · "))
    };
    match key.target.as_str() {
        "location" => {
            let place = value("place")
                .or_else(|| value("placeLabelEn"))
                .map(|text| strip_place_tail(&strip_place_lead(text)))
                .filter(|text| !text.trim().is_empty());
            // 方案 V2 §3.3：只报方向、没有地点时也照样显示（独立成行）。
            let Some(place) = place else {
                let direction = value("direction")
                    .or_else(|| value("heading"))
                    .map(normalize_direction)
                    .filter(|text| !text.trim().is_empty())?;
                return Some(format!("通报方向：{direction}"));
            };
            let place = place.as_str();
            let direction = value("direction")
                .filter(|direction| *direction != place)
                .map(normalize_direction);
            let heading = value("heading")
                .filter(|heading| *heading != place && Some(*heading) != direction.as_deref())
                .map(normalize_direction);
            let location = [Some(place.to_owned()), direction, heading]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" · ");
            if location.is_empty() {
                return None;
            }
            let reported_role = value("role").unwrap_or_default();
            let possible = value("evidenceCertainty") == Some("possible")
                || reported_role.starts_with("possible_");
            let source = match value("source").or_else(|| value("sourceType")) {
                Some("officer" | "police" | "unit") => "警员",
                Some("witness" | "caller") => "目击者",
                Some("cctv" | "camera") => "监控",
                Some("tracker" | "gps") => "追踪器",
                Some("dispatch" | "dispatcher") => "调度中心",
                Some("unknown" | "unspecified" | "") | None => "",
                Some(label) => label,
            };
            let role = match (key.detail.as_str(), possible) {
                ("destination", _) => "预计目的地",
                ("search_area", true) => "可能的搜寻范围",
                ("search_area", false) => "警方搜寻范围",
                ("roadblock", true) => "疑似路障位置",
                ("roadblock", false) => "路障位置",
                ("road_closure", true) => "疑似封路地点",
                ("road_closure", false) => "封路地点",
                ("deployment", true) => "疑似部署点",
                ("deployment", false) if reported_role == "police_breach_target" => "警方行动地点",
                ("deployment", false) => "警力部署点",
                ("incident", true) => "疑似事发地",
                ("incident", false) => "事发地",
                // 历史槽位与「已知地点」老化后的「最后已知位置」分开写：
                // 一条旧的目击记录不能和卡片上仍有效的地点同名。疑似的一律
                // 走下面的「疑似地点」，不另造说法。
                ("historical", false) => "最后目击位置",
                (_, true) => "疑似地点",
                _ if matches!(
                    reported_role,
                    "last_seen" | "last_sighting" | "last_seen_generic_site"
                ) =>
                {
                    "最后目击位置"
                }
                // 方案 V4 §7.2：监控发现的行必须写清是「监控曾发现」，
                // 不能只留一个光秃秃的地名——那会被当成「你现在的位置」。
                _ if matches!(reported_role, "recorded_sighting" | "camera_sighting") => {
                    "监控曾发现"
                }
                _ if value("timeScope") == Some("historical") => "最后已知位置",
                _ => "",
            };
            let location = if role.is_empty() {
                location
            } else {
                format!("{role}：{location}")
            };
            // 角色本身已经写明「监控」时，不再重复「（监控）」后缀。
            let source = if source.is_empty() || (role == "监控曾发现" && source == "监控") {
                ""
            } else {
                source
            };
            return Some(if source.is_empty() {
                location
            } else {
                format!("{location}（{source}）")
            });
        }
        "mobility" => {
            // 对齐上游 `police_metadata.py:42-53`：限定词在前、名称在最后；
            // `movementDetail`（逃逸中/横穿之类）参与描述；`era` 只在有 model 时加。
            let mode_word = |mode: &str| match mode {
                "foot" | "on_foot" => Some("徒步"),
                "vehicle" | "car" => Some("乘车"),
                "motorcycle" => Some("摩托车"),
                "bicycle" => Some("自行车"),
                "boat" => Some("船只"),
                "aircraft" | "airborne" => Some("空中"),
                "swimming" => Some("游泳"),
                "parachute" | "parachuting" => Some("跳伞"),
                "train" => Some("列车"),
                _ => None,
            };
            let color = value("colorLabel").or_else(|| value("colorKey"));
            let name = value("model")
                .or_else(|| value("vehicleClass"))
                .or_else(|| value("mode").and_then(mode_word))
                .or_else(|| value("description"));
            let mut described = Vec::new();
            for text in value("movementDetail")
                .into_iter()
                .chain(value("modifier"))
                .chain(color)
                .chain(value("model").and(value("era")))
                .chain(name)
            {
                if !described.contains(&text) {
                    described.push(text);
                }
            }
            return (!described.is_empty())
                .then(|| described.join(" · "))
                .or_else(|| Some(value("mode").and_then(mode_word)?.into()));
        }
        "appearance" => {
            let mut appearance = join(&[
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
            ]);
            if value("dyeMarked") == Some("true") && value("marking").is_none() {
                appearance = Some(
                    appearance
                        .map_or_else(|| "染料标记".into(), |text| format!("{text} · 染料标记")),
                );
            }
            let identity = if value("identityConfirmed") == Some("true") {
                "身份已确认"
            } else if value("identityCandidate") == Some("true") {
                "疑似身份"
            } else if value("known") == Some("true") {
                "已知外貌"
            } else {
                ""
            };
            return match (appearance, identity) {
                (Some(text), "") => Some(text),
                (Some(text), identity) => Some(format!("{identity} · {text}")),
                (None, "") => None,
                (None, identity) => Some(identity.into()),
            };
        }
        "clothing" => {
            let part = match key.detail.as_str() {
                "headgear" => "头饰",
                "top" => "上装",
                "bottom" => "下装",
                "fullBody" => "连身装",
                _ => "",
            };
            let mut text = Vec::new();
            for piece in value("colorLabel")
                .or_else(|| value("colorKey"))
                .into_iter()
                .chain(
                    ["type", "description", "pattern", "label"]
                        .into_iter()
                        .filter_map(value),
                )
            {
                // 真实库里 `description` 常常就是把颜色和类型拼好的整串
                // （`橙色 · 束身衣`），直接加会写成「橙色 · 束身衣 · 橙色 · 束身衣」。
                // 但只跳过「整串都重复」还不够：`衬衫` 已出现、`漂白水洗的` 是新的时，
                // 整串被加进去又会写成「衬衫 · 漂白水洗的 · 衬衫」。
                // 所以按片段过滤，只补进还没出现过的部分。
                for part in piece.split(" · ") {
                    if !part.is_empty() && !text.contains(&part) {
                        text.push(part);
                    }
                }
            }
            let text = if text.is_empty() {
                return None;
            } else {
                text.join(" · ")
            };
            return Some(if part.is_empty() {
                text
            } else {
                format!("{part} · {text}")
            });
        }
        "threat" => {
            // Every threat report collapses to one of three words upstream
            // (`police_semantics.py:171-173`): the raw weapon text is not shown,
            // so a grenade launcher and a rifle read as "重武器" and "确认持械"
            // rather than as two different sentences.
            let raw = join(&["label", "weapon", "weaponLabel", "description"]).unwrap_or_default();
            if raw.is_empty() && value("armed") == Some("false") {
                return Some("未发现武器".into());
            }
            let heavy = ["重武", "RPG", "榴弹", "爆炸", "手雷", "燃烧瓶"]
                .iter()
                .any(|word| raw.contains(word));
            let word = if heavy {
                "重武器"
            } else if value("certainty") == Some("confirmed") {
                "确认持械"
            } else {
                "疑似持械"
            };
            return Some(if value("subjectScope") == Some("shooter") {
                format!("射手身份未明 · {word}")
            } else {
                word.into()
            });
        }
        "tracker" => {
            // Canonical tracker wording. `active=false` or `lost` overrides
            // any older active/restored state for the same tracker id.
            let state = value("state").unwrap_or_default();
            let active = value("active");
            let lost = state == "lost" || active == Some("false");
            let core = if lost {
                "追踪器信号丢失"
            } else {
                match state {
                    "restored" => "追踪器信号恢复",
                    "active" => "追踪器信号正常",
                    _ if active == Some("true") => "追踪器信号正常",
                    _ => "收到追踪器通报",
                }
            };
            let object = match value("trackedObject") {
                Some("person" | "suspect") => "人物 · ",
                Some("vehicle" | "car") => "载具 · ",
                _ => "",
            };
            let has_new = value("hasNewLocation") == Some("true");
            let mut text = String::from(object);
            text.push_str(core);
            if has_new {
                text.push_str(" · 获得新定位");
                if let Some(place) = value("location").or_else(|| value("place")) {
                    let place = place.trim();
                    if !place.is_empty() {
                        text.push_str(" · ");
                        text.push_str(place);
                    }
                }
            }
            // A label is only supplemental when it carries independent
            // information; "恢复追踪器通报"/"追踪器信号中断" just repeats the
            // canonical state and must not render a second time.
            if let Some(label) = value("label").map(str::trim).filter(|l| !l.is_empty()) {
                let redundant = tracker_label_redundant(label, lost, state, has_new);
                if !redundant && !text.contains(label) {
                    text.push_str(" · ");
                    text.push_str(label);
                }
            }
            return Some(text);
        }
        "suspects" => {
            let status = match value("state") {
                Some("identified") if value("evidenceCertainty") == Some("possible") => {
                    "疑似确认身份"
                }
                Some("identified") => "身份已确认",
                Some("multiple") => "多名嫌犯",
                Some("split") => "嫌犯已分散",
                _ => "",
            };
            let note = join(&["label", "name", "names", "group", "groups"])
                .map(|text| text.replace('|', "、"))
                .unwrap_or_default();
            let count = value("count")
                .and_then(|count| count.parse::<u8>().ok())
                .filter(|count| *count > 0)
                .map(|count| format!("{count} 人"))
                .unwrap_or_default();
            let text = [status, &count, &note]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(" · ");
            return (!text.is_empty()).then_some(text);
        }
        "deployment" => {
            let named = value("unitLabel").or_else(|| value("unit"))?;
            // A message about one unit, or some of a fleet, must not look like it
            // speaks for the whole unit. Upstream marks these "单个" or "部分" so a
            // disabled aircraft cannot be read as the fleet being unavailable.
            let unit = match key.detail.as_str() {
                "single_unspecified" => format!("单个{named}"),
                "multiple_subset" => format!("部分{named}"),
                _ => named.to_string(),
            };
            let unit = unit.as_str();
            let stage = match value("stage")? {
                "requested" => "请求支援",
                "ordered" => "已下令",
                "authorized" => "已批准",
                "expected" => "预计到场",
                "dispatched" | "assigned" => "已派遣",
                "en_route" | "responding" => "在途",
                "arriving" => "即将到场",
                "arrived" | "on_scene" => "已到场",
                "deploying" => "部署中",
                "deployed" | "set" => "已部署",
                "withdrawing" => "撤离中",
                "withdrawn" => "已撤离",
                "returning" => "返航中",
                "refueling" => "补给中",
                "refueling_outbound" => "前往补给",
                "out_of_fuel" => "燃油不足",
                "unavailable" => "暂不可用",
                "reported" if !key.detail.is_empty() => "通报",
                _ => return None,
            };
            // A request reads as the unit being on its way and nothing else:
            // upstream hides the sentence's own label for that stage, so the
            // row does not say "requesting backup · requested air search"
            // twice (`PoliceChannelOverlay.qml:1236-1247`).
            let detail = value("label")
                .filter(|text| *text != unit && *text != named && *text != stage)
                .filter(|_| value("stage") != Some("requested") || key.detail == "plan");
            // A unit that has been told to leave is leaving, whatever stage the
            // order was recorded under. Saying "已派遣" would claim it is still
            // on its way in. Upstream shows the same two words for an
            // outbound order: a ground unit withdraws, air support returns.
            let leaving = matches!(
                value("stage"),
                Some("returning" | "withdrawing" | "withdrawn")
            );
            let outbound = value("direction") == Some("outbound")
                && matches!(value("action"), Some("return_to_base" | "stand_down"));
            let stage = if matches!(key.detail.as_str(), "plan" | "plan_bare") {
                match value("action") {
                    Some("return_to_base") => "奉命返航",
                    Some("stand_down") => "奉命撤回",
                    _ => detail.unwrap_or(stage),
                }
            } else if outbound && !leaving {
                if named == "空中单位" {
                    "返航中"
                } else {
                    "撤离中"
                }
            } else {
                stage
            };
            let mut text = format!("{unit}{stage}");
            if let Some(detail) = detail.filter(|text| *text != stage) {
                if !text.contains(detail) {
                    text.push_str(" · ");
                    text.push_str(detail);
                }
            }
            return Some(text);
        }
        "majorEvent" => return alert_text(value),
        "wantedPhase" => {
            let phase = match value("state")? {
                "reported" => "收到报警",
                "responding" => "正在响应",
                "pursuit" => "目视追捕",
                "visual_lost" => "失去目视",
                // The card substitutes the trait hint, which depends on the
                // whole card rather than on this one fact.
                "heat" => "区域警戒",
                _ => return None,
            };
            Some(phase.to_owned())
        }
        "visual" | "search" => {
            let label = action_label(&key.target, value("state")?);
            let detail = reported_action_detail(key, values);
            match (label, detail) {
                (Some(label), Some(detail)) => Some(format!("{label} · {detail}")),
                (Some(label), None) | (None, Some(label)) => Some(label.into()),
                (None, None) => None,
            }
        }
        _ => None,
    }
}

/// The notice slot's text, with the hedge an unconfirmed report needs.
///
/// Upstream prefixes "疑似" unless the wording already hedges, so an
/// unconfirmed report never reads as fact.
fn alert_text<'a>(value: impl Fn(&str) -> Option<&'a str>) -> Option<String> {
    let label = match value("kind")? {
        "officer_down" => "警员倒地",
        "officer_injured" => "警员受伤",
        "officer_killed" => "警员阵亡",
        "radio_report" | "unit_report" => value("label").unwrap_or_default(),
        _ => return None,
    };
    let label = if label.is_empty() {
        "警情通报"
    } else {
        label
    };
    Some(
        if value("evidenceCertainty") == Some("possible")
            && !label.starts_with("疑似")
            && !label.starts_with("可能")
        {
            format!("疑似{label}")
        } else {
            label.to_string()
        },
    )
}

/// 警频字幕开头的说话人。空中单位和军方要单独写，不能因为带有 air 或 unit 就被收成别的角色。
#[cfg_attr(not(windows), allow(dead_code))] // 只有 Windows 运行时的字幕头会用到
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SpeakerKind {
    Dispatch,
    AirSupport,
    AirUnit,
    Ground,
    Military,
    Channel,
    Other,
}

#[cfg_attr(not(windows), allow(dead_code))] // 只有 Windows 运行时（`plugin`）调用
pub(crate) fn speaker_kind(speaker: &str) -> SpeakerKind {
    let speaker = speaker.trim();
    let role = speaker.to_ascii_lowercase();
    if speaker.is_empty() {
        SpeakerKind::Channel
    } else if role == "military" || speaker == "军方" {
        SpeakerKind::Military
    } else if role == "air_unit" || speaker == "空中单位" {
        SpeakerKind::AirUnit
    } else if role.contains("heli") || role.contains("air") || speaker.contains("空中") {
        SpeakerKind::AirSupport
    } else if role.contains("dispatch") || speaker.contains("调度") || speaker.contains("調度")
    {
        SpeakerKind::Dispatch
    } else if role.contains("unit")
        || role.contains("officer")
        || role == "police_radio"
        || speaker.contains("警员")
        || speaker.contains("警員")
        || speaker.contains("警官")
    {
        SpeakerKind::Ground
    } else {
        SpeakerKind::Other
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_revision_ignores_the_clock_and_tracks_the_text() {
        let first = CardLine {
            key: String::new(),
            text: "黑色夹克".into(),
            age: Some(0),
            spans: Vec::new(),
        };
        let later = CardLine {
            key: String::new(),
            text: "黑色夹克".into(),
            age: Some(45),
            spans: Vec::new(),
        };
        assert_eq!(
            first.revision(),
            later.revision(),
            "age ticks are not an edit"
        );
        let other = CardLine {
            key: String::new(),
            text: "白色夹克".into(),
            age: Some(0),
            spans: Vec::new(),
        };
        assert_ne!(
            first.revision(),
            other.revision(),
            "a new line is a new fragment"
        );
        let mut split = first.clone();
        split.spans.push(CardSpan::plain("蓝"));
        assert_ne!(
            split.revision(),
            first.revision(),
            "a split colour is an edit"
        );
    }

    #[test]
    fn the_card_turns_one_page_at_a_time_and_wraps() {
        // 页号只随时间单向前进：翻页时应逐页 +1，到末页回到第 0 页，
        // 不能跳页（跳页在现场就是「翻页时闪一下」）。
        let window = Duration::from_secs(18);
        let pages = 3;
        let mut last = 0;
        let mut wraps = 0;
        for step in 0..=600u64 {
            let elapsed = Duration::from_millis(step * 100);
            let page = card_page(elapsed, pages, window);
            assert!(page < pages);
            if page != last {
                assert_eq!(page, (last + 1) % pages, "page jumped at {elapsed:?}");
                if page == 0 {
                    wraps += 1;
                }
                last = page;
            }
        }
        assert!(wraps >= 2, "the cycle should wrap more than once");
    }

    #[test]
    fn military_and_air_units_are_not_folded_into_the_older_roles() {
        assert_eq!(speaker_kind("air_dispatch"), SpeakerKind::AirSupport);
        assert_eq!(speaker_kind("dispatch_heli"), SpeakerKind::AirSupport);
        assert_eq!(speaker_kind("空中支援"), SpeakerKind::AirSupport);
        assert_eq!(speaker_kind("air_unit"), SpeakerKind::AirUnit);
        assert_eq!(speaker_kind("空中单位"), SpeakerKind::AirUnit);
        assert_eq!(speaker_kind("military"), SpeakerKind::Military);
        assert_eq!(speaker_kind("军方"), SpeakerKind::Military);
        assert_eq!(speaker_kind("dispatch"), SpeakerKind::Dispatch);
        assert_eq!(speaker_kind("调度中心"), SpeakerKind::Dispatch);
        assert_eq!(speaker_kind("officer"), SpeakerKind::Ground);
        assert_eq!(speaker_kind("地面警员"), SpeakerKind::Ground);
        assert_eq!(speaker_kind(""), SpeakerKind::Channel);
        assert_eq!(speaker_kind("杰森"), SpeakerKind::Other);
    }

    #[test]
    fn leaving_curfew_for_a_pursuit_is_also_a_sighting() {
        // 从戒严转入追捕，意味着警方重新看到目标才开始追。
        // 只写阶段会让卡片说「正在追捕」，却没有任何目视信息。
        let document = json!({
            "category":"dispatch_central",
            "metadata_status":"verified_event",
            "confirmed":{
                "utterance_en":"Fugitive spotted in central Lummox County.",
                "grammar_expansions":[
                    {"native_rule_name":"dispatch: transition from heat to wanted 3 stars"}
                ]
            }
        });
        let mut status = Status::default();
        status.apply(report_of(&document), 10.0, 10.0);
        let card = status.card(11.0).unwrap();
        assert_eq!(card.heading, "警方发现目标");
    }

    #[test]
    fn a_line_that_matches_two_rules_keeps_what_both_say() {
        // 真实库里 3,893 条核验记录同时对上两条规则，多数是「4 星 + 5 星」这类
        // 星级过渡：同一条声音，规则读到的星级不同。之前这种记录被整个丢掉，
        // 卡片上什么也没有；正确的做法是留下两条都认同的部分——这里是「正在追捕」。
        let two_levels = json!({
            "category":"dispatch_central",
            "metadata_status":"verified_event",
            "confirmed":{
                "utterance_en":"Assault suspect spotted in Vice Beach, sending additional units.",
                "grammar_expansions":[
                    {"native_rule_name":"dispatch: transition from heat to wanted 4 stars"},
                    {"native_rule_name":"dispatch: transition from heat to wanted 5 stars"}
                ]
            }
        });
        let mut status = Status::default();
        status.apply(report_of(&two_levels), 10.0, 10.0);
        let card = status
            .card(11.0)
            .expect("two agreeing rules still say something");
        // 从戒严转追捕同时是一次目视，所以标题是「发现目标」；
        // 两条规则的阶段一致，星级读不准，所以正文只写阶段、不写星级。
        assert_eq!(card.heading, "警方发现目标");
        assert_eq!(
            card.fields.len(),
            1,
            "{:?}",
            card.fields.iter().map(|f| &f.value).collect::<Vec<_>>()
        );
        assert_eq!(
            card.fields[0].value, "目视追捕",
            "星级读不准时不该写任何一个"
        );
    }

    #[test]
    fn a_shared_vehicle_keeps_the_common_colour_when_the_model_differs() {
        let one = reviewed(json!([
            {"target":"mobility","values":{"mode":"car","colorKey":"black","colorLabel":"黑色","model":"轿车"}}
        ]));
        let two = reviewed(json!([
            {"target":"mobility","values":{"mode":"car","colorKey":"black","colorLabel":"黑色","model":"跑车"}}
        ]));
        let facts = facts_common_to_all(&[one.facts, two.facts]);
        assert_eq!(facts.len(), 1, "conflated into one shared fact");
        assert_eq!(facts[0].value("mode"), "car");
        assert_eq!(facts[0].value("colorLabel"), "黑色");
        assert_eq!(facts[0].value("model"), "", "the model must not be guessed");
        assert!(facts[0].value("model").is_empty());
    }

    #[test]
    fn a_shared_vehicle_with_a_different_kind_is_not_merged() {
        let one = reviewed(json!([
            {"target":"mobility","values":{"mode":"car","vehicleClass":"轿车","colorKey":"black"}}
        ]));
        let two = reviewed(json!([
            {"target":"mobility","values":{"mode":"car","vehicleClass":"摩托","colorKey":"black"}}
        ]));
        assert!(facts_common_to_all(&[one.facts, two.facts]).is_empty());
    }

    #[test]
    fn two_locations_that_disagree_on_role_or_place_do_not_merge() {
        let role_a = reviewed(json!([
            {"target":"location","values":{"place":"市中心","role":"last_seen"}}
        ]));
        let role_b = reviewed(json!([
            {"target":"location","values":{"place":"市中心","role":"police_destination"}}
        ]));
        assert!(facts_common_to_all(&[role_a.facts, role_b.facts]).is_empty());

        let place_a = reviewed(json!([
            {"target":"location","values":{"place":"市中心","role":"last_seen"}}
        ]));
        let place_b = reviewed(json!([
            {"target":"location","values":{"place":"东站","role":"last_seen"}}
        ]));
        assert!(facts_common_to_all(&[place_a.facts, place_b.facts]).is_empty());
    }

    #[test]
    fn one_sided_fields_are_dropped_from_a_shared_location() {
        let one = reviewed(json!([
            {"target":"location","values":{"place":"市中心","role":"last_seen","direction":"North"}}
        ]));
        let two = reviewed(json!([
            {"target":"location","values":{"place":"市中心","role":"last_seen"}}
        ]));
        let facts = facts_common_to_all(&[one.facts, two.facts]);
        assert_eq!(facts.len(), 1);
        assert_eq!(facts[0].value("place"), "市中心");
        assert!(facts[0].value("direction").is_empty());
    }

    #[test]
    fn a_shared_location_is_matched_by_its_place_key_not_only_by_its_name() {
        // 同一个地方的两种叫法：凭标准化地点标识合并，不凭名字相似。
        let one = reviewed(json!([
            {"target":"location","values":{"place":"典当城","placeKey":"pawn shop","role":"last_seen"}}
        ]));
        let two = reviewed(json!([
            {"target":"location","values":{"place":"典当行","placeKey":"pawn shop","role":"last_seen"}}
        ]));
        let facts = facts_common_to_all(&[one.facts, two.facts]);
        assert_eq!(facts.len(), 1, "the same place key must survive the merge");
        assert_eq!(facts[0].value("placeKey"), "pawn shop");
        assert!(!facts[0].value("place").is_empty());
    }

    #[test]
    fn locations_with_different_place_keys_do_not_merge() {
        let one = reviewed(json!([
            {"target":"location","values":{"place":"典当城","placeKey":"pawn shop","role":"last_seen"}}
        ]));
        let two = reviewed(json!([
            {"target":"location","values":{"place":"典当城","placeKey":"south bank","role":"last_seen"}}
        ]));
        assert!(facts_common_to_all(&[one.facts, two.facts]).is_empty());
    }

    #[test]
    fn a_disagreeing_direction_does_not_wipe_the_location() {
        let one = reviewed(json!([
            {"target":"location","values":{"place":"市中心","role":"last_seen","direction":"North"}}
        ]));
        let two = reviewed(json!([
            {"target":"location","values":{"place":"市中心","role":"last_seen","direction":"South"}}
        ]));
        let facts = facts_common_to_all(&[one.facts, two.facts]);
        assert_eq!(facts.len(), 1, "the shared place must survive");
        assert_eq!(facts[0].value("place"), "市中心");
        assert!(facts[0].value("direction").is_empty());
    }

    #[test]
    fn a_disagreeing_colour_does_not_wipe_the_vehicle() {
        let one = reviewed(json!([
            {"target":"mobility","values":{"mode":"car","model":"绝品APOC","modelKey":"apoc","colorKey":"red","colorLabel":"红色"}}
        ]));
        let two = reviewed(json!([
            {"target":"mobility","values":{"mode":"car","model":"绝品APOC","modelKey":"apoc","colorKey":"blue","colorLabel":"蓝色"}}
        ]));
        let facts = facts_common_to_all(&[one.facts, two.facts]);
        assert_eq!(facts.len(), 1, "the agreed vehicle must survive");
        assert_eq!(facts[0].value("model"), "绝品APOC");
        assert!(facts[0].value("colorKey").is_empty());
    }

    #[test]
    fn an_english_label_difference_does_not_wipe_the_location() {
        // 英文原名只是显示数据，不是另一份证据：说不一致也不能作废地点。
        let one = reviewed(json!([
            {"target":"location","values":{"place":"市中心","placeKey":"city center","placeLabelEn":"City Center","role":"last_seen"}}
        ]));
        let two = reviewed(json!([
            {"target":"location","values":{"place":"市中心","placeKey":"city center","placeLabelEn":"Downtown","role":"last_seen"}}
        ]));
        let facts = facts_common_to_all(&[one.facts, two.facts]);
        assert_eq!(facts.len(), 1);
        assert_eq!(facts[0].value("place"), "市中心");
        assert!(facts[0].value("placeLabelEn").is_empty());
    }

    #[test]
    fn a_level_every_rule_agrees_on_is_kept() {
        // 两条规则读到同一个星级，那就是可靠的，要写出来。
        let same_level = json!({
            "category":"dispatch_central",
            "metadata_status":"verified_event",
            "confirmed":{
                "utterance_en":"Assault suspect spotted.",
                "grammar_expansions":[
                    {"native_rule_name":"dispatch: transition from heat to wanted 4 stars"},
                    {"native_rule_name":"dispatch: transition from heat to wanted 4 star"}
                ]
            }
        });
        let mut status = Status::default();
        status.apply(report_of(&same_level), 10.0, 10.0);
        let card = status.card(11.0).unwrap();
        assert_eq!(card.heading, "警方发现目标");
        assert_eq!(card.fields[0].value, "目视追捕");
    }

    #[test]
    fn a_description_update_reaches_the_card_from_its_slots() {
        // 真实库里 55,968 条 `commentary: updated suspect description part 2`
        // 只带衣着槽位、没有已审效果，走的是按槽位提取那条路。
        // 早先只放行两个规则名，这批记录一条都不产出：
        // 一句话明明在讲「条纹背心和长裤」，卡片上却什么也没有。
        let document = json!({
            "category":"dispatch_central",
            "metadata_status":"verified_event",
            "confirmed":{
                "utterance_en":"They are now wearing a striped tanktop and pants.",
                "grammar_expansions":[
                    {"native_rule_name":"commentary: updated suspect description part 2"}
                ],
                "parameters":[
                    {"slot_name":"a clothing colors","value_en":"striped","value_zh":"条纹的",
                     "value_basis":"verified_original_grammar_expansion"},
                    {"slot_name":"clothing top type","value_en":"tanktop","value_zh":"背心",
                     "value_basis":"verified_original_grammar_expansion"},
                    {"slot_name":"clothing bottom type","value_en":"pants","value_zh":"长裤",
                     "value_basis":"verified_original_grammar_expansion"}
                ]
            }
        });
        let mut status = Status::default();
        status.apply(report_of(&document), 10.0, 10.0);
        let rows: Vec<_> = status
            .card(11.0)
            .unwrap()
            .fields
            .into_iter()
            .filter(|field| field.kind == CardFieldKind::Clothing)
            .map(|field| field.value)
            .collect();
        assert!(rows.iter().any(|row| row.contains("背心")), "{rows:?}");
        assert!(rows.iter().any(|row| row.contains("长裤")), "{rows:?}");
        // 颜色只跟着它紧挨着的那件，不会串到长裤上。
        let top = rows
            .iter()
            .find(|row| row.contains("背心"))
            .expect("the top");
        assert!(top.contains("条纹的"), "{top}");
        let bottom = rows
            .iter()
            .find(|row| row.contains("长裤"))
            .expect("the bottom");
        assert!(!bottom.contains("条纹的"), "{bottom}");
    }

    #[test]
    fn a_garment_is_not_described_twice() {
        // 真实库里 `description` 常常已经把颜色和类型拼好了
        // （`麻灰色 · 束身衣`），而卡片又从 colorLabel、type、description 各取一次，
        // 于是同一件衣服写成「橙色 · 束身衣 · 橙色 · 束身衣」。
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"clothing","values":{"subjectId":"first","parts":{"top":{
                    "type":"束身衣","typeKey":"corset",
                    "colorLabel":"橙色","colorKey":"orange",
                    "description":"橙色 · 束身衣"}}}}
            ])),
            10.0,
            10.0,
        );
        let row = status
            .card(11.0)
            .unwrap()
            .fields
            .into_iter()
            .find(|field| field.kind == CardFieldKind::Clothing)
            .expect("the garment row");
        assert_eq!(row.value, "上装 · 橙色 · 束身衣", "{}", row.value);

        // 只重复了一部分也要处理：`衬衫` 已出现、`漂白水洗的` 是新的。
        // 整串加进去会写成「衬衫 · 漂白水洗的 · 衬衫」。
        let mut partial = Status::default();
        partial.apply(
            reviewed(json!([
                {"target":"clothing","values":{"subjectId":"first","parts":{"top":{
                    "type":"衬衫","typeKey":"shirt",
                    "colorLabel":"漂白水洗的","colorKey":"bleach wash",
                    "description":"漂白水洗的 · 衬衫"}}}}
            ])),
            10.0,
            10.0,
        );
        let row = partial
            .card(11.0)
            .unwrap()
            .fields
            .into_iter()
            .find(|field| field.kind == CardFieldKind::Clothing)
            .expect("the garment row");
        assert_eq!(row.value, "上装 · 漂白水洗的 · 衬衫", "{}", row.value);
    }

    use serde_json::json;

    #[test]
    fn every_police_place_from_one_report_joins_one_line() {
        // 同一条通报里的搜寻范围、路障、封路要连成一句，用「 / 」隔开。
        // 三条以上时只有前两条能连上，第三条另起一行——那是分行错误，
        // 不是设计。
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"location","values":{"role":"search_area","place":"西门"}},
                {"target":"location","values":{"role":"roadblock_site","place":"桥南"}},
                {"target":"location","values":{"role":"road_closure","place":"北高架"}}
            ])),
            10.0,
            10.0,
        );
        let card = status.card(11.0).unwrap();
        let lines: Vec<_> = card
            .sections()
            .into_iter()
            .flat_map(|section| section.lines)
            .map(|line| line.text)
            .collect();
        let joined = lines.iter().filter(|line| line.contains("西门")).count();
        assert_eq!(joined, 1, "{lines:?}");
        let places = lines
            .iter()
            .find(|line| line.contains("西门"))
            .expect("the joined line");
        assert!(places.contains("桥南"), "{places}");
        assert!(places.contains("北高架"), "{places}");
        assert_eq!(lines.len(), 1, "三项应当只有一行: {lines:?}");
    }

    #[test]
    fn a_ticking_clock_is_the_same_card() {
        let mut current = Card {
            heading: "目视追捕".into(),
            heading_age: Some(3),
            stars: None,
            lost: false,
            reported: false,
            fields: vec![CardField {
                stale: false,
                slot: String::new(),
                kind: CardFieldKind::Location,
                value: "旧码头".into(),
                age: Some(3),
                subject: None,
                observed_at_us: 1_000_000,
                reported: false,
                muted: false,
            }],
        };
        let mut later = current.clone();
        later.heading_age = Some(4);
        later.fields[0].age = Some(4);
        assert!(current.same_facts(&later));
        current.fields[0].value = "东站".into();
        assert!(!current.same_facts(&later));
    }

    #[test]
    fn shorter_cards_reach_later_pages_before_their_timeout() {
        let window = Duration::from_secs(18);
        assert_eq!(card_page(Duration::ZERO, 4, window), 0);
        assert_eq!(card_page(Duration::from_secs(14), 4, window), 3);
        assert_eq!(card_page(Duration::from_secs(18), 4, window), 0);
        assert_eq!(card_page(Duration::from_secs(6), 2, window), 0);
        assert_eq!(card_page(Duration::from_secs(7), 2, window), 1);
        assert_eq!(
            card_page(Duration::from_secs(9), 4, Duration::from_secs(10)),
            3
        );
    }

    fn reviewed(effects: Value) -> Report {
        Report::from_document(&json!({
            "category": "dispatch_central",
            "ui_annotation": {
                "review_status": "accepted",
                "review_policy": "single_agent",
                "reviewers": ["reviewer"],
                "ui_relevance": "update",
                "effects": effects
            }
        }))
        .unwrap()
    }

    fn report_of(document: &Value) -> Report {
        Report::from_document(document).unwrap()
    }

    #[test]
    fn new_pursuit_reports_extend_the_card_until_inactivity_or_standdown() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"pursuit","level":3}},
                {"target":"location","values":{"place":"北桥"}}
            ])),
            100.0,
            101.0,
        );
        assert_eq!(status.card(119.0).unwrap().heading, "目视追捕");
        status.apply(
            reviewed(json!([
                {"target":"deployment","values":{"unit":"空中单位","stage":"returning"}}
            ])),
            120.0,
            121.0,
        );
        assert!(status
            .card(139.0)
            .unwrap()
            .fields
            .iter()
            .any(|field| { field.value == "空中单位返航中" }));
        let card = status.card(144.0).unwrap();
        assert!(card.fields.iter().any(|field| field.value == "北桥"));
        // 支援行常驻：24 秒之后仍在，只由新阶段更新（需求 §5.4）。
        assert!(card
            .fields
            .iter()
            .any(|field| field.value == "空中单位返航中"));

        // 星级还在（level 3）就一直保留，不按无更新寿命收起，直到星级消失。
        assert!(status.card(145.0).is_some());
        // 卡片保留到下一次更新：没有新情报时不按寿命收起，星级归零也一样。
        // 上游 2.2.6.1 另有一条：连续 120 秒没有有效更新就整轮清空，所以这里
        // 取整轮还活着的时刻（最后一次更新在 120 秒，静默清空在 240 秒）。
        assert!(status.card(230.0).is_some());
        status.set_wanted_stars(Some(0));
        assert!(status.card(230.0).is_some(), "星级归零不再把卡片收掉");
        status.set_wanted_stars(None);
        assert!(status.card(110.0).is_some());
        status.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"pursuit","level":2}},
                {"target":"location","values":{"place":"南门"}}
            ])),
            150.0,
            151.0,
        );
        let card = status.card(152.0).unwrap();
        assert_eq!(card.heading, "目视追捕");
        assert!(card.fields.iter().any(|field| field.value == "南门"));
        assert!(!card.fields.iter().any(|field| field.value == "北桥"));

        status.apply(Report::standdown("追捕已结束"), 156.0, 157.0);
        status.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"pursuit","level":3}}
            ])),
            154.0,
            159.0,
        );
        assert_eq!(status.card(160.0).unwrap().heading, "追捕已结束");
        // 结束通告也一样留着，直到下一条情报改写它。
        assert_eq!(status.card(161.0).unwrap().heading, "追捕已结束");
    }

    #[test]
    fn a_wanted_pursuit_keeps_the_card_and_so_does_a_heat_report() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"pursuit","level":4}},
                {"target":"location","values":{"place":"旧码头"}}
            ])),
            100.0,
            101.0,
        );
        // 星级还在：早就超过 idle 与事实保留窗，卡片也留着。
        assert_eq!(status.card(130.0).unwrap().heading, "目视追捕");
        // 上游 2.2.6.1：连续 120 秒没有有效更新（最后一次更新在 101 秒），整轮
        // 警情在静默里被清空，卡片跟着走。
        assert!(status.card(400.0).is_none());
        // 星级撤掉（降级为 heat）之后卡片仍然留着：它显示的是最后一版情报，
        // 而不是「这份情报还有效吗」。
        status.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"heat"}}
            ])),
            401.0,
            402.0,
        );
        assert!(status.card(403.0).is_some());
        assert!(status.card(440.0).is_some());
    }

    #[test]
    fn information_without_a_confirmed_pursuit_stays_on_screen() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"reported"}},
                {"target":"location","values":{"place":"北桥"}}
            ])),
            10.0,
            10.5,
        );
        assert!(status.card(15.0).is_some());
        // 没有确认追捕的情报也一样：留着，等下一条改写。
        assert!(status.card(28.0).is_some());
    }

    #[test]
    fn displays_distinct_suspects_clothing_threat_location_tracker_and_support() {
        let mut status = Status::default();
        status.apply(reviewed(json!([
            {"target":"wantedPhase","values":{"state":"pursuit","level":3}},
            {"target":"visual","values":{"state":"lost"}},
            {"target":"search","values":{"state":"active"}},
            {"target":"suspects","values":{"state":"split","count":2,"groups":["北路","南路"]}},
            {"target":"appearance","values":{"subjectId":"first","identityConfirmed":true,"name":"甲","attributes":{"hair":{"description":"短发"}}}},
            {"target":"clothing","values":{"subjectId":"first","parts":{"headgear":{"type":"帽子","colorLabel":"灰色"},"top":"夹克"}}},
            {"target":"clothing","values":{"subjectId":"second","parts":{"bottom":"长裤"}}},
            {"target":"threat","values":{"subjectId":"second","certainty":"confirmed","armed":true}},
            {"target":"location","values":{"place":"北桥","role":"last_seen"},"qualifiers":{"evidence_source":"witness","certainty":"possible"}},
            {"target":"location","values":{"place":"西门","role":"police_search_area"},"qualifiers":{"evidence_source":"officer"}},
            {"target":"tracker","values":{"state":"lost","active":false,"trackedObject":"vehicle"}},
            {"target":"deployment","values":{"unit":"空中单位","stage":"returning"}},
            {"target":"deployment","values":{"unit":"特警","stage":"withdrawn"}}
        ])), 10.0, 10.3);
        let card = status.card(16.0).unwrap();
        assert_eq!(card.heading, "失去目视 · 正在搜寻");
        assert_eq!(card.heading_age, Some(5));
        assert!(!card.fields.iter().any(|field| {
            matches!(
                field.kind,
                CardFieldKind::Visual | CardFieldKind::Search | CardFieldKind::Phase
            )
        }));
        for (kind, text) in [
            (CardFieldKind::Suspects, "嫌犯已分散 · 2 人 · 北路、南路"),
            (CardFieldKind::Appearance, "身份已确认 · 甲"),
            (CardFieldKind::Appearance, "短发"),
            (CardFieldKind::Clothing, "头饰 · 灰色 · 帽子"),
            (CardFieldKind::Clothing, "下装 · 长裤"),
            (CardFieldKind::Threat, "确认持械"),
            (CardFieldKind::Location, "疑似地点：北桥（目击者）"),
            (CardFieldKind::PoliceLocation, "警方搜寻范围：西门（警员）"),
            (CardFieldKind::Tracker, "载具 · 追踪器信号丢失"),
            (CardFieldKind::Support, "空中单位返航中"),
            (CardFieldKind::Support, "特警已撤离"),
        ] {
            assert!(
                card.fields
                    .iter()
                    .any(|field| field.kind == kind && field.value == text),
                "{text}"
            );
        }
        let sections = card.sections();
        // 嫌犯姓名折进行首，人物 section 本身不再有标题。部署行在上游卡片里
        // 排在人物之后（`PoliceChannelOverlay.qml` 的 `appearanceBlock` 之下），
        // 所以「警方部署」在全卡最后一段。
        assert_eq!(
            sections
                .iter()
                .map(|section| section.label)
                .collect::<Vec<_>>(),
            ["", "", "", "", ""]
        );
        assert_eq!(sections[2].lines[0].text, "嫌犯 A");
        assert_eq!(sections[3].lines[0].text, "嫌犯 B");
        assert!(sections[2]
            .lines
            .iter()
            .any(|line| line.text.contains("短发")));
        assert!(!sections[2]
            .lines
            .iter()
            .any(|line| line.text.contains("持械")));
        assert!(sections[3]
            .lines
            .iter()
            .any(|line| line.text.contains("持械")));
    }

    #[test]
    fn the_card_carries_the_wanted_tone_and_a_lost_sight() {
        // 渲染端靠这两个字段决定边框颜色与呼吸：星级越高越红，跟丢目标时呼吸。
        // 它们不进 `same_facts`，所以星级变化不会把分页重置。
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"pursuit","level":2}},
                {"target":"visual","values":{"state":"lost","observerId":"ground_1"}},
                {"target":"location","values":{"role":"last_seen","place":"旧码头"}}
            ])),
            10.0,
            10.0,
        );
        status.set_wanted_stars(Some(3));
        let card = status.card(12.0).unwrap();
        assert_eq!(card.stars, Some(3));
        assert!(card.lost);
        // 再看到目标：新的一条 `visual` 覆盖同一条事实，越界呼吸随之停。
        status.apply(
            reviewed(json!([
                {"target":"visual","values":{"state":"visual","observerId":"ground_1"}}
            ])),
            13.0,
            13.0,
        );
        let card = status.card(14.0).unwrap();
        assert!(!card.lost);
        // 星级归零就不再上色（边框回到面板本色）。
        status.set_wanted_stars(Some(0));
        assert_eq!(status.card(14.0).unwrap().stars, None);
    }


    /// 有 ViceHook 的星级时：只要星级还在，静态/动态卡都不按 120 秒静默清空；
    /// 消星清场后卡片立刻消失；没有星级读数时照旧按静默清空。
    #[test]
    fn stars_keep_the_card_open_until_they_clear() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"pursuit","level":2}},
                {"target":"appearance","values":{"subjectId":"first","attribute":"age","description":"30多岁"}}
            ])),
            10.0,
            10.0,
        );
        status.set_wanted_stars(Some(2));
        let card = status.display_card(200.0).expect("stars keep the card");
        assert!(
            snapshot(&card).contains("30多岁"),
            "{}",
            snapshot(&card)
        );
        let cleared = status.display_card(200.5).expect("still there");
        assert!(snapshot(&cleared).contains("30多岁"));
        // 消星：Stream 的边沿清场会调用 clear_pursuit，再写入 0 星。
        status.clear_pursuit();
        status.set_wanted_stars(Some(0));
        assert!(status.display_card(201.0).is_none());
        // 没有星级时照旧：整轮 120 秒静默清空。
        let mut idle = Status::default();
        idle.apply(
            reviewed(json!([{"target":"location","values":{"place":"南门"}}])),
            10.0,
            10.0,
        );
        assert!(idle.display_card(100.0).is_some());
        assert!(idle.display_card(131.0).is_none());
    }

    /// 有星级时连硬寿命（位置 120s / 载具 180s）也暂停移除：卡片保留
    /// 「最后已知」信息直到消星，而不是所有行过期后变成空卡。
    #[test]
    fn stars_keep_facts_from_being_pruned_so_the_card_stays() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"pursuit","level":2}},
                {"target":"location","values":{"role":"last_seen","place":"旧码头"}},
                {"target":"mobility","values":{"mode":"car","model":"经典跑车","colorLabel":"红色"}}
            ])),
            10.0,
            10.0,
        );
        status.set_wanted_stars(Some(2));
        let card = status.display_card(200.0).expect("card stays");
        let text = snapshot(&card);
        assert!(text.contains("旧码头"), "{text}");
        assert!(text.contains("跑车"), "{text}");
        // 消星清场（Stream 的边沿会调 clear_pursuit 再写 0 星）后卡片消失。
        status.clear_pursuit();
        status.set_wanted_stars(Some(0));
        assert!(status.display_card(201.0).is_none());
        // 没有星级时位置/载具照旧按硬寿命移除（120s / 180s）。
        let mut normal = Status::default();
        normal.apply(
            reviewed(json!([{"target":"location","values":{"role":"last_seen","place":"南门"}}])),
            10.0,
            10.0,
        );
        assert!(normal.display_card(140.0).is_none());
    }

    #[test]
    fn clearing_the_pursuit_empties_the_card() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"pursuit","level":2}},
                {"target":"location","values":{"role":"last_seen","place":"旧码头"}}
            ])),
            10.0,
            10.0,
        );
        status.set_wanted_stars(Some(2));
        assert!(status.card(12.0).is_some());
        assert!(status.upstream_status(12.0).is_some());
        // 消星：静态卡与动态卡的来源都清空。
        status.clear_pursuit();
        status.set_wanted_stars(Some(0));
        assert!(status.card(12.0).is_none());
        assert!(status.upstream_status(12.0).is_none());
        // 下一轮追捕的新播报可以正常再开一张卡（去重窗口和边界已清）。
        status.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"pursuit","level":1}},
                {"target":"location","values":{"role":"last_seen","place":"北岸"}}
            ])),
            20.0,
            20.0,
        );
        let card = status.card(20.5).expect("新一轮警情可以重新开卡");
        assert!(!card.fields.is_empty());
    }

    #[test]
    fn a_card_of_nothing_but_reported_facts_gets_the_dashed_frame() {
        // 整卡都是「转述/未确认」时边框画虚线；混进一条直接观察的事实就不再是
        // 全是转述，边框回到实线。
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"location","values":{"role":"last_seen","place":"旧码头","actionPhase":"reported"}}
            ])),
            10.0,
            10.0,
        );
        assert!(status.card(11.0).unwrap().reported);
        status.apply(
            reviewed(json!([
                {"target":"appearance","values":{"description":"戴眼镜","subjectId":"first"}}
            ])),
            12.0,
            12.0,
        );
        assert!(!status.card(13.0).unwrap().reported);
    }

    /// 方案 V2 §7 / D14：片段身份取「区段 + 槽位」，同一句话在不同角色下
    /// 不是同一个片段；而同一事实只变年龄时身份不变。
    #[test]
    fn two_lines_with_the_same_text_keep_separate_identities() {
        let make = |age: u32| Card {
            heading: "警情动态".into(),
            heading_age: Some(age),
            fields: vec![
                CardField {
                    stale: false,
                    slot: "travel_direction".into(),
                    kind: CardFieldKind::Location,
                    value: "向北".into(),
                    age: Some(age),
                    subject: None,
                    observed_at_us: 1_000_000,
                    reported: false,
                    muted: false,
                },
                CardField {
                    stale: false,
                    slot: "known".into(),
                    kind: CardFieldKind::Location,
                    value: "向北".into(),
                    age: Some(age),
                    subject: None,
                    observed_at_us: 1_000_000,
                    reported: false,
                    muted: false,
                },
            ],
            stars: None,
            lost: false,
            reported: false,
        };
        let revisions = |card: &Card| {
            card.sections()
                .into_iter()
                .flat_map(|section| section.lines)
                .map(|line| line.revision())
                .collect::<Vec<_>>()
        };
        let early = revisions(&make(3));
        let late = revisions(&make(30));
        assert_eq!(early, late, "age must not change a fragment identity");
        assert_ne!(
            early[0], early[1],
            "same text in two roles is two fragments"
        );
    }

    #[test]
    fn only_the_deployment_section_is_drawn_as_chips() {
        // 上游把在场单位画成一排带阶段色的小方块（`GtaSub.cs:4720` 起），
        // 其余段落仍是「标签 + 文字行」。这一段标记让渲染端知道换画法。
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"pursuit","level":2}},
                {"target":"location","values":{"role":"last_seen","place":"旧码头"}},
                {"target":"deployment","values":{"unit":"特警","stage":"on_scene"}},
                {"target":"deployment","values":{"unit":"空中单位","stage":"en_route"}}
            ])),
            10.0,
            10.0,
        );
        let card = status.card(12.0).unwrap();
        let sections = card.sections();
        // 纯文字卡：任何段都不再画 chip 小方块。
        let deployment = sections.last().expect("部署段应该存在");
        // 方案 V2 §6.7 / D06：不同单位、不同阶段各自一行，只合并同阶段同来源同时间桶。
        let lines = deployment
            .lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>();
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(
            lines.iter().any(|line| line.contains("已到场")),
            "{lines:?}"
        );
        assert!(lines.iter().any(|line| line.contains("在途")), "{lines:?}");
    }

    /// 需求 §7.6：未确认信息用 #BFC4CC 单独着色，逐字段生效，不影响已确认字段。
    #[test]
    fn unconfirmed_facts_are_marked_muted() {
        let field = |kind: CardFieldKind, value: &str, muted: bool| CardField {
            stale: false,
            slot: String::new(),
            kind,
            value: value.into(),
            age: Some(1),
            subject: None,
            observed_at_us: 0,
            reported: false,
            muted,
        };
        let card = Card {
            heading: "警情动态".into(),
            heading_age: Some(1),
            stars: None,
            lost: false,
            reported: false,
            fields: vec![
                field(CardFieldKind::Appearance, "高个子 · 男性", true),
                field(CardFieldKind::Threat, "确认持械", false),
            ],
        };
        let lines = card
            .sections()
            .into_iter()
            .flat_map(|section| section.lines.into_iter())
            .collect::<Vec<_>>();
        let appearance = lines
            .iter()
            .find(|line| line.text.starts_with("未归属："))
            .expect("归属不明的外貌行");
        // 「未归属：」本身用正文色，后面的未确认片段才上未确认色。
        assert_eq!(appearance.spans[0].text, "未归属：");
        assert!(!appearance.spans[0].muted);
        assert!(appearance.spans[1].muted, "未确认的外貌片段应当标记 muted");
        // 已确认的威胁不受影响。
        let threat = lines
            .iter()
            .find(|line| line.text.contains("确认持械"))
            .expect("威胁行");
        assert!(threat.spans.iter().all(|span| !span.muted));
    }

    #[test]
    fn composer_follows_the_requirement_six_composition_rules() {
        let field = |kind: CardFieldKind, value: &str, subject: Option<&str>| CardField {
            stale: false,
            slot: String::new(),
            kind,
            value: value.into(),
            age: Some(1),
            subject: subject.map(|label| CardSubject {
                id: label.into(),
                label: label.into(),
            }),
            observed_at_us: 0,
            reported: false,
            muted: false,
        };
        let flat = |card: &Card| {
            card.sections()
                .into_iter()
                .flat_map(|section| section.lines.into_iter().map(|line| line.text))
                .collect::<Vec<_>>()
        };

        // §6.2 体貌 + 性别读成「高个子男性，短发」；§6.3 无主体归属时显式标「未归属」；
        // §6.1 tracker 归到警方行动区，不再混进现场情报。
        let card = Card {
            heading: "警情动态".into(),
            heading_age: Some(1),
            stars: None,
            lost: false,
            reported: false,
            fields: vec![
                field(CardFieldKind::Appearance, "高个子 · 男性 · 短发", None),
                field(CardFieldKind::Tracker, "追踪器信号正常", None),
            ],
        };
        assert_eq!(flat(&card), ["追踪器信号正常", "未归属：高个子男性，短发"]);

        // §6.3 双人时才出现「嫌犯 A / B」行；单人不出姓名占位。
        let two = Card {
            heading: "警情动态".into(),
            heading_age: Some(1),
            stars: None,
            lost: false,
            reported: false,
            fields: vec![
                field(CardFieldKind::Appearance, "男性 · 短发", Some("嫌犯 A")),
                field(
                    CardFieldKind::Clothing,
                    "上装 · 黑色 · 夹克",
                    Some("嫌犯 A"),
                ),
                field(CardFieldKind::Appearance, "女性 · 长发", Some("嫌犯 B")),
            ],
        };
        assert_eq!(
            flat(&two),
            ["嫌犯 A", "男性，短发", "黑色夹克", "嫌犯 B", "女性，长发"]
        );
        let one = Card {
            heading: "警情动态".into(),
            heading_age: Some(1),
            stars: None,
            lost: false,
            reported: false,
            fields: vec![field(
                CardFieldKind::Appearance,
                "男性 · 短发",
                Some("嫌犯"),
            )],
        };
        assert_eq!(flat(&one), ["男性，短发"]);
    }

    #[test]
    fn the_card_reads_in_the_order_the_upstream_overlay_draws_it() {
        let field = |kind: CardFieldKind, value: &str| CardField {
            stale: false,
            slot: String::new(),
            kind,
            value: value.into(),
            age: Some(1),
            subject: None,
            observed_at_us: 0,
            reported: false,
            muted: false,
        };
        // 故意打乱送入顺序：上游 `PoliceChannelOverlay.qml` 画的是
        // header（目视/搜索/action）→ mobility → location → appearance 区
        // （身份与威胁的 chip 长在它的表头）→ 部署行，所以卡面必须按这个
        // 顺序读，而不是按事实到达的先后。
        let card = Card {
            heading: "警情动态".into(),
            heading_age: Some(1),
            stars: None,
            lost: false,
            reported: false,
            fields: vec![
                field(CardFieldKind::Support, "特警在途"),
                field(CardFieldKind::Appearance, "短发"),
                field(CardFieldKind::Suspects, "嫌犯已分散 · 2 人"),
                field(CardFieldKind::Location, "疑似地点 · 北桥"),
                field(CardFieldKind::Phase, "失去目视"),
                field(CardFieldKind::Event, "军方支援已到场"),
            ],
        };
        let labels: Vec<_> = card
            .sections()
            .iter()
            .map(|section| section.label)
            .collect();
        // 结构化组合层不再画区段名称：四个区段各自以事实短语开头。
        assert_eq!(labels, ["", "", "", ""]);
    }

    #[test]
    fn keeps_sightings_together_and_police_locations_separate() {
        let mut status = Status::default();
        status.apply(reviewed(json!([
            {"target":"location","values":{"role":"last_seen","place":"旧码头"},"qualifiers":{"evidence_source":"witness"}},
            {"target":"mobility","values":{"colorLabel":"蓝色","model":"轿车"}},
            {"target":"location","values":{"role":"police_search_area","place":"港区"}},
            {"target":"location","values":{"role":"police_road_closure","place":"西桥"}},
            {"target":"deployment","values":{"unit":"空中单位","stage":"en_route"}},
            {"target":"appearance","values":{"subjectId":"first","age":"约 30 岁","height":"高个子"}},
            {"target":"clothing","values":{"subjectId":"first","parts":{"top":{"type":"夹克","colorLabel":"灰色"}}}},
            {"target":"appearance","values":{"subjectId":"second","description":"戴眼镜"}},
        ])), 10.0, 10.0);
        status.apply(
            reviewed(json!([
                {"target":"location","values":{"role":"possible_location","place":"东站"}},
                {"target":"deployment","values":{"unit":"特警","stage":"on_scene"}},
                {"target":"clothing","values":{"subjectId":"second","parts":{"bottom":"长裤"}}}
            ])),
            11.0,
            11.0,
        );

        let card = status.card(13.0).unwrap();
        let sections = card.sections();
        let values = |section: &CardSection<'_>| {
            section
                .lines
                .iter()
                .map(|line| line.text.clone())
                .collect::<Vec<_>>()
        };
        // 位置与载具跨报告时不合并（需求 §6.4）；颜色段单独成段供渲染端标红，拼起来等于整行文字。
        assert_eq!(values(&sections[0]), ["疑似地点：东站", "驾驶蓝色轿车"]);
        let spans = &sections[0].lines[1].spans;
        assert_eq!(
            spans
                .iter()
                .map(|span| span.text.as_str())
                .collect::<String>(),
            "驾驶蓝色轿车"
        );
        assert!(spans.len() >= 2);
        assert!(spans[1].alert && spans[1].text == "蓝色");
        assert!(!spans[0].alert && !spans[2].alert);
        // 多人时每人一段：姓名一行，外貌与衣着各自成句。
        assert_eq!(
            values(&sections[1]),
            ["嫌犯 A", "约 30 岁，高个子", "灰色夹克"]
        );
        assert_eq!(values(&sections[2]), ["嫌犯 B", "戴眼镜", "长裤"]);
        // 部署在最后一段；同一通报的部署点连成一行（地点可合并），
        // 支援单位按单位与阶段各自成行（方案 V2 §6.7 / D06）。
        assert_eq!(
            values(&sections[3]),
            [
                "警方搜寻范围：港区 / 封路地点：西桥",
                "特警已到场",
                "空中单位在途",
            ]
        );
    }

    #[test]
    fn a_direct_visual_no_longer_hides_the_known_place_and_an_on_scene_unit_stays() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"location","values":{"role":"last_seen","place":"旧码头"}},
                {"target":"visual","values":{"state":"visual","observerId":"air_1"}},
                {"target":"deployment","values":{"unit":"特警","stage":"on_scene"}}
            ])),
            10.0,
            10.0,
        );
        status.apply(
            reviewed(json!([
                {"target":"deployment","values":{"unit":"特警","stage":"requested"}}
            ])),
            12.0,
            12.0,
        );
        let card = status.card(13.0).unwrap();
        let text = card
            .sections()
            .into_iter()
            .flat_map(|section| section.lines)
            .map(|line| line.text)
            .collect::<Vec<_>>();
        assert!(text.iter().any(|line| line.contains("已到场")));
        // 方案 V2 §6.4 / D09：看见目标不等于「警察掌握的地点作废」——地点按角色保留。
        assert!(text
            .iter()
            .any(|line| line.contains("最后目击位置：旧码头")));
        assert!(text.iter().all(|line| !line.contains("请求支援")));
    }

    #[test]
    fn one_known_person_takes_unassigned_looks_into_one_line() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"appearance","values":{"subjectId":"unattributed","attributes":{"build":{"description":"高个子"}}}},
                {"target":"clothing","values":{"subjectId":"unattributed","parts":{"top":"白衬衫"}}},
                {"target":"appearance","values":{"subjectId":"first","identityConfirmed":true,"name":"杰森"}}
            ])),
            10.0,
            10.0,
        );
        status.apply(
            reviewed(json!([
                {"target":"clothing","values":{"subjectId":"unattributed","parts":{"headgear":{"type":"黑帽"}}}}
            ])),
            12.0,
            12.0,
        );
        let card = status.card(20.0).unwrap();
        let sections = card.sections();
        assert!(sections.iter().all(|section| section.label != "未归属特征"));
        let person = sections
            .iter()
            .find(|section| section.lines.iter().any(|line| line.text.contains("杰森")))
            .expect("the named person line");
        // 单人不再画「嫌犯 A」表头；外貌与衣着各自成句，但都归到这个人。
        let joined = person
            .lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join(" | ");
        assert!(joined.contains("杰森"));
        assert!(joined.contains("身份已确认"));
        assert!(joined.contains("高个子"));
        assert!(joined.contains("白衬衫"));
        assert!(joined.contains("黑帽"));
        assert!(person.lines.iter().all(|line| line.text != "嫌犯 A"));
    }

    #[test]
    fn removing_one_garment_leaves_the_others_on_the_card() {
        // Upstream clears the parts a retraction names, one at a time: a
        // suspect who took off a jacket is still wearing the hat and trousers.
        // A retraction the card cannot read as one part must not take the rest.
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"clothing","values":{"subjectId":"first","parts":{
                    "headgear":{"type":"黑帽","typeKey":"cap"},
                    "top":{"type":"夹克","typeKey":"jacket"},
                    "bottom":{"type":"牛仔裤","typeKey":"jeans"}}}}
            ])),
            10.0,
            10.0,
        );
        status.apply(
            reviewed(json!([
                {"target":"clothing","operation":"clear","values":{"subjectId":"first","parts":["top"]}}
            ])),
            12.0,
            12.0,
        );
        let card = status.card(13.0).unwrap();
        let text: Vec<_> = card
            .fields
            .iter()
            .filter(|field| field.kind == CardFieldKind::Clothing)
            .map(|field| field.value.as_str())
            .collect();
        assert!(text.iter().any(|line| line.contains("黑帽")), "{text:?}");
        assert!(text.iter().any(|line| line.contains("牛仔裤")), "{text:?}");
        assert!(!text.iter().any(|line| line.contains("夹克")), "{text:?}");
    }

    #[test]
    fn an_unconfirmed_notice_says_so_before_its_label() {
        // Upstream prefixes an unconfirmed notice with "疑似" unless the label
        // already hedges. Without it an unconfirmed report reads as fact.
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"majorEvent","values":{"kind":"radio_report","label":"有人持械"},
                 "qualifiers":{"certainty":"possible"}}
            ])),
            10.0,
            10.0,
        );
        let alert = status
            .card(11.0)
            .unwrap()
            .fields
            .into_iter()
            .find(|field| field.kind == CardFieldKind::Event)
            .expect("the notice");
        assert_eq!(alert.value, "疑似有人持械");

        // A label that already hedges is not hedged twice.
        let mut hedged = Status::default();
        hedged.apply(
            reviewed(json!([
                {"target":"majorEvent","values":{"kind":"radio_report","label":"疑似有人持械"},
                 "qualifiers":{"certainty":"possible"}}
            ])),
            10.0,
            10.0,
        );
        let alert = hedged
            .card(11.0)
            .unwrap()
            .fields
            .into_iter()
            .find(|field| field.kind == CardFieldKind::Event)
            .expect("the notice");
        assert_eq!(alert.value, "疑似有人持械");
    }

    #[test]
    fn a_unit_notice_does_not_bury_an_officer_down_alert() {
        // Upstream refuses to let a single-unit notice replace an
        // officer-down alert raised within the last 6.5 seconds: a disabled
        // helicopter is not more urgent than an officer on the ground.
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"majorEvent","values":{"kind":"officer_down"}}
            ])),
            10.0,
            10.0,
        );
        status.apply(
            reviewed(json!([
                {"target":"majorEvent","values":{"kind":"unit_report","label":"单个空中单位暂不可用"}}
            ])),
            13.0,
            13.0,
        );
        let card = status.card(14.0).unwrap();
        let alert = card
            .fields
            .iter()
            .find(|field| field.kind == CardFieldKind::Event)
            .expect("the alert");
        assert_eq!(alert.value, "警员倒地");

        // After the window the notice may take its place.
        status.apply(
            reviewed(json!([
                {"target":"majorEvent","values":{"kind":"unit_report","label":"单个空中单位暂不可用"}}
            ])),
            18.0,
            18.0,
        );
        let card = status.card(19.0).unwrap();
        let alert = card
            .fields
            .iter()
            .find(|field| field.kind == CardFieldKind::Event)
            .expect("the alert");
        assert_eq!(alert.value, "单个空中单位暂不可用");
    }

    #[test]
    fn a_possible_vehicle_says_it_is_only_possible() {
        // The same hedge applies to the vehicle row: a witness who thinks the
        // car was a coupe has not confirmed it.
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"mobility","values":{"mode":"car","model":"轿跑"},
                 "qualifiers":{"certainty":"possible"}}
            ])),
            10.0,
            10.0,
        );
        let row = status
            .card(11.0)
            .unwrap()
            .fields
            .into_iter()
            .find(|field| field.kind == CardFieldKind::Mobility)
            .expect("the vehicle row");
        assert!(row.value.contains("可能"), "{}", row.value);
        assert!(row.value.contains("轿跑"), "{}", row.value);
    }

    #[test]
    fn a_stream_gap_forgets_the_card_but_keeps_the_settings() {
        // A gap means the audio after it cannot be attributed to what was on
        // screen, so the facts go. The idle timeout and the wanted level are
        // settings, not intelligence, and survive.
        let mut status = Status::default();
        status.set_idle_seconds(40);
        status.apply(
            reviewed(json!([
                {"target":"location","values":{"role":"last_seen","place":"旧码头"}},
                {"target":"mobility","values":{"mode":"car","model":"轿跑"}}
            ])),
            10.0,
            10.0,
        );
        assert!(status.card(11.0).is_some(), "the card is up before the gap");
        status.forget();
        assert!(
            status.card(11.0).is_none(),
            "the card is gone after the gap"
        );
        // A later report starts a fresh card, and the idle setting still holds.
        status.apply(
            reviewed(json!([{"target":"location","values":{"role":"last_seen","place":"东站"}}])),
            12.0,
            12.0,
        );
        let card = status.card(13.0).unwrap();
        let places: Vec<_> = card
            .fields
            .iter()
            .map(|field| field.value.as_str())
            .collect();
        assert!(
            places.iter().any(|place| place.contains("东站")),
            "{places:?}"
        );
        assert!(
            !places.iter().any(|place| place.contains("旧码头")),
            "{places:?}"
        );
        assert!(
            !places.iter().any(|place| place.contains("轿跑")),
            "{places:?}"
        );
        // The idle timeout is a setting, not intelligence: it must survive.
        assert_eq!(status.idle_seconds, Some(40), "idle setting kept");
    }

    #[test]
    fn an_unverified_event_does_not_confirm_a_named_identity() {
        // The rule title names the person, but only a verified document may say
        // the identity is confirmed. A suspect-down check already requires the
        // same status, and an unverified record must not put a badge on the card
        // that the record itself cannot back.
        let document = json!({
            "category":"dispatch_central",
            "metadata_status":"unverified",
            "confirmed":{
                "utterance_en":"Suspect known.",
                "grammar_expansions":[
                    {"native_rule_name":"dispatch: suspect known - jason duval"}
                ]
            },
            "ui_annotation":{
                "schema_version":2,
                "review_status":"accepted",
                "review_policy":"single_agent",
                "reviewers":["reviewer"],
                "ui_relevance":"update",
                "effects":[],
                "contextual_effects":[
                    {"target":"appearance","values":{
                        "subjectId":"jason_duval","identityConfirmed":true,"name":"杰森"
                    },"qualifiers":{"time_scope":"current","certainty":"asserted"}}
                ]
            }
        });
        let mut status = Status::default();
        status.apply(report_of(&document), 10.0, 10.0);
        let values: Vec<_> = status
            .card(11.0)
            .map(|card| card.fields.into_iter().map(|field| field.value).collect())
            .unwrap_or_default();
        assert!(
            !values.iter().any(|value| value.contains("身份已确认")),
            "{values:?}"
        );
    }

    #[test]
    fn a_search_ordered_after_the_sighting_is_still_shown() {
        // Only what the sighting superseded goes away. A search ordered after
        // it is a new action and belongs on the card.
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"visual_lost"}},
                {"target":"search","values":{"state":"active"}}
            ])),
            10.0,
            10.0,
        );
        status.apply(
            reviewed(json!([
                {"target":"visual","values":{"state":"visual","observerId":"air_1"}}
            ])),
            14.0,
            14.0,
        );
        status.apply(
            reviewed(json!([{"target":"search","values":{"state":"active"}}])),
            16.0,
            16.0,
        );
        let card = status.card(17.0).unwrap();
        let rows: Vec<_> = card
            .fields
            .iter()
            .map(|field| field.value.as_str())
            .collect();
        assert!(rows.iter().any(|row| row.contains("搜寻")), "{rows:?}");
        assert!(!rows.iter().any(|row| row.contains("跟丢")), "{rows:?}");
    }

    #[test]
    fn a_fresh_sighting_clears_the_loss_and_search_rows() {
        // A confirmed sighting means the search is over: the card cannot say
        // "发现目标" in the heading and "跟丢目标" and "正在搜寻" underneath.
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"visual_lost"}},
                {"target":"search","values":{"state":"active"}}
            ])),
            10.0,
            10.0,
        );
        status.apply(
            reviewed(json!([
                {"target":"visual","values":{"state":"visual","observerId":"air_1"}}
            ])),
            14.0,
            14.0,
        );
        let card = status.card(15.0).unwrap();
        assert_eq!(card.heading, "警方发现目标");
        let rows: Vec<_> = card
            .fields
            .iter()
            .map(|field| field.value.as_str())
            .collect();
        assert!(!rows.iter().any(|row| row.contains("跟丢")), "{rows:?}");
        assert!(!rows.iter().any(|row| row.contains("搜寻")), "{rows:?}");
    }

    #[test]
    fn a_possible_description_says_it_is_only_possible() {
        // Upstream marks a fact whose certainty is only possible in the text
        // itself, so a guess never reads as an observation. The location row
        // already says 疑似; a description and a garment must say so too.
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"appearance","values":{"subjectId":"first","description":"短发"},
                 "qualifiers":{"certainty":"possible"}},
                {"target":"clothing","values":{"subjectId":"first","parts":{"top":{"type":"夹克","typeKey":"jacket"}}},
                 "qualifiers":{"certainty":"possible"}}
            ])),
            10.0,
            10.0,
        );
        let card = status.card(11.0).expect("the card");
        let text: Vec<_> = card
            .fields
            .iter()
            .map(|field| field.value.as_str())
            .collect();
        assert!(
            text.iter()
                .any(|line| line.contains("短发") && line.contains("可能")),
            "{text:?}"
        );
        assert!(
            text.iter()
                .any(|line| line.contains("夹克") && line.contains("可能")),
            "{text:?}"
        );
    }

    #[test]
    fn a_current_sighting_at_the_same_place_still_refreshes_it() {
        // The reminder rule above applies to a historical repeat only. Seeing
        // the suspect at the same place again is new information and its own
        // clock must move.
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"location","values":{"role":"last_seen","place":"旧码头"},
                 "qualifiers":{"time_scope":"current"}}
            ])),
            10.0,
            10.0,
        );
        status.apply(
            reviewed(json!([
                {"target":"location","values":{"role":"last_seen","place":"旧码头"},
                 "qualifiers":{"time_scope":"current"}}
            ])),
            30.0,
            30.0,
        );
        let card = status.card(31.0).unwrap();
        let place = card
            .fields
            .iter()
            .find(|field| field.kind == CardFieldKind::Location)
            .expect("the place row");
        assert_eq!(place.age, Some(0), "{}", place.value);
    }

    #[test]
    fn a_historical_reminder_keeps_the_time_it_was_observed() {
        // Upstream keeps the observation time when a reminder repeats a place
        // that is already known: being reminded of a sighting does not make it
        // recent. Otherwise an old sighting looks fresh every time the
        // dispatcher repeats it.
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"location","values":{"role":"last_seen","place":"旧码头"},
                 "qualifiers":{"time_scope":"current"}}
            ])),
            10.0,
            10.0,
        );
        for reminder in [20.0, 30.0] {
            status.apply(
                reviewed(json!([
                    {"target":"location","values":{"role":"last_seen","place":"旧码头"},
                     "qualifiers":{"time_scope":"historical"}}
                ])),
                reminder,
                reminder,
            );
        }
        let card = status.card(31.0).unwrap();
        let place = card
            .fields
            .iter()
            .find(|field| field.kind == CardFieldKind::Location)
            .expect("the place row");
        // Twenty-one seconds since the sighting itself, not since the last
        // reminder; the age column rounds down to five-second steps.
        assert_eq!(place.age, Some(20), "{}", place.value);
    }

    #[test]
    fn a_stand_down_order_reads_as_leaving_not_arriving() {
        // Upstream: an outbound order shows "撤离中" for a ground unit and
        // "返航中" for air support. Rendering the stage alone would leave the
        // row saying "请求支援" for a unit that has been told to leave.
        for (unit, wanted) in [("特警", "撤离中"), ("空中单位", "返航中")] {
            let mut status = Status::default();
            status.apply(
                reviewed(json!([
                    {"target":"deployment","values":{
                        "unit":unit,"stage":"dispatched","direction":"outbound","action":"stand_down"}}
                ])),
                10.0,
                10.0,
            );
            let row = status
                .card(11.0)
                .unwrap()
                .fields
                .into_iter()
                .find(|field| field.kind == CardFieldKind::Support)
                .expect("the support row");
            assert!(row.value.contains(wanted), "{unit}: {}", row.value);
            assert!(!row.value.contains("已派遣"), "{unit}: {}", row.value);
        }
        // A unit that was only dispatched still reads as dispatched.
        let mut sent = Status::default();
        sent.apply(
            reviewed(json!([
                {"target":"deployment","values":{"unit":"特警","stage":"dispatched"}}
            ])),
            10.0,
            10.0,
        );
        let row = sent
            .card(11.0)
            .unwrap()
            .fields
            .into_iter()
            .find(|field| field.kind == CardFieldKind::Support)
            .expect("the support row");
        assert_eq!(row.value, "特警已派遣");
    }

    #[test]
    fn a_generic_vehicle_report_keeps_the_known_kind() {
        // Upstream: "the suspect is in a vehicle" must not turn a known
        // motorcycle, boat or bicycle into the vague word "vehicle". Only an
        // explicit replacement changes the kind.
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"mobility","values":{"mode":"motorcycle"}}
            ])),
            10.0,
            10.0,
        );
        assert_eq!(
            status.card(11.0).unwrap().fields[0].value,
            "摩托车",
            "the mode is shown when no model is known"
        );
        status.apply(
            reviewed(json!([
                {"target":"mobility","values":{"mode":"vehicle"}}
            ])),
            12.0,
            12.0,
        );
        let row = status
            .card(13.0)
            .unwrap()
            .fields
            .into_iter()
            .find(|field| field.kind == CardFieldKind::Mobility)
            .expect("the vehicle row");
        assert_eq!(row.value, "摩托车", "the vague word did not replace it");
    }

    #[test]
    fn a_named_special_vehicle_class_replaces_the_stored_model() {
        // 现场回放（2.36.0，audio_eafb8000_0491c51b）：先报了型号「绝品APOC」，
        // 随后一句「嫌犯开着一辆拖拉机」（元数据：mode=vehicle、载具类别=拖拉机）
        // ——卡片一直只显示绝品APOC，类别被旧型号挡住。上游 2.2.5 在移动方式
        // 变成笼统的 vehicle 时整条替换；这里按换车处理，卡片只显示拖拉机。
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"mobility","values":{
                    "actionPhase":"reported","source":"unknown","evidenceSource":"unknown",
                    "mode":"car","model":"绝品APOC","modelKey":"ubermacht apoc","era":"2000年代"
                }}
            ])),
            10.0,
            10.0,
        );
        let first = status
            .card(11.0)
            .unwrap()
            .fields
            .into_iter()
            .find(|field| field.kind == CardFieldKind::Mobility)
            .expect("the vehicle row");
        assert!(first.value.contains("绝品APOC"), "{}", first.value);

        status.apply(
            reviewed(json!([
                {"target":"mobility","values":{
                    "actionPhase":"reported","source":"unknown","evidenceSource":"unknown",
                    "mode":"vehicle","vehicleClass":"拖拉机","vehicleClassKey":"tractor"
                }}
            ])),
            20.0,
            20.0,
        );
        let row = status
            .card(21.0)
            .unwrap()
            .fields
            .into_iter()
            .find(|field| field.kind == CardFieldKind::Mobility)
            .expect("the vehicle row");
        assert_eq!(row.value, "拖拉机");
        let text = display_card_text(&status.display_card(21.0).unwrap());
        assert!(text.contains("通报载具：拖拉机"), "{text}");
        assert!(!text.contains("APOC"), "{text}");
        assert!(!text.contains("2000年代"), "{text}");

        // 只说「在车里」而没有类别时仍保留已知车型，不算换车。
        let mut vague = Status::default();
        vague.apply(
            reviewed(json!([
                {"target":"mobility","values":{
                    "actionPhase":"reported","source":"unknown","evidenceSource":"unknown",
                    "mode":"car","model":"绝品APOC","modelKey":"ubermacht apoc"
                }}
            ])),
            10.0,
            10.0,
        );
        vague.apply(
            reviewed(json!([
                {"target":"mobility","values":{
                    "actionPhase":"reported","source":"unknown","evidenceSource":"unknown",
                    "mode":"vehicle"
                }}
            ])),
            20.0,
            20.0,
        );
        let row = vague
            .card(21.0)
            .unwrap()
            .fields
            .into_iter()
            .find(|field| field.kind == CardFieldKind::Mobility)
            .expect("the vehicle row");
        assert!(row.value.contains("绝品APOC"), "{}", row.value);
    }

    #[test]
    fn a_possible_garment_does_not_replace_a_confirmed_one() {
        // Upstream drops a "possible" clothing part when the same part is
        // already asserted: the card would otherwise trade a confirmed jacket
        // for a guess at a coat.
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"clothing","values":{"subjectId":"first","parts":{"top":{"type":"夹克","typeKey":"jacket"}}},
                 "qualifiers":{"certainty":"asserted"}}
            ])),
            10.0,
            10.0,
        );
        status.apply(
            reviewed(json!([
                {"target":"clothing","values":{"subjectId":"first","parts":{"top":{"type":"外套","typeKey":"coat"}}},
                 "qualifiers":{"certainty":"possible"}}
            ])),
            12.0,
            12.0,
        );
        let tops: Vec<_> = status
            .card(13.0)
            .unwrap()
            .fields
            .into_iter()
            .filter(|field| field.kind == CardFieldKind::Clothing)
            .map(|field| field.value)
            .collect();
        assert!(tops.iter().any(|top| top.contains("夹克")), "{tops:?}");
        assert!(!tops.iter().any(|top| top.contains("外套")), "{tops:?}");
    }

    #[test]
    fn a_possible_place_does_not_replace_a_confirmed_one() {
        // Upstream refuses a "possible" location while the displayed one is
        // asserted: a maybe is not better information than what is known.
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"location","values":{"role":"last_seen","place":"旧码头"},
                 "qualifiers":{"certainty":"asserted","time_scope":"current"}}
            ])),
            10.0,
            10.0,
        );
        status.apply(
            reviewed(json!([
                {"target":"location","values":{"role":"possible_location","place":"东站"},
                 "qualifiers":{"certainty":"possible","time_scope":"current"}}
            ])),
            12.0,
            12.0,
        );
        let places: Vec<_> = status
            .card(13.0)
            .unwrap()
            .fields
            .into_iter()
            .filter(|field| field.kind == CardFieldKind::Location)
            .map(|field| field.value)
            .collect();
        // A lead is shown beside the known place, not instead of it.
        assert!(
            places.iter().any(|place| place.contains("旧码头")),
            "{places:?}"
        );
        assert!(
            places.iter().any(|place| place.contains("东站")),
            "{places:?}"
        );
    }

    #[test]
    fn a_place_name_is_compared_through_its_character_width() {
        // Upstream normalizes to NFKC before comparing two aliases, so a
        // full-width "１２号" and a half-width "12号" name the same place. Only
        // folding the case made them two different facts, and the aliases
        // voted each other out.
        let wide = Fact {
            target: "location".into(),
            operation: "set".into(),
            values: [
                ("place".to_string(), "１２号公路".to_string()),
                ("placeLabelEn".to_string(), "Route 12".to_string()),
            ]
            .into_iter()
            .collect(),
        };
        let narrow = Fact {
            values: [
                ("place".to_string(), "12号公路".to_string()),
                ("placeLabelEn".to_string(), "Route 12".to_string()),
            ]
            .into_iter()
            .collect(),
            ..wide.clone()
        };
        assert_eq!(fact_signature(&wide), fact_signature(&narrow));
    }

    #[test]
    fn a_retraction_leaves_the_rest_of_the_card_alone() {
        // Upstream keeps a retraction as a state change: it removes the fact it
        // names and leaves the card up with the others. Hiding the whole card
        // would take away a place and a vehicle that are still valid.
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"location","values":{"role":"last_seen","place":"旧码头"}},
                {"target":"mobility","values":{"mode":"car","model":"轿跑"}},
                {"target":"clothing","values":{"subjectId":"first","parts":{"top":{"type":"夹克","typeKey":"jacket"}}}}
            ])),
            10.0,
            10.0,
        );
        status.apply(
            reviewed(json!([
                {"target":"clothing","operation":"clear","values":{"scope":["clothing"]}}
            ])),
            12.0,
            12.0,
        );
        let card = status.card(13.0).expect("the card is still up");
        let kinds: Vec<_> = card.fields.iter().map(|field| field.kind).collect();
        assert!(!kinds.contains(&CardFieldKind::Clothing), "{kinds:?}");
        assert!(kinds.contains(&CardFieldKind::Location), "{kinds:?}");
        assert!(kinds.contains(&CardFieldKind::Mobility), "{kinds:?}");
    }

    #[test]
    fn upstream_clear_stamps_intelligence_update_and_keeps_wanted_style_time() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"visual","values":{"state":"visual"}},
                {"target":"appearance","values":{"subjectId":"jason_duval","name":"杰森","identityConfirmed":"true"}},
                {"target":"threat","values":{"label":"武装嫌犯","certainty":"confirmed"}}
            ])),
            10.0,
            10.0,
        );
        let snapshot = status.upstream_status(11.0).expect("snapshot");
        assert_eq!(snapshot.intelligence_update, None);
        assert_eq!(
            snapshot.wanted_style.as_ref().map(|style| style.updated_at),
            Some(10.0)
        );

        // 2.2.5.9 `_refresh_action`：同一状态的目视通报不改状态，但 action 时钟
        // 取 wantedStyle 与 visual 更新时间的最大值并同步回 wantedStyle。
        status.apply(
            reviewed(json!([{"target":"visual","values":{"state":"visual"}}])),
            20.0,
            20.0,
        );
        let snapshot = status.upstream_status(21.0).expect("snapshot");
        assert_eq!(
            snapshot.wanted_style.as_ref().map(|style| style.updated_at),
            Some(20.0)
        );
        assert_eq!(
            snapshot
                .action
                .as_ref()
                .map(|action| (action.state.as_str(), action.updated_at)),
            Some(("pursuit", 20.0))
        );

        // 没有清除到任何事实的 clear 不刷新 intelligenceUpdate。
        status.apply(
            reviewed(json!([{"target":"clear","operation":"clear","values":{"scope":["search"]}}])),
            22.0,
            22.0,
        );
        assert_eq!(
            status
                .upstream_status(23.0)
                .expect("snapshot")
                .intelligence_update,
            None
        );

        // 有效清除记录清除时刻，供上游 latestStatusUpdate 延长卡片寿命。
        status.apply(
            reviewed(json!([{"target":"clear","operation":"clear","values":{"scope":["threat"]}}])),
            25.0,
            25.0,
        );
        let snapshot = status.upstream_status(26.0).expect("snapshot");
        assert_eq!(snapshot.intelligence_update, Some(25.0));
    }

    #[test]
    fn partial_clear_keeps_upstream_wanted_style_until_whole_clear() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([{"target":"visual","values":{"state":"lost"}}])),
            10.0,
            10.0,
        );
        status.apply(
            reviewed(json!([{
                "target":"appearance",
                "values":{"subjectId":"jason_duval","name":"杰森","identityConfirmed":"true"}
            }])),
            12.0,
            12.0,
        );
        let snapshot = status.upstream_status(13.0).expect("snapshot");
        let style = snapshot.wanted_style.expect("style");
        assert_eq!(
            (style.state.as_str(), style.updated_at),
            ("visual_lost", 10.0)
        );

        // 部分清除只去掉 visual；上游不清 wantedStyle，仍沿用原样式与时间。
        status.apply(
            reviewed(json!([{"target":"clear","operation":"clear","values":{"scope":["visual"]}}])),
            20.0,
            20.0,
        );
        let snapshot = status.upstream_status(21.0).expect("snapshot");
        let style = snapshot.wanted_style.expect("retained style");
        assert_eq!(
            (style.state.as_str(), style.updated_at),
            ("visual_lost", 10.0)
        );
        assert_eq!(snapshot.intelligence_update, Some(20.0));

        // 全体清除会把 wantedStyle 一起清掉（上游 status.clear()）。
        status.apply(
            reviewed(json!([{"target":"clear","operation":"clear","values":{"scope":["all"]}}])),
            30.0,
            30.0,
        );
        let snapshot = status.upstream_status(31.0).expect("clear stamp");
        assert!(snapshot.wanted_style.is_none());
        assert_eq!(snapshot.intelligence_update, Some(30.0));
    }

    #[test]
    fn a_robbery_in_progress_is_a_response_not_a_report() {
        // Upstream gives this rule the "responding" phase: officers are on
        // their way to a crime that is still happening. HearClear has the
        // same phase word but nothing wrote it, so the card said the generic
        // "收到报警" instead of saying units are responding.
        //
        // Upstream's other half of this pair, an alarm call, becomes a lost
        // sighting there. That is not copied: nobody has seen the suspect yet,
        // so "失去目视" would claim a loss that never happened.
        let document = json!({
            "category":"dispatch_central",
            "metadata_status":"verified_event",
            "confirmed":{
                "utterance_en":"Robbery in progress.",
                "grammar_expansions":[
                    {"native_rule_name":"dispatch: response to arrival robbery in progress"}
                ]
            }
        });
        let mut status = Status::default();
        status.apply(report_of(&document), 10.0, 10.0);
        assert_eq!(status.card(11.0).unwrap().heading, "正在响应");
    }

    #[test]
    fn a_vehicle_name_drops_the_words_around_it() {
        // A grammar slot can bind as "在一辆轿跑内" for the car the suspect is
        // in. Upstream removes the verb, article, measure word and the wrapper
        // before the name reaches the row; only the model belongs there.
        let document = json!({
            "category":"dispatch_central",
            "metadata_status":"verified_event",
            "confirmed":{
                "utterance_en":"Suspect in a car.",
                "grammar_expansions":[
                    {"native_rule_name":"dispatch: suspect automobile description"}
                ],
                "parameters":[
                    {"slot_name":"a automobile model","value_en":"a coupe","value_zh":"在一辆轿跑内",
                     "value_basis":"verified_original_grammar_expansion"}
                ]
            }
        });
        let mut status = Status::default();
        status.apply(report_of(&document), 10.0, 10.0);
        let row = status
            .card(11.0)
            .unwrap()
            .fields
            .into_iter()
            .find(|field| field.kind == CardFieldKind::Mobility)
            .expect("the vehicle row");
        assert_eq!(row.value, "轿跑", "{}", row.value);
    }

    #[test]
    fn a_direction_still_shows_beside_a_place_whose_lead_was_dropped() {
        // Stripping the lead happens before the direction is compared, so the
        // comparison must use the stripped place. Otherwise "at 西风群岛" and
        // "西风群岛" would differ and the same word would print twice.
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"location","values":{"role":"last_seen","place":"at 西风群岛","direction":"西风群岛"}}
            ])),
            10.0,
            10.0,
        );
        let row = status
            .card(11.0)
            .unwrap()
            .fields
            .into_iter()
            .find(|field| field.kind == CardFieldKind::Location)
            .expect("the place row");
        assert_eq!(row.value, "最后目击位置：西风群岛");

        // A real direction is still printed after the place.
        let mut north = Status::default();
        north.apply(
            reviewed(json!([
                {"target":"location","values":{"role":"last_seen","place":"at 西风群岛","direction":"向北"}}
            ])),
            10.0,
            10.0,
        );
        let row = north
            .card(11.0)
            .unwrap()
            .fields
            .into_iter()
            .find(|field| field.kind == CardFieldKind::Location)
            .expect("the place row");
        assert_eq!(row.value, "最后目击位置：西风群岛 · 向北");
    }

    #[test]
    fn a_repeated_alert_keeps_the_time_it_first_appeared() {
        // Upstream: an ordinary update does not restart an alert that is
        // already showing. The alert is a fixed notice, and re-stamping it
        // would keep it on the card indefinitely.
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"majorEvent","values":{"kind":"officer_down"}}
            ])),
            10.0,
            10.0,
        );
        status.apply(
            reviewed(json!([
                {"target":"majorEvent","values":{"kind":"officer_down"}}
            ])),
            13.0,
            13.0,
        );
        let card = status.card(22.0).unwrap();
        let alert = card
            .fields
            .iter()
            .find(|field| field.kind == CardFieldKind::Event)
            .expect("the alert");
        // Twelve seconds since it first appeared. A restamped alert would show
        // nine, because the age column rounds down to five-second steps.
        assert_eq!(alert.age, Some(10));
    }

    #[test]
    fn a_place_does_not_repeat_the_word_that_introduced_it() {
        // Upstream strips the leading preposition from a place so the row read
        // "last seen · Windward Islands" instead of "last seen · at the ..."
        for (written, wanted) in [
            ("在 西风群岛", "西风群岛"),
            ("位于西风群岛", "西风群岛"),
            ("at the Windward Islands", "Windward Islands"),
            ("at Windward Islands", "Windward Islands"),
        ] {
            let mut status = Status::default();
            status.apply(
                reviewed(json!([
                    {"target":"location","values":{"role":"last_seen","place":written}}
                ])),
                10.0,
                10.0,
            );
            let card = status.card(11.0).unwrap();
            let row = card
                .fields
                .iter()
                .find(|field| field.kind == CardFieldKind::Location)
                .expect("the place row");
            assert!(row.value.contains(wanted), "{written} -> {}", row.value);
            assert_eq!(row.value, format!("最后目击位置：{wanted}"), "{written}");
        }
    }

    #[test]
    fn a_retraction_naming_another_garment_leaves_this_one_alone() {
        // Upstream checks the removed item against the part it is clearing:
        // "the suspect took off a coat" says nothing about the jacket on the
        // card, so the jacket stays.
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"clothing","values":{"subjectId":"first","parts":{
                    "top":{"type":"夹克","typeKey":"jacket"}}}}
            ])),
            10.0,
            10.0,
        );
        status.apply(
            reviewed(json!([
                {"target":"clothing","operation":"clear","values":{
                    "subjectId":"first","parts":["top"],
                    "removedItemKey":"coat","removedItem":"外套"}}
            ])),
            12.0,
            12.0,
        );
        let card = status.card(13.0).unwrap();
        let text: Vec<_> = card
            .fields
            .iter()
            .filter(|field| field.kind == CardFieldKind::Clothing)
            .map(|field| field.value.as_str())
            .collect();
        assert!(text.iter().any(|line| line.contains("夹克")), "{text:?}");
    }

    #[test]
    fn restating_a_garment_does_not_refresh_the_colour_reported_earlier() {
        // Upstream stamps a clothing part with the older of its type and its
        // colour, so a later line that only repeats the type does not make the
        // colour look newly confirmed. The vehicle row already works this way.
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"clothing","values":{"subjectId":"first","parts":{"top":{"type":"夹克","typeKey":"jacket","colorLabel":"红色","colorKey":"red"}}}}
            ])),
            10.0,
            10.0,
        );
        status.apply(
            reviewed(json!([
                {"target":"clothing","values":{"subjectId":"first","parts":{"top":{"type":"夹克","typeKey":"jacket"}}}}
            ])),
            16.0,
            16.0,
        );
        let card = status.card(17.0).unwrap();
        let top = card
            .fields
            .iter()
            .find(|field| field.kind == CardFieldKind::Clothing)
            .expect("the jacket row");
        // The colour is still shown, at the age it was reported.
        assert!(top.value.contains("红色"), "{}", top.value);
        // Seven seconds since the colour was reported, not zero.
        assert!(top.age.is_some_and(|age| age >= 5), "{:?}", top.age);
    }

    #[test]
    fn a_colour_supplement_still_refines_the_garment_row() {
        // The clock above must not cost the detail: a later line that only
        // names the paint still adds it to the jacket already on the card.
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"clothing","values":{"subjectId":"first","parts":{"top":{"type":"夹克","typeKey":"jacket"}}}}
            ])),
            10.0,
            10.0,
        );
        status.apply(
            reviewed(json!([
                {"target":"clothing","values":{"subjectId":"first","parts":{"top":{"colorLabel":"灰色","colorKey":"grey"}}}}
            ])),
            13.0,
            13.0,
        );
        let card = status.card(20.0).unwrap();
        let top = card
            .fields
            .iter()
            .find(|field| field.kind == CardFieldKind::Clothing)
            .expect("the jacket row");
        assert!(top.value.contains("灰色"), "{}", top.value);
        assert!(top.value.contains("夹克"), "{}", top.value);
        // The paint was named at 13, so the row keeps that time instead of
        // looking one second old. The clock rounds to five-second steps.
        assert_eq!(top.age, Some(5));
        // Adding the paint still refines the row rather than adding a second one.
        assert_eq!(card.fields.len(), 1);
    }

    #[test]
    fn one_place_written_with_a_leading_word_is_the_same_place() {
        // Two aliases of the same recording can write the same place as
        // "the Windward Islands" and "in Windward Islands". They agree on the
        // fact, so the card must keep it instead of losing the row.
        let bare = Fact {
            target: "location".into(),
            operation: "set".into(),
            values: [
                ("place".to_string(), "西风群岛".to_string()),
                ("placeLabelEn".to_string(), "Windward Islands".to_string()),
            ]
            .into_iter()
            .collect(),
        };
        let with_word = Fact {
            values: [
                ("place".to_string(), "西风群岛".to_string()),
                (
                    "placeLabelEn".to_string(),
                    "in the Windward Islands".to_string(),
                ),
            ]
            .into_iter()
            .collect(),
            ..bare.clone()
        };
        assert_eq!(fact_signature(&bare), fact_signature(&with_word));
        // A different place still cannot pass as the same one.
        let elsewhere = Fact {
            values: [
                ("place".to_string(), "海湾大道".to_string()),
                ("placeLabelEn".to_string(), "Bay Avenue".to_string()),
            ]
            .into_iter()
            .collect(),
            ..bare.clone()
        };
        assert_ne!(fact_signature(&bare), fact_signature(&elsewhere));
    }

    #[test]
    fn a_confirmed_name_uses_the_short_form_on_the_card() {
        // Upstream rewrites the two named suspects to the given name they are
        // called by, whichever spelling the reviewed annotation carries.
        for (full, short, surname) in [
            ("杰森·杜瓦尔", "杰森", "杜瓦尔"),
            ("露西娅·卡米诺斯", "露西娅", "卡米诺斯"),
        ] {
            let mut status = Status::default();
            status.apply(
                reviewed(json!([
                    {"target":"appearance","values":{"subjectId":"first","identityConfirmed":true,"name":full}}
                ])),
                10.0,
                10.0,
            );
            let card = status.card(11.0).unwrap();
            let text: Vec<_> = card
                .fields
                .iter()
                .map(|field| field.value.as_str())
                .collect();
            assert!(
                text.iter().any(|value| value.contains(short)),
                "{full}: {text:?}"
            );
            assert!(
                !text.iter().any(|value| value.contains(surname)),
                "{full}: {text:?}"
            );
        }
    }

    #[test]
    fn a_description_of_the_police_never_becomes_the_suspect_description() {
        // The card describes the suspect. Upstream lists every scope that is
        // someone else -- the responding officers, SWAT, the canine handler,
        // EMS -- and refuses their looks, clothing, and vehicle.
        for scope in [
            "police_unit",
            "canine_unit",
            "swat_officers",
            "rappel_officers",
            "emergency_response",
            "addressed_police_units",
        ] {
            let mut status = Status::default();
            status.apply(
                reviewed(json!([
                    {"target":"clothing","qualifiers":{"subject_scope":scope},
                     "values":{"subjectId":"unattributed","parts":{"top":{"type":"战术背心"}}}},
                    {"target":"appearance","qualifiers":{"subject_scope":scope},
                     "values":{"subjectId":"unattributed","attributes":{"build":{"description":"壮实"}}}},
                    {"target":"mobility","qualifiers":{"subject_scope":scope},
                     "values":{"mode":"car","model":"巡逻车"}}
                ])),
                10.0,
                10.0,
            );
            assert!(
                status.card(11.0).is_none_or(|card| card.fields.is_empty()),
                "{scope} wrote {:?}",
                status.card(11.0).map(|card| card
                    .fields
                    .iter()
                    .map(|field| field.value.clone())
                    .collect::<Vec<_>>())
            );
        }
    }

    #[test]
    fn seeing_the_person_marks_the_appearance_known() {
        // Upstream flips `_appearanceKnowledge.known` once officers put eyes on
        // a person; that alone lights the heat card's "known appearance" badge
        // even before anyone describes hair or build.
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"pursuit","level":2}},
                {"target":"visual","values":{"state":"visual","targetKind":"person"}}
            ])),
            10.0,
            10.0,
        );
        let card = status.card(11.0).unwrap();
        assert!(
            card.fields
                .iter()
                .any(|field| field.kind == CardFieldKind::Appearance && field.value == "已知外貌"),
            "{:?}",
            card.fields
                .iter()
                .map(|f| f.value.clone())
                .collect::<Vec<_>>()
        );
        // A vehicle sighting must not claim the person's look is known.
        let mut vehicle = Status::default();
        vehicle.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"pursuit","level":2}},
                {"target":"visual","values":{"state":"visual","targetKind":"vehicle"}}
            ])),
            10.0,
            10.0,
        );
        assert!(!vehicle
            .card(11.0)
            .is_some_and(|card| card.fields.iter().any(|field| field.value == "已知外貌")));
    }

    #[test]
    fn an_unowned_person_tracker_is_dropped_when_several_are_on_scene() {
        // A tracker effect with no subject must not be hung on one of two
        // unknown suspects; upstream leaves it off the card entirely.
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"pursuit","level":3}},
                {"target":"suspects","values":{"state":"split","count":2}},
                {"target":"tracker","values":{"state":"active","active":true,"trackedObject":"person"}}
            ])),
            10.0,
            10.0,
        );
        let card = status.card(12.0).unwrap();
        assert!(
            !card
                .fields
                .iter()
                .any(|field| field.kind == CardFieldKind::Tracker),
            "{:?}",
            card.fields
                .iter()
                .map(|f| f.value.clone())
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_partial_fleet_report_does_not_speak_for_the_whole_unit() {
        // A disabled aircraft is one unit, not the whole air fleet. Upstream
        // marks these so the line cannot be read as a fleet-wide change.
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"deployment","values":{"unit":"空中单位","stage":"unavailable","instanceScope":"single_unspecified"}}
            ])),
            10.0,
            10.0,
        );
        let card = status.card(12.0).unwrap();
        let values: Vec<_> = card
            .fields
            .iter()
            .map(|field| field.value.as_str())
            .collect();
        // Upstream turns the notice into the event banner and keeps it out of
        // the support rows, so a single aircraft never becomes a row that
        // looks like the air unit moved.
        assert!(values.contains(&"单个空中单位不可用"), "{values:?}");
        assert!(
            !card
                .fields
                .iter()
                .any(|field| field.kind == CardFieldKind::Support),
            "{values:?}"
        );
    }

    #[test]
    fn a_second_call_does_not_put_a_unit_already_en_route_back_at_the_start() {
        // A plan for more units is not a new observation of where the units
        // already sent are (`police_ui_metadata.py:912-919`).
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"deployment","values":{"unit":"特警","stage":"en_route"}}
            ])),
            10.0,
            10.0,
        );
        status.apply(
            reviewed(json!([
                {"target":"deployment","values":{"unit":"特警","stage":"requested","label":"请求追加特警"}}
            ])),
            12.0,
            10.0,
        );
        let card = status.card(13.0).unwrap();
        let values: Vec<_> = card
            .fields
            .iter()
            .map(|field| field.value.as_str())
            .collect();
        assert!(values.contains(&"特警在途"), "{values:?}");
        assert!(values.contains(&"特警请求追加特警"), "{values:?}");
    }

    #[test]
    fn a_place_that_only_contains_a_micro_location_still_shows() {
        // Upstream compares the whole name (`police_semantics.py:155,188`): a
        // stairwell is not the stairs, and a car park under the overpass is
        // not the space under it.
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"pursuit","level":2}},
                {"target":"location","values":{"place":"楼梯间"}},
                {"target":"location","values":{"place":"在草丛"}}
            ])),
            10.0,
            10.0,
        );
        let card = status.card(11.0).unwrap();
        let values: Vec<_> = card
            .fields
            .iter()
            .map(|field| field.value.as_str())
            .collect();
        assert!(
            values.iter().any(|value| value.contains("楼梯间")),
            "{values:?}"
        );
        assert!(
            !values.iter().any(|value| value.contains("草丛")),
            "{values:?}"
        );
    }

    #[test]
    fn asking_an_officer_to_confirm_is_not_an_order() {
        // `police_semantics.py:148-150`: when every reference of the line is
        // that rule, a deployment reading is dropped.
        let report = Report::from_document(&json!({
            "category": "dispatch_central",
            "ui_annotation": {
                "review_status": "accepted",
                "review_policy": "single_agent",
                "reviewers": ["reviewer"],
                "ui_relevance": "update",
                "review_refs": ["native:archive:f9868186:4"],
                "effects": [
                    {"target":"deployment","values":{"unit":"特警","stage":"withdrawn"}}
                ]
            }
        }))
        .unwrap();
        let mut status = Status::default();
        status.apply(report, 10.0, 10.0);
        assert!(
            status.card(11.0).is_none(),
            "{:?}",
            status.card(11.0).map(|card| card
                .fields
                .iter()
                .map(|field| field.value.clone())
                .collect::<Vec<_>>())
        );
    }

    #[test]
    fn a_request_names_the_stage_once() {
        // Upstream hides the sentence's own label for the requested stage
        // (`PoliceChannelOverlay.qml:1236-1247`).
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"deployment","values":{"unit":"空中单位","stage":"requested","label":"已请求航空搜索"}}
            ])),
            10.0,
            10.0,
        );
        let card = status.card(11.0).unwrap();
        let values: Vec<_> = card
            .fields
            .iter()
            .map(|field| field.value.as_str())
            .collect();
        assert!(values.contains(&"空中单位请求支援"), "{values:?}");
        assert!(
            !values.iter().any(|value| value.contains("航空搜索")),
            "{values:?}"
        );
    }

    #[test]
    fn two_different_named_identities_confirm_nobody() {
        // An audio shared by two named rules cannot say which person it is.
        let document = json!({
            "category":"dispatch_central",
            "metadata_status":"verified_event",
            "confirmed":{
                "utterance_en":"Suspect known.",
                "grammar_expansions":[
                    {"native_rule_name":"dispatch: suspect known - jason duval"},
                    {"native_rule_name":"dispatch: suspect known - lucia caminos"}
                ]
            },
            "ui_annotation":{
                "schema_version":2,
                "review_status":"accepted",
                "review_policy":"single_agent",
                "reviewers":["reviewer"],
                "ui_relevance":"update",
                "effects":[{"target":"location","values":{"place":"北桥"}}],
                "contextual_effects":[
                    {"target":"appearance","values":{
                        "subjectId":"jason_duval","identityConfirmed":true,"name":"杰森"
                    },"qualifiers":{"time_scope":"current","certainty":"asserted"}}
                ]
            }
        });
        let mut status = Status::default();
        status.apply(report_of(&document), 10.0, 10.0);
        assert!(status.card(12.0).is_none_or(|card| card
            .fields
            .iter()
            .all(|field| field.kind != CardFieldKind::Appearance)));
    }

    #[test]
    fn a_slot_named_twice_with_different_values_is_not_guessed() {
        // A sentence can name two streets. Picking one would be a guess, so the
        // card gets no location at all.
        let document = json!({
            "category":"dispatch_central",
            "metadata_status":"verified_event",
            "confirmed":{
                "utterance_en":"Suspect moved from Main Street to Bay Road.",
                "grammar_expansions":[{"native_rule_name":"commentary: suspect on foot"}],
                "parameters":[
                    {"slot_name":"street","value_en":"Main Street","value_zh":"主街",
                     "value_basis":"verified_original_grammar_expansion"},
                    {"slot_name":"street","value_en":"Bay Road","value_zh":"海湾路",
                     "value_basis":"verified_original_grammar_expansion"}
                ]
            }
        });
        let mut status = Status::default();
        status.apply(report_of(&document), 10.0, 10.0);
        assert!(status.card(12.0).is_none_or(|card| card
            .fields
            .iter()
            .all(|field| field.kind != CardFieldKind::Location)));
    }

    #[test]
    fn a_slot_named_twice_with_the_same_value_is_kept() {
        // The same street said twice is still one answer.
        let document = json!({
            "category":"dispatch_central",
            "metadata_status":"verified_event",
            "confirmed":{
                "utterance_en":"Suspect on foot on Main Street.",
                "grammar_expansions":[{"native_rule_name":"commentary: suspect on foot"}],
                "parameters":[
                    {"slot_name":"street","value_en":"Main Street","value_zh":"主街",
                     "value_basis":"verified_original_grammar_expansion"},
                    {"slot_name":"street","value_en":"Main Street","value_zh":"主街",
                     "value_basis":"verified_original_grammar_expansion"}
                ]
            }
        });
        let mut status = Status::default();
        status.apply(report_of(&document), 10.0, 10.0);
        assert!(status.card(12.0).unwrap().fields.iter().any(|field| {
            field.kind == CardFieldKind::Location && field.value.contains("主街")
        }));
    }

    #[test]
    fn a_named_identity_rule_confirms_the_suspect_without_review_refs() {
        // Upstream promotes the identity for a complete "suspect known" event
        // even when the annotation carries other effects and no review refs:
        // the event itself already names the suspect.
        let document = json!({
            "category":"dispatch_central",
            "metadata_status":"verified_event",
            "confirmed":{
                "utterance_en":"Suspect is Jason Duval.",
                "grammar_expansions":[{"native_rule_name":"dispatch: suspect known - jason duval"}]
            },
            "ui_annotation":{
                "schema_version":2,
                "review_status":"accepted",
                "review_policy":"single_agent",
                "reviewers":["reviewer"],
                "ui_relevance":"update",
                "effects":[{"target":"location","values":{"place":"北桥"}}],
                "contextual_effects":[
                    {"target":"appearance","values":{
                        "subjectId":"jason_duval","identityConfirmed":true,"name":"杰森"
                    },"qualifiers":{"time_scope":"current","certainty":"asserted"}}
                ]
            }
        });
        let mut status = Status::default();
        status.apply(report_of(&document), 10.0, 10.0);
        let card = status.card(12.0).unwrap();
        assert!(
            card.fields.iter().any(
                |field| field.kind == CardFieldKind::Appearance && field.value.contains("杰森")
            ),
            "{:?}",
            card.fields
                .iter()
                .map(|field| &field.value)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_native_description_reaches_the_card_without_naming_anyone() {
        let document = json!({
            "category":"dispatch_central",
            "metadata_status":"verified_event",
            "confirmed":{
                "utterance_en":"Suspect is a tall male in his thirties.",
                "grammar_expansions":[{"native_rule_name":"dispatch: suspect description"}],
                "parameters":[
                    {"slot_name":"presenting gender","value_en":"male","value_zh":"男性",
                     "value_basis":"verified_original_grammar_expansion"},
                    {"slot_name":"suspect age","value_en":"in his thirties","value_zh":"三十多岁",
                     "value_basis":"verified_original_grammar_expansion"},
                    {"slot_name":"suspect height","value_en":"tall","value_zh":"高个",
                     "value_basis":"verified_original_grammar_expansion"}
                ]
            }
        });
        let mut status = Status::default();
        status.apply(report_of(&document), 10.0, 10.0);
        let card = status.card(12.0).unwrap();
        let looks: Vec<_> = card
            .fields
            .iter()
            .filter(|field| field.kind == CardFieldKind::Appearance)
            .map(|field| field.value.as_str())
            .collect();
        assert_eq!(looks.len(), 1, "one line: {looks:?}");
        assert!(looks[0].contains("男性"), "{looks:?}");
        assert!(looks[0].contains("三十多岁"), "{looks:?}");
        assert!(looks[0].contains("高个"), "{looks:?}");
        // A description never names a person.
        assert!(
            looks.iter().all(|value| !value.contains("身份已确认")),
            "{looks:?}"
        );
    }

    #[test]
    fn a_description_needs_a_description_rule() {
        // The slots alone must not produce a description on an unrelated line.
        let document = json!({
            "category":"dispatch_central",
            "metadata_status":"verified_event",
            "confirmed":{
                "utterance_en":"Officer down.",
                "grammar_expansions":[{"native_rule_name":"dispatch: officer down"}],
                "parameters":[
                    {"slot_name":"suspect height","value_en":"tall","value_zh":"高个",
                     "value_basis":"verified_original_grammar_expansion"}
                ]
            }
        });
        let mut status = Status::default();
        status.apply(report_of(&document), 10.0, 10.0);
        assert!(status.card(12.0).is_none_or(|card| card
            .fields
            .iter()
            .all(|field| field.kind != CardFieldKind::Appearance)));
    }

    #[test]
    fn a_native_crime_line_names_the_incident_site() {
        let document = json!({
            "category":"dispatch_central",
            "metadata_status":"verified_event",
            "confirmed":{
                "utterance_en":"Reports of a robbery on Main Street.",
                "grammar_expansions":[{"native_rule_name":"dispatch: crime near location"}],
                "parameters":[
                    {"slot_name":"street","value_en":"Main Street","value_zh":"主街",
                     "value_basis":"verified_original_grammar_expansion"}
                ]
            }
        });
        let mut status = Status::default();
        status.apply(report_of(&document), 10.0, 10.0);
        let card = status.card(12.0).unwrap();
        let place = card
            .fields
            .iter()
            .find(|field| field.kind == CardFieldKind::Location)
            .map(|field| field.value.as_str())
            .unwrap_or_default();
        // A crime report is the incident site, seen by a caller.
        assert!(place.contains("事发地"), "{place}");
        assert!(place.contains("主街"), "{place}");
        assert!(place.contains("目击者"), "{place}");
    }

    #[test]
    fn a_tracker_line_names_the_last_known_place_from_the_tracker() {
        let document = json!({
            "category":"dispatch_central",
            "metadata_status":"verified_event",
            "confirmed":{
                "utterance_en":"Tracker ping from the old pier.",
                "grammar_expansions":[{"native_rule_name":"dispatch: ping from super tracker"}],
                "parameters":[
                    {"slot_name":"in area","value_en":"the old pier","value_zh":"旧码头",
                     "value_basis":"verified_original_grammar_expansion"}
                ]
            }
        });
        let mut status = Status::default();
        status.apply(report_of(&document), 10.0, 10.0);
        let card = status.card(12.0).unwrap();
        let place = card
            .fields
            .iter()
            .find(|field| field.kind == CardFieldKind::Location)
            .map(|field| field.value.as_str())
            .unwrap_or_default();
        assert!(place.contains("旧码头"), "{place}");
        assert!(place.contains("追踪器"), "{place}");
    }

    #[test]
    fn a_place_on_an_unrelated_rule_is_not_a_sighting() {
        // The place slot alone must not become a location: only a rule about the
        // suspect or a crime can say where they are.
        let document = json!({
            "category":"dispatch_central",
            "metadata_status":"verified_event",
            "confirmed":{
                "utterance_en":"All units stand down.",
                "grammar_expansions":[{"native_rule_name":"dispatch: officer down"}],
                "parameters":[
                    {"slot_name":"area","value_en":"downtown","value_zh":"市中心",
                     "value_basis":"verified_original_grammar_expansion"}
                ]
            }
        });
        let mut status = Status::default();
        status.apply(report_of(&document), 10.0, 10.0);
        assert!(status.card(12.0).is_none_or(|card| card
            .fields
            .iter()
            .all(|field| field.kind != CardFieldKind::Location)));
    }

    #[test]
    fn a_new_vehicle_replaces_the_previous_one() {
        let first = json!({
            "category":"dispatch_central",
            "metadata_status":"verified_event",
            "confirmed":{
                "utterance_en":"Suspect in a Gauntlet.",
                "grammar_expansions":[{"native_rule_name":"dispatch: suspect automobile description"}],
                "parameters":[
                    {"slot_name":"a automobile model","value_en":"Gauntlet","value_zh":"骏马",
                     "value_basis":"verified_original_grammar_expansion"}
                ]
            }
        });
        let second = json!({
            "category":"dispatch_central",
            "metadata_status":"verified_event",
            "confirmed":{
                // The new car is only described by its paint, so nothing else in
                // the line says it is a different vehicle.
                "utterance_en":"Suspect left in a new vehicle: it is red.",
                "grammar_expansions":[{
                    "native_rule_name":"commentary: update - found suspect in a new vehicle"
                }],
                "parameters":[
                    {"slot_name":"a color","value_en":"red","value_zh":"红色",
                     "value_basis":"verified_original_grammar_expansion"}
                ]
            }
        });
        let mut status = Status::default();
        status.apply(report_of(&first), 10.0, 10.0);
        status.apply(report_of(&second), 12.0, 12.0);
        let card = status.card(13.0).unwrap();
        let value = card
            .fields
            .iter()
            .find(|field| field.kind == CardFieldKind::Mobility)
            .map(|field| field.value.as_str())
            .unwrap_or_default();
        assert!(value.contains("红色"), "{value}");
        // The old model belongs to the previous car, so it must not carry over.
        assert!(!value.contains("骏马"), "the old car stayed: {value}");
    }

    #[test]
    fn every_lost_context_prefix_reads_as_lost() {
        // Upstream recognises five distinct lost contexts, not just the visual
        // one. Each must reach the same state, and none may count as sight.
        for context in [
            "dispatch_lost_visual",
            "dispatch_lost_suspect",
            "dispatch_lost_subject",
            "dispatch_update_lost_suspect",
            "dispatch_update_lost_vehicle",
        ] {
            let document = json!({
                "category":"dispatch_central",
                "metadata_status":"verified_speech_context",
                "confirmed":{
                    "speech_context_name":context,
                    "utterance_en":"We lost them.",
                    "grammar_expansions":[{"native_rule_name":"dispatch: officer down"}]
                }
            });
            let mut status = Status::default();
            status.apply(report_of(&document), 10.0, 10.0);
            let card = status.card(12.0).unwrap();
            assert_eq!(card.heading, "失去目视", "{context}");
        }
    }

    #[test]
    fn a_direction_without_a_place_makes_no_location_row() {
        // Upstream says a report that only has a direction does not produce a
        // location row: there is nowhere to put on the card.
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"location","values":{"place":"","direction":"north","role":"reported"}}
            ])),
            10.0,
            10.0,
        );
        assert!(
            status.card(12.0).is_none_or(|card| card
                .fields
                .iter()
                .all(|field| field.kind != CardFieldKind::Location)),
            "{:?}",
            status.card(12.0).map(|card| card
                .fields
                .iter()
                .map(|field| field.value.clone())
                .collect::<Vec<_>>())
        );
    }

    #[test]
    fn a_reviewed_place_name_replaces_only_the_wrong_variant() {
        let mut glosses: Glosses = BTreeMap::new();
        glosses.insert(
            ("street".into(), "Bay Road".into()),
            (
                "海湾大道".into(),
                ["海湾路"].into_iter().map(String::from).collect(),
            ),
        );
        // The recorded wrong variant is replaced.
        let mut wrong = json!({"parameters":[{"slot_name":"street","value_en":"Bay Road","value_zh":"海湾路"}]});
        repair_glosses(&mut wrong, &glosses);
        assert_eq!(wrong["parameters"][0]["value_zh"], "海湾大道");
        // A different Chinese value is left alone: it was not the reviewed error.
        let mut other = json!({"parameters":[{"slot_name":"street","value_en":"Bay Road","value_zh":"别的译名"}]});
        repair_glosses(&mut other, &glosses);
        assert_eq!(other["parameters"][0]["value_zh"], "别的译名");
        // The English value and everything else stay as they were.
        assert_eq!(other["parameters"][0]["value_en"], "Bay Road");
    }

    #[test]
    fn a_nested_slot_is_repaired_too() {
        let mut glosses: Glosses = BTreeMap::new();
        glosses.insert(
            ("building name".into(), "Pier 45".into()),
            (
                "45 号码头".into(),
                ["四十五号码头"].into_iter().map(String::from).collect(),
            ),
        );
        let mut document = json!({
            "confirmed":{"parameters":[{"slot_name":"outer","children":[
                {"slot_name":"building name","value_en":"Pier 45","value_zh":"四十五号码头"}
            ]}]}
        });
        repair_glosses(&mut document, &glosses);
        assert_eq!(
            document["confirmed"]["parameters"][0]["children"][0]["value_zh"],
            "45 号码头"
        );
    }

    #[test]
    fn a_mixed_english_airport_label_is_repaired() {
        let report = reviewed(json!([{
            "target": "location",
            "values": {
                "place": "罪恶城International机场",
                "placeKey": "vice city international airport",
                "placeLabelEn": "Vice City International Airport",
                "role": "incident"
            }
        }]));
        let place = report
            .facts
            .iter()
            .find(|fact| fact.target == "location")
            .and_then(|fact| fact.values.get("place"))
            .expect("location fact");
        assert_eq!(place, "罪恶城国际机场");
        let correct = reviewed(json!([{
            "target": "location",
            "values": {
                "place": "罪恶城国际机场",
                "placeKey": "vice city international airport",
                "placeLabelEn": "Vice City International Airport"
            }
        }]));
        assert_eq!(
            correct
                .facts
                .iter()
                .find(|fact| fact.target == "location")
                .and_then(|fact| fact.values.get("place"))
                .map(String::as_str),
            Some("罪恶城国际机场")
        );
        // 复合地名：英文 key 带 " on 70" 后缀，方位前缀是中文，只有机场名混了
        // 英文（实机卡面「事发地：70号路上的罪恶城International机场」）。
        let compound = reviewed(json!([{
            "target": "location",
            "values": {
                "place": "70号路上的罪恶城International机场",
                "placeKey": "vice city international airport on 70",
                "placeLabelEn": "Vice City International Airport on 70",
                "role": "incident_site"
            }
        }]));
        assert_eq!(
            compound
                .facts
                .iter()
                .find(|fact| fact.target == "location")
                .and_then(|fact| fact.values.get("place"))
                .map(String::as_str),
            Some("70号路上的罪恶城国际机场")
        );
    }

    #[test]
    fn a_context_that_confirms_a_wanted_suspect_is_a_sight() {
        // The rule title says nothing, but the speech context says the unit has
        // visual ID on the wanted suspect. Upstream reads that context as sight.
        let document = json!({
            "category":"dispatch_central",
            "metadata_status":"verified_speech_context",
            "confirmed":{
                "speech_context_name":"dispatch_confirm_wanted_suspect_air",
                "utterance_en":"We have visual ID on our suspect.",
                "grammar_expansions":[{"native_rule_name":"dispatch: officer down"}]
            }
        });
        let mut status = Status::default();
        status.apply(report_of(&document), 10.0, 10.0);
        let card = status.card(12.0).unwrap();
        assert!(card.heading.contains("发现目标"), "{}", card.heading);
    }

    #[test]
    fn an_unbound_visual_retraction_does_not_erase_a_live_sight() {
        // One unit says it lost sight, without saying whose. Upstream refuses to
        // let that wipe another unit's live visual.
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"visual","values":{"state":"visual","observerId":"air_1"}}
            ])),
            10.0,
            10.0,
        );
        status.apply(
            reviewed(json!([
                {"target":"clear","values":{"scope":"visual"}}
            ])),
            12.0,
            12.0,
        );
        // A lone sight is the heading, so that is where it has to survive.
        let card = status.card(13.0).unwrap();
        assert_eq!(card.heading, "警方发现目标");
    }

    #[test]
    fn a_supplement_does_not_make_the_row_look_newer() {
        // The model was reported at 10 s and the paint at 20 s. The row describes
        // one vehicle, so its clock is when the vehicle was first described, not
        // when the last detail arrived.
        let first = json!({
            "category":"dispatch_central",
            "metadata_status":"verified_event",
            "confirmed":{
                "utterance_en":"Suspect in a Gauntlet.",
                "grammar_expansions":[{"native_rule_name":"dispatch: suspect automobile description"}],
                "parameters":[
                    {"slot_name":"a automobile model","value_en":"Gauntlet","value_zh":"骏马",
                     "value_basis":"verified_original_grammar_expansion"}
                ]
            }
        });
        let second = json!({
            "category":"dispatch_central",
            "metadata_status":"verified_event",
            "confirmed":{
                "utterance_en":"The vehicle is black.",
                "grammar_expansions":[{"native_rule_name":"dispatch: suspect automobile description"}],
                "parameters":[
                    {"slot_name":"a color","value_en":"black","value_zh":"黑色",
                     "value_basis":"verified_original_grammar_expansion"}
                ]
            }
        });
        let mut status = Status::default();
        status.apply(report_of(&first), 10.0, 10.0);
        status.apply(report_of(&second), 20.0, 20.0);
        let card = status.card(21.0).unwrap();
        let age = card
            .fields
            .iter()
            .find(|field| field.kind == CardFieldKind::Mobility)
            .and_then(|field| field.age);
        assert_eq!(age, Some(10), "row clock should follow the oldest part");
    }

    #[test]
    fn a_colour_only_update_keeps_the_known_model() {
        // The model was reported first; a later line that only names the paint
        // must not erase it.
        let first = json!({
            "category":"dispatch_central",
            "metadata_status":"verified_event",
            "confirmed":{
                "utterance_en":"Suspect in a Gauntlet.",
                "grammar_expansions":[{"native_rule_name":"dispatch: suspect automobile description"}],
                "parameters":[
                    {"slot_name":"a automobile model","value_en":"Gauntlet","value_zh":"骏马",
                     "value_basis":"verified_original_grammar_expansion"}
                ]
            }
        });
        let second = json!({
            "category":"dispatch_central",
            "metadata_status":"verified_event",
            "confirmed":{
                "utterance_en":"The vehicle is black.",
                "grammar_expansions":[{"native_rule_name":"dispatch: suspect automobile description"}],
                "parameters":[
                    {"slot_name":"a color","value_en":"black","value_zh":"黑色",
                     "value_basis":"verified_original_grammar_expansion"}
                ]
            }
        });
        let mut status = Status::default();
        status.apply(report_of(&first), 10.0, 10.0);
        status.apply(report_of(&second), 12.0, 12.0);
        let card = status.card(13.0).unwrap();
        let value = card
            .fields
            .iter()
            .find(|field| field.kind == CardFieldKind::Mobility)
            .map(|field| field.value.as_str())
            .unwrap_or_default();
        assert!(value.contains("黑色"), "{value}");
        assert!(value.contains("骏马"), "model was lost: {value}");
    }

    #[test]
    fn a_colour_slot_without_a_vehicle_rule_is_not_a_vehicle() {
        // A colour slot alone must not become a vehicle: the same slot names a
        // paint colour only when a vehicle rule is being reported.
        let document = json!({
            "category":"dispatch_central",
            "metadata_status":"verified_event",
            "confirmed":{
                "utterance_en":"Officer down.",
                "grammar_expansions":[{"native_rule_name":"dispatch: officer down"}],
                "parameters":[
                    {"slot_name":"a color","value_en":"black","value_zh":"黑色",
                     "value_basis":"verified_original_grammar_expansion"}
                ]
            }
        });
        let mut status = Status::default();
        status.apply(report_of(&document), 10.0, 10.0);
        assert!(status.card(12.0).is_none_or(|card| card
            .fields
            .iter()
            .all(|field| field.kind != CardFieldKind::Mobility)));
    }

    #[test]
    fn a_new_vehicle_line_carries_its_colour_and_model() {
        // The rule says "new vehicle"; the slots say which one. Without them the
        // card could only say 乘车, which is what the player already knew.
        let document = json!({
            "category":"dispatch_central",
            "metadata_status":"verified_event",
            "confirmed":{
                "utterance_en":"Suspect left in a black Gauntlet.",
                "grammar_expansions":[{
                    "native_rule_name":"commentary: update - found suspect in a new vehicle"
                }],
                "parameters":[
                    {"slot_name":"a automobile model","value_en":"Gauntlet","value_zh":"骏马",
                     "value_basis":"verified_original_grammar_expansion"},
                    {"slot_name":"a color","value_en":"black","value_zh":"黑色",
                     "value_basis":"verified_original_grammar_expansion"}
                ]
            }
        });
        let mut status = Status::default();
        status.apply(report_of(&document), 10.0, 10.0);
        let card = status.card(12.0).unwrap();
        let mobility: Vec<_> = card
            .fields
            .iter()
            .filter(|field| field.kind == CardFieldKind::Mobility)
            .map(|field| field.value.as_str())
            .collect();
        assert_eq!(mobility.len(), 1, "one row, not two: {mobility:?}");
        assert!(mobility[0].contains("黑色"), "{mobility:?}");
        assert!(mobility[0].contains("骏马"), "{mobility:?}");
    }

    #[test]
    fn a_mobility_line_puts_the_name_last_and_keeps_the_movement_detail() {
        let key = FieldKey {
            target: "mobility".into(),
            subject: String::new(),
            detail: String::new(),
        };
        let values: BTreeMap<String, String> = [
            ("movementDetail", "逃逸中"),
            ("colorLabel", "黑色"),
            ("era", "2020 款"),
            ("model", "骏马"),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect();
        assert_eq!(
            field_text(&key, &values).as_deref(),
            Some("逃逸中 · 黑色 · 2020 款 · 骏马")
        );
        // `era` 只在有 model 时才出现（上游 `if model: qualifiers.append(era)`）。
        let values: BTreeMap<String, String> = [("movementDetail", "逃逸中"), ("era", "2020 款")]
            .into_iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        assert_eq!(field_text(&key, &values).as_deref(), Some("逃逸中"));
    }

    #[test]
    fn suspect_c_appearance_and_clothing_rows_are_dropped() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"appearance","values":{"subjectId":"third","description":"戴帽子"}},
                {"target":"clothing","values":{"subjectId":"third","parts":{"top":{"type":"夹克"}}}},
                {"target":"appearance","values":{"subjectId":"first","description":"短发"}}
            ])),
            10.0,
            10.0,
        );
        let card = status.card(12.0).unwrap();
        let rows: Vec<_> = card
            .fields
            .iter()
            .filter(|field| {
                matches!(
                    field.kind,
                    CardFieldKind::Appearance | CardFieldKind::Clothing
                )
            })
            .map(|field| field.value.as_str())
            .collect();
        assert!(rows.iter().all(|row| !row.contains("戴帽子")), "{rows:?}");
        assert!(rows.iter().all(|row| !row.contains("夹克")), "{rows:?}");
        assert!(rows.iter().any(|row| row.contains("短发")), "{rows:?}");
    }

    #[test]
    fn a_reported_sighting_says_who_saw_it() {
        // The camera or a caller saw the suspect, not the police themselves.
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"heat"}},
                {"target":"appearance","values":{"subjectId":"first","description":"短发"}}
            ])),
            10.0,
            10.0,
        );
        let cctv = json!({
            "category":"dispatch_central",
            "metadata_status":"verified_event",
            "confirmed":{
                "utterance_en":"Suspect spotted via CCTV tapes.",
                "grammar_expansions":[{"native_rule_name":"dispatch: suspect spotted via cctv tapes"}]
            }
        });
        status.apply(report_of(&cctv), 12.0, 12.0);
        let card = status.card(13.0).unwrap();
        assert!(
            card.fields
                .iter()
                .any(|field| field.value == "收到目击报告"),
            "{:?}",
            card.fields
                .iter()
                .map(|field| &field.value)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_possible_sighting_is_suspected_and_ordered_search_is_kept() {
        let mut status = Status::default();
        let possible = json!({
            "category":"dispatch_central",
            "metadata_status":"verified_event",
            "confirmed":{
                "utterance_en":"Possible suspect near the pier.",
                "grammar_expansions":[{"native_rule_name":"dispatch: possible suspect in area"}]
            }
        });
        status.apply(report_of(&possible), 10.0, 10.0);
        // A lone sighting line becomes the heading, as with heat.
        let card = status.card(11.0).unwrap();
        assert!(card.heading.contains("疑似发现"), "{:?}", card.heading);

        let search = json!({
            "category":"dispatch_central",
            "metadata_status":"verified_event",
            "confirmed":{
                "utterance_en":"Search around the suspect vehicle.",
                "grammar_expansions":[{"native_rule_name":"dispatch: search around suspect vehicle"}]
            }
        });
        status.apply(report_of(&search), 12.0, 12.0);
        // The ordered search is the latest phase, so it becomes the heading.
        assert_eq!(status.card(13.0).unwrap().heading, "已下令搜寻");
    }

    #[test]
    fn a_heat_heading_keeps_its_stars_once() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"heat","level":3}},
                {"target":"appearance","values":{"subjectId":"first","description":"短发"}}
            ])),
            10.0,
            10.0,
        );
        // The trait hint and the star level are both added by the card, so the
        // label must not carry either of them a second time.
        assert_eq!(status.card(12.0).unwrap().heading, "区域警戒");
    }

    #[test]
    fn the_heat_label_says_whether_the_suspect_is_described() {
        // The heat state is the card heading, not one of its lines.
        let mut known = Status::default();
        known.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"heat"}},
                {"target":"appearance","values":{"subjectId":"first","identityConfirmed":true,"name":"杰森"}}
            ])),
            10.0,
            10.0,
        );
        assert_eq!(known.card(12.0).unwrap().heading, "区域警戒");

        // With no description at all, the label says so instead of guessing.
        let mut unknown = Status::default();
        unknown.apply(
            reviewed(json!([{"target":"wantedPhase","values":{"state":"heat"}}])),
            10.0,
            10.0,
        );
        assert_eq!(
            unknown.card(12.0).unwrap().heading,
            "区域警戒 · 目标特征未知"
        );

        // `possible` detail is not detail.
        let mut possible = Status::default();
        possible.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"heat"}},
                {"target":"appearance","values":{"subjectId":"first","description":"短发"},"qualifiers":{"certainty":"possible"}}
            ])),
            10.0,
            10.0,
        );
        assert_eq!(
            possible.card(12.0).unwrap().heading,
            "区域警戒 · 目标特征未知"
        );
    }

    #[test]
    fn a_look_arriving_after_the_only_named_person_still_binds() {
        // Upstream requires this to work in both arrival orders: the anonymous
        // look can arrive after the name, in a later report.
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"appearance","values":{"subjectId":"first","identityConfirmed":true,"name":"杰森"}}
            ])),
            10.0,
            10.0,
        );
        status.apply(
            reviewed(json!([
                {"target":"appearance","values":{"subjectId":"unattributed","marking":"染料包墨迹","description":"短发"}},
                {"target":"clothing","values":{"subjectId":"unattributed","parts":{"top":"夹克"}}}
            ])),
            12.0,
            12.0,
        );
        let card = status.card(14.0).unwrap();
        let sections = card.sections();
        assert!(
            sections.iter().all(|section| section.label != "未归属特征"),
            "the look should join the only named person"
        );
        let person = sections
            .iter()
            .find(|section| section.lines.iter().any(|line| line.text.contains("杰森")))
            .expect("named person line");
        assert!(person.lines.iter().any(|line| line.text.contains("杰森")));
        assert!(person.lines.iter().any(|line| line.text.contains("短发")));
        assert!(person.lines.iter().any(|line| line.text.contains("夹克")));
    }

    #[test]
    fn several_people_leave_unassigned_looks_in_their_own_group() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"appearance","values":{"subjectId":"first","description":"短发"}},
                {"target":"appearance","values":{"subjectId":"second","description":"戴眼镜"}},
                {"target":"clothing","values":{"subjectId":"unattributed","parts":{"top":"夹克"}}}
            ])),
            10.0,
            10.0,
        );
        let labels: Vec<_> = status
            .card(12.0)
            .unwrap()
            .sections()
            .into_iter()
            .map(|section| (section.label.to_string(), section.lines))
            .collect();
        let unassigned = labels.last().expect("未归属特征段");
        assert!(unassigned.1.iter().any(|line| line.text.contains("夹克")));
        // 两个已命名的人各自一段，都不应吞掉属于未归属的夹克。
        let named: Vec<_> = labels
            .iter()
            .filter(|(_, lines)| {
                lines
                    .first()
                    .is_some_and(|line| line.text.starts_with("嫌犯 "))
            })
            .flat_map(|(_, lines)| lines.iter())
            .collect();
        assert!(!named.is_empty(), "the named person lines");
        assert!(named.iter().all(|line| !line.text.contains("夹克")));
    }

    #[test]
    fn a_split_keeps_later_unassigned_looks_apart() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"appearance","values":{"subjectId":"first","description":"短发"}},
                {"target":"clothing","values":{"subjectId":"unattributed","parts":{"top":"夹克"}}}
            ])),
            10.0,
            10.0,
        );
        assert!(status
            .card(11.0)
            .unwrap()
            .sections()
            .iter()
            .all(|section| { section.label != "未归属特征" }));
        status.apply(
            reviewed(json!([
                {"target":"suspects","values":{"state":"split"}},
                {"target":"clothing","values":{"subjectId":"unattributed","parts":{"bottom":"长裤"}}}
            ])),
            12.0,
            12.0,
        );
        let card = status.card(14.0).unwrap();
        let sections = card.sections();
        // 嫌犯 A 那一段吞下夹克（只有一个人时不再画「嫌犯 A」表头）。
        let person_a = sections
            .iter()
            .find(|section| section.lines.iter().any(|line| line.text.contains("短发")))
            .expect("person A section");
        assert!(person_a.lines.iter().any(|line| line.text.contains("夹克")));
        // 分散之后到达的长裤属于「未归属」，单独成段，且不混进 A。
        let unassigned = sections.last().expect("unassigned section");
        assert!(unassigned
            .lines
            .iter()
            .any(|line| line.text.contains("长裤")));
        assert!(unassigned
            .lines
            .iter()
            .all(|line| !line.text.contains("夹克")));
    }

    #[test]
    fn a_generic_multiple_report_keeps_the_only_described_person() {
        // 上游把复数 "suspects" 的调度用语落成 suspects: multiple；现场只描述了
        // suspect_single 一个人时，这句泛指不能让后来的未归属头发落到「未归属特征」。
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"appearance","values":{"subjectId":"suspect_single","attribute":"age","description":"30多岁"}},
                {"target":"appearance","values":{"subjectId":"suspect_single","attribute":"build","description":"健壮"}},
                {"target":"appearance","values":{"subjectId":"suspect_single","attribute":"demographics","description":"白人男性"}}
            ])),
            10.0,
            10.0,
        );
        status.apply(
            reviewed(json!([
                {"target":"suspects","values":{"state":"multiple","label":"多名嫌犯"}}
            ])),
            12.0,
            12.0,
        );
        status.apply(
            reviewed(json!([
                {"target":"appearance","values":{"subjectId":"unattributed","attribute":"hair","description":"短发"}}
            ])),
            14.0,
            14.0,
        );
        let card = status.display_card(15.0).expect("display card");
        let text = display_card_text(&card);
        assert!(text.contains("30多岁，健壮，白人男性，短发"), "{text}");
        assert!(text.contains("多名嫌犯"), "{text}");
        assert!(
            card.blocks
                .iter()
                .all(|block| block.kind != display_model::BlockKind::Unassigned),
            "{text}"
        );
    }

    #[test]
    fn a_historical_description_covered_by_attributes_is_not_repeated() {
        // 实机卡面同时出现「上次通报：一名体型健壮的白人男性」与
        // 「30多岁，健壮，白人男性」：这段历史描述的内容已被组合行完整覆盖。
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"appearance","values":{"subjectId":"suspect_single","attribute":"age","description":"30多岁"}},
                {"target":"appearance","values":{"subjectId":"suspect_single","attribute":"build","description":"健壮"}},
                {"target":"appearance","values":{"subjectId":"suspect_single","attribute":"demographics","description":"白人男性"}}
            ])),
            10.0,
            10.0,
        );
        status.apply(
            reviewed(json!([
                {
                    "target": "appearance",
                    "values": {"subjectId": "unattributed", "description": "一名体型健壮的白人男性"},
                    "qualifiers": {"time_scope": "historical"}
                }
            ])),
            12.0,
            12.0,
        );
        let card = status.display_card(15.0).expect("display card");
        let text = display_card_text(&card);
        assert!(text.contains("30多岁，健壮，白人男性"), "{text}");
        assert!(!text.contains("一名体型健壮的白人男性"), "{text}");
        assert_eq!(text.matches("健壮").count(), 1, "{text}");
    }

    #[test]
    fn a_description_with_extra_detail_is_kept_beside_combined_attributes() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"appearance","values":{"subjectId":"suspect_single","attribute":"age","description":"30多岁"}},
                {"target":"appearance","values":{"subjectId":"suspect_single","attribute":"build","description":"健壮"}},
                {"target":"appearance","values":{"subjectId":"suspect_single","attribute":"demographics","description":"白人男性"}}
            ])),
            10.0,
            10.0,
        );
        status.apply(
            reviewed(json!([
                {
                    "target": "appearance",
                    "values": {"subjectId": "unattributed", "description": "戴眼镜的健壮白人男性"},
                    "qualifiers": {"time_scope": "historical"}
                }
            ])),
            12.0,
            12.0,
        );
        let card = status.display_card(15.0).expect("display card");
        let text = display_card_text(&card);
        assert!(text.contains("30多岁，健壮，白人男性"), "{text}");
        assert!(text.contains("戴眼镜的健壮白人男性"), "{text}");
    }

    #[test]
    fn one_known_person_takes_an_unassigned_threat() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"appearance","values":{"subjectId":"first","description":"短发"}},
                {"target":"threat","values":{"subjectId":"unattributed","certainty":"confirmed","armed":true}}
            ])),
            10.0,
            10.0,
        );
        let card = status.card(12.0).unwrap();
        let sections = card.sections();
        assert!(sections.iter().all(|section| section.label != "警情提醒"));
        assert!(sections
            .iter()
            .flat_map(|section| section.lines.iter())
            .any(|line| line.text.contains("持械")));
    }

    #[test]
    fn a_support_row_stays_until_a_new_stage_replaces_it() {
        let mut status = Status::default();
        let mut report = reviewed(json!([
            {"target":"wantedPhase","values":{"state":"pursuit","level":2}},
            {"target":"deployment","values":{"unit":"空中单位","stage":"en_route"}},
            {"target":"clothing","values":{"subjectId":"first","parts":{"top":"夹克"}}},
            {"target":"location","values":{"role":"last_seen","place":"旧码头"}},
            {"target":"location","values":{"role":"possible_location","place":"东站"}}
        ]));
        report.asset_id = "air".into();
        status.apply(report, 10.0, 10.0);
        status.apply(
            reviewed(json!([
                {"target":"location","values":{"role":"last_seen","place":"南门"}}
            ])),
            12.0,
            12.0,
        );
        let shows = |status: &mut Status, now: f64, text: &str| {
            status
                .card(now)
                .is_some_and(|card| card.fields.iter().any(|field| field.value.contains(text)))
        };
        assert!(shows(&mut status, 29.0, "空中单位"));
        assert!(shows(&mut status, 29.0, "夹克"));
        assert!(shows(&mut status, 29.0, "南门"));
        assert!(!shows(&mut status, 29.0, "旧码头"));
        assert!(!shows(&mut status, 29.0, "东站"));
        // 支援行常驻：20 秒、5 分钟之后都还在，只是时间列更旧（需求 §5.4）。
        assert!(shows(&mut status, 31.0, "空中单位"));
        assert!(shows(&mut status, 34.0, "空中单位"));
        // 新默认：在途 30/60/180，恰好 180 秒从卡面隐藏。
        assert!(!shows(&mut status, 300.0, "空中单位"));
        // 收到新阶段才更新那一行。
        status.apply(
            reviewed(json!([
                {"target":"deployment","values":{"unit":"空中单位","stage":"on_scene"}}
            ])),
            301.0,
            301.0,
        );
        assert!(shows(&mut status, 302.0, "空中单位已到场"));
        // 明确撤回才把它从活动部署里移除。
        status.apply(
            reviewed(json!([
                {"target":"deployment","values":{"unit":"空中单位","stage":"withdrawn"}}
            ])),
            303.0,
            303.0,
        );
        assert!(!shows(&mut status, 304.0, "空中单位已到场"));
        assert!(shows(&mut status, 304.0, "空中单位已撤离"));
    }

    #[test]
    fn a_wasted_stinger_drops_the_old_pursuit_and_keeps_a_later_one() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"location","values":{"place":"旧码头","role":"last_seen"}}
            ])),
            9.0,
            10.0,
        );
        assert!(status.card(10.0).is_some());
        assert!(status.end_pursuit(12.0));
        // 方案 V2 §3.6：结束音先落一份 Ended 快照，卡上留「追捕已结束」。
        assert_eq!(status.card(12.2).unwrap().heading, "追捕已结束");
        status.apply(
            reviewed(json!([
                {"target":"location","values":{"place":"旧码头","role":"last_seen"}}
            ])),
            11.0,
            12.5,
        );
        // 结束时刻之前的报告（onset 11.0 <= boundary 12.0）整条丢弃，卡片继续
        // 停在「追捕已结束」，不会被一句迟到的旧报告顶回新一轮。
        assert_eq!(status.card(12.5).unwrap().heading, "追捕已结束");
        // 结束后的普通补充（没有可靠的新事件起点）不再重开这一轮（C04）。
        status.apply(
            reviewed(json!([
                {"target":"mobility","values":{"mode":"foot"}}
            ])),
            12.7,
            13.0,
        );
        assert_eq!(status.card(13.0).unwrap().heading, "追捕已结束");
        let text = status
            .card(13.0)
            .unwrap()
            .sections()
            .into_iter()
            .flat_map(|section| section.lines)
            .map(|line| line.text)
            .collect::<Vec<_>>();
        assert!(text.iter().all(|line| !line.contains("徒步")));
        assert!(!status.end_pursuit(12.0));
        // 只有可靠的新事件起点（追捕阶段）才开启新一轮，且不继承旧事实。
        status.apply(
            reviewed(json!([{"target":"wantedPhase","values":{"state":"pursuit","level":2}}])),
            12.9,
            13.1,
        );
        status.apply(
            reviewed(json!([{"target":"mobility","values":{"mode":"foot"}}])),
            13.2,
            13.3,
        );
        let card = status.card(13.4).unwrap();
        assert_eq!(card.heading, "目视追捕");
        let text = card
            .sections()
            .into_iter()
            .flat_map(|section| section.lines)
            .map(|line| line.text)
            .collect::<Vec<_>>();
        assert!(text.iter().any(|line| line.contains("徒步")));
        assert!(text.iter().all(|line| !line.contains("旧码头")));
    }

    #[test]
    fn search_heading_tracks_radio_order_and_preserves_reported_stars() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"visual_lost","level":3}},
                {"target":"visual","values":{"state":"lost","detail":"空中单位报告"}}
            ])),
            10.0,
            10.0,
        );
        status.apply(
            reviewed(json!([{"target":"search","values":{"state":"active"}}])),
            16.0,
            16.1,
        );
        let card = status.card(17.0).unwrap();
        assert_eq!(card.heading, "失去目视 · 正在搜寻");
        assert_eq!(card.heading_age, Some(0));
        assert_eq!(card.sections()[0].lines[0].text, "空中单位报告");
        assert_eq!(card.sections()[0].lines[0].age, Some(5));

        status.apply(
            reviewed(
                json!([{"target":"visual","values":{"state":"regained","observerId":"air_1"}}]),
            ),
            21.0,
            21.1,
        );
        status.apply(
            reviewed(json!([{"target":"visual","values":{"state":"lost"}}])),
            19.0,
            22.0,
        );
        assert_eq!(status.card(22.0).unwrap().heading, "警方重新发现目标");

        status.apply(
            reviewed(json!([
                {"target":"visual","values":{"state":"lost"},"qualifiers":{"observer_scope":"all"}}
            ])),
            23.0,
            23.0,
        );
        assert_eq!(status.card(23.5).unwrap().heading, "失去目视");
        status.apply(
            reviewed(json!([{"target":"search","values":{"state":"active"}}])),
            24.0,
            24.0,
        );
        assert_eq!(status.card(24.5).unwrap().heading, "失去目视 · 正在搜寻");
        status.apply(
            reviewed(json!([{"target":"search","values":{"state":"standdown"}}])),
            25.0,
            25.0,
        );
        assert_eq!(status.card(26.0).unwrap().heading, "失去目视");
    }

    #[test]
    fn old_loss_is_marked_and_tentative_search_stays_separate() {
        let mut status = Status::default();
        status.set_idle_seconds(60);
        status.apply(
            reviewed(json!([{"target":"wantedPhase","values":{"state":"visual_lost"}}])),
            10.0,
            10.0,
        );
        status.apply(
            reviewed(json!([
                {"target":"search","values":{"state":"active"},"qualifiers":{"certainty":"possible"}}
            ])),
            40.0,
            40.0,
        );
        assert_eq!(status.card(41.0).unwrap().heading, "上次通报 · 失去目视");
        status.apply(
            reviewed(json!([
                {"target":"search","values":{"state":"active"},"qualifiers":{"certainty":"asserted"}}
            ])),
            42.0,
            42.0,
        );
        assert_eq!(
            status.card(43.0).unwrap().heading,
            "正在搜寻 · 此前失去目视"
        );
    }

    #[test]
    fn replays_late_facts_without_reviving_discarded_clothing_or_vehicle_tracking() {
        let mut status = Status::default();
        status.apply(reviewed(json!([
            {"target":"mobility","values":{"mode":"car","model":"轿车"}},
            {"target":"tracker","values":{"trackerId":"car","state":"active","trackedObject":"vehicle"}},
            {"target":"tracker","values":{"trackerId":"person","state":"restored","trackedObject":"person"}},
            {"target":"clothing","values":{"subjectId":"first","parts":{"top":{"type":"夹克","typeKey":"jacket"},"bottom":"长裤"}}},
            {"target":"deployment","values":{"unit":"空中单位","stage":"on_scene"}}
        ])), 10.0, 10.0);
        status.apply(reviewed(json!([
            {"target":"mobility","operation":"replace","values":{"mode":"foot"}},
            {"target":"clothing","operation":"clear","values":{"subjectId":"first","parts":["top"],"removedItemKey":"jacket"}},
            {"target":"deployment","values":{"unit":"空中单位","stage":"ordered","action":"return_to_base"},"qualifiers":{"time_scope":"future"}}
        ])), 20.0, 20.0);
        status.apply(reviewed(json!([
            {"target":"clothing","values":{"subjectId":"first","parts":{"top":{"type":"夹克","typeKey":"jacket","colorLabel":"红色"}}}},
            {"target":"location","values":{"place":"北桥","role":"observed"},"qualifiers":{"evidence_source":"officer"}}
        ])), 14.0, 22.0);
        let card = status.card(23.0).unwrap();
        let has = |text: &str, age| {
            card.fields
                .iter()
                .any(|field| field.value.contains(text) && field.age == Some(age))
        };
        assert!(has("徒步", 0));
        assert!(has("人物 · 追踪器信号恢复", 10));
        assert!(has("长裤", 10));
        assert!(has("北桥（警员）", 5));
        assert!(has("空中单位已到场", 10));
        assert!(has("空中单位奉命返航", 0));
        assert!(!card
            .fields
            .iter()
            .any(|field| field.value.contains("夹克") || field.value.contains("载具")));
    }

    #[test]
    fn verified_slots_resolve_nested_clothing_and_conditional_effects() {
        let report = Report::from_document(&json!({
            "category":"dispatch_central",
            "confirmed":{
                "utterance_en":"A first suspect has a blue coat.",
                "parameters":[
                    {"slot_name":"first suspect clothing", "value_basis":"verified_original_grammar_expansion",
                        "children":[{"slot_name":"clothing top type","value_en":"coat","value_zh":"大衣"}]},
                    {"slot_name":"a clothing colors","value_basis":"verified_original_grammar_expansion","value_en":"a blue","value_zh":"蓝色"},
                    {"slot_name":"area","value_basis":"exact_resource_text_native_grammar_match","value_en":"Northside","value_zh":"北区"},
                    {"slot_name":"area","value_basis":"unverified_guess","value_en":"Southside","value_zh":"南区"}
                ]
            },
            "ui_annotation":{
                "review_status":"accepted","review_policy":"single_agent","reviewers":["reviewer"],"ui_relevance":"update",
                "effects":[{"target":"clothing","operation":"extract_native_clothing"}],
                "conditional_effects":[{"when":{"slot_equals":{"slot":"area","values":["northside"]}},
                    "effects":[{"target":"location","values":{"place":{"slot":"area"}}}]}]
            }
        })).unwrap();
        let mut status = Status::default();
        status.apply(report, 2.0, 2.0);
        let card = status.card(2.0).unwrap();
        assert!(card
            .fields
            .iter()
            .any(|field| field.value == "上装 · 蓝色 · 大衣"
                && field
                    .subject
                    .as_ref()
                    .is_some_and(|subject| subject.label == "嫌犯 A")));
        assert!(card.fields.iter().any(|field| field.value == "北区"));
    }

    #[test]
    fn a_prefixed_or_uppercase_rule_hash_still_identifies_the_call() {
        // The archives store the same hash with and without a 0x prefix.
        let document = json!({
            "category":"dispatch_central",
            "metadata_status":"verified_event",
            "confirmed":{
                "native_rule_hashes":["0x42F6722A"],
                "grammar_expansions":[{
                    "native_rule_hash":"0x6FF3AB17",
                    "native_rule_name":"dispatch: final suspect down"
                }]
            }
        });
        assert_eq!(report_of(&document).terminal, Some("追捕已结束"));
    }

    #[test]
    fn a_native_suspect_down_call_ends_the_pursuit() {
        let document = json!({
            "category":"dispatch_central",
            "metadata_status":"verified_event",
            "confirmed":{
                "native_rule_hashes":["42f6722a"],
                "grammar_expansions":[{
                    "native_rule_hash":"42f6722a",
                    "native_rule_name":"dispatch: one suspect down"
                }]
            }
        });
        let report = report_of(&document);
        assert_eq!(report.terminal, Some("追捕已结束"));
        assert!(report.facts.is_empty());
    }

    #[test]
    fn a_suspect_down_rule_with_a_foreign_association_is_not_terminal() {
        // A document can carry several native associations; one unrelated rule
        // means this is not a clean suspect-down call.
        let document = json!({
            "category":"dispatch_central",
            "metadata_status":"verified_event",
            "confirmed":{
                "native_rule_hashes":["42f6722a","deadbeef"],
                "grammar_expansions":[{
                    "native_rule_hash":"42f6722a",
                    "native_rule_name":"dispatch: one suspect down"
                }]
            }
        });
        let report = report_of(&document);
        assert!(report.terminal.is_none());

        let other = json!({
            "category":"dispatch_central",
            "metadata_status":"verified_event",
            "confirmed":{
                "grammar_expansions":[{"native_rule_name":"dispatch: officer down"}]
            }
        });
        assert!(report_of(&other).terminal.is_none());
        // The rule only counts for dispatch central, not a heli or patrol unit.
        let heli = json!({
            "category":"dispatch_heli",
            "metadata_status":"verified_event",
            "confirmed":{
                "grammar_expansions":[{"native_rule_name":"dispatch: final suspect down"}]
            }
        });
        assert!(report_of(&heli).terminal.is_none());
    }

    #[test]
    fn a_native_dispatch_rule_renders_one_support_line() {
        let document = json!({
            "category":"dispatch_central",
            "metadata_status":"verified_event",
            "confirmed":{
                "utterance_en":"Air unit is returning to base.",
                "grammar_expansions":[{"native_rule_name":"dispatch: air unit return to base"}]
            }
        });
        let mut status = Status::default();
        status.apply(report_of(&document), 4.0, 4.0);
        let card = status.card(5.0).unwrap();
        assert!(card
            .fields
            .iter()
            .any(|field| field.kind == CardFieldKind::Support && field.value == "空中单位返航中"));
    }

    #[test]
    fn a_bare_mention_of_a_unit_writes_no_support_fact() {
        let document = json!({
            "category":"dispatch_central",
            "metadata_status":"verified_event",
            "confirmed":{
                "utterance_en":"SWAT is at the bank.",
                "grammar_expansions":[{"native_rule_name":"dispatch: swat units to location"}]
            }
        });
        let mut status = Status::default();
        status.apply(report_of(&document), 4.0, 4.0);
        assert!(status.card(5.0).is_none_or(|card| card
            .fields
            .iter()
            .all(|field| field.kind != CardFieldKind::Support)));
    }

    #[test]
    fn a_native_rule_naming_two_units_adds_no_support_line() {
        let document = json!({
            "category":"dispatch_central",
            "metadata_status":"verified_event",
            "confirmed":{
                "utterance_en":"SWAT and EMT are en route.",
                "grammar_expansions":[
                    {"native_rule_name":"dispatch: swat units to location"},
                    {"native_rule_name":"dispatch: emt to location"}
                ]
            }
        });
        let mut status = Status::default();
        status.apply(report_of(&document), 4.0, 4.0);
        assert!(status.card(5.0).is_none_or(|card| card
            .fields
            .iter()
            .all(|field| field.kind != CardFieldKind::Support)));
    }

    #[test]
    fn older_catalog_requires_matching_reviewed_branch_for_contextual_fact() {
        let mut doc = json!({
            "category":"dispatch_central",
            "metadata_status":"verified_event",
            "confirmed":{
                "native_rule_hashes":["abc123"],
                "grammar_expansions":[{"native_rule_name":"commentary: suspect armed with rpg"}]
            },
            "ui_annotation":{
                "schema_version":1,"review_status":"accepted","review_policy":"single_agent",
                "reviewers":["reviewer"],"review_refs":["native:archive:abc123:0"],
                "ui_relevance":"update","effects":[],
                "contextual_effects":[
                    {"target":"threat","values":{"label":"重武器","certainty":"confirmed"}},
                    {"target":"location","values":{"place":"无关联片段"}}
                ]
            }
        });
        let report = Report::from_document(&doc).unwrap();
        assert_eq!(report.facts.len(), 1);
        assert_eq!(report.facts[0].target, "threat");
        doc["ui_annotation"]["review_refs"] = json!(["native:archive:wrong:0"]);
        assert!(Report::from_document(&doc).unwrap().facts.is_empty());
    }

    #[test]
    fn individual_retractions_and_contacts_do_not_clear_the_whole_pursuit() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"visual","values":{"state":"visual","observerId":"air_1"}},
                {"target":"visual","values":{"state":"visual","observerId":"ground_1"}},
                {"target":"threat","values":{"certainty":"confirmed","armed":true}},
                {"target":"tracker","values":{"state":"active"}}
            ])),
            10.0,
            10.0,
        );
        status.apply(
            reviewed(json!([
                {"target":"visual","values":{"state":"lost","observerId":"ground_1"}},
                {"target":"clear","operation":"clear","values":{"scope":["threat"]}}
            ])),
            15.0,
            16.0,
        );
        let card = status.card(16.0).unwrap();
        assert_eq!(card.heading, "警方发现目标");
        assert!(card
            .fields
            .iter()
            .any(|field| field.kind == CardFieldKind::Tracker));
        assert!(!card
            .fields
            .iter()
            .any(|field| field.kind == CardFieldKind::Threat));
        status.apply(Report::standdown("追捕已结束"), 20.0, 20.0);
        status.apply(
            reviewed(json!([
                {"target":"tracker","values":{"state":"restored"}}
            ])),
            19.0,
            22.0,
        );
        let card = status.card(22.0).unwrap();
        assert_eq!(card.heading, "追捕已结束");
        assert!(card.fields.is_empty());
    }

    /// 部署行按 SUPPORT_LIFE 收口，但整张卡不能跟着空掉。
    #[test]
    fn a_card_with_only_a_deployment_row_stays_on_screen_and_keeps_its_clock() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"deployment","values":{"unit":"空中单位","stage":"returning"}}
            ])),
            10.0,
            10.0,
        );
        let fresh = status
            .card(12.0)
            .expect("the deployment row is on the card");
        assert_eq!(fresh.fields.len(), 1);
        assert_eq!(fresh.fields[0].kind, CardFieldKind::Support);
        assert_eq!(fresh.fields[0].age, Some(0));
        // 收口之后行还在：内容不变，时间列继续走。
        let later = status
            .card(50.0)
            .expect("the card does not vanish with the deployment row");
        assert_eq!(later.fields.len(), 1);
        assert_eq!(later.fields[0].kind, CardFieldKind::Support);
        assert_eq!(later.fields[0].age, Some(40));
        // 没有阶段行时卡头是通用总结，它的时间取最新一条事实。
        assert_eq!(later.heading, "警情动态");
        assert_eq!(later.heading_age, Some(40));
    }

    #[test]
    fn generic_audio_does_not_extend_pursuit_or_clear_a_completed_card() -> Result<()> {
        let mut status = Status::default();
        status.observe(None, "unknown-report", 1.0, 1.2, || unreachable!())?;
        // 方案 V2 §5.2 / D12：一句没有有效事实的播报不撑卡，也不占时间列。
        assert!(status.card(1.2).is_none());
        assert!(status.card(12.0).is_none());

        status.set_idle_seconds(12);
        status.apply(
            reviewed(json!([{"target":"wantedPhase","values":{"state":"pursuit","level":2}}])),
            12.0,
            12.1,
        );
        status.observe(
            None,
            "unknown-during-pursuit",
            15.0,
            15.1,
            || unreachable!(),
        )?;
        assert_eq!(status.card(23.9).unwrap().heading, "目视追捕");
        // 星级还在就不按 idle 收起，等 standdown 才消失。
        assert!(status.card(24.0).is_some());
        assert!(status.card(60.0).is_some());

        status.observe(None, "standdown", 28.0, 28.1, || unreachable!())?;
        status.apply(Report::standdown("各单位撤回"), 28.0, 28.1);
        assert_eq!(status.card(32.0).unwrap().heading, "各单位撤回");
        // 结束通告也一直留着，直到下一条警频进来改写它。
        assert_eq!(status.card(33.2).unwrap().heading, "各单位撤回");
        status.observe(None, "another-report", 34.0, 34.2, || unreachable!())?;
        status.observe(None, "delayed-old-report", 27.0, 35.0, || unreachable!())?;
        // 一句没有有效事实的播报不会把结束摘要洗掉（需求 §5.2）。
        assert_eq!(status.card(36.0).unwrap().heading, "各单位撤回");
        Ok(())
    }

    #[test]
    fn status_card_uses_structured_facts_without_repeating_dispatch_text() {
        let mut status = Status::default();
        let spoken = "各单位注意，目标可能在旧码头。";
        let report = Report::from_document(&json!({
            "category": "dispatch_central",
            "metadata_status": "verified_speech_context",
            "semantic_annotation": { "meaning_zh": spoken }
        }))
        .unwrap();
        status.apply(report, 1.0, 1.1);
        assert!(status.card(1.1).is_none());

        let report = Report::from_document(&json!({
            "category": "dispatch_central",
            "ui_annotation": {
                "review_status": "accepted",
                "review_policy": "single_agent",
                "reviewers": ["reviewer"],
                "ui_relevance": "update",
                "effects": [
                    { "target": "visual", "values": { "state": "lost" } },
                    { "target": "location", "values": { "place": "旧码头" } }
                ]
            },
            "source_interpretation": { "meaning_zh": spoken }
        }))
        .unwrap();
        status.apply(report, 2.0, 2.1);
        let card = status.card(2.1).unwrap();
        assert_eq!(card.heading, "失去目视");
        assert_eq!(
            card.fields,
            [CardField {
                stale: false,
                slot: "known".into(),
                kind: CardFieldKind::Location,
                value: "旧码头".into(),
                age: Some(0),
                subject: None,
                observed_at_us: 2_000_000,
                reported: false,
                muted: false,
            }]
        );
    }

    /// 播音写了「最后目击 · 屋顶」，玩家开车过去也不会在那儿找到人。
    #[test]
    fn a_place_too_small_to_drive_to_never_reaches_the_card() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"location","values":{"place":"屋顶","role":"last_seen"}},
                {"target":"location","values":{"place":"北桥","role":"police_search_area"}}
            ])),
            10.0,
            10.0,
        );
        let card = status.card(11.0).expect("card");
        let text: Vec<&str> = card
            .fields
            .iter()
            .map(|field| field.value.as_str())
            .collect();
        assert!(text.iter().any(|line| line.contains("北桥")), "{text:?}");
        assert!(!text.iter().any(|line| line.contains("屋顶")), "{text:?}");
    }

    /// 跟丢之后又看见，卡上写的应该是「重新发现」，不是第一次发现。
    #[test]
    fn seeing_the_suspect_again_after_losing_them_reads_as_a_regain() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"visual","values":{"state":"visual","targetKind":"person"}}
            ])),
            10.0,
            10.0,
        );
        status.apply(
            reviewed(json!([
                {"target":"visual","values":{"state":"lost","observerScope":"all"}}
            ])),
            14.0,
            10.0,
        );
        status.apply(
            reviewed(json!([
                {"target":"visual","values":{"state":"visual","targetKind":"person"}}
            ])),
            18.0,
            10.0,
        );
        let card = status.card(19.0).expect("card");
        assert_eq!(card.heading, "警方重新发现目标");
    }

    /// 「嫌犯挥刀扑上来」这类近战规则本身就说明他手上有利器。
    #[test]
    fn a_melee_call_reads_as_armed_and_puts_eyes_on_the_suspect() {
        let document = json!({
            "category":"dispatch_central",
            "metadata_status":"verified_event",
            "confirmed":{
                "utterance_en":"Suspect is attacking officers with a knife!",
                "native_rule_hashes":["2fc5c9b8"],
                "grammar_expansions":[{"native_rule_name":"dispatch: suspect melee attack"}]
            },
            "ui_annotation": null
        });
        let mut status = Status::default();
        status.apply(report_of(&document), 10.0, 10.0);
        let card = status.card(11.0).expect("card");
        let text: Vec<&str> = card
            .fields
            .iter()
            .map(|field| field.value.as_str())
            .collect();
        assert!(
            text.iter().any(|line| line.contains("确认持械")),
            "{text:?}"
        );
        assert_eq!(card.heading, "警方发现目标");
    }

    /// 嫌犯已经冲过路障，那张「路障 · 已部署」不能再挂着。
    #[test]
    fn a_suspect_through_the_roadblock_clears_the_roadblock_row() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"deployment","values":{"unit":"路障","stage":"arrived"}}
            ])),
            10.0,
            10.0,
        );
        assert!(status
            .card(11.0)
            .expect("card")
            .fields
            .iter()
            .any(|field| field.value.contains("路障")));
        let document = json!({
            "category":"dispatch_central",
            "metadata_status":"verified_event",
            "confirmed":{
                "utterance_en":"Suspect ran through the roadblock!",
                "grammar_expansions":[{"native_rule_name":"dispatch: suspect runs through roadblock"}]
            },
            "ui_annotation": null
        });
        status.apply(report_of(&document), 14.0, 10.0);
        let text: Vec<String> = status
            .card(15.0)
            .map(|card| {
                card.fields
                    .iter()
                    .map(|field| field.value.clone())
                    .collect()
            })
            .unwrap_or_default();
        assert!(!text.iter().any(|line| line.contains("路障")), "{text:?}");
    }

    /// 「他一直在跟着我们」这类台词被标成纯字幕，但句子本身说明警员看得见他。
    #[test]
    fn a_following_line_marked_caption_only_still_puts_eyes_on_the_suspect() {
        let document = json!({
            "category": "dispatch_central",
            "ui_annotation": {
                "review_status": "accepted",
                "review_policy": "single_agent",
                "reviewers": ["reviewer"],
                "ui_relevance": "caption_only",
                "review_refs": ["speech:002158"],
                "effects": []
            }
        });
        let mut status = Status::default();
        status.apply(report_of(&document), 10.0, 10.0);
        let card = status.card(11.0).expect("card");
        assert_eq!(card.heading, "警方发现目标");
    }

    /// 「他刚才一直缠着我们」是接触，不是目击：点亮的是已知外貌。
    #[test]
    fn a_contact_line_lights_the_known_appearance_badge() {
        let document = json!({
            "category": "dispatch_central",
            "ui_annotation": {
                "review_status": "accepted",
                "review_policy": "single_agent",
                "reviewers": ["reviewer"],
                "ui_relevance": "update",
                "review_refs": ["speech:000459"],
                "effects": [{"target":"location","values":{"place":"北桥"}}]
            }
        });
        let mut status = Status::default();
        status.apply(report_of(&document), 10.0, 10.0);
        let card = status.card(11.0).expect("card");
        let text: Vec<&str> = card
            .fields
            .iter()
            .map(|field| field.value.as_str())
            .collect();
        assert!(
            text.iter().any(|line| line.contains("已知外貌")),
            "{text:?}"
        );
    }

    /// 同一句明说「看不见」时不能再补目视，否则卡片会反过来说「发现了」。
    #[test]
    fn a_following_line_that_also_says_lost_is_left_alone() {
        let document = json!({
            "category": "dispatch_central",
            "ui_annotation": {
                "review_status": "accepted",
                "review_policy": "single_agent",
                "reviewers": ["reviewer"],
                "ui_relevance": "update",
                "review_refs": ["speech:002158"],
                "effects": [{"target":"visual","values":{"state":"lost"}}]
            }
        });
        let mut status = Status::default();
        status.apply(report_of(&document), 10.0, 10.0);
        let card = status.card(11.0).expect("card");
        assert_ne!(card.heading, "警方发现目标");
    }

    fn fact(target: &str, pairs: &[(&str, &str)]) -> Fact {
        Fact {
            target: target.into(),
            operation: "set".into(),
            values: pairs
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect(),
        }
    }

    /// D19：两条候选各自只对上半个载具时不能凭顺序挑一条——这是歧义。
    #[test]
    fn two_half_matching_vehicles_are_not_guessed() {
        let left = [fact(
            "mobility",
            &[("model", "轿车"), ("colorLabel", "蓝色")],
        )];
        let right = [
            fact("mobility", &[("model", "轿车")]),
            fact("mobility", &[("colorLabel", "蓝色")]),
        ];
        assert!(common_facts(&left, &right).is_empty());
    }

    /// 只有一个候选能配对时照旧合并：只保留两边同值的字段。
    #[test]
    fn the_single_matching_candidate_still_merges() {
        let left = [fact(
            "mobility",
            &[("model", "轿车"), ("colorLabel", "蓝色")],
        )];
        let right = [fact(
            "mobility",
            &[
                ("model", "轿车"),
                ("colorLabel", "蓝色"),
                ("mode", "vehicle"),
            ],
        )];
        let merged = common_facts(&left, &right);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].value("model"), "轿车");
        assert_eq!(merged[0].value("colorLabel"), "蓝色");
        // 只在一侧出现的字段不算共识。
        assert!(merged[0].value("mode").is_empty());
    }

    /// D17：警频字幕不再给事实续期。一条播报在屏上多久、重播几遍，
    /// 都不改变事实的年龄——卡片只跟着事实自己的生命周期走。
    #[test]
    fn an_active_broadcast_no_longer_extends_any_fact() {
        let mut status = Status::default();
        let mut report = reviewed(json!([
            {"target":"deployment","values":{"unit":"空中单位","stage":"en_route"}}
        ]));
        report.asset_id = "a1".into();
        status.apply(report, 100.0, 100.0);
        let before = status.card(101.0).expect("card");
        // 同一条播报一直"在屏上"：没有任何接口可以拿它去改事实的年龄了。
        let later = status.card(140.0).expect("card");
        assert_eq!(before.fields.len(), later.fields.len());
        assert!(
            later
                .fields
                .iter()
                .all(|field| field.age.is_some_and(|age| age >= 39)),
            "support rows age with their own clock"
        );
    }

    #[test]
    fn re_reporting_the_same_fact_moves_the_report_clock_but_not_the_change_clock() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([{"target":"location","values":{"place":"北桥"}}])),
            100.0,
            100.0,
        );
        let key = status.facts.fields.keys().next().cloned().expect("fact");
        let first = status.facts.fields[&key].clone();
        status.apply(
            reviewed(json!([{"target":"location","values":{"place":"北桥"}}])),
            110.0,
            110.0,
        );
        let same = status.facts.fields[&key].clone();
        assert_eq!(same.revision, first.revision, "same text is not an edit");
        assert_eq!(same.last_changed_at, first.last_changed_at);
        assert_eq!(same.first_seen_at, first.first_seen_at);
        assert!(
            same.last_reported_at >= 110.0,
            "a reminder is still a report: {}",
            same.last_reported_at
        );
        status.apply(
            reviewed(json!([{"target":"location","values":{"place":"东码头"}}])),
            120.0,
            120.0,
        );
        let changed = status.facts.fields[&key].clone();
        assert_eq!(changed.revision, first.revision + 1);
        assert_eq!(changed.last_changed_at, 120.0);
    }

    #[test]
    fn a_movement_note_expires_before_the_vehicle_it_belongs_to() {
        // 方案 V2 §D03：瞬时动作 20 秒就到点，车的颜色/型号留到 60 秒。
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"pursuit","level":3}},
                {"target":"mobility","values":{"model":"Benefactor","colorKey":"black","movementDetail":"沿街步行"}}
            ])),
            100.0,
            100.0,
        );
        let early = status.card(119.9).expect("card while the note is fresh");
        assert!(
            early
                .fields
                .iter()
                .any(|field| field.value.contains("沿街步行")),
            "19.9 s in the note is still there: {:?}",
            early
                .fields
                .iter()
                .map(|field| &field.value)
                .collect::<Vec<_>>()
        );
        let late = status.card(120.5).expect("card stays up");
        assert!(
            !late
                .fields
                .iter()
                .any(|field| field.value.contains("沿街步行")),
            "past 20 s the note is gone: {:?}",
            late.fields
                .iter()
                .map(|field| &field.value)
                .collect::<Vec<_>>()
        );
        assert!(
            late.fields
                .iter()
                .any(|field| field.value.contains("black")),
            "but the vehicle stays: {:?}",
            late.fields
                .iter()
                .map(|field| &field.value)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn restating_the_same_thing_moves_the_report_clock_but_not_the_change_clock() {
        // 方案 V2 §D08：同一件事再说一遍，只推 last_reported_at / revision 不变。
        let mut status = Status::default();
        status.apply(
            reviewed(
                json!([{"target":"mobility","values":{"model":"Benefactor","colorKey":"black"}}]),
            ),
            100.0,
            100.0,
        );
        let first = status
            .facts
            .fields
            .values()
            .next()
            .cloned()
            .expect("one field");
        status.apply(
            reviewed(
                json!([{"target":"mobility","values":{"model":"Benefactor","colorKey":"black"}}]),
            ),
            130.0,
            130.0,
        );
        let again = status
            .facts
            .fields
            .values()
            .next()
            .cloned()
            .expect("one field");
        assert_eq!(
            again.revision, first.revision,
            "same meaning is not an edit"
        );
        assert_eq!(again.last_changed_at, first.last_changed_at);
        assert!(
            again.last_reported_at >= 130.0,
            "a restatement is still a report: {}",
            again.last_reported_at
        );
        status.apply(
            reviewed(
                json!([{"target":"mobility","values":{"model":"Benefactor","colorKey":"red"}}]),
            ),
            140.0,
            140.0,
        );
        let changed = status
            .facts
            .fields
            .values()
            .next()
            .cloned()
            .expect("one field");
        assert_eq!(changed.revision, first.revision + 1);
    }

    /// 方案 V2 §10 案例 B：只通报方向也能单独成行；方向先过期，
    /// 地点和载具继续留着（方向不该绑住它们，也不该被地点刷新带长）。
    #[test]
    fn case_b_a_bare_direction_leaves_before_the_place_and_the_vehicle() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"location","values":{"role":"last_seen","place":"显化水库"}},
                {"target":"mobility","values":{"colorLabel":"深蓝色","model":"绝致刺刑官"}},
                {"target":"location","values":{"role":"suspect_travel_direction","direction":"向北"}}
            ])),
            5.0,
            5.0,
        );
        let early = status.card(10.0).unwrap();
        let text = early
            .sections()
            .into_iter()
            .flat_map(|section| section.lines)
            .map(|line| line.text)
            .collect::<Vec<_>>();
        assert!(text.iter().any(|line| line == "通报方向：向北"), "{text:?}");
        assert!(
            text.iter().any(|line| line.contains("显化水库")),
            "{text:?}"
        );
        assert!(
            text.iter().any(|line| line.contains("绝致刺刑官")),
            "{text:?}"
        );

        // t=26：方向已经过了 20 秒的收口窗口，地点与载具仍在。
        let late = status.card(26.0).unwrap();
        let text = late
            .sections()
            .into_iter()
            .flat_map(|section| section.lines)
            .map(|line| line.text)
            .collect::<Vec<_>>();
        assert!(
            text.iter().all(|line| !line.contains("通报方向")),
            "{text:?}"
        );
        assert!(
            text.iter().any(|line| line.contains("显化水库")),
            "{text:?}"
        );
        assert!(
            text.iter().any(|line| line.contains("绝致刺刑官")),
            "{text:?}"
        );
    }

    #[test]
    fn a_travel_direction_leaves_the_card_when_its_window_closes() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"pursuit","level":3}},
                {"target":"location","values":{"place":"北桥","role":"suspect_travel_direction"}}
            ])),
            100.0,
            100.0,
        );
        let early = status.card(110.0).expect("card while the lead is fresh");
        assert!(
            early
                .fields
                .iter()
                .any(|field| field.value.contains("北桥")),
            "a 10-second-old travel direction is still worth showing: {:?}",
            early
                .fields
                .iter()
                .map(|field| &field.value)
                .collect::<Vec<_>>()
        );
        let late = status
            .card(125.0)
            .expect("card stays up while the pursuit is on");
        assert!(
            !late.fields.iter().any(|field| field.value.contains("北桥")),
            "a 25-second-old travel direction should be gone: {:?}",
            late.fields
                .iter()
                .map(|field| &field.value)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn an_aged_fact_is_marked_stale_while_a_fresh_one_is_not() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"pursuit","level":3}},
                {"target":"location","values":{"place":"北桥","role":"reported"}}
            ])),
            100.0,
            100.0,
        );
        let fresh = status.card(110.0).expect("card");
        assert!(
            !fresh.fields.iter().any(|field| field.stale),
            "a ten-second-old place is not history yet"
        );
        let old = status
            .card(140.0)
            .expect("card stays while the pursuit is on");
        assert!(
            old.fields.iter().any(|field| field.stale),
            "a forty-second-old place is history: {:?}",
            old.fields
                .iter()
                .map(|field| &field.value)
                .collect::<Vec<_>>()
        );
    }

    // ---- 方案 V3 批次 1 回归（T03–T07）----

    /// T03：方向有自己的时钟——20 秒整隐藏方向，地点照旧。
    #[test]
    fn a_direction_expires_on_its_own_clock() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"pursuit","level":3}},
                {"target":"location","values":{
                    "place":"显化水库","role":"reported",
                    "direction":"向北"
                }}
            ])),
            100.0,
            100.0,
        );
        let before = status.card(119.999).expect("card");
        assert!(
            before
                .fields
                .iter()
                .any(|field| field.value.contains("向北")),
            "a direction is still readable a moment before its window closes: {:?}",
            before
                .fields
                .iter()
                .map(|field| &field.value)
                .collect::<Vec<_>>()
        );
        let after = status.card(120.0).expect("card");
        assert!(
            !after
                .fields
                .iter()
                .any(|field| field.value.contains("向北")),
            "the direction is gone once its own window closes: {:?}",
            after
                .fields
                .iter()
                .map(|field| &field.value)
                .collect::<Vec<_>>()
        );
        assert!(
            after
                .fields
                .iter()
                .any(|field| field.value.contains("显化水库")),
            "the place survives the direction: {:?}",
            after
                .fields
                .iter()
                .map(|field| &field.value)
                .collect::<Vec<_>>()
        );
    }

    /// T04：地点重新确认不会把旧方向带回来（方向与地点各走各的时钟）。
    #[test]
    fn a_place_reconfirmation_does_not_revive_the_direction() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"pursuit","level":3}},
                {"target":"location","values":{
                    "place":"显化水库","role":"reported",
                    "direction":"向北"
                }}
            ])),
            100.0,
            100.0,
        );
        status.apply(
            reviewed(json!([
                {"target":"location","values":{"place":"显化水库","role":"reported"}}
            ])),
            110.0,
            110.0,
        );
        let card = status.card(121.0).expect("card");
        assert!(
            !card.fields.iter().any(|field| field.value.contains("向北")),
            "a fresh place does not refresh the direction: {:?}",
            card.fields
                .iter()
                .map(|field| &field.value)
                .collect::<Vec<_>>()
        );
    }

    /// T05：瞬时动作到期只带走动作，车型和颜色留着。
    #[test]
    fn an_instant_action_leaves_the_car_alone() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"pursuit","level":3}},
                {"target":"mobility","values":{
                    "mode":"vehicle","model":"红色经典跑车",
                    "colorLabel":"红色","movementDetail":"向北行驶"
                }}
            ])),
            100.0,
            100.0,
        );
        let before = status.card(119.999).expect("card");
        assert!(
            before
                .fields
                .iter()
                .any(|field| field.value.contains("向北行驶")),
            "the action is still there a moment before it expires"
        );
        let after = status.card(120.0).expect("card");
        assert!(
            !after
                .fields
                .iter()
                .any(|field| field.value.contains("向北行驶")),
            "the action is gone after twenty seconds: {:?}",
            after
                .fields
                .iter()
                .map(|field| &field.value)
                .collect::<Vec<_>>()
        );
        assert!(
            after
                .fields
                .iter()
                .any(|field| field.value.contains("红色经典跑车")),
            "the car is still there: {:?}",
            after
                .fields
                .iter()
                .map(|field| &field.value)
                .collect::<Vec<_>>()
        );
    }

    /// T07：结束摘要进检查点，重放旧报告不会把「追捕已结束」洗掉。
    #[test]
    fn the_end_of_a_pursuit_keeps_its_summary() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"pursuit","level":3}},
                {"target":"location","values":{"place":"大鹅礁岛","role":"reported"}}
            ])),
            100.0,
            100.0,
        );
        assert!(status.end_pursuit(110.0));
        let card = status.card(120.0).expect("card");
        assert_eq!(
            card.heading, "追捕已结束",
            "the end summary stays on the card"
        );
        assert!(
            !card
                .fields
                .iter()
                .any(|field| field.value.contains("大鹅礁岛")),
            "the old facts do not come back with the summary: {:?}",
            card.fields
                .iter()
                .map(|field| &field.value)
                .collect::<Vec<_>>()
        );
    }

    /// T08：语义不变的重新确认不产生新修订号，来源实质变化才产生。
    #[test]
    fn a_reconfirmation_without_a_change_keeps_the_revision() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"pursuit","level":3}},
                {"target":"location","values":{"place":"显化水库","role":"reported"}}
            ])),
            100.0,
            100.0,
        );
        let before = status
            .facts
            .fields
            .keys()
            .filter(|key| key.target == "location")
            .count();
        assert_eq!(before, 1, "one place is stored");
        status.apply(
            reviewed(json!([
                {"target":"location","values":{"place":"显化水库","role":"reported"}}
            ])),
            130.0,
            130.0,
        );
        let (key, field) = status
            .facts
            .fields
            .iter()
            .find(|(key, _)| key.target == "location")
            .expect("the place is still stored");
        assert_eq!(key.detail, "known", "the place keeps its slot");
        assert_eq!(
            field.revision, 0,
            "the same words do not make a new revision"
        );
        // 来源实质变化才算内容变化（方案 V3 §04.2）。
        status.apply(
            reviewed(json!([
                {"target":"location","values":{
                    "place":"显化水库","role":"reported","source":"witness"
                }}
            ])),
            140.0,
            140.0,
        );
        let (_, field) = status
            .facts
            .fields
            .iter()
            .find(|(key, _)| key.target == "location")
            .expect("the place is still stored");
        assert_eq!(field.revision, 1, "a different source is a real change");
    }
    // ------------------------------------------------------------------
    // 方案 V3 §07：显示模型的数据快照（八组）
    // ------------------------------------------------------------------

    /// 把显示模型压成一段可比较的文本：标题、块、行、行内片段、时间槽。
    fn snapshot(card: &display_model::DisplayCard) -> String {
        let mut out = String::new();
        let heading = card
            .heading
            .spans
            .iter()
            .map(|span| span.text.as_str())
            .collect::<String>();
        out.push_str(&format!("标题：{heading}"));
        if let Some(time) = &card.heading.time {
            out.push_str(&format!(" [{}]", time.bucket_text));
        }
        out.push('\n');
        for block in &card.blocks {
            out.push_str(&format!("[{}]\n", block.kind.label()));
            for line in &block.lines {
                let text = line
                    .spans
                    .iter()
                    .map(|span| span.text.as_str())
                    .collect::<String>();
                match &line.time {
                    Some(time) => out.push_str(&format!("  {text} [{}]\n", time.bucket_text)),
                    None => out.push_str(&format!("  {text}\n")),
                }
            }
            for person in &block.people {
                out.push_str(&format!("  {}：\n", person.label));
                for line in &person.lines {
                    let text = line
                        .spans
                        .iter()
                        .map(|span| span.text.as_str())
                        .collect::<String>();
                    out.push_str(&format!("    {text}\n"));
                }
            }
        }
        out
    }

    fn display_of(effects: serde_json::Value, now: f64) -> String {
        let mut status = Status::default();
        let mut report = reviewed(effects);
        report.asset_id = "display_of".to_owned();
        status.apply(report, 100.0, 100.0);
        let card = status.display_card(now).expect("display card");
        snapshot(&card)
    }

    fn card_of(effects: serde_json::Value, now: f64) -> display_model::DisplayCard {
        let mut status = Status::default();
        let mut report = reviewed(effects);
        report.asset_id = "display_of".to_owned();
        status.apply(report, 100.0, 100.0);
        status.display_card(now).expect("display card")
    }

    /// 整张卡上的所有片段：标题、块内行、以及人物结构里的行（E11 之后人物也有结构）。
    fn all_spans(card: &display_model::DisplayCard) -> Vec<&display_model::DisplaySpan> {
        let mut spans: Vec<&display_model::DisplaySpan> = card.heading.spans.iter().collect();
        for block in &card.blocks {
            for line in &block.lines {
                spans.extend(line.spans.iter());
            }
            for person in &block.people {
                for line in &person.lines {
                    spans.extend(line.spans.iter());
                }
            }
        }
        spans
    }

    /// 整张卡上所有片段的（文字, 语气），按出现顺序。
    fn span_tones(card: &display_model::DisplayCard) -> Vec<(String, display_model::Tone)> {
        let mut spans: Vec<(String, display_model::Tone)> = Vec::new();
        for span in &card.heading.spans {
            spans.push((span.text.clone(), span.tone));
        }
        for block in &card.blocks {
            for line in &block.lines {
                for span in &line.spans {
                    spans.push((span.text.clone(), span.tone));
                }
            }
            for person in &block.people {
                for line in &person.lines {
                    for span in &line.spans {
                        spans.push((span.text.clone(), span.tone));
                    }
                }
            }
        }
        spans
    }

    fn has_span(card: &display_model::DisplayCard, text: &str, tone: display_model::Tone) -> bool {
        span_tones(card)
            .iter()
            .any(|(found, found_tone)| found == text && *found_tone == tone)
    }

    /// 方案 V4 §7.4 / E07：目击者说的持械不能冒充警方确认，颜色也不能是确认色。
    #[test]
    fn a_witness_weapon_report_is_written_as_a_witness_report() {
        let card = card_of(
            json!([{
                "target":"threat",
                "values":{"armed":"true","certainty":"confirmed","source":"witness"}
            }]),
            105.0,
        );
        assert!(has_span(
            &card,
            "目击者报告持械",
            display_model::Tone::ThreatPossible
        ));
    }

    /// 同一件事由警方自己确认时才用最重的红。
    #[test]
    fn a_police_confirmed_weapon_report_keeps_the_red() {
        let card = card_of(
            json!([{
                "target":"threat",
                "values":{"armed":"true","certainty":"confirmed","source":"officer"}
            }]),
            105.0,
        );
        assert!(has_span(
            &card,
            "确认持械",
            display_model::Tone::ThreatConfirmed
        ));
    }

    /// §7.4：明确否定要写成「未发现武器」，不能沿用任何威胁色。
    #[test]
    fn a_cleared_weapon_report_says_no_weapon_was_found() {
        let card = card_of(
            json!([{"target":"threat","values":{"armed":"false","source":"officer"}}]),
            105.0,
        );
        assert!(has_span(
            &card,
            "未发现武器",
            display_model::Tone::Secondary
        ));
        assert!(!span_tones(&card).iter().any(|(_, tone)| matches!(
            tone,
            display_model::Tone::ThreatConfirmed
                | display_model::Tone::ThreatPossible
                | display_model::Tone::ThreatHistorical
        )));
    }

    /// §7.4 / §06：过期不是失效——载具仍说得出型号和颜色，但改口「最后已知」。
    #[test]
    fn a_stale_vehicle_becomes_a_last_known_vehicle() {
        let fresh = card_of(
            json!([{
                "target":"mobility",
                "values":{"model":"经典跑车","colorLabel":"红色","mode":"car"}
            }]),
            105.0,
        );
        assert!(has_span(&fresh, "驾驶", display_model::Tone::Primary));

        let stale = card_of(
            json!([{
                "target":"mobility",
                "values":{"model":"经典跑车","colorLabel":"红色","mode":"car"}
            }]),
            165.0,
        );
        assert!(has_span(
            &stale,
            "最后已知载具：",
            display_model::Tone::Historical
        ));
        assert!(has_span(&stale, "红色", display_model::Tone::Historical));
        assert!(has_span(
            &stale,
            "经典跑车",
            display_model::Tone::Historical
        ));
    }

    /// 方案 V4 §07.2 / E03：方向过期后写「最后通报向北」，不再用现在时。
    #[test]
    fn a_stale_direction_becomes_a_last_report() {
        let fresh = card_of(
            json!([{
                "target":"location",
                "values":{"role":"suspect_travel_direction","direction":"向北"}
            }]),
            105.0,
        );
        assert!(has_span(
            &fresh,
            "通报方向：向北",
            display_model::Tone::Primary
        ));

        // fading(8, 15, 20)：16 秒时还看得见，但已经该按历史说话。
        let stale = card_of(
            json!([{
                "target":"location",
                "values":{"role":"suspect_travel_direction","direction":"向北"}
            }]),
            116.0,
        );
        assert!(has_span(
            &stale,
            "最后通报向北",
            display_model::Tone::Historical
        ));
    }

    /// §7.2 / E06：两名目标各有载具时，每行都要写清是谁的。
    ///
    /// 位置事实在数据模型里不按 `values.subjectId` 拆主体（同一个
    /// `(target, subject, detail)` 会被合并成一条），所以这里用载具验证主体归属。
    #[test]
    fn two_subjects_get_their_name_on_each_scene_line() {
        let card = card_of(
            json!([
                {"target":"mobility","values":{"mode":"car","model":"红色跑车","subjectId":"first"}},
                {"target":"mobility","values":{"mode":"motorcycle","model":"白色摩托车","subjectId":"second"}}
            ]),
            105.0,
        );
        let text = snapshot(&card);
        assert!(text.contains("嫌犯 A：驾驶红色跑车"), "{text}");
        assert!(text.contains("嫌犯 B：驾驶白色摩托车"), "{text}");
    }

    /// 只有一个目标时不必在每行前面重复名字（§7.2：单人明确时可省略）。
    #[test]
    fn a_single_subject_does_not_repeat_its_name_on_the_scene() {
        let card = card_of(
            json!([
                {"target":"location","values":{"role":"last_seen","place":"北桥"},"subjectId":"first"}
            ]),
            105.0,
        );
        let text = snapshot(&card);
        assert!(text.contains("最后目击位置：北桥"), "{text}");
        assert!(!text.contains("嫌犯 A："), "{text}");
    }

    #[test]
    fn an_old_sighting_and_a_last_known_place_do_not_share_a_label() {
        // 现场回放（2.36.0）：卡片上同时出现「最后已知位置：埃内斯托典当行」
        // （已知地点老化）和「最后已知位置：汉森航空公司」（历史槽位，
        // role=last_seen），两行同名。历史槽位改叫「最后目击位置」。
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"location","values":{"role":"last_seen","place":"汉森航空公司"}},
                {"target":"location","values":{"role":"observed","place":"埃内斯托典当行"}}
            ])),
            10.0,
            10.0,
        );
        let fresh = display_card_text(&status.display_card(12.0).unwrap());
        assert!(fresh.contains("最后目击位置：汉森航空公司"), "{fresh}");
        assert!(fresh.contains("埃内斯托典当行"), "{fresh}");

        // 已知地点老化后写「最后已知位置」，历史目击仍是「最后目击位置」。
        let aged = display_card_text(&status.display_card(50.0).unwrap());
        assert!(aged.contains("最后已知位置：埃内斯托典当行"), "{aged}");
        assert!(aged.contains("最后目击位置：汉森航空公司"), "{aged}");
        assert_eq!(
            aged.matches("最后已知位置").count(),
            1,
            "no two rows with the same label: {aged}"
        );
    }

    /// §07.3 / E05：人数摘要排在人物信息之前，且用「嫌犯」口径。
    #[test]
    fn the_group_summary_precedes_the_people() {
        let card = card_of(
            json!([
                {"target":"suspects","values":{"state":"multiple","count":"2"}},
                {"target":"appearance","values":{"demographics":"身高约180厘米"},"subjectId":"first"}
            ]),
            105.0,
        );
        let block = card
            .blocks
            .iter()
            .find(|block| block.kind == display_model::BlockKind::People)
            .expect("people block");
        let first = block
            .lines
            .first()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.text.as_str())
                    .collect::<String>()
            })
            .unwrap_or_default();
        assert_eq!(first, "2名嫌犯");
    }

    /// 只有 suspects、没有任何人物描述时，卡面也必须说得出来（§07.3）。
    #[test]
    fn a_group_summary_alone_still_renders() {
        let text = display_of(
            json!([{"target":"suspects","values":{"state":"multiple"}}]),
            105.0,
        );
        assert!(text.contains("多名嫌犯"), "{text}");
    }

    /// §06：分散状态过期后说「最后通报：嫌犯已分散」，而不是沿用现在时。
    #[test]
    fn a_split_group_turns_into_history_after_a_minute() {
        let fresh = display_of(
            json!([{"target":"suspects","values":{"state":"split"}}]),
            105.0,
        );
        assert!(fresh.contains("嫌犯已分散"), "{fresh}");
        let stale = card_of(
            json!([{"target":"suspects","values":{"state":"split"}}]),
            165.0,
        );
        assert!(has_span(
            &stale,
            "最后通报：嫌犯已分散",
            display_model::Tone::Historical
        ));
    }

    /// 方案 V4 §04.4：卡面要能说出"下一次什么时候会变"。
    ///
    /// 以前这个字段恒为 None，等于假装时间不会走；现在它要么给出下一次时间桶
    /// 跳动、要么给出下一次生命周期变化，两者取最早。
    /// 方案 V4 §7.5 / E08：事件行不能一律染成确认色。
    #[test]
    fn an_event_is_coloured_by_what_happened() {
        let down = card_of(
            json!([{"target":"majorEvent","values":{"kind":"officer_down","label":"警员倒地"}}]),
            105.0,
        );
        assert!(has_span(
            &down,
            "警员倒地",
            display_model::Tone::ThreatConfirmed
        ));

        let injured = card_of(
            json!([{"target":"majorEvent","values":{"kind":"officer_injured","label":"警员受伤"}}]),
            105.0,
        );
        assert!(has_span(
            &injured,
            "警员受伤",
            display_model::Tone::ThreatPossible
        ));
    }

    /// 方案 V4 §7.4 / E03：衣着全部过期时只说一句「衣着信息未更新」。
    #[test]
    fn stale_clothing_is_replaced_by_one_line() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"clothing","values":{"part":"top","colorLabel":"棕色","type":"开衫","subjectId":"first"}},
                {"target":"clothing","values":{"part":"bottom","colorLabel":"蓝色","type":"牛仔裤","subjectId":"first"}}
            ])),
            100.0,
            100.0,
        );
        // 后面还有一次有效更新：整轮不会因为 120 秒静默被清空，衣着自己的
        // 寿命照常走（60 秒变旧 / 120 秒历史，300 秒从事实仓库过期）。
        status.apply(
            reviewed(json!([{"target":"threat","values":{"label":"持械"}}])),
            150.0,
            150.0,
        );
        let card = status.display_card(250.0).expect("stale card");
        let text = snapshot(&card);
        assert!(text.contains("衣着信息未更新"), "{text}");
        assert!(!text.contains("棕色开衫"), "{text}");
        assert!(!text.contains("蓝色牛仔裤"), "{text}");
        assert!(has_span(
            &card,
            "衣着信息未更新",
            display_model::Tone::Historical
        ));
    }

    #[test]
    fn the_card_says_when_its_text_will_change_next() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"visual","values":{"state":"visual","subjectId":"first"}},
                {"target":"wantedPhase","values":{"state":"pursuit"}}
            ])),
            100.0,
            100.0,
        );
        let card = status.display_card(105.0).expect("display card");
        // 标题时间在 100 秒，105 秒时是「5秒前」，下一档（10秒前）在 110 秒；
        // 事实本身 15 秒后变旧（115 秒）——取最早的那个。
        assert_eq!(card.next_temporal_change_at, Some(110.0));
    }

    #[test]
    fn the_next_change_moves_on_with_the_clock() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"visual","values":{"state":"visual","subjectId":"first"}},
                {"target":"wantedPhase","values":{"state":"pursuit"}}
            ])),
            100.0,
            100.0,
        );
        // 125 秒时，标题已经走到「10秒前」这一档，下一档是 130 秒。
        let card = status.display_card(125.0).expect("display card");
        assert_eq!(card.next_temporal_change_at, Some(130.0));
    }

    // ------------------------------------------------------------------
    // 方案 V3 §07：八组数据快照
    // ------------------------------------------------------------------

    #[test]
    fn snapshot_one_a_sighting_while_the_chase_is_on() {
        let text = display_of(
            json!([
                {"target":"visual","values":{"state":"visual","subjectId":"first"}},
                {"target":"wantedPhase","values":{"state":"pursuit"}}
            ]),
            105.0,
        );
        assert_eq!(text, "标题：目视追捕 [5秒前]\n");
    }

    #[test]
    fn snapshot_two_the_vehicle_and_the_direction() {
        let text = display_of(
            json!([
                {"target":"mobility","values":{"mode":"car","model":"红色经典跑车","colorLabel":"红色","subjectId":"first"}},
                {"target":"location","values":{"role":"suspect_travel_direction","direction":"向北","subjectId":"first"}}
            ]),
            105.0,
        );
        // §07.2 / E10：同一主体、同一轮报告，方向并进载具同一行。
        assert_eq!(
            text,
            "标题：警情动态 [5秒前]\n[现场]\n  驾驶红色经典跑车 · 向北行驶\n"
        );
    }

    #[test]
    fn a_walking_direction_says_moving_not_driving() {
        let text = display_of(
            json!([
                {"target":"mobility","values":{"mode":"foot","subjectId":"first"}},
                {"target":"location","values":{"role":"suspect_travel_direction","direction":"向北","subjectId":"first"}}
            ]),
            105.0,
        );
        assert!(text.contains("向北移动"), "{text}");
        assert!(!text.contains("向北行驶"), "{text}");
    }

    #[test]
    fn a_direction_on_the_incident_site_stays_on_the_incident_line() {
        // role=incident 的地点带方向时 split_location 刻意不拆（那是案发地的方位，
        // 不是嫌犯动态）。方向配对只收 travel_direction：否则「事发地：典当城」
        // 会被整行并进载具行尾，只在载具后面剩一个方向。
        let text = display_of(
            json!([
                {"target":"mobility","values":{"mode":"car","model":"红色经典跑车","subjectId":"first"}},
                {"target":"location","values":{"role":"incident_site","place":"典当城","direction":"向北","subjectId":"first"}}
            ]),
            105.0,
        );
        assert!(text.contains("事发地：典当城"), "{text}");
        assert!(text.contains("驾驶红色经典跑车"), "{text}");
        assert!(!text.contains("· 向北行驶"), "{text}");
    }

    #[test]
    fn a_confirmed_threat_without_a_police_source_is_reported_not_confirmed() {
        let card = card_of(
            json!([{"target":"threat","values":{"certainty":"confirmed","weaponLabel":"手枪"}}]),
            105.0,
        );
        let text = snapshot(&card);
        assert!(text.contains("通报持械"), "{text}");
        assert!(!text.contains("确认持械"), "{text}");
    }

    #[test]
    fn a_stale_known_location_becomes_a_last_known_position() {
        let card = card_of(
            json!([{"target":"location","values":{"place":"北桥"},"subjectId":"first"}]),
            140.0,
        );
        assert!(has_span(
            &card,
            "最后已知位置：北桥",
            display_model::Tone::Historical
        ));
    }

    #[test]
    fn a_vehicle_and_direction_from_different_reports_stay_apart() {
        let mut status = Status::default();
        let mut vehicle = reviewed(json!([
            {"target":"mobility","values":{"mode":"car","model":"红色经典跑车","colorLabel":"红色","subjectId":"first"}}
        ]));
        vehicle.asset_id = "air-1".to_owned();
        let mut direction = reviewed(json!([
            {"target":"location","values":{"role":"suspect_travel_direction","direction":"向北","subjectId":"first"}}
        ]));
        direction.asset_id = "air-2".to_owned();
        status.apply(vehicle, 100.0, 100.0);
        status.apply(direction, 100.0, 100.0);
        let text = snapshot(&status.display_card(105.0).expect("display card"));
        assert!(!text.contains("·"), "{text}");
        assert!(text.contains("驾驶红色经典跑车"), "{text}");
        assert!(text.contains("向北"), "{text}");
    }

    #[test]
    fn a_paired_direction_keeps_its_own_fact_reference() {
        let card = card_of(
            json!([
                {"target":"mobility","values":{"mode":"car","model":"红色经典跑车","colorLabel":"红色","subjectId":"first"}},
                {"target":"location","values":{"role":"suspect_travel_direction","direction":"向北","subjectId":"first"}}
            ]),
            105.0,
        );
        let spans = all_spans(&card);
        let direction = spans
            .iter()
            .find(|span| span.text.contains("向北"))
            .expect("direction span");
        assert!(
            direction
                .fact_refs
                .iter()
                .any(|reference| reference.starts_with("location/")),
            "{:?}",
            direction.fact_refs
        );
        assert!(
            !direction
                .fact_refs
                .iter()
                .any(|reference| reference.starts_with("mobility/")),
            "{:?}",
            direction.fact_refs
        );
    }

    #[test]
    fn a_possible_direction_does_not_pair_with_a_confirmed_vehicle() {
        let mut status = Status::default();
        let mut report = reviewed(json!([
            {"target":"mobility","values":{"mode":"car","model":"红色经典跑车","subjectId":"first"}},
            {"target":"location","values":{"role":"suspect_travel_direction","direction":"向北","subjectId":"first","evidenceCertainty":"possible"}}
        ]));
        report.asset_id = "air-1".to_owned();
        status.apply(report, 100.0, 100.0);
        let text = snapshot(&status.display_card(105.0).expect("display card"));
        assert!(!text.contains("·"), "{text}");
    }

    #[test]
    fn a_component_change_only_moves_its_own_fragment() {
        let mut status = Status::default();
        let mut first = reviewed(json!([
            {"target":"mobility","values":{"mode":"car","model":"经典跑车","colorLabel":"红色","subjectId":"first"}}
        ]));
        first.asset_id = "air-1".to_owned();
        status.apply(first, 100.0, 100.0);
        let before = status.display_card(105.0).expect("display card");
        let mut second = reviewed(json!([
            {"target":"mobility","values":{"mode":"car","model":"经典跑车","colorLabel":"蓝色","subjectId":"first"}}
        ]));
        second.asset_id = "air-2".to_owned();
        status.apply(second, 105.0, 105.0);
        let after = status.display_card(106.0).expect("display card");
        let before_spans = all_spans(&before);
        let after_spans = all_spans(&after);
        let prefix_before = before_spans
            .iter()
            .find(|span| span.text == "驾驶")
            .expect("prefix before");
        let prefix_after = after_spans
            .iter()
            .find(|span| span.text == "驾驶")
            .expect("prefix after");
        assert_eq!(prefix_before.component, prefix_after.component);
        assert_eq!(
            prefix_before.component_revision,
            prefix_after.component_revision
        );
        let text_before = before_spans
            .iter()
            .find(|span| span.text.contains("跑车"))
            .expect("text before");
        let text_after = after_spans
            .iter()
            .find(|span| span.text.contains("跑车"))
            .expect("text after");
        assert!(text_after.component.contains("model"));
        assert_eq!(
            text_before.component_revision,
            text_after.component_revision
        );
        let color_before = before_spans
            .iter()
            .find(|span| span.text.contains("红色"))
            .expect("color before");
        let color_after = after_spans
            .iter()
            .find(|span| span.text.contains("蓝色"))
            .expect("color after");
        assert!(color_after.component.contains("color"));
        assert_ne!(
            color_before.component_revision,
            color_after.component_revision
        );
        assert_ne!(before.semantic_signature(), after.semantic_signature());
    }

    #[test]
    fn a_reconfirmed_component_and_aging_keep_the_component_revision() {
        let mut status = Status::default();
        let mut first = reviewed(json!([
            {"target":"mobility","values":{"mode":"car","model":"经典跑车","colorLabel":"红色","subjectId":"first"}}
        ]));
        first.asset_id = "air-1".to_owned();
        status.apply(first, 100.0, 100.0);
        let fresh = status.display_card(105.0).expect("fresh card");
        let aged = status.display_card(180.0).expect("aged card");
        let mut again = reviewed(json!([
            {"target":"mobility","values":{"mode":"car","model":"经典跑车","colorLabel":"红色","colorLabelUpdatedAt":180,"subjectId":"first"}}
        ]));
        again.asset_id = "air-2".to_owned();
        status.apply(again, 180.0, 180.0);
        let renewed = status.display_card(181.0).expect("renewed card");
        let revision_of = |card: &display_model::DisplayCard| -> u32 {
            all_spans(card)
                .into_iter()
                .find(|span| span.text.contains("跑车"))
                .expect("vehicle text")
                .component_revision
        };
        let revision = revision_of(&fresh);
        assert_eq!(revision, revision_of(&aged));
        assert_eq!(revision, revision_of(&renewed));
    }

    #[test]
    fn snapshot_three_an_officer_is_down() {
        let text = display_of(
            json!([{"target":"majorEvent","values":{"kind":"officer_down","label":"警员倒地"}}]),
            105.0,
        );
        assert_eq!(text, "标题：重大事件 [5秒前]\n[事件]\n  警员倒地\n");
    }

    /// 单一提醒来源：重大事件在整张卡上只出现一次。
    ///
    /// 渲染端以前还有一个 `police_alert` 独立窗口，把同一行当卡头标题再画一次；
    /// 那个横幅正好压在卡标题行上（banner y=154..242 对卡标题行 y=152..182），
    /// 屏幕上于是同时出现两个标题。现在事件只由卡内 Event 行承担（需求 §9、
    /// V3 §401）：6.5 秒满亮 → 淡出 → 30 秒隐藏，不再另开弹窗。
    #[test]
    fn a_major_event_is_written_once_on_the_card() {
        let card = card_of(
            json!([{"target":"majorEvent","values":{"kind":"officer_down","label":"警员倒地"}}]),
            105.0,
        );
        let hits = all_spans(&card)
            .into_iter()
            .filter(|span| span.text == "警员倒地")
            .count();
        assert_eq!(hits, 1, "重大事件在卡上只应出现一次");
        // 事件行仍是最重的确认红：醒目靠颜色和位置，不靠第二个窗口。
        assert!(has_span(
            &card,
            "警员倒地",
            display_model::Tone::ThreatConfirmed
        ));
    }

    /// 事件 30 秒过期收起后，改成标题下的「此前 · …」一行小字，不再占事件块。
    #[test]
    fn an_expired_event_collapses_into_a_note_under_the_heading() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"majorEvent","values":{"kind":"radio_report","label":"北岸大桥发生枪击"}}
            ])),
            100.0,
            100.0,
        );
        status.apply(
            reviewed(json!([{"target":"threat","values":{"label":"持械"}}])),
            125.0,
            125.0,
        );
        // 29 秒时事件仍在事件块里。
        let before = status.display_card(129.0).expect("event still visible");
        let before_text = snapshot(&before);
        assert!(before_text.contains("[事件]"), "{before_text}");
        assert!(!before_text.contains("此前"), "{before_text}");
        // 35 秒时事件已过期：事件块收起，标题下多一行灰蓝小字。
        let card = status.display_card(135.0).expect("display card");
        let text = snapshot(&card);
        assert!(text.contains("此前 · 北岸大桥发生枪击"), "{text}");
        assert!(!text.contains("[事件]"), "{text}");
        assert!(has_span(
            &card,
            "此前 · 北岸大桥发生枪击",
            display_model::Tone::Historical
        ));
    }

    /// 只剩事件一条时：过期后转「重大事件 · 已归档」，停 9 秒再收起。
    #[test]
    fn an_event_alone_goes_archived_then_disappears() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"majorEvent","values":{"kind":"radio_report","label":"北岸大桥发生枪击"}}
            ])),
            100.0,
            100.0,
        );
        let archived = status.display_card(132.0).expect("archived card");
        assert!(archived.is_archive_only());
        assert_eq!(archived.heading.spans[0].text, "重大事件 · 已归档");
        assert!(archived.blocks.iter().any(|block| {
            block.kind == display_model::BlockKind::Event
                && block.lines.iter().any(|line| {
                    line.spans
                        .iter()
                        .any(|span| span.text == "北岸大桥发生枪击")
                })
        }));
        assert_eq!(
            archived.seconds_until_temporal_change(),
            Some(7.0),
            "归档卡应停在 30+9 秒处收起"
        );
        assert!(status.display_card(138.0).is_some(), "归档停留期内应仍在");
        assert!(
            status.display_card(139.5).is_none(),
            "30+9 秒之后归档卡应收起"
        );
    }

    /// 事件过期后的「此前 · …」小字只活一分钟，到期自动消失并预约重绘。
    #[test]
    fn the_archived_event_note_expires_after_a_minute() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"majorEvent","values":{"kind":"radio_report","label":"北岸大桥发生枪击"}}
            ])),
            100.0,
            100.0,
        );
        status.apply(
            reviewed(json!([
                {"target":"appearance","values":{"subjectId":"first","attribute":"hair","description":"短发"}}
            ])),
            120.0,
            120.0,
        );
        let note = status.display_card(185.0).expect("card with note");
        assert!(snapshot(&note).contains("此前 · 北岸大桥发生枪击"));
        assert_eq!(note.next_temporal_change_at, Some(190.0));
        let gone = status.display_card(190.5).expect("card without note");
        assert!(!snapshot(&gone).contains("此前"), "{}", snapshot(&gone));
    }

    /// 结束摘要有自己的收起寿命（停留 10 秒），不再一直挂着或靠 120 秒静默。
    #[test]
    fn an_ended_summary_shows_a_collapse_deadline() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([{"target":"wantedPhase","values":{"state":"pursuit"}}])),
            100.0,
            100.0,
        );
        assert!(status.end_pursuit(105.0));
        let ended = status.display_card(106.0).expect("ended summary");
        assert_eq!(display_card_heading(&ended), "追捕已结束");
        assert!(ended.is_collapsing());
        assert_eq!(ended.collapse_at, Some(115.0));
        assert!(status.display_card(114.0).is_some());
        assert!(status.display_card(115.5).is_none(), "结束摘要到时应收起");

        let mut status = Status::default();
        status.apply(Report::standdown("各单位撤回"), 20.0, 20.0);
        let card = status.display_card(21.0).expect("standdown summary");
        assert_eq!(display_card_heading(&card), "各单位撤回");
        assert_eq!(card.collapse_at, Some(30.0));
        assert!(status.display_card(30.5).is_none());
    }

    /// 标题最短驻留：新状态来得太快时先停在旧标题上，到点再换。
    #[test]
    fn a_new_heading_waits_for_the_current_one_to_dwell() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"visual","values":{"state":"visual","subjectId":"first"}},
                {"target":"wantedPhase","values":{"state":"pursuit"}}
            ])),
            100.0,
            100.0,
        );
        let title = |card: &display_model::DisplayCard| -> String {
            card.heading
                .spans
                .iter()
                .map(|span| span.text.as_str())
                .collect()
        };
        let first = status.display_card(100.2).expect("first card");
        assert_eq!(title(&first), "目视追捕");
        // 0.4 秒后换了更热的状态：标题先不跳，等到 102.0（100.2 + 1.8）。
        status.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"heat"}}
            ])),
            100.6,
            100.6,
        );
        let held = status.display_card(101.0).expect("held card");
        assert_eq!(title(&held), "目视追捕", "新标题来得太快时应先驻留");
        assert_eq!(held.next_temporal_change_at, Some(102.0));
        let settled = status.display_card(102.1).expect("settled card");
        assert!(
            title(&settled).starts_with("区域警戒"),
            "{}",
            title(&settled)
        );
    }

    /// §7.5 / E15：目击者的话不能写成「确认持械」——来源比 `certainty` 更硬。
    #[test]
    fn snapshot_four_a_witness_reports_a_weapon() {
        let text = display_of(
            json!([{"target":"threat","values":{"certainty":"confirmed","source":"witness"}}]),
            105.0,
        );
        assert_eq!(text, "标题：警情动态 [5秒前]\n[威胁]\n  目击者报告持械\n");
    }

    #[test]
    fn a_monitor_weapon_report_names_the_monitor_as_its_source() {
        let card = card_of(
            json!([{
                "target":"threat",
                "values":{"armed":"true","certainty":"confirmed","source":"cctv"}
            }]),
            105.0,
        );
        assert!(has_span(
            &card,
            "监控报告持械",
            display_model::Tone::ThreatPossible
        ));
        assert!(!has_span(
            &card,
            "目击者报告持械",
            display_model::Tone::ThreatPossible
        ));
    }

    #[test]
    fn a_suspected_heavy_weapon_is_still_suspected() {
        let card = card_of(
            json!([{
                "target":"threat",
                "values":{"armed":"true","certainty":"possible","label":"重武装嫌犯"}
            }]),
            105.0,
        );
        assert!(has_span(&card, "疑似持械", display_model::Tone::Uncertain));
        assert!(!has_span(
            &card,
            "重武装嫌犯",
            display_model::Tone::ThreatConfirmed
        ));
    }

    #[test]
    fn a_stale_tracker_line_is_written_as_a_last_report() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([{"target":"tracker","values":{"state":"active"}}])),
            100.0,
            100.0,
        );
        let fresh = status.display_card(105.0).expect("fresh card");
        assert!(has_span(
            &fresh,
            "追踪器信号正常",
            display_model::Tone::Tracker
        ));
        // 后面还有别的有效更新，整轮不会在 120 秒静默时被清空；追踪器自己的
        // 寿命照常走（60/120/300）。
        status.apply(
            reviewed(json!([{"target":"threat","values":{"label":"持械"}}])),
            190.0,
            190.0,
        );
        let stale = status.display_card(250.0).expect("stale card");
        assert!(has_span(
            &stale,
            "上次通报：追踪器信号正常",
            display_model::Tone::Historical
        ));
    }

    #[test]
    fn a_stale_support_line_is_written_as_a_last_report() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"deployment","values":{"unit":"特警","stage":"on_scene"}}
            ])),
            100.0,
            100.0,
        );
        let fresh = snapshot(&status.display_card(105.0).expect("fresh card"));
        assert!(!fresh.contains("上次通报"), "{fresh}");
        // 后面还有别的有效更新，整轮不会在 120 秒静默时被清空；支援行自己的
        // 寿命照常走（已到场 60/120/300）。
        status.apply(
            reviewed(json!([{"target":"threat","values":{"label":"持械"}}])),
            190.0,
            190.0,
        );
        let stale = snapshot(&status.display_card(250.0).expect("stale card"));
        assert!(stale.contains("上次通报："), "{stale}");
        assert!(stale.contains("特警"), "{stale}");
    }

    #[test]
    fn snapshot_five_two_people() {
        let text = display_of(
            json!([
                {"target":"appearance","values":{"name":"马库斯","identityConfirmed":"true","subjectId":"first"}},
                {"target":"clothing","values":{"part":"top","colorLabel":"棕色","type":"开衫","subjectId":"first"}},
                {"target":"appearance","values":{"name":"莉娜","identityConfirmed":"true","subjectId":"second"}}
            ]),
            105.0,
        );
        assert_eq!(
            text,
            // §07.4：身份确认过的人用名字做表头，名字不再在下一行重复；
            // 衣着按部位连写（颜色 + 款式），不再逐段用点分隔。
            "标题：警情动态 [5秒前]\n[人物]\n  马库斯：\n    身份已确认\n    棕色开衫\n  莉娜：\n    身份已确认\n"
        );
    }

    #[test]
    fn snapshot_six_an_unattributed_height() {
        let text = display_of(
            json!([{"target":"appearance","values":{"demographics":"身高约180厘米"}}]),
            105.0,
        );
        assert_eq!(text, "标题：警情动态 [5秒前]\n[未归属]\n  身高约180厘米\n");
    }

    #[test]
    fn snapshot_seven_support_and_a_roadblock() {
        let text = display_of(
            json!([
                {"target":"deployment","values":{"unit":"空中单位","stage":"en_route"}},
                {"target":"location","values":{"role":"roadblock_site","place":"西桥"}}
            ]),
            105.0,
        );
        assert_eq!(
            text,
            "标题：警情动态 [5秒前]\n[警方行动]\n  空中单位在途 [5秒前]\n  路障位置：西桥 [5秒前]\n"
        );
    }

    #[test]
    fn snapshot_eight_a_tracker_signal() {
        let text = display_of(
            json!([{"target":"tracker","values":{"state":"active"}}]),
            105.0,
        );
        assert_eq!(
            text,
            "标题：警情动态 [5秒前]\n[追踪]\n  追踪器信号正常 [5秒前]\n"
        );
    }

    // ------------------------------------------------------------------
    // 方案 V3 §06.4 / D06：状态历史化与标题优先
    // ------------------------------------------------------------------

    #[test]
    fn a_sighting_turns_into_a_last_report_once_it_is_stale() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"visual","values":{"state":"visual","subjectId":"first"}},
                {"target":"wantedPhase","values":{"state":"pursuit"}}
            ])),
            100.0,
            100.0,
        );
        let fresh = snapshot(&status.display_card(105.0).expect("card"));
        assert!(fresh.starts_with("标题：目视追捕"), "{fresh}");
        let stale = snapshot(&status.display_card(140.0).expect("card"));
        assert!(
            // 方案 V4 §06 的状态矩阵用「上次通报：目视追捕」这一种写法，
            // 标题历史化统一走 PhaseSignal 自己的生命周期（不再是 30 秒常量）。
            stale.starts_with("标题：上次通报：目视追捕"),
            "a stale sighting is history, not a live chase: {stale}"
        );
    }

    #[test]
    fn losing_the_sighting_while_the_search_runs_changes_the_title() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"visual_lost"}},
                {"target":"search","values":{"state":"active"}}
            ])),
            100.0,
            100.0,
        );
        let text = snapshot(&status.display_card(110.0).expect("card"));
        assert!(text.starts_with("标题：失去目视 · 正在搜寻"), "{text}");
        let later = snapshot(&status.display_card(150.0).expect("card"));
        assert!(
            later.starts_with("标题：正在搜寻 · 此前失去目视"),
            "the loss is history once it is old: {later}"
        );
    }

    // ------------------------------------------------------------------
    // 方案 V3 §07.8 / D17：行级时间槽
    // ------------------------------------------------------------------

    // ------------------------------------------------------------------
    // 方案 V4 §06 / E04：标题状态投影
    // ------------------------------------------------------------------

    #[test]
    fn a_single_watchers_loss_does_not_become_a_global_loss() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                // 目击者看到人（进「目击报告」，不是警方目视）。
                {"target":"visual","values":{"state":"visual","subjectId":"first"},"qualifiers":{"evidence_source":"witness"}},
                // 另一个观察者说跟丢——这是「某个人跟丢」，不是全局跟丢。
                {"target":"visual","values":{"state":"lost","subjectId":"second"}},
                {"target":"search","values":{"state":"active"}}
            ])),
            100.0,
            100.0,
        );
        let text = snapshot(&status.display_card(102.0).expect("card"));
        assert!(
            text.starts_with("标题：收到目击报告"),
            "一个观察者跟丢不得把标题改成全局跟丢: {text}"
        );
    }

    #[test]
    fn an_expired_heat_does_not_cover_a_newer_sighting() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"heat"}}
            ])),
            100.0,
            100.0,
        );
        status.apply(
            reviewed(json!([
                {"target":"visual","values":{"state":"visual","subjectId":"first"}}
            ])),
            200.0,
            201.0,
        );
        let text = snapshot(&status.display_card(205.0).expect("card"));
        assert!(
            text.starts_with("标题：警方发现目标"),
            "过期的区域警戒不得盖住新的目视: {text}"
        );
    }

    #[test]
    fn a_search_order_is_written_as_an_order_and_turns_into_history_afterwards() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"visual_lost"}},
                {"target":"search","values":{"state":"ordered"}}
            ])),
            100.0,
            100.0,
        );
        let fresh = snapshot(&status.display_card(105.0).expect("card"));
        assert!(
            fresh.starts_with("标题：失去目视 · 已下令搜寻"),
            "独立的命令不得写成正在搜寻: {fresh}"
        );
        // 跟丢先旧（30 秒），搜寻命令后旧（60 秒）——档位完全由事实自己的
        // 寿命决定，不再读固定的 30 秒常量（§06.6 / E14）。
        let later = snapshot(&status.display_card(135.0).expect("card"));
        assert!(
            later.starts_with("标题：已下令搜寻 · 此前失去目视"),
            "跟丢旧了仍要保留命令态，不写成正在搜寻: {later}"
        );
        let oldest = snapshot(&status.display_card(165.0).expect("card"));
        assert!(
            oldest.starts_with("标题：上次通报：区域搜寻"),
            "两者都旧了就只剩上次通报: {oldest}"
        );
    }

    #[test]
    fn a_witness_report_stays_a_report_beside_a_chase() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"pursuit"}},
                {"target":"visual","values":{"state":"visual","subjectId":"first"},"qualifiers":{"evidence_source":"witness"}}
            ])),
            100.0,
            100.0,
        );
        let text = snapshot(&status.display_card(102.0).expect("card"));
        assert!(
            text.starts_with("标题：目视追捕"),
            "目击者报告不得冒充警方目视: {text}"
        );
    }

    // ------------------------------------------------------------------
    // 方案 V4 §05.1 / E18：证据来源、时间范围与确定度各管一段
    // ------------------------------------------------------------------

    #[test]
    fn a_historical_possible_report_keeps_both_qualities() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"appearance","values":{"name":"杰森","subjectId":"first"},"qualifiers":{"time_scope":"historical","certainty":"possible"}}
            ])),
            100.0,
            100.0,
        );
        let card = status.display_card(105.0).expect("card");
        let span = all_spans(&card)
            .into_iter()
            .find(|span| span.text.contains("杰森"))
            .expect("the reported name reaches the card");
        assert_eq!(
            span.certainty,
            crate::police_status::fact_view::Certainty::Possible,
            "确定度来自报告本身"
        );
        assert_eq!(
            span.tone,
            crate::police_status::display_model::Tone::Historical,
            "历史叙述走历史色，两者互不覆盖"
        );
    }

    // ------------------------------------------------------------------
    // 方案 V4 §07.3 / E11：人物始终是「一人一结构」，称谓来自事实层
    // ------------------------------------------------------------------

    #[test]
    fn two_unnamed_people_still_get_their_own_names() {
        let card = card_of(
            json!([
                {"target":"clothing","values":{"type":"hoodie","colorKey":"brown","subjectId":"first"},"qualifiers":{"certainty":"confirmed"}},
                {"target":"clothing","values":{"type":"jacket","colorKey":"black","subjectId":"second"},"qualifiers":{"certainty":"confirmed"}}
            ]),
            101.0,
        );
        let block = card
            .blocks
            .iter()
            .find(|block| block.kind == display_model::BlockKind::People)
            .expect("people block");
        assert_eq!(block.people.len(), 2, "两个人各自成结构");
        let labels: Vec<&str> = block
            .people
            .iter()
            .map(|person| person.label.as_str())
            .collect();
        assert_eq!(labels, vec!["嫌犯 A", "嫌犯 B"], "称谓由事实层给出");
        assert_eq!(
            block.layout,
            display_model::Layout::PeopleGrid,
            "恰好两人、都有内容时用双列"
        );
    }

    #[test]
    fn a_single_named_person_keeps_the_name_as_a_line() {
        let card = card_of(
            json!([
                {"target":"appearance","values":{"name":"杰森","subjectId":"first"},"qualifiers":{"certainty":"confirmed"}}
            ]),
            101.0,
        );
        let block = card
            .blocks
            .iter()
            .find(|block| block.kind == display_model::BlockKind::People)
            .expect("people block");
        assert_eq!(block.layout, display_model::Layout::Rows);
        assert_eq!(block.people.len(), 1);
        assert!(
            block.people[0].label.is_empty(),
            "单列时名字是普通人物行，不再单起一行名字"
        );
        let texts: Vec<String> = block.people[0]
            .lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.text.as_str())
                    .collect::<String>()
            })
            .collect();
        assert!(
            texts.iter().any(|text| text.contains("杰森")),
            "名字要留在正文里，带上它自己的确定度：{texts:?}"
        );
    }

    #[test]
    fn a_two_person_grid_does_not_write_the_name_twice() {
        let card = card_of(
            json!([
                {"target":"appearance","values":{"name":"陈明","subjectId":"first"},"qualifiers":{"certainty":"confirmed"}},
                {"target":"appearance","values":{"name":"李伟","subjectId":"second"},"qualifiers":{"certainty":"confirmed"}},
                {"target":"clothing","values":{"type":"hoodie","colorKey":"brown","subjectId":"first"},"qualifiers":{"certainty":"confirmed"}}
            ]),
            101.0,
        );
        let block = card
            .blocks
            .iter()
            .find(|block| block.kind == display_model::BlockKind::People)
            .expect("people block");
        for person in &block.people {
            let texts: Vec<String> = person
                .lines
                .iter()
                .map(|line| {
                    line.spans
                        .iter()
                        .map(|span| span.text.as_str())
                        .collect::<String>()
                })
                .collect();
            assert!(
                !texts.iter().any(|text| text.trim() == person.label),
                "{} 的名字只出现在列头：{texts:?}",
                person.label
            );
        }
    }

    // ------------------------------------------------------------------
    // 方案 V4 §04.2 / E12：组件各有各的时钟，片段 ID 不随别的行插入而变
    // ------------------------------------------------------------------

    #[test]
    fn an_expired_movement_action_stops_but_the_model_stays() {
        let effects = json!([
            {"target":"mobility","values":{"mode":"car","model":"红色经典跑车","colorLabel":"红色","movementDetail":"高速行驶","subjectId":"first"},"qualifiers":{"certainty":"confirmed"}}
        ]);
        let fresh = display_of(effects.clone(), 105.0);
        assert!(
            fresh.contains("高速行驶"),
            "刚报的时候行驶方式要说：{fresh}"
        );
        let later = display_of(effects, 135.0);
        assert!(later.contains("红色经典跑车"), "车型还在：{later}");
        assert!(
            !later.contains("高速行驶"),
            "动作组件过期后不再复述行驶方式：{later}"
        );
    }

    #[test]
    fn a_fragment_id_survives_another_fact_being_added() {
        let base = card_of(
            json!([
                {"target":"mobility","values":{"mode":"car","model":"红色经典跑车","subjectId":"first"},"qualifiers":{"certainty":"confirmed"}}
            ]),
            101.0,
        );
        let grown = card_of(
            json!([
                {"target":"appearance","values":{"name":"杰森","subjectId":"first"},"qualifiers":{"certainty":"confirmed"}},
                {"target":"mobility","values":{"mode":"car","model":"红色经典跑车","subjectId":"first"},"qualifiers":{"certainty":"confirmed"}}
            ]),
            101.0,
        );
        let ids = |card: &display_model::DisplayCard| -> Vec<String> {
            let mut ids: Vec<String> = all_spans(card).iter().map(|span| span.id.clone()).collect();
            ids.sort();
            ids
        };
        let base_ids = ids(&base);
        let grown_ids = ids(&grown);
        assert!(
            base_ids.iter().all(|id| grown_ids.contains(id)),
            "插入一条新事实不能改掉旧片段的 ID：{base_ids:?} vs {grown_ids:?}"
        );
    }

    // ------------------------------------------------------------------
    // 方案 V4 §05.4 / E19：事实本体是结构化字段，中文投影只是缓存
    // ------------------------------------------------------------------

    #[test]
    fn a_fact_with_only_structured_fields_still_renders_and_never_says_nothing() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                // 只有武器字段：中文投影会归到「确认持械 / 疑似持械」。
                {"target":"threat","values":{"weapon":"手枪"}},
                // 阶段词不认识：结构上有效，但没有任何可显示的句子。
                {"target":"deployment","values":{"unit":"空中单位","stage":"unmapped_stage"}}
            ])),
            100.0,
            100.0,
        );
        let card = status.display_card(101.0).expect("card");
        let lines: Vec<String> = card
            .blocks
            .iter()
            .flat_map(|block| block.lines.iter())
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.text.as_str())
                    .collect::<String>()
            })
            .collect();
        assert!(
            lines.iter().any(|text| text.contains("持械")),
            "只有结构化字段也要上卡: {lines:?}"
        );
        for line in &lines {
            assert!(!line.trim().is_empty(), "卡面不允许空行: {lines:?}");
        }
        for block in &card.blocks {
            for line in &block.lines {
                for span in &line.spans {
                    assert!(
                        !span.text.trim().is_empty(),
                        "片段不允许空文字: {:?}",
                        span.text
                    );
                }
            }
        }
    }

    #[test]
    fn only_locations_support_and_tracking_carry_a_time_column() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"mobility","values":{"mode":"car","model":"红色经典跑车","subjectId":"first"}},
                {"target":"location","values":{"place":"北桥","subjectId":"first"}},
                {"target":"deployment","values":{"unit":"空中单位","stage":"en_route"}},
                {"target":"tracker","values":{"state":"active"}},
                {"target":"threat","values":{"certainty":"confirmed","source":"officer"}}
            ])),
            100.0,
            100.0,
        );
        let card = status.display_card(105.0).expect("card");
        let timed: Vec<String> = card
            .blocks
            .iter()
            .flat_map(|block| block.lines.iter())
            .filter(|line| line.time.is_some())
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.text.as_str())
                    .collect::<String>()
            })
            .collect();
        let untimed: Vec<String> = card
            .blocks
            .iter()
            .flat_map(|block| block.lines.iter())
            .filter(|line| line.time.is_none())
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.text.as_str())
                    .collect::<String>()
            })
            .collect();
        assert!(
            timed.iter().any(|text| text.contains("北桥")),
            "a location carries its own clock: {timed:?}"
        );
        assert!(
            timed.iter().any(|text| text.contains("空中单位")),
            "support carries its own clock: {timed:?}"
        );
        assert!(
            untimed.iter().any(|text| text.contains("红色经典跑车")),
            "a vehicle does not carry a clock: {untimed:?}"
        );
        assert!(
            untimed.iter().any(|text| text.contains("持械")),
            "a threat does not carry a clock: {untimed:?}"
        );
    }

    #[test]
    fn synthetic_heading_prefers_newest_phase_and_scopes_observers_and_sources() {
        // C01: an independent loss heading without any search.
        let mut lost = Status::default();
        lost.apply(
            reviewed(json!([{"target":"wantedPhase","values":{"state":"visual_lost"}}])),
            10.0,
            10.0,
        );
        let card = lost.card(10.5).unwrap();
        assert_eq!(card.heading, "失去目视");
        let context = lost.facts.status_context(10.5);
        assert!(context.loss.is_some());
        assert!(context.search.is_none(), "no search may be fabricated");

        // C02: newest compatible phase wins; heat is not terminal.
        let mut phases = Status::default();
        phases.apply(
            reviewed(json!([{"target":"wantedPhase","values":{"state":"heat"}}])),
            20.0,
            20.0,
        );
        assert!(phases.card(21.0).unwrap().heading.contains("区域警戒"));
        phases.apply(
            reviewed(json!([{"target":"wantedPhase","values":{"state":"pursuit","level":3}}])),
            24.0,
            24.0,
        );
        assert_eq!(phases.card(25.0).unwrap().heading, "目视追捕");
        phases.apply(
            reviewed(json!([{"target":"wantedPhase","values":{"state":"heat"}}])),
            28.0,
            28.0,
        );
        assert!(phases.card(29.0).unwrap().heading.contains("区域警戒"));
        phases.apply(
            reviewed(json!([{"target":"wantedPhase","values":{"state":"visual_lost"}}])),
            32.0,
            32.0,
        );
        assert_eq!(phases.card(33.0).unwrap().heading, "失去目视");

        // C02: requested/ordered searches are not active; a late request cannot downgrade.
        let mut search = Status::default();
        search.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"visual_lost"}},
                {"target":"search","values":{"state":"requested"}}
            ])),
            40.0,
            40.0,
        );
        let heading = display_card_heading(&search.display_card(41.0).unwrap());
        assert_eq!(heading, "失去目视 · 请求搜寻");
        search.apply(
            reviewed(json!([{"target":"search","values":{"state":"ordered"}}])),
            44.0,
            44.0,
        );
        assert_eq!(
            display_card_heading(&search.display_card(45.0).unwrap()),
            "失去目视 · 已下令搜寻"
        );
        search.apply(
            reviewed(json!([{"target":"search","values":{"state":"active"}}])),
            48.0,
            48.0,
        );
        assert_eq!(
            display_card_heading(&search.display_card(49.0).unwrap()),
            "失去目视 · 正在搜寻"
        );
        search.apply(
            reviewed(json!([{"target":"search","values":{"state":"requested"}}])),
            46.0,
            49.5,
        );
        assert_eq!(
            display_card_heading(&search.display_card(50.0).unwrap()),
            "失去目视 · 正在搜寻"
        );
        search.apply(
            reviewed(json!([{"target":"search","values":{"state":"standdown"}}])),
            51.0,
            51.0,
        );
        assert_eq!(
            display_card_heading(&search.display_card(52.0).unwrap()),
            "失去目视"
        );

        // C02: observer-scoped and vehicle-scoped loss stay scoped, never global.
        let mut scoped = Status::default();
        scoped.apply(
            reviewed(json!([{
                "target":"visual",
                "values":{"state":"visual","observerId":"A"},
                "qualifiers":{"evidence_source":"officer"}
            }])),
            100.0,
            100.0,
        );
        assert_eq!(
            display_card_heading(&scoped.display_card(101.0).unwrap()),
            "警方发现目标"
        );
        // Another officer still has eyes on the suspect while A loses sight.
        scoped.apply(
            reviewed(json!([{
                "target":"visual",
                "values":{"state":"visual","observerId":"B"},
                "qualifiers":{"evidence_source":"officer"}
            }])),
            102.0,
            102.0,
        );
        scoped.apply(
            reviewed(json!([{
                "target":"visual",
                "values":{"state":"lost","observerId":"A"},
                "qualifiers":{"evidence_source":"officer"}
            }])),
            104.0,
            104.0,
        );
        assert_eq!(
            display_card_heading(&scoped.display_card(105.0).unwrap()),
            "警方发现目标"
        );
        let context = scoped.facts.status_context(105.0);
        assert!(context.scoped_loss.is_some());
        assert!(context.loss.is_none());
        scoped.apply(
            reviewed(json!([{
                "target":"visual",
                "values":{"state":"lost","subjectScope":"suspect_vehicle","observerId":"B"},
                "qualifiers":{"evidence_source":"officer"}
            }])),
            108.0,
            108.0,
        );
        assert_eq!(
            display_card_heading(&scoped.display_card(107.0).unwrap()),
            "警方发现目标"
        );
        let context = scoped.facts.status_context(107.0);
        assert!(context.scoped_loss.is_some());
        assert!(context.loss.is_none());
        scoped.apply(
            reviewed(json!([{
                "target":"visual",
                "values":{"state":"lost","subjectScope":"all"},
                "qualifiers":{"evidence_source":"officer"}
            }])),
            110.0,
            110.0,
        );
        assert_eq!(
            display_card_heading(&scoped.display_card(111.0).unwrap()),
            "失去目视"
        );
        assert!(scoped.facts.status_context(111.0).loss.is_some());

        // C02/C06: witness/monitor/tracker/unknown never replace an officer's own sighting.
        let mut sources = Status::default();
        sources.apply(
            reviewed(json!([{
                "target":"visual",
                "values":{"state":"visual"},
                "qualifiers":{"evidence_source":"officer"}
            }])),
            200.0,
            200.0,
        );
        for (at, source) in [
            (202.0, "witness"),
            (204.0, "monitor"),
            (206.0, "tracker"),
            (208.0, "unknown"),
        ] {
            sources.apply(
                reviewed(json!([{
                    "target":"visual",
                    "values":{"state":"visual"},
                    "qualifiers":{"evidence_source":source}
                }])),
                at,
                at,
            );
            let text = display_card_text(&sources.display_card(at + 1.0).unwrap());
            let context = sources.facts.status_context(at + 1.0);
            assert!(
                text.starts_with("警方发现目标"),
                "{source} must not become police sighting: {text}"
            );
            assert!(
                context.visual.is_some(),
                "{source}: officer visual survives"
            );
            assert!(context.sighting.is_some());
        }
        let context = sources.facts.status_context(209.0);
        assert!(context.witness_report.is_some());
        assert!(context.reported_sighting.is_some());
        for (at, source) in [(210.0, "unknown"), (212.0, "witness")] {
            sources.apply(
                reviewed(json!([{
                    "target":"visual",
                    "values":{"state":"lost"},
                    "qualifiers":{"evidence_source":source}
                }])),
                at,
                at,
            );
            let text = display_card_text(&sources.display_card(at + 1.0).unwrap());
            let context = sources.facts.status_context(at + 1.0);
            assert!(
                text.starts_with("警方发现目标"),
                "{source} loss must not erase officer sighting: {text}"
            );
            assert!(context.loss.is_none(), "{source} loss is not global");
        }
        let mut witness_only = Status::default();
        witness_only.apply(
            reviewed(json!([{
                "target":"visual",
                "values":{"state":"visual"},
                "qualifiers":{"evidence_source":"witness"}
            }])),
            300.0,
            300.0,
        );
        let text = display_card_text(&witness_only.display_card(301.0).unwrap());
        assert!(text.starts_with("收到目击报告"), "{text}");
        assert!(witness_only.facts.status_context(301.0).visual.is_none());
    }

    #[test]
    fn synthetic_direction_only_route_keeps_its_own_clock_across_model_updates() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([{
                "target":"location",
                "values":{"role":"suspect_travel_direction","direction":"向西"}
            }])),
            100.0,
            100.0,
        );
        // A later model update must neither clear nor renew the direction.
        status.apply(
            reviewed(json!([{
                "target":"mobility",
                "values":{"mode":"car","model":"匹西亚狂热"}
            }])),
            103.0,
            103.0,
        );
        let key = FieldKey {
            target: "location".into(),
            subject: String::new(),
            detail: "travel_direction".into(),
        };
        assert_eq!(status.facts.fields.get(&key).unwrap().observed_at, 100.0);
        let text = display_card_text(&status.display_card(107.9).unwrap());
        assert!(text.contains("通报方向：向西"), "{text}");
        assert!(text.contains("匹西亚狂热"), "{text}");
        assert!(!text.contains("地点"), "no fake place: {text}");
        let text = display_card_text(&status.display_card(114.9).unwrap());
        assert!(text.contains("通报方向：向西"), "still fresh: {text}");
        let text = display_card_text(&status.display_card(115.0).unwrap());
        assert!(text.contains("最后通报向西"), "stale at 15s: {text}");
        assert!(!text.contains("通报方向：向西"));
        let text = display_card_text(&status.display_card(119.9).unwrap());
        assert!(text.contains("最后通报向西"), "stale before 20s: {text}");
        let text = display_card_text(&status.display_card(120.0).unwrap());
        assert!(!text.contains("向西"), "direction hidden at 20s: {text}");
        assert!(!text.contains("通报方向"), "{text}");
        // A genuinely new direction replaces the old one with a new clock.
        status.apply(
            reviewed(json!([{
                "target":"location",
                "values":{"role":"suspect_travel_direction","direction":"向东"}
            }])),
            130.0,
            130.0,
        );
        let text = display_card_text(&status.display_card(130.5).unwrap());
        assert!(text.contains("通报方向：向东"), "{text}");
        assert!(!text.contains("向西"), "{text}");
    }

    #[test]
    fn synthetic_tracker_merges_state_and_suppresses_duplicate_labels() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([{
                "target":"tracker",
                "values":{
                    "state":"active",
                    "trackedObject":"vehicle",
                    "hasNewLocation":"true",
                    "location":"北桥",
                    "label":"收到追踪器通报"
                }
            }])),
            100.0,
            100.0,
        );
        let text = display_card_text(&status.display_card(101.0).unwrap());
        assert!(
            text.contains("载具 · 追踪器信号正常 · 获得新定位 · 北桥"),
            "{text}"
        );
        assert!(!text.contains("收到追踪器通报"), "{text}");
        assert_eq!(text.matches("追踪器信号").count(), 1, "{text}");
        status.apply(
            reviewed(json!([{
                "target":"tracker",
                "values":{
                    "state":"lost",
                    "trackedObject":"vehicle",
                    "label":"追踪器信号中断 · 信号丢失"
                }
            }])),
            110.0,
            110.0,
        );
        let text = display_card_text(&status.display_card(111.0).unwrap());
        assert!(text.contains("载具 · 追踪器信号丢失"), "{text}");
        assert!(!text.contains("追踪器信号中断"), "{text}");
        assert_eq!(text.matches("追踪器信号").count(), 1, "{text}");
        status.apply(
            reviewed(json!([{
                "target":"tracker",
                "values":{
                    "state":"restored",
                    "trackedObject":"vehicle",
                    "label":"追踪器信号恢复"
                }
            }])),
            120.0,
            120.0,
        );
        let text = display_card_text(&status.display_card(121.0).unwrap());
        assert!(text.contains("载具 · 追踪器信号恢复"), "{text}");
        assert!(!text.contains("追踪器信号恢复 · 追踪器信号恢复"), "{text}");
        assert_eq!(text.matches("追踪器信号").count(), 1, "{text}");
    }

    #[test]
    fn synthetic_police_deployment_dedupes_and_keeps_per_item_time() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"pursuit","level":2}},
                {"target":"deployment","values":{"unit":"特警","stage":"on_scene"}}
            ])),
            100.0,
            100.0,
        );
        status.apply(
            reviewed(json!([
                {"target":"deployment","values":{"unit":"空中单位","stage":"en_route"}}
            ])),
            105.0,
            105.0,
        );
        status.apply(
            reviewed(json!([
                {"target":"deployment","values":{"unit":"特警","stage":"on_scene"}}
            ])),
            108.0,
            108.0,
        );
        let card = status.card(112.0).unwrap();
        let deployment = card
            .sections()
            .into_iter()
            .find(|section| {
                section
                    .lines
                    .iter()
                    .any(|line| line.text.contains("特警") || line.text.contains("空中单位"))
            })
            .expect("deployment section");
        assert_eq!(deployment.lines.len(), 2);
        let tactical = deployment
            .lines
            .iter()
            .find(|line| line.text.contains("特警"))
            .unwrap();
        assert!(tactical.text.contains("已到场"), "{}", tactical.text);
        assert_eq!(tactical.age, Some(0), "last report for this unit");
        let air = deployment
            .lines
            .iter()
            .find(|line| line.text.contains("空中单位"))
            .unwrap();
        assert!(air.text.contains("在途"), "{}", air.text);
        assert_eq!(air.age, Some(5), "the other unit keeps its own clock");

        status.apply(
            reviewed(json!([
                {"target":"deployment","values":{"unit":"特警","stage":"withdrawn"}}
            ])),
            110.0,
            112.0,
        );
        let card = status.card(112.0).unwrap();
        let deployment = card
            .sections()
            .into_iter()
            .find(|section| {
                section
                    .lines
                    .iter()
                    .any(|line| line.text.contains("特警") || line.text.contains("空中单位"))
            })
            .expect("deployment section");
        assert_eq!(deployment.lines.len(), 2);
        let tactical = deployment
            .lines
            .iter()
            .find(|line| line.text.contains("特警"))
            .unwrap();
        assert!(tactical.text.contains("已撤离"), "{}", tactical.text);
        assert!(!tactical.text.contains("已到场"), "{}", tactical.text);
        assert_eq!(tactical.age, Some(0));
        let air = deployment
            .lines
            .iter()
            .find(|line| line.text.contains("空中单位"))
            .unwrap();
        assert_eq!(air.age, Some(5));
    }

    #[test]
    fn synthetic_person_appearance_combines_naturally_with_ordered_spans() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"appearance","values":{"subjectId":"first","attribute":"age","description":"30多岁"}},
                {"target":"appearance","values":{"subjectId":"first","attribute":"build","description":"健壮"}},
                {"target":"appearance","values":{"subjectId":"first","attribute":"demographics","description":"白人男性"}},
                {"target":"appearance","values":{"subjectId":"first","attribute":"hair","description":"金色短发"}}
            ])),
            200.0,
            200.0,
        );
        let card = status.display_card(205.0).unwrap();
        let text = display_card_text(&card);
        assert!(text.contains("30多岁，健壮，白人男性，金色短发"), "{text}");
        assert_eq!(text.matches("健壮").count(), 1, "{text}");
        let person_block = card
            .blocks
            .iter()
            .flat_map(|block| block.people.iter())
            .next()
            .expect("person block");
        let appearance_line = person_block
            .lines
            .iter()
            .find(|line| line.spans.iter().any(|span| span.text.contains("30多岁")))
            .expect("combined appearance line");
        assert!(
            appearance_line.spans.len() >= 4,
            "each attribute keeps its own stable span: {:?}",
            appearance_line.spans
        );
        // Replacing one attribute updates only that attribute.
        status.apply(
            reviewed(json!([
                {"target":"appearance","values":{"subjectId":"first","attribute":"build","description":"瘦削"}}
            ])),
            210.0,
            210.0,
        );
        let text = display_card_text(&status.display_card(211.0).unwrap());
        assert!(text.contains("30多岁，瘦削，白人男性，金色短发"), "{text}");
        assert!(!text.contains("健壮"), "{text}");
        assert_eq!(text.matches("白人男性").count(), 1, "{text}");
    }

    /// 族裔描述本身已经写了性别时，性别属性不再单列（实机曾显示「男性，白人男性」）。
    #[test]
    fn a_demographics_description_that_already_states_gender_is_not_repeated() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"appearance","values":{"subjectId":"first","attribute":"age","description":"30多岁"}},
                {"target":"appearance","values":{"subjectId":"first","attribute":"gender","description":"男性"}},
                {"target":"appearance","values":{"subjectId":"first","attribute":"demographics","description":"白人男性"}},
                {"target":"appearance","values":{"subjectId":"first","attribute":"hair_color","description":"金色"}},
                {"target":"appearance","values":{"subjectId":"first","attribute":"hair","description":"短发"}}
            ])),
            200.0,
            200.0,
        );
        let text = display_card_text(&status.display_card(205.0).unwrap());
        assert!(text.contains("白人男性"), "{text}");
        assert!(!text.contains("男性，白人男性"), "{text}");
        assert_eq!(text.matches("白人男性").count(), 1, "{text}");
        assert!(text.contains("30多岁"), "{text}");
        assert!(text.contains("金色短发"), "{text}");
    }

    /// 族裔与性别互相矛盾时只留信息更全的族裔描述，不两句都留。
    #[test]
    fn a_contradicting_gender_attribute_is_dropped_when_the_demographics_state_one() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"appearance","values":{"subjectId":"first","attribute":"gender","description":"男性"}},
                {"target":"appearance","values":{"subjectId":"first","attribute":"demographics","description":"拉丁裔女性"}}
            ])),
            200.0,
            200.0,
        );
        let text = display_card_text(&status.display_card(205.0).unwrap());
        assert!(text.contains("拉丁裔女性"), "{text}");
        assert!(!text.contains("拉丁裔女性，男性"), "{text}");
        assert!(!text.contains("男性，拉丁裔女性"), "{text}");
    }

    /// 只有移动方式、没有具体车时不说「驾驶乘车」（实机曾显示「驾驶乘车」）。
    #[test]
    fn a_movement_mode_without_a_vehicle_is_not_written_as_driving() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"location","values":{"place":"市中心","role":"incident"}},
                {"target":"mobility","values":{"mode":"vehicle","source":"officer"}}
            ])),
            10.0,
            10.0,
        );
        let text = display_card_text(&status.display_card(11.0).unwrap());
        assert!(text.contains("乘车"), "{text}");
        assert!(!text.contains("驾驶乘车"), "{text}");
    }

    /// 单字方向统一成中文说法：库里既有「北」也有「向北」。
    #[test]
    fn a_single_character_direction_is_written_as_chinese() {
        assert_eq!(normalize_direction("北"), "向北");
        assert_eq!(normalize_direction(" 南 "), "向南");
        assert_eq!(normalize_direction("东"), "向东");
        assert_eq!(normalize_direction("西"), "向西");
        assert_eq!(normalize_direction("东北"), "东北");
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"location","values":{"place":"市中心","role":"last_seen","direction":"北"}}
            ])),
            10.0,
            10.0,
        );
        let text = display_card_text(&status.display_card(11.0).unwrap());
        assert!(text.contains("向北"), "{text}");
        assert!(!text.contains("· 北"), "{text}");
    }

    /// 地点在库里是整句（「…蟹蟹妈妈！」），显示时去掉句末标点，别把标点卡在词中间。
    #[test]
    fn a_place_written_as_a_sentence_loses_its_trailing_punctuation() {
        assert_eq!(
            strip_place_tail("汤普森大街上的蟹蟹妈妈！"),
            "汤普森大街上的蟹蟹妈妈"
        );
        assert_eq!(strip_place_tail("蟹蟹妈妈。"), "蟹蟹妈妈");
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"location","values":{"place":"汤普森大街上的蟹蟹妈妈！","role":"last_sighting","source":"cctv"}}
            ])),
            10.0,
            10.0,
        );
        let text = display_card_text(&status.display_card(11.0).unwrap());
        assert!(
            text.contains("最后目击位置：汤普森大街上的蟹蟹妈妈（监控）"),
            "{text}"
        );
        assert!(!text.contains("！"), "{text}");
    }

    /// 方案 V4 §7.2：监控发现的行要写明「监控曾发现」，不能只留一个光秃秃的地名，
    /// 否则会被当成玩家自己的位置（实机曾把 CCTV 目击地点误读成「我在高架上」）。
    #[test]
    fn a_cctv_sighting_says_it_was_a_camera_report_not_the_players_position() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"location","values":{"place":"在汤普森大街上的蟹蟹妈妈！","role":"recorded_sighting","source":"cctv"}}
            ])),
            10.0,
            10.0,
        );
        let text = display_card_text(&status.display_card(11.0).unwrap());
        assert!(
            text.contains("监控曾发现：汤普森大街上的蟹蟹妈妈"),
            "{text}"
        );
        assert!(!text.contains("（监控）"), "{text}");
        assert!(!text.contains("最后已知位置"), "{text}");

        // 老化后仍保持「监控曾发现：」，不再套一层「最后已知位置：」。
        let stale = display_card_text(&status.display_card(28.0).unwrap());
        assert!(
            stale.contains("监控曾发现：汤普森大街上的蟹蟹妈妈"),
            "{stale}"
        );
        assert!(!stale.contains("最后已知位置"), "{stale}");
    }

    #[test]
    fn synthetic_incident_boundary_rejects_old_reports_and_does_not_inherit_facts() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"pursuit","level":3}},
                {"target":"location","values":{"place":"旧码头","role":"last_seen"}}
            ])),
            100.0,
            100.0,
        );
        status.apply(
            reviewed(json!([
                {"target":"appearance","values":{"description":"旧风貌"}}
            ])),
            105.0,
            105.0,
        );
        assert_eq!(status.card(106.0).unwrap().heading, "目视追捕");
        assert!(status.end_pursuit(110.0));
        let card = status.card(111.0).unwrap();
        assert_eq!(card.heading, "追捕已结束");
        assert!(!display_card_text(&status.display_card(111.0).unwrap()).contains("旧风貌"));

        // A late old report (before the terminal boundary) is rejected.
        status.apply(
            reviewed(json!([
                {"target":"appearance","values":{"description":"拖延的旧报告"}}
            ])),
            105.0,
            112.0,
        );
        let card = status.card(112.0).unwrap();
        assert_eq!(card.heading, "追捕已结束");
        assert!(!display_card_text(&status.display_card(112.0).unwrap()).contains("拖延的旧报告"));

        // A normal supplement after Ended does not open a new epoch.
        status.apply(
            reviewed(json!([
                {"target":"appearance","values":{"description":"结束后的补充"}}
            ])),
            111.0,
            112.0,
        );
        let card = status.card(112.5).unwrap();
        assert_eq!(card.heading, "追捕已结束");
        assert!(!display_card_text(&status.display_card(112.5).unwrap()).contains("结束后的补充"));

        // Only a reliable start-of-new-incident opens a new epoch, without old facts.
        status.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"heat"}}
            ])),
            112.0,
            113.0,
        );
        let card = status.card(113.0).unwrap();
        assert!(card.heading.contains("区域警戒"), "{}", card.heading);
        let text = display_card_text(&status.display_card(113.0).unwrap());
        assert!(
            !text.contains("旧风貌"),
            "old facts must not be inherited: {text}"
        );
        assert!(
            !text.contains("旧码头"),
            "old location must not be inherited: {text}"
        );

        status.apply(
            reviewed(json!([
                {"target":"appearance","values":{"description":"新风貌"}}
            ])),
            113.0,
            113.0,
        );
        assert!(display_card_text(&status.display_card(114.0).unwrap()).contains("新风貌"));
        // Advancing past the replay window settles the old epoch into the checkpoint.
        status.apply(
            reviewed(json!([
                {"target":"deployment","values":{"unit":"特警","stage":"on_scene"}}
            ])),
            204.0,
            204.0,
        );
        assert!(
            status
                .checkpoint
                .fields
                .iter()
                .any(|(key, field)| key.target == "appearance"
                    && field.value("description") == "新风貌"),
            "checkpoint must keep settled facts"
        );
        let card = status.card(204.0).unwrap();
        let text = display_card_text(&status.display_card(204.0).unwrap());
        assert!(card.heading.contains("区域警戒"), "{}", card.heading);
        assert!(text.contains("新风貌"), "{text}");
        assert!(text.contains("特警"), "{text}");
    }

    #[test]
    fn synthetic_observe_dedupes_same_instance_and_allows_late_replay() -> Result<()> {
        let mut status = Status::default();
        // C02：查找失败（catalog 缺失 / 无报告）不进入去重窗口，下一次确认窗仍可重试。
        status.observe(None, "seg-1", 100.0, 100.0, || unreachable!())?;
        assert_eq!(status.recent.len(), 0, "failed lookup must stay eligible");
        status.observe(None, "seg-1", 100.3, 100.3, || unreachable!())?;
        assert_eq!(status.recent.len(), 0);
        // 只有解析成功的实例才记入去重窗口；同实例容差内拒绝，真正再次播报放行。
        status.remember_report("seg-1", 100.0);
        assert_eq!(status.recent.len(), 1);
        assert_eq!(
            status.observe_rejection("seg-1", 100.3, 100.3),
            Some("duplicate"),
            "same instance inside tolerance is deduped"
        );
        assert_eq!(
            status.observe_rejection("seg-1", 100.0, 101.0),
            Some("duplicate"),
            "same instance at same onset stays deduped"
        );
        assert_eq!(status.observe_rejection("seg-1", 101.0, 101.0), None);
        status.remember_report("seg-1", 101.0);
        assert_eq!(
            status.recent.len(),
            2,
            "a later true replay is a new instance"
        );
        assert_eq!(
            status.observe_rejection("seg-2", 20.0, 140.1),
            Some("too_old"),
            "outside FACT_HISTORY is rejected"
        );
        Ok(())
    }

    #[test]
    fn the_logical_round_id_survives_the_end_summary_and_changes_on_a_new_round() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([{"target":"visual","values":{"state":"visual"}}])),
            100.0,
            100.0,
        );
        assert_eq!(status.facts.round_id, 1);
        status.apply(
            reviewed(json!([{"target":"wantedPhase","values":{"state":"standdown"}}])),
            130.0,
            130.0,
        );
        assert_eq!(
            status.facts.round_id, 1,
            "an end summary is not a new logical round"
        );
        // 无关的结束摘要期播报不得开启新轮。
        status.apply(
            reviewed(json!([{"target":"appearance","values":{"description":"新风貌"}}])),
            140.0,
            140.0,
        );
        assert_eq!(status.facts.round_id, 1);
        // 可靠的新阶段才开启新一轮。
        status.apply(
            reviewed(json!([{"target":"visual","values":{"state":"visual"}}])),
            150.0,
            150.0,
        );
        assert_eq!(status.facts.round_id, 2);
        let _ = status.display_card(151.0);
    }

    #[test]
    fn the_heading_span_revision_follows_title_changes() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([{
                "target":"visual","values":{"state":"visual"},
                "qualifiers":{"evidence_source":"officer"}
            }])),
            100.0,
            100.0,
        );
        let first = status.display_card(101.0).expect("card");
        status.apply(
            reviewed(json!([{"target":"wantedPhase","values":{"state":"visual_lost"}}])),
            105.0,
            105.0,
        );
        let second = status.display_card(106.0).expect("card");
        assert_ne!(
            first.heading.spans[0].semantic_revision, second.heading.spans[0].semantic_revision,
            "heading text change must change the heading span revision (C07)"
        );
    }

    #[test]
    fn a_naturally_expired_component_does_not_change_the_semantic_signature() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"pursuit","level":3}},
                {"target":"location","values":{
                    "place":"显化水库","role":"reported",
                    "direction":"向北"
                }}
            ])),
            100.0,
            100.0,
        );
        let before = status.display_card(119.999).expect("before");
        let after = status.display_card(120.0).expect("after");
        assert!(display_card_text(&before).contains("向北"));
        assert!(!display_card_text(&after).contains("向北"));
        assert_ne!(
            before.visible_signature(),
            after.visible_signature(),
            "the expired direction must still trigger a visible redraw"
        );
        assert_eq!(
            before.semantic_signature(),
            after.semantic_signature(),
            "natural expiry is not a new fact change and must not replay highlights"
        );
    }

    #[test]
    fn a_visual_confirmation_only_marks_the_observed_subject_known() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"appearance","values":{"subjectId":"first","description":"短发"}},
                {"target":"appearance","values":{"subjectId":"second","description":"戴眼镜"}},
                {"target":"visual","values":{
                    "subjectId":"first",
                    "targetKind":"person",
                    "state":"visual"
                }}
            ])),
            100.0,
            100.0,
        );
        let known = |subject: &str| {
            status.facts.fields.iter().any(|(key, field)| {
                key.target == "appearance"
                    && key.subject == subject
                    && field.value("known") == "true"
            })
        };
        assert!(known("suspect_a"), "the observed subject is known");
        assert!(
            !known("suspect_b"),
            "an unobserved subject must not be marked known"
        );
    }

    #[test]
    fn a_new_incident_after_the_history_window_clears_the_old_round() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"pursuit","level":3}},
                {"target":"appearance","values":{"description":"旧风貌"}}
            ])),
            100.0,
            100.0,
        );
        assert_eq!(status.facts.round_id, 1);
        status.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"heat"}},
                {"target":"appearance","values":{"description":"新风貌"}}
            ])),
            200.0,
            200.0,
        );
        assert_eq!(status.facts.round_id, 2);
        let text = display_card_text(&status.display_card(201.0).unwrap());
        assert!(text.contains("新风貌"), "{text}");
        assert!(!text.contains("旧风貌"), "{text}");
    }

    #[test]
    fn a_repeated_phase_does_not_wipe_the_card() {
        // 现场回放（2.36.0，19630 秒）：同一句「区域警戒」（heat level 1）在
        // 上一轮最后更新之后又被播了一次，内容和卡片上已有的一致。
        // 重播不是新事件，之前它被当成新一轮：整张卡被清空，只剩标题
        // 「区域警戒 · 目标特征未知」，直到 56 秒后才有新的播报。
        // 上游 2.2.6.1 起，连续 120 秒没有有效更新也会整轮清空，所以重播
        // 落在静默清空之前（100 → 150）。
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"heat","level":"1"}},
                {"target":"location","values":{"role":"incident_site","place":"典当城"}}
            ])),
            100.0,
            100.0,
        );
        status.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"heat","level":"1"}}
            ])),
            150.0,
            150.0,
        );
        assert_eq!(
            status.facts.round_id, 1,
            "the same phase again is not a new round"
        );
        let text = display_card_text(&status.display_card(151.0).unwrap());
        assert!(text.contains("事发地：典当城"), "{text}");
    }

    fn display_card_text(card: &display_model::DisplayCard) -> String {
        let mut text = card
            .heading
            .spans
            .iter()
            .map(|span| span.text.as_str())
            .collect::<String>();
        for block in &card.blocks {
            for line in &block.lines {
                text.push('\n');
                text.extend(line.spans.iter().map(|span| span.text.as_str()));
            }
            for person in &block.people {
                for line in &person.lines {
                    text.push('\n');
                    text.extend(line.spans.iter().map(|span| span.text.as_str()));
                }
            }
        }
        text
    }

    fn display_card_heading(card: &display_model::DisplayCard) -> String {
        card.heading
            .spans
            .iter()
            .map(|span| span.text.as_str())
            .collect()
    }

    /// issue 12：用真实 metadata 回放基线日志中的 16 条主显示字幕匹配音频 ID。
    /// 旧日志没有精确 onset/间隔，这里按顺序合成等间隔时间并标注 synthetic_timing=true；
    /// 每条都经过真实 Catalog::resolve、Status::observe 与 display_card。
    #[test]
    fn real_catalog_replays_the_16_main_caption_ids() {
        let Some(db) = std::env::var_os("HEARCLEAR_POLICE_METADATA") else {
            eprintln!(
                "SKIP real_catalog_replays_the_16_main_caption_ids: \
                 set HEARCLEAR_POLICE_METADATA to police-metadata.sqlite to enable"
            );
            return;
        };
        let ids = [
            "audio_6849d000_107dc9fe",
            "audio_d969a000_09a3983c",
            "audio_935f2000_09a112a8",
            "audio_573f9d000_0dc3fbd9",
            "audio_df9de000_00a4a372",
            "audio_dcbb1000_1537722c",
            "audio_3ffccc000_10896339",
            "audio_58f408000_0dc3fbd9",
            "audio_58f408000_0b82a64e",
            "audio_3ffccc000_0cb24034",
            "audio_669422000_0fa0515b",
            "audio_66be6b000_124144e1",
            "audio_93d1c000_192a22fd",
            "audio_70d09000_0a6de72b",
            "audio_71c48000_111a55b6",
            "audio_d78d6000_0bbc43de",
        ];
        let catalog = Catalog::open(std::path::Path::new(&db)).unwrap();
        let mut status = Status::default();
        let mut rows: Vec<Value> = Vec::new();
        let mut resolved = 0usize;
        for (index, id) in ids.iter().enumerate() {
            let onset = 100.0 + index as f64 * 12.0;
            let confirmed = onset + 0.5;
            let report = catalog.resolve(&[id.to_string()]).unwrap();
            let metadata_found = report.is_some();
            let (fact_count, terminal) = report
                .as_ref()
                .map(|report| (report.facts.len(), report.terminal.is_some()))
                .unwrap_or((0, false));
            if metadata_found {
                resolved += 1;
            }
            status
                .observe(Some(&catalog), id, onset, confirmed, || {
                    Ok(vec![id.to_string()])
                })
                .unwrap();
            let card = status.display_card(confirmed + 0.1);
            let heading = card
                .as_ref()
                .map(|card| {
                    card.heading
                        .spans
                        .iter()
                        .map(|span| span.text.as_str())
                        .collect::<String>()
                })
                .unwrap_or_default();
            let lines = card
                .as_ref()
                .map(|card| card.line_texts())
                .unwrap_or_default();
            rows.push(json!({
                "event_seq": index + 1,
                "audio_id": id,
                "onset": onset,
                "confirmed_at": confirmed,
                "synthetic_timing": true,
                "metadata_found": metadata_found,
                "fact_count": fact_count,
                "terminal": terminal,
                "accepted": metadata_found && (fact_count > 0 || terminal),
                "card_present": card.is_some(),
                "heading": heading,
                "lines": lines,
            }));
        }
        assert_eq!(
            resolved,
            ids.len(),
            "all 16 caption IDs should resolve in metadata"
        );
        if let Some(dir) = std::env::var_os("HEARCLEAR_POLICE_REPLAY_DIR") {
            let dir = std::path::PathBuf::from(dir);
            std::fs::create_dir_all(&dir).expect("create replay artifact dir");
            let body: String = rows.iter().map(|row| format!("{row}\n")).collect();
            std::fs::write(dir.join("police_replay_16.jsonl"), body).unwrap();
        }
    }

    /// C11/C12：用真实 Catalog 归一化 + Status 观察回放 35 条夹具。
    /// 需要 HEARCLEAR_POLICE_METADATA 指向真实 metadata SQLite；未设置时明确跳过。
    #[test]
    fn real_catalog_replays_all_35_fixture_events() {
        let Some(db) = std::env::var_os("HEARCLEAR_POLICE_METADATA") else {
            eprintln!(
                "SKIP real_catalog_replays_all_35_fixture_events: \
                 set HEARCLEAR_POLICE_METADATA to police-metadata.sqlite to enable"
            );
            return;
        };
        let fixture: Value =
            serde_json::from_str(include_str!("../tests/data/police_log_20261215.json")).unwrap();
        let events = fixture["events"].as_array().unwrap();
        assert_eq!(events.len(), 35, "fixture must contain all 35 events");
        assert_eq!(fixture["event_count"], 35);
        let catalog = Catalog::open(std::path::Path::new(&db)).unwrap();
        let mut status = Status::default();
        let mut resolved_some = 0usize;
        let mut resolved_none = 0usize;
        let mut reports_with_facts = 0usize;
        let mut total_facts = 0usize;
        let mut rejected_effects = 0usize;

        for event in events {
            let seq = event["seq"].as_u64().unwrap();
            let id = event["asset_id"].as_str().unwrap();
            let onset = event["simulated_onset_s"].as_f64().unwrap();
            let confirmed = event["simulated_confirmed_s"].as_f64().unwrap();
            assert_eq!(event["metadata_found"], true, "seq {seq} missing metadata");
            status
                .observe(Some(&catalog), id, onset, confirmed, || {
                    Ok(vec![id.to_string()])
                })
                .unwrap();
            let report = catalog.resolve(&[id.to_string()]).unwrap();
            match &report {
                Some(report) => {
                    resolved_some += 1;
                    if !report.facts.is_empty() {
                        reports_with_facts += 1;
                    }
                    total_facts += report.facts.len();
                    if report.facts.iter().any(|fact| fact.operation == "reject") {
                        rejected_effects += 1;
                    }
                }
                None => resolved_none += 1,
            }

            let card = status
                .display_card(confirmed)
                .unwrap_or_else(|| panic!("seq {seq} produced no card"));
            let heading = display_card_heading(&card);
            let text = display_card_text(&card);
            let ctx = status.facts.status_context(confirmed);
            match seq {
                1 => {
                    assert_eq!(heading, "警情动态", "seq 1");
                    assert!(text.contains("健壮，白人男性"), "seq 1 text: {text}");
                }
                2 => {
                    assert_eq!(heading, "疑似发现目标", "seq 2");
                    assert!(text.contains("健壮，白人男性"));
                }
                3 | 4 => {
                    assert_eq!(heading, "疑似发现目标", "seq {seq}");
                    assert!(text.contains("健壮，白人男性"));
                }
                5 => {
                    assert_eq!(heading, "失去目视", "seq 5 independent loss heading");
                    assert!(ctx.search.is_none(), "loss does not imply an active search");
                    assert_eq!(ctx.loss.as_ref().map(|s| s.text.as_str()), Some("失去目视"));
                }
                6 | 7 | 8 => {
                    assert_eq!(heading, "失去目视", "seq {seq} normal report keeps loss");
                    assert!(text.contains("健壮，白人男性"));
                }
                9 => {
                    assert_eq!(heading, "区域警戒", "seq 9");
                    assert!(ctx.heat.is_some());
                    assert!(text.contains("健壮，白人男性"), "heat keeps appearance");
                }
                10 => {
                    assert_eq!(heading, "区域警戒");
                    assert!(text.contains("载具 · 追踪器信号正常"), "seq 10: {text}");
                    assert!(!text.contains("收到追踪器通报"), "seq 10 duplicate: {text}");
                    assert!(!text.contains("追踪器通报"), "seq 10 duplicate: {text}");
                }
                11 => {
                    assert_eq!(heading, "区域警戒");
                    assert!(text.contains("载具 · 追踪器信号正常"));
                }
                12 => {
                    assert_eq!(heading, "区域警戒");
                    assert!(text.contains("通报方向：向西"), "seq 12: {text}");
                    assert!(text.contains("通报载具：超级跑车"), "seq 12: {text}");
                    assert!(!text.contains("通报地点"), "no fake place: {text}");
                    let direction_key = FieldKey {
                        target: "location".into(),
                        subject: String::new(),
                        detail: "travel_direction".into(),
                    };
                    let direction = status
                        .facts
                        .fields
                        .get(&direction_key)
                        .expect("direction field");
                    assert_eq!(direction.observed_at, 45.0);
                    assert_eq!(direction.value("direction"), "向西");
                }
                13 => {
                    assert!(
                        text.contains("通报方向：向西"),
                        "direction persists: {text}"
                    );
                    assert!(text.contains("通报载具：匹西亚狂热"), "seq 13: {text}");
                    let direction_key = FieldKey {
                        target: "location".into(),
                        subject: String::new(),
                        detail: "travel_direction".into(),
                    };
                    let direction = status.facts.fields.get(&direction_key).unwrap();
                    assert_eq!(
                        direction.observed_at, 45.0,
                        "model update must not renew direction time"
                    );
                }
                14 => {
                    assert!(text.contains("载具 · 追踪器信号恢复"), "seq 14: {text}");
                    assert!(text.contains("通报方向：向西"));
                    let tracker_key = FieldKey {
                        target: "tracker".into(),
                        subject: String::new(),
                        detail: String::new(),
                    };
                    let tracker = status.facts.fields.get(&tracker_key).unwrap();
                    assert_eq!(tracker.value("state"), "restored");
                }
                15 => {
                    assert!(text.contains("载具 · 追踪器信号丢失"), "seq 15: {text}");
                    assert!(text.contains("通报方向：向西"));
                    let tracker_key = FieldKey {
                        target: "tracker".into(),
                        subject: String::new(),
                        detail: String::new(),
                    };
                    let tracker = status.facts.fields.get(&tracker_key).unwrap();
                    assert_eq!(tracker.value("state"), "lost");
                }
                16 => {
                    assert_eq!(heading, "区域警戒");
                    assert!(text.contains("最后通报向西"), "stale direction: {text}");
                    assert!(text.contains("通报载具：匹西亚狂热"));
                }
                17 | 18 | 19 => {
                    assert_eq!(heading, "区域警戒", "seq {seq}");
                    assert!(text.contains("通报载具：匹西亚狂热"));
                    assert!(!text.contains("通报方向"), "direction hidden: {text}");
                    assert!(text.contains("追踪器信号丢失"), "seq {seq}: {text}");
                }
                20 => {
                    assert_eq!(
                        heading, "警方发现目标",
                        "unknown-source loss is not a reliable police loss; officer visual is a fresh sighting"
                    );
                    assert!(ctx.sighting.is_some());
                    assert!(ctx.regained.is_none());
                }
                21 => {
                    assert_eq!(
                        heading, "警方发现目标",
                        "unknown-source visual must not overwrite or outrank officer sighting"
                    );
                    assert!(!text.contains("重新目视"), "seq 21: {text}");
                    assert!(text.contains("追踪器信号丢失"));
                }
                22 => {
                    assert_eq!(heading, "警方发现目标");
                    assert!(ctx.scoped_loss.is_some(), "vehicle loss stays scoped");
                    assert!(ctx.visual.is_some(), "latest police visual remains");
                    assert!(ctx.loss.is_none(), "vehicle loss is not global loss");
                }
                23 => {
                    assert_eq!(heading, "失去目视", "seq 23 global loss + wantedPhase");
                    assert!(text.contains("健壮，白人男性"));
                    assert!(ctx.search.is_none(), "search not fabricated from heat");
                }
                24 => {
                    assert_eq!(heading, "失去目视");
                    assert!(text.contains("通报载具：匹西亚狂热"));
                }
                25 => {
                    assert_eq!(
                        heading, "重新目视",
                        "newer officer visual beats old wantedPhase visual_lost"
                    );
                    assert!(text.contains("通报载具：匹西亚狂热"));
                }
                26 => {
                    assert_eq!(
                        heading, "重新目视",
                        "newer vehicle loss does not override older police regained"
                    );
                    assert!(ctx.scoped_loss.is_some());
                }
                27 => {
                    assert_eq!(heading, "失去目视", "seq 27 global loss");
                    assert!(text.contains("最后已知载具：匹西亚狂热"));
                }
                28 | 29 | 30 => {
                    assert_eq!(heading, "失去目视", "seq {seq}");
                    assert!(text.contains("最后已知载具：匹西亚狂热"));
                }
                31 => {
                    assert_eq!(
                        heading, "区域警戒",
                        "new heat after loss wins heading but loss stays in context"
                    );
                    assert!(ctx.loss.is_some());
                    assert!(!text.contains("通报地点"), "no fake search place");
                }
                32 => {
                    assert_eq!(heading, "区域警戒");
                    assert!(text.contains("健壮，白人男性"));
                }
                33 => {
                    assert_eq!(heading, "区域警戒");
                    assert!(ctx.search.is_none());
                }
                34 => {
                    assert_eq!(heading, "区域警戒");
                    assert!(
                        text.contains("健壮，白人男性，金色短发"),
                        "seq 34 combined person: {text}"
                    );
                }
                35 => {
                    assert_eq!(
                        heading, "区域警戒",
                        "possible comment does not change heading"
                    );
                    assert!(text.contains("健壮，白人男性，金色短发"));
                }
                other => panic!("unexpected seq {other}"),
            }
        }
        eprintln!(
            "real replay: 35 events, resolved_some={resolved_some}, \
             resolved_none={resolved_none}, reports_with_facts={reports_with_facts}, \
             total_facts={total_facts}, rejected_effects={rejected_effects}"
        );
        assert_eq!(resolved_some + resolved_none, 35);
        assert_eq!(
            resolved_none, 0,
            "real Catalog resolves every fixture event (13 with zero facts)"
        );
        assert_eq!(resolved_some, 35);
        assert_eq!(
            reports_with_facts, 22,
            "22 events carry facts; 13 resolve with zero facts"
        );
        assert_eq!(
            total_facts, 33,
            "all normalized fixture facts are exercised"
        );
        assert_eq!(
            rejected_effects, 0,
            "fixture has no rejected fact effects in the current catalog"
        );
    }

    fn sha256_file(path: &std::path::Path) -> String {
        use sha2::{Digest, Sha256};
        let mut file = std::fs::File::open(path).expect("open for sha256");
        let mut digest = Sha256::new();
        let mut buffer = vec![0u8; 1024 * 1024];
        loop {
            use std::io::Read;
            let read = file.read(&mut buffer).expect("read for sha256");
            if read == 0 {
                break;
            }
            digest.update(&buffer[..read]);
        }
        format!("{:x}", digest.finalize())
    }

    fn sha256_bytes(bytes: &[u8]) -> String {
        use sha2::{Digest, Sha256};
        format!("{:x}", Sha256::digest(bytes))
    }

    fn card_json(card: Option<&display_model::DisplayCard>) -> serde_json::Value {
        use serde_json::json;
        let Some(card) = card else {
            return Value::Null;
        };
        let title = card
            .heading
            .spans
            .iter()
            .map(|span| span.text.as_str())
            .collect::<String>();
        let lines: Vec<String> = card.line_texts();
        let spans: Vec<serde_json::Value> = card
            .heading
            .spans
            .iter()
            .map(|span| {
                json!({
                    "text": span.text,
                    "tone": format!("{:?}", span.tone),
                    "freshness": format!("{:?}", span.freshness),
                    "certainty": format!("{:?}", span.certainty),
                    "component": span.component,
                    "component_revision": span.component_revision,
                    "fact_refs": span.fact_refs,
                })
            })
            .chain(card.blocks.iter().flat_map(|block| {
                block
                    .lines
                    .iter()
                    .chain(block.people.iter().flat_map(|person| person.lines.iter()))
                    .flat_map(|line| line.spans.iter())
                    .map(|span| {
                        json!({
                            "text": span.text,
                            "tone": format!("{:?}", span.tone),
                            "freshness": format!("{:?}", span.freshness),
                            "certainty": format!("{:?}", span.certainty),
                            "component": span.component,
                            "component_revision": span.component_revision,
                            "fact_refs": span.fact_refs,
                        })
                    })
            }))
            .collect();
        json!({
            "title": title,
            "title_event_time": card.heading.time.as_ref().map(|time| time.reference_at),
            "time_text": card.heading.time.as_ref().map(|time| time.bucket_text.clone()),
            "lines": lines,
            "tone": format!("{:?}", card.heading.tone),
            "spans": spans,
            "visible_signature": card.visible_signature(),
            "built_at": card.built_at,
            "last_effective_report_at": card.last_effective_report_at,
        })
    }

    fn facts_json(status: &Status, now: f64) -> (Vec<serde_json::Value>, Vec<serde_json::Value>) {
        use serde_json::json;
        let views = status.facts.fact_views(now);
        let visible: Vec<serde_json::Value> = views
            .iter()
            .filter(|view| view.freshness.visible())
            .map(|view| {
                json!({
                    "fact_id": view.fact_id(),
                    "subject": view.subject_id,
                    "slot": view.slot,
                    "detail": view.detail,
                    "target": view.target,
                    "text": view.text,
                    "source": view.evidence_source,
                    "report_source": view.report_source,
                    "certainty": format!("{:?}", view.certainty_profile.evidence),
                    "action_phase": view.action_phase,
                    "observed_at": view.observed_at,
                    "last_reported_at": view.last_reported_at,
                    "age_s": view.age_seconds,
                    "lifecycle": format!("{:?}", view.freshness),
                    "component_revision": view.revision,
                })
            })
            .collect();
        let visible_ids: std::collections::HashSet<String> =
            views.iter().map(|view| view.fact_id()).collect();
        let mut hidden = Vec::new();
        for (key, field) in &status.facts.fields {
            let id = if key.subject.is_empty() {
                format!("{}/{}", key.target, key.detail)
            } else {
                format!("{}/{}/{}", key.target, key.detail, key.subject)
            };
            if !visible_ids.contains(&id) {
                let freshness = lifecycle::view(
                    &key.target,
                    &key.detail,
                    &field.values,
                    field.observed_at,
                    now,
                )
                .state;
                hidden.push(json!({
                    "fact_id": id,
                    "lifecycle": format!("{:?}", freshness),
                    "reason": "hidden_or_not_renderable_at_this_time",
                    "observed_at": field.observed_at,
                }));
            }
        }
        (visible, hidden)
    }

    fn replay_snapshot(
        status: &mut Status,
        now: f64,
        meta: &serde_json::Value,
    ) -> serde_json::Value {
        use serde_json::json;
        let card = status.display_card(now);
        let (visible, hidden) = facts_json(status, now);
        let card_view = card_json(card.as_ref());
        let actual_pass = card
            .as_ref()
            .is_some_and(|card| card.line_texts().iter().all(|line| !line.trim().is_empty()));
        json!({
            "version": env!("CARGO_PKG_VERSION"),
            "scenario_id": meta["scenario_id"],
            "fixture_hash": meta["fixture_hash"],
            "metadata_hash": meta["metadata_hash"],
            "event_no": meta["event_no"],
            "source_log_line": meta["source_log_line"],
            "simulated_time_s": now,
            "time_basis": "fixture_simulated_confirmed",
            "asset_id": meta["asset_id"],
            "occurrence_id": meta["occurrence_id"],
            "onset": meta["onset"],
            "confirmed_at": meta["confirmed_at"],
            "original_radio_text": meta["original_radio_text"],
            "normalized_recipe": meta["normalized_recipe"],
            "incident_id": card.as_ref().map(|card| card.incident_epoch.clone()),
            "phase": card.as_ref().map(|card| card.heading.spans.iter().map(|s| s.text.as_str()).collect::<String>()),
            "phase_observed_at": card.as_ref().and_then(|card| card.heading.time.as_ref().map(|t| t.reference_at)),
            "card_last_report_at": card.as_ref().and_then(|card| card.last_effective_report_at),
            "facts_visible": visible,
            "facts_hidden": hidden,
            "card": card_view,
            "expected": {
                "status": "diagnostic_export_only",
                "note": "semantic assertions are in real_catalog_replays_all_35_fixture_events and P01-P16 tests; per-step expected text not fabricated here"
            },
            "actual_pass": actual_pass,
            "reason": if actual_pass { "card_present_with_nonempty_lines" } else { "card_missing_or_empty_line" },
            "assertion_results": {
                "card_present": card.is_some(),
                "no_empty_line": actual_pass,
            },
        })
    }

    /// V5 E14：用真实 Catalog 与生产 `Status::observe`/`display_card` 导出 35 条事件
    /// 的 before/after 快照与人类可读文本，并在 20/60/120/180/300/600 秒输出时间推进快照。
    /// 需要 HEARCLEAR_POLICE_METADATA；目录取 HEARCLEAR_POLICE_REPLAY_DIR，默认 artifacts。
    #[test]
    fn real_catalog_replay_trace_exports_before_after_snapshots() {
        let Some(db) = std::env::var_os("HEARCLEAR_POLICE_METADATA") else {
            eprintln!(
                "SKIP real_catalog_replay_trace_exports_before_after_snapshots: \
                 set HEARCLEAR_POLICE_METADATA to police-metadata.sqlite to enable"
            );
            return;
        };
        let fixture_text = include_str!("../tests/data/police_log_20261215.json");
        let fixture: Value = serde_json::from_str(fixture_text).unwrap();
        let events = fixture["events"].as_array().unwrap();
        assert_eq!(events.len(), 35);
        let db_path = std::path::Path::new(&db);
        let metadata_hash = std::env::var("HEARCLEAR_POLICE_METADATA_HASH")
            .ok()
            .unwrap_or_else(|| sha256_file(db_path));
        let fixture_hash = sha256_bytes(fixture_text.as_bytes());
        let out_dir = std::env::var_os("HEARCLEAR_POLICE_REPLAY_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from("artifacts"));
        std::fs::create_dir_all(&out_dir).expect("create replay artifact dir");
        let catalog = Catalog::open(db_path).unwrap();
        let mut status = Status::default();
        let base_meta = serde_json::json!({
            "scenario_id": "fixture_35_replay",
            "fixture_hash": fixture_hash,
            "metadata_hash": metadata_hash,
        });
        let mut before_lines = Vec::new();
        let mut after_lines = Vec::new();
        let mut readable = String::new();
        readable.push_str("# HearClear V5 Police Replay (real Catalog, production Status::observe/display_card)\n");
        readable.push_str(&format!(
            "fixture_sha256={fixture_hash}\nmetadata_sha256={metadata_hash}\n\n"
        ));

        for event in events {
            let seq = event["seq"].as_u64().unwrap();
            let id = event["asset_id"].as_str().unwrap();
            let onset = event["simulated_onset_s"].as_f64().unwrap();
            let confirmed = event["simulated_confirmed_s"].as_f64().unwrap();
            let line = event["log_line"].as_u64().unwrap_or(0);
            let meta = serde_json::json!({
                "scenario_id": base_meta["scenario_id"],
                "fixture_hash": base_meta["fixture_hash"],
                "metadata_hash": base_meta["metadata_hash"],
                "event_no": seq,
                "source_log_line": line,
                "asset_id": id,
                "occurrence_id": format!("{id}@{onset:.3}"),
                "onset": onset,
                "confirmed_at": confirmed,
                "original_radio_text": event["utterance_en"],
                "normalized_recipe": catalog.resolve(&[id.to_string()]).ok().flatten().map(|report| {
                    serde_json::json!({
                        "asset_id": report.asset_id,
                        "facts": report.facts.len(),
                    })
                }),
            });
            // before：事件生效前同一时刻的卡片；after：生产 observe 之后同一时刻。
            let before = replay_snapshot(&mut status, confirmed, &meta);
            before_lines.push(serde_json::to_string(&before).unwrap());
            status
                .observe(Some(&catalog), id, onset, confirmed, || {
                    Ok(vec![id.to_string()])
                })
                .unwrap();
            let after = replay_snapshot(&mut status, confirmed, &meta);
            let text = status
                .display_card(confirmed)
                .map(|card| card.line_texts().join(" | "))
                .unwrap_or_else(|| "<no card>".into());
            readable.push_str(&format!(
                "## #{seq} t={confirmed:.1}s asset={id} onset={onset:.1}s line={line}\n\
                 radio: {}\ncard: {}\n\n",
                event["utterance_en"].as_str().unwrap_or(""),
                text
            ));
            after_lines.push(serde_json::to_string(&after).unwrap());
        }
        let last_confirmed = events
            .last()
            .and_then(|event| event["simulated_confirmed_s"].as_f64())
            .unwrap_or(0.0);
        let mut next_event = 36u64;
        for delta in [20.0, 60.0, 120.0, 180.0, 300.0, 600.0] {
            let now = last_confirmed + delta;
            let meta = serde_json::json!({
                "scenario_id": base_meta["scenario_id"],
                "fixture_hash": base_meta["fixture_hash"],
                "metadata_hash": base_meta["metadata_hash"],
                "event_no": next_event,
                "source_log_line": Value::Null,
                "asset_id": Value::Null,
                "occurrence_id": format!("time_advance+{delta:.0}s@{}", last_confirmed),
                "onset": Value::Null,
                "confirmed_at": now,
                "original_radio_text": Value::Null,
                "normalized_recipe": Value::Null,
            });
            let after = replay_snapshot(&mut status, now, &meta);
            let text = status
                .display_card(now)
                .map(|card| card.line_texts().join(" | "))
                .unwrap_or_else(|| "<no card>".into());
            readable.push_str(&format!(
                "## time +{delta:.0}s t={now:.1}s\ncard: {text}\n\n"
            ));
            after_lines.push(serde_json::to_string(&after).unwrap());
            before_lines.push(serde_json::to_string(&serde_json::json!({"event_no": next_event, "before": "not_applicable_time_advance"})).unwrap());
            next_event += 1;
        }
        std::fs::write(
            out_dir.join("police_replay_before.jsonl"),
            before_lines.join("\n") + "\n",
        )
        .unwrap();
        std::fs::write(
            out_dir.join("police_replay_after.jsonl"),
            after_lines.join("\n") + "\n",
        )
        .unwrap();
        std::fs::write(out_dir.join("police_replay_readable.txt"), readable).unwrap();
    }

    // ------------------------------------------------------------------
    // V5 E14 P01-P16 警情专项模拟（生产 Status::apply/display_card/observe）
    // ------------------------------------------------------------------
    fn police_visual(state: &str, observer: Option<&str>) -> Value {
        let mut values = serde_json::json!({"state": state, "targetKind": "person"});
        if let Some(observer) = observer {
            values["observerId"] = Value::String(observer.into());
        }
        serde_json::json!({
            "target": "visual",
            "values": values,
            "qualifiers": {"evidence_source": "officer"}
        })
    }

    #[test]
    fn p01_global_visual_transitions_keep_title_authoritative() {
        let mut status = Status::default();
        status.apply(
            reviewed(serde_json::json!([
                {"target":"wantedPhase","values":{"state":"pursuit","level":3}},
                police_visual("visual", None)
            ])),
            10.0,
            10.0,
        );
        assert!(display_card_heading(&status.display_card(10.5).unwrap()).contains("追捕"));
        status.apply(
            reviewed(serde_json::json!([police_visual("lost", None)])),
            20.0,
            20.0,
        );
        assert_eq!(
            display_card_heading(&status.display_card(20.5).unwrap()),
            "失去目视"
        );
        status.apply(
            reviewed(serde_json::json!([police_visual("regained", None)])),
            30.0,
            30.0,
        );
        assert_eq!(
            display_card_heading(&status.display_card(30.5).unwrap()),
            "重新目视"
        );
        status.apply(
            reviewed(serde_json::json!([police_visual("lost", None)])),
            40.0,
            40.0,
        );
        assert_eq!(
            display_card_heading(&status.display_card(40.5).unwrap()),
            "失去目视"
        );
    }

    #[test]
    fn p02_vehicle_loss_keeps_person_visual_scoped() {
        let mut status = Status::default();
        status.apply(
            reviewed(serde_json::json!([
                {"target":"wantedPhase","values":{"state":"pursuit","level":2}},
                police_visual("visual", None)
            ])),
            10.0,
            10.0,
        );
        status.apply(
            reviewed(serde_json::json!([{
                "target":"visual",
                "values":{"state":"lost","subjectScope":"suspect_vehicle"},
                "qualifiers":{"evidence_source":"officer"}
            }])),
            12.0,
            12.0,
        );
        let ctx = status.facts.status_context(12.5);
        assert!(ctx.visual.is_some(), "person sighting stays valid");
        assert!(
            ctx.loss.is_none(),
            "vehicle loss cannot become global person loss"
        );
        assert!(ctx.scoped_loss.is_some());
        assert!(display_card_heading(&status.display_card(12.5).unwrap()).contains("追捕"));
    }

    #[test]
    fn p03_search_request_order_execute_stop_lifecycle() {
        let mut status = Status::default();
        status.apply(
            reviewed(serde_json::json!([
                {"target":"wantedPhase","values":{"state":"visual_lost"}},
                {"target":"search","values":{"state":"requested"}}
            ])),
            10.0,
            10.0,
        );
        assert!(display_card_heading(&status.display_card(11.0).unwrap()).contains("搜寻"));
        status.apply(
            reviewed(serde_json::json!([{"target":"search","values":{"state":"ordered"}}])),
            12.0,
            12.0,
        );
        let ordered = display_card_text(&status.display_card(12.5).unwrap());
        assert!(ordered.contains("已下令搜寻"), "{ordered}");
        assert!(
            !ordered.contains("正在搜寻"),
            "命令不能写成正在执行: {ordered}"
        );
        status.apply(
            reviewed(serde_json::json!([{"target":"search","values":{"state":"active"}}])),
            14.0,
            14.0,
        );
        assert!(display_card_text(&status.display_card(14.5).unwrap()).contains("正在搜寻"));
        status.apply(
            reviewed(serde_json::json!([{"target":"search","values":{"state":"standdown"}}])),
            16.0,
            16.0,
        );
        let stopped = display_card_text(&status.display_card(16.5).unwrap());
        assert!(!stopped.contains("正在搜寻"), "{stopped}");
        // 历史化发生在下一时间边界，且不重写停止事实。
        let _ = status.display_card(100.0);
    }

    #[test]
    fn p04_direction_only_survives_vehicle_update_and_ages_at_its_own_clock() {
        let mut status = Status::default();
        status.apply(
            reviewed(serde_json::json!([
                {"target":"location","values":{"role":"suspect_travel_direction","direction":"向西"}}
            ])),
            10.0,
            10.0,
        );
        status.apply(
            reviewed(serde_json::json!([
                {"target":"mobility","values":{"mode":"car","model":"超级跑车"}}
            ])),
            12.0,
            12.0,
        );
        let key = FieldKey {
            target: "location".into(),
            subject: String::new(),
            detail: "travel_direction".into(),
        };
        let direction = status.facts.fields.get(&key).unwrap();
        assert_eq!(
            direction.observed_at, 10.0,
            "vehicle update must not refresh direction"
        );
        assert!(display_card_text(&status.display_card(13.0).unwrap()).contains("通报方向：向西"));
        assert!(display_card_text(&status.display_card(25.5).unwrap()).contains("最后通报向西"));
        assert!(!display_card_text(&status.display_card(30.5).unwrap()).contains("向西"));
    }

    #[test]
    fn p05_vehicle_report_is_not_escalated_to_confirmed_driving() {
        // 只通报载具/方向，不升级成“已确认驾驶”；不确定来源的威胁也不写成确认。
        let mut status = Status::default();
        status.apply(
            reviewed(serde_json::json!([
                {"target":"mobility","values":{"mode":"car","model":"轿车"}},
                {"target":"threat","values":{"certainty":"confirmed","armed":true},"qualifiers":{"evidence_source":"unknown"}}
            ])),
            10.0,
            10.0,
        );
        let text = display_card_text(&status.display_card(11.0).unwrap());
        assert!(!text.contains("确认驾驶"), "{text}");
        assert!(text.contains("通报持械"), "{text}");
        assert!(!text.contains("确认持械"), "{text}");
    }

    #[test]
    fn p06_appearance_merges_per_subject_and_tracks_component_revision() {
        let mut status = Status::default();
        status.apply(
            reviewed(serde_json::json!([
                {"target":"appearance","values":{"subjectId":"first","attributes":{"demographics":{"description":"白人男性"},"build":{"description":"健壮"}}}},
                {"target":"appearance","values":{"subjectId":"second","description":"戴眼镜"}}
            ])),
            10.0,
            10.0,
        );
        status.apply(
            reviewed(serde_json::json!([
                {"target":"appearance","values":{"subjectId":"first","attribute":"build","description":"瘦削"}}
            ])),
            12.0,
            12.0,
        );
        let text = display_card_text(&status.display_card(13.0).unwrap());
        assert!(text.contains("健壮") || text.contains("瘦削"));
        assert!(
            !text.contains("健壮"),
            "updated component must replace old text: {text}"
        );
        assert!(text.contains("瘦削"), "{text}");
        assert!(
            text.contains("戴眼镜"),
            "second subject must stay separate: {text}"
        );
        let views = status.facts.fact_views(13.0);
        let appearance: Vec<_> = views
            .iter()
            .filter(|view| view.target == "appearance")
            .collect();
        assert!(
            appearance.len() >= 2,
            "two subjects must remain distinct views: {:?}",
            appearance
                .iter()
                .map(|view| (view.subject_id.clone(), view.text.clone()))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn p07_tracker_restore_loss_restore_out_of_order_keeps_latest() {
        let mut status = Status::default();
        status.apply(
            reviewed(serde_json::json!([{"target":"tracker","values":{"state":"active","trackedObject":"vehicle"}}])),
            10.0,
            10.0,
        );
        status.apply(
            reviewed(serde_json::json!([{"target":"tracker","values":{"state":"restored","trackedObject":"vehicle"}}])),
            20.0,
            20.0,
        );
        // 旧报告迟到：不能把已恢复的状态倒退成丢失。
        status.apply(
            reviewed(serde_json::json!([{"target":"tracker","values":{"state":"lost","trackedObject":"vehicle"}}])),
            15.0,
            21.0,
        );
        let text = display_card_text(&status.display_card(21.5).unwrap());
        assert!(text.contains("追踪器信号恢复"), "{text}");
        assert_eq!(
            text.matches("追踪器信号").count(),
            1,
            "no duplicate tracker line: {text}"
        );
        status.apply(
            reviewed(serde_json::json!([{"target":"tracker","values":{"state":"lost","trackedObject":"vehicle"}}])),
            22.0,
            22.0,
        );
        let lost = display_card_text(&status.display_card(22.5).unwrap());
        assert!(lost.contains("追踪器信号丢失"), "{lost}");
        assert_eq!(lost.matches("追踪器信号").count(), 1, "{lost}");
    }

    #[test]
    fn p08_support_in_transit_and_withdrawn_lifecycle() {
        let mut status = Status::default();
        status.apply(
            reviewed(serde_json::json!([
                {"target":"wantedPhase","values":{"state":"pursuit","level":2}},
                {"target":"deployment","values":{"unit":"空中单位","stage":"en_route"}}
            ])),
            100.0,
            100.0,
        );
        assert!(display_card_text(&status.display_card(105.0).unwrap()).contains("空中单位在途"));
        assert!(display_card_text(&status.display_card(150.0).unwrap()).contains("空中单位"));
        // 后面还有有效更新，整轮不会在 120 秒静默时被清空；支援行自己的寿命
        // 照常走（在途 30/60/180，180 秒从卡面收起）。
        status.apply(
            reviewed(serde_json::json!([{"target":"threat","values":{"label":"持械"}}])),
            200.0,
            200.0,
        );
        assert!(!display_card_text(&status.display_card(282.0).unwrap()).contains("空中单位"));
        status.apply(
            reviewed(serde_json::json!([{"target":"deployment","values":{"unit":"特警","stage":"on_scene"}}])),
            300.0,
            300.0,
        );
        status.apply(
            reviewed(serde_json::json!([{"target":"deployment","values":{"unit":"特警","stage":"withdrawn"}}])),
            302.0,
            302.0,
        );
        let text = display_card_text(&status.display_card(303.0).unwrap());
        assert!(
            !text.contains("特警已到场"),
            "old stage must be replaced: {text}"
        );
        assert!(
            text.contains("特警已撤离"),
            "withdrawn is shown as the final status: {text}"
        );
    }

    #[test]
    fn p09_tracker_lost_and_restored_hide_boundaries() {
        let mut status = Status::default();
        status.apply(
            reviewed(serde_json::json!([{"target":"tracker","values":{"state":"lost","trackedObject":"vehicle"}}])),
            100.0,
            100.0,
        );
        assert!(display_card_text(&status.display_card(219.5).unwrap()).contains("追踪器信号丢失"));
        let hidden_lost = status
            .display_card(221.0)
            .map(|card| card.line_texts().join(""))
            .unwrap_or_default();
        assert!(!hidden_lost.contains("追踪器信号"), "{hidden_lost}");
        let mut restored = Status::default();
        restored.apply(
            reviewed(serde_json::json!([{"target":"tracker","values":{"state":"restored","trackedObject":"vehicle"}}])),
            100.0,
            100.0,
        );
        // 后面还有有效更新，整轮不会在 120 秒静默时被清空，追踪器才走得到
        // 180 秒的隐藏边界（最后一次更新 160 秒 → 静默清空在 280 秒）。
        restored.apply(
            reviewed(serde_json::json!([{"target":"threat","values":{"label":"持械"}}])),
            160.0,
            160.0,
        );
        assert!(
            display_card_text(&restored.display_card(279.5).unwrap()).contains("追踪器信号恢复")
        );
        let hidden_restored = restored
            .display_card(281.0)
            .map(|card| card.line_texts().join(""))
            .unwrap_or_default();
        assert!(!hidden_restored.contains("追踪器信号"), "{hidden_restored}");
    }

    #[test]
    fn p10_time_advances_do_not_keep_old_dynamics_forever() {
        let mut status = Status::default();
        status.apply(
            reviewed(serde_json::json!([
                {"target":"wantedPhase","values":{"state":"pursuit","level":2}},
                police_visual("visual", None),
                {"target":"location","values":{"role":"suspect_travel_direction","direction":"向北"}},
                {"target":"tracker","values":{"state":"lost","trackedObject":"vehicle"}}
            ])),
            100.0,
            100.0,
        );
        for advance in [20.0, 60.0, 120.0, 180.0, 300.0, 600.0] {
            let card = status.display_card(100.0 + advance);
            let text = card
                .map(|card| card.line_texts().join(" | "))
                .unwrap_or_default();
            assert!(!text.contains("空行"), "{advance}");
            if advance >= 20.0 {
                assert!(
                    !text.contains("向北"),
                    "direction hidden by {advance}s: {text}"
                );
            }
            if advance >= 120.0 {
                assert!(
                    !text.contains("追踪器信号"),
                    "tracker hidden by {advance}s: {text}"
                );
            }
        }
    }

    #[test]
    fn p11_new_incident_isolated_from_ended_incident_and_late_reports() {
        let mut status = Status::default();
        status.apply(
            reviewed(serde_json::json!([
                {"target":"wantedPhase","values":{"state":"pursuit","level":3}},
                {"target":"appearance","values":{"description":"旧风貌"}}
            ])),
            100.0,
            100.0,
        );
        assert!(status.end_pursuit(110.0));
        status.apply(
            reviewed(
                serde_json::json!([{"target":"appearance","values":{"description":"迟到旧报"}}]),
            ),
            105.0,
            112.0,
        );
        assert!(!display_card_text(&status.display_card(112.5).unwrap()).contains("迟到旧报"));
        status.apply(
            reviewed(serde_json::json!([{"target":"wantedPhase","values":{"state":"heat"}}])),
            113.0,
            113.0,
        );
        status.apply(
            reviewed(
                serde_json::json!([{"target":"appearance","values":{"description":"新风貌"}}]),
            ),
            114.0,
            114.0,
        );
        let text = display_card_text(&status.display_card(115.0).unwrap());
        assert!(text.contains("新风貌"), "{text}");
        assert!(!text.contains("旧风貌"), "{text}");
        assert!(!text.contains("迟到旧报"), "{text}");
    }

    #[test]
    fn p12_same_occurrence_observed_once() {
        let mut status = Status::default();
        // C02：没有 catalog / 查找失败不登记成功去重，同一实例保持可重试。
        status
            .observe(None, "seg-1", 10.0, 10.5, || unreachable!())
            .unwrap();
        status
            .observe(None, "seg-1", 10.0, 10.6, || unreachable!())
            .unwrap();
        assert_eq!(status.recent.len(), 0, "failed lookup must remain eligible");
        // 成功解析出报告后，同一 (asset, onset) 重复确认只算一个实例。
        status.remember_report("seg-1", 10.0);
        status
            .observe(None, "seg-1", 10.0, 10.6, || unreachable!())
            .unwrap();
        assert_eq!(status.recent.len(), 1);
        // 极晚送达的旧实例被历史窗口拒绝（旧 recent 也同时被清理）。
        status
            .observe(None, "seg-2", 10.0, 200.0, || unreachable!())
            .unwrap();
        assert_eq!(
            status.recent.len(),
            0,
            "stale instance must not be admitted"
        );
    }

    #[test]
    fn p13_p14_title_event_time_is_not_refreshed_by_appearance_update() {
        let mut status = Status::default();
        status.apply(
            reviewed(serde_json::json!([
                {"target":"wantedPhase","values":{"state":"pursuit","level":3}},
                police_visual("lost", None)
            ])),
            100.0,
            100.0,
        );
        status.apply(
            reviewed(serde_json::json!([
                {"target":"appearance","values":{"description":"新补充外貌"}}
            ])),
            130.0,
            130.0,
        );
        let card = status.display_card(131.0).unwrap();
        let heading_at = card.heading.time.as_ref().map(|time| time.reference_at);
        assert_eq!(
            heading_at,
            Some(100.0),
            "标题时间必须跟随标题事件（失去目视 100s），不能被 130s 外貌更新刷新"
        );
        assert_eq!(card.last_effective_report_at, Some(130.0));
        let text = display_card_text(&card);
        assert!(text.contains("新补充外貌"), "{text}");
    }

    #[test]
    fn p15_temporal_boundary_redraw_is_deterministic() {
        let mut status = Status::default();
        status.apply(
            reviewed(serde_json::json!([
                {"target":"location","values":{"role":"suspect_travel_direction","direction":"向北"}}
            ])),
            100.0,
            100.0,
        );
        let a = status.display_card(110.0).expect("card");
        let b = status.display_card(110.0).expect("card");
        assert_eq!(a.visible_signature(), b.visible_signature());
        assert_eq!(a.line_texts(), b.line_texts());
        let fresh = status.display_card(103.0).expect("fresh card");
        assert!(fresh.line_texts().join("").contains("向北"));
        let stale = status.display_card(117.0).expect("stale card");
        assert_ne!(fresh.visible_signature(), stale.visible_signature());
        assert!(stale.line_texts().join("").contains("最后通报"));
        let hidden = status
            .display_card(124.0)
            .map(|card| card.line_texts().join(""))
            .unwrap_or_default();
        assert!(!hidden.contains("向北"));
    }

    #[test]
    fn p16_long_text_and_two_people_keep_lines_whole_and_unique() {
        let mut status = Status::default();
        status.apply(
            reviewed(serde_json::json!([
                {"target":"wantedPhase","values":{"state":"pursuit","level":3}},
                {"target":"appearance","values":{"subjectId":"first","name":"甲","identityConfirmed":"true","description":"这是一段很长的外貌补充描述用于检查裁剪不会产生半行或重复标题"}},
                {"target":"appearance","values":{"subjectId":"second","name":"乙","identityConfirmed":"true","description":"第二个人物的外貌描述"}},
                {"target":"clothing","values":{"subjectId":"first","parts":{"top":{"type":"夹克","colorLabel":"灰色"}}}},
                {"target":"clothing","values":{"subjectId":"second","parts":{"bottom":"长裤"}}}
            ])),
            100.0,
            100.0,
        );
        let card = status.display_card(101.0).expect("card");
        let lines = card.line_texts();
        assert!(lines.iter().all(|line| !line.trim().is_empty()));
        let headings: Vec<_> = lines
            .iter()
            .filter(|line| line.contains("警情") || line.contains("目视追捕"))
            .collect();
        assert!(headings.len() <= 1, "duplicate title lines: {headings:?}");
        let joined = lines.join("\n");
        assert!(joined.contains("甲") && joined.contains("乙"), "{joined}");
        let signature = card.visible_signature();
        assert_eq!(
            status.display_card(101.0).unwrap().visible_signature(),
            signature,
            "same time compute must be side-effect free"
        );
    }

    /// V6 G09 / P03：L21 实际出现的 `brightly colored超级跑车` 本地化为
    /// `亮色超级跑车`，不猜具体色相；事实原始值保持不变。
    #[test]
    fn g09_brightly_colored_vehicle_is_localized_without_guessing() {
        let mut status = Status::default();
        status.apply(
            reviewed(json!([
                {"target":"mobility","values":{"model":"超级跑车","colorLabel":"brightly colored","mode":"car"}},
                {"target":"wantedPhase","values":{"state":"heat"}}
            ])),
            100.0,
            100.0,
        );
        let card = status.display_card(105.0).expect("display card");
        let text = snapshot(&card);
        assert!(text.contains("驾驶亮色超级跑车"), "{text}");
        assert!(!text.contains("brightly colored"), "{text}");
        // 标题：本卡确实呈现了可见载具特征，简化为「区域警戒」。
        let heading = card
            .heading
            .spans
            .iter()
            .map(|span| span.text.as_str())
            .collect::<String>();
        assert_eq!(heading, "区域警戒");
        // 原始事实不被改写，诊断仍能看到原值。
        let raw = status.card(105.0).expect("legacy card");
        assert!(
            raw.fields
                .iter()
                .any(|field| field.value.contains("brightly colored")),
            "{:?}",
            raw.fields.iter().map(|f| &f.value).collect::<Vec<_>>()
        );
    }

    /// V6 G09：colorKey 归一化映射、中文 label 原样保留、车型已含颜色不重复、
    /// 未知颜色不猜色且省略显示（原始值保留）。
    #[test]
    fn g09_color_key_normalization_model_contains_color_and_unknown() {
        let key_only = display_of(
            json!([{"target":"mobility","values":{"model":"超级跑车","colorKey":"Brightly-Colored","mode":"car"}}]),
            105.0,
        );
        assert!(key_only.contains("驾驶亮色超级跑车"), "{key_only}");
        assert!(!key_only.contains("Brightly-Colored"), "{key_only}");

        let chinese = display_of(
            json!([{"target":"mobility","values":{"model":"轿车","colorLabel":"深蓝色","mode":"car"}}]),
            105.0,
        );
        assert!(chinese.contains("驾驶深蓝色轿车"), "{chinese}");

        let embedded = display_of(
            json!([{"target":"mobility","values":{"model":"红色跑车","colorLabel":"红色","mode":"car"}}]),
            105.0,
        );
        assert_eq!(embedded.matches("红色").count(), 1, "{embedded}");

        let unknown = display_of(
            json!([{"target":"mobility","values":{"model":"超级跑车","colorLabel":"Chartreuse Surprise","mode":"car"}}]),
            105.0,
        );
        assert!(unknown.contains("驾驶超级跑车"), "{unknown}");
        assert!(!unknown.contains("Chartreuse"), "{unknown}");
        // 未知颜色不算「已掌握有效特征」：只剩未知颜色时标题仍提示未知。
        let unknown_only = card_of(
            json!([
                {"target":"mobility","values":{"colorLabel":"Chartreuse Surprise"}},
                {"target":"wantedPhase","values":{"state":"heat"}}
            ]),
            105.0,
        );
        let heading = unknown_only
            .heading
            .spans
            .iter()
            .map(|span| span.text.as_str())
            .collect::<String>();
        assert_eq!(heading, "区域警戒 · 目标特征未知");
    }

    /// V6 G10 / P08：历史威胁只保留一个「上次通报：」前缀，不出现
    /// 「上次通报：通报持械」；Tone 仍为历史威胁，新鲜时文案不变。
    #[test]
    fn g10_historical_threat_prefix_is_not_duplicated() {
        let fresh = card_of(
            json!([{"target":"threat","values":{"certainty":"confirmed","weaponLabel":"手枪"}}]),
            105.0,
        );
        assert!(has_span(
            &fresh,
            "通报持械",
            display_model::Tone::ThreatPossible
        ));

        // 老化后（100 → 225）：威胁 60/120，120 秒后转历史。上游 2.2.6.1 起
        // 连续 120 秒没有有效更新会整轮清空，所以先补一条 200 秒的有效更新
        // 把这一轮续着，威胁才走得到自己的历史档。
        let mut status = Status::default();
        status.apply(
            reviewed(json!([{"target":"threat","values":{"certainty":"confirmed","weaponLabel":"手枪"}}])),
            100.0,
            100.0,
        );
        status.apply(
            reviewed(json!([{"target":"deployment","values":{"unit":"特警","stage":"on_scene"}}])),
            200.0,
            200.0,
        );
        let stale = status.display_card(225.0).expect("stale card");
        let text = snapshot(&stale);
        assert!(text.contains("上次通报：持械"), "{text}");
        assert!(!text.contains("上次通报：通报"), "{text}");
        // 现有渲染策略：历史化行的语气是 Historical（不篡改确定度）。
        assert!(has_span(
            &stale,
            "上次通报：持械",
            display_model::Tone::Historical
        ));
    }

    /// V6 G09/G10：用 L21 实际出现的事实组合驱动生产 Status→Composer→
    /// DisplayCard，验证新卡面文案；设置 HEARCLEAR_V6_ARTIFACTS_DIR 时导出
    /// before（L21 原日志）/after（当前实际输出）与颜色映射表。
    #[test]
    fn g09_g10_l21_card_before_after_uses_production_display_card() {
        let effects = json!([
            {"target":"wantedPhase","values":{"state":"heat"}},
            {"target":"location","values":{"role":"incident","place":"24-7"}},
            {"target":"mobility","values":{"model":"超级跑车","colorLabel":"brightly colored","mode":"car"}},
            {"target":"appearance","values":{"subjectId":"first","description":"30多岁，白人男性，金色短发"}},
            {"target":"threat","values":{"certainty":"confirmed","weaponLabel":"手枪"}}
        ]);
        let fresh = card_of(effects.clone(), 105.0);
        let fresh_text = snapshot(&fresh);
        assert!(fresh_text.contains("标题：区域警戒"), "{fresh_text}");
        assert!(fresh_text.contains("亮色超级跑车"), "{fresh_text}");
        assert!(!fresh_text.contains("brightly colored"), "{fresh_text}");
        assert!(fresh_text.contains("通报持械"), "{fresh_text}");
        assert!(!fresh_text.contains("已掌握目标特征"), "{fresh_text}");

        // 老化（100 → 225）：威胁 60/120，120 秒后转历史。上游 2.2.6.1 起连续
        // 120 秒没有有效更新会整轮清空，所以补一条 200 秒的同一事发地通报把
        // 这一轮续着（内容不变，卡面正文也不变）。
        let mut aged_status = Status::default();
        aged_status.apply(reviewed(effects.clone()), 100.0, 100.0);
        aged_status.apply(
            reviewed(json!([{"target":"location","values":{"role":"incident","place":"24-7"}}])),
            200.0,
            200.0,
        );
        let aged = aged_status.display_card(225.0).expect("aged card");
        let aged_text = snapshot(&aged);
        assert!(
            aged_text.contains("标题：上次通报：区域警戒"),
            "{aged_text}"
        );
        assert_eq!(
            aged_text.matches("上次通报：区域警戒").count(),
            1,
            "heading must render exactly once in one card: {aged_text}"
        );
        assert!(
            aged_text.contains("最后已知载具：亮色超级跑车"),
            "{aged_text}"
        );
        assert!(aged_text.contains("上次通报：持械"), "{aged_text}");
        assert!(!aged_text.contains("上次通报：通报"), "{aged_text}");

        if let Ok(artifact_dir) = std::env::var("HEARCLEAR_V6_ARTIFACTS_DIR") {
            let dir = std::path::PathBuf::from(artifact_dir);
            let _ = std::fs::create_dir_all(&dir);
            let cases = [
                "case_id: L21-card-fresh",
                "source_timing: synthetic (facts=production reviewed report, onset=100s, now=105s)",
                "before_l21: 区域警戒 · 已掌握目标特征 | 事发地：24-7 | 最后已知载具：brightly colored超级跑车 | 30多岁，白人男性，金色短发 | 上次通报：通报持械",
                "after_production_display_card:",
                fresh_text.trim_end(),
                "",
                "case_id: L21-card-aged",
                "source_timing: synthetic (same facts, now=225s)",
                "before_l21: 上次通报：区域警戒 · 已掌握目标特征 | 事发地：24-7 | 最后已知载具：brightly colored超级跑车 | 30多岁，白人男性，金色短发 | 上次通报：通报持械",
                "after_production_display_card:",
                aged_text.trim_end(),
                "",
                "assertions: title simplified only when traits visible; 亮色 localized; historical threat single 上次通报 prefix",
                "status: PASS",
            ]
            .join("\n")
                + "\n";
            std::fs::write(dir.join("police_card_cases.txt"), cases).expect("card cases");
            let mut csv = String::from("raw_key,normalized_key,zh_display,source\n");
            for (key, zh) in super::color::table() {
                csv.push_str(&format!(
                    "{key},{},{zh},color_vocab_enum\n",
                    super::color::normalize_key(key)
                ));
            }
            csv.push_str("brightly colored,brightly colored,亮色,observed_L21_colorLabel\n");
            csv.push_str("红色,红色,红色,observed_metadata_zh_label\n");
            csv.push_str("深蓝色,深蓝色,深蓝色,observed_zh_label\n");
            csv.push_str("black,black,黑色,metadata_fixture_key\n");
            csv.push_str(
                "chartreuse surprise,chartreuse surprise,,unknown_omitted_raw_preserved\n",
            );
            std::fs::write(dir.join("color_mapping.csv"), csv).expect("color mapping");
        }
    }

    /// 检查同类重复：车型/衣着已经含颜色时不再前置颜色；历史前缀不会叠加。
    #[test]
    fn g10_no_duplicate_color_or_historical_prefix_in_card_text() {
        // 深蓝色 + 车型「蓝色轿车」：不再拼成「深蓝色蓝色轿车」。
        let deep = display_of(
            json!([{"target":"mobility","values":{"model":"蓝色轿车","colorLabel":"深蓝色","mode":"car"}}]),
            105.0,
        );
        assert!(deep.contains("深蓝色轿车"), "{deep}");
        assert!(!deep.contains("深蓝色蓝色"), "{deep}");

        // 颜色「红色」+ 车型「深红色跑车」：车型已有红色系，不再前置。
        let embedded_deep = display_of(
            json!([{"target":"mobility","values":{"model":"深红色跑车","colorLabel":"红色","mode":"car"}}]),
            105.0,
        );
        assert!(embedded_deep.contains("驾驶深红色跑车"), "{embedded_deep}");
        assert_eq!(embedded_deep.matches("红色").count(), 1, "{embedded_deep}");

        // 衣着款式已含颜色时不重复。
        let clothing = display_of(
            json!([{
                "target":"clothing",
                "values":{"subjectId":"first","colorLabel":"红色","type":"红色夹克"}
            }]),
            105.0,
        );
        assert!(clothing.contains("红色夹克"), "{clothing}");
        assert!(!clothing.contains("红色红色"), "{clothing}");

        // 整卡老化后不出现任何双前缀。上游 2.2.6.1 起连续 120 秒没有有效更新
        // 会整轮清空，所以补一条 200 秒的同一事发地通报把这一轮续着。
        let mut aged_status = Status::default();
        aged_status.apply(
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"heat"}},
                {"target":"location","values":{"role":"incident","place":"24-7"}},
                {"target":"mobility","values":{"model":"超级跑车","colorLabel":"brightly colored","mode":"car"}},
                {"target":"threat","values":{"certainty":"confirmed","weaponLabel":"手枪"}},
                {"target":"deployment","values":{"unit":"空中单位","stage":"en_route"}}
            ])),
            100.0,
            100.0,
        );
        aged_status.apply(
            reviewed(json!([{"target":"location","values":{"role":"incident","place":"24-7"}}])),
            200.0,
            200.0,
        );
        let aged = snapshot(&aged_status.display_card(225.0).expect("aged card"));
        for doubled in [
            "上次通报：上次通报",
            "最后已知载具：最后已知",
            "最后通报：最后通报",
            "上次通报：最后已知",
        ] {
            assert!(!aged.contains(doubled), "{doubled} in {aged}");
        }
        assert!(!aged.contains("上次通报：通报"), "{aged}");
    }

    /// V7-08：label 为空或未知时回退到 key；两者都未知时中文卡省略颜色词，
    /// 车型/衣物仍在卡上，未知英文颜色不混进中文卡。
    #[test]
    fn v7_08_unknown_color_label_falls_back_to_key_and_unknown_colors_are_omitted() {
        let rendered = snapshot(&card_of(
            json!([
                {"target":"mobility","values":{"model":"超级跑车","colorLabel":"colour-unknown","colorKey":"dark blue","mode":"car"}},
                {"target":"clothing","values":{"subjectId":"first","parts":{
                    "top":{"type":"夹克","colorLabel":"mystery hue","colorKey":"red"},
                    "bottom":{"type":"长裤","colorLabel":"mystery hue","colorKey":"mystery key"}
                }}}
            ]),
            102.0,
        ));
        assert!(rendered.contains("深蓝色"), "{rendered}");
        assert!(rendered.contains("超级跑车"), "{rendered}");
        assert!(!rendered.contains("colour-unknown"), "{rendered}");
        assert!(rendered.contains("红色"), "{rendered}");
        assert!(rendered.contains("夹克"), "{rendered}");
        assert!(rendered.contains("长裤"), "{rendered}");
        assert!(!rendered.contains("mystery"), "{rendered}");
    }

    #[test]
    fn observe_outcome_distinguishes_no_catalog_duplicate_and_too_old() -> Result<()> {
        let mut status = Status::default();
        assert_eq!(
            status.observe_outcome(None, "seg-1", 10.0, 10.5, || unreachable!())?,
            ObserveOutcome::NoCatalog
        );
        assert_eq!(status.recent.len(), 0, "missing catalog is not remembered");
        status.remember_report("seg-1", 10.0);
        assert_eq!(
            status.observe_outcome(None, "seg-1", 10.3, 10.6, || unreachable!())?,
            ObserveOutcome::Duplicate
        );
        assert_eq!(
            status.observe_outcome(None, "seg-1", 10.0, 130.0, || unreachable!())?,
            ObserveOutcome::TooOld
        );
        assert_eq!(status.recent.len(), 0, "stale entries are pruned");
        Ok(())
    }

    #[test]
    fn repeated_card_queries_reuse_the_model_until_a_change_is_due() {
        let report = || {
            reviewed(json!([
                {"target":"wantedPhase","values":{"state":"pursuit","level":3}},
                {"target":"location","values":{"role":"incident_site","place":"北桥"}}
            ]))
        };
        let mut status = Status::default();
        status.apply(report(), 100.0, 100.0);
        let first = status.display_card(101.0).expect("card");
        assert!(
            first.next_temporal_change_at.is_some_and(|at| at > 101.0),
            "the card knows when it next needs a rebuild: {:?}",
            first.next_temporal_change_at
        );
        let again = status.display_card(101.05).expect("card");
        assert_eq!(
            again.built_at, first.built_at,
            "an unchanged model must not be rebuilt every 100ms"
        );
        assert_eq!(again.line_texts(), first.line_texts());
        let changed = status
            .display_card(105.0)
            .expect("card at the next time bucket");
        assert!(
            changed.built_at > first.built_at,
            "a due time bucket change rebuilds the card"
        );
        status.apply(report(), 110.0, 110.0);
        let renewed = status.display_card(110.1).expect("card after reconfirm");
        assert!(
            renewed.built_at >= 110.0,
            "a reconfirmed report moves the report clock and rebuilds the model"
        );
        assert!(status.end_pursuit(111.0));
        let ended = status.display_card(111.1).expect("ended card");
        assert!(ended.built_at >= 111.0);
        assert_eq!(display_card_heading(&ended), "追捕已结束");
        status.forget();
        assert!(status.display_card(111.2).is_none());
    }

    /// 缓存的卡必须自己知道什么时候该改口：载具事实老化到 Stale 时要把
    /// 「驾驶」改成「最后已知载具」，这个改写发生在观察后的 60 秒。
    #[test]
    fn a_cached_card_rewrites_itself_when_a_fact_goes_stale() {
        let mut status = Status::default();
        let mut report = reviewed(json!([{
            "target":"mobility",
            "values":{"model":"经典跑车","colorLabel":"红色","mode":"car"}
        }]));
        report.asset_id = "stale_vehicle_cache".to_owned();
        status.apply(report, 100.0, 100.0);

        let fresh = status.display_card(100.0).expect("card");
        assert!(
            all_spans(&fresh)
                .iter()
                .any(|span| span.text.contains("经典跑车")),
            "{:?}",
            all_spans(&fresh)
        );
        assert!(
            !all_spans(&fresh)
                .iter()
                .any(|span| span.text.contains("最后已知载具")),
            "a fresh vehicle does not talk in the past"
        );

        let before = status.display_card(159.0).expect("card");
        let same = status.display_card(159.5).expect("card");
        assert_eq!(
            same.built_at, before.built_at,
            "nothing is due before the fact goes stale"
        );
        assert!(
            !all_spans(&same)
                .iter()
                .any(|span| span.text.contains("最后已知载具")),
            "the cached card must not age on its own"
        );

        let stale = status.display_card(161.0).expect("card");
        assert!(
            stale.built_at > before.built_at,
            "the due staleness rebuilds the card"
        );
        assert!(
            all_spans(&stale)
                .iter()
                .any(|span| span.text.contains("最后已知载具")),
            "the rebuilt card speaks in the past: {:?}",
            all_spans(&stale)
        );
    }

    /// 组件也会自己过期：「正沿街逃逸」这种瞬时动作 20 秒后就不该再挂在
    /// 卡上，缓存必须在这一刻把它摘掉。
    #[test]
    fn a_cached_card_drops_an_expired_component() {
        let mut status = Status::default();
        let mut report = reviewed(json!([{
            "target":"mobility",
            "values":{
                "model":"经典跑车",
                "mode":"car",
                "movementDetail":"正沿街逃逸"
            }
        }]));
        report.asset_id = "expired_action_cache".to_owned();
        status.apply(report, 100.0, 100.0);

        let has_action = |card: &display_model::DisplayCard| {
            all_spans(card)
                .iter()
                .any(|span| span.component == "action")
        };

        let fresh = status.display_card(100.0).expect("card");
        assert!(has_action(&fresh), "{:?}", all_spans(&fresh));

        let before = status.display_card(119.0).expect("card");
        let same = status.display_card(119.5).expect("card");
        assert_eq!(
            same.built_at, before.built_at,
            "nothing is due before the action expires"
        );
        assert!(
            has_action(&same),
            "the cached card keeps the action until it expires"
        );

        let expired = status.display_card(121.0).expect("card");
        assert!(
            expired.built_at > before.built_at,
            "the due component expiry rebuilds the card"
        );
        assert!(
            !has_action(&expired),
            "the expired action is gone: {:?}",
            all_spans(&expired)
        );
    }

    /// L13 用的状态样本。
    fn lifecycle_state(freshness: lifecycle::Freshness) -> LifecycleState {
        LifecycleState {
            freshness,
            rule_id: "aged(fresh=30,stale=60)".to_owned(),
            reference_at: 100.0,
            fresh_until: 130.0,
            stale_at: Some(160.0),
            historical_at: None,
            hide_at: None,
            observed_at: 100.0,
            component: None,
        }
    }

    /// L13：只在真的变了的时候产生边沿——没变就不写，消失也要写。
    #[test]
    fn lifecycle_edges_report_only_real_changes() {
        let mut previous = BTreeMap::new();
        previous.insert(
            "mobility/".to_owned(),
            lifecycle_state(lifecycle::Freshness::Fresh),
        );
        previous.insert(
            "mobility/#action".to_owned(),
            lifecycle_state(lifecycle::Freshness::Fresh),
        );

        let mut current = previous.clone();
        assert!(
            lifecycle_edges(&previous, &current).is_empty(),
            "an unchanged snapshot produces no edges"
        );

        current.insert(
            "mobility/#action".to_owned(),
            lifecycle_state(lifecycle::Freshness::Hidden),
        );
        current.insert(
            "location/known".to_owned(),
            lifecycle_state(lifecycle::Freshness::Fresh),
        );
        let edges = lifecycle_edges(&previous, &current);
        assert_eq!(edges.len(), 2, "{edges:?}");
        let hidden = edges
            .iter()
            .find(|edge| edge.key == "mobility/#action")
            .expect("the expired component");
        assert_eq!(hidden.from, Some(lifecycle::Freshness::Fresh));
        assert_eq!(hidden.to, Some(lifecycle::Freshness::Hidden));
        assert_eq!(hidden.reason, "hide_expired");
        let added = edges
            .iter()
            .find(|edge| edge.key == "location/known")
            .expect("the new fact");
        assert_eq!(added.from, None);
        assert_eq!(added.reason, "added");

        let edges = lifecycle_edges(&current, &previous);
        assert_eq!(edges.len(), 2, "{edges:?}");
        assert!(edges.iter().any(|edge| edge.reason == "removed"));
    }

    /// L13：采样出来的档位必须跟规则表一致——瞬时动作先过期，车型还活着。
    #[test]
    fn the_lifecycle_snapshot_follows_the_rule_table() {
        let mut status = Status::default();
        let mut report = reviewed(json!([{
            "target":"mobility",
            "values":{
                "model":"经典跑车",
                "mode":"car",
                "movementDetail":"正沿街逃逸"
            }
        }]));
        report.asset_id = "lifecycle_snapshot".to_owned();
        status.apply(report, 100.0, 100.0);

        let fresh = status.lifecycle_snapshot(100.0);
        assert_eq!(
            fresh.get("mobility/").map(|state| state.freshness),
            Some(lifecycle::Freshness::Fresh)
        );
        assert_eq!(
            fresh.get("mobility/#action").map(|state| state.freshness),
            Some(lifecycle::Freshness::Fresh)
        );
        assert_eq!(
            fresh
                .get("mobility/#action")
                .map(|state| state.reference_at),
            Some(100.0)
        );
        assert_eq!(
            fresh
                .get("mobility/#action")
                .and_then(|state| state.hide_at),
            Some(120.0),
            "the action hides 20 seconds after it was observed"
        );

        let aged = status.lifecycle_snapshot(121.0);
        assert_eq!(
            aged.get("mobility/#action").map(|state| state.freshness),
            Some(lifecycle::Freshness::Hidden)
        );
        assert_eq!(
            aged.get("mobility/#model").map(|state| state.freshness),
            Some(lifecycle::Freshness::Fresh),
            "the vehicle itself is still fresh"
        );

        let stale = status.lifecycle_snapshot(161.0);
        assert_eq!(
            stale.get("mobility/#model").map(|state| state.freshness),
            Some(lifecycle::Freshness::Stale)
        );
        assert_eq!(
            stale.get("mobility/").map(|state| state.freshness),
            Some(lifecycle::Freshness::Stale)
        );
    }
}

/// L17：逐条事实的投影结论——上了卡、只进了标题，还是被哪条规则挡掉了。
///
/// 显示问题最难查的地方是「某条事实为什么没上卡」：卡上现在有哪些行由
/// `card.model` 给出，但被挡掉的事实和原因只有这里知道。
#[cfg(test)]
mod projection_tests {
    use super::*;
    use serde_json::json;

    fn status_with(effects: serde_json::Value) -> Status {
        let mut status = Status::default();
        let mut report = Report::from_document(&json!({
            "category": "dispatch_central",
            "ui_annotation": {
                "review_status": "accepted",
                "review_policy": "single_agent",
                "reviewers": ["reviewer"],
                "ui_relevance": "update",
                "effects": effects
            }
        }))
        .unwrap();
        report.asset_id = "projection".to_owned();
        status.apply(report, 100.0, 100.0);
        status
    }

    fn report_of(effects: serde_json::Value, now: f64) -> Vec<display_model::Projection> {
        let mut status = status_with(effects);
        let card = status.display_card(now).expect("display card");
        let views = status.facts.fact_views(now);
        status.facts.projection_report(&views, &card, now)
    }

    fn find<'a>(
        report: &'a [display_model::Projection],
        fact_id: &str,
    ) -> &'a display_model::Projection {
        report
            .iter()
            .find(|projection| projection.fact_id == fact_id)
            .unwrap_or_else(|| {
                let ids: Vec<&str> = report.iter().map(|p| p.fact_id.as_str()).collect();
                panic!("{fact_id} missing from the projection report: {ids:?}")
            })
    }

    #[test]
    fn the_report_names_the_heading_the_rows_and_the_blocked_facts() {
        let report = report_of(
            json!([
                {"target":"wantedPhase","values":{"state":"pursuit","level":3}},
                {"target":"location","values":{"role":"observed","place":"北桥"}},
                {"target":"mobility","values":{"mode":"car","model":"红色跑车"}},
                {"target":"deployment","values":{"unit":"特警","stage":"requested"}},
                {"target":"threat","values":{"certainty":"confirmed"}}
            ]),
            105.0,
        );

        // 追捕阶段只驱动标题，不占正文行。
        let pursuit = find(&report, "wantedPhase/");
        assert_eq!(pursuit.decision, "heading");
        assert_eq!(pursuit.reason, "heading");
        assert_eq!(pursuit.kind, "phase");

        // 上卡的事实：结论是 projected，文字就是卡上那一句。
        let place = find(&report, "location/known");
        assert_eq!(place.decision, "projected");
        assert!(place.text.contains("北桥"), "{place:?}");

        let vehicle = find(&report, "mobility/");
        assert_eq!(vehicle.decision, "projected");

        // 威胁行也是普通事实：有内容就上卡。
        let threat = find(&report, "threat/");
        assert_eq!(threat.decision, "projected");
        assert_eq!(threat.kind, "threat");

        // 报告覆盖全部事实：一条不漏，事实多了也不会被悄悄丢掉。
        assert_eq!(report.len(), 5, "{report:?}");
    }

    #[test]
    fn an_expired_fact_is_reported_as_expired() {
        // 「请求特警」按部署阶段表在 30 秒后收起：120 秒时它还在卡上，
        // 140 秒时它已经不在了，报告要说清楚是被生命周期挡掉的。
        let effects = json!([
            {"target":"wantedPhase","values":{"state":"pursuit","level":3}},
            {"target":"deployment","values":{"unit":"特警","stage":"requested"}}
        ]);
        let fresh = report_of(effects.clone(), 120.0);
        let request = find(&fresh, "deployment/plan_bare/特警");
        assert_eq!(request.decision, "projected", "{request:?}");

        let aged = report_of(effects, 140.0);
        let request = find(&aged, "deployment/plan_bare/特警");
        assert_eq!(request.decision, "filtered");
        assert_eq!(request.reason, "expired");
        assert_eq!(request.freshness, "hidden");
    }

    #[test]
    fn a_neutral_heading_without_rows_does_not_show_a_card() {
        // 只有车辆范围的目视：它既不是人物目视（不进标题），也不属于任何
        // 正文块。标题只剩兜底的「警情动态」，正文为空——整张卡都不该出。
        let mut status = status_with(json!([
            {"target":"visual","values":{"state":"visual","subjectScope":"vehicle"}}
        ]));
        assert!(
            status.display_card(105.0).is_none(),
            "a fallback heading with no body must not render"
        );
    }

    #[test]
    fn a_neutral_heading_with_rows_still_shows() {
        // 同样的兜底标题，但正文有警力行：卡要照常显示。
        let mut status = status_with(json!([
            {"target":"deployment","values":{"unit":"特警","stage":"requested"}}
        ]));
        let card = status.display_card(105.0).expect("display card");
        let heading: String = card
            .heading
            .spans
            .iter()
            .map(|span| span.text.as_str())
            .collect();
        assert_eq!(heading, "警情动态");
        let rows: String = card
            .blocks
            .iter()
            .flat_map(|block| block.lines.iter())
            .flat_map(|line| line.spans.iter())
            .map(|span| span.text.as_str())
            .collect();
        assert!(rows.contains("特警"), "{rows}");
    }

    #[test]
    fn catalog_caches_parsed_documents_and_bounds_itself() {
        let thread = std::thread::current()
            .name()
            .unwrap_or("t")
            .chars()
            .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '_' })
            .collect::<String>();
        let path = std::env::temp_dir().join(format!(
            "hc-catalog-cache-{}-{}.sqlite",
            std::process::id(),
            thread
        ));
        let _ = std::fs::remove_file(&path);
        {
            let db = Db::create(&path).unwrap();
            for sql in [
                "PRAGMA user_version=3",
                "CREATE TABLE audio_metadata (asset_id TEXT PRIMARY KEY, metadata_json TEXT NOT NULL)",
                "INSERT INTO audio_metadata VALUES ('a', '{\"category\":\"police_radio\",\"facts\":[]}')",
            ] {
                db.prepare(sql).unwrap().step().unwrap();
            }
        }
        let catalog = Catalog::open(&path).unwrap();
        let first = catalog.document("a").unwrap().expect("document");
        let second = catalog.document("a").unwrap().expect("document");
        assert!(
            Arc::ptr_eq(&first, &second),
            "a repeated lookup must reuse the parsed document"
        );
        assert!(catalog.document("missing").unwrap().is_none());
        for index in 0..DOCUMENT_CACHE + 8 {
            assert!(catalog
                .document(&format!("missing-{index}"))
                .unwrap()
                .is_none());
        }
        let cached = catalog
            .documents
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert!(cached.entries.len() <= DOCUMENT_CACHE);
        assert_eq!(cached.entries.len(), cached.order.len());
        drop(cached);
        drop(catalog);
        let _ = std::fs::remove_file(&path);
    }
}

/// 上游 2.2.6.1「警情过期体系」的验收用例。
///
/// 逐条对应上游 `tests/test_police_expiry.py` 的 9 个用例，用本项目的类型
/// （`Status::apply` / `Status::expire` / `Status::upstream_status`）重写；
/// 末尾另加一条「30 秒整卡收起」的回归。
///
/// 时钟是本项目的音频播放时钟：`apply(report, onset, now)` 的 `onset` 是报告
/// 自己的时间戳（上游 `report['updatedAt']`），`now` 是当时播放到的时刻（上游
/// `snapshot(now)` / `expire(now)` 的 `now`）。两者相等就是「此刻收到此刻的
/// 报告」；迟到的重放里 `onset < now`。
#[cfg(test)]
mod expiry_tests {
    use super::*;
    use serde_json::json;

    fn reviewed(effects: Value) -> Report {
        Report::from_document(&json!({
            "category": "dispatch_central",
            "ui_annotation": {
                "review_status": "accepted",
                "review_policy": "single_agent",
                "reviewers": ["reviewer"],
                "ui_relevance": "update",
                "effects": effects
            }
        }))
        .unwrap()
    }

    /// 上游 `self.apply(at, **updates)`：应用一条报告并取当前快照。
    fn apply(status: &mut Status, at: f64, effects: Value) -> Option<upstream::UpstreamStatus> {
        status.apply(reviewed(effects), at, at);
        status.upstream_status(at)
    }

    /// 用例 1（上游 `test_single_library_display_expires_during_silence`）：
    /// 静默里没有新的识别通道发布，播放时钟照样走，位置到点就过期。
    #[test]
    fn a_single_location_display_expires_during_silence() {
        let mut status = Status::default();
        apply(
            &mut status,
            10.0,
            json!([{"target":"location","values":{"place":"旧地点"}}]),
        );
        let live = status.upstream_status(129.0).expect("still on screen");
        assert!(live.location.is_some(), "location lives 120 s");
        assert!(
            status.upstream_status(130.0).is_none(),
            "the round is cleared on the deadline"
        );
        assert!(status.upstream_status(131.0).is_none(), "and stays cleared");
    }

    /// 用例 2（上游 `test_ignored_effect_cannot_extend_pursuit`）：
    /// 被忽略的候选不算活动事实变化，不能给追捕续期。
    #[test]
    fn an_ignored_effect_cannot_extend_the_pursuit() {
        let mut status = Status::default();
        apply(
            &mut status,
            0.0,
            json!([{"target":"visual","values":{"state":"visual"}}]),
        );
        // 已经有一条「警方目视」时，这条「有人报告看见」的候选被忽略
        // （上游 `apply_reviewed_effects` 的 `continue`，本项目 `apply_fact`
        // 对 visual reported/suspected 的抑制）——状态没变，就不该续期。
        apply(
            &mut status,
            95.0,
            json!([{"target":"visual","values":{"state":"reported"}}]),
        );
        assert!(
            status.expire(120.0),
            "an ignored candidate must not move the 120 s idle deadline"
        );
    }

    /// 用例 3（上游 `test_twenty_minute_gap_without_intermediate_poll`）：
    /// 中间没有任何轮询的长间隔里，旧载具早就过期，新目视直接开新一轮。
    #[test]
    fn a_twenty_minute_gap_without_an_intermediate_poll_starts_over() {
        let mut status = Status::default();
        apply(
            &mut status,
            10.0,
            json!([{"target":"mobility","values":{
                "mode":"car","vehicleClass":"轿车","colorKey":"red","colorLabel":"红色"
            }}]),
        );
        let fresh = apply(
            &mut status,
            1210.0,
            json!([{"target":"visual","values":{"state":"visual"}}]),
        )
        .expect("the new sighting opens a new round");
        assert!(fresh.mobility.is_none(), "the old vehicle is gone");
        let style = fresh.wanted_style.clone().expect("wanted style");
        assert_ne!(
            style.state, "heat_known",
            "no trait survives the idle reset"
        );
        assert_eq!(style.state, "pursuit");
        assert_eq!(
            fresh.action.clone().expect("action").state,
            "pursuit",
            "a fresh sighting is a pursuit, not a stale heat state"
        );
    }

    /// 用例 4（上游 `test_expiry_tick_is_published_once_and_old_lane_cannot_repopulate`）：
    /// 过期事件只发布一次；清空后旧时间戳的报告不能重新播种，恰好落在边界
    /// 上的那条属于新一轮。
    #[test]
    fn the_expiry_tick_fires_once_and_an_old_lane_cannot_repopulate() {
        let mut status = Status::default();
        let old = || json!([{"target":"location","values":{"place":"旧地点"}}]);
        status.apply(reviewed(old()), 10.0, 10.0);
        // 纯字幕（没有事实的报告）不续期。
        status.apply(reviewed(json!([])), 90.0, 90.0);
        assert!(status
            .upstream_status(129.999)
            .and_then(|snapshot| snapshot.location)
            .is_some());

        // 130 秒：整轮清空，且只发布一次。
        assert!(status.expire(130.0), "the idle timeout fires");
        assert!(status.upstream_status(130.0).is_none());
        assert!(!status.expire(131.0), "the timeout is not published twice");
        assert!(status.facts.fields.is_empty());
        assert!(status.checkpoint.fields.is_empty());

        // 旧时间戳的报告不能把这一轮重新播种。
        status.apply(reviewed(old()), 10.0, 131.0);
        status.apply(
            reviewed(json!([{"target":"location","values":{"place":"迟到"}}])),
            129.0,
            131.0,
        );
        assert!(status.upstream_status(131.0).is_none());

        // 恰好落在边界（130 秒）上的那条属于新一轮。
        let fresh = apply(
            &mut status,
            130.0,
            json!([{"target":"mobility","values":{"mode":"foot"}}]),
        )
        .expect("a report on the boundary opens the new round");
        assert_eq!(fresh.mobility.clone().expect("mobility").mode, "foot");
        assert!(
            fresh.location.is_none(),
            "the old location must not come back with it"
        );
    }

    /// 用例 5（上游 `test_active_pursuit_drops_each_detail_on_deadline_without_waking_hud`）：
    /// 持续追捕里位置 120 秒、载具 180 秒、衣着 300 秒各自到期；过期之后
    /// 「已知特征」退回「未知」，但样式时钟不前移，卡片不会被过期唤醒。
    #[test]
    fn a_pursuit_drops_each_detail_on_its_own_deadline_without_waking_the_card() {
        let mut status = Status::default();
        apply(
            &mut status,
            0.0,
            json!([
                {"target":"wantedPhase","values":{"state":"heat"}},
                {"target":"location","values":{"place":"旧地点"}},
                {"target":"mobility","values":{"mode":"car","model":"旧车"}},
                {"target":"clothing","values":{"subjectId":"suspect_a","parts":{"top":{"type":"外套"}}}}
            ]),
        );
        apply(
            &mut status,
            100.0,
            json!([{"target":"threat","values":{"label":"持械"}}]),
        );

        status.expire(119.99);
        let live = status.upstream_status(119.99).expect("still live");
        assert!(live.display_location.is_some(), "location lives 120 s");

        status.expire(120.0);
        let live = status.upstream_status(120.0).expect("still live");
        assert!(live.location.is_none());
        assert!(live.display_location.is_none());
        assert!(live.known_location.is_none());

        status.expire(179.99);
        assert!(
            status
                .upstream_status(179.99)
                .expect("still live")
                .mobility
                .is_some(),
            "a vehicle lives 180 s"
        );
        status.expire(180.0);
        assert!(status
            .upstream_status(180.0)
            .expect("still live")
            .mobility
            .is_none());

        apply(
            &mut status,
            200.0,
            json!([{"target":"threat","values":{"label":"持械"}}]),
        );
        status.expire(299.99);
        let live = status.upstream_status(299.99).expect("still live");
        assert_eq!(
            live.wanted_style.clone().expect("wanted style").state,
            "heat_known"
        );
        assert!(live.clothing.iter().any(|person| !person.parts.is_empty()));

        status.expire(300.0);
        let live = status.upstream_status(300.0).expect("still live");
        assert!(live.clothing.is_empty(), "clothing expires at 300 s");
        let style = live.wanted_style.clone().expect("wanted style");
        assert_eq!(
            (style.state.as_str(), style.updated_at),
            ("heat_unknown", 0.0),
            "forgetting a trait is not a new sighting: the style clock stays put"
        );
        assert_eq!(
            live.action.clone().expect("action").updated_at,
            0.0,
            "the action badge keeps the old clock too"
        );
        assert!(
            status.expire(320.0),
            "silence after the last update at 200 s ends the round"
        );
    }

    /// 用例 6（上游 `test_late_channel_replay_does_not_revive_expired_location_or_car`）：
    /// 迟到的频道重放能带来新事实，但不能复活已经过期的位置和车。
    #[test]
    fn a_late_channel_replay_cannot_revive_an_expired_location_or_car() {
        let mut status = Status::default();
        apply(
            &mut status,
            1.0,
            json!([
                {"target":"location","values":{"place":"旧地点"}},
                {"target":"mobility","values":{"mode":"car","model":"旧车"}}
            ]),
        );
        apply(
            &mut status,
            100.0,
            json!([{"target":"threat","values":{"label":"持械"}}]),
        );
        status.expire(190.0);

        // 迟到的频道重放：报告自己写的是 80 秒，播放时钟已经走到 190 秒。
        status.apply(
            reviewed(json!([{"target":"appearance","values":{"description":"短发"}}])),
            80.0,
            190.0,
        );
        let snapshot = status.upstream_status(190.0).expect("still live");
        assert!(snapshot.mobility.is_none(), "the car stays expired");
        assert!(
            snapshot.display_location.is_none(),
            "the location stays expired"
        );
        assert_eq!(
            snapshot.appearance.clone().expect("person").description,
            "短发",
            "a genuinely new fact still lands"
        );
    }

    /// 用例 7（上游 `test_rolled_history_cannot_restore_expired_details_or_survive_idle_reset`）：
    /// 滚进检查点的历史不能把过期细节带回来；整轮静默清空之后，迟到的位置
    /// 也播种不回来。
    #[test]
    fn a_rolled_history_cannot_restore_expired_details_or_survive_the_idle_reset() {
        let mut status = Status::default();
        apply(
            &mut status,
            1.0,
            json!([
                {"target":"location","values":{"place":"旧地点"}},
                {"target":"mobility","values":{"mode":"car","model":"旧车"}}
            ]),
        );
        for at in 2..200 {
            let at = f64::from(at);
            apply(
                &mut status,
                at,
                json!([{"target":"threat","values":{"label":"持械"}}]),
            );
        }
        // 报告已经滚进检查点：旧位置确实还留在检查点里。
        assert!(
            status
                .checkpoint
                .fields
                .keys()
                .any(|key| key.target == "location"),
            "the rolled history still holds the old location"
        );

        // 迟到的外貌补充：报告时间 170.5，播放时钟已经走到 199。
        status.apply(
            reviewed(json!([{"target":"appearance","values":{"description":"短发"}}])),
            170.5,
            199.0,
        );
        let snapshot = status.upstream_status(170.5).expect("still live");
        assert!(snapshot.location.is_none(), "the location stays expired");
        assert!(snapshot.mobility.is_none(), "the car stays expired");
        assert_eq!(
            snapshot.appearance.clone().expect("person").description,
            "短发"
        );

        assert!(
            status.expire(319.0),
            "idle timeout after the update at 199 s"
        );
        assert!(
            status.checkpoint.fields.is_empty(),
            "the idle reset drops the rolled history"
        );
        status.apply(
            reviewed(json!([{"target":"location","values":{"place":"迟到"}}])),
            198.5,
            198.5,
        );
        assert!(
            status.upstream_status(198.5).is_none(),
            "a late location cannot seed the cleared round"
        );
    }

    /// 用例 8（上游 `test_newer_model_and_garments_survive_older_colour_and_part`）：
    /// 较新的型号与衣物能活过较旧的涂装与部件。
    #[test]
    fn a_newer_model_and_garment_survive_an_older_colour_and_part() {
        let mut status = Status::default();
        apply(
            &mut status,
            0.0,
            json!([
                {"target":"mobility","values":{"mode":"car","colorKey":"red","colorLabel":"红色"}},
                {"target":"clothing","values":{"subjectId":"suspect_a","parts":{
                    "top":{"type":"外套","typeKey":"coat","colorKey":"red","colorLabel":"红色"},
                    "bottom":{"type":"短裤"}
                }}}
            ]),
        );
        apply(
            &mut status,
            100.0,
            json!([
                {"target":"mobility","values":{"mode":"car","model":"新型号"}},
                {"target":"clothing","values":{"subjectId":"suspect_a","parts":{
                    "top":{"type":"外套","typeKey":"coat"}
                }}}
            ]),
        );

        status.expire(180.0);
        let snapshot = status.upstream_status(180.0).expect("still live");
        let vehicle = snapshot.mobility.clone().expect("mobility");
        assert_eq!(vehicle.description, "新型号");
        assert_eq!(
            vehicle.updated_at, 100.0,
            "the row clock is the oldest component still shown"
        );
        assert!(vehicle.color_key.is_empty(), "the old paint expired");
        assert!(vehicle.color_key_updated_at.is_none());

        apply(
            &mut status,
            200.0,
            json!([{"target":"threat","values":{"label":"持械"}}]),
        );
        status.expire(300.0);
        let snapshot = status.upstream_status(300.0).expect("still live");
        let person = snapshot.clothing.first().expect("clothing");
        assert_eq!(
            person.parts.keys().map(String::as_str).collect::<Vec<_>>(),
            vec!["top"],
            "the older bottom expired with its type clock"
        );
        let top = person.parts.get("top").expect("top");
        assert_eq!(top.description, "外套", "the type survived its colour");
        assert!(top.color_key.is_empty());
    }

    /// 用例 9（上游 `test_reviewed_attributes_and_generic_knowledge_expire_individually`）：
    /// 被复核的属性与通用知识各自独立过期。
    #[test]
    fn a_reviewed_attribute_and_generic_knowledge_expire_independently() {
        let mut status = Status::default();
        apply(
            &mut status,
            0.0,
            json!([
                {"target":"appearance","values":{"subjectId":"suspect_a","description":"短发"}},
                {"target":"appearance","values":{"subjectId":"suspect_b","known":"true"}}
            ]),
        );
        apply(
            &mut status,
            100.0,
            json!([{"target":"appearance","values":{
                "subjectId":"suspect_a","attribute":"height","description":"高个子"
            }}]),
        );
        apply(
            &mut status,
            200.0,
            json!([{"target":"threat","values":{"label":"持械"}}]),
        );

        // 300 秒：旧的基础描述与只写着「已知」的知识过期，较新的属性留着。
        status.expire(300.0);
        let snapshot = status.upstream_status(300.0).expect("still live");
        let descriptions: Vec<&str> = snapshot
            .people
            .iter()
            .map(|person| person.description.as_str())
            .collect();
        assert_eq!(descriptions, ["高个子"]);

        // 305 秒那条区域警戒：先补一条有效更新，免得上一轮超过历史窗口被
        // 当成新一轮清掉（那是另一条规则，不是这里要验的）。
        apply(
            &mut status,
            260.0,
            json!([{"target":"threat","values":{"label":"持械"}}]),
        );
        apply(
            &mut status,
            305.0,
            json!([{"target":"wantedPhase","values":{"state":"heat"}}]),
        );
        status.expire(400.0);
        let snapshot = status.upstream_status(400.0).expect("still live");
        assert!(
            snapshot.people.is_empty(),
            "every appearance detail expired at 400 s"
        );
        assert_eq!(
            snapshot.wanted_style.clone().expect("wanted style").state,
            "heat_unknown",
            "no trait is known any more"
        );
    }

    /// 回归：现有「30 秒没有新情报整卡收起」的行为没有被过期体系破坏，
    /// 空快照仍然走已有的立即收起路径。
    #[test]
    fn the_thirty_second_card_exit_still_works_after_the_expiry_port() {
        use crate::police_status::upstream::{Engine, Input};

        struct FixedMetrics;
        impl upstream::Metrics for FixedMetrics {
            fn advance(&self, text: &str, size: f32, _weight: upstream::Weight) -> f32 {
                text.chars()
                    .map(|ch| if ch.is_ascii() { size * 0.55 } else { size })
                    .sum()
            }

            fn line_height(&self, size: f32, _weight: upstream::Weight) -> f32 {
                (size * 1.448).max(1.0)
            }
        }

        let input = |wall: f64, audio_now: f64| Input {
            wall,
            audio_now,
            reduced_motion: false,
            caption_visible: false,
            has_video_area: true,
            width_limit: 0.0,
        };

        let mut status = Status::default();
        apply(
            &mut status,
            10.0,
            json!([
                {"target":"visual","values":{"state":"visual"}},
                {"target":"location","values":{"place":"旧地点"}}
            ]),
        );
        let snapshot = status.upstream_status(10.0).expect("snapshot");
        let mut engine = Engine::default();
        let opening = engine.update(input(0.0, 10.0), Some(&snapshot), &[], &FixedMetrics);
        assert!(opening.visible, "the card opens on a fresh snapshot");
        let shown = engine.update(input(0.5, 10.0), Some(&snapshot), &[], &FixedMetrics);
        assert!(shown.visible && shown.card.is_some());

        // 30 秒没有新情报：快照还在（120 秒静默才清空），卡片按 30 秒空闲收起。
        let snapshot = status
            .upstream_status(40.0)
            .expect("facts still live at 40 s");
        let exiting = engine.update(input(0.6, 40.0), Some(&snapshot), &[], &FixedMetrics);
        assert!(exiting.visible, "the exit animation keeps the last frame");
        let gone = engine.update(input(1.0, 40.0), Some(&snapshot), &[], &FixedMetrics);
        assert!(!gone.visible);
        assert!(gone.elements.is_empty());

        // 120 秒静默后快照为空：Engine 走已有的「空快照立即收起」路径。
        assert!(
            status.upstream_status(200.0).is_none(),
            "the idle reset empties the snapshot"
        );
        let mut second = Status::default();
        apply(
            &mut second,
            10.0,
            json!([{"target":"visual","values":{"state":"visual"}}]),
        );
        let snapshot = second.upstream_status(10.0).expect("snapshot");
        let mut other = Engine::default();
        assert!(
            other
                .update(input(0.0, 10.0), Some(&snapshot), &[], &FixedMetrics)
                .visible
        );
        let collapsed = other.update(input(0.5, 10.5), None, &[], &FixedMetrics);
        assert!(!collapsed.visible, "an empty snapshot collapses at once");
        assert!(collapsed.elements.is_empty());
    }
}
