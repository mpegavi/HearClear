#[cfg(test)]
mod bench_probe;
pub mod benchmark;
pub mod broadcast_front;
pub mod builder;
mod compact;
mod conversation_catalog;
// 字幕显示逻辑：Windows 端由经典字幕绘制使用，非 Windows 构建下只有单元测试用到。
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
mod caption_layout;
// 采集层只在 Windows 编译，非 Windows 构建时这里的下混函数只在测试里用到。
#[cfg(any(windows, test))]
mod caption_timing;
mod discovery_scheduler;
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
mod downmix;
mod fingerprint;
mod audio_rpf;
mod latest_queue;
mod library;
pub mod lyric_layout;
pub mod lyric_text;
mod media_balance;
mod media_hint;
mod mission_lyrics;
mod mission_song_probe;
mod overlap;
mod pcm_stream;
#[cfg(any(windows, test))]
mod police_feed;
mod police_reset;
mod police_sequence;
mod police_status;
mod police_waveform;
pub mod present_policy;
mod rolling_votes;
mod settings;
pub mod settings_layout;
mod spectral;
mod sqlite;
mod stream_extract;
mod stream_index;
mod stream_session;
// 描边环口径：Windows 端由插件的渲染路径使用；非 Windows 构建下只有单元测试用到。
#[cfg_attr(not(windows), allow(dead_code))]
mod text_ring;
pub mod trace;
mod track_postings;
pub mod ui_motion;
pub mod upgrade;
mod wanted;
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
mod npc_speakers;
mod recognition;

pub mod database_version;
pub mod full_package;
pub mod game_data_state;
pub mod game_identity;
pub mod hotkey;
pub mod hud_layout;
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
mod hud_motion;
pub mod radio;
pub mod release_catalog;
pub mod release_feed;
pub mod resource_prepare;
#[cfg(windows)]
pub mod runtime_status;
pub mod subtitle_updates;
pub mod wav;

pub use settings::{
    configured_resource_directory, lifecycle_override_name_ok, parse_music_note, BlockPaint,
    BlockStyle, BlockStyles, CaptionHistory, ChannelStyle, Channels, Display, HudPosition, HudSize,
    InkStyle, LyricsMode, LyricsPosition, NpcMode, PoliceCardStyle, PoliceDisplay, PoliceFeedMode,
    Settings, SubtitlePosition, SubtitleStyles, AUTO_FONT_FAMILY, DEFAULT_FONT_FAMILY,
    DEFAULT_MUSIC_NOTE, DEFAULT_POLICE_CARD_SCALE, DEFAULT_POLICE_CARD_WIDTH,
    DEFAULT_POLICE_IDLE_SECONDS, DEFAULT_POLICE_RECENT_LINES, FONT_SIZE_RANGE,
    LETTER_SPACING_RANGE, MAX_FONT_SIZE, MAX_POLICE_RECENT_LINES, MAX_SUBTITLE_OFFSET_MS,
    MAX_UPSTREAM_CAPTION_LINES, MIN_FONT_SIZE, MIN_POLICE_RECENT_LINES, MIN_RENDERED_FONT_SIZE,
    POLICE_CARD_SCALE_RANGE, POLICE_CARD_WIDTH_RANGE, POLICE_IDLE_SECONDS_RANGE,
    RECOMMENDED_FONT_FAMILY, RECOMMENDED_LATIN_FONT_FAMILY,
};

#[cfg(windows)]
mod plugin;

#[cfg(windows)]
pub use plugin::{initialize_hud_fonts, PreviewPainter};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
