mod compact;
mod fingerprint;
mod library;
mod police_status;
mod police_waveform;
mod settings;
mod sqlite;

pub mod database_version;
pub mod hotkey;
pub mod hud_layout;
pub mod radio;
pub mod resource_prepare;
#[cfg(windows)]
pub mod runtime_status;
pub mod wav;

pub use settings::{
    configured_resource_directory, ChannelStyle, Channels, Display, LyricsPosition, PoliceDisplay,
    Settings, SubtitleStyles, MAX_SUBTITLE_OFFSET_MS,
};

#[cfg(windows)]
mod plugin;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
