# 警情算法与 HUD 专项优化 · 交付清单

需求出处：`docs/police-hud-requirements.md`（2026-12-13 存档，十项）。本文按需求 §12 的交付清单逐项对账，标出证据位置与仍未完成的部分，供验收与后续排期。

## 一、十项总账

| # | 需求 | 状态 | 落点与证据 |
|---|---|---|---|
| 1 | 语义作用域规则 + 配方移植（含差异清单、回归测试） | **完成**；分层与差异清单见 §二 | `tools/export_scope_recipes.py`、`assets/police_scope_recipes.json`（196 条配方 / 2 个 archive 分支 / 10 组恢复参数）、`src/police_status/scope.rs`（7 个测试）、`metadata.rs` 的 `reviewed_facts` 回退链；差异表在 `docs/upstream-port.md` §剩余差异 |
| 2 | 字段级共同事实抽取 | **完成** | 仅对 `mobility` + `location` 做字段级交集；`police_status.rs` 的 `common_facts()` (:949) / `merge_common_fact()` (:903)（要求 target/operation/subjectId/timeScope/evidenceCertainty/evidenceSource/subjectScope/observerScope 一致，破坏性 operation 不部分匹配，多解放弃） |
| 3 | 生命周期 Idle / Active / Ended，去时间重置 | **完成** | `Incident::{Idle, Active, Ended}` (:1168-1172)，`Ended` 由 `Report::standdown("追捕已结束")` 给出结束摘要；保留 `REPORT_LIMIT = 128` (:30)、`FACT_HISTORY = 90` (:29)、checkpoint、`pursuit_boundary`；测试 `new_pursuit_reports_extend_the_card_until_inactivity_or_standdown`、`a_native_suspect_down_call_ends_the_pursuit` |
| 4 | 支援 / 搜寻状态常驻 | **完成** | 部署行按 unit 常驻至被替换，`search` 状态常驻到 `standdown`；测试 `a_card_with_only_a_deployment_row_stays_on_screen_and_keeps_its_clock` |
| 5 | `composer.rs` 结构化组合层 | **完成** | `src/police_status/composer.rs`：`sections(card) -> Vec<CardSection>` 按标题 / 位置·载具 / 外貌·衣着 / 威胁·疑点 / 部署五个区组装，只吃已解析的字段，不碰原始 metadata |
| 6 | 纯文字紧凑卡（去图标/星星/翻页/呼吸） | **完成** | `overlay.rs` `CardLayout`（宽度由 HUD 版面决定、默认 300；内边距随字号、标题 18 / 正文 15 / 辅 12、行距 4、区间距 8、无外框无图标、无 chip 小方块）；`Card.stars/lost` 不再驱动描边呼吸，只保留颜色分级 |
| 7 | 片段级变化检测与渲染优化 | **完成**（删除淡出未做，见 §三） | `CardLine::revision()`（FNV-1a，年龄不参与）+ `CaptionWindow.line_since` + `CARD_HIGHLIGHT = 700ms` 亮度 +60 回落；测试 `a_line_revision_ignores_the_clock_and_tracks_the_text` |
| 8 | 重大事件提醒 | **完成** | `police_alert` 独立窗口，纯文字、事发后 3～6 s（门限 `age < 6`）单独显示，同一句重复不重弹，不遮挡/不清空主卡 |
| 9 | 离线对照 + Windows 验证 | **完成** | 离线：398 个 lib 测试全绿（含 `parity` 与上游 Python 逐条对照），含配方词表白名单交叉校验（`every_ported_recipe_is_inside_the_supported_vocabulary`、`every_branch_points_at_a_real_recipe`）与 scope 表哈希校验；Windows：CI 编译 + 全量测试 + 电台安装冒烟（见 §四） |
| 10 | `docs/upstream-port.md` + 交付清单 | **完成** | 上游差异表已更新、新增两节移植记录；本文件即交付清单 |

## 二、①的分层与剩余差异（2026-12-13 第二轮补全）

从这一轮起，① 按**上游真实的两层结构**实现，并逐层与上游对账：

| 层 | 我们的落点 | 状态 |
|---|---|---|
| reviewed 层（两分支共用） | `metadata.rs` 的 `reviewed_effects()`：`normalize_reviewed_effects` 全量移植（branch 共识 `common_effects`、`observed()` 目视补条目、`UNKNOWN_SHOOTER`/`a6a3d11a`/`000525`/`global_heat`/tracker/deployment 的作用域与值修补） | **完成** |
| player 层（仅 LocalizationPlus） | `metadata.rs` 的 `player_effects()` + `sanitize_player_effects()`：`normalize_player_effects` 与 `sanitize_player_effects` 逐条移植（visual `targetKind`、威胁措辞、部署单位归一、地点去介词、微地点过滤、染料包 `dyeMarked`、抛弃载具、路障清场、名字缩短、去重） | **完成** |
| 值富化 | `enrich_effect()`：`extract_native_clothing` 原生衣着抽取、mobility 的 `on_foot→foot`/`parachuting→parachute` 别名与 `vehicleClassKey`/`modelKey`、`majorEvent.state→kind`、`removedItemKey`、`placeKey`/`placeLabelEn` | **完成** |
| 旧 `ui_annotation` 组合 | `schema_version < 2` 走 `recipe_effects()` 配方回退；`schema_version ≥ 2` 只做 heat→observer_scope 修补 | **完成** |

明确不移植的项：

| 项 | 现状 | 说明 |
|---|---|---|
| `STANDALONE_NATIVE_BRANCHES` 整表 | 等价 | 我们只保留 `standalone(reference)` 这一个判定，用于共识门（`branch_consensus_allowed`），不照搬上游的整表数据 |
| 配方覆盖 | 196 / 488 | 其余 292 条是上游被否或重复分支，按上游口径同样不生效 |
| 部署单位词汇 | 有意差异 | 我们对齐上游 `SUPPORT_UNITS` 词汇（空中单位／特警／战术单位／国安局／军方／坦克／路障／警犬／水上单位／海岸警卫队）；非支援单位（如「地面二组」「2-9-1」）不再进部署行，与上游 `sanitize_player_effects` 一致 |
| fact 阶段主体守卫 | 有意差异 | 上游各阶段都不做主体过滤；我们沿用 `apply_reviewed_effects` 的 subject-scope 守卫，丢弃 `subject_scope=shooter` 的 visual 事实。已在离线对照里登记为允许差异 |

## 三、⑦ 尚未做的一项

- 删除事实的淡出：当前行直接消失（其余过渡已实现：整卡淡入、新增行高亮 700 ms、高度 190 ms 平滑过渡）。
只影响观感平滑度，不影响「只有真正变化的片段才动」的核心行为。

## 四、验证证据

- 本机：`cargo test --lib` **398 passed / 0 failed**（含 `police_status::parity` 的 4 个用例）。
- 离线逐条对照（新增）：`scripts/upstream_effects_dump.py` 让**上游自己的 Python** 跑完 `police_metadata.project()`，把 2.2.5 与 LocalizationPlus 两个分支的 fixture 各导出一份 `tests/data/upstream_effects_*.json`（含 `allowed_differences`）；`src/police_status/parity.rs` 用我们的移植重放同一批文档，按 **effect 层**与 **fact 层**双向比对。当前两个分支两层都只剩 1 条已登记的允许差异（`subject_scope=shooter` 的 visual 被我们的主体守卫丢弃）。
- Windows CI（`build-windows.yml`，compile_only=false）：run `49092559035`（分支 `task/police-full-plan`，`f8193f4`）编译 + **402 lib + 10 bin** 测试 + `Verify settings round-trip` + `Verify radio resource installation` + `Stage download` + 打包全绿，日志 **0 warning**；发布 run `49092947298`（tag `v2.3.11`）success，资产 `HearClear-v2.3.11-windows-x64.zip` 31 034 290 B，公开更新源已同步（sha256 `7f095fb2647bb4b16e03f9ac72f1781ce018018fc397df8fc0874639ddcd9f40`）。
- 配方资产与上游一致性：`python3 tools/export_scope_recipes.py --source ../reference/Veyra-2.2.5/scripts/gamesub/python/gamesub/police_scope_recipes.py --semantics ../reference/Veyra-2.2.5/scripts/gamesub/python/gamesub/police_semantics.py --out assets/police_scope_recipes.json --check` 输出 `up to date`。
- 离线对照可复跑：`python3 scripts/upstream_effects_dump.py --upstream ../reference/Veyra-2.2.5/scripts/gamesub --out tests/data/upstream_effects_2_2_5.json --branch 2.2.5 --allow "audio_6306f0000_02074f84: visual/set"`（LP 同理换 `--upstream ../reference/Veyra-LocalizationPlus-main/scripts/gamesub --branch lp`），重跑后 `tests/data` 与仓库内文件逐字节一致。

## 五、改动文件清单

- 新增：`assets/police_scope_recipes.json`、`tools/export_scope_recipes.py`、`src/police_status/scope.rs`、`src/police_status/parity.rs`、`scripts/upstream_effects_dump.py`、`tests/data/upstream_effects_2_2_5.json`、`tests/data/upstream_effects_lp.json`、`docs/police-hud-requirements.md`、`docs/police-optimization-delivery.md`
- 修改：`src/police_status.rs`（`CardLine::revision`、生命周期/共同事实）、`src/police_status/metadata.rs`（配方回退）、`src/police_status/composer.rs`、`src/plugin/overlay.rs`（纯文字卡、片段高亮、事件提醒门限）、`docs/upstream-port.md`
- 未动：配置编号与默认值、`hearclear.json` 格式、既有测试基线

## 六、对照需求 §7～§9 的逐条自查（2026-12-13）

**已照做**

| 要求 | 实现 |
|---|---|
| 纯文字、无图标 / 通缉星 / 支援 chip / 徽章框 / 大面积描边 / 呼吸闪烁 | `CardBody` 只有 `Line`，卡面无描边绘制；标题连「· N 星」文字也不再拼（`stars` 只参与标题/边框颜色） |
| 不再给每条事实显示持续递增的秒数（§8.2） | 年龄列宽恒为 0，时间语义改由「早前位置 / 最后目击」等文字标记表达 |
| 字段读成句子而不是碎片（§7.2） | 外貌按事实顺序合成一句（如「健壮，白人男性，短发，金色」，连续重复去重）；位置与载具拆成「事发地：…」「驾驶蓝色轿车」两行 |
| 背景 RGB 18,18,20、不透明度 55% | `draw_card_dim` 里 `surface.fill([0,0,w,bottom],[18,18,20,alpha])`，alpha 取用户颜色的 140/255 |
| 标题下分隔线 1px | `surface.fill([padding,y,right,y+1],[112,104,94,alpha/2])` |
| 圆角 4px（1080p，随字号等比） | `rounded_fill()`：中间整段填充 + 四角逐行按圆弧内缩，角上留空即透明 |
| 高度随内容自适应、无自动翻页 | `Card::sections` → `CardLayout::pages`，放不下折叠「还有 N 条」，不再定时翻页 |
| 无新信息时不自动展开/收缩 | 高度只在内容变化时过渡，`CARD_GROW = 190ms` |
| 首次出现整卡淡入、新增淡入、修改高亮 600～800ms、重复不播动画 | `card_since` 淡入 + `CardLine::revision` + `CARD_HIGHLIGHT = 700ms` |
| 高度变化 150～220ms | `CardLayout` 高度 smoothstep 插值 190ms |
| 亮度分档：刚更新 100%、正常 90~100%、历史 75~85% | `row_fade()`：3s 内 255，3→120s 降到 200（78%） |
| 重大事件 3~6s、重复不重弹、不清主卡 | `police_alert` 门限 `age < 6`，独立窗口 |
| 内边距 12 / 区域间距 8 / 行间距 4（1080p） | `CardLayout::measure` 按正文字号等比：`font*4/5`、`font*8/15`、`font*4/15` |
| 正文 #EEEEEE / 次要 #B0B4BB / 标题按状态 / 部署 #9BBBD0 | `draw_card_dim` 的兜底色（用户改色仍优先） |

**§6 组合规则逐条落实（v2.3.9 按需求原文复核后补齐）**

| 需求条款 | 原文示例 | 现状实现 | 测试 |
|---|---|---|---|
| §6.2 目视丢失 + 搜寻中 | 失去目视 · 正在搜寻 | 标题文案改为「失去目视 · 正在搜寻」/「正在搜寻 · 此前失去目视」 | `every_lost_context_prefix_reads_as_lost`、`old_loss_is_marked_and_tentative_search_stays_separate` |
| §6.2 颜色 + 车辆 | 黑色轿车 | 载具词按「颜色+型号」直接拼接（`MODE_WORDS` 兜底避免「乘车黑色轿车」） | `displays_distinct_suspects_...` |
| §6.2 / §6.4 当前驾驶 | 驾驶黑色轿车 | 载具与位置同一报告 → 行内「驾驶X」；跨报告 → 独立行「最后已知载具：X」 | `keeps_sightings_together_and_police_locations_separate`、`composer_follows_the_requirement_six_composition_rules` |
| §6.2 已知位置 | 最后已知位置：市中心 | 位置前缀统一「最后已知位置：」「事发地：」「疑似地点：」，不再用「·」分隔 | `the_card_reads_in_the_order_the_upstream_overlay_draws_it` |
| §6.2 男性 + 高个子 + 短发 | 高个子男性，短发 | `appearance_phrase`：体貌词与性别词先连成名词短语，其余特征用逗号 | `composer_follows_the_requirement_six_composition_rules` |
| §6.2 上衣 + 黑色 + 夹克 | 黑色夹克 | `clothing_phrase` 丢掉「上装/下装/头饰/连身装」段名后直接拼接 | 同上 |
| §6.2 武器 + 可能 / 确认 | 疑似持械 / 确认持械 | `field_text` 的 threat 分支：`certainty=="confirmed"`→「确认持械」，否则「疑似持械」，重武器→「重武器」 | `police_status::tests` 威胁相关 |
| §6.2 空中单位 + 特警 | 空中支援、特警在途 | `support_phrase` 去掉「 · 」后按「、」串成一句 | `displays_distinct_suspects_...` |
| §6.1 区域划分 | 标题/现场/嫌疑人/警方行动/重大事件 | `sections()`：Scene = Event/Location/Mobility；Deployments = PoliceLocation/Support/**Tracker**（v2.3.9 修：tracker 从现场移到警方行动）；Subject/Unassigned = 外貌/衣着/威胁 | `composer_follows_...` |
| §6.3 单人不出「嫌疑人 A」 | — | `subject_count > 1` 才出姓名行 | `composer_follows_...` |
| §6.3 归属不明 | 未归属特征 | 无主体的外貌/衣着/威胁写「未归属：…」 | `composer_follows_...` |
| §6.4 不虚构关联 | 位置/载具跨时间不合并 | 两条事实时间不同就拆两行，且「最后已知载具：」而非「驾驶」 | `keeps_sightings_together_...` |
| §6.5 片段独立刷新 | 只更新裤子不重高亮上衣 | `CardSpan` + `CardLine::revision()`（见 ⑦） | `a_line_revision_ignores_the_clock_and_tracks_the_text` |

**本轮（v2.3.9）补齐的三项**

| 要求 | 实现 | 位置 |
|---|---|---|
| 标题颜色随警情状态变化（含明确危险 #EF7777） | 标题取白 / 琥珀（失去目视）/ `#EF7777`（卡面存在「确认持械」或「重武器」）三种；分隔线跟随标题色 | `overlay.rs::draw_card_dim` 的 `title_ink` |
| 未确认信息 #BFC4CC | `CardField.muted`（= `evidenceCertainty == "possible"`）逐字段标记；`CardSpan.muted` 传到渲染端，外貌/衣着/威胁的未确认片段单独上 `#BFC4CC` | `police_status.rs`（`CardField`/`CardSpan`）、`composer.rs`（`join_spans`）、`overlay.rs`（`CardRun.muted`） |
| 删除事实淡出 | 记录上一帧每行的（指纹、文字、纵坐标），消失的行在原位按 220ms 线性淡出；同时补上「新增事实 150ms 淡入」「整卡首次出现 150ms 淡入」 | `overlay.rs`（`last_rows`/`ghost_rows`/`CARD_EXIT_FADE`/`CARD_APPEAR`/`CARD_FADE_IN`） |

**已知偏差（用户已确认可接受）**

| 要求 | 现状 | 说明 |
|---|---|---|
| 双人并列两列（§7.4） | 双人按行上下排 | 用户明确同意上下排即可；`CardSection` 目前是单列行模型，两列要改布局层 |
| 边框着色 | 卡面无描边绘制 | 上游的通缉描边色在本项目没有对应物，语义改由标题色 + 分隔线色承担 |

## 五、v2.3.10 增补（§04 / §05）

| # | 项 | 状态 | 落点与证据 |
|---|---|---|---|
| 3 | 生命周期「去时间重置」 | **补强** | 上一版只有 `Incident` 三态；本次修掉真正的重置源：支援行续期不再吃 24 小时窗口里的历史警频，改由「仍在播放的那条实例」推导（`plugin/mod.rs`、`radio.rs::note_active_police`、`police_status.rs::note_active_broadcasts` + `SPEECH_ONSET_SLACK`/`SUPPORT_HARD_CAP`） |
| 5 | 事实寿命与四个时钟 | **新增基础** | `KnownField` 拆 `first_seen_at` / `last_reported_at` / `last_changed_at` / `revision`；新增 `src/police_status/lifecycle.rs`（字段级 `Rule` 表 + `Freshness` + `format_age`，11 条单测）。已接进 `Intelligence::card` 的条目过滤（`lifecycle::view().visible()`），并有卡面级回归测试 |
| 9 | 离线对照 + Windows 验证 | **更新** | lib 测试 376 → **393** 全绿；`cargo check --all-targets` 0 warning；`cargo fmt --check` 通过（本轮 CI 见上游对照 §2026-12-13 v2.3.10） |

## 六、v2.3.12：方案 §06/§07 渲染层与可覆盖寿命表

| 需求条款 | 原文要求 | 实现 | 测试 |
|---|---|---|---|
| §06.2 卡宽 | 默认 320，可配 260–420，同一设置下固定 | `settings.rs` 新增 `police_card_width`（`DEFAULT_POLICE_CARD_WIDTH=320`、区间 260–420、越界 `validate()` 报错）；`hud_layout.rs` 的 PoliceStatus 默认矩形与 `place()` 都用它按 `height/1080` 缩放 | `settings::the_police_card_width_defaults_to_320_and_stays_inside_its_range`、`hud_layout::the_police_card_is_320_wide_at_1080p_and_follows_the_setting` |
| §06.2 宽度不受字号影响 | 字号放大只重排、不改卡宽 | PoliceStatus 分支去掉 `font_size*8` 的下限，改由设置值决定 | 同上（测试里用默认字体仍是 320） |
| §06.2 右侧时间保留 | 约 60–76 px，变化不引起正文重排 | `CardLayout::measure` 恢复年龄列：`minimum.max(age_size*5)` 封顶 `content_width/3`，仅当有行带时间时非 0 | Windows 端渲染；`CardText::measure` 既有分列测试 |
| §06.1 A 标题时间 | 标题右侧「最后有效通报时间」 | `heading` 传 `card.heading_age` | 同上 |
| §07.2 哪些行显示时间 | 位置 / 支援 / 追踪；静态人物与衣着不显示 | `CardSection.shows_time`（composer 里 `Scene`/`Deployments` 为真），行级取 `line.age` | `composer` 既有用例 |
| §06.2 高度上限 | 内容自适应，最高 420 | PoliceStatus 默认矩形 `card_height = 420 * height / 1080` 处夹取（v2.3.13） | `hud_layout::the_police_card_never_grows_past_420_at_1080p` |
| §07.3 时间桶 | 刚刚 / 每 5s / 每 10s / 每 20s / 整分 / 整时 | `lifecycle::format_age` 重写，`overlay::age_label` 委托它 | `lifecycle` 时间桶边界断言 |
| §05 可覆盖寿命表 | 内置默认表 + 可选 `police_lifecycle.json`，校验 `fresh ≤ stale ≤ hide`，坏配置告警回退 | `lifecycle::set_overrides/load`（`Mutex<Vec<Override>>`，`rule()` 先查覆盖）；`settings.police_lifecycle` 文件名；`plugin/mod.rs` 启动装载 | `a_lifecycle_override_replaces_only_the_entry_it_names`、`malformed_override_entries_are_skipped_one_by_one` |

发布：v2.3.12（run `49094069093`，406 lib + 10 bin，0 warning，资产 31 047 178 B，sha256 `bbd4d68a…89b2`）、v2.3.13（run `49095125769`，407 + 10，0 warning，资产 31 047 375 B，sha256 `fd4f824b…117e`），公开更新源已连续同步。

已知偏差：设置界面暂未给这两个键做控件，只支持 JSON（`docs/settings.md` 已写格式与示例）；`police_idle_seconds` 仍保留为旧键（不再控制清除，只作兼容读入）。

## v2.4.0 · 事实层 P0（D02 / D03 / D08 / D10）

| 项 | 目标 | 落点 | 测试 |
| --- | --- | --- | --- |
| D02 | 方向/路线独立事实键，方向不要求 place | `src/police_status/keys.rs`（`location_slot`/`place_of`/`direction_of`/`has_renderable_payload`）、`police_status.rs::split_location`、`field_text` 的「通报方向：…」分支 | `a_travel_direction_leaves_the_card_when_its_window_closes`、`a_direction_still_shows_beside_a_place_whose_lead_was_dropped` |
| D03 | 移动描述只过期动作组件 | `lifecycle::component_rule`、`police_status.rs::component_slice`、`mobility` 字段规则去掉动作 fading | `an_instant_movement_note_disappears_but_a_vehicle_description_does_not`、`a_movement_note_expires_before_the_vehicle_it_belongs_to` |
| D08 | 语义 revision 与显示状态分离 | `KnownField::renewed`（`semantic_values` 比较）、`Card::same_facts`（比 `muted`/`stale`） | `restating_the_same_thing_moves_the_report_clock_but_not_the_change_clock` |
| D10 | `evidence_source` 与 `values.source` 分离 | `metadata.rs` 的限定词改名 `evidenceSource` + 缺 source 回退 | `a_reported_source_does_not_overwrite_who_saw_it`、`a_missing_raw_source_falls_back_to_the_evidence_source` |
| UI 决策 | 取消手动详情键：全部事实进排版，超高显示到可用高度，底部「还有 N 条」只计数 | 方案 `docs/police-card-v2-requirements.md` §9.3 重写；渲染沿用 v2.3.13 的 420 高度上限 | `hud_layout::the_police_card_never_grows_past_420_at_1080p` |

验证：`cargo test --lib` 407 passed / 0 failed；`cargo check --all-targets` 0 warning；`cargo fmt` 通过；上游离线对照零非白名单差异。

## v2.4.1 · 寿命规则与结束边界（D11 / D12）

| 项 | 目标 | 落点 | 测试 |
| --- | --- | --- | --- |
| D11 规则表 | 默认档位对齐方案 §4.2；`NEVER` 不再永远 Fresh | `lifecycle::rule`（wantedPhase/visual/search/heat）、`deployment_rule` 11 档、`location_rule` 走 `keys::location_slot` | `the_default_rules_follow_the_published_table`、`identity_facts_never_expire` |
| D11 覆盖优先级 | 细选择器 > 通用；重复固定首值；`historical` 独立解析与校验 | `lifecycle::set_overrides`（去重告警）、`rule`（`max_by_key(detail.is_some())`）、`checked_rule`（`historical` + `fresh≤stale≤historical≤hide`） | `a_target_only_override_does_not_shadow_a_narrower_one`、`historical_is_parsed_on_its_own_and_must_follow_stale`、`a_duplicate_override_keeps_the_first_one` |
| D12 结束边界 | 结束音先写 `Ended` 快照再重放 | `Status::end_pursuit`（terminal/incident/updated/incident_start + 重放 `onset > stamp`） | `a_wasted_stinger_drops_the_old_pursuit_and_keeps_a_later_one` |
| D12 无事实播报 | 删除「收到警频通报」回退 | `Intelligence::last_activity` 字段与其写入点删除、`build_card` 去掉 `or_else` | `generic_audio_does_not_extend_pursuit_or_clear_a_completed_card` |

## v2.5.0 · 结构化组合与显示模型（D01 / D04 / D05 / D06 / D09 / D14）

| 项 | 目标 | 落点 | 测试 |
| --- | --- | --- | --- |
| D01 载具前缀 | 不靠时间比较反解「驾驶/最后已知」 | `composer::scene_lines`（`stale`/`muted`/`MODE_WORDS` 判定前缀） | `keeps_sightings_together_and_police_locations_separate` |
| D01 位置分角色 | 每个角色保留各自最新一条 | `CardField.slot`（`key.detail`）+ `scene_lines` 的 `best` 槽位表 | `case_b_a_bare_direction_leaves_before_the_place_and_the_vehicle` |
| D05 标题时间 | 取最后一条有效通报 | `Intelligence::card`（`self.updated` → `heading_age`），删 `SearchHeading.observed_at` | `an_aged_fact_is_marked_stale_while_a_fresh_one_is_not` 等 |
| D09 目视 | 不再隐藏全部 Location | `card()` 删除 `direct_visual && kind == Location` 分支 | `a_direct_visual_no_longer_hides_the_known_place_and_an_on_scene_unit_stays` |
| D06 支援 | 按单位/阶段分行，时间各自独立 | `composer::deployment_lines` | `only_the_deployment_section_is_drawn_as_chips` |
| D14 显示模型 | 稳定片段 ID、不形成第二套事实 | 新增 `src/police_status/display_model.rs`（`DisplayCard/Block/Line/Span` + `build(&Card)`） | `span_ids_ignore_the_time_bucket`、`spans_always_cover_the_whole_line` |

## v2.6.0 · 颜色通道与时间列（D07 / D13 / D16 / D18）

| 项 | 目标 | 落点 | 测试 |
| --- | --- | --- | --- |
| D07 | sRGB 与 BGRA 只在一个边界转换 | `settings::police_palette_rgb_to_bgra`、`InkStyle::police_ink`；`overlay::draw_card_dim` 全部色值改走它 | `the_palette_turns_srgb_into_bgra_at_one_boundary` |
| D13 | 时间列右对齐、多行只首行带时间 | `overlay::CardText::draw`（`RIGHT | SINGLE`） | Windows CI 编译 + 既有布局测试 |
| D16 | 不设配置键，全显示到可用高度，剩余计数 | `overlay::draw_card_dim` 的页脚「还有 N 条」 | — |
| D18 | 历史情报只轻微变淡（下限 200） | `overlay::row_fade` | `an_older_broadcast_row_is_dimmed_but_keeps_its_colours` |

## v2.7.0 · 警频解耦与共识歧义（D17 / D19）

| 项 | 目标 | 落点 | 测试 |
| --- | --- | --- | --- |
| D17 | 字幕/播报不再给事实续期，清死链路 | 删除 `Status.support_until`、`support_hold_key`、`support_line_open`、`closed_support_fields`、`Status::note_active_broadcasts`、`ActiveSpeech`、`radio::note_active_police`、`plugin` 每帧回灌；`Intelligence::card(now, idle_timeout, hold)` 三参 | `an_active_broadcast_no_longer_extends_any_fact` |
| D19 | 候选合并取字段最多者，并列不猜 | `common_facts`（`best`/`tied` 打分） | `two_half_matching_vehicles_are_not_guessed`、`the_single_matching_candidate_still_merges` |

## 五批发布的 Windows CI 与资产证据

| 版本 | CI run | 发布 run | 资产大小 (B) | sha256 |
| --- | --- | --- | --- | --- |
| v2.4.0 | 49123475894 | 49124052145 | 31 052 240 | `ec0b557f301d2591400a2e8def289c7ca8eea04b5de3ce3e9b3adf7352ecd1df` |
| v2.4.1 | 49124642879 | 49125190125 | — | — |
| v2.5.0 | 49126076689 | 49126719883 | 31 061 259 | `f88ed8622497125524627881376d01de9dc7971936f3397af68957ebf1c0092a` |
| v2.6.0 | 49127390542 | 49127961022 | 31 060 745 | `04f415e60a6033c07c59cf7a936e5c21a57361cfcdb56160658e375be3a227e1` |
| v2.7.0 | 49128853034 | 49129470452 | 31 059 315 | `91aaadb84fffc4c9782817dfcfb96772c228cf7b7ddcf66ccd85c74dfa0b9aa4` |
| v2.8.0 | 49130150096 | 49130579247 | 31 063 330 | `9138e72be198f8a635f565ec2ea38ddc0ee3629f11620255dc344e75ed65777c` |
| v2.10.0 | 49142722527 | 49143290086 | 31 074 529 | `52087801f72ad2f1ba1d8370557f59421f0ba4149f325625e13ee62b3c2582cb` |
| v2.11.0 | 49145373830 | 49146046412 | 31 069 348 | `4e6982af49cbcbb7eef0da4a19342b380d5e6d42f2ee7ad6ef697e92fd905650` |

## v2.8.0 · 片段语义身份（D14）

| 项 | 目标 | 落点 | 测试 |
| --- | --- | --- | --- |
| D14 | 片段 ID 取语义而非纯文字，跨时间桶稳定 | `CardLine.key`（`composer::sections` 按区段/主体/序号赋值）、`CardLine::revision` 先吃 key | `two_lines_with_the_same_text_keep_separate_identities` |

## v2.9.0 · 方案 V3 批次 1（D03 / D04 / D05 / D07 / D08 / D09 / D18）

| 项 | 目标 | 落点 | 测试 |
| --- | --- | --- | --- |
| D03 | 组件时钟写入与读取对称，别名键回退 | `keys::component_clock` / `component_present` / `component_value_keys`；`apply_fact` 按组件写 `<component>UpdatedAt`；`mobility_clock` 取「仍在显示的最旧组件」 | `an_instant_action_leaves_the_car_alone` |
| D04 | 地点附带方向拆成两条投影，共享同一次播报 | `split_location`（`reportOccurrence`）、`card()` 的方向合并 | `a_direction_expires_on_its_own_clock`、`a_place_reconfirmation_does_not_revive_the_direction` |
| D05 | 组件规则与事实规则走同一张覆盖表 | `lifecycle::override_rule`（`component`/`state`/`stage` 选择器 + 特异度排序）、`component_rule` 先查覆盖表、`component_slice` 不再让事实级 hide 抢先 | `a_component_override_beats_the_target_wide_rule`、`a_stage_selector_only_matches_its_own_stage`、`a_broken_selector_skips_only_its_own_entry` |
| D07 | 结束摘要进检查点，重放不洗掉结束语 | `Status::end_pursuit` 写 `checkpoint`/`checkpoint_at` 并重放 | `the_end_of_a_pursuit_keeps_its_summary` |
| D08 | 播报实例与证据来源分开 | `KnownField.source` 只存音频实例 ID，证据来源留在 `values["source"]` | `a_reconfirmation_without_a_change_keeps_the_revision` |
| D09 | 位置按主体取最新，载具按主体各留一条 | `card()` 的 `newest_by_subject`、`composer::scene_lines` 的主体分桶 | `a_reconfirmation_without_a_change_keeps_the_revision` |
| D18 | 全部事实类别走结构化有效性 | `keys::has_renderable_payload` 覆盖衣着/外貌/威胁/追踪/嫌疑人/部署/重大事件/通缉阶段/目视/搜寻；`merge_common_fact` 改用同一判定 | 本机 425 lib 全绿 |

批次 1 不改卡面长相；显示层的结构化改造在批次 2（D01 / D02 / D06 / D17）。

## v2.10.0 · 方案 V3 批次 2–4（显示模型、渲染层、片段动画）

| 项 | 目标 | 落点 | 测试 |
| --- | --- | --- | --- |
| D01 | 组合器不再从 `CardField.value` 反解语义 | `composer::heading` / `compose(&[FactView])`；`Intelligence::display_card` 只产出 `DisplayCard` | 八组数据快照 |
| D02 | 位置按主体与槽位各自取最新 | `fact_view` 槽位化 + `composer` 主体分桶 | `a_place_reconfirmation_does_not_revive_the_direction` |
| D06 | 标题取最后有效通报并区分「正在 / 上次通报」 | `composer::heading` + `Heading::last_report_at` | 状态历史化快照 |
| D17 | 行级时间只给位置 / 警力 / 追踪 | `composer::line_of` 的 `time` 参数 + `overlay::CardLayout` 时间列 | 行级时间槽快照 |
| D10 | 语义色而非关键字染红 | `display_model::tone_rgb` + `settings::police_ink`（唯一 RGB→BGRA 边界） | `police_palette_bytes_are_bgra` |
| D11 | 多色换行保色、不截断、标点不落行首 | `overlay::CardText::measure_spans`（逐字贪心 + `is_closing_punctuation`） | `an_oversized_report_carries_its_full_text_to_additional_rows` |
| D16 | 超高时全部事实可见 | 按优先级排到 420 上限，剩余折叠成「还有 N 条」；按操作者要求不设详情键/翻页 | 卡片高度与页数测试 |
| D19 | 透明度契约 + 不做二次衰减 | `settings::scale_opacity`（调色板分支也乘 `opacity`）；渲染端不再 `row_fade` 压暗，历史用语气色 | `police_ink_honours_the_global_opacity` |
| D12 | 片段稳定 ID | `display_model` 的 `id`（块+行+片段序号）+ `semantic_revision` 指纹 | `content_signature` 忽略时间桶 |
| D13 | 片段级动画 | `overlay` 的 `motion`/`row_revision`：新增淡入、语义变更高亮、删除原位淡出 | 见 §09 动画测试 |
| D14 | 双主体并列与未归属 | `CardLayout` 的两列人物分支（窄屏回落单列）；`BlockKind::Unassigned` 单块 | 两人卡快照 |
| D15 | 未归属统一标题、威胁单独归属 | `composer::unassigned_block` / `threat_block` | 目击者报告持械快照 |

D16 与需求原文的差异：操作者明确「配置键不需要了，全显示就可以了，如果高度不够显示到有的位置就可以了」，
因此不提供手动详情键与分页，只保留底部纯文字计数。

## v2.12.0 · 方案 V4 批次 1（E01 / E02 / E17：时间刷新与重绘状态机）

| 项 | 目标 | 落点 | 测试 |
| --- | --- | --- | --- |
| E01 | 内容变化、可见输出、时间显示、布局四类分开判定；时间桶变化不能被当成新情报 | `DisplayCard::semantic_signature` / `visible_signature` / `temporal_signature` / `layout_signature` / `diff`；`render_policy::RedrawReasons`；`compose()` 填 `next_temporal_change_at`；`DisplayCard::built_at` + `seconds_until_temporal_change` 供渲染端兜底 | `the_card_says_when_its_text_will_change_next`、`the_next_change_moves_on_with_the_clock`、`an_aging_fact_does_not_replay_the_highlight` |
| E02 | 绘制被跳过/失败时不能当成"内容被删" | `RenderOutcome{Skipped,Presented,Hidden,Failed}` + `render_policy::snapshot_action`；只有 `Presented` 提交快照 | `a_skipped_frame_keeps_the_previous_snapshot`、`a_failed_frame_keeps_the_previous_snapshot`、`the_same_card_drawn_ten_times_leaves_no_ghost_behind` |
| E17 | 内容指纹不混入过期状态；人物行与普通行同口径 | 四个签名拆分；`row_revision` 改用「事实引用 + 语义修订号」；`row_identity` 用事实身份 | `a_row_that_is_still_there_is_not_removed`、`inserting_a_row_in_front_does_not_remove_the_rows_behind_it` |

配套的生命周期支持：`lifecycle::next_bucket_change`（沿用 `format_age` 的分桶边界）、
`lifecycle::next_change_from_rule`、`lifecycle::next_lifecycle_change`，
分别由 `the_next_bucket_lands_on_the_bucket_edge`、`a_bucket_change_is_never_in_the_past`、
`the_next_lifecycle_change_is_the_next_threshold` 覆盖。

## v2.13.0 · 方案 V4 批次 2（E14 / E04 / E18 / E19：过期语义、单一状态投影与结构化入库）

| 项 | 目标 | 落点 | 测试 |
| --- | --- | --- | --- |
| E14 | 标题历史化不再读固定阈值，改跟事实自己的生命周期 | `composer::heading` 只读 `PhaseSignal.freshness`；旧 `search_heading` 退为测试对照 | `a_sighting_turns_into_a_last_report_once_it_is_stale`、`losing_the_sighting_while_the_search_runs_changes_the_title` |
| E04 | 目视来源分流；单观察者的 lost 不算全局跟丢；heat 不无条件早退；possible/future/historical 不改标题 | `ReportSource` / `PhaseSignal` / `StatusContext` / `Intelligence::status_context()`；标题七段判定 | `a_single_watchers_loss_does_not_become_a_global_loss`、`an_expired_heat_does_not_cover_a_newer_sighting`、`a_witness_report_stays_a_report_beside_a_chase` |
| E18 | 确定度、时间范围、来源三个维度不再互相覆盖 | `fact_view::CertaintyProfile`；`fact_views` 顺序改为 显示类型 → 组件切片 → 结构化有效性 → 生命周期 → 中文投影 | `a_historical_possible_report_keeps_both_qualities`、`the_default_rules_follow_the_published_table` |
| E19 | 只报结构化字段的事实不消失；不画空行 | `composer::fact_text` 结构化兜底 + `composer::try_line` | `a_fact_with_only_structured_fields_still_renders_and_never_says_nothing` |

生命周期表按方案 §05.3 校正：`location.destination` = fading 15/45/45（D-01）、
`appearance` = known_after 5（D-02）、`mobility` 徒步与乘车同为 aged 30/60（D-04）。

## v2.14.0 · 方案 V4 批次 3（E03 / E05 / E06 / E07 / E08 / E15：语气分级、人数摘要与主体归属）

| 项 | 目标 | 落点 | 测试 |
| --- | --- | --- | --- |
| E03 | 历史口吻不再只看时态 | `composer::dimmed`（`is_historical() \|\| freshness.dimmed()`）接管 `tone_for` / `vehicle_prefix` / 方向行 / 衣着行 | `a_stale_vehicle_becomes_a_last_known_vehicle`、`a_stale_direction_becomes_a_last_report`、`stale_clothing_is_replaced_by_one_line` |
| E05 | suspects 的人数、身份、分散进卡 | `composer::suspects_text` + `people_block` 先出摘要再出人 | `the_group_summary_precedes_the_people`、`a_group_summary_alone_still_renders`、`a_split_group_turns_into_history_after_a_minute` |
| E06 | 多主体时现场行写清是谁 | `scene_lines_fact` 统计非空 `subject_id`，多主体时加「嫌犯 A：」 | `two_subjects_get_their_name_on_each_scene_line`、`a_single_subject_does_not_repeat_its_name_on_the_scene` |
| E07 / E08 | 威胁文字与颜色按来源分级 | `composer::threat_view`（未发现武器 / 目击者报告持械 / 疑似持械 / 确认持械 / 通报持械）+ `composer::event_tone` | `a_witness_weapon_report_is_written_as_a_witness_report`、`a_police_confirmed_weapon_report_keeps_the_red`、`an_event_is_coloured_by_what_happened` |
| E15 | 修正认可了错误结果的快照，并把回归迁到 DisplayCard 链路 | `snapshot_four` / `snapshot_five` 期望修正 + 12 条 DisplayCard 断言 | `snapshot_four_a_witness_reports_a_weapon`、`snapshot_five_two_people` |

D-05：全仓称谓统一为「嫌犯」（旧「嫌疑人 A / N 人」）。

## v2.15.0 · 方案 V4 批次 4–5（E09–E13 / E16：事实身份、片段动画、整条裁剪 + 回归交付）

| 项 | 目标 | 落点 | 测试 |
| --- | --- | --- | --- |
| E09 | 衣着/载具按结构化连写，不再「 · 」机械拼接 | `composer::vehicle_fact_text` / `person_text` | `snapshot_five_two_people`、`snapshot_two_the_vehicle_and_the_direction` |
| E10 | 方向与载具在同主体、同一轮、都新鲜时合并 | `composer::scene_lines_fact` | `snapshot_two_the_vehicle_and_the_direction` |
| E11 | 人物身份由事实层给，每人一段 | `composer::people_block`（`FactView.subject.label`） | `two_unnamed_people_still_get_their_own_names`、`a_two_person_grid_does_not_write_the_name_twice` |
| E12 | 每条事实、每个组件有自己的时钟与稳定片段 ID | `FactView.components`（`component_visible` / `component_dimmed`）、片段 ID = 事实 + 槽位 + 序号 | `an_expired_movement_action_stops_but_the_model_stays`、`a_fragment_id_survives_another_fact_being_added` |
| E13 | 动画落到片段级 | `overlay::fragment_key` / `fragment_ink` / `CardRun.motion` | Windows CI 覆盖的渲染端测试 |
| E16 | 超高时整条裁剪、跨区域按优先级取舍、计数按情报条数 | `render_policy::select_visible_lines` / `remaining_count`；`overlay::CardLayout::visible` | `a_line_is_kept_whole`、`the_remaining_count_counts_facts_not_visual_rows`、`a_more_important_fact_from_a_later_area_takes_the_place_of_a_less_important_one` |

批次 5（集成回归与七项交付）见 `docs/police-card-v4-delivery.md` §批次 5；
本机 `cargo test --locked --lib` 487 passed、`cargo check --all-targets` 0 warning、
`cargo fmt --check` 通过；Windows 编译与 lib/bin 测试由 CI 的 `build-windows.yml` 证明。
