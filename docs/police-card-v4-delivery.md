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

## 批次 4 · v2.15.0 · 片段动画、双列与计数（E09–E13 / E16）

| 项 | 状态 |
| --- | --- |
| E09 | 待做 |
| E10 | 待做 |
| E11 | 待做 |
| E12 | 待做 |
| E13 | 待做 |
| E16 | 待做 |

## 批次 5 · 集成回归与交付

| 项 | 状态 |
| --- | --- |
| 全量回归 | 待做 |
| Windows 编译实测 | 待做 |
| 死代码清理 | 待做 |
| 交付文档 | 待做 |
