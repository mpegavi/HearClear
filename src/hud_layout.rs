//! The JSON layout exported by Veyra-LocalizationPlus's offline HUD editor.

use crate::Result;
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

const DESIGN_WIDTH: f64 = 1920.0;
const DESIGN_HEIGHT: f64 = 1080.0;
const MAX_FILE_BYTES: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Module {
    Dialogue,
    Npc,
    Lyrics,
    PoliceStatus,
    PoliceRadio,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Placement {
    /// Pixels relative to the game client area's top-left corner.
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    /// Multiplier for typography and spacing on the 1920 × 1080 reference canvas.
    pub scale: f64,
}

#[derive(Debug, Deserialize)]
pub struct HudLayout {
    version: f64,
    modules: Modules,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Modules {
    dialogue: ModuleConfig,
    npc: ModuleConfig,
    lyrics: ModuleConfig,
    police_status: ModuleConfig,
    police_radio: ModuleConfig,
}

#[derive(Debug, Deserialize)]
struct ModuleConfig {
    x: f64,
    y: f64,
    scale: f64,
    #[serde(default = "default_width")]
    width: f64,
}

fn default_width() -> f64 {
    1.0
}

impl HudLayout {
    /// A missing file is normal. A corrupt or unsupported file is reported to the caller.
    pub fn read(path: &Path) -> Result<Option<Self>> {
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let mut bytes = Vec::new();
        file.take((MAX_FILE_BYTES + 1) as u64)
            .read_to_end(&mut bytes)?;
        if bytes.len() > MAX_FILE_BYTES {
            return Err("HUD layout exceeds the Veyra editor's 16 KiB limit".into());
        }
        let body = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes);
        let config: Self = serde_json::from_slice(body)?;
        if config.version != 1.0 {
            return Err(format!("Unsupported HUD layout version {}", config.version).into());
        }
        Ok(Some(config))
    }

    pub fn place(&self, module: Module, viewport_width: u32, viewport_height: u32) -> Placement {
        let (config, width, height) = match module {
            Module::Dialogue => (&self.modules.dialogue, 840.0, 128.0),
            Module::Npc => (&self.modules.npc, 840.0, 128.0),
            Module::Lyrics => {
                let lyrics = &self.modules.lyrics;
                // The editor classifies the requested anchor before moving it inside the viewport.
                if lyrics.y >= 0.60 && (0.10..=0.65).contains(&lyrics.x) {
                    (lyrics, 840.0, 96.0)
                } else {
                    (lyrics, 396.0, 420.0)
                }
            }
            Module::PoliceStatus => (&self.modules.police_status, 300.0, 568.0),
            Module::PoliceRadio => (&self.modules.police_radio, 500.0, 324.0),
        };

        let scale = config.scale.clamp(0.5, 2.0);
        let width = if matches!(module, Module::Dialogue | Module::Npc) {
            // Veyra quantizes width in 5% steps, including the upper limit after scaling.
            let max_steps = (DESIGN_WIDTH / (width * scale) * 20.0).floor().min(30.0);
            width * ((config.width * 20.0).round().clamp(10.0, max_steps) / 20.0)
        } else {
            width
        };
        let view_width = f64::from(viewport_width);
        let view_height = f64::from(viewport_height);
        let scale_in_view = scale * (view_width / DESIGN_WIDTH).min(view_height / DESIGN_HEIGHT);
        let width_in_view = width * scale_in_view;
        let height_in_view = height * scale_in_view;

        // Preserve the editor's normalized anchor at other window aspects. Clip
        // the projected reservation to the actual game client if it cannot fit.
        let x = config
            .x
            .clamp(0.0, (1.0 - width * scale / DESIGN_WIDTH).max(0.0))
            * view_width;
        let y = config
            .y
            .clamp(0.0, (1.0 - height * scale / DESIGN_HEIGHT).max(0.0))
            * view_height;
        Placement {
            x,
            y,
            width: width_in_view.min((view_width - x).max(0.0)),
            height: height_in_view.min((view_height - y).max(0.0)),
            scale: scale_in_view,
        }
    }
}
