//! 载具/衣着颜色的显示本地化（V6 G09）。
//!
//! 只决定「怎么显示」，不修改事实里的原始 `colorLabel` / `colorKey`。
//! 优先级：有效中文 label 原样使用 → 规范 key 查枚举表 → 未知返回 None。
//! 未知颜色不会被猜成任何具体颜色；中文卡面只显示可确定的车型，原始值仍保留在
//! 事实字段里供诊断。

/// 规范 key（小写、空格/连字符/下划线归一）→ 中文显示名。
///
/// 枚举数据驱动；`brightly colored` 按游戏元数据语义显示为「亮色」，不推断
/// 具体色相。只收录能确定含义的通用颜色与 dark/light 组合。
const COLORS: &[(&str, &str)] = &[
    ("brightly colored", "亮色"),
    ("bright colored", "亮色"),
    ("black", "黑色"),
    ("white", "白色"),
    ("grey", "灰色"),
    ("gray", "灰色"),
    ("silver", "银色"),
    ("red", "红色"),
    ("blue", "蓝色"),
    ("green", "绿色"),
    ("yellow", "黄色"),
    ("orange", "橙色"),
    ("purple", "紫色"),
    ("pink", "粉色"),
    ("brown", "棕色"),
    ("beige", "米色"),
    ("cream", "奶油色"),
    ("gold", "金色"),
    ("golden", "金色"),
    ("tan", "棕褐色"),
    ("maroon", "栗色"),
    ("teal", "青色"),
    ("turquoise", "绿松石色"),
    ("navy", "藏青色"),
    ("bronze", "青铜色"),
    ("chrome", "铬色"),
    ("dark blue", "深蓝色"),
    ("light blue", "浅蓝色"),
    ("dark green", "深绿色"),
    ("light green", "浅绿色"),
    ("dark red", "深红色"),
    ("light red", "浅红色"),
    ("dark grey", "深灰色"),
    ("dark gray", "深灰色"),
    ("light grey", "浅灰色"),
    ("light gray", "浅灰色"),
    ("dark purple", "深紫色"),
    ("light pink", "浅粉色"),
];

/// 归一化颜色 key：大小写不敏感，空白/连字符/下划线视为同一分隔。
pub(crate) fn normalize_key(raw: &str) -> String {
    raw.split(|c: char| c.is_whitespace() || c == '-' || c == '_')
        .filter(|part| !part.is_empty())
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

/// 是否已经包含中文字符（视为有效本地化 label）。
fn has_cjk(text: &str) -> bool {
    text.chars().any(|c| matches!(c, '\u{4e00}'..='\u{9fff}'))
}

/// 把原始颜色值本地化为卡片显示文字。
///
/// 含中文的 label 原样保留；否则按规范 key 查表。未知值返回 `None`，
/// 调用方不得猜色（中文卡面省略该颜色词，原始值仍留在事实里）。
pub(crate) fn localize_color(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if has_cjk(trimmed) {
        return Some(trimmed.to_owned());
    }
    let key = normalize_key(trimmed);
    if let Some((_, zh)) = COLORS.iter().find(|(name, _)| *name == key) {
        return Some((*zh).to_owned());
    }
    // 组合色：「深/浅 + 已知颜色」，按字面含义组合，不猜测色相。
    for (prefix_en, prefix_zh) in [("dark ", "深"), ("light ", "浅")] {
        if let Some(rest) = key.strip_prefix(prefix_en) {
            if let Some((_, zh)) = COLORS.iter().find(|(name, _)| *name == rest) {
                if !zh.ends_with('色') {
                    return Some(format!("{prefix_zh}{zh}色"));
                }
                return Some(format!("{prefix_zh}{zh}"));
            }
        }
    }
    None
}

/// 诊断用：未知颜色的规范 key（已知或中文 label 返回 None）。
#[cfg(test)]
pub(crate) fn unknown_color_key(raw: &str) -> Option<String> {
    localize_color(raw).is_none().then(|| normalize_key(raw))
}

/// 映射表导出（用于生成 color_mapping.csv 与测试覆盖检查）。
#[cfg(test)]
pub(crate) fn table() -> &'static [(&'static str, &'static str)] {
    COLORS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bright_colored_maps_to_generic_bright_not_a_guess() {
        assert_eq!(localize_color("brightly colored").as_deref(), Some("亮色"));
        assert_eq!(localize_color("Brightly-Colored").as_deref(), Some("亮色"));
        assert_eq!(localize_color("BRIGHTLY_COLORED").as_deref(), Some("亮色"));
    }

    #[test]
    fn chinese_label_wins_and_known_keys_normalize() {
        assert_eq!(localize_color(" 深蓝色 ").as_deref(), Some("深蓝色"));
        assert_eq!(localize_color("red").as_deref(), Some("红色"));
        assert_eq!(localize_color("Dark-Blue").as_deref(), Some("深蓝色"));
        assert_eq!(localize_color("light_gray").as_deref(), Some("浅灰色"));
    }

    #[test]
    fn unknown_key_is_not_guessed_and_is_recorded_for_diagnostics() {
        assert_eq!(localize_color("chartreuse surprise"), None);
        assert_eq!(localize_color("   "), None);
        assert_eq!(
            unknown_color_key("Chartreuse-Surprise").as_deref(),
            Some("chartreuse surprise")
        );
    }
}
