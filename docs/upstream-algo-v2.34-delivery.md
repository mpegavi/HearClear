# 警情卡显示逻辑与全链路日志追踪整改交付（v2.34.0，第一批最小修复）

基线 v2.33.0（发布提交 `51f541933d5f4fc44affcc56efc3035be1da731e`）。本批对照
`HearClear_v2.33.0_警情卡显示逻辑与全链路日志追踪专项方案` 的 C01–C09 / L01–L22 做了
代码复核，并先落地其中可验证的最小修复（C01、C04、C05、C08 局部）；完整结构化 trace
日志与其余条目尚未实现，下面逐项说明状态与阻塞，不把设计目标写成已完成结果。

## 代码复核结论

- 方案引用的 `composer.rs`、`display_model.rs`、`keys.rs`、`scope.rs`、`fact_view.rs` 实际位于
  `src/police_status/` 目录；`intelligence.rs` 在当前仓库没有对应文件（`Intelligence` 相关逻辑
  集中在 `src/police_status.rs`）。`src/plugin/mod.rs` 与 `src/plugin/overlay.rs` 由
  `#[cfg(windows)] mod plugin;` 门控，macOS 不编译，只能由 Windows CI 验证。
- C01 确认：`plugin/mod.rs` 的 `Popped::Timeout` 分支在 `last_arrival.elapsed() > 250ms` 时
  每个 25ms 循环都会再次 `stream.reset()` 并 `stats.gaps += 1`，没有边沿锁存。
- C04 确认：`composer::compose` 的组件下一次变化用 `view.observed_at`，而
  `component_slice`/`component_states` 用 `keys::component_clock`；标题时间桶候选取自
  `heading.last_report_at`，实际显示时间用 `headline_at`。
- C05 确认：`composer::heading` 的历史化搜索分支返回通用 `heading(...)`，其 `headline_at`
  落回 `last_report_at`。
- C08 确认：`draw_card_dim` 在 `end <= top` 检查之前、且在加块分隔线之前就把行写入
  `out_rows`；幽灵行按旧 `y` 直接叠加绘制。C08 其余（`LayoutDecision`、整条折叠与
  oversize 降级）未动。
- C02 复核：`Status::observe` 在 `catalog` 缺失或 `resolve` 返回 `None` 时仍把 ID 记入
  `recent`，与“failed lookup must remain eligible”注释存在语义差异，但该行为被现有测试
  `synthetic_observe_dedupes_same_instance_and_allows_late_replay` 固化，且本地没有轻量
  Catalog 夹具；是否改为“仅成功解析才去重”需要真实 metadata 夹具下单独决策，本批未改。
- C03/C06/C07/C09 与 L01–L22 的结构化 trace 日志（异步 writer、schema v1、轮转/丢弃记账、
  replay CLI、T01–T28 矩阵、Windows 实机截图与性能对照）本批未实现。

## 状态表

| 项 | 状态 | 改动与验证 |
|---|---|---|
| C01 采集断流边沿锁存 | 最小修复（Windows 文件，CI 编译验证） | `src/plugin/mod.rs`：`match_audio` 新增 `disconnected` 锁存，首次超时只做一次 `stream.reset()`/`stats.gaps += 1` 并记 `capture gap (...)`；恢复首包解除锁存、记 `capture resume (...)`，并把恢复首包上的 `discontinuity` 视为同一次边沿不重复 reset。正常连续流中的 discontinuity/时间戳跳变（此前有包）保持原行为。未新增跨平台状态机单测，行为验收需 Windows 实机/CI。 |
| C04 组件时钟与标题时间 | 已实现 | `fact_view.rs`：`FactView.component_clocks` + `component_clock()`；`police_status.rs`：`fact_views` 注入组件时钟、`component_clocks()` 辅助、`PhaseSignal.next_change_at` 由 `lifecycle::next_change_from_rule(&lifecycle::rule(..))` 计算、结束态 `Heading.next_change_at = None`；`composer.rs`：组件候选改用组件时钟、标题时间桶改用 `headline_at`、并入 `heading.next_change_at`。测试：`composer::tests::a_component_is_scheduled_by_its_own_clock_not_the_fact_clock`、`the_heading_time_bucket_follows_headline_at`、`the_heading_state_change_is_a_temporal_change_candidate`。 |
| C05 历史搜索标题时间 | 已实现 | `composer::heading` 的“失去目视 + 历史化搜寻”分支改为 `timed(with_historical_prefix("区域搜寻"), Tone::Historical, max(loss, search), min(next_change))`；非历史化分支同一 `at`/`next`。测试：`composer::tests::a_stale_search_heading_keeps_the_search_time_not_the_latest_report`；既有标题/搜索用例保持通过。 |
| C08 绘制快照与幽灵行 | 最小修复（Windows 文件，CI 编译验证） | `src/plugin/overlay.rs`：`draw_card_dim` 把 `out_rows` 记录移到块分隔线与 `end <= top` 检查之后，`y` 取实际绘制起点；记录 `drawn_rects`，幽灵行 `y >= limit` 或与新行区间重叠时跳过绘制。未实现 `LayoutDecision`/`presented_rows` 结构性分离、折叠不产生幽灵与 oversize 明确降级；无 Windows 截图。 |
| C02 Metadata 查找/去重 | 未改（见复核结论） | 需要真实 metadata 夹具与对现有去重测试语义的明确取舍。 |
| C03 乱序重放/轮次隔离 | 未实现 | 需新增 report 接受/拒绝日志与稳定逻辑轮次 ID。 |
| C06 事实归属/字段冲突/颜色 | 未实现 | 需要决策日志与枚举覆盖扫描。 |
| C07 语义变化/老化/高亮/签名 | 未实现 | 需要 effective_fact_revision/projection/temporal/layout/animation 分离。 |
| C09 设置与旧显示路径清理 | 未实现 | 需要梳理旧 `Status::card` 链与设置项实际生效语义。 |
| L01–L22 全链路 trace 日志 | 未实现 | 需要独立 `TraceSink`（JSONL、schema v1、有界队列、轮转、丢失记账）与各层埋点；本批没有用现有文本日志冒充完成。 |
| 35+16 回放、T01–T28、Windows 实机 | 未执行 | 本批只运行仓库现有单元/生产路径测试，未生成 `artifacts/card-trace/*` 交付物；未做 Windows 实机截图与三种日志模式性能对照。 |

## 验证

- `cargo fmt`、`cargo fmt --check` 通过。
- `cargo check --all-targets --locked` 通过（v2.34.0）。
- `cargo test --locked -- --test-threads=1`：**807 passed / 0 failed**（10 个测试目标；v2.33.0
  为 803，新增 4 个 composer C04/C05 单元测试）。
- `rustfmt --edition 2021 --check src/plugin/mod.rs`、`rustfmt --edition 2021 --check
  src/plugin/overlay.rs` 通过（仅格式/语法检查，macOS 不编译 Windows 模块）。
- Windows 专属改动（`plugin/mod.rs` 断流锁存、`plugin/overlay.rs` 快照/幽灵行）由 Windows
  CI 编译验证（run `49761132535` success），未做 Windows 实机绘制与截图验收。

## 发布记录

- 分支：`main` 发布提交 `5f59cd83c0a0390f9f6983e8c30aa51885e2abf2` 已同步至
  `task/audio-v2-v4`；annotated tag `v2.34.0`（tag 对象
  `d99c9db4573982d2231482ef34b9a1de8920385c`）指向
  `5f59cd83c0a0390f9f6983e8c30aa51885e2abf2`。本段发布记录提交不在 tag 内。
- Windows tag 发布构建：run `49761132535`
  （https://github.com/mpegavi/HearClear/actions/runs/49761132535），success
  （created_at 2026-12-16T09:11:49Z，updated_at 2026-12-16T09:14:47Z）。
- Release：https://github.com/mpegavi/HearClear/releases/tag/v2.34.0
  （published_at 2026-12-16T09:14:40Z），资产 `HearClear-v2.34.0-windows-x64.zip`
  （31,624,054 字节，sha256 `dd308d11e82be3b59240cb00321266263e44d1fc04c18e35dd31280584c3a5b5`）。
  已通过认证 API 资产地址（`Accept: application/octet-stream`）下载复核：下载大小
  31,624,054 字节、sha256 与 Release API 报告的 `size` / `digest` 一致。
- 公开更新源 `hearclear-updates` 的 `version.json` 已更新为 2.34.0（commit
  `7d66b7e70d15`，2026-12-16T09:14:44Z，zip/size/sha256 与 Release 资产一致）；镜像
  Release `v2.34.0`（https://github.com/mpegavi/hearclear-updates/releases/tag/v2.34.0，
  published_at 2026-12-16T09:14:41Z）资产大小与 sha256 同样一致（镜像资产已通过认证 API
  下载复核，31,624,054 字节，sha256
  `dd308d11e82be3b59240cb00321266263e44d1fc04c18e35dd31280584c3a5b5`）。

## 如实保留的阻塞与后续建议

- 本批是专项方案第一阶段的子集，不是完整验收；最终验收 A–E 尚未满足（尤其 A 的可关联事件链
  与 D 的 trace 性能数据）。
- 建议下一批顺序：先落独立 `TraceSink` 与 L01/L02/L08–L16/L19/L22 埋点（以 `Status::observe`/
  `apply`/`display_card` 为起点，Windows 端只做薄接线），再做 C02/C03 语义修正与 35+16 条
  回放，最后 C06/C07/C09 与 Windows 实机。
- 设计中的“正常运行时零关键事件丢失”“Normal p95 ≤5% 且 ≤2ms”等目标需在 Windows 实机上
  按固定 PCM 对照 off/normal/debug 实测，当前没有这些数据，不写成已达成。
