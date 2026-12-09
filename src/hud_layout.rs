//! The JSON layout exported by Veyra-LocalizationPlus's offline HUD editor.

use crate::{BlockPaint, LyricsMode, LyricsPosition, PoliceFeedMode, Result, Settings};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

const DESIGN_WIDTH: f64 = 1920.0;
const DESIGN_HEIGHT: f64 = 1080.0;
const MAX_FILE_BYTES: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Module {
    Dialogue,
    Npc,
    Lyrics,
    PoliceStatus,
    PoliceRadio,
}

impl Module {
    pub const ALL: [Self; 5] = [
        Self::Dialogue,
        Self::Lyrics,
        Self::Npc,
        Self::PoliceRadio,
        Self::PoliceStatus,
    ];

    /// Default HUD colors in the renderer's BGR order, [prefix, body].
    pub const fn default_inks(self) -> [[u8; 3]; 2] {
        let prefix = match self {
            Self::Dialogue => [189, 141, 243],
            Self::Lyrics => [217, 247, 236],
            Self::Npc => [165, 230, 247],
            Self::PoliceRadio | Self::PoliceStatus => [123, 214, 245],
        };
        let body = match self {
            Self::Lyrics => [217, 247, 236],
            _ => [251, 251, 251],
        };
        [prefix, body]
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HudPanel {
    pub bounds: [i32; 4],
    pub font_size: i32,
    pub prefix_size: i32,
    pub secondary_size: i32,
    pub letter_spacing: i32,
    pub paint: BlockPaint,
    pub top_inset: Option<i32>,
    max_height: i32,
}

impl HudPanel {
    #[cfg(any(windows, test))]
    pub(crate) fn avoid_vertical(
        mut self,
        viewport: [i32; 4],
        obstacles: &[[i32; 4]],
    ) -> Option<Self> {
        let [x, old_y, width, height] = self.bounds;
        let [_, top, _, viewport_height] = viewport;
        let bottom = top + viewport_height;
        let gap = (viewport_height / 100).max(4);
        let blockers: Vec<_> = obstacles.iter().filter(|&&[left, _, span, _]| {
            x < left + span && left < x + width
        }).map(|&[_, y, _, h]| (y - gap, y + h + gap)).collect();
        let candidates = std::iter::once(old_y).chain(blockers.iter().flat_map(|&(a, b)| [a - height, b]));
        let y = candidates.filter(|&y| {
            y >= top && y + height <= bottom
                && blockers.iter().all(|&(a, b)| y >= b || y + height <= a)
        }).min_by_key(|&y| (y.abs_diff(old_y), y))?;
        self.bounds[1] = y;
        let available = if self.top_inset.is_some() {
            blockers.iter().filter_map(|&(a, _)| (a >= y + height).then_some(a))
                .min().unwrap_or(bottom) - y
        } else {
            y + height - blockers.iter().filter_map(|&(_, b)| (b <= y).then_some(b))
                .max().unwrap_or(top)
        };
        self.max_height = self.max_height.min(available).max(height);
        Some(self)
    }

    pub fn place(
        module: Module,
        [width, height]: [i32; 2],
        settings: &Settings,
        layout: Option<&HudLayout>,
    ) -> Self {
        let styles = &settings.subtitle_styles;
        let block = styles.blocks.get(module);
        let is_lyrics = module == Module::Lyrics;
        let recent_police = styles.police_feed == PoliceFeedMode::Recent;
        let lyrics_mode = styles.lyrics_mode(layout);
        let imported = layout
            .filter(|_| !is_lyrics || styles.lyrics_position == LyricsPosition::FollowLayout)
            .map(|layout| layout.place(module, width as u32, height as u32));
        let height_scale = f64::from(height) / DESIGN_HEIGHT;
        let viewport_scale = height_scale.min(f64::from(width) / DESIGN_WIDTH);

        let font_size = match (block.text_size, imported) {
            (Some(size), _) => f64::from(size) * height_scale,
            (None, Some(target)) => {
                let size = match module {
                    Module::PoliceStatus => 22,
                    Module::Lyrics => styles.lyrics_size.unwrap_or(27),
                    _ => 27,
                };
                f64::from(size) * target.scale
            }
            (None, None) => {
                let size = match module {
                    Module::Lyrics => styles.lyrics_size.unwrap_or(settings.text_size),
                    Module::PoliceStatus => settings.text_size * 4 / 5,
                    _ => settings.text_size,
                };
                f64::from(size) * height_scale
            }
        };
        let min_font = if is_lyrics || imported.is_some() { 10 } else { 13 };
        let font_size = (font_size.round() as i32).clamp(min_font, 144);
        let prefix_size = block
            .paint
            .prefix_size
            .map_or_else(
                || match module {
                    Module::Lyrics => font_size * 5 / 3,
                    Module::PoliceStatus => font_size * 3 / 4,
                    _ => font_size * 4 / 5,
                },
                |size| (f64::from(size) * height_scale).round() as i32,
            )
            .clamp(8, 220);
        let secondary_size = block.secondary_text_size
            .map(|size| (f64::from(size) * height_scale).round() as i32)
            .unwrap_or_else(|| match module {
                Module::PoliceStatus => font_size * 2 / 3,
                Module::PoliceRadio => font_size * 3 / 4,
                _ => font_size * 4 / 5,
            })
            .clamp(7, 144);
        let [mut x, mut y, mut panel_width, mut panel_height] = if let Some(target) = imported {
            [target.x, target.y, target.width, target.height].map(|value| value.round() as i32)
        } else {
            let base_font = (f64::from(settings.text_size) * height_scale).round() as i32;
            let caption_height = (font_size * 5).min(height / 2);
            let base_height = (base_font.clamp(16, 96) * 5).min(height / 2);
            let margin = (f64::from(height) * settings.bottom_margin).round() as i32;
            let dialogue_top = height - margin - caption_height;
            let caption_width = width * 84 / 100;
            let center = (width - caption_width) / 2;
            match module {
                Module::Dialogue => [center, dialogue_top, caption_width, caption_height],
                Module::Npc => [center, dialogue_top - base_height, caption_width, caption_height],
                Module::PoliceRadio => [width * 3 / 100, height / 8, width / 3, caption_height],
                Module::PoliceStatus => {
                    let top = if recent_police && styles.blocks.police_radio.position.is_none() {
                        let [_, top, _, rows] = Self::place(Module::PoliceRadio, [width, height], settings, layout).bounds;
                        top + rows + 8
                    } else {
                        height / 8 + base_height + 8
                    };
                    [width * 3 / 100, top, width * 23 / 100, (height - top).min(font_size * 22)]
                }
                Module::Lyrics if styles.lyrics_position.compact() => {
                    let edge = height / 20;
                    let rows = font_size * 3;
                    let top = if styles.lyrics_position == LyricsPosition::Top {
                        edge
                    } else {
                        height - edge - rows
                    };
                    [width / 8, top, width * 3 / 4, rows]
                }
                Module::Lyrics => {
                    let left = if styles.lyrics_position == LyricsPosition::Left {
                        width * 3 / 100
                    } else {
                        width * 72 / 100
                    };
                    [left, height / 5, width / 4, height * 39 / 100]
                }
            }
        };
        if is_lyrics {
            match lyrics_mode {
                LyricsMode::Scroll => {
                    panel_width = panel_width.max(font_size * 11);
                    panel_height = panel_height.max(font_size * 8);
                }
                LyricsMode::SingleLine => {
                    panel_width = panel_width.max(width / 2);
                    panel_height = (font_size * 2).max(prefix_size * 6 / 5);
                }
            }
        } else if module == Module::PoliceRadio && recent_police {
            panel_width = panel_width.max(font_size * 12);
            let rows = i32::from(styles.recent_police_lines()).max(2);
            panel_height = panel_height.max((font_size * (3 * rows / 2 + 2)).min(height * 38 / 100));
        } else if module == Module::PoliceStatus {
            panel_width = panel_width.max(font_size * 8);
        } else if block.text_size.is_some() {
            panel_height = panel_height.max(font_size * 5);
        }
        if let Some(size) = block.size {
            panel_width = (size.width * f64::from(width)).round() as i32;
            panel_height = (size.height * f64::from(height)).round() as i32;
        }
        panel_width = panel_width.clamp(1, width.max(1));
        panel_height = panel_height.clamp(1, height.max(1));
        if let Some(position) = block.position {
            let (min_width, min_height) = if block.size.is_some() {
                (panel_width, panel_height)
            } else {
                (
                    panel_width.min(font_size * 9),
                    panel_height.min(font_size * 3),
                )
            };
            x = ((position.x * f64::from(width)).round() as i32)
                .clamp(0, (width - min_width).max(0));
            y = ((position.y * f64::from(height)).round() as i32)
                .clamp(0, (height - min_height).max(0));
            panel_width = panel_width.min((width - x).max(1));
            panel_height = panel_height.min((height - y).max(1));
        } else {
            x = x.clamp(0, (width - panel_width).max(0));
            y = y.clamp(0, (height - panel_height).max(0));
        }
        let top_inset = imported
            .map(|target| (4.0 * target.scale).round() as i32)
            .or_else(|| {
                (is_lyrics
                    || module == Module::PoliceStatus
                    || module == Module::PoliceRadio && recent_police)
                    .then_some((4.0 * viewport_scale).round() as i32)
            });
        let max_height = if block.size.is_some() {
            panel_height
        } else if top_inset.is_some() {
            height - y
        } else {
            y + panel_height
        };
        Self {
            bounds: [x, y, panel_width, panel_height],
            font_size,
            prefix_size,
            secondary_size,
            letter_spacing: (f64::from(block.letter_spacing) * height_scale).round() as i32,
            paint: block.paint,
            top_inset,
            max_height: max_height.max(panel_height),
        }
    }

    #[cfg(windows)]
    pub(crate) fn fit_content(&mut self, required_height: i32) {
        let previous = self.bounds[3];
        let height = required_height.clamp(previous, self.max_height);
        if self.top_inset.is_none() {
            self.bounds[1] -= height - previous;
        }
        self.bounds[3] = height;
    }

    #[cfg(windows)]
    pub(crate) fn content_height_limit(&self) -> i32 {
        self.max_height
    }

    #[cfg(windows)]
    pub(crate) fn set_preview_height(&mut self, height: i32) {
        self.bounds[3] = height;
        self.max_height = height;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subtitle_band_avoidance_preserves_the_viewport_origin() {
        let settings = Settings::default();
        let mut panel = HudPanel::place(Module::Dialogue, [1920, 1080], &settings, None);
        panel.bounds[0] += 200;
        panel.bounds[1] += 100;
        let [x, _, width, height] = panel.bounds;
        let native_top = 100 + 1080 * 76 / 100;
        let repositioned = panel.avoid_vertical(
            [200, 100, 1920, 1080],
            &[[392, native_top, 1536, 108]],
        ).unwrap();
        assert_eq!(repositioned.bounds, [x, native_top - 10 - height, width, height]);
    }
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
    pub fn compact_lyrics(&self) -> bool {
        let lyrics = &self.modules.lyrics;
        lyrics.y >= 0.60 && (0.10..=0.65).contains(&lyrics.x)
    }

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
                if self.compact_lyrics() {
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
