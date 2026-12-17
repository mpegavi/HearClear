# 警情卡 12 项问题修复与全链路追踪交付（v2.35.1）

基线 v2.34.0（发布提交 `5f59cd83c0a0390f9f6983e8c30aa51885e2abf2`）。

> v2.35.0 标签的 Windows tag CI（run `49768737615`）失败：`src/plugin/overlay.rs:799`
> 在新加的 `card.render` 追踪里引用了未定义的 `card_pages`（该文件仅 Windows 编译，macOS
> 本地检查未覆盖）。修复为局部变量 `pages` 后以 v2.35.1 重新发布；v2.35.0 未产生 Release。
本批修复操作者给出的
12 项警情卡问题清单，并继续落地 `HearClear_v2.33.0_警情卡显示逻辑与全链路日志追踪专项方案`
的 C02/C03/C06/C07/C09 与 L/M/T 系列中可在本地验证的部分。结构化追踪日志的完整事件覆盖、
全量 Metadata 回放、T01–T28 全矩阵与 Windows 实机验收仍有缺口，下面逐项如实列出。

## 12 项问题交付状态

| # | 问题 | 状态 | 关键改动 | 测试/证据 |
|---|---|---|---|---|
| 01 | Metadata 未查到仍进入去重集合 → 已识别警频没有生成情报（P0） | 已修复 | `Status::observe` 仅把成功解析后的报告写入 `recent`；失败查找保持可重试；`observe_rejection`/`remember_report` 统一去重记账；`Status::apply` 写 `police.report` 事件（`lookup`/`outcome`） | `p12_same_occurrence_observed_once`、`synthetic_observe_dedupes_same_instance_and_allows_late_replay` |
| 02 | 新旧警情轮次隔离不够可靠 → 上一轮人物/载具残留（P0） | 已修复核心 | `Intelligence.round_id` / `logical_round_id`；`reset_incident` 递增；活动警情遇到新警情事实且距上次更新 ≥ `FACT_HISTORY`(90s) 时清理旧轮次；`police.incident` 记录 `open/end/reset/ignored_after_end` | `the_logical_round_id_survives_the_end_summary_and_changes_on_a_new_round`、`a_new_incident_after_the_history_window_clears_the_old_round` |
| 03 | 多人物目视确认范围过宽 → 一人被发现其他人也变已知（P0） | 已修复 | `observed_person_subjects` 返回 `None`（无观察）/ 空（未限定）/ 主体列表；只标记被观察主体的外观字段为已知，单主体观察才建占位 | `a_visual_confirmation_only_marks_the_observed_subject_known` |
| 04 | 高度不足时情报仍可能被部分裁切（P0） | 已修复（Windows 渲染） | `draw_card_dim` 按逻辑组预演 `top/end` 与分隔线，整组完整落在 `limit` 内才绘制；否则整组折叠并计入「还有 N 条」 | 仅 `rustfmt --check` + Windows CI 编译；未做截图验收 |
| 05 | 缺少警情卡完整事件追踪（P0） | 部分实现 | 新增 `src/trace.rs`（schema v1，异步有界队列、轮转、丢失记账、UTF-8 分片）与 `docs/trace-schema-v1.md`；已接入 L01–L03、L08–L09、L11–L12、L14–L16、L18–L19、L21–L22 及补充 `police.replay`/`police.fact_suppressed` | `src/trace.rs` 6 个单测；未接入 L04–L07、L10、L13、L17、L20 |
| 06 | 重绘时间基准不一致 → 提前重绘/重复绘制（P1） | 已修复（Windows 渲染） | 只在 `built_at` 或 `incident_epoch` 变化时重置 `card_arrived`；`card_temporal_fired` 记录已强制的 `built_at`，同一模型只到点重绘一次 | 仅 `rustfmt --check` + Windows CI 编译 |
| 07 | 布局折叠被当成事实删除 → 不必要淡出残影（P1） | 已修复（Windows 渲染） | `draw_card_dim` 通过 `folded_rows` 返回被整组折叠的行身份，提交快照时过滤，折叠行不进入幽灵淡出 | 仅 `rustfmt --check` + Windows CI 编译 |
| 08 | 自然过期可能改变语义签名 → 误判内容变化（P1） | 已修复 | `Intelligence::fact_revision` 只哈希轮次/事件/终止信息/事实键值，排除时钟；`DisplayCard.fact_revision` 参与 `semantic_signature`；标题 span 修订改为标题文本+语气哈希 | `a_naturally_expired_component_does_not_change_the_semantic_signature`、`the_heading_span_revision_follows_title_changes` |
| 09 | 情报优先级选择算法不够完善（P1） | 已修复 | `render_policy::select_visible_lines` 改为优先级优先贪心选取再按原顺序输出 | `an_urgent_line_is_not_folded_because_an_earlier_candidate_cannot_fit` |
| 10 | 短暂采集断流清空整张卡片（P1） | 已修复（Windows 采集循环） | 首次超时/普通跳变只 `stream.reset_acoustic()` 保留事实；持续断流 ≥5s 才完整 `stream.reset()` 一次并记 `capture.gap` `long_gap`；`radio.rs` 暴露 `reset_acoustic()` | 仅 `rustfmt --check` + Windows CI 编译 |
| 11 | 部分显示设置已经失效（P2） | 已修复说明与界面 | `police_idle_seconds` 确认不再影响卡片显示；设置界面标签/说明改为「兼容保留」（不再生效），校验错误文案同步；`docs/settings.md`/`README.md` 更新；字段保留以兼容旧配置 | 设置界面/文档文本更新 |
| 12 | 全量 Metadata 及真实警频回放不足（P0 验收项） | 部分实现 | 使用真实 `police-metadata.sqlite` 跑通 16 条主字幕 ID 与 35 条夹具事件回放，导出 before/after/readable 与 `police_replay_16.jsonl` | 见下方「真实回放」；未做全库逐条音频回放 |

## 全链路追踪（C03/C06/C07/C09 与 L 系列衔接）

- 新增跨平台 `src/trace.rs`：`Mode::{Off,Normal,Debug}`，环境变量 `HEARCLEAR_TRACE`、
  `HEARCLEAR_TRACE_CHANNELS`、`HEARCLEAR_TRACE_MAX_MIB`、`HEARCLEAR_TRACE_ARCHIVES`、
  `HEARCLEAR_TRACE_QUEUE`、`HEARCLEAR_TRACE_MAX_EVENT_BYTES`、`HEARCLEAR_TRACE_BATCH`；
  固定 8MiB 队列字节上限、200ms 刷新、12s 健康摘要；非阻塞 `try_send` 与丢弃记账；
  `trace.health`/`trace.health/rotate`/`trace.loss`；超长事件按 UTF-8 边界分片不静默截断。
- `emit_once` 按内容签名去重并忽略 `audio_time`/`built_at`/`present_seq`/`dirty` 等每拍变化字段。
- `police_status.rs`：`police.report`（lookup/outcome）、`police.fact_delta`（ADD/UPDATE 为
  Normal，RECONFIRM/CLEAR 为 Debug）、`police.incident`、`police.heading`、`card.model`、
  `police.replay`（Debug）、`police.fact_suppressed`（Debug）。
- `radio.rs`：`recognition.accept`、`lane.state`。
- `plugin/mod.rs`（Windows）：`session.start/channel/settings`、`capture.resume/gap/health`、
  `perf.window`，并在 `run()` 初始化 trace。
- `plugin/overlay.rs`（Windows）：`card.render`、`card.layout`（Debug）。
- 文档：`docs/trace-schema-v1.md`（含明确未接入事件清单）、`docs/police-card-trace-requirements.md`
  （方案需求原文留档）。

## 真实回放

真实数据库：`/Users/mpeg/Develop/ai/ai-gta6-hud/police-db/police-metadata.sqlite`
（测试输出 sha256 `588be8103b9065cc9bbdf2a6ab59b33f58f376bcdd84f260b7a2dfc224d62711`）。
夹具：`tests/data/police_log_20261215.json`（35 条，sha256
`402c8b5e402287d6f2600656ae93060223895f548d1f61335c11bf5f2a8778af`）。

- `real_catalog_replay_trace_exports_before_after_snapshots`：35 条夹具事件全部经过真实
  `Catalog::resolve`、生产 `Status::observe` 与 `display_card`，额外导出 20/60/120/180/300/600s
  时间推进快照；生成 `police_replay_before.jsonl`、`police_replay_after.jsonl`（各 41 行）、
  `police_replay_readable.txt` 共 7.7KB（位于 `artifacts/card-trace/after/`）。
- `real_catalog_replays_all_35_fixture_events`：35 events，`resolved_some=35`，
  `resolved_none=0`，`reports_with_facts=22`，`total_facts=33`，`rejected_effects=0`。
- `real_catalog_replays_the_16_main_caption_ids`：16 条主字幕 ID 全部命中真实 Metadata，
  7 条被生产 `Status::observe` 接受，16 条均生成卡片；输出
  `artifacts/card-trace/after/police_replay_16.jsonl`。该测试使用等间隔 12s 的合成时间轴
  （`synthetic_timing=true`），原始日志文件本轮不在本地，因此 16 条回放不代表原始时间戳复现。

## 本地验证

- `cargo fmt`、`cargo fmt --check` 通过。
- `rustfmt --edition 2021 --check src/plugin/mod.rs src/plugin/overlay.rs` 通过（Windows 文件
  本地仅格式检查，macOS 不编译）。
- `cargo check --all-targets --locked` 通过（v2.35.1）。
- `cargo test --locked -- --test-threads=1`：**820 passed / 0 failed**（10 个测试目标）。
- 真实 Metadata 回放（设置 `HEARCLEAR_POLICE_METADATA` 与 `HEARCLEAR_POLICE_REPLAY_DIR`）：
  3 个回放测试全部通过（137.46s）。
- 既有 v2.34.0 修复（C01/C04/C05/C08 最小修复）回归测试全部通过。

## 如实保留的阻塞与未完成项

- Windows 专属改动（`plugin/mod.rs` 的断流/会话/perf 追踪与 `reset_acoustic`，`plugin/overlay.rs`
  的整组折叠、幽灵行过滤、重绘基准、`card.render`/`card.layout`）在 macOS 未编译，只做
  `rustfmt --check`；最终正确性依赖 Windows tag CI 编译，尚未做实机运行、截图或性能数据。
- L04–L07、L10、L13、L17、L20 事件尚未接入；`police.report` 未输出完整别名列表与原始
  Metadata 字段；`card.*` 仍以业务键去重，未统一 `model_seq`/`model_id`。
- 无 T01–T28 逐条矩阵报告；现有测试覆盖部分场景，未把未测项目写成通过。
- 未做整个 Metadata 全量音频回放；16 条主字幕为合成时间轴，35 条夹具是回归数据而非全量。
- 04 未实现 `layout_oversize` 明确降级提示/诊断；02 轮次隔离依赖 90s 历史窗口。
- 未实测 Normal 零关键事件丢失、p95 ≤5% 且 ≤2ms 等性能目标。

## v2.35.2 热修复（2026-12-16）

实机日志（`hearclear.log`，版本 2.35.1）与截图显示多条警情文字堆叠。复核确认是 v2.35.0/2.35.1
新增的整组排版循环里，`draw_card_dim` 在预演每行后把 `trial_top` 设成了行首而不是行底
（缺少 `trial_top = end;`），后续逻辑行从上一行行首附近继续排，导致多组情报重叠绘制。
修复为每行成功排下后推进 `trial_top = end`；整组折叠/幽灵过滤逻辑不变。

本地验证：`cargo fmt --check`、`rustfmt --edition 2021 --check src/plugin/mod.rs
src/plugin/overlay.rs`、`cargo check --all-targets --locked` 通过；
`cargo test --locked -- --test-threads=1`：**820 passed / 0 failed**（10 个测试目标，
跨平台逻辑与 v2.35.1 一致）。Windows 编译与发布由 tag CI 验证。`artifacts/card-trace/after/`
回放产物仍为 v2.35.1 生成（本次只改 Windows 排版代码，未重跑真实回放）。

## v2.35.3 显示修正（2026-12-16）

实机数据（`hearclear-trace.jsonl` 5,999 行 / 5.6MB，含 2.35.1 与 2.35.2 两个会话、
`hearclear-status.json`、`hearclear-93caf92b2a1b.log`）与截图复核后，发现 4 处卡片文字显示不对，
逐项修正如下。次数均按 `card.model` 事件的实际行统计。

| 编号 | 现象（实机数据） | 根因 | 修正 |
| --- | --- | --- | --- |
| D01 | 外貌行出现「30多岁，健壮，男性，白人男性，金色短发」（221 次建模）、以及互相矛盾的「30多岁，健壮，男性，拉丁裔女性，金色短发」（42 次） | 族裔描述本身已含性别，卡片又单列一条性别属性，两条同时渲染 | `composer.rs` 增加外貌属性去重：一条属性文字被另一条包含时只保留信息更全的；性别属性与族裔互相矛盾时保留更新的那条 |
| D02 | 「驾驶乘车」同时出现（3 次） | `mode=vehicle` 但没有车型/车型类别，代码仍按「有车」加了「驾驶」前缀 | `vehicle_prefix` 先判断是否存在具体载具：只有移动方式时不加「驾驶」，直接写「乘车」；历史化事实写「最后已知移动方式：乘车」而不是「最后已知载具：乘车」 |
| D03 | 「最后通报北」（3 次）与「最后通报向北」（1 次）并存 | 库内方向字段既有单字「北」也有「向北」，未统一 | 新增 `normalize_direction`，单字方向统一成「向北/向南/向东/向西」 |
| D04 | 「最后已知位置：汤普森大街上的蟹蟹妈妈！（监控）」（45 次） | 库内地点写成整句「在汤普森大街上的蟹蟹妈妈！」，显示时只去掉开头不结尾，句末标点漏到卡片里 | 新增 `strip_place_tail`，去掉地点末尾的「！/!/。/.」等句末标点 |

未改动的两项（复核后确认是设计内行为，不动）：

- 「衣着信息未更新」：按方案 V4 §7.4 / E03 的来源限定语义，属于「该来源未覆盖衣着」的显式提示。
- 地点后的「（监控）」：来源限定后缀，属于设计内行为。

### 本地验证

- `cargo fmt --check`、`cargo check --all-targets --locked` 通过。
- `cargo test --locked -- --test-threads=1`：**825 passed / 0 failed**（10 个测试目标；较 v2.35.2
  增加 5 个回归测试：外貌性别重复、性别与族裔矛盾、移动方式无载具、单字方向中文化、地点末尾标点）。
- 真实 Metadata 回放（`HEARCLEAR_POLICE_METADATA` 指向 2.25GB 的 `police-metadata.sqlite`，
  16 条主字幕 + 35 条夹具事件）通过，`artifacts/card-trace/after/` 产物已按 v2.35.3 重新生成。

### 如实保留的未修项

- 实机 `hearclear-status.json` 显示本局丢弃 3,880 个音频包（npc 1,881、police 1,999），即匹配器
  落后于采集端。本次只修卡片显示，未改动采集/匹配并发；该现象已记录待后续单独处理。
- Windows 实机画面无法在 macOS 复核，本次改动全部落在跨平台逻辑（`src/police_status.rs`、
  `src/police_status/composer.rs`），Windows 编译与发布由 tag CI 验证。

## v2.35.4 监控目击文案修正（2026-12-16）

用户反馈卡片第一行显示「汤普森大街上的蟹蟹妈妈！（监控）」，但人一直在高架上、从没去过该街道。
核查实机日志与元数据后确认：

- 该行来自 `audio_9813f000_1776fa4d`（`police.fact_delta` 中 `fact_key=location/known`、
  `role=recorded_sighting`、`source=cctv`），对应的电台原文是
  「Suspect spotted on CCTV at Craw Mama on Thompson Ave. Standby for description.」——
  是**监控拍到嫌犯**的地点，不是玩家坐标；插件只读电台字幕，不读玩家位置。
- 问题在显示层：`known` 槽位且 `role=recorded_sighting` 时 `field_text` 没有角色前缀，
  只输出「地名（监控）」，看起来像「你现在的位置」；老化后又被套成
  「最后已知位置：…（监控）」。方案 V4 §7.2 要求此类来源写「监控曾发现于」等。

修正：

- `src/police_status.rs` `field_text` 的 location 分支：`recorded_sighting` /
  `camera_sighting` 统一输出「监控曾发现：<地点>」；角色已写明「监控」时不再重复
  「（监控）」后缀。
- `src/police_status/composer.rs` `fact_text`：老化时若文字已以「监控曾发现」开头，
  不再套「最后已知位置：」。
- 新增回归测试 `a_cctv_sighting_says_it_was_a_camera_report_not_the_players_position`
  （新鲜与老化两种状态）。

本地验证：`cargo fmt --check`、`cargo check --all-targets --locked` 通过；
`cargo test --locked -- --test-threads=1`：**826 passed / 0 failed**（10 个测试目标）。
回放夹具不含监控目击场景，`artifacts/card-trace/after/` 已按 v2.35.4 重新生成，内容行为不变。

## 启动期丢包修正（2026-12-17，改动已提交，**尚未发版**）

### 现象

插件启动后，警频 / NPC 两个通道的识别线程要先加载通道资源库（警频 113 万条 track、
NPC 3.5 万条），实机耗时 9~23 秒。这期间采集线程（WASAPI 进程回环）照常推包，
而通道队列的稳态容量只有 256 包，于是**启动那几秒的音频整段被挤掉**：

| 会话 | 警频丢包 | NPC 丢包 | radio / music | 丢包窗口 |
| --- | --- | --- | --- | --- |
| 2.35.2（pid9704） | 1,999 | 1,881 | 0 / 0 | 启动后 0~27 秒内一次，之后 32 分钟全为 0 |
| 2.35.4（pid13720） | 645 | 868 | 0 / 0 | 启动后 0~15 秒内一次，之后 31 分钟全为 0 |

丢包数与「通道打开时刻 × 100 包/秒 − 256」完全吻合（例：警频 2.35.4 会话 9.05 秒
打开 → 905 − 256 ≈ 649，实测 645），可确认是启动积压溢出，不是运行中跟不上。

### 根因

`LatestQueue` 的语义是「满了丢**最旧**的，留最新的」（上游只识别最新的窗）。这条
语义只适用于**消费端已经跟得上**的情形。启动期消费端还没开始取包，「最旧的一包」
恰恰就是识别线程正等着的那段音频——挤掉它等于把启动那几秒的电台整段丢掉。

### 修正

- `src/latest_queue.rs`：队列增加**启动积压区**（`with_startup_buffer(capacity,
  hard_cap)`）。
  - 消费端还没开始取包时，队列可以涨到 `hard_cap`，这段积压一包不丢；
  - 积压还在消化时同样不挤它（挤掉的还是启动那段音频）；
  - 积压消化完、或涨过 `hard_cap`（内存上限）才回到稳态的「丢最旧、留最新」；
  - `new(capacity)` 的语义完全不变（`hard_cap` 等于 `capacity`），其它调用方不受影响。
- `src/plugin/mod.rs`：通道队列改为 `LatestQueue::with_startup_buffer(256, 4096)`
  —— 启动积压上限约 40 秒音频（峰值约 20MB，四个队列共享同一批采样，不叠加）。
- 稳态保护不变：识别线程真正落后时（队列超过 256 包且没有积压），仍然丢最旧的，
  不会让字幕越落越远。

### 验证

- 本地 `cargo fmt --check`、`cargo check --all-targets --locked` 通过；
  `cargo test --locked -- --test-threads=1`：**829 passed / 0 failed**（10 个测试目标，
  较 v2.35.4 增加 3 个队列测试：启动积压不丢、积压消化后回到稳态语义、积压有上限）。
- Windows 专属改动在 `src/plugin/mod.rs`（macOS 不编译该模块），已用 workflow_dispatch
  编译验证：run `49848271262`
  （https://github.com/mpegavi/HearClear/actions/runs/49848271262，compile_only=true），
  success（created_at 2026-12-16T16:36:46Z，updated_at 2026-12-16T16:40:21Z），
  build job success、publish job skipped（未发布任何 Release）。
- 实机效果需要 Windows 上再跑一局确认启动窗口的 `queue_dropped` 为 0（尚未验证）。

### 状态

按用户要求**本版暂不发版**：`Cargo.toml` 仍是 2.35.4，没有新 tag，Release 与公开更新源
未变。改动已在 `main`（并同步 `task/audio-v2-v4`），下次发版时随新版本一起出。

## 识别热路径去重复计算（2026-12-17，改动已提交，**尚未发版**）

### 改了什么

只删重复计算，**不改变任何判定规则、阈值或输出顺序**：

- `src/radio.rs` `rank_candidates`：原先把 `score()` 写在 `sort_by` 的比较器里，
  每次比较调两次、每次现建 `BTreeSet` 遍历整条 `hits`，一次排序重复打分
  O(n log n) 次；现在每个候选只算一次分数再排序，各哈希的稀有度权重也先算好
  （`rare_weight` 不再对每条命中重复算）。合成数据微基准（4,000 个候选，
  每个 3 条命中，release 构建）：29.7ms → 6.9ms（约 **4.3 倍**），排序结果逐项相同。
- `src/radio.rs` `probe_pass`：倒排表直接写进 `cached` 自己的槽位，去掉每个哈希
  一次整表 `clone`；第二遍先按「过了提名门限的曲目」`keep_tracks` 过滤，绝大多数
  倒排行不再进入「每个偏移一次哈希查找」的内层循环；两处 `HashMap` 按
  `query.len()` 预分配。
- `src/compact.rs` `lookup_scoped`：复用 `Compact` 实例上的 `scratch: Vec<u32>`
  临时缓冲，去掉每个查询哈希一次 `Vec<u32>` 分配（scoped 倒排查询每次要过
  几十到几百个哈希）。

### 验证

- 本地 `cargo fmt --check`、`cargo check --all-targets --locked`、`cargo clippy --all-targets --locked`
  通过（clippy 仅剩既有告警，无新增）；`cargo test --locked -- --test-threads=1`：
  **829 passed / 0 failed**（10 个测试目标）。
- 未发版：`Cargo.toml` 仍是 2.35.4，没有新 tag。

## 救援查询的中值滤波优化（2026-12-17，改动已提交，**尚未发版**）

### 定位

救援遍（`SearchKind::PoliceRescue`）走查询侧增强提取 `Extraction::Combined`，
文档里记的「Rescue 预算跳过 96.54%」就是这一遍。按 release 构建、2.35 秒窗口
（11025 Hz、density 70）实测各环节耗时：

| 环节 | 耗时 |
| --- | --- |
| 谱（`enhanced`，102 帧） | 1.01 ms |
| **时间中值滤波（`temporal_median`）** | **6.07 ms** |
| 频率平滑（`frequency_smooth`） | 0.89 ms |
| 找峰（`prune`） | 0.31 ms |
| 配对哈希（`pair_hashes`） | 0.02 ms |
| 合计（`Combined` 一次） | 8.51 ms |

一次救援遍要在两个相位上各跑一遍 `Combined`，即约 17 ms 全花在时间中值滤波上。

### 改了什么

`src/fingerprint.rs` `temporal_median`：原实现对每个 (帧, bin) 都重新收集
前后各 10 帧共 21 个值再整体排序取中位——一个窗口要排 26,112 次。
改成「每个 bin 一条有序数组」的滑动维护：值进来二分插入、值出去二分删除，
中值始终是同一个有序数组的同一个下标。

**输出逐位相同**：维护的是同一个多重集，中值下标与原实现一致，
`0.65 * median` 的减法顺序不变。新增回归测试
`the_sliding_median_is_bit_identical_to_the_sorting_median`，对着老实现逐位
比对（覆盖窗口长于/等于/短于 21 帧三种长度，含重复值与 `-0.0`）。

实测：时间中值滤波 6.07 ms → **1.52 ms**（约 4 倍）；`Combined` 整条
8.51 ms → **4.09 ms**；一次救援遍两个相位约 17 ms → 约 8.2 ms。

### 为什么没有做「帧级增量缓存」

相邻两拍的分析窗高度重叠（2.35 秒窗、每拍只前进几百毫秒），看起来可以
按绝对位置缓存 FFT 只算新增帧。实际不行：

- 分析窗每拍前进的长度是采集包长（`until_query`），不是指纹跳距的整数倍；
- 窗内 PCM 是每拍独立重采样得到的（`shared_resample` 对滚动缓冲的当前内容
  重新多相滤波），重采样相位不跨拍守恒；
- 于是指纹帧网格相对**窗起点**而不是绝对时间线，相邻两拍的帧集合几乎不相交，
  按绝对位置缓存必然次次 miss。

要让缓存命中，就得把帧网格锚到绝对时间线（等价于把窗起点量化到 64 样本
栅格，约 1.45 ms），或者让重采样跨拍连续——两者都会**改变哈希本身**，
属于行为变更而不是纯优化。收益估算：快扫四相位的 FFT 约 3.4 ms/拍，
可省约 3.2 ms/拍，但需要接受哈希变化并重跑识别回归。作为后续实验项记录，
本轮不做。

### 验证

- 本地 `cargo fmt --check`、`cargo check --all-targets --locked` 通过；
  `cargo test --locked -- --test-threads=1`：**830 passed / 0 failed**
  （10 个测试目标，较上一段 +1，即上面那条逐位比对测试）。
- 未发版：`Cargo.toml` 仍是 2.35.4，没有新 tag。

## 整库查询的计票表与排序优化（2026-12-17，改动已提交，**尚未发版**）

### 实机热点

真实 trace（`/Users/mpeg/Downloads/hearclear-trace.jsonl` 中 v2.35.1/2/4
三个 pid 的 `perf.window` 明细）显示：一局 31 分钟里触发 **10 次**整库
`police_unified` 查询（`search windows 74 queries 10`），每次 `search_ms`
**614–794 ms**，单次 `anchors` 约 **128 万**（`anchors 12779444`，
`query 35604` 个查询哈希）。这不是识别决策问题，而是纯数据结构开销：
每行倒排都要在 SipHash 的 `HashMap<(i64,i64), usize>` 里做一次随机访问
插入，之后还要对全表键做一次稳定排序。

合成基准（release，350 万次插入 / 128 万键 / 384 万次查询）：

| 操作 | 现状（SipHash） | 改后 |
| --- | --- | --- |
| 计票表插入 | 462 ms | 191 ms（FxHash） |
| 计票表查询（合并票） | 270 ms | 64 ms（FxHash） |
| 1.28M anchor 排序 | 168 ms（`sort_by`） | 129 ms（`sort_unstable_by`） |
| 集合成员判断（3.5M） | 25 ms（std `HashSet<i64>`） | 4.3 ms（FxHashSet） |

### 改动

- `src/radio.rs`：新增 FxHash 风格的 `FxHasher`（`BuildHasherDefault`），
  把查询期纯内部的整数键表切过去：`upper`/`hits`（`VoteMap`/`HitMap`）、
  `cached` 倒排缓存、`keep`/`keep_tracks` 过滤集合、
  `elect_variant_votes` 的 `best`/`elected`、`rank_candidates` 的 `weights`。
  `counts`（只由查询哈希构成的小表）保持标准哈希。
- 迭代顺序本来就不保证（`RandomState` 每次进程随机播种），换哈希器不引入
  新的不确定性；下游比较器都是全序。
- `rank_candidates` 的排名排序改为 `sort_unstable_by`：比较器在
  `(score, votes, key)` 上是全序，`key` 是 map 键互不相同，稳定排序对结果
  没有影响，却要为 128 万项额外分配等大缓冲。排序结果逐项一致。
- 行为等价：未改动任何投票阈值、权重、排名比较或选举逻辑。

### 验证

- 本地 `cargo fmt --check`、`cargo check --all-targets --locked`、clippy
  （改动区域无新增警告）通过；
  `cargo test --locked -- --test-threads=1`：**830 passed / 0 failed**
  （10 个测试目标，与上一段持平，本段未新增测试，已有排序/投票测试覆盖）。
- 未发版：`Cargo.toml` 仍是 2.35.4，没有新 tag。

## 发布记录

- 分支：`main` 发布提交 `aea7828b970aa80ce7a1cb210084d3adc869d64c` 已同步至
  `task/audio-v2-v4`；annotated tag `v2.35.1`（tag 对象
  `fd0e3cab1805ac5b0857d05589322f605c705a16`）指向
  `aea7828b970aa80ce7a1cb210084d3adc869d64c`。本段发布记录提交不在 tag 内。
- 前序 v2.35.0 标签（提交 `06c81d83ef6e2946173c956c27052d2725f90a1e`）的 Windows tag CI
  （run `49768737615`）因 `src/plugin/overlay.rs:799` 的 Windows 专属编译错误失败，
  未产生 Release；该标签保留但未发布，v2.35.1 为修复后的正式发布。
- Windows tag 发布构建：run `49770718823`
  （https://github.com/mpegavi/HearClear/actions/runs/49770718823），success
  （created_at 2026-12-16T10:04:10Z，updated_at 2026-12-16T10:08:19Z），build 与 publish
  job 均 success。
- Release：https://github.com/mpegavi/HearClear/releases/tag/v2.35.1
  （published_at 2026-12-16T10:08:11Z），资产 `HearClear-v2.35.1-windows-x64.zip`
  （31,721,172 字节，sha256
  `a9007bbb9b56d6ff5e23bbb47ca61a22d8869de908ab582462b0464aa82cfd29`）。
  已通过认证 API 资产地址（`Accept: application/octet-stream`）下载复核：下载大小
  31,721,172 字节、sha256 与 Release API 报告的 `size` / `digest` 一致。
- 公开更新源 `hearclear-updates` 的 `version.json` 已更新为 2.35.1（commit
  `81534b3a510d`，2026-12-16T10:08:15Z，zip/size/sha256 与 Release 资产一致）；镜像
  Release `v2.35.1`（https://github.com/mpegavi/hearclear-updates/releases/tag/v2.35.1，
  published_at 2026-12-16T10:08:12Z）资产大小与 sha256 同样一致（镜像资产已通过认证 API
  下载复核，31,721,172 字节，sha256
  `a9007bbb9b56d6ff5e23bbb47ca61a22d8869de908ab582462b0464aa82cfd29`）。

### v2.35.2 发布记录

- 分支：`main` 发布提交 `dc1f90deedafd137a4daed1c045512e65185a515` 已同步至
  `task/audio-v2-v4`；annotated tag `v2.35.2`（tag 对象
  `6f8711777177df1b36db2a48b70dd9f93f17e4c3`）指向
  `dc1f90deedafd137a4daed1c045512e65185a515`。本段发布记录提交不在 tag 内。
- Windows tag 发布构建：run `49789594288`
  （https://github.com/mpegavi/HearClear/actions/runs/49789594288），success
  （created_at 2026-12-16T11:49:03Z，updated_at 2026-12-16T11:51:56Z），build 与 publish
  job 均 success。
- Release：https://github.com/mpegavi/HearClear/releases/tag/v2.35.2
  （published_at 2026-12-16T11:51:48Z），资产 `HearClear-v2.35.2-windows-x64.zip`
  （31,721,126 字节，sha256
  `e66f94f5041a19d3079de2400c7a165695cc18a4fa8500bb4fd9cb3d3db09488`）。
  已通过认证 API 资产地址（`Accept: application/octet-stream`）下载复核：下载大小
  31,721,126 字节、sha256 与 Release API 报告的 `size` / `digest` 一致。
- 公开更新源 `hearclear-updates` 的 `version.json` 已更新为 2.35.2（commit
  `4a6a3da5c053`，2026-12-16T11:51:52Z，zip/size/sha256 与 Release 资产一致）；镜像
  Release `v2.35.2`（https://github.com/mpegavi/hearclear-updates/releases/tag/v2.35.2，
  published_at 2026-12-16T11:51:49Z）资产大小与 sha256 同样一致（镜像资产已通过认证 API
  下载复核，31,721,126 字节，sha256
  `e66f94f5041a19d3079de2400c7a165695cc18a4fa8500bb4fd9cb3d3db09488`）。

### v2.35.3 发布记录

- 分支：`main` 发布提交 `fdc9e66a49ee6b392dc1bb8662ee6a949a909653` 已同步至
  `task/audio-v2-v4`；annotated tag `v2.35.3`（tag 对象
  `8cc69b1cd1c8a8ae9cd30ed0dd55cb7a568f998c`）指向
  `fdc9e66a49ee6b392dc1bb8662ee6a949a909653`。本段发布记录提交不在 tag 内。
- Windows tag 发布构建：run `49803002608`
  （https://github.com/mpegavi/HearClear/actions/runs/49803002608），success
  （created_at 2026-12-16T13:03:09Z，updated_at 2026-12-16T13:07:15Z），build 与 publish
  job 均 success。
- Release：https://github.com/mpegavi/HearClear/releases/tag/v2.35.3
  （published_at 2026-12-16T13:07:06Z，release id 484815761），资产
  `HearClear-v2.35.3-windows-x64.zip`（31,720,131 字节，sha256
  `dcfcd5224dcf993f8f7eeee3d83669c76691e3e310ca6b5630a1c15be5f881ea`）。
  已通过认证 API 资产地址（`Accept: application/octet-stream`）下载复核：下载大小
  31,720,131 字节、sha256 与 Release API 报告的 `size` / `digest` 一致。
- 公开更新源 `hearclear-updates` 的 `version.json` 已更新为 2.35.3（commit
  `bbc89b4eb1a76`，2026-12-16T13:07:11Z，zip/size/sha256 与 Release 资产一致）；镜像
  Release `v2.35.3`（https://github.com/mpegavi/hearclear-updates/releases/tag/v2.35.3，
  published_at 2026-12-16T13:07:08Z，release id 484815861）资产大小与 sha256 同样一致
  （镜像资产已通过认证 API 下载复核，31,720,131 字节，sha256
  `dcfcd5224dcf993f8f7eeee3d83669c76691e3e310ca6b5630a1c15be5f881ea`）。

### v2.35.4 发布记录

- 分支：`main` 发布提交 `a96351cb1c20dd03ca175bd18f6591adc68dd26d` 已同步至
  `task/audio-v2-v4`；annotated tag `v2.35.4`（tag 对象
  `29455eb7d00163177f10fc0d9e8fc421ea77d244`）指向
  `a96351cb1c20dd03ca175bd18f6591adc68dd26d`。本段发布记录提交不在 tag 内。
- Windows tag 发布构建：run `49806582803`
  （https://github.com/mpegavi/HearClear/actions/runs/49806582803），success
  （created_at 2026-12-16T13:21:47Z，updated_at 2026-12-16T13:24:38Z），build 与 publish
  job 均 success。
- Release：https://github.com/mpegavi/HearClear/releases/tag/v2.35.4
  （published_at 2026-12-16T13:24:30Z，release id 484840030），资产
  `HearClear-v2.35.4-windows-x64.zip`（31,720,423 字节，sha256
  `7c92d5b4c0da8f64fa85c9c091aa4d10fb0937672c9d9c614ac85d5e99a2665c`）。
  已通过认证 API 资产地址（`Accept: application/octet-stream`）下载复核：下载大小
  31,720,423 字节、sha256 与 Release API 报告的 `size` / `digest` 一致。
- 公开更新源 `hearclear-updates` 的 `version.json` 已更新为 2.35.4（commit
  `90b7216c922d`，2026-12-16T13:24:34Z，zip/size/sha256 与 Release 资产一致）；镜像
  Release `v2.35.4`（https://github.com/mpegavi/hearclear-updates/releases/tag/v2.35.4，
  published_at 2026-12-16T13:24:31Z，release id 484840103）资产大小与 sha256 同样一致
  （镜像资产已通过认证 API 下载复核，31,720,423 字节，sha256
  `7c92d5b4c0da8f64fa85c9c091aa4d10fb0937672c9d9c614ac85d5e99a2665c`）。

### v2.36.0 发布记录

- 分支：`main` 发布提交 `417050a13c2571ce5f54b7761f2023c8a2c0f0e1` 已同步至
  `task/audio-v2-v4`；annotated tag `v2.36.0`（tag 对象
  `78613ccbfce23c5009ddd4db0e54bf7814105dbd`）指向
  `417050a13c2571ce5f54b7761f2023c8a2c0f0e1`。本段发布记录提交不在 tag 内。
- 变更提交：设置界面 `a613b4b`、`80356e3`，构建警告修复 `fc209f0`。
- Windows 设置窗口测试（临时分支 `task/settings-ui-preview-test`，基于 `80356e3`，
  仅运行 `cargo test --locked --release --bin hearclear-setup --target x86_64-pc-windows-msvc`）：
  run `49866247897`，success，日志显示 `running 11 tests`、
  `test result: ok. 11 passed; 0 failed`。临时分支及 workflow 修改均已删除，未进入发布。
- Windows tag 发布构建：run `49868588670`
  （https://github.com/mpegavi/HearClear/actions/runs/49868588670），success
  （created_at 2026-12-16T18:11:27Z，updated_at 2026-12-16T18:15:43Z），build 与 publish
  job 均 success。
- Release：https://github.com/mpegavi/HearClear/releases/tag/v2.36.0
  （published_at 2026-12-16T18:15:36Z，release id 485251957），资产
  `HearClear-v2.36.0-windows-x64.zip`（31,745,532 字节，sha256
  `274bcd4f52db1767674438f254c34322e489d8eb18a4491a1fda3b5fce0b47f1`）。
  已通过认证 API 资产地址（`Accept: application/octet-stream`）下载复核：下载大小
  31,745,532 字节、sha256 与 Release API 报告的 `size` / `digest` 一致。
- 公开更新源 `hearclear-updates` 的 `version.json` 已更新为 2.36.0（commit
  `cdfb68d61690dd570345a1bc26e8ce1ea2da6066`，2026-12-16T18:15:40Z，zip/size/sha256
  与 Release 资产一致）；镜像 Release `v2.36.0`
  （https://github.com/mpegavi/hearclear-updates/releases/tag/v2.36.0，
  published_at 2026-12-16T18:15:37Z，release id 485252104）资产大小与 sha256 同样一致
  （镜像资产已通过认证 API 下载复核，31,745,532 字节，sha256
  `274bcd4f52db1767674438f254c34322e489d8eb18a4491a1fda3b5fce0b47f1`）。

### v2.36.1 发布记录

- 分支：`main` 发布提交 `16e95af5f1a4dcb827b79d250669d0c9fff69199` 已同步至
  `task/audio-v2-v4`；annotated tag `v2.36.1`（tag 对象
  `ff14f6629077b8b74f8775e42f0f719529f5e8a7`）指向
  `16e95af5f1a4dcb827b79d250669d0c9fff69199`。本段发布记录提交不在 tag 内。
- 本地验证：`cargo fmt --check`、`cargo check --locked --all-targets`、`cargo test --locked -- --test-threads=1`
  （832 passed / 0 failed，10 个测试目标）。
- Windows tag 发布构建：run `49882297637`
  （https://github.com/mpegavi/HearClear/actions/runs/49882297637），success
  （created_at 2026-12-16T19:16:36Z，updated_at 2026-12-16T19:19:54Z），build 与 publish
  job 均 success。
- Release：https://github.com/mpegavi/HearClear/releases/tag/v2.36.1
  （published_at 2026-12-16T19:19:45Z，release id 485334471），资产
  `HearClear-v2.36.1-windows-x64.zip`（31,749,226 字节，sha256
  `83784bee16e20b03eb1e7242a3eedce7eda89f0aeb1f5c224c5b0d266e71889b`）。
  已通过认证 API 资产地址（`Accept: application/octet-stream`）下载复核：下载大小
  31,749,226 字节、sha256 与 Release API 报告的 `size` / `digest` 一致。
- 公开更新源 `hearclear-updates` 的 `version.json` 已更新为 2.36.1（commit
  `ef483631a2a372577556b41422621da80c6606c4`，2026-12-16T19:19:50Z，zip/size/sha256
  与 Release 资产一致）；镜像 Release `v2.36.1`
  （https://github.com/mpegavi/hearclear-updates/releases/tag/v2.36.1，
  published_at 2026-12-16T19:19:46Z，release id 485334563）资产大小与 sha256 同样一致
  （镜像资产已通过认证 API 下载复核，31,749,226 字节，sha256
  `83784bee16e20b03eb1e7242a3eedce7eda89f0aeb1f5c224c5b0d266e71889b`）。

### v2.36.2 发布记录

- 分支：`main` 发布提交 `505a49918d982f3a7f189425499ee579041ea2f6` 已同步至
  `task/audio-v2-v4`；annotated tag `v2.36.2`（tag 对象
  `cb637bd3e92c5e270c9653f1930552d098c30f2b`）指向
  `505a49918d982f3a7f189425499ee579041ea2f6`。本段发布记录提交不在 tag 内。
- 内容：`historical` 位置槽位（role=last_seen 等）改显示「最后目击位置：…」，不再与已知地点
  老化后的「最后已知位置：…」同名；笼统 `mode=vehicle` 且点名具体载具类别的通报
  （如「开着一辆拖拉机」）按换车处理，旧型号/年代/颜色作废（对齐 Veyra 2.2.5
  `_mobility` 的替换语义）。
- 本地验证：`cargo fmt --check`、`cargo check --locked --all-targets`、`cargo test --locked -- --test-threads=1`
  （834 passed / 0 failed，10 个测试目标）。
- Windows tag 发布构建：run `49946349951`
  （https://github.com/mpegavi/HearClear/actions/runs/49946349951），success
  （created_at 2026-12-17T00:58:31Z，updated_at 2026-12-17T01:02:55Z），build 与 publish
  job 均 success。
- Release：https://github.com/mpegavi/HearClear/releases/tag/v2.36.2
  （published_at 2026-12-17T01:02:45Z，release id 485676402），资产
  `HearClear-v2.36.2-windows-x64.zip`（31,747,283 字节，sha256
  `9091c5b32e820a3077d4abf6544fd260ff4af1282ec34f57e979da897d803671`）。
  已通过认证 API 资产地址（`Accept: application/octet-stream`）下载复核：下载大小
  31,747,283 字节、sha256 与 Release API 报告的 `size` / `digest` 一致。
- 公开更新源 `hearclear-updates` 的 `version.json` 已更新为 2.36.2（commit
  `23aa58239bab4fa10c67e255f44ca487b86746eb`，2026-12-17T01:02:51Z，zip/size/sha256
  与 Release 资产一致）；镜像 Release `v2.36.2`
  （https://github.com/mpegavi/hearclear-updates/releases/tag/v2.36.2，
  published_at 2026-12-17T01:02:47Z，release id 485676455）资产大小与 sha256 与 API
  报告一致（31,747,283 字节，sha256
  `9091c5b32e820a3077d4abf6544fd260ff4af1282ec34f57e979da897d803671`）。

### v2.36.3 发布记录

- 分支：`main` 发布提交 `c9e2fbc04f96dc971111de2777999e32686265c6` 已同步至
  `task/audio-v2-v4`；annotated tag `v2.36.3`（tag 对象
  `dc5444f568b8bdcdd7499b1a7965e10481fae709`）指向
  `c9e2fbc04f96dc971111de2777999e32686265c6`。本段发布记录提交不在 tag 内。
- 内容：方向与载具配对的候选限定为 `travel_direction` 槽位。案发地等地点自带 `direction`
  时不再被整行并进载具行（「事发地」从卡面消失）。
- 本地验证：`cargo fmt --check`、`cargo check --locked --all-targets`、`cargo test --locked -- --test-threads=1`
  （835 passed / 0 failed，10 个测试目标）。
- Windows tag 发布构建：run `49955024668`
  （https://github.com/mpegavi/HearClear/actions/runs/49955024668），success
  （created_at 2026-12-17T01:56:48Z，updated_at 2026-12-17T02:00:06Z），build 与 publish
  job 均 success。
- Release：https://github.com/mpegavi/HearClear/releases/tag/v2.36.3
  （published_at 2026-12-17T02:00:00Z，release id 485719794），资产
  `HearClear-v2.36.3-windows-x64.zip`（31,747,187 字节，sha256
  `5bf1b5656d41765519cbdbec2b10a99ecc9df89eb9e560dc3f887add70fe7549`）。
  已通过认证 API 资产地址（`Accept: application/octet-stream`）下载复核：下载大小
  31,747,187 字节、sha256 与 Release API 报告的 `size` / `digest` 一致。
- 公开更新源 `hearclear-updates` 的 `version.json` 已更新为 2.36.3（commit
  `e541520663e246e6509ce06c123778062d4f019c`，2026-12-17T02:00:04Z，zip/size/sha256
  与 Release 资产一致）；镜像 Release `v2.36.3`
  （https://github.com/mpegavi/hearclear-updates/releases/tag/v2.36.3，
  published_at 2026-12-17T02:00:01Z，release id 485719833）资产大小与 sha256 与 API
  报告一致（31,747,187 字节，sha256
  `5bf1b5656d41765519cbdbec2b10a99ecc9df89eb9e560dc3f887add70fe7549`）。

### v2.36.4 发布记录

- 分支：`main` 发布提交 `7c70eeb040cad710e8144e546f4c26eb772e219e` 已同步至
  `task/audio-v2-v4`；annotated tag `v2.36.4`（tag 对象
  `77b6bbda86fa8a010e80ea0fca1fa8e965f6e4ae`）指向
  `7c70eeb040cad710e8144e546f4c26eb772e219e`。本段发布记录提交不在 tag 内。
- 内容：轮次开启改为比对播报内容——阶段状态与等级、目视状态、案发地点与已有事实一致的
  重播只作普通更新，不再清空整张卡（实机曾出现同一句「区域警戒」重播后卡面只剩标题）。
- 本地验证：`cargo fmt --check`、`cargo check --locked --all-targets`、`cargo test --locked -- --test-threads=1`
  （836 passed / 0 failed，10 个测试目标）。
- Windows tag 发布构建：run `49958664025`
  （https://github.com/mpegavi/HearClear/actions/runs/49958664025），success
  （created_at 2026-12-17T02:22:03Z，updated_at 2026-12-17T02:25:51Z），build 与 publish
  job 均 success。
- Release：https://github.com/mpegavi/HearClear/releases/tag/v2.36.4
  （published_at 2026-12-17T02:25:43Z，release id 485741383），资产
  `HearClear-v2.36.4-windows-x64.zip`（31,748,402 字节，sha256
  `4ef0fd478fedb1660748611033aedcc554b6bcc20bb4874d2cd7e334b199994e`）。
  已通过认证 API 资产地址（`Accept: application/octet-stream`）下载复核：下载大小
  31,748,402 字节、sha256 与 Release API 报告的 `size` / `digest` 一致。
- 公开更新源 `hearclear-updates` 的 `version.json` 已更新为 2.36.4（commit
  `4282a8833dbbde98a9e9f1f7a22e9ac6d8198adf`，2026-12-17T02:25:47Z，zip/size/sha256
  与 Release 资产一致）；镜像 Release `v2.36.4`
  （https://github.com/mpegavi/hearclear-updates/releases/tag/v2.36.4，
  published_at 2026-12-17T02:25:45Z，release id 485741428）资产大小与 sha256 与 API
  报告一致（31,748,402 字节，sha256
  `4ef0fd478fedb1660748611033aedcc554b6bcc20bb4874d2cd7e334b199994e`）。
