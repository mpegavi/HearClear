//! Project verified GameSub radio metadata onto the in-game status card.

use crate::{sqlite::Db, Result};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::Path,
};

const CARD_LIFE: f64 = 35.0;
const FOLLOWUP_LIFE: f64 = 12.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Card {
    pub title: &'static str,
    pub lines: Vec<String>,
}

pub struct Catalog {
    database: Db,
    reset_table: bool,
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
        let reset_table = database.table_exists("pursuit_reset_audio")?;
        Ok(Self {
            database,
            reset_table,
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
            .as_ref()
            .and_then(Report::from_document))
    }

    fn document(&self, asset_id: &str) -> Result<Option<Value>> {
        let mut row = self
            .database
            .prepare("SELECT metadata_json FROM audio_metadata WHERE asset_id=?1")?;
        row.text_arg(1, asset_id)?;
        if !row.step()? {
            return Ok(None);
        }
        Ok(Some(serde_json::from_str(&row.text(0))?))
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
            // Shared audio can represent multiple rules; use only common facts.
            result.facts.retain(|fact| next.facts.contains(fact));
            if result.meaning != next.meaning {
                result.meaning = None;
            }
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

#[derive(Default)]
struct Report {
    facts: Vec<Fact>,
    meaning: Option<String>,
    terminal: Option<&'static str>,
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
        let native = matches!(
            doc["metadata_status"].as_str(),
            Some("verified_event" | "verified_speech_context" | "verified_grammar_no_event_id")
        );
        let annotation = &doc["ui_annotation"];
        let reviewed = annotation["review_status"] == "accepted"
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
            });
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
            // Older metadata rows carry verified native associations without UI effects.
            if annotation.is_null() || !reviewed {
                report.native_facts(&rules, confirmed);
            }
        }
        if reviewed && annotation["ui_relevance"] == "update" {
            for item in annotation["effects"].as_array().into_iter().flatten() {
                let operation = item["operation"].as_str().unwrap_or("set");
                let Some(target) = item["target"].as_str() else {
                    continue;
                };
                if !matches!(
                    target,
                    "visual"
                        | "wantedPhase"
                        | "search"
                        | "location"
                        | "mobility"
                        | "appearance"
                        | "deployment"
                        | "majorEvent"
                        | "clear"
                ) || !matches!(operation, "set" | "replace" | "clear")
                    || matches!(
                        item["qualifiers"]["time_scope"].as_str(),
                        Some("historical" | "future")
                    )
                {
                    continue;
                }
                // Location reports can be tentative; the card labels them as reports.
                let values = item["values"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .filter_map(|(key, value)| clean(value).map(|v| (key.clone(), v)))
                    .collect();
                report.facts.push(Fact {
                    target: target.into(),
                    operation: operation.into(),
                    values,
                });
            }
        }
        let meaning = clean(&doc["semantic_annotation"]["meaning_zh"])
            .or_else(|| clean(&doc["source_interpretation"]["meaning_zh"]));
        report.meaning = meaning;
        Some(report)
    }

    fn native_facts(&mut self, rules: &BTreeSet<&str>, confirmed: &Value) {
        if rules.len() > 1 {
            return;
        }
        let rule = rules.first().copied().unwrap_or_default();
        let context = confirmed["speech_context_name"]
            .as_str()
            .unwrap_or_default();
        let state = if rule.starts_with("dispatch: transition from wanted to heat ") {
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
            || context.starts_with("dispatch_lost_visual")
        {
            "visual_lost"
        } else if rule.starts_with("dispatch: crime ") {
            "reported"
        } else {
            ""
        };
        if !state.is_empty() {
            self.facts.push(Fact {
                target: "wantedPhase".into(),
                operation: "set".into(),
                values: BTreeMap::from([("state".into(), state.into())]),
            });
        }
        if rule == "dispatch: officer down" {
            self.facts.push(Fact {
                target: "majorEvent".into(),
                operation: "set".into(),
                values: BTreeMap::from([("kind".into(), "officer_down".into())]),
            });
        }
    }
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

#[derive(Default)]
pub struct Status {
    recent: VecDeque<(String, f64)>,
    fields: BTreeMap<(String, String), BTreeMap<String, String>>,
    meaning: Option<String>,
    terminal: Option<&'static str>,
    updated: Option<f64>,
    last_event: f64,
    pursuit_boundary: Option<f64>,
}

impl Status {
    pub fn observe(
        &mut self,
        catalog: &Catalog,
        id: &str,
        onset: f64,
        now: f64,
        aliases: impl FnOnce() -> Result<Vec<String>>,
    ) -> Result<()> {
        while self
            .recent
            .front()
            .is_some_and(|(_, time)| now - time > CARD_LIFE * 2.0)
        {
            self.recent.pop_front();
        }
        if self
            .pursuit_boundary
            .is_some_and(|boundary| onset <= boundary)
            || onset + 0.15 < self.last_event
            || self
                .recent
                .iter()
                .any(|(seen, time)| seen == id && (onset - time).abs() < 0.65)
        {
            return Ok(());
        }
        self.recent.push_back((id.to_string(), onset));
        if self.recent.len() > 128 {
            self.recent.pop_front();
        }
        let Some(report) = catalog.resolve(&aliases()?)? else {
            return Ok(());
        };
        if report.facts.is_empty() && report.meaning.is_none() && report.terminal.is_none() {
            return Ok(());
        }
        if self.updated.is_some_and(|time| now - time > CARD_LIFE) {
            self.clear();
        }
        let terminal = report.terminal.or_else(|| {
            report
                .facts
                .iter()
                .any(|fact| {
                    fact.target == "clear"
                        || (matches!(fact.target.as_str(), "wantedPhase" | "search")
                            && matches!(
                                fact.values.get("state").map(String::as_str),
                                Some("standdown" | "inactive")
                            ))
                })
                .then_some("各单位撤回")
        });
        self.last_event = onset.max(self.last_event);
        if let Some(label) = terminal {
            self.clear();
            self.terminal = Some(label);
            self.pursuit_boundary = Some(onset);
        } else {
            self.terminal = None;
            for fact in report.facts {
                let subject = fact
                    .values
                    .get("subjectId")
                    .or_else(|| fact.values.get("unit"))
                    .cloned()
                    .unwrap_or_default();
                let key = (fact.target, subject);
                match fact.operation.as_str() {
                    "clear" => {
                        if key.1.is_empty() {
                            self.fields.retain(|(target, _), _| *target != key.0);
                        } else {
                            self.fields.remove(&key);
                        }
                    }
                    "replace" => {
                        self.fields.insert(key, fact.values);
                    }
                    _ => {
                        self.fields.entry(key).or_default().extend(fact.values);
                    }
                }
            }
            self.meaning = report.meaning;
        }
        self.updated = Some(now);
        Ok(())
    }

    fn clear(&mut self) {
        self.fields.clear();
        self.terminal = None;
        self.meaning = None;
    }

    pub fn card(&self, now: f64) -> Option<Card> {
        let age = now - self.updated?;
        if let Some(label) = self.terminal {
            return (age < FOLLOWUP_LIFE).then(|| Card {
                title: "警情",
                lines: vec![label.into()],
            });
        }
        if age >= CARD_LIFE {
            return None;
        }
        let mut lines = Vec::new();
        for (target, label) in [
            ("majorEvent", ""),
            ("wantedPhase", ""),
            ("visual", ""),
            ("search", ""),
            ("location", "通报地点"),
            ("mobility", "移动方式"),
            ("appearance", "嫌疑人特征"),
            ("deployment", "增援"),
        ] {
            for ((key, _), value) in &self.fields {
                if key == target {
                    if let Some(text) = field_text(target, value) {
                        let line = if label.is_empty() {
                            text
                        } else {
                            format!("{label} · {text}")
                        };
                        if !lines.contains(&line) {
                            lines.push(line);
                        }
                    }
                }
            }
        }
        if let Some(meaning) = &self.meaning {
            lines.retain(|line| line != meaning);
            lines.insert(0, meaning.clone());
        }
        lines.truncate(7);
        (!lines.is_empty()).then_some(Card {
            title: "警情",
            lines,
        })
    }
}

fn field_text(target: &str, values: &BTreeMap<String, String>) -> Option<String> {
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
    let label = match target {
        "location" => return join(&["place", "direction"]).or_else(|| join(&["placeLabelEn"])),
        "mobility" => {
            return join(&["description", "model", "vehicleClass", "colorLabel"]).or_else(|| {
                Some(
                    match value("mode")? {
                        "foot" | "on_foot" => "徒步",
                        "vehicle" | "car" => "乘车",
                        "motorcycle" => "摩托车",
                        "bicycle" => "自行车",
                        "boat" => "船只",
                        "aircraft" | "airborne" => "空中",
                        "swimming" => "游泳",
                        _ => return None,
                    }
                    .into(),
                )
            })
        }
        "appearance" => return join(&["name", "description", "demographics", "gender", "build"]),
        "deployment" => {
            if matches!(
                value("stage"),
                Some("withdrawn" | "unavailable" | "returning")
            ) {
                return None;
            }
            return join(&["unitLabel", "label", "description"]);
        }
        "majorEvent" => match value("kind")? {
            "officer_down" => "警员倒地",
            "officer_injured" => "警员受伤",
            "officer_killed" => "警员阵亡",
            _ => return join(&["label", "description"]),
        },
        "wantedPhase" => match value("state")? {
            "reported" => "收到报警",
            "responding" => "正在响应",
            "pursuit" => "正在追捕",
            "visual_lost" => "失去目视",
            "heat" => "区域警戒",
            _ => return None,
        },
        "visual" => match value("state")? {
            "visual" => "目视发现",
            "regained" => "恢复目视",
            "lost" => "失去目视",
            "reported" => "收到目击报告",
            "suspected" => "疑似发现",
            _ => return None,
        },
        "search" => match value("state")? {
            "active" | "ordered" => "正在搜寻",
            "requested" => "请求搜寻",
            _ => return None,
        },
        _ => return None,
    };
    Some(label.into())
}
