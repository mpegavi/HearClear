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

| 项 | 状态 |
| --- | --- |
| E14 | 待做 |
| E04 | 待做 |
| E18 | 待做 |
| E19 | 待做 |

## 批次 3 · v2.14.0 · 显示内容与语气（E03 / E05 / E06 / E07 / E08 / E15）

| 项 | 状态 |
| --- | --- |
| E03 | 待做 |
| E05 | 待做 |
| E06 | 待做 |
| E07 | 待做 |
| E08 | 待做 |
| E15 | 待做 |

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
