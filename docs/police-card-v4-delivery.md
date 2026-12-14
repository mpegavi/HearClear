# 方案 V4 交付对照表

> 需求原文：`docs/police-card-v4-requirements.md`（V4.0）
> 批次划分：批次 1 = E01/E02/E17；批次 2 = E14/E04/E18/E19；批次 3 = E03/E05/E06/E07/E08/E15；
> 批次 4 = E09–E13/E16；批次 5 = 回归、Windows 编译实测、清理与交付。
> 每批一次独立提交，可单独回滚。

## 批次 1 · v2.12.0 · 时间刷新与重绘状态机（E01 / E02 / E17）

| 项 | 问题 | 落点 | 测试 |
| --- | --- | --- | --- |
| E01 | dirty 只看 `same_facts`，时间桶不在内容指纹里；`next_temporal_change_at` 恒为 None 且无人读 | `DisplayCard` 拆成语义/可见/时间/布局四个签名 + `diff()`；`render_policy::RedrawReasons`；`compose()` 填 `next_temporal_change_at`；`built_at` + `seconds_until_temporal_change()` 供渲染端兜底 | `the_card_says_when_its_text_will_change_next`、`the_next_change_moves_on_with_the_clock`、`an_aging_fact_does_not_replay_the_highlight` |
| E02 | 绘制被跳过也算"内容删除"，drain `last_rows` 并登记幽灵行 | `RenderOutcome` 四态 + `snapshot_action`（只有 `Presented` 提交）；幽灵行判定改用行身份 | `a_skipped_frame_keeps_the_previous_snapshot`、`a_failed_frame_keeps_the_previous_snapshot`、`the_same_card_drawn_ten_times_leaves_no_ghost_behind` |
| E17 | 内容指纹混入 freshness，人物行与普通行口径不一 | 四个签名拆分；`row_revision` 改用「事实引用 + 语义修订号」 | `a_row_that_is_still_there_is_not_removed`、`inserting_a_row_in_front_does_not_remove_the_rows_behind_it` |

配套支持：`lifecycle::next_bucket_change` / `next_change_from_rule` / `next_lifecycle_change`；
`render_policy::removed_rows` / `active_ghosts`。

## 批次 2 · v2.13.0 · 过期语义与生命周期统一（E14 / E04 / E18 / E19）

| 项 | 问题 | 落点 | 测试 |
| --- | --- | --- | --- |
| E14 | 标题与状态历史化读固定阈值（`VISUAL_STALE_AFTER = 30`），缓存已由 `next_temporal_change_at` 驱动但标题没跟上 | `composer::heading` 只读 `PhaseSignal.freshness`（`lifecycle::view` 现算）；`PhaseSignal::is_stale` 统一「上次通报：…」写法；旧 `search_heading` 退为测试对照 | `a_sighting_turns_into_a_last_report_once_it_is_stale`、`losing_the_sighting_while_the_search_runs_changes_the_title`、`a_search_order_is_written_as_an_order_and_turns_into_history_afterwards` |
| E04 | 目视来源不区分（目击者的话冒充警方目视）、单个观察者的 lost 会变成全局跟丢、heat 无条件早退、possible/future/historical 也能改标题 | `ReportSource` + `report_source()`；`PhaseSignal` / `StatusContext` / `StatusContext::sighted_after_loss()`；`Intelligence::status_context()` 只收可靠、当前、可见的事实；`keep_newer` 取最新；标题七段判定（跟丢+搜寻 → 目视/重新目视 → 追捕 → 区域警戒 → 目击/监控 → 疑似 → 警情动态） | `a_single_watchers_loss_does_not_become_a_global_loss`、`an_expired_heat_does_not_cover_a_newer_sighting`、`a_witness_report_stays_a_report_beside_a_chase` |
| E18 | 事实能否入库由中文投影（`field_text`）决定；确定度、时间范围、来源三个维度互相覆盖 | `fact_views` 顺序改为 显示类型 → 组件切片 → `keys::has_renderable_payload` → 生命周期 → 中文投影；`fact_view::CertaintyProfile` 拆开证据确定度 / 领域确定度 / 时间范围 / 来源，`FactView::is_historical()`、`is_possible()` 改读 profile；生命周期表按 §05.3 校正 `location.destination`（fading 15/45/45）、`appearance`（known_after 5）、`mobility`（徒步与乘车同为 aged 30/60） | `a_historical_possible_report_keeps_both_qualities`、`the_default_rules_follow_the_published_table`、`restating_the_same_thing_moves_the_report_clock_but_not_the_change_clock` |
| E19 | 只上报结构化字段（例如只有 `weapon`）时容易整条消失；空片段会画出空行 | `composer::fact_text` 结构化兜底（威胁 label/weapon、载具组件、人物部位），`composer::try_line` 过滤空片段并丢弃整行 | `a_fact_with_only_structured_fields_still_renders_and_never_says_nothing`、`snapshot_two_the_vehicle_and_the_direction` |

配套支持：`police_status` 增加 `cfg_attr(not(any(windows, test)), allow(dead_code))`——
macOS 的非测试构建不编译渲染端，Windows 端仍做真实死代码检查（0 warning）。

验证：`cargo test --locked --lib` 467 passed；`cargo check --all-targets` 0 warning；
Windows CI 见交付清单。

## 批次 3 · v2.14.0 · 显示内容与语气（E03 / E05 / E06 / E07 / E08 / E15）

| 项 | 落点 | 测试 |
| --- | --- | --- |
| E03 | `composer::dimmed`（`is_historical() \|\| freshness.dimmed()`）接管 `tone_for` / `vehicle_prefix` / 方向行 / 衣着行：`最后已知载具：`、`最后已知移动方式：`、`最后通报向北`、`衣着信息未更新`（全过期时只一句） | `a_stale_vehicle_becomes_a_last_known_vehicle`、`a_stale_direction_becomes_a_last_report`、`stale_clothing_is_replaced_by_one_line` |
| E05 | `compose` 的人物谓词补 `CardFieldKind::Suspects`；`people_block` 先出摘要（`2名嫌犯` / `多名嫌犯` / `身份已确认` / `嫌犯已分散` / `最后通报：嫌犯已分散`），摘要行 priority 0 排在人前 | `the_group_summary_precedes_the_people`、`a_group_summary_alone_still_renders`、`a_split_group_turns_into_history_after_a_minute` |
| E06 | `scene_lines_fact` 统计非空 `subject_id`，`multi_subject` 时给位置/载具行加主体名（`嫌犯 A：`，`Tone::Secondary`） | `two_subjects_get_their_name_on_each_scene_line`、`a_single_subject_does_not_repeat_its_name_on_the_scene` |
| E07 | `threat_view` 按来源与两个确定度产出文字与颜色（`未发现武器` / `目击者报告持械` / `目击者报告疑似持械` / `确认持械` / `重武装嫌犯` / `疑似持械` / `通报持械`，历史化改 `ThreatHistorical`）；`fact_text` 不再优先返回上游 `label`，`evidence_source` 改取 `certainty_profile.source` | `a_witness_weapon_report_is_written_as_a_witness_report`、`a_police_confirmed_weapon_report_keeps_the_red`、`a_cleared_weapon_report_says_no_weapon_was_found` |
| E08 | `event_block` 用 `event_tone`：倒地/死亡 `ThreatConfirmed`、受伤 `ThreatPossible`、其余 `Reported`，过期转 `Historical` | `an_event_is_coloured_by_what_happened` |
| E15 | `snapshot_four` 期望改为「目击者报告持械」；`snapshot_five` 改为真实姓名 + 「棕色开衫」+ 不重复名字；新增 12 条 DisplayCard 链路断言替代旧 Card 期望 | 上列全部 + `snapshot_four_a_witness_reports_a_weapon`、`snapshot_five_two_people` |

## 批次 4 · v2.15.0 · 事实身份、片段动画与整条裁剪（E09–E13 / E16）

| 项 | 问题 | 落点 | 测试 |
| --- | --- | --- | --- |
| E09 | 人物/载具/衣着按「片段 · 片段」机械拼接（`上装 · 棕色 · 开衫`） | `composer::vehicle_fact_text` / `person_text` 结构化连写：颜色贴型号、款式贴颜色、年代写成 `型号（年代）`、修饰语用「的」接到名字前 | `snapshot_five_two_people`（`棕色开衫`）、`snapshot_two_the_vehicle_and_the_direction`（`驾驶红色经典跑车 · 向北行驶`） |
| E10 | 方向与载具从不合并，各自单列 | `scene_lines_fact` 只在「同主体 + 同一轮报告（±1 秒）+ 双方都新鲜 + 方向组件未过期」时把方向并进载具行（`驾驶红色经典跑车 · 向北行驶`），否则分行 | `snapshot_two_the_vehicle_and_the_direction` |
| E11 | 人物身份由渲染端猜（`suspect_a` → `嫌犯 A`），两人以下被压平成正文 | `people_block` 每个主体都产出 `DisplayPerson`，称谓取事实层 `FactView.subject.label`；两人且都有名字时用双列表头，表头已写名字则正文不重复 | `two_unnamed_people_still_get_their_own_names`、`a_single_named_person_keeps_the_name_as_a_line`、`a_two_person_grid_does_not_write_the_name_twice` |
| E12 | 组件与整条事实共用一个过期时钟；片段 ID 是行内位置序号 | `FactView.components` 逐组件算 `Freshness`（`component_visible` / `component_dimmed`）；片段 ID 改为「事实 + 槽位 + 序号」 | `an_expired_movement_action_stops_but_the_model_stays`、`a_fragment_id_survives_another_fact_being_added` |
| E13 | 动画键是整行聚合值，一段变化整行重播 | `CardRun.motion` / `CardText.motion` 逐片段取动画键，`fragment_ink` 逐片段算淡入与高亮，动画表按片段登记 | 渲染端（Windows CI 覆盖） |
| E16 | 「还有 N 条」数的是折行后的视觉行；裁剪忽略 `DisplayLine.priority` | `render_policy::select_visible_lines`（整条裁剪 + 跨区域按 priority 取舍）、`CardLayout::visible` 返回可见行与剩余**情报条数** | `a_line_is_kept_whole`、`the_remaining_count_counts_facts_not_visual_rows`、`a_more_important_fact_from_a_later_area_takes_the_place_of_a_less_important_one`、渲染端 `the_remaining_count_counts_facts_not_visual_rows` |

配套：测试隔离——`lifecycle` 的覆盖表由进程级 `Mutex` 改为测试线程内 `RefCell`
（`read_overrides` / `write_overrides`），并行测试不再互相污染状态。

验证：`cargo test --locked --lib` 487 passed；`cargo check --all-targets` 0 warning；
Windows CI 见交付清单。

## 批次 5 · v2.15.0 · 集成回归、清理与七项交付

### 5.1 修改后的源码与实际生产链路

生产链路（每 100ms 一次，音频时钟）：

```
src/plugin/mod.rs（card_at = now + 100ms）
  → src/radio.rs::police_display(audio_now)
    → src/police_status.rs::Intelligence::display_card(now)
      → fact_views(now)                 事实层：组件切片 / 结构化有效性 / 生命周期
      → composer::heading(...)          标题：StatusContext + 事实自己的 Freshness
      → composer::compose(...)          行与块：文字 / Tone / 时间列 / 片段 ID
      → DisplayCard（语义/可见/时间/布局 四签名 + next_temporal_change_at）
  → overlay::CaptionWindow::card(...)   脏判定 + 动画表 + 幽灵行
    → overlay::render_content(...)      RenderOutcome 四态
      → overlay::draw_card_dim(...)     逐片段着色 + 片段动画 + 整条裁剪
```

| 模块 | 变化函数 |
| --- | --- |
| `src/police_status/display_model.rs` | `semantic_signature` / `visible_signature` / `temporal_signature` / `layout_signature` / `diff` / `seconds_until_temporal_change` / `same_facts` |
| `src/police_status/render_policy.rs`（新） | `RenderOutcome` / `SnapshotAction` / `snapshot_action` / `RedrawReasons` / `removed_rows` / `active_ghosts` / `LogicalLine` / `select_visible_lines` / `remaining_count` |
| `src/police_status/lifecycle.rs` | `next_bucket_change` / `next_change_from_rule` / `next_lifecycle_change` / `component_rule` / `rule`（D-01 / D-02 / D-04） / `read_overrides` / `write_overrides` |
| `src/police_status/fact_view.rs` | `CertaintyProfile` / `certainty_profile` / `component_state` / `component_visible` / `component_dimmed` |
| `src/police_status.rs` | `status_context` / `report_source` / `PhaseSignal` / `StatusContext` / `component_states` / `traits_known` / `fact_views`（重排） / `display_card` |
| `src/police_status/composer.rs` | `heading`（七段判定） / `dimmed` / `threat_view` / `suspects_text` / `fact_text` / `try_line` / `scene_lines_fact` / `people_block` / `person_text` / `vehicle_fact_text` / `tone_for` / `vehicle_prefix` / `event_tone` |
| `src/plugin/overlay.rs` | `render_content`（四态返回） / `card`（脏判定与快照提交） / `row_identity` / `row_revision` / `fragment_key` / `fragment_ink` / `CardRun.motion` / `CardText.motion` / `CardRow` / `CardGroup` / `CardLayout::groups` / `CardLayout::visible` / `draw_card_dim` |

### 5.2 E01–E19 逐项状态

| 项 | 状态 | 代码位置 | 测试 |
| --- | --- | --- | --- |
| E01 | 完成 | `display_model.rs:294-426`、`render_policy.rs:22-114`、`overlay.rs:264`、`overlay.rs:514` | `the_card_says_when_its_text_will_change_next`、`the_next_change_moves_on_with_the_clock`、`an_aging_fact_does_not_replay_the_highlight` |
| E02 | 完成 | `render_policy.rs:75`、`render_policy.rs:199`、`overlay.rs:514` | `a_skipped_frame_keeps_the_previous_snapshot`、`a_failed_frame_keeps_the_previous_snapshot`、`the_same_card_drawn_ten_times_leaves_no_ghost_behind` |
| E03 | 完成 | `composer.rs:672`、`composer.rs:939`、`composer.rs:786` | `a_stale_vehicle_becomes_a_last_known_vehicle`、`a_stale_direction_becomes_a_last_report`、`stale_clothing_is_replaced_by_one_line` |
| E04 | 完成 | `police_status.rs:1310`、`police_status.rs:2165`、`composer.rs:1635` | `a_single_watchers_loss_does_not_become_a_global_loss`、`an_expired_heat_does_not_cover_a_newer_sighting`、`a_witness_report_stays_a_report_beside_a_chase`、`a_search_order_is_written_as_an_order_and_turns_into_history_afterwards` |
| E05 | 完成 | `composer.rs:735`、`composer.rs:1047` | `the_group_summary_precedes_the_people`、`a_group_summary_alone_still_renders`、`a_split_group_turns_into_history_after_a_minute` |
| E06 | 完成 | `composer.rs:786` | `two_subjects_get_their_name_on_each_scene_line`、`a_single_subject_does_not_repeat_its_name_on_the_scene` |
| E07 | 完成 | `composer.rs:681` | `a_witness_weapon_report_is_written_as_a_witness_report`、`a_cleared_weapon_report_says_no_weapon_was_found` |
| E08 | 完成 | `composer.rs:681`、`composer.rs:1418` | `a_police_confirmed_weapon_report_keeps_the_red`、`an_event_is_coloured_by_what_happened` |
| E09 | 完成 | `composer.rs:939`、`composer.rs:1192` | `snapshot_five_two_people`、`snapshot_two_the_vehicle_and_the_direction` |
| E10 | 完成 | `composer.rs:786` | `snapshot_two_the_vehicle_and_the_direction` |
| E11 | 完成 | `composer.rs:1047` | `two_unnamed_people_still_get_their_own_names`、`a_single_named_person_keeps_the_name_as_a_line`、`a_two_person_grid_does_not_write_the_name_twice` |
| E12 | 完成 | `fact_view.rs`（`component_state`）、`police_status.rs:3572`、`composer.rs:617` | `an_expired_movement_action_stops_but_the_model_stays`、`a_fragment_id_survives_another_fact_being_added` |
| E13 | 完成 | `overlay.rs:2516`、`overlay.rs:2543`、`overlay.rs:2551` | 渲染端片段动画（Windows CI 覆盖） |
| E14 | 完成 | `composer.rs:1635`（标题只读 `PhaseSignal.freshness`） | `a_sighting_turns_into_a_last_report_once_it_is_stale`、`losing_the_sighting_while_the_search_runs_changes_the_title` |
| E15 | 完成 | `police_status.rs`（快照期望） | `snapshot_four_a_witness_reports_a_weapon`、`snapshot_five_two_people` |
| E16 | 完成 | `render_policy.rs:138`、`render_policy.rs:190`、`overlay.rs`（`CardLayout::visible`） | `a_line_is_kept_whole`、`the_remaining_count_counts_facts_not_visual_rows`、`a_more_important_fact_from_a_later_area_takes_the_place_of_a_less_important_one` |
| E17 | 完成 | `display_model.rs:294-426` | `an_aging_fact_does_not_replay_the_highlight`、`a_row_that_is_still_there_is_not_removed` |
| E18 | 完成 | `fact_view.rs:194`、`police_status.rs`（`fact_views` 重排） | `a_historical_possible_report_keeps_both_qualities`、`the_default_rules_follow_the_published_table`、`restating_the_same_thing_moves_the_report_clock_but_not_the_change_clock` |
| E19 | 完成 | `composer.rs:617`、`composer.rs:640` | `a_fact_with_only_structured_fields_still_renders_and_never_says_nothing` |

未完成项：无（E16 的「不分页」与「完整行裁剪」在批次 1 前已实现，批次 4 补齐剩余计数与跨区域优先级）。

### 5.3 默认生命周期规则与用户配置兼容

| 目标 | 规则（fresh / stale / hide） | 与旧规则差别 |
| --- | --- | --- |
| `wantedPhase.pursuit` / `responding` / `reported` | 30 / 60 / — | 无 |
| `wantedPhase.visual_lost` | 15 / 30 / — | 无 |
| `wantedPhase.heat` | 60 / 120 / — | 无 |
| `visual.regained` | 5 / 30 / — | 无 |
| `visual.lost` | 30 / 60 / — | 无 |
| `visual.reported` / `suspected` / 其它 | 15 / 30 / — | 无 |
| `search.active` | 30 / 90 / — | 无 |
| `search.ordered` | 30 / 60 / — | 无 |
| `search.requested` | 15 / 30 / 30 | 无 |
| `search.standdown` | 5 / 10 / 30 | 无 |
| `location.travel_direction` | 8 / 15 / 20 | 无 |
| `location.travel_route` | 15 / 30 / — | 无 |
| `location.possible` | 15 / 45 / — | 无 |
| `location.incident` / `historical` | 5 / — / — | 无 |
| `location.search_area` | 30 / 90 / — | 无 |
| `location.deployment` | 20 / 45 / — | 无 |
| `location.roadblock` / `road_closure` | 60 / 120 / — | 无 |
| **`location.destination`** | **15 / 45 / 45** | **旧 15 / 45 / —（D-01）** |
| `location` 其它 | 15 / 30 / — | 无 |
| **`mobility`（车型/颜色/移动方式）** | **30 / 60 / —** | **旧徒步 `known_after(30)`、其余 30/60（D-04：不再按 `detail.contains("foot")` 猜）** |
| **`appearance`（基础身份/外貌）** | **5 / — / —** | **旧 120 / 240（D-02）** |
| `clothing` | 60 / 120 / — | 无 |
| `suspects.split` | 30 / 60 / — | 无 |
| `threat.confirmed` | 60 / 120 / — | 无 |
| `threat.possible` / `suspected` / 其它 | 30 / 90 / — | 无 |
| `tracker.lost` | 15 / 30 / — | 无 |
| `tracker.active` | 60 / 120 / — | 无 |
| `tracker` 其它 | 15 / 30 / — | 无 |
| `majorEvent` | 6.5 / 20 / 30 | 无 |

组件级规则（V2 §3.1，V4 沿用）：`mobility.action` = 10/20/20、`location.direction` = 8/15/20、
`location.place` 跟随事实级规则；其余组件跟随事实级规则。

用户配置兼容：

- `police_lifecycle.json` 的覆盖表同时管事实级与组件级规则，`override_rule` 的
  组件级覆盖优先于通用规则（`lifecycle.rs:398`、`lifecycle.rs:496`）；
- 标题历史化不再读写死的 `VISUAL_STALE_AFTER`，改由同一张生命周期表决定，
  用户改阈值时标题与正文同时变化；
- `police_idle_seconds` 仍可读，但只影响字幕/警频的翻页节奏，不控制事实清除或历史化；
- 旧配置文件没有新字段时使用默认值，非法配置告警并安全回退。

### 5.4 新 DisplayCard 快照与断言

新增的 DisplayCard 链路断言（不再只比较一段字符串）覆盖：

- 文字：`snapshot_four_a_witness_reports_a_weapon`、`snapshot_five_two_people`、
  `snapshot_two_the_vehicle_and_the_direction`；
- 语义颜色：`a_witness_weapon_report_is_written_as_a_witness_report`、
  `a_police_confirmed_weapon_report_keeps_the_red`、
  `a_cleared_weapon_report_says_no_weapon_was_found`、
  `an_event_is_coloured_by_what_happened`；
- 独立时间：每条 `DisplayLine.time` 独立挂载，标题取整卡最后有效通报，
  位置/支援/追踪各用自己的时间列（`DisplayTime{reference_at,kind,bucket_text}`）；
- 主体与片段 ID：`FactView.subject_id` / `subject.label` 进入人物块；
  片段 ID 为「事实 + 槽位 + 序号」，`a_fragment_id_survives_another_fact_being_added`
  断言在前面插入另一条事实后旧片段 ID 不变；
- freshness：`FactView.components` + `component_visible` / `component_dimmed`，
  `an_expired_movement_action_stops_but_the_model_stays` 断言动作过期而车型仍在。

### 5.5 构建测试实测日志（区分实际运行 / 历史 CI / 未验证）

**实际运行（本机 macOS，批次 5 收尾 commit）**

| 命令 | 结果 |
| --- | --- |
| `cargo test --locked --lib` | 487 passed / 0 failed |
| `cargo check --all-targets` | 0 warning |
| `cargo fmt --check` | 通过 |
| `cargo clippy --locked --all-targets` | 全仓 89 条 warning，全部为既有代码（`metadata.rs`、旧 `#[cfg(test)]` Card 路径等）；批次 1–4 引入的唯一一条（`lifecycle::next_bucket_change` 的相同分支）已在本批修掉；`src/police_status*` 与 `src/plugin/*` 现无 clippy 告警 |

**仓库历史 CI（Windows，`build-windows.yml`）**

| run | head | 结论 |
| --- | --- | --- |
| 49233229948 | `b147621`（批次 4 代码） | success：492 lib 测试 + 10 bin 测试，0 warning |
| 49234044480 | `763df61`（批次 4 文档与版本号） | success：492 lib + 10 bin，0 warning |
| 49235041084 | `1a116fd`（批次 5 回归与交付） | success：492 lib + 10 bin，0 warning |
| 49235749010 | tag `v2.15.0`（发布） | success：资产 `HearClear-v2.15.0-windows-x64.zip` 31 130 672 字节，sha256 `c7059ba5baab4a06c558146fe5e1f0a72c9b3264374b30cc043d7aa9b05e40dd` |
| 49229918771 | 批次 3（v2.14.0） | success：483 lib + 10 bin，0 warning |

**未验证（明确说明）**

- `cargo check --locked --target x86_64-pc-windows-msvc` 未在本机执行：本机是 macOS，
  没有 Windows 工具链；Windows CI 用同一目标做 `--release` 构建与测试。
- 游戏内实际显示（1080p/1440p/4K 的颜色、测量、透明度、时间列、人物列、警频避让）
  **未实测**：本轮没有 Windows 机器与游戏环境，也没有可注入时间的实机采样。

### 5.6 Windows 实测截图 / 录屏

没有具备条件：本轮开发在 macOS 上完成，没有 Windows 主机、游戏画面或录屏设备，
因此**没有** Windows 实机截图。替代交付是 Windows CI 的正式 lib/bin 测试输出与
Release 构建产物（见 5.5）。要拿到真实截图，需要在 Windows 上装好 HUD 后的实机回放。

### 5.7 文档更新与表述修订

| 文档 | 改动 |
| --- | --- |
| `docs/releases/v2.12.0.md` … `v2.15.0.md` | 每批一份发布说明：改动、用户可见变化、验证、未做项 |
| `docs/police-card-v4-delivery.md` | 本文件：批次对照 + 七项交付 |
| `docs/police-card-v4-requirements.md` | 需求原文（现状与决策差异见 §1.2） |
| `docs/upstream-port.md` | 批次 1–4 的上游差异表（口径、颜色、历史化、动画粒度、裁剪） |
| `docs/police-optimization-delivery.md` | 每批的 D 编号交付表 |
| `docs/police-card-full-plan.md` | §285「建议支持可配置按键打开详细视图/手动翻页」与操作者决定冲突，改注为「不设手动详情键与翻页（见 D-16 / 方案 V4 §09.3）」；字幕列表自己的翻页不受影响 |
| `hearclear.example.json` / 设置说明 | `police_idle_seconds` 语义仍为字幕/警频翻页节奏，不控制事实寿命 |

「还有 N 条」在所有文档里的说法统一为：**只作计数提示，不提供翻页键或详情键，
未显示的情报仍然存在于事实层**（不能理解为所有事实都可以直接查看）。
