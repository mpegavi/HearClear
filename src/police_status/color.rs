//! 载具/衣着颜色的显示本地化（V6 G09）。
//!
//! 只决定「怎么显示」，不修改事实里的原始 `colorLabel` / `colorKey`。
//! 优先级：有效中文 label 原样使用 → 规范 key 查枚举表 → 未知返回 None。
//! 未知颜色不会被猜成任何具体颜色；中文卡面只显示可确定的车型，原始值仍保留在
//! 事实字段里供诊断。

/// 规范 key（小写、空格/连字符/下划线归一，去掉英文冠词）→ 中文显示名。
///
/// 枚举数据驱动：主表覆盖真实 `police-metadata.sqlite` 全量扫描
/// （1,112,209 行 / 57 个 colorKey，含车辆颜色与衣着颜色/工艺属性），中文
/// 文案取自元数据库自己的 `colorLabel` 多数值；`brightly colored` 按 V6 G09
/// 与 L21 要求显示为「亮色」，不推断具体色相。额外保留少量常见通用色别名。
const COLORS: &[(&str, &str)] = &[
    // —— 真实 metadata 全量 colorKey（见 scripts/v6_scan_metadata_colors.py）——
    ("acid wash", "酸洗做旧的"),
    ("beige", "米色"),
    ("black", "黑色"),
    ("bleach wash", "漂白水洗的"),
    ("bleached", "漂白的"),
    ("blonde", "金色"),
    ("blue", "蓝色"),
    ("branded", "带品牌标识的"),
    ("bright", "亮色"),
    ("bright green", "亮绿色"),
    ("bright grey", "亮灰色"),
    ("bright orange", "亮橙色"),
    ("bright pink", "鲜粉色"),
    ("bright red", "亮红色"),
    ("bright yellow", "亮黄色"),
    ("brightly colored", "亮色"),
    ("bronze", "古铜色"),
    ("brown", "棕色"),
    ("dark blue", "深蓝色"),
    ("dark colored", "深色"),
    ("dark green", "深绿色"),
    ("dark grey", "深灰色"),
    ("dark orange", "深橙色"),
    ("dark red", "深红色"),
    ("dark silver", "深银色"),
    ("distressed", "做旧的"),
    ("dyed", "染过的"),
    ("fair", "浅色"),
    ("gang affiliated", "带帮派标识的"),
    ("gold", "金色"),
    ("graphic", "印花的"),
    ("gray", "灰色"),
    ("green", "绿色"),
    ("grey", "灰色"),
    ("grey brown", "灰棕色"),
    ("heather grey", "麻灰色"),
    ("khaki", "卡其色"),
    ("khaki brown", "卡其棕色"),
    ("light blue", "浅蓝色"),
    ("light colored", "浅色"),
    ("light green", "浅绿色"),
    ("light grey", "浅灰色"),
    ("multi colored", "多色"),
    ("orange", "橙色"),
    ("patterned", "带图案的"),
    ("pink", "粉色"),
    ("purple", "紫色"),
    ("red", "红色"),
    ("silver", "银色"),
    ("stone wash", "石洗做旧的"),
    ("striped", "条纹的"),
    ("white", "白色"),
    ("wrapped", "有贴膜的"),
    ("yellow", "黄色"),
    // —— 常见拼写/别名（不覆盖未知色）——
    ("bright colored", "亮色"),
    ("dark gray", "深灰色"),
    ("light gray", "浅灰色"),
    ("light red", "浅红色"),
    ("light pink", "浅粉色"),
    ("cream", "奶油色"),
    ("golden", "金色"),
    ("tan", "棕褐色"),
    ("maroon", "栗色"),
    ("teal", "青色"),
    ("turquoise", "绿松石色"),
    ("navy", "藏青色"),
    ("chrome", "铬色"),
];

/// 归一化颜色 key：大小写不敏感，空白/连字符/下划线视为同一分隔，
/// 并去掉元数据参数里常见的英文冠词（`a brightly colored` → `brightly colored`）。
pub(crate) fn normalize_key(raw: &str) -> String {
    let mut parts: Vec<String> = raw
        .split(|c: char| c.is_whitespace() || c == '-' || c == '_')
        .filter(|part| !part.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    if matches!(
        parts.first().map(String::as_str),
        Some("a") | Some("an") | Some("the")
    ) {
        parts.remove(0);
    }
    parts.join(" ")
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

/// 共用颜色解析（V7-08）：先识别可用的中文 `label` 或枚举映射；`label` 为空
/// 或未知时再尝试 `key`；两者都未知返回 `None`（中文卡面省略颜色词，原始值仍
/// 保留在事实里供诊断）。
pub(crate) fn resolve_color(label: Option<&str>, key: Option<&str>) -> Option<String> {
    label
        .and_then(localize_color)
        .or_else(|| key.and_then(localize_color))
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

    /// 真实 `police-metadata.sqlite` 全量扫描得到的全部 colorKey 必须都能本地化，
    /// 不允许把元数据里已有的颜色词静默丢弃。
    #[test]
    fn all_observed_metadata_color_keys_are_covered() {
        let observed = [
            "acid wash",
            "beige",
            "black",
            "bleach wash",
            "bleached",
            "blonde",
            "blue",
            "branded",
            "bright",
            "bright green",
            "bright grey",
            "bright orange",
            "bright pink",
            "bright red",
            "bright yellow",
            "brightly colored",
            "bronze",
            "brown",
            "dark blue",
            "dark colored",
            "dark green",
            "dark grey",
            "dark orange",
            "dark red",
            "dark silver",
            "distressed",
            "dyed",
            "fair",
            "gang affiliated",
            "gold",
            "graphic",
            "gray",
            "green",
            "grey",
            "grey-brown",
            "heather grey",
            "khaki",
            "khaki-brown",
            "light blue",
            "light colored",
            "light green",
            "light grey",
            "multi-colored",
            "orange",
            "patterned",
            "pink",
            "purple",
            "red",
            "silver",
            "stone wash",
            "striped",
            "white",
            "wrapped",
            "yellow",
        ];
        for key in observed {
            assert!(
                localize_color(key).is_some(),
                "metadata color key {key:?} is not localized"
            );
        }
        assert_eq!(localize_color("bright orange").as_deref(), Some("亮橙色"));
        assert_eq!(localize_color("multi-colored").as_deref(), Some("多色"));
        assert_eq!(localize_color("heather grey").as_deref(), Some("麻灰色"));
        assert_eq!(localize_color("wrapped").as_deref(), Some("有贴膜的"));
        assert_eq!(localize_color("acid wash").as_deref(), Some("酸洗做旧的"));
        assert_eq!(localize_color("bronze").as_deref(), Some("古铜色"));
        assert_eq!(localize_color("grey-brown").as_deref(), Some("灰棕色"));
    }

    #[test]
    fn articles_and_dash_variants_normalize_to_the_same_key() {
        assert_eq!(
            localize_color("a brightly colored").as_deref(),
            Some("亮色")
        );
        assert_eq!(localize_color("an orange").as_deref(), Some("橙色"));
        assert_eq!(localize_color("a dark blue").as_deref(), Some("深蓝色"));
        assert_eq!(localize_color("dark-colored").as_deref(), Some("深色"));
        assert_eq!(localize_color("khaki-brown").as_deref(), Some("卡其棕色"));
    }

    /// V7-08：label 为空或未知时回退到 key；label 可用时 label 优先；
    /// 两者都未知返回 None，绝不把未知英文颜色塞进中文卡。
    #[test]
    fn resolve_color_falls_back_to_the_key_only_when_the_label_cannot_be_used() {
        // label 未知英文、key 有效 → 用 key
        assert_eq!(
            resolve_color(Some("colour-unknown"), Some("dark blue")).as_deref(),
            Some("深蓝色")
        );
        // label 未知中文？含中文即视为有效本地化，原样保留
        assert_eq!(
            resolve_color(Some("深蓝色"), Some("red")).as_deref(),
            Some("深蓝色")
        );
        // label 为空 → 用 key
        assert_eq!(
            resolve_color(Some("  "), Some("red")).as_deref(),
            Some("红色")
        );
        assert_eq!(resolve_color(None, Some("red")).as_deref(), Some("红色"));
        // label 有效 → label 优先，key 不覆盖
        assert_eq!(
            resolve_color(Some("红色"), Some("blue")).as_deref(),
            Some("红色")
        );
        // 两者都未知 → None
        assert_eq!(
            resolve_color(Some("mauve surprise"), Some("taupe surprise")),
            None
        );
        assert_eq!(resolve_color(None, None), None);
        // 深浅色合并：label 未知、key 是「深蓝」类组合也照常本地化
        assert_eq!(
            resolve_color(Some("a dark gray"), None).as_deref(),
            Some("深灰色")
        );
    }
}
