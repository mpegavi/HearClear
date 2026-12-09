use crate::{
    hotkey::{Hotkey, OPEN_SETTINGS, TOGGLE_SUBTITLES},
    hud_layout::HudLayout,
    radio::Channel,
    Result,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Display {
    Translation,
    Source,
    Bilingual,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Channels {
    pub radio: bool,
    pub music: bool,
    pub npc: bool,
    pub police: bool,
}

impl Default for Channels {
    fn default() -> Self {
        Self {
            radio: true,
            music: true,
            npc: true,
            police: true,
        }
    }
}

impl Channels {
    pub fn enabled(self, channel: Channel) -> bool {
        match channel {
            Channel::Radio => self.radio,
            Channel::Music => self.music,
            Channel::Npc => self.npc,
            Channel::Police => self.police,
        }
    }

    pub fn mask(self) -> u8 {
        Channel::ALL.into_iter().fold(0, |mask, ch| {
            mask | (u8::from(self.enabled(ch)) << ch as usize)
        })
    }
}

pub const MAX_SUBTITLE_OFFSET_MS: i32 = 5000;

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ChannelStyle {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display: Option<Display>,
    pub offset_ms: i32,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum LyricsPosition {
    #[default]
    FollowLayout,
    Left,
    Right,
    Top,
    Bottom,
}

impl LyricsPosition {
    pub fn compact(self) -> bool {
        matches!(self, Self::Top | Self::Bottom)
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum PoliceDisplay {
    RadioOnly,
    #[default]
    RadioAndCard,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct SubtitleStyles {
    pub radio: ChannelStyle,
    pub music: ChannelStyle,
    pub npc: ChannelStyle,
    pub police: ChannelStyle,
    pub lyrics_position: LyricsPosition,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lyrics_size: Option<i32>,
    pub police_display: PoliceDisplay,
}

impl SubtitleStyles {
    pub fn channel(self, channel: Channel) -> ChannelStyle {
        match channel {
            Channel::Radio => self.radio,
            Channel::Music => self.music,
            Channel::Npc => self.npc,
            Channel::Police => self.police,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub resource_dir: PathBuf,
    pub language: String,
    pub display: Display,
    pub text_size: i32,
    pub bottom_margin: f64,
    pub show_subtitles: bool,
    pub channels: Channels,
    pub subtitle_styles: SubtitleStyles,
    pub steady_lyrics: bool,
    pub settings_hotkey: Option<Hotkey>,
    pub toggle_hotkey: Option<Hotkey>,
    pub use_custom_layout: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hud_layout_file: Option<PathBuf>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            resource_dir: PathBuf::from("GameSub"),
            language: "zh-Hans".into(),
            display: Display::Translation,
            text_size: 30,
            bottom_margin: 0.15,
            show_subtitles: true,
            channels: Channels::default(),
            subtitle_styles: SubtitleStyles::default(),
            steady_lyrics: false,
            settings_hotkey: Some(OPEN_SETTINGS),
            toggle_hotkey: Some(TOGGLE_SUBTITLES),
            // Existing installs automatically use hud-layout.json when present.
            use_custom_layout: true,
            hud_layout_file: None,
        }
    }
}

impl Settings {
    pub fn read(path: &Path) -> Result<Self> {
        let settings: Self = if path.try_exists()? {
            crate::library::read_json(path)?
        } else {
            Self::default()
        };
        settings.validate()?;
        Ok(settings)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        self.validate()?;
        let timestamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let temporary = path.with_extension(format!("{}.{}.tmp", std::process::id(), timestamp));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        let write = (|| -> Result<()> {
            serde_json::to_writer_pretty(&mut file, self)?;
            writeln!(file)?;
            file.sync_all()?;
            Ok(())
        })();
        drop(file);
        let result = write.and_then(|()| fs::rename(&temporary, path).map_err(Into::into));
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result
    }

    pub fn channel_display(&self, channel: Channel) -> Display {
        self.subtitle_styles
            .channel(channel)
            .display
            .unwrap_or(self.display)
    }

    pub fn resource_root(&self, directory: &Path) -> PathBuf {
        directory.join(&self.resource_dir)
    }

    /// Resolve the selected layout or discover the two supported default locations.
    pub fn layout_path(&self, directory: &Path) -> Result<Option<PathBuf>> {
        if let Some(path) = &self.hud_layout_file {
            return Ok(Some(directory.join(path)));
        }
        for path in [
            directory.join("hud-layout.json"),
            self.resource_root(directory).join("ui/hud-layout.json"),
        ] {
            if path.try_exists()? {
                return Ok(Some(path));
            }
        }
        Ok(None)
    }

    /// Check a newly selected layout before a settings window makes it active.
    pub fn load_hud_layout(&self, directory: &Path) -> Result<Option<HudLayout>> {
        let Some(path) = self.layout_path(directory)? else {
            return Ok(None);
        };
        let layout =
            HudLayout::read(&path).map_err(|error| format!("{}: {error}", path.display()))?;
        if layout.is_none() && self.hud_layout_file.is_some() {
            return Err(format!("HUD layout file not found: {}", path.display()).into());
        }
        Ok(layout)
    }

    fn validate(&self) -> Result<()> {
        if !matches!(self.language.as_str(), "zh-Hans" | "zh-Hant") {
            return Err("数据库语言请选简体中文或繁体中文。".into());
        }
        if !(16..=72).contains(&self.text_size) {
            return Err("字号请输入 16 到 72 之间的整数。".into());
        }
        if self
            .subtitle_styles
            .lyrics_size
            .is_some_and(|size| !(16..=72).contains(&size))
        {
            return Err("歌词字号请输入 16 到 72 之间的整数。".into());
        }
        if Channel::ALL.into_iter().any(|channel| {
            let offset = self.subtitle_styles.channel(channel).offset_ms;
            !(-MAX_SUBTITLE_OFFSET_MS..=MAX_SUBTITLE_OFFSET_MS).contains(&offset)
        }) {
            return Err("字幕时间微调请输入 -5000 到 5000 之间的整数。".into());
        }
        if !(0.02..=0.45).contains(&self.bottom_margin) {
            return Err("距画面底部请输入 2 到 45 之间的百分比。".into());
        }
        if self.settings_hotkey.is_some() && self.settings_hotkey == self.toggle_hotkey {
            return Err("打开设置和切换字幕不能使用同一组快捷键。".into());
        }
        if self.resource_dir.as_os_str().is_empty() {
            return Err("请选择 GameSub 资源目录。".into());
        }
        if self
            .hud_layout_file
            .as_ref()
            .is_some_and(|value| value.as_os_str().is_empty())
        {
            return Err("HUD 布局文件路径为空。".into());
        }
        Ok(())
    }
}

/// Resolve resources as the plugin does, relative to the directory containing the DLL.
pub fn configured_resource_directory(directory: &Path) -> Result<PathBuf> {
    let settings = Settings::read(&directory.join("hearclear.json"))?;
    Ok(settings.resource_root(directory))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_config_and_graphical_preferences_round_trip() -> Result<()> {
        let root =
            std::env::temp_dir().join(format!("gamesub-preferences-test-{}", std::process::id()));
        fs::create_dir(&root)?;
        let result = (|| {
            let file = root.join("hearclear.json");
            fs::write(
                &file,
                r#"{"resource_dir":"字幕库","display":"source","bottom_margin":0.22}"#,
            )?;
            let before = Settings::read(&file)?;
            assert!(before.use_custom_layout && before.show_subtitles);
            assert_eq!(before.settings_hotkey, Some(OPEN_SETTINGS));
            assert_eq!(before.toggle_hotkey, Some(TOGGLE_SUBTITLES));
            assert_eq!(before.resource_root(&root), root.join("字幕库"));

            let after = Settings {
                show_subtitles: false,
                settings_hotkey: None,
                toggle_hotkey: Some("Alt+F23".parse()?),
                use_custom_layout: false,
                display: Display::Bilingual,
                ..before
            };
            after.save(&file)?;
            assert_eq!(Settings::read(&file)?, after);

            let invalid = Settings {
                text_size: 80,
                ..after.clone()
            };
            assert!(invalid.save(&file).is_err());
            let duplicate = Settings {
                settings_hotkey: after.toggle_hotkey,
                ..after.clone()
            };
            assert!(duplicate.save(&file).is_err());
            assert_eq!(Settings::read(&file)?, after);

            let external = root.join("字幕库/ui");
            fs::create_dir_all(&external)?;
            let fallback = external.join("hud-layout.json");
            fs::write(&fallback, include_str!("../hud-layout.example.json"))?;
            assert_eq!(after.layout_path(&root)?, Some(fallback));
            assert!(after.load_hud_layout(&root)?.is_some());

            let local = root.join("hud-layout.json");
            fs::write(&local, include_str!("../hud-layout.example.json"))?;
            assert_eq!(after.layout_path(&root)?, Some(local));
            let missing = Settings {
                hud_layout_file: Some("missing.json".into()),
                ..after
            };
            assert!(missing.load_hud_layout(&root).is_err());
            Ok(())
        })();
        let cleanup = fs::remove_dir_all(root);
        result.and_then(|()| cleanup.map_err(Into::into))
    }
}
