# HearClear 结构化追踪日志 schema v1

实现：`src/trace.rs`（跨平台），写入位置为 `init(directory)` 传入目录下的
`hearclear-trace.jsonl`（Windows 插件在 `plugin/mod.rs` 的 `run()` 启动阶段调用）。
与现有 `hearclear.log` 并存；原有文本日志格式与内容不变。

## 1. 模式与配置

默认不启用；`trace::init` 读取环境变量（`Config::from_env`）：

| 环境变量 | 默认 | 含义 |
|---|---|---|
| `HEARCLEAR_TRACE` | `normal`（仅 `init` 后） | `off` / `normal` / `debug`；`off` 只关闭本追踪 |
| `HEARCLEAR_TRACE_CHANNELS` | 全部 | 逗号分隔频道名（`police,radio,...`）或 `all`；无 `channel` 字段的事件始终通过 |
| `HEARCLEAR_TRACE_MAX_MIB` | 10 | 单段最大字节数（MiB），超限轮转 |
| `HEARCLEAR_TRACE_ARCHIVES` | 3 | 归档段数（另有当前段） |
| `HEARCLEAR_TRACE_QUEUE` | 4096 | 队列消息容量 |
| `HEARCLEAR_TRACE_MAX_EVENT_BYTES` | 65536 | 单事件最大字节数 |
| `HEARCLEAR_TRACE_BATCH` | 64 | 后台 writer 每批写盘行数 |

固定内部参数：额外队列字节上限 8 MiB、刷新间隔 200 ms、周期健康摘要 12 s、
`candidate_top_k` 8（当前仅保留于配置，候选事件尚未接入）。

## 2. 公共信封（每行 JSON）

每条事件合并字段后写入以下公共字段：

| 字段 | 说明 |
|---|---|
| `schema_version` | 固定为 1 |
| `event_seq` | 进程内全局自增序号（记录/入队顺序，不代表音频时间） |
| `producer_seq` | 线程本地自增序号 |
| `event_type` | 事件名（见下表） |
| `level` | `"normal"` 或 `"debug"` |
| `session_id` | `pid<pid>-<utc_millis>` |
| `build_sha` | `<crate version>@<HEARCLEAR_BUILD_SHA 或 unknown>` |
| `monotonic_ms` | 自 `init` 起的单调毫秒 |
| `utc_time_ms` | 当前 UTC 墙钟毫秒 |

音频时间（`audio_time`、`onset`、`observed_at`、`confirmed_at`、`built_at` 等）与入队序号、
墙钟分开记录；缺失值写 `null`，不填 0。

## 3. 可靠性与丢失记账

- 入队使用 `try_send` 非阻塞；队列满或超过 8 MiB 字节上限时丢弃并分别计入
  `dropped_critical`（normal）与 `dropped_debug`（debug），不阻塞识别/HUD 线程。
- 写入在独立后台线程按 `batch_size` 或 200 ms 批量进行，不持有 HUD/资源/scheduler 锁。
- 按 `max_segment_bytes` 轮转：当前文件 `hearclear-trace.jsonl`，归档 `.1` … `.N`。
- 轮转时写 `trace.health/rotate`；每 12 s 写 `trace.health` 并在关闭时再写一次；
  发生丢弃或 writer 错误时写 `trace.loss`。`trace.health` 的 `trace_complete` 仅在
  normal 丢弃为 0 且 writer 错误为 0 时为 `true`。
- 单事件序列化后超过 `max_event_bytes` 时，按 UTF-8 字符边界把原始字段载荷分片，输出
  同一 `event_seq` 的多条记录，带 `snapshot_id`、`part_index`、`parts`、`payload_part`，
  不静默截断 JSON。
- `emit_once(key, ...)` 对同一 key 只在字段签名变化时输出（用于 `police.incident`、
  `police.heading`、`card.model`、`card.render`），内部缓存上限 256 个 key；签名忽略每拍变化的
  `audio_time`、`built_at`、`present_seq`、`dirty`，否则周期重建会让去重失效。
- 同一发生实例（同一 `audio_id`，onset 容差 0.65 秒内）只输出一次识别/报告查询，
  续验窗不重复输出。

## 4. 已接入事件

| 方案编号 | 事件 | 模式 | 来源 | 已实现字段（摘要） |
|---|---|---|---|---|
| L01 | `session.start` | Normal | `plugin/mod.rs` | `version`、`build_sha`、`pid`、`resource_root`、`language`、`channels`、`police_idle_seconds`、`settings_hash`、`audio_rate`、`trace_mode` |
| L01 | `session.channel` | Normal | `plugin/mod.rs` | `channel`、`header`、`resource_version`、`reference_source`、`audio_rate` |
| L01 | `session.settings` | Debug | `plugin/mod.rs` | `channel`、`setting`、`value`（如 `police_idle_seconds` 热更新） |
| L02 | `capture.gap` | Normal | `plugin/mod.rs` | `channel`、`reason`（`timeout` / `long_gap`）、`arrival_gap_ms`、`last_sequence`、`last_packet_end`、`facts_cleared`、`caption_cleared`、`acoustic_reset`、`audio_time`；首次超时只重置声学分段（`facts_cleared=false`），持续断流 ≥5 秒才清一次事实（`long_gap`，警频 `facts_cleared=true`） |
| L02 | `capture.resume` | Normal | `plugin/mod.rs` | `channel`、`packet_sequence`、`packet_end`、`arrival_gap_ms`、`discontinuity`、`audio_time` |
| L03 | `capture.health` | Normal | `plugin/mod.rs` | `channel`、`attempted_windows`、`queue_dropped_delta`、`detail`（原有统计文本）、`audio_time` |
| L08 | `recognition.accept` | Normal | `radio.rs` | `channel`（police）、`lane`（main/alternate/continuation）、`audio_id`、`track_id`、`onset`、`position`、`confirmed_at`、`waveform`、`audio_time` |
| L09 | `lane.state` | Normal | `radio.rs` | `channel`、`lane`、`action`（`confirmed`/`end`）、`reason`（`commit`/`cleared`/`duration`）、`audio_id`、`track_id`、`onset`、`observed_at`、`waveform`、`view`（确认时）；`end` 时带 `audio_time` |
| L11 | `police.report` | Normal | `police_status.rs` | `channel`、`report_id`、`occurrence_id`、`audio_id`、`onset`、`confirmed_at`、`lookup`（`too_old`/`duplicate`/`read_error`/`empty`/`found`/`not_found`/`no_catalog`）、`alias_count`、`fact_count`、`accepted`、`terminal`、`audio_time`；应用阶段拒绝时带 `outcome`（`no_effect`/`before_boundary`/`before_checkpoint`） |
| L12 | `police.fact_delta` | Normal/Debug | `police_status.rs` | `report_id`、`fact_id`、`op`（`ADD`/`UPDATE`/`RECONFIRM`/`CLEAR`）、`before`/`after`、`observed_at`、`last_reported_at`、`last_changed_at`、`audio_time`（`RECONFIRM` 与 `CLEAR` 为 Debug） |
| L13 | `police.lifecycle` | Normal | `police_status.rs` | `fact_id`、`component_id`（事实级为 null）、`rule_id`（生效规则的档位+阈值，如 `aged(fresh=30,stale=60)`）、`reference_at`（规则时钟：事实级是观察时刻，组件级是该组件自己的时钟）、`fresh_until`/`stale_at`/`historical_at`/`hide_at`（无期限为 null）、`from`/`to`（档位名）、`observed_at`、`changed_at`、`reason`（`added`/`removed`/`fresh_expired`/`stale_expired`/`historical_expired`/`hide_expired`/`restored`/`clock_reset`）、`audio_time`；只在档位真的变了时写一行 |
| L14 | `police.heading` | Normal（去重） | `police_status.rs` | `incident_id`、`display_epoch`、`title`、`tone`、`headline_at`、`last_effective_report_at`、`heading_time`、`heading_reference_at`、`audio_time` |
| L15 | `police.incident` | Normal（去重） | `police_status.rs` | `action`（`open`/`end`/`reset`/`ignored_after_end`）、`reason`、`incident_id`、`display_epoch`、`onset`、`trigger_report_id`、`facts_cleared`、`retained_terminal`、`audio_time` |
| L16 | `card.model` | Normal（去重） | `police_status.rs` | `incident_id`、`display_epoch`、`built_at`、`heading`、`heading_time`、`line_ids`、`lines`、`semantic_signature`、`visible_signature`、`temporal_signature`、`layout_signature`、`next_change_at`、`audio_time` |
| L17 | `card.projection` | Normal（去重） | `police_status.rs` | `display_epoch`、`fact_id`、`kind`（显示类别）、`decision`（`projected`/`heading`/`filtered`）、`reason`（`projected`/`heading`/`expired`/`no_payload`/`empty_text`/`not_rendered`/`unknown_kind`）、`freshness`、`observed_at`、`text`、`audio_time`；每条事实一行，结论变了才再写 |
| L18 | `card.layout` | Debug | `plugin/overlay.rs` | `built_at`、`viewport`、`layout_height`、`bottom`、`limit`、`logical_rows`、`selected_ids`、`folded_ids`、`folded_count`（Debug 模式下每次布局输出） |
| L19 | `card.render` | Normal（去重）/Debug | `plugin/overlay.rs` | `outcome`（`Presented`/`Hidden`/`Skipped`/`Failed` 等）、`present_seq`、`built_at`、`actual_visible_ids`、`presented_height`、`target_height`、`folded_pages`、`dirty`；`Presented` 另带 `visible_signature`、`temporal_signature`、`layout_signature`（文字/时间/布局指纹参与去重签名，只换文字的提交也会记录；`Hidden` 同样去重，只记一次） |
| L21 | `perf.window` | Normal | `plugin/mod.rs` | `channel`、`audio_time`、`detail_bytes`、`detail_event`（完整统计文本只在同一 `audio_time` 的 `capture.health.detail` 输出一次） |
| L22 | `trace.health` / `trace.health/rotate` / `trace.loss` | Normal | `trace.rs` writer | `segments`、`bytes`、`written_lines`、`dropped_by_type`、`queue_highwater_bytes`、`writer_errors`、`trace_complete`、`seq_range_start`/`seq_range_end`；`trace.loss` 带增量与累计丢弃数 |
| 补充 | `police.replay` | Debug | `police_status.rs` | `report_id`、`audio_time`、`replay_from`、`replayed_count`、`settled_count`、`checkpoint_at`、`incident_id`、`fields_before`、`fields_after` |
| C06 补充 | `police.fact_suppressed` | Debug | `police_status.rs` | `channel`、`reason`（`unsupported_category`/`micro_location`/`non_support_unit`/`third_suspect`/`unowned_tracker`/`no_renderable_payload`/`unsupported_value`）、`target`、`detail`、`subject`、`values` |

## 5. 尚未接入（如实说明）

以下方案事件在当前版本没有对应实现，未被其它事件冒充：

- L04 `search.task`、L05 `search.candidate`、L06 `sequence.hypothesis`、L07 `verify.result`
  （搜索/序列/验证内部尚无埋点）。
- L10 `caption.present`（字幕呈现事件）。
- L20 `card.animation`（动画/幽灵行细节）。

`police.report` 的 `alias_count`/`fact_count` 为计数，未附完整别名列表与原始 Metadata
字段；`police.heading` 未附全部候选及未选原因；`card.model`/`card.layout`/`card.render`
使用业务键（`incident_epoch` / `built_at`）去重，尚未统一使用 `model_seq`/`model_id`。
