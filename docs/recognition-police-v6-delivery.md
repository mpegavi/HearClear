# HearClear v2.22.0 V6 专项改进交付记录（第 1 批 + 显示修复）

依据：`/Users/mpeg/Downloads/HearClear_v2.21.0_实机日志专项改进方案_V6.txt`（G01～G12），
基线日志：`/Users/mpeg/Downloads/hearclear-82b7e32f6bec.log`（L21，178 行，每频道 40 组诊断）。

本记录覆盖**第 1 批：G01 / G03 / G06 + L21 旧版本基线**，以及用户追加要求的
**警情卡显示修复与完整性审计（G09 颜色本地化 + G10 标题/历史前缀 + 渲染端折行/人物块修复）**。
G02/G04/G05/G07/G08/G11/G12 尚未实现，如实标记为 `NOT_RUN`。
本批改动已随 `v2.22.0` 提交、合并并打 tag 发布（见 §8）。

## 1. 状态总表

| 编号 | 状态 | 说明 |
| --- | --- | --- |
| G01 | PASS | 调度器真实单调时钟耗时（queue/compute/end-to-end）、256 样本环形缓冲、P50/P95/P99/last/max/n（无样本为 NA）；9 类 SkipReason 结算；区间增量与累计对账；PCM 字节 high_water；锁等待统计；`Discovery::detail` 输出真实 `search_ms` 与 per-kind 明细；`Stream::session_header` 记录版本/build/采集格式/有效视图/NPC 开关/预算/资源提示。 |
| G03 | PASS | worker 侧 `worker_diag: Arc<Mutex<WindowDiagnostics>>` 聚合，不依赖 owner poll；移除 owner 端重复 merge；`search_npc` 输出 gate/rank(top1,top2,margin,pos)/endpoints/scope/ref_missing/rescue/last rescue/rejects 样本。未覆盖子项见 §6。 |
| G06 | PASS | 静音边沿状态机 `quiet_latched`；同段静音只做一次 `ResetReason::Quiet` 声学重置；`reset` 拆分为 `reset(reason)`（不含 `forget_shared`）与 `reset_capture(reason)`（真采集/格式/初始化，含 `forget_shared`）；记录 reset 原因/epoch/quiet_ms/cache/facts 按区间增量输出；Stream::reset 标记清事实。 |
| G02 | NOT_RUN | 后续批次 |
| G04 | NOT_RUN | 后续批次 |
| G05 | NOT_RUN | 后续批次 |
| G07 | NOT_RUN | 后续批次 |
| G08 | NOT_RUN | 后续批次（逐实例事实追踪/ObserveOutcome/结束边界未做） |
| G09 | PASS（代码+跨平台测试+真实元数据全量扫描；Windows 实机截图 BLOCKED） | 集中颜色枚举 `src/police_status/color.rs`（67 条映射，覆盖真实 metadata 全量扫描得到的 58 个 colorKey，覆盖率 58/58，0 未覆盖）；`brightly colored`→`亮色`；中文 label 优先；key 大小写/空格/连字符/冠词归一；车型已含颜色不重复（含深/浅修饰替换基础色，避免「深蓝色蓝色轿车」）；未知颜色不猜色、中文卡面省略颜色词但事实原始值保留；衣着颜色同样本地化并在已含颜色时不再前置。扫描证据 `artifacts/v6/color_metadata_coverage.csv`（1,112,209 行）。 |
| G10 | PASS（代码与跨平台测试；Windows 实机截图 BLOCKED） | 有可见有效人物/载具特征时标题简化为「区域警戒」，无可见特征仍「区域警戒 · 目标特征未知」；历史前缀统一 `with_historical_prefix`，历史威胁去掉多余「通报」（输出「上次通报：持械」）；Tone 保持现有 Historical 策略；未改 TTL/事实生命周期；修复渲染端折行重复与人物块整块丢行（见 §6.2）。 |
| G11 | NOT_RUN | 后续批次 |
| G12 | NOT_RUN | 后续批次（真实音频/30 分钟 soak/Windows 实机依赖缺失） |

平台/环境限制：
- Windows 插件改动（`src/plugin/mod.rs`：启动写 session header、日志轮转后补写 header；`src/plugin/overlay.rs`：折行去重、人物块渲染）为 `#[cfg(windows)]`，在 macOS 主机上**无法编译运行 → 本机运行时 BLOCKED**；已由 Windows CI 编译（tag 发布构建）并在 `workflow_dispatch` 运行全部 Windows lib 测试（run 49547500408：700 passed / 0 failed，含 3 个新增渲染测试）。实机截图验收仍待 Windows 实机完成。
- 真实同源音频矩阵、30 分钟稳定性 soak、Windows 实机显示验收：缺素材/环境 → **BLOCKED**（未伪造任何结果）。

## 2. 修改文件与函数

- `src/discovery_scheduler.rs`
  - `SkipReason` 拆分为 9 项：`QueueTimeout / HardDeadlineBeforeStart / ComputeBudget / PartialBudget / Cancelled / InvalidIdentity / ReplacedPending / WorkerError / NoCandidateComplete`。
  - 新增 `TimingSummary`、`TimingTracker`（256 样本环形缓冲，区间/累计）、`KindDelta`、`KindTiming`。
  - `KindState`/`KindReport` 增加结算计数（finished_full/partial、has_candidate、no_candidate_complete 及各 reason）、queue/compute/e2e 计时、PCM pending/inflight/high_water、`has_result`、`delta()`、`timing()`。
  - `Inflight` 增加 `enqueued_at`、`pcm_bytes`；`Scheduler::lock()` 统计锁等待；`submit`/`take_eligible`/`publish_inner`/`abandon`/`cancel`/`stop`/`reset_epoch`/`bump_config_version` 统一单次结算。
  - `Scheduler::report_interval`、`timing`、`lock_wait_ns`、`detail()` per-kind 扩展。
  - 测试：`g01_tests`（3 个新用例 + `v6_export_task_trace_and_worker_timing` 产物导出用例）。
- `src/radio.rs`
  - `ResetReason`、`ResetCounts`、`ResetEvent`；`Radio` 增加 `quiet_latched`、`audio_time`、`reset_counts`、`reset_reported`、`last_reset`；删除 `search_diag`。
  - `Radio::analyze` 静音分支边沿化；`reset(reason)`、`reset_capture(reason)`、`reset_segment(reason, clear_shared_cache)`、`mark_facts_cleared`；`Stream::reset_acoustic_segment`、`Stream::reset` 调用拆分。
  - `discovery_loop` 接收 `worker_diag` 并在 worker 完成时归档；`Discovery::worker_diag_snapshot`、`Discovery::detail` 真实耗时与 per-kind/结算/区间输出。
  - `poll_discovery` 不再 merge 诊断（防双计）；`take_diagnostics` 输出 NPC gate/rank/scope/refbank/reject 样本与 reset 区间增量；`Stream::session_header`。
  - `WindowDiagnostics` 新增 NPC rank/scope/refbank/reject 字段与 `note_npc_reject`。
  - `Stream` 新增 `offline_replay` 标记（`set_offline_replay`），离线回放不按墙钟误判实时过载降频；`src/benchmark.rs` 的串行/并发基准回放统一设置，消除全量并行测试负载下 `benchmark::replay_tests::a_concurrent_replay_scores_what_the_serial_one_scores`（偶发 8 vs 9）与 `a_live_replay_scores_the_same_instances` 的结果不一致。
  - 测试：`g06_tests`（6 个用例，含 reset 日志区间断言与产物导出）、`g01_g03_tests`（3 个用例）。
- `src/plugin/mod.rs`（cfg(windows)，本机未编译）
  - 新增 `SESSION_HEADER`；ChannelWorker 在 resource ready 后记录 `session header: ...`；日志轮转后补写简版 header。
- `src/plugin/overlay.rs`（cfg(windows)，本机未编译；Windows CI run 49547500408 已编译并运行全部 lib 测试通过）
  - `CardText::measure_spans`：折行 `flush_run` 后清空 `buffer`/`buffer_width`，修复后续行把整段旧文本重复写入的问题（截图「上次通报：区域警戒 · 已掌握目标特征」重复两行的根因）。
  - `CardLayout::measure`：将 `BlockKind::People` 统一处理——先渲染 `block.lines`（人数/身份等摘要），再按 `Layout::PeopleGrid` 且双列宽度足够时双列渲染；其余（单人、多人、窄屏回退）单列渲染每个人名与全部事实行，修复实机截图里人物情况整块不显示的问题。空人名双列行不再占位。
  - 测试：`wrapped_spans_do_not_repeat_earlier_text`、`a_single_person_block_draws_summary_name_and_fact_lines`、`a_two_person_grid_keeps_summary_and_both_people`。
- `src/police_status.rs`（警情卡显示轮）
  - `traits_known`：载具特征要求可见的 model/vehicleClass 或可本地化颜色，未知颜色不算有效特征。
  - legacy `card()` 与生产 `composer::heading` 的 heat 标题统一简化规则。
  - 新增 `g09_*` / `g10_*` 测试（颜色映射、未知色、历史威胁前缀、整卡无重复颜色/前缀、L21 卡片 before/after 产物导出）。
- `src/police_status/composer.rs`
  - `vehicle_text_pieces`：载具颜色经 `color::localize_color` 本地化，未知色省略显示；型号已含颜色去重；深/浅修饰色替换车型中的基础色。
  - `person_text`：衣着颜色经同一映射（未知保留原值回退），已含颜色不重复前置。
  - `with_historical_prefix`：标题（`heading` 的 stale 分支）与正文（`aged_line`）统一单前缀保护。
  - `aged_line`：Threat 历史化时去掉重复的「通报」前缀。
  - `heading`：有可见特征时标题为「区域警戒」，否则「区域警戒 · 目标特征未知」。
- `src/police_status/color.rs`（新增）：颜色规范 key 归一、枚举表、未知颜色诊断键、单元测试。
- 新增生成脚本：
  - `scripts/v6_export_baseline.py` → `artifacts/v6/log_baseline.json`
  - `scripts/v6_export_tests.py` → `artifacts/v6/test_summary.json`
  - 产物导出测试（设置 `HEARCLEAR_V6_ARTIFACTS_DIR`）→ `task_trace.jsonl`、`worker_timing.csv`、`g06_quiet_reset.txt`

## 3. 实际执行的命令与退出码

| 命令 | 退出码 | 结果 |
| --- | --- | --- |
| `cargo fmt --check` | 0 | PASS（1.842s） |
| `cargo check --all-targets` | 0 | PASS（12.105s，无 warning/error） |
| `cargo test -- --test-threads=1` | 0 | PASS：711 通过，0 失败（197.775s，10 suites，含 G01/G03/G06、警情卡 G09/G10 及既有集成/二进制/文档测试；`src/plugin` 的 3 个 Windows 渲染测试本机不编译，未计入。并行全量测试的 CPU 抢占下基准回放测试偶发异步结果到达时机差异，发布证据以单线程稳定运行为准） |
| Windows CI `workflow_dispatch` run `49547500408`（`975b899`） | 0 | PASS：`cargo build --locked --release --target x86_64-pc-windows-msvc` 成功；`cargo test --locked --release --lib --bin hearclear-setup --target x86_64-pc-windows-msvc` lib 700 passed / 0 failed，bin 10 passed / 0 failed；含 3 个新增渲染测试；release 构建余 1 个既有 `pending` 警告 |
| `cargo test --lib g06_` | 0 | 6 passed |
| `HEARCLEAR_V6_ARTIFACTS_DIR=artifacts/v6 cargo test --lib v6_export` | 0 | 1 passed，导出 task_trace/worker_timing |
| `python3 -I scripts/v6_export_baseline.py /Users/mpeg/Downloads/hearclear-82b7e32f6bec.log artifacts/v6/log_baseline.json` | 0 | 写出基线 JSON |
| `python3 -I scripts/v6_export_tests.py artifacts/v6/test_summary.json` | 0 | 写出测试汇总（fmt/check/test 退出码 0） |
| `HEARCLEAR_POLICE_METADATA=…/police-db/police-metadata.sqlite cargo test --lib real_catalog -- --test-threads=1` | 0 | PASS：2 passed（35 条真实 Catalog 回放 + before/after 快照导出，154.59s） |
| `HEARCLEAR_POLICE_METADATA=…/police-db/police-metadata.sqlite cargo test --lib s17_real_police_card_survives_time_advances -- --test-threads=1` | 0 | PASS：1 passed |
| `python3 -I scripts/v6_scan_metadata_colors.py …/police-db/police-metadata.sqlite artifacts/v6/color_metadata_coverage.csv` | 0 | PASS：1,112,209 行，58/58 colorKey 已覆盖，0 未覆盖（51.8s） |

注：`cargo test -- --test-threads=1` 的实际逐用例状态已写入 `artifacts/v6/test_summary.json`（数据目录复核后的最新结果：711 passed / 0 failed，含新增的 2 个颜色覆盖测试；tag `a546e67` 当时为 709 passed）。`cargo clippy` 未作为本批门禁执行。

## 4. L21 基线（`artifacts/v6/log_baseline.json`）

从 L21 实机日志解析得到（与 V6 方案表格一致）：

| 频道 | 分析次数(queries=) | 匹配观测 | caption=true 周期 | probe last 中位 | 区间最高 max | gaps/late |
| --- | --- | --- | --- | --- | --- | --- |
| music | 940 | 175 | 14 | 37 ms | 227 ms | 0/0 |
| radio | 1547 | 5 | 3 | 23 ms | 73 ms | 0/0 |
| npc | 3760 | 0 | 0 | 2 ms | 9 ms | 0/0 |
| police | 3665 | 56 | 12 | 3 ms | 87 ms | 0/0 |

警频累计首尾差（首条报告前的量不计入）：
- Fast：submitted +1767、published +1739、budget_skipped +243（13.75%）
- Rescue：submitted +838、published +836、budget_skipped +809（96.54%）
- `discovery submitted` 5075→7680（+2605）；`sched epoch` 558→628（+70）
- 残差区间合计：req 29、nom 2、ver 1、rej 24、pub 0；cands second 合计 1、second_rej 0
- 警频 stage：normal 35、recovery 3、degraded 2
- caption matched 事件 16 条（audio_id 列表见 JSON）；`police_card_texts_observed` 21 个不同的诊断卡片文本
- 已知缺陷：`search_ms last/max` 硬编码 0；`npc_startup` 始终 0；静音每拍 reset 导致 epoch +70（已由 G06 代码与测试确认）；published/run 是结果信封计数而非确认识别数。

## 5. 产物清单（`artifacts/v6/`）

已生成：
- `log_baseline.json` — L21 区间统计与累计差值口径
- `test_summary.json` — 每个检查/用例 PASS/FAIL/NOT_RUN/BLOCKED、运行时间、退出码
- `task_trace.jsonl` — 生产 Scheduler 的 token 生命周期（submit/start/settle + skip reason），由 `g01_tests::v6_export...` 导出
- `worker_timing.csv` — queue/compute/end_to_end 分位数与样本数（由同一测试导出）
- `g06_quiet_reset.txt` — 修复后 1000 拍静音的实际 epoch/cache 日志证据
- `police_card_cases.txt` — L21 实际卡片 before（日志原文）/after（生产 `Status::display_card` 输出），synthetic 时间标注
- `color_mapping.csv` — 颜色映射表与未知颜色枚举（67 条映射）
- `color_metadata_coverage.csv` — 真实 `police-metadata.sqlite` 全量颜色枚举扫描（1,112,209 行、58 个 colorKey、58/58 已覆盖、0 未覆盖；含 metadata 原始中文标签与 G09 `brightly colored`→`亮色` 覆盖说明）

未生成（对应任务 NOT_RUN / BLOCKED，未用空文件冒充）：
- `worker_timing.csv` 中尚无真实游戏 worker 阶段分段数据（仅生产调度器注入用例数据）
- `npc_gate_comparison.csv`（G04 未做）
- `rescue_budget.csv`（G02 未做）
- `lane_trace.jsonl`（G05/G07 未做）
- `audio_manifest.json`、`recognition_comparison.csv`、`thread_stress.csv`（G12 真实素材/soak 未做）
- `police_l21_replay.jsonl`、`police_v5_regression.jsonl`（G08 未做；`police_card_cases.txt` 与 `color_mapping.csv` 已生成）
- `windows/`（Windows 实机未做）

## 6. 最小回归复现

1. G01 真实任务耗时与结算/NA/区间增量：
   `cargo test --lib g01_timings_percentiles_and_settlement_reasons -- --nocapture`
   （同组：`g01_injected_30ms_100ms_over_budget_percentiles`、`g01_wrong_view_expired_replaced_and_pcm_high_water`、`g01_detail_reports_real_timing_and_na_without_samples`、`g01_session_header_records_capture_library_and_npc_switches`）
2. G03 worker 诊断不双计 / NPC gate 输出：
   `cargo test --lib g03_worker_diagnostics_are_not_double_counted_by_poll -- --nocapture`
3. G06 1000 拍静音只重置一次：
   `cargo test --lib g06_thousand_quiet_frames_reset_police_acoustics_at_most_once -- --nocapture`
   （reset 日志区间：`cargo test --lib g06_reset_reason_log_reports_once_per_interval -- --nocapture`）
4. 旧版本基线：`python3 -I scripts/v6_export_baseline.py /Users/mpeg/Downloads/hearclear-82b7e32f6bec.log artifacts/v6/log_baseline.json`

## 6.1 警情卡对比 L21 的优化（本轮追加）

L21 日志 40 条诊断里卡片文本全部为同一组事实的年龄变化，暴露三处可优化点：
1. `最后已知载具：brightly colored超级跑车` — 英文颜色 label 直接拼接；
2. 标题固定 `区域警戒 · 已掌握目标特征`，有可见特征时重复说明；历史化后 `上次通报：区域警戒 · 已掌握目标特征` 更冗长；
3. 历史威胁 `上次通报：通报持械` 出现「上次通报：通报…」重复前缀。

已修复（仅显示层，不改事实、时间、确定度与 TTL）：
- 新输出（fresh）：`标题：区域警戒` / `事发地：24-7` / `驾驶亮色超级跑车` / 外貌组合 / `通报持械`
- 新输出（aged，synthetic now=225s）：`标题：上次通报：区域警戒` / `最后已知载具：亮色超级跑车` / `上次通报：持械`
- 完整 before/after 见 `artifacts/v6/police_card_cases.txt`（由生产 `Status::display_card` 生成）。
- 复现：`cargo test --lib g09 -- --nocapture`、`cargo test --lib g10 -- --nocapture`。

未完成：G08 逐警频事件事实追踪与结束边界（功能未实现，非缺数据）；Windows 实机截图验收仍 BLOCKED。真实 metadata 全量颜色枚举扫描已使用数据目录 `/Users/mpeg/Develop/ai/ai-gta6-hud/police-db/police-metadata.sqlite` 完成（见 §6.3）。

## 6.2 显示逻辑完整性审计与修复（用户截图追加）

按实机截图与 L21 日志逐项对照生产链路 `Status::display_card → composer::compose → DisplayCard → CardLayout::measure → draw_card_dim`，定位并修复：

1. **标题/正文折行重复**（截图首两行都是「上次通报：区域警戒 · 已掌握目标特征」）：
   `CardText::measure_spans` 在字符级折行触发 `flush_run` 后未清空 `buffer` 与 `buffer_width`，本行余下字符与已写入上一行的整段旧文本一起再次 flush 到新行，等于把整段文字重复画了一遍。已在 flush 后 `buffer.clear(); buffer_width = 0;`（保留行首禁则 carry 字符）。修复后折行拼接等于原文，`上次通报` 只出现一次。
2. **人物情况完全不显示**（截图只有事发地与载具，日志 `card_summary` 中却有 `30多岁，白人男性，金色短发` / 持械行）：
   `CardLayout::measure` 只对 `People && people.len()==2` 做了双列/窄屏分支；单人宽屏直接落入通用 `block.lines` 分支，而单人人物事实全部在 `block.people[0].lines`，`block.lines` 为空，整块人物事实被静默丢弃；双列分支还漏画 `block.lines`（人数/身份摘要）。现统一先画摘要行，再按 `Layout::PeopleGrid`（且双列放得下）画双列，其余一律单列画人名与全部人物事实行；空人名行不再占位。
3. **历史前缀重复**（`上次通报：区域警戒 · 已掌握目标特征` 二次前缀、`上次通报：通报持械`）：
   标题与正文统一经 `with_historical_prefix`，历史威胁先剥离「通报」再统一加前缀；整卡断言无双前缀。
4. **颜色词重复/英文直拼**（`brightly colored超级跑车`、`深蓝色蓝色轿车`、`红色红色夹克`）：
   颜色集中本地化、车型/衣着已含颜色去重、深/浅修饰色替换基础色、未知色不猜色。
5. **双列人物块空人名占位**：双列的人名行仅在至少一侧非空时生成。

6. **验证期附带发现（非显示）**：全量并行测试下 `benchmark::replay_tests::a_concurrent_replay_scores_what_the_serial_one_scores` 偶发 `concurrent.score.correct` 8 vs serial 9。根因是离线基准回放在 CPU 负载高时被 `Stream::push_views` 的墙钟 `catching_up` 启发式误判为实时追帧，触发 probe 降频；已在 `Stream` 增加 `offline_replay` 显式标记，基准回放（串行/并发、离线/实时 pace）均由 `src/benchmark.rs` 设置后不受墙钟影响，串行/并发结果一致。

审计确认其余显示路径：`DisplayCard::line_texts / semantic_signature / visible_signature / temporal_signature / layout_signature` 均覆盖 `block.lines` 与 `block.people`；`compose` 对所有事实种类（Event/Scene/Threat/People/Unassigned/Support/Tracker）均有归属且不重复（未归属威胁只进 Threat 块，归属威胁只进人物块）；`CardLayout::visible` 整条裁剪与「还有 N 条」按逻辑行计数。

复现：`cargo test --lib g09`、`cargo test --lib g10`；Windows 端测试名见 §2（macOS 不编译 `src/plugin`，需 Windows 环境运行）。

## 6.3 真实 metadata 数据目录复核（G09 全量颜色扫描 + 真实 Catalog 回放）

数据目录 `/Users/mpeg/Develop/ai/ai-gta6-hud/police-db/` 实际包含
`police-metadata.sqlite`（schema user_version=3，2,250 MB，`audio_metadata` 1,112,209 行，`ui_build_info` 覆盖率记录 source_ids=1112209、definition_count=59063）以及 unified postings 索引文件。此前本记录中“缺 police-metadata.sqlite / 全量扫描 BLOCKED”的判断有误，现更正并实际执行：

- `python3 -I scripts/v6_scan_metadata_colors.py /Users/mpeg/Develop/ai/ai-gta6-hud/police-db/police-metadata.sqlite artifacts/v6/color_metadata_coverage.csv`：扫描 1,112,209 行、0 解析失败、耗时 51.8 s，观察到 58 个 colorKey（含衣物/车辆颜色、衣着工艺属性与 `dark-colored` 等连字符/冠词变体），映射覆盖 **58/58，0 未覆盖**。
- 映射表按 metadata 自身多数 `colorLabel` 扩充为 67 条（新增 `bright orange`→亮橙色、`multi-colored`→多色、`heather grey`→麻灰色、`dark silver`→深银色、`wrapped`→有贴膜的、`acid wash`→酸洗做旧的、`bronze`→古铜色、`grey-brown`→灰棕色、发色 `fair/bleached/blonde/dyed` 等）；`brightly colored` 按 V6 G09 与 L21 明确要求保留「亮色」（metadata 原标签“鲜艳的”记录在覆盖表中并标注 `spec_g09_override`）；`normalize_key` 增加去英文冠词（`a brightly colored` → `brightly colored`）。表之外颜色仍返回 `None`，不猜色。
- 真实 Catalog 门禁测试（`HEARCLEAR_POLICE_METADATA=/Users/mpeg/Develop/ai/ai-gta6-hud/police-db/police-metadata.sqlite`）：
  - `cargo test --lib real_catalog -- --test-threads=1`：**2 passed**（`real_catalog_replays_all_35_fixture_events`、`real_catalog_replay_trace_exports_before_after_snapshots`）。
  - `cargo test --lib s17_real_police_card_survives_time_advances -- --test-threads=1`：**1 passed**。
- 复核结论：G09 真实 metadata 全量颜色扫描由 BLOCKED 更正为 **PASS**；G10 的 L21 卡片对比仍由生产 `Status::display_card` 生成（真实 Catalog 35 条回放已通过）。G02/G04/G05/G07/G08/G11 仍为**功能未实现**（`NOT_RUN`），与数据是否存在无关；数据目录中未找到带真值标注的原始音频 WAV/录音（只有 metadata 与 postings 索引），G12 的真实音频矩阵/30 分钟 soak/Windows 实机验收仍需素材与 Windows 实机环境。

## 7. 未覆盖项与剩余风险

- G03 未覆盖子项：启动时资源缺失的一次性明确错误/降级（NPC 指纹/reference rows/文本 cue/scope 校验）、owner 端 proposed/confirmed/admitted/locked/displayed/predicted/suppressed/expired 独立计数、结果过期/取消/未消费状态输出。这些留在后续批次。
- G01：真实游戏 worker 各阶段（bandpass/extra_phase/high_density/verify/commit_delay）细分耗时尚未接入（当前仅 queue/compute/end-to-end 与 settlement）；worker 实际计算开始覆盖 begin_job/搜索前准备的 prepare_us 未单列。
- G06：静音重置的“修复前失败”未在 v2.21.0 worktree 单独构建复现；依据 L21 epoch 558→628 与 v2.21.0 源码 `analyze` 每拍 `self.reset()` 确认缺陷，并已用修复后测试固化验收行为。若需严格 before/after 二进制对照，可在下一批补跑 v2.21.0 worktree。
- `src/plugin/mod.rs`（Windows）未在 macOS 本机编译；已由 Windows CI（tag 发布构建 49544858428 与 lib 测试构建 49547500408）编译通过，实机会话 header 日志仍需实机日志确认。
- `src/plugin/overlay.rs`（Windows 渲染端）在 macOS 本机无法编译运行；Windows CI run 49547500408 已编译并运行全部 lib 测试（700 passed / 0 failed），3 个新增渲染测试（折行不重复、单人人物块完整、双列保留摘要）全部通过。首次 Windows 测试运行暴露的测试代码借用错误与换行空白断言已在后续提交修正（见 §8）；真实 Windows 实机截图验收仍 **BLOCKED**（CI 测试不等于实机像素验收）。
- 调度器语义未重写：音乐/电台语义、警频 Sequence 主路优先、最多两条车道、严格声学验证、纯文字常驻警情卡、未新增游戏内存读取或音频线程不安全 native 调用、未由静音推断通缉结束。

## 8. 发布（v2.22.0）

- 版本：`Cargo.toml` / `Cargo.lock` 升级为 `2.22.0`，发布说明 `docs/releases/v2.22.0.md`。
- 分支：`main` 提交 `a546e67` 后合并至 `task/audio-v2-v4`；annotated tag `v2.22.0` 指向 `a546e67`（`3f00ef75365e9dad8814d626c98742dd503397d3`）。
- Windows tag 发布构建：run `49544858428`（https://github.com/mpegavi/HearClear/actions/runs/49544858428），`build` 与 `publish` 均 success；Release：https://github.com/mpegavi/HearClear/releases/tag/v2.22.0（published_at 2026-12-15T12:57:56Z），资产 `HearClear-v2.22.0-windows-x64.zip`（31,293,668 字节），`Mirror to the public update source` 步骤 success。
- Windows lib 测试验证：tag 发布构建只编译 DLL，不编译测试代码；随后用 `workflow_dispatch` 在 Windows 上运行 `cargo test --locked --release --lib --bin hearclear-setup --target x86_64-pc-windows-msvc`：
  - run `49545457125`（`a546e67`）：`cargo test` 编译失败（新增测试里 `surface.text_width` 与 `&mut surface` 双重可变借用 E0499）→ 修复提交 `4d8912d`（先测宽再调用，并将仅测试使用的 `unknown_color_key`/`table` 标为 `#[cfg(test)]` 消除 release 构建的 2 个 dead_code 警告）。
  - run `49546439332`（`4d8912d`）：编译通过；699 passed / 1 failed——`wrapped_spans_do_not_repeat_earlier_text` 的整句精确相等断言因 Windows 折行处吞掉「·」前的空格而失败（非重复缺陷）→ 修复提交 `975b899`（比较时忽略空白，仍断言无重复片段）。
  - run `49547500408`（`975b899`）：success；lib `700 passed; 0 failed`，`hearclear-setup` bin `10 passed; 0 failed`，`Verify radio resource installation` 通过；3 个新增渲染测试（`wrapped_spans_do_not_repeat_earlier_text`、`a_single_person_block_draws_summary_name_and_fact_lines`、`a_two_person_grid_keeps_summary_and_both_people`）全部 ok；release 构建仅余 1 个既有警告（`render_policy.rs` 的 `pending` 未使用，非本批改动）。
- 说明：tag/Release 资产由 `a546e67` 的生产代码构建；后续 `4d8912d`、`975b899` 仅改 Windows 测试代码与 `#[cfg(test)]` 可见性，不改变发布二进制行为。`main` 与 `task/audio-v2-v4` 已同步到 `975b899`。未移动已发布 tag。
