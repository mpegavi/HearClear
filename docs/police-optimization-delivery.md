# 警情算法与 HUD 专项优化 · 交付清单

需求出处：`docs/police-hud-requirements.md`（2026-12-13 存档，十项）。本文按需求 §12 的交付清单逐项对账，标出证据位置与仍未完成的部分，供验收与后续排期。

## 一、十项总账

| # | 需求 | 状态 | 落点与证据 |
|---|---|---|---|
| 1 | 语义作用域规则 + 配方移植（含差异清单、回归测试） | **完成（主体）**；差异清单见 §二 | `tools/export_scope_recipes.py`、`assets/police_scope_recipes.json`（196 条配方 / 2 个 archive 分支 / 10 组恢复参数）、`src/police_status/scope.rs`（7 个测试）、`metadata.rs` 的 `reviewed_facts` 回退链；差异表在 `docs/upstream-port.md` §剩余差异 |
| 2 | 字段级共同事实抽取 | **完成** | 仅对 `mobility` + `location` 做字段级交集；`police_status.rs` 的 `common_facts()` (:949) / `merge_common_fact()` (:903)（要求 target/operation/subjectId/timeScope/evidenceCertainty/evidenceSource/subjectScope/observerScope 一致，破坏性 operation 不部分匹配，多解放弃） |
| 3 | 生命周期 Idle / Active / Ended，去时间重置 | **完成** | `Incident::{Idle, Active, Ended}` (:1168-1172)，`Ended` 由 `Report::standdown("追捕已结束")` 给出结束摘要；保留 `REPORT_LIMIT = 128` (:30)、`FACT_HISTORY = 90` (:29)、checkpoint、`pursuit_boundary`；测试 `new_pursuit_reports_extend_the_card_until_inactivity_or_standdown`、`a_native_suspect_down_call_ends_the_pursuit` |
| 4 | 支援 / 搜寻状态常驻 | **完成** | 部署行按 unit 常驻至被替换，`search` 状态常驻到 `standdown`；测试 `a_card_with_only_a_deployment_row_stays_on_screen_and_keeps_its_clock` |
| 5 | `composer.rs` 结构化组合层 | **完成** | `src/police_status/composer.rs`：`sections(card) -> Vec<CardSection>` 按标题 / 位置·载具 / 外貌·衣着 / 威胁·疑点 / 部署五个区组装，只吃已解析的字段，不碰原始 metadata |
| 6 | 纯文字紧凑卡（去图标/星星/翻页/呼吸） | **完成** | `overlay.rs` `CardLayout`（宽度由 HUD 版面决定、默认 300；内边距随字号、标题 18 / 正文 15 / 辅 12、行距 4、区间距 8、无外框无图标、无 chip 小方块）；`Card.stars/lost` 不再驱动描边呼吸，只保留颜色分级 |
| 7 | 片段级变化检测与渲染优化 | **完成**（删除淡出未做，见 §三） | `CardLine::revision()`（FNV-1a，年龄不参与）+ `CaptionWindow.line_since` + `CARD_HIGHLIGHT = 700ms` 亮度 +60 回落；测试 `a_line_revision_ignores_the_clock_and_tracks_the_text` |
| 8 | 重大事件提醒 | **完成** | `police_alert` 独立窗口，纯文字、事发后 3～6 s（门限 `age < 6`）单独显示，同一句重复不重弹，不遮挡/不清空主卡 |
| 9 | 离线对照 + Windows 验证 | **完成** | 离线：376 个 lib 测试全绿，含配方词表白名单交叉校验（`every_ported_recipe_is_inside_the_supported_vocabulary`、`every_branch_points_at_a_real_recipe`）与 scope 表哈希校验；Windows：CI 编译 + 全量测试 + 电台安装冒烟（见 §四） |
| 10 | `docs/upstream-port.md` + 交付清单 | **完成** | 上游差异表已更新、新增两节移植记录；本文件即交付清单 |

## 二、①的剩余差异（明确不移植的项与理由）

| 项 | 现状 | 说明 |
|---|---|---|
| `normalize_player_effects` | 部分 | 目视补条目已在本项目实现；`sanitize_player_effects` 的逐条边界未逐句对照 |
| `normalize_reviewed_effects` | 部分 | inline + 配方两条路都在；`police_semantics.py` 中 `VERIFIED` 白名单之外的降级分支未逐条核对 |
| `STANDALONE_NATIVE_BRANCHES` | 未移植 | 上游把某些整段独立成句、不绑 UI 的分支单列；本项目作曲器不需要该层 |
| 配方覆盖 | 196 / 488 | 其余 292 条是上游被否或重复分支，按上游口径同样不生效 |
| 旧 `ui_annotation` 组合 | 部分 | `schema_version < 2` 走配方回退已覆盖；`schema_version` 缺失且 `issues` 非空的组合未覆盖 |

## 三、⑦ 尚未做的一项

- 删除事实的淡出：当前行直接消失（其余过渡已实现：整卡淡入、新增行高亮 700 ms、高度 190 ms 平滑过渡）。
只影响观感平滑度，不影响「只有真正变化的片段才动」的核心行为。

## 四、验证证据

- 本机：`cargo test --lib` **376 passed / 0 failed**。
- Windows CI（`build-windows.yml`，compile_only=false）：编译 + 376 lib + 10 bin 测试 + `Verify settings round-trip` + `Verify radio resource installation` + 打包全绿，日志 **0 warning**。
- 配方资产与上游一致性：`python3 tools/export_scope_recipes.py --check` 无差异（资产由上游 `police_scope_recipes.py` 直接导出，含 `sha256` 校验钩子）。

## 五、改动文件清单

- 新增：`assets/police_scope_recipes.json`、`tools/export_scope_recipes.py`、`src/police_status/scope.rs`、`docs/police-hud-requirements.md`、`docs/police-optimization-delivery.md`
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
