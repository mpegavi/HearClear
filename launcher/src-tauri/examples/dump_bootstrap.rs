//! 打印一份前端 bootstrap 用的 JSON（给无头浏览器里的界面预览用）。
//!
//! 与 `src/main.rs` 的 `load_bootstrap` 保持同一份数据结构：默认设置、默认色、
//! 默认字号与字体候选（这里用真实的系统字体枚举 + 随包字体）。

use std::path::PathBuf;

use hearclear::{
    database_version::installed_details,
    hud_layout::{HudPanel, Module},
    radio::Channel,
    Settings, AUTO_FONT_FAMILY, DEFAULT_FONT_FAMILY,
};
use serde_json::{json, Map, Value};

fn module_key(module: Module) -> &'static str {
    match module {
        Module::Dialogue => "dialogue",
        Module::Lyrics => "lyrics",
        Module::Npc => "npc",
        Module::PoliceRadio => "policeRadio",
        Module::PoliceStatus => "policeStatus",
    }
}

fn inks_json(upstream: bool) -> Value {
    let mut map = Map::new();
    for module in Module::ALL {
        let [prefix, body] = module.default_inks_for(upstream);
        let hex = |[b, g, r]: [u8; 3]| format!("#{r:02X}{g:02X}{b:02X}");
        map.insert(
            module_key(module).to_owned(),
            json!({ "prefix": hex(prefix), "body": hex(body) }),
        );
    }
    Value::Object(map)
}

fn panel_defaults_json() -> Value {
    let settings = Settings::default();
    let mut map = Map::new();
    for module in Module::ALL {
        let panel = HudPanel::place(module, [1920, 1080], &settings, None);
        map.insert(
            module_key(module).to_owned(),
            json!({
                "fontSize": panel.font_size,
                "prefixSize": panel.prefix_size,
                "secondarySize": panel.secondary_size,
                "headingSize": panel.heading_size,
            }),
        );
    }
    Value::Object(map)
}

fn fonts() -> Vec<String> {
    let mut system: std::collections::BTreeMap<String, String> = std::collections::BTreeMap::new();
    if let Ok(families) = font_kit::source::SystemSource::new().all_families() {
        for name in families {
            let name = name.trim().to_owned();
            if !name.is_empty() && !name.starts_with('@') {
                system.entry(name.to_lowercase()).or_insert(name);
            }
        }
    }
    let mut choices = vec![
        AUTO_FONT_FAMILY.to_owned(),
        DEFAULT_FONT_FAMILY.to_owned(),
        "Source Han Sans SC".to_owned(),
        "Roboto Condensed".to_owned(),
    ];
    system.remove(&DEFAULT_FONT_FAMILY.to_lowercase());
    system.remove("source han sans sc");
    system.remove("roboto condensed");
    choices.extend(system.into_values());
    choices
}

fn channel_key(channel: Channel) -> &'static str {
    match channel {
        Channel::Radio => "radio",
        Channel::Music => "music",
        Channel::Npc => "npc",
        Channel::Police => "police",
    }
}

fn resource_status_json(directory: &std::path::Path, settings: &Settings) -> Value {
    let root = settings.resource_root(directory);
    let mut channels = Map::new();
    for channel in Channel::ALL {
        let entry = match installed_details(&root, channel) {
            Ok(Some(details)) => json!({
                "installed": true,
                "version": details.version.to_string(),
                "revision": details.revision,
            }),
            Ok(None) => json!({ "installed": false }),
            Err(error) => json!({ "installed": false, "error": error.to_string() }),
        };
        channels.insert(channel_key(channel).to_owned(), entry);
    }
    json!({ "root": root.to_string_lossy(), "channels": channels })
}

fn preview_layout_json(settings: &Settings) -> Value {
    let mut modules = Map::new();
    for module in Module::ALL {
        let panel = HudPanel::place(module, [1920, 1080], settings, None);
        let [px_x, px_y, px_w, px_h] = panel.bounds;
        let readout_y = if panel.top_inset.is_some() { px_y } else { px_y + px_h };
        modules.insert(
            module_key(module).to_owned(),
            json!({
                "x": f64::from(px_x) / 1920.0,
                "y": f64::from(px_y) / 1080.0,
                "width": f64::from(px_w) / 1920.0,
                "height": f64::from(px_h) / 1080.0,
                "pxX": px_x,
                "pxY": px_y,
                "pxWidth": px_w,
                "pxHeight": px_h,
                "readoutY": readout_y,
                "topAligned": panel.top_inset.is_some(),
                "file": null,
                "scalePct": null,
                "wrapPct": null,
            }),
        );
    }
    json!({ "viewport": [1920, 1080], "hasLayout": false, "modules": modules })
}

fn main() {
    let settings = Settings::default();
    let mut value = serde_json::to_value(&settings).unwrap();
    if value.get("channel_hotkeys").is_none_or(Value::is_null) {
        let keys: Vec<Value> = settings
            .channel_hotkeys()
            .into_iter()
            .map(|key| key.map_or(Value::Null, |key| json!(key.to_string())))
            .collect();
        value["channel_hotkeys"] = Value::Array(keys);
    }
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(|p| p.join(".dev-data"))
        .unwrap_or_else(|| PathBuf::from(".dev-data"));
    let boot = json!({
        "settings": value,
        "defaults": value,
        "version": env!("HEARCLEAR_VERSION"),
        "bundledVersion": hearclear::database_version::BUNDLED_VERSION.to_string(),
        "directory": dir.to_string_lossy(),
        "platform": "macos",
        "fonts": fonts(),
        "inks": { "persistent": inks_json(false), "upstream": inks_json(true) },
        "panelDefaults": panel_defaults_json(),
        "loadError": null,
    });
    let settings = Settings::default();
    let out = json!({
        "boot": boot,
        "resources": resource_status_json(&dir, &settings),
        "preview": preview_layout_json(&settings),
    });
    println!("{}", serde_json::to_string(&out).unwrap());
}
