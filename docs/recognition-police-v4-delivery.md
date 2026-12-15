# HearClear V4 识别调度与警频双队列整改交付记录

基线：v2.19.0（`a1c2f2f`，发布 tag `v2.19.0`），方案见
`docs/recognition-police-v4-requirements.md`。实现分支 `task/audio-v2-v4`。
本版版本号 2.20.0。

## 1. 调度底座（`src/discovery_scheduler.rs`，新增）

- 新增 `SearchKind`：`PoliceFast`（优先级 0，预算 250ms，提名寿命 0.75s，不限流）、
  `PoliceRescue`（优先级 3，200ms，1.0s，最小间隔 0.5s）、`NpcNormal`（1，250ms，
  0.75s）、`NpcStartup`（2，100ms，0.75s，最小间隔 0.125s）。每个类别各自拥有
  1 在途 + 1 待办 + 结果槽，互不挤占；`Scheduler::submit` 超出类别间隔返回
  `RejectedRate`，待办被替换计 `replaced`。
- `WindowKey { acoustic_epoch, window_id, capture_start, capture_end, sample_rate, layout_id }`
  作为窗口身份贯穿任务与结果；`ViewId` 是实际视图下标，`ExtractionKind`
  （Raw/Bandpass/Enhanced/HighDensity/VoiceBand）替代原来的指针比较。
- `Scheduler`：epoch 与 `config_version` 失效保护、deadline 超时计 `SkipReason::Budget`、
  `poll_with_ttl` 按音频年龄 `now - capture_end` 严格卡 TTL（不按计算耗时放宽），
  过载退让 `report_overload`/`report_stable`（连续 2 次超载把视图预算收敛到 1，
  稳定后恢复），`detail()` 输出每类 `sub/rep/sup/pub/exp/skip/inv/rate/budget/depth`。
- `Clock` 抽象（`SystemClock` 生产、`ManualClock` 测试）。

## 2. 发现线程与 owner 接线（`src/radio.rs`）

- 邮件按 `SearchKind` 分槽；每类独立 1 在途 + 1 待办 + 结果槽，主线程按类别收取。
- **fast/rescue 拆线程**：警频频道有两个 worker——主 worker 排除 `PoliceRescue`，
  `rescue_thread` 只跑 `PoliceRescue`；NPC 只有主 worker。Rescue 只提名、不喂序列
  （`feed` 仅在非 rescue 时返回）；worker 共享邮箱的通知改为 `notify_all`，避免
  一路唤醒另一路等待的死锁。`both_support_lanes_own_a_worker` 断言线程拓扑。
- **首句探测**：`NpcStartup` 独立队列，提交节拍 0.125s，音频窗口长度仍为
  warmup；只接受完整强确认（`npc_confirm` → 参考谱峰对齐 + 领先幅度）。首句
  落地、普通确认落地、模式切换、段落重置时取消 `NpcStartup` 队列。新增
  `last_regular_capture_end` / `last_committed_evidence_end` 两个独立基准，owner
  侧对 `NpcStartup` 结果再做 epoch/布局/采样率/未来时间/已锁定/模式校验
  （`startup_result_usable`），旧窗口只当当前 PCM 复核的种子。
- **Task/Result 绑定**：任务带 WindowKey、view、提取法；`Discovery::poll` 校验
  结果的 view 与当前视图一致（否则计 `view_conflict` 并丢弃），按音频年龄卡
  `candidate_ttl`；旧 epoch 由 scheduler/mailbox 双层拒绝。
- **警频 fast/rescue 拆分**：fast 只跑原始相位和基础密度，不开 DCT bank、不等
  增强/残差；`discover_rescue` 跑带通、额外相位加增强、高密度，结果经
  `admitted_rescue` 仅作提名。owner 在 fast 无提名、或主路锁定且第二路空缺且
  存在竞争者时派补查；已有稳定双路时不再排队；视图数受 `effective_views` 限制。
  主线程每拍超时也会向调度器报告过载（离线快放不触发）。
- **高密度救援**：`probe_pass` 增加提取法形参；`main_view` 改由
  `extraction.uses_main_pcm()` 判断并从 rescue 路径排除通知；倒排扫描每 64 条
  检查一次预算并回退（`SkipReason::Budget`）。修复 NPC 救援 decoy 复核：
  用竞争者自己的位置而不是救援候选位置调用 `npc_reference_check`。
- 旧同步 `discover` 的 Completion 路径保持不变（A06 统一准入 `npc_admit`）。

## 3. 基准与 CLI（`src/benchmark.rs`、`src/bin/hearclear-check.rs`）

- `--npc-mode completion|precision`（默认 completion，写入 `Plan.npc_mode` 并实际
  驱动 NPC 频道）；`--concurrency serial|concurrent` / `--concurrent`；`--queue-depth`
  （默认 8）；`--artifacts <dir>` / `HEARCLEAR_ARTIFACTS=<dir>`。显式要求 artifacts
  且未指定并发时默认 concurrent，并先跑 serial+completion 基线再跑请求的运行。
- 并发回放：每频道独立线程 + 有界 `sync_channel`；`Replay` 记录模式、并发、队列
  深度、检测结果与调度事件。
- `benchmark::artifacts::write` 生成 `recognition_comparison.csv`、
  `npc_masking_baseline.json`、`npc_masking_after.json`、`police_schedule_before.json`、
  `police_schedule_after.json`；文件带 pace 注记（offline 结果不代表异步识别率），
  diagnostics 缺字段时在 `missing` 里写明。

## 4. 验证

- `cargo fmt --check`：通过。
- `cargo check --all-targets`：0 warning。
- `HEARCLEAR_POLICE_METADATA=/Users/mpeg/Develop/ai/ai-gta6-hud/police-db/police-metadata.sqlite cargo test`：
  lib 617 passed / 0 failed；hearclear-check 4 passed；hearclear-setup 9 passed；
  各集成测试（fixture、music_pack_install、npc_discovery、police_discovery、
  police_pack_install）全部通过。
- 调度器确定性模拟 `HEARCLEAR_SCHEDULER_ARTIFACTS=1 ... cargo test --lib discovery_scheduler::scheduler_simulation`：
  17 passed（S01–S17，ManualClock 驱动，无 sleep），产物
  `artifacts/scheduler_simulation.jsonl`（109 行，17 个场景，末段为 S17 真实警情
  卡 35 事件与时间推进断言）。
- 合成夹具端到端冒烟：`hearclear-check --score-multi --pace offline --interval 0.05
  --npc-mode precision --concurrency concurrent --artifacts artifacts
  /tmp/hc-fixture-bench ...` 生成 5 个基准产物 + 对比 CSV（489 行）。

## 5. 未完成项 / 限制

- 本机没有真实 GameSub 音频包与多频道混音夹具，因此真实声学召回/FP、首句与
  第二路召回、P50/P95、CPU/内存与游戏帧时间等指标**未实测**（`BLOCKED`），
  不宣称准确率提升。`artifacts/` 中的基准产物来自合成 Radio 单频道夹具：
  `snr_db`、`top_track`、`correct` 为空，npc/police 相关字段记录的是夹具与
  diagnostics 现状（police `events` 为空，`missing` 已注明）。
- P05 的过载反馈已接入 owner 探测超时；采集队列 lag 的独立反馈源尚未单独接入
  （离线快放与实时压力不混算）。
- P06 的「同 capture_end 的 fast/rescue/stream 提案进入同一裁决批次」目前实现为
  rescue 不喂序列、同类别内结果槽去重，跨来源同窗合并裁决尚未统一。
- QueryEvidence 的完整字段集（coverage/newest_age/scope_kind 等）尚未全部落到
  协议结构；当前由 `proposals` 票数/诊断与 `WindowKey` 承担主要身份。
- B09 共享连续指纹前端与其它既有积压项不在本版范围。

## 6. 构建与发布证据

- Windows CI（tag `v2.20.0`，commit `5e0f13c`）：run `49461059729`，status `success`，
  build 与 publish 均完成。
- GitHub Release：<https://github.com/mpegavi/HearClear/releases/tag/v2.20.0>，
  资产 `HearClear-v2.20.0-windows-x64.zip`（31,271,976 bytes）。
