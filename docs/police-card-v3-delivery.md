# 警情卡第三次专项改造（V3.0）· 交付对照

依据：`docs/police-card-v3-requirements.md`。五个批次分别落在 v2.9.0、v2.10.0、v2.11.0。

## 一、D01–D19 逐项状态

| 编号 | 需求要点 | 状态 | 落点 | 测试 / 证据 |
| --- | --- | --- | --- | --- |
| D01 | 组合器不得从 `CardField.value` + `split_tokens` 反解语义 | 完成 | `composer::heading` / `composer::compose(&[FactView])`；`Intelligence::display_card` 是唯一卡面出口 | 八组数据快照（目视追捕 / 载具与方向 / 警员倒地 / 目击者报告持械 / 两名嫌疑人 / 身高 / 警力与路障 / 追踪信号） |
| D02 | `DisplayCard` 不能是旧 `Card::sections` 的包装，Windows 渲染必须真吃它 | 完成 | `overlay::draw_card(DisplayCard)` / `CardLayout` / `CaptionWindow::card(Option<DisplayCard>)` | Windows CI 编译 + `police_card_text_tests` |
| D03 | 组件时钟写入与读取对称（mode / action / modelKey / colorLabel / heading 别名） | 完成 | `keys::component_clock` / `component_present` / `component_value_keys`；`apply_fact` 按组件写 `<component>UpdatedAt`；`mobility_clock` 取仍在显示的最旧组件 | `an_instant_action_leaves_the_car_alone` |
| D04 | 单独方向进独立槽，地点与方向不互相覆盖 | 完成 | `split_location` + `reportOccurrence`；`card()` / `composer` 按主体与播报合并 | `a_direction_expires_on_its_own_clock`、`a_place_reconfirmation_does_not_revive_the_direction` |
| D05 | `Freshness` 不能压成 stale；组件规则与事实规则同一张覆盖表 | 完成 | `lifecycle::override_rule`（component/state/stage 选择器 + 特异度）、`component_rule` 先查覆盖表 | `a_component_override_beats_the_target_wide_rule`、`a_stage_selector_only_matches_its_own_stage` |
| D06 | 历史化彻底，不靠「变灰」；标题时间取最后有效通报 | 完成 | `composer::heading`（`last_report_at`、`Tone::Historical`）、`fact_view.freshness` | 状态历史化快照（目视 30 秒 → 上次通报） |
| D07 | 结束摘要进检查点，重放不得丢失 | 完成 | `Status::end_pursuit` 写 `checkpoint` / `checkpoint_at` 并重放 | `the_end_of_a_pursuit_keeps_its_summary` |
| D08 | 证据来源与音频实例 ID 分离 | 完成 | `KnownField.source` 只存音频实例；证据来源留 `values["source"]` | `a_reconfirmation_without_a_change_keeps_the_revision` |
| D09 | 位置按主体 + 槽位选最新，载具按主体各留一条 | 完成 | `card()` 的 `newest_by_subject`、`composer::scene_lines` 主体分桶 | 主体隔离快照 |
| D10 | 语义色取代 keyword 染红 | 完成 | `display_model::tone_rgb` + `settings::police_ink`（唯一 RGB→BGRA 边界） | `police_palette_bytes_are_bgra`、`police_ink_honours_the_global_opacity` |
| D11 | 彩色文字超宽保持片段颜色换行，不截断 | 完成 | `overlay::CardText::measure_spans`（逐字贪心 + `is_closing_punctuation`） | `an_oversized_report_carries_its_full_text_to_additional_rows` |
| D12 | 片段稳定 ID，不用序号 / 文字哈希 | 完成 | `display_model` 的 `id`（块 + 行 + 片段序号 + 语义修订号） | `content_signature` 忽略时间桶 |
| D13 | 动画到片段级，时间与位移不触发事实更新 | 完成 | `overlay::motion` / `row_revision`：新增淡入、语义变更高亮、删除原位淡出 | 动画单测 + 手动验收 |
| D14 | 双主体并列、不同主体现场信息 | 完成 | `CardLayout` 两列人物（窄屏回落单列） | 两人卡快照 |
| D15 | 未归属统一标题、威胁单独归属 | 完成 | `composer::unassigned_block` / `threat_block` | 目击者报告持械快照 |
| D16 | 超高时全部情报可访问 | 完成（按需调整） | 排到 420 上限、剩余折叠为「还有 N 条」；**按操作者要求不设手动详情键与翻页** | 卡片高度 / 页数测试 |
| D17 | 区域级时间列改为行级时间槽 | 完成 | `composer::line_of` 的 `time`：只有嫌犯位置 / 警力 / 追踪带时间 | 行级时间槽快照 |
| D18 | 事实有效性判定与界面文案解耦 | 完成 | `keys::has_renderable_payload` 覆盖全部事实类别；`merge_common_fact` 同一判定 | 本机 434 lib 全绿 |
| D19 | 透明度契约 + 不做二次衰减 | 完成 | `settings::scale_opacity`（调色板分支也乘 opacity）；渲染端不按行龄压暗 | `police_ink_honours_the_global_opacity` |

## 二、批次与版本

| 批次 | 内容 | 版本 |
| --- | --- | --- |
| 1 | D03/D04/D05/D07/D08/D09/D18 | v2.9.0 |
| 2 | D01/D02/D06/D17（FactView → compose → DisplayCard） | v2.10.0 |
| 3 | D10/D11/D16/D19（Windows Overlay 真吃 DisplayCard） | v2.10.0 |
| 4 | D12/D13/D14/D15（稳定 ID、片段动画、人物双列、未归属） | v2.10.0 |
| 5 | 集成回归、旧显示链路退出生效路径、文档与交付证据 | v2.11.0 |

## 三、旧显示链路的处置（批次 5）

- `Card` / `CardField` / `CardSection` / `CardLine` / `CardSpan`、`Status::card`、`Intelligence::card` / `build_card` / `ending`、
  `composer` 的旧文本组合函数、`radio::police_card`、`police_status::card_page` 全部标注 `#[cfg(test)]`：
  **生产（Windows release）不再编译这些代码**，只保留历史回归测试使用。
- `Intelligence::display_card` / `Status::display_card` 是唯一生产卡面出口，`overlay` 只消费 `DisplayCard`。

## 四、验证记录

- 本机：`cargo test --lib` 434 passed / 0 failed；`cargo fmt --check` 通过。
- Windows CI run **49145373830**：438 lib + 10 bin 全过，0 warning（本机无 Windows target，渲染端结论以 CI 为准）。
