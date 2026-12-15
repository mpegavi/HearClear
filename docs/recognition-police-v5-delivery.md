# HearClear V5 识别调度与警情回放整改交付记录

基线：分支 `task/audio-v2-v4`，HEAD `4a6987b`，版本 2.20.0。
方案：`/Users/mpeg/Downloads/HearClear_v2.20.0_识别调度与警情回放整改方案_V5.txt`。
本记录只描述仓库中已经实现并实测的内容；未完成或缺少外部素材的项明确标为
PARTIAL / BLOCKED / NOT_RUN，不把空事件或合成离线结果冒充专项验收。

## 1. E01–E14 逐项状态

| 项 | 状态 | 源码位置与说明 |
|---|---|---|
| E01 | 已实现 | `src/discovery_scheduler.rs`：`SearchTask`/`SearchResult` 单一信封，`generation`/`serial`/`payload`、每类 1 在途 + 1 待办 + 1 结果，替换/取消/过期/消费时释放 Arc；生命周期计数守恒。 |
| E02 | 已实现 | 同上 + `src/radio.rs`：`cancel`/`reset_epoch`/`bump_config_version` 递增 generation，取消在途仍占物理槽直到匹配 token 回执/`abandon`；Startup 只在 `analyze` 正式提交锚点时取消一次。 |
| E03 | 已实现 | 单一锁内 submit 事务、`wait_take_where` 条件变量阻塞、`poll_where` 非破坏查看、`RunGuard` 异常释放、有界 payload 邮箱。 |
| E04 | PARTIAL | `Discovery::poll` 按 `Published.view` 路由；`CaptureFormat` 加入 `channel_mask`/`mix_version` 并进入 `layout_id`，同视图数掩码变化重置采集段；`plugin/mod.rs` Windows 路径已透传（macOS 未编译验证）。仍未完成跨视图临时 Top 池/完整多视图候选裁决明细。 |
| E05 | 已实现 | `src/radio.rs` 拆分 `can_extract_bandpass()` 与 `can_confirm_waveform()`，`discover_rescue` 无波形库时仍可达带通提取，最终确认仍只在 owner 侧。 |
| E06 | 已实现 | 未锁定 NPC Completion/Precision 均走 `NpcNormal` 异步；`completion_startup`/`set_completion_startup` 对照开关；同步 fallback 按 `config.interval` 限频。 |
| E07 | 已实现 | NPC 主 worker（排除 `NpcStartup`）与独立 `startup_thread`（只跑 `NpcStartup`）；Police 主 worker（排除 `PoliceRescue`）与 `rescue_thread`；Drop join 全部线程。`e07_npc_normal_and_startup_have_separate_workers` 与真实线程阻塞测试验证隔离。 |
| E08 | 已实现 | 预备拒绝不再提前取消 Startup；仅首次正式锚定提交取消；worker 不可用时限频同步回退。 |
| E09 | 已实现 | `kind_busy` 暴露 Fast 忙；Rescue 仅在 Fast 结算且无提名或主路稳定/第二路空缺且有竞争者时请求；`police_rescue_window` 同窗限一次；Rescue 预算独立。 |
| E10 | 已实现（主路裁决仍由序列决定） | 已实现：Sequence feed 同窗去重与旧/超 TTL feed 拒绝（`sequence_feed_admissible`、`last_sequence_feed`）；`ResidualOutcome` 绑定 epoch/window/view/main track/variant/id/position/deadline 且按自身时限拒绝旧结果；Scheduler 结果槽只消费一次；benchmark 评分将重复确认单列 `duplicate_publish` 而非新增 TP；主路/第二路按 occurrence 身份（同录音/variant + `LANE_MERGE_SECONDS` 内 origin）去重，不同位置真实重播允许新实例；第二路过期按自身 `lane_end` 释放；警频每拍都消费 Rescue 结果（Fast 有提案时 Rescue 候选作为第二路提名，不饿死结果槽）；**统一候选池**：`CandidatePool`/`CandidateSource`/`Radio::pool_push` 把 Sequence、Fast、Rescue、Residual、Stream 五路提名汇到同一处按 occurrence 去重，`Radio::adjudicate_second_lane` 按 `LANE_VERIFY_LIMIT` 逐个过声学门，第一个站得住的登记为第二路提案，由 `commit_lane` 与主路一起裁决车道；诊断 `CandidateStats` 记录 fast/rescue/residual/stream/duplicate/view/expired/budget/verified/verify_failed/main_chosen/second_published/second_rejected/facts。仍未做：主路本身也改由候选池统一裁决（主路仍由 `Sequence` 决定，保持上游 `police_sequence.py` 的主路径）。 |
| E11 | PARTIAL | 已实现：`SearchKind` 拆分 `max_queue_wait_ms`/`max_compute_ms`/`hard_deadline_ms`（Fast/NpcNormal 100+150ms、Rescue 100+100ms、Startup 50+50ms）；`take_eligible` 队列等待超时丢弃并计 `expired_pending/budget_skipped`；worker 计算预算取剩余硬截止与 `max_compute_ms` 最小值；`overload_stage()` Normal/Degraded/Recovery 进入诊断；Rescue/残差扫描合作式预算检查。未实现：全检查点和 RSS/CPU 指标采集。 |
| E12 | 已实现（不含 30 分钟长跑） | 见下节测试清单；包括真实 OS 线程隔离 T13/T14/T19、T24 双截止/过载恢复/epoch、T12/T18/T23、任务轨迹导出。未运行真实 30 分钟线程 soak，`v5_thread_stress.csv` 未生成。 |
| E13 | 工具已实现；真实音频 BLOCKED | `src/benchmark.rs::manifest` 解析 V5 单样本/数组/`{"samples":[...]}`，校验 channel/interval/sha256/tolerance/queue_depth；`hearclear-check --manifest` 逐样本校验文件 hash、按 manifest 真值调用生产 `replay::replay`（并发路径），缺文件标 `blocked` 且非零退出，输出 `v5_manifest_results.jsonl`、`v5_recognition_comparison.csv`、`audio_manifest.json`。仓库没有标注的真实 NPC/警频/游戏录音素材，故 A/B/C 组真实音频验收为 BLOCKED。 |
| E14 | 已实现（Windows 显示 BLOCKED） | 真实 2.2GB police metadata Catalog 回放 35 夹具事件并生成 before/after/可读产物；新增 P01–P16 测试；修复 P14：`Heading.headline_at` 区分标题事件时间与整卡最后报告时间，后续无关 appearance 不再刷新标题时间。Windows 实机显示/启动日志未验证（本机 macOS）。 |

## 2. 关键修复补充

- **P14 警情卡标题时间**：`src/police_status/composer.rs` 的 `Heading` 新增
  `headline_at`；`compose` 对标题时间使用 `TimeKind::LastObservation`（事件时间），
  整卡 `last_report_at` 保持报告时间，`last_effective_report_at` 语义不变。
- **E13 重复发布**：`MultiScore` 新增 `duplicate_publish`；同一 occurrence 已被
  匹配后的再次确认不再增加 `correct`，单独计入重复发布。
- **E07 线程拓扑**：`Discovery::startup_thread` 独立运行 `NpcStartup`，主 NPC
  worker 过滤 `NpcStartup`；Drop 时 join。既有 `rescue_thread` 保持 Police 独立。
- **E10 序列 feed**：`sequence_feed_admissible(last, feed_time, now)` 要求
  `now - feed_time <= POLICE_SEQUENCE_ARRIVAL_TTL` 且严格大于上次 feed 时间；
  `Radio::reset` 清空状态。
- **E11 过载分级**：`Scheduler::overload_stage()` 与 `detail()` 的
  `stage normal|degraded|recovery` 由近期预算跳过/超时与恢复窗口计算。
- **E13 manifest CLI**：`hearclear-check --manifest <file> [--root <GameSub>]
  [--language zh-Hans|zh-Hant] [--artifacts <dir>] [--pace ...] [--npc-mode ...]
  [--concurrency ...] [--queue-depth ...]`；样本字段覆盖命令行默认值；相对路径
  相对 manifest 目录解析；scorer 位置容差固定 0.2 秒并在 manifest 中校验。
- **E10 统一候选池与第二路裁决**（`src/radio.rs`）：
  - `CandidateSource { Fast, Rescue, Residual, Stream, Sequence }` 标每条提名的来源；
    `CandidatePool` 是这一窗的候选集合；`Radio::pool_push` 按 occurrence 身份去重
    （同一录音/variant 且 origin 差 ≤ `LANE_MERGE_SECONDS` 视为同一实例，重复计入
    `candidates.duplicate`）。
  - `Radio::adjudicate_second_lane` 把池里除主路外的候选逐个交给 owner 侧复核
    （`directed(..., Standard::Base)` → `landmark_only` 兜底），最多复核
    `LANE_VERIFY_LIMIT`(=2) 个，第一个通过的登记为这一窗的第二路提案；候选阶段
    不发布任何警情事实，车道规则与事实写入仍由 `commit_lane` 与主路一起裁决。
  - 提案来源的分布：序列结论按配对规则进池（确认配确认、续接配续接），Fast /
    Rescue 提名按 `Polled.source` / `Polled.partner_source` 分开记账，残差提名走
    `CandidateSource::Residual`，会话流式提名走 `CandidateSource::Stream`。
  - 诊断 `WindowDiagnostics.candidates`（`CandidateStats`）：fast/rescue/residual/
    stream/duplicate/view/expired/budget/verified/verify_failed/main_chosen/
    second_published/second_rejected/facts；警频报告尾部以 `cands …` 打印。
    实测（`v5_second_lane_candidates.jsonl`，合成双路叠加音频）：`duplicate` 随
    重复提名累积、`budget` 随搜索线程的派发预算跳过累积、`expired` 随结论寿命
    耗尽累积，说明记账不是空转；这一窗 `second_published` 为 0 是预期结果——
    `second_rejected` 才是要盯的数。
    `view` 为「结论被别的视图占在结果槽里」而空拍的次数，`expired` 合并 owner 侧
    候选过期与调度器作废结论，`budget` 为调度器累计超预算跳过派发的增量。

## 3. 实测命令与结果（2026-12-15，macOS）

- `cargo fmt --check`：PASS（exit 0）。
- `cargo check --all-targets`：PASS（0 warning，exit 0）。
- `cargo test`：PASS，exit 0，全部套件：
  - lib：**669 passed / 0 failed / 0 ignored**
  - hearclear-check：4 passed
  - hearclear-index：0
  - hearclear-setup：9 passed
  - tests/fixture.rs：1 passed
  - tests/music_pack_install.rs：1 passed
  - tests/npc_discovery.rs：1 passed
  - tests/police_discovery.rs：1 passed
  - tests/police_pack_install.rs：1 passed
  - doc tests：0
- `cargo test --lib v5_radio_tests`：18 passed（T11/T12/T13/T16/T17/T18/T20/T21/T22/T23/C01/E07 + 第二路 occurrence / Rescue 结果消费 / 统一候选池去重与来源计数 / 第二路裁决把主路挡在外面 / 第二路提案未过联合拟合计为拒绝 / 真实双路回放导出候选计数产物）。
- `cargo test --lib v5_tests`：14 passed（T01–T05/T07–T10/T13/T14/T19/T24 + 任务轨迹导出）。
- `cargo test --lib police_status::tests::p`：15 passed（P01–P16，P13/P14 合并）。
- `HEARCLEAR_POLICE_METADATA=/Users/mpeg/Develop/ai/ai-gta6-hud/police-db/police-metadata.sqlite cargo test --lib scheduler_simulation`：17 passed（S01–S17）。
- 真实警情回放测试 `real_catalog_replay_trace_exports_before_after_snapshots`
  使用真实 metadata Catalog 与生产 `Status::observe/display_card` 通过，生成以下
  文件（通过 `HEARCLEAR_POLICE_METADATA_HASH=skip` 可跳过重复哈希）。

## 4. 真实产物（`artifacts/`）

- `police_replay_before.jsonl`：41 行（35 事件提交前快照 + 时间推进步骤）。
- `police_replay_after.jsonl`：41 行（35 事件 + +20/+60/+120/+180/+300/+600 秒）。
- `police_replay_readable.txt`：162 行完整可读卡片文字与时间。
- `v5_police_logic_cases.jsonl`：15 行 P01–P16 实际测试结果。
- `v5_scheduler_before.jsonl`：109 行，来自 HEAD `4a6987b` 临时 worktree 的
  `scheduler_simulation` 真实运行。
- `v5_scheduler_after.jsonl`：110 行，来自当前代码 `scheduler_simulation` 运行。
- `v5_task_trace.jsonl`：19 行，来自当前生产 `Scheduler` 的
  submit/take/publish/cancel 事件，含 `kind/window/view/token`。
- `audio_manifest.json`：明确 `status: BLOCKED`、`samples: []`、缺失组和获取方式，
  不把合成离线结果当 E13 验收。
- `v5_second_lane_candidates.jsonl`：57 行，来自真实 `Stream::push` 警频回放
  （两条警频叠加的合成音频、换采样网格、加噪声地板），每窗一行
  `Radio::diag.candidates` 的真实计数：fast/rescue/residual/stream/duplicate/
  view/expired/budget/verified/verify_failed/main_chosen/second_published/
  second_rejected/facts 与当时的 `partner`、`lane_proposals`。
- `v5_test_summary.json`：上述命令与套件结果、逐项状态、BLOCKED/NOT_RUN 清单。
- `npc_masking_*.json`、`police_schedule_*.json`：原 V4 空事件占位已替换为明确的
  BLOCKED 说明，避免被误读为通过。

## 5. 未完成项 / 限制（如实列出）

- **E04**：跨视图临时 Top 池与完整多视图候选裁决/诊断明细仍为 PARTIAL；Windows
  采集 `channel_mask` 透传未在本机编译验证。
- **E10**：统一候选池与第二路裁决已实现（含来源去重、预算受限的复核、诊断计数）。
  仍未做：主路本身也改由候选池统一裁决——主路仍由 `Sequence` 决定，保持上游
  `police_sequence.py` 的主路径。
- **E11**：未采集完整 RSS/CPU/每阶段分位数指标，合作式检查点未覆盖所有 FFT 路径。
- **E12**：真实 30 分钟线程 soak / `v5_thread_stress.csv` 未运行；T15 由现有
  Stream/模式回归测试与 P/NPC 测试覆盖，未新增单独长流断言。
- **E13**：缺标注真实音频素材，A01–C04 真实回放验收 BLOCKED；需要用户提供合法
  资源后按 `hearclear-check --manifest` 重跑，才能给召回/首句延迟/SNR 结论。
- **E14**：Windows 实际显示截图、启动日志、性能统计（`artifacts/windows_validation/`）
  BLOCKED（当前为 macOS 环境）。

## 6. 发布

- 版本 `v2.21.0`（`Cargo.toml` / `Cargo.lock`），发布说明 `docs/releases/v2.21.0.md`。
- Windows CI 由 tag `v2.21.0` 触发（`.github/workflows/build-windows.yml`），产物
  `HearClear-v2.21.0-windows-x64.zip`，并在有 `UPDATE_TOKEN` 时镜像到公开更新源。
- 本节 CI / Release 证据待 tag 推送后回填：run id、status、Release 链接与资产大小。
