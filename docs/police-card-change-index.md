# 警情卡改造 · 改造点索引（给主开发）

> 依据：`docs/police-card-full-plan.md`（V1.0，638 行）。本索引只给「文件:行 → 动作」，实现细节见方案原文。

## ① 按文件分组的改造热点

### `src/police_status.rs`

| 位置 | 动作 |
|---|---|
| `:3-7` 模块声明 | 追加 `mod lifecycle;`（现有 composer/metadata/scope/support） |
| `:1150-1162 struct Status` | 删 `support_until`、`last_activity`；加 `active_speech: Vec<ActiveSpeech>`（§04 三概念） |
| `:1206-1211 struct KnownField` | 增 `first_seen_at`、`last_reported_at`、`last_changed_at`、`revision`、`evidence_source` |
| `:1631-1633 idle_timeout()` | 保留只读，不再参与收起判定 |
| `:1654-1664 forget()` | 保留（仅采集断流）；同步清理新增字段 |
| `:1674-1688 end_pursuit()` | 改为写 `facts.terminal=Some((label,stamp))` + `incident=Ended`（产生结束摘要）；删 1686 对 `last_activity` 的重写 |
| `:1695-1728 observe()` | 去重键补 `onset` 容差与 `occurrence`；不再写 `last_activity` |
| `:1758-1776 note_visible_audio()` | 改名 `note_active_broadcasts(&[ActiveSpeech], audio_now)`；按 `audio_id + onset(±0.16)` 匹配；`until` 由实例推导（首次显示起硬上限 65s），**不得用 `now` 递增** |
| `:1788-1812 build_card()` | 删 `last_activity` → 「收到警频通报」；标题时间改用 `facts.updated`；删 `let hold = true` |
| `:1864-1868 ending()` | 保留（结束摘要优先） |
| `:1871-1881 reset_incident()` | 保留（仅 Ended→新轮），确认无 elapsed-idle 整表重置 |
| `:1883-1958 Intelligence::apply()` | 同步维护 `first/last_*` 时间与 `revision`；结算/重放不得复活已清事实 |
| `:1989-1995 life()` | 删除（死路径） |
| `:2095-2518 apply_fact()` | 写 `KnownField` 时：值变→`last_changed_at`+`revision+=1`；同值重复→只更新 `last_reported_at` |
| `:2520-2593 clear_fact()` | 局部 clear 只清本范围；不结束警情 |
| `:2653-2689 Intelligence::card()` | 删除 `!hold && age>=life` 收起；字段过滤/年龄改调 `lifecycle::view()` |
| `:1404-1417 support_line_open()` | 删除（恒 true 的死参数），连带删 `support_hold_key` 与 `holds` 形参（1803/1837/2682/2905） |
| `:1508-1564 location_role()` | 细分方向/路线/当前位置/历史位置/事件地点/警方行动地点（`travel_direction`/`lane`/`route` 不得并入 `known`） |
| `:2930-2936 visual_age_label()` + `:28 VISUAL_STALE_AFTER` | 由 lifecycle `temporal_label` 取代 |
| `:2978-2982 age_seconds()` | 时间桶格式移到 lifecycle/渲染层（§07.3） |
| `:3069-3439 field_text()` | 保留为未知字段安全回退 |

### `src/police_status/composer.rs`

| 位置 | 动作 |
|---|---|
| `:35 sections(card)` | 改为 `sections(&DisplayModel)`：从 `KnownField + LifecycleView` 直接组合，不再拆 `field_text` 字符串 |
| `:112-121 phrase_for()/scene_lines()` | 载具优先级（型号>类型>泛动作）、颜色紧邻车型；禁「红色 · 车辆 · 经典跑车」 |
| `:198-224 vehicle_text()` | 历史/可能 → 「最后已知载具」「疑似驾驶」「可能前往」由 freshness 决定 |
| `:338-396 clothing/appearance/support_phrase()` | 英尺英寸→厘米（1ft=30.48/1in=2.54）；衣着按部位独立；来源明确（目击者报告持械 ≠ 警方确认） |
| `:225-262 deployment_lines()` | 同阶段同时间桶合并（「空中支援、特警在途」）；单位+行动+地点仅唯一绑定时组合；未来命令不显示到场 |

### `src/plugin/mod.rs`

| 位置 | 动作 |
|---|---|
| `:704-720` 卡片块 | **删 704-713 全史收集**；只把本帧 `broadcast`/`partner`（`Option<Broadcast>`，含 audio_id+onset）传给 `note_active_police` |
| `:726-746` 写回 | `police_feed::observe` 保留（历史渲染照旧），不参与事实续期 |

### `src/radio.rs`

| 位置 | 动作 |
|---|---|
| `:7130-7163 police_broadcasts()` | `Broadcast` 构造时写入真正 `onset`（primary=`feed_onset`；partner=`partner_caption` 返回的 start） |
| `:7169-7173 note_visible_police()` | 改签名 `note_active_police(&[ActiveSpeech], audio_now)` |
| `:7192 set_police_idle_seconds()` | 语义降级为「翻页节奏」，不再控事实清除 |

### `src/police_feed.rs`

| 位置 | 动作 |
|---|---|
| `:17-21 struct Broadcast` | 增 `onset: f64`（与 `started_at` 区分：started_at 含 cue 偏移） |
| `:90-143 observe()` | 不变（历史队列仍 24h，只是不再喂卡片） |

### `src/settings.rs`

| 位置 | 动作 |
|---|---|
| `:353-378 SubtitleStyles` | 新增 `police_lifecycle` 覆盖项（可选路径/内联阈值），serde 默认 + `skip_serializing_if` |
| `:373 police_idle_seconds` | 注释改「翻页节奏」；不再控清除 |
| `:608 validate()` | 增 `fresh<=stale<=hide` 校验，非法回退默认并告警 |
| `:212-252 InkStyle/BlockPaint` | 扩为 §07 token 结构（background/text_*/status_*/threat_*/separator_*）或新增独立 `PolicePalette` |

### `src/hud_layout.rs`

| 位置 | 动作 |
|---|---|
| `:310-311`、`:223-249`、`:766 footprint` | 卡宽默认 300 → 320（可配 260–420）；高度上限 420 |
| `:159-214` 字号派生 | 引入 §07 分级字号（标题18/正文15-14/组标题12/时间11） |

### `src/plugin/overlay.rs`

| 位置 | 动作 |
|---|---|
| `:2145-2157 CardLayout::measure()` | 内边距水平12/垂直10 分离；`age_column` 0 → 60–76px；区域间距 9；双列间距 12 |
| `:2168/2228/2246` | `age` 由 `None` 改为 `Some(line.age)`（当前卡面根本不画时间） |
| `:1770-1776 age_label()` | 改 §07.3 时间桶 |
| `:2480-2496、2523-2529、2507-2512` | 硬编码 const 色 → token；分隔线随状态色 |
| `:2378-2388` 动画常量 | 淡入150/高亮800/淡出180/高度180-220/标题色200/进入200 |
| 自动翻页 `card_page`/`draw_tone_border` 呼吸 | 删除 |

---

## ② `src/police_status/lifecycle.rs` 接口草案

```rust
//! 事实生命周期：把「多久没通报」投影成显示状态，不写回事实表。

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Freshness { Fresh, Known, Stale, Historical, Hidden }

#[derive(Clone, Copy)]
pub struct Rule {
    pub fresh: f64,            // < fresh => Fresh
    pub stale: Option<f64>,    // fresh..stale => Stale（默认可省）
    pub historical: Option<f64>, // >= => Historical；None = 永不历史化
    pub hide_historical: bool, // 历史化后整行隐藏（方向/瞬时动作）
}

impl Rule {
    pub const NEVER: Rule;                    // —/—（身份/人数/案发地/结束摘要）
    pub fn at(fresh: f64, historical: f64) -> Rule;
    pub fn until(fresh: f64) -> Rule;          // 120/—（可变特征）
    pub fn hide_at(fresh: f64, historical: f64) -> Rule;
}

#[derive(Clone, Copy)]
pub struct View {
    pub state: Freshness,
    pub visible: bool,
    pub last_reported_at: f64,
    pub label_prefix: Option<&'static str>,   // Some("最后通报") / Some("最后已知")
}

/// 按 FieldKey + KnownField（含 values/各时间戳）选规则。
/// 未知 stage/target 走 `Rule::default_safe()`（永不隐藏，仅不历史化），并记诊断。
pub fn rule(key: &FieldKey, field: &KnownField) -> Rule;

/// 计算显示投影。`now` 与事实时间同一音频时钟（秒）。
pub fn view(key: &FieldKey, field: &KnownField, now: f64) -> View;

/// §07.3 时间桶：0–4.999「刚刚」/5–29.999 每5s/30–59.999 每10s/
/// 60–299.999 每20s/≥300 整分钟/负数按0。
pub fn format_age(seconds: f64) -> String;

#[cfg(test)] mod tests;  // 边界：19.999/20、29.999/30、59.999/60、119.999/120、负数
```

默认规则表（秒，fresh/historical，抄 §5.2）：`wantedPhase` pursuit|responding 30/60、reported 30/60、heat 60/120；`visual` visual 15/30、regained 5/30、lost 30/60；`search` active 30/90、ordered 15/60、requested 15/30；`mobility` vehicle|foot 30/60、瞬时 10/20；`location` 直接观察/普通 15/30、疑似 15/45、方向 8/20（隐藏）、路线 15/30、推测目的地 15/45、案发地/最后已知 —/—、搜寻区域 30/90、警方目的地/单位行动 20/45、路障/封路 60/120；`appearance` 身份基础 —/—、可变特征 120/—；`clothing` 60/120；`suspects` 人数身份 —/—、分头 30/60；`threat` 疑似 30/90、确认 60/120、瞬时 10/20；`deployment` requested 15/30、ordered/authorized 20/45、dispatched|en_route 30/60、arriving|deploying 30/60、on_scene 60/120、withdrawal|returning 15/30、withdrawn 5/10、unavailable 15/30；`tracker` 新信号 15/30、active 60/120、lost 15/30；`majorEvent` 6.5/30；整卡/结束摘要 —/—。

---

## ③ §04 / §05 验收测试断言清单

### §04 警频联动
1. 同一句支援字幕在 Recent 队列留 180 秒，事实仍按 60/120 秒历史化（`support_until` 不因队列变化）。
2. 切换 Recent/实时、改字幕偏移、关警频窗、改行数、翻页、回看 → 事实年龄与可见性逐项不变。
3. 100ms 轮询重复渲染不延长任何 `support_until`（同一实例多次调用结果幂等）。
4. 同一 audio_id 不同 onset（重播）→ 视为两次通报；同 audio_id 同 onset（重复识别）→ 只算一次。
5. 未确认候选 / `caption_only` / 元数据查询失败 → 不刷新标题时间、不新增事实。
6. 撤销/替换立即生效（`end_pursuit`/clear 后旧字幕不再续期）。
7. 硬上限：单条支援事实自首次显示起最长 65 秒，超时后即使字幕仍在屏也历史化。

### §05 生命周期 / 周期
8. 19.999s 方向仍显示、20.000s 隐藏；29.999/30 位置历史化；59.999/60 载具与在途支援历史化；119.999/120 衣着与到场历史化（严格 `>=`）。
9. 5 分钟无播报主卡仍可读（不消失）；5 分钟后同轮新事实不清旧人物。
10. 真重新通报（新 onset）更新时间但不播内容高亮；同实例重复识别不改 `revision`。
11. `end_pursuit` 与全局 clear 产生结束摘要；局部 clear 不结束；结束前迟到报告被拒。
12. 结束后无状态字幕不抹除摘要；采集断流 `forget()` 清状态但不伪造「警方撤回」。
13. 超过 128 条 / 90 秒重放压缩后，仍保留有效事实且不复活已清除事实。
14. `police_idle_seconds` 改值不影响任何事实的清除/历史化时刻（只影响翻页节奏）。
15. 未知 target/stage → `Rule::default_safe()`：不隐藏、不报错、记诊断。
