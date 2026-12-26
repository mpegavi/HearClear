//! 运行期的识别回退开关。
//!
//! 设置里关掉「回退到声纹识别」后，只使用游戏内获取（ViceHook）：声纹/指纹的
//! 查询与后台搜索都不再运行，CPU 更低；探针失效时该频道没有字幕。
//! 由插件在加载设置与热更新时写入。

use std::sync::atomic::{AtomicBool, Ordering};

static FINGERPRINT_FALLBACK: AtomicBool = AtomicBool::new(true);

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn set_fingerprint_fallback(enabled: bool) {
    FINGERPRINT_FALLBACK.store(enabled, Ordering::Relaxed);
}

pub(crate) fn fingerprint_fallback_enabled() -> bool {
    FINGERPRINT_FALLBACK.load(Ordering::Relaxed)
}
