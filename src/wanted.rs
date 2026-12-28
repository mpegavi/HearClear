/// Live wanted stars from the game, when that read is available.
///
/// `None` means the level could not be read. The police card then keeps its
/// idle timeout. A future game-thread read can return `Some(0)` to close the
/// card, or `Some(1..=6)` to hold it open. Calling the game's wanted native
/// from this audio thread is not safe, so the read stays unavailable.
#[cfg_attr(not(windows), allow(dead_code))] // 只有 Windows 运行时读游戏状态
pub fn player_stars() -> Option<u8> {
    let value = PLAYER_STARS.load(Ordering::Relaxed);
    (0..=6).contains(&value).then_some(value as u8)
}

use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

/// 设置里的「读取游戏状态（ViceHook）」是否打开。
static GAME_DATA_ENABLED: AtomicBool = AtomicBool::new(false);
/// 游戏数据探针写入的通缉星级：-1 表示未知，0..=6 为当前星级。
static PLAYER_STARS: AtomicI32 = AtomicI32::new(-1);
/// 追捕是否还在进行：星级 > 0，或消星之后警情分数还没掉下来（上游
/// `scanner_player` 的 `evasion_score_active`）。
static PURSUIT_ACTIVE: AtomicBool = AtomicBool::new(false);
/// 最近一次读到的警情分数（`LAW::GET_WANTED_SCORE`），只给探针日志用；-1 = 读不到。
static LAST_SCORE: AtomicI32 = AtomicI32::new(-1);
/// 最近一次读到的消星后残留热度（ViceHook 游戏字段 `police.heat_tier`，0–6）；
/// -1 = 读不到。和警情分数一起当空心闪星 / 搜寻阶段的 evasion 信号，也写进日志。
static HEAT_TIER: AtomicI32 = AtomicI32::new(-1);

/// 一次通缉读数的原始值（`game_data.rs` 的 `read_wanted` 收集后交给这里判定）。
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct WantedReads {
    /// `GET_PED_WANTED_LEVEL(CPed*)` 的原始值。
    pub direct: Option<i32>,
    /// 通缉对象里的星级字段原始值。
    pub object: Option<i32>,
    /// 脚本 native `GET_PLAYER_WANTED_LEVEL` 的原始值。
    pub native: Option<i32>,
    /// 警情分数 > 0，或 `police.heat_tier` > 0（空心闪星 / 消星后搜寻阶段）。
    pub evasion: bool,
    /// 上一次有效星级。
    pub last: Option<i32>,
}

/// 合成一次通缉判定（对齐 LeonidaSub `scanner_player`）：
/// 直接 / 对象 / native 读到 1..=6 就直接用；还在 evasion（警情分数或残留热度 > 0）
/// 时按 1 星处理，不把读数冲成 0——空心闪星时读数会在 0/1 之间抖，整段逃脱期间
/// 仍要算追捕。返回 `(星级, 是否处于 evasion)`。
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn resolve_wanted_level(reads: &WantedReads) -> (Option<u8>, bool) {
    if let Some(level) = reads.direct.filter(|level| (1..=6).contains(level)) {
        return (Some(level as u8), false);
    }
    if let Some(level) = reads.object.filter(|level| (1..=6).contains(level)) {
        return (Some(level as u8), false);
    }
    if let Some(level) = reads.native.filter(|level| (0..=6).contains(level)) {
        if level > 0 {
            return (Some(level as u8), false);
        }
        if reads.evasion {
            return (Some(1), true);
        }
        return (Some(0), false);
    }
    if reads.evasion {
        return (Some(1), true);
    }
    if reads.direct == Some(0) || reads.object == Some(0) {
        return (Some(0), false);
    }
    match reads.last {
        Some(level @ 0..=6) => (Some(level as u8), false),
        _ => (None, false),
    }
}

/// 设置加载或热更新时写入开关；关掉时把旧读数一并清掉，避免卡片继续按旧星级判定。
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn set_game_data_enabled(enabled: bool) {
    GAME_DATA_ENABLED.store(enabled, Ordering::Relaxed);
    if !enabled {
        PLAYER_STARS.store(-1, Ordering::Relaxed);
        PURSUIT_ACTIVE.store(false, Ordering::Relaxed);
        LAST_SCORE.store(-1, Ordering::Relaxed);
        HEAT_TIER.store(-1, Ordering::Relaxed);
    }
}

/// 游戏数据探针的脚本线程读这个开关；关着时不调 native，也不保留读数。
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn game_data_enabled() -> bool {
    GAME_DATA_ENABLED.load(Ordering::Relaxed)
}

/// 由游戏数据探针写入一次有效读数；`None` 表示这次读不到（未知或无效）。
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn set_player_stars(stars: Option<u8>) {
    let value = stars.filter(|level| *level <= 6).map_or(-1, i32::from);
    PLAYER_STARS.store(value, Ordering::Relaxed);
}

/// 追捕还在进行吗（星级 > 0，或消星后警情分数还没掉下来）。
///
/// 警频的环境警情闸门看它：星级已经归零但分数还在的那段（围捕、逃脱通报）
/// 里，广播仍然要显示；从来没有过星级的人即使有警情分数也不算追捕。
#[cfg_attr(not(windows), allow(dead_code))]
pub fn pursuit_active() -> bool {
    PURSUIT_ACTIVE.load(Ordering::Relaxed)
}

/// 由游戏数据探针写入追捕状态。
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn set_pursuit_active(active: bool) {
    PURSUIT_ACTIVE.store(active, Ordering::Relaxed);
}

/// 最近一次读到的警情分数（`None` = 读不到）。只给日志用。
#[cfg_attr(not(windows), allow(dead_code))]
pub fn last_score() -> Option<i32> {
    let value = LAST_SCORE.load(Ordering::Relaxed);
    (value >= 0).then_some(value)
}

/// 由游戏数据探针写入最近一次读到的警情分数。
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn set_last_score(score: Option<i32>) {
    LAST_SCORE.store(score.unwrap_or(-1), Ordering::Relaxed);
}

/// 最近一次读到的消星后残留热度（`police.heat_tier`，`None` = 读不到）。只给日志用。
#[cfg_attr(not(windows), allow(dead_code))]
pub fn heat_tier() -> Option<i32> {
    let value = HEAT_TIER.load(Ordering::Relaxed);
    (0..=6).contains(&value).then_some(value)
}

/// 由游戏数据探针写入最近一次读到的 `police.heat_tier`。
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn set_heat_tier(tier: Option<i32>) {
    HEAT_TIER.store(tier.unwrap_or(-1), Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn player_stars_only_reports_valid_levels() {
        set_player_stars(Some(3));
        assert_eq!(player_stars(), Some(3));
        set_player_stars(Some(0));
        assert_eq!(player_stars(), Some(0));
        set_player_stars(Some(7));
        assert_eq!(player_stars(), None);
        set_player_stars(None);
        assert_eq!(player_stars(), None);
        // 关掉开关后旧读数不再保留。
        set_player_stars(Some(2));
        set_game_data_enabled(false);
        assert_eq!(player_stars(), None);
        set_game_data_enabled(true);
        assert!(game_data_enabled());
        set_player_stars(None);
    }

    #[test]
    fn pursuit_flag_is_independent_from_the_star_level() {
        set_pursuit_active(false);
        assert!(!pursuit_active());
        // 消星之后：星级 0，但围捕还没结束。
        set_player_stars(Some(0));
        set_pursuit_active(true);
        assert_eq!(player_stars(), Some(0));
        assert!(pursuit_active());
        // 关掉游戏数据开关时旧状态一并清掉。
        set_last_score(Some(40));
        assert_eq!(last_score(), Some(40));
        set_heat_tier(Some(3));
        assert_eq!(heat_tier(), Some(3));
        set_game_data_enabled(false);
        assert!(!pursuit_active());
        assert_eq!(player_stars(), None);
        assert_eq!(last_score(), None);
        assert_eq!(heat_tier(), None);
        set_game_data_enabled(true);
        set_heat_tier(None);
        assert_eq!(heat_tier(), None);
    }

    #[test]
    fn flashing_hollow_stars_do_not_drop_to_zero_during_evasion() {
        // 空心闪星：直接星级读 0、对象字段 0、native 0，但 evasion（分数 / 残留热度）还在。
        let reads = WantedReads {
            direct: Some(0),
            object: Some(0),
            native: Some(0),
            evasion: true,
            last: Some(1),
        };
        assert_eq!(resolve_wanted_level(&reads), (Some(1), true));
        // 连续 250 ms 轮询：evasion 期间每次都给 1，不会在 0/1 之间来回跳。
        for _ in 0..4 {
            let reads = WantedReads {
                direct: Some(0),
                object: Some(0),
                native: None,
                evasion: true,
                last: Some(1),
            };
            assert_eq!(resolve_wanted_level(&reads).0, Some(1));
        }
        // 直接读数为 0、但通缉对象里还读到活跃星：按有星处理。
        let reads = WantedReads {
            direct: Some(0),
            object: Some(2),
            native: None,
            evasion: false,
            last: Some(2),
        };
        assert_eq!(resolve_wanted_level(&reads), (Some(2), false));
        // evasion 结束、真正读到 0：正常清零。
        let reads = WantedReads {
            direct: Some(0),
            object: Some(0),
            native: Some(0),
            evasion: false,
            last: Some(1),
        };
        assert_eq!(resolve_wanted_level(&reads), (Some(0), false));
        // 所有来源都读不到时沿用上一次有效星级。
        let reads = WantedReads {
            last: Some(3),
            ..WantedReads::default()
        };
        assert_eq!(resolve_wanted_level(&reads), (Some(3), false));
        // 从没读到过有效星级：保持未知。
        assert_eq!(
            resolve_wanted_level(&WantedReads::default()),
            (None, false)
        );
    }
}
