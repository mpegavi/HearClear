# HearClear v2.22.0 V7 专项改进交付记录（第 1 批）

依据：`/Users/mpeg/Downloads/HearClear_v2.22.0_识别调度与警情卡收尾整改方案_V7.txt`
（V7-01～V7-10）。基线：`v2.22.0`（`5da1f54` 之后的工作树）。

本轮优先处理用户实机反馈的 **NPC 不出字幕**：把「Completion 模式下额外首句探测」
开关从配置、插件、设置界面到 CLI/回放全链路接通（V7-02），并同步完成
V7-06 会话头、V7-07 回放策略、V7-08 颜色回退。其余条目按实际情况标记
`NOT_RUN` / `BLOCKED`，没有伪造结果。

## 1. 状态总表

| 编号 | 状态 | 说明 |
| --- | --- | --- |
| V7-01 | 诊断基线 PASS（阶段结局/耗时/候选计数与触发/抑制原因有单测；未改任何参数）；分阶段预算、过载控制与实验矩阵 NOT_RUN（按方案先采真实日志基线）；`rescue_budget.csv` BLOCKED（缺真实游戏录音与旧模式对照日志） | Rescue 三阶段（bandpass/extra_phase/high_density）各自记完整/部分/未跑/失败、耗时、候选数；Rescue 触发（无提名/第二路缺口）与抑制（已有双路/过载负载/速率闸）分别计数；Fast 各结算状态沿用 `discovery_kind police_fast ...` 与调度器 detail。 |
| V7-02 | PASS（跨平台配置/CLI/回放测试通过；Windows 插件与设置界面已由 CI run 49581938943 编译并跑通设置往返；真实音频 A/B/C 对照 BLOCKED） | `Settings.npc_completion_startup`（serde default=false，旧 JSON 可读）；`Stream::set_completion_startup`；插件 `LiveControls` 热更新并在建流时先应用再取 `session_header`；设置窗口新增复选框，Precision 下停用但保留已存偏好、不因保存重置；`hearclear-check --npc-completion-startup true\|false` 贯通串行/并发/manifest/报告；Precision 下切换开关不再误取消 Precision 自己的首句任务。 |
| V7-03 | NOT_RUN | 第二路正式提交/来源追踪未实现。 |
| V7-04 | NOT_RUN | 五来源统一候选池/跨视图消费未实现。 |
| V7-05 | NOT_RUN | `ObserveOutcome` 逐事件追踪与 L21 16 条真实回放未实现（L21 日志不在工作区）。 |
| V7-06 | PASS（代码已改；Windows 侧编译已由 CI run 49581938943 验证，实机日志 BLOCKED） | 会话头拆成 bootstrap 行 + 四频道各自最新的有效头（按频道 upsert），日志轮转后写回全部当前头；NPC 模式/首句开关热更新生效时重写该频道头，不每拍打印。 |
| V7-07 | PASS（策略记录与两条回放路径接线测试通过；注入慢计算实测 BLOCKED） | 新增 `ReplayPolicy { Deterministic, Production }`，默认 deterministic；`--replay-policy deterministic\|production`（多段回放、manifest、报告、CSV 均记录）；deterministic 关闭墙钟过载退让，production 保留真实负载检测、退避与 TTL。 |
| V7-08 | PASS（颜色回退跨平台测试通过；多分辨率 Windows 实绘 BLOCKED） | 新增共用 `resolve_color(label, key)`：中文 label 优先，label 为空/未知回退 key，两者都未知省略颜色词；载具与衣着共用；未知英文颜色不再混入中文卡。 |
| V7-09 | NOT_RUN | 音乐耗时剖析未实现。 |
| V7-10 | BLOCKED | 缺带标注的同源游戏录音、真实游戏环境与 Windows 实机；30 分钟 soak 未执行。Windows 侧编译/打包已由 CI run 49581938943 覆盖，但真实音频与压力项仍缺素材。 |

## 2. 修改文件与函数

### V7-02 Completion+Startup 配置贯通
- `src/settings.rs`：`Settings.npc_completion_startup: bool`（`#[serde(default)]`，默认 `false`）。
- `src/radio.rs`：`Stream::set_completion_startup`（转发 `Radio::set_completion_startup`）；`Radio::set_completion_startup` 关闭时只在 `NpcMode::Completion` 下取消 `SearchKind::NpcStartup`，Precision 的首句任务不受该开关影响。
- `src/plugin/mod.rs`（`#[cfg(windows)]`）：`LiveControls` 增加 `AtomicBool npc_completion_startup`（启动初始化、启动日志、热更新 `apply`）；NPC 建流后、取 `session_header` 前先应用 `set_npc_mode` 与 `set_completion_startup`；`match_audio` 每拍同步两个值。
- `src/bin/hearclear-setup/preferences.rs` / `window.rs`（`#[cfg(windows)]`）：新增复选框「补全模式：额外首句探测（实验，会多占一点 CPU）」；NPC 模式下拉框获得真实控件号，`CBN_SELCHANGE` 时切换复选框启用状态；Precision 下复选框停用但保留勾选状态与保存值。
- `src/benchmark.rs`：`replay::Plan.npc_completion_startup`、`Replay.npc_completion_startup`，串行与并发两条回放路径均调用 `stream.set_completion_startup(...)`；`manifest::ManifestSample.npc_completion_startup` 可按样本覆盖。
- `src/bin/hearclear-check.rs`：`--npc-completion-startup true|false`（`--score-multi` 与 `--manifest`，显式值校验），报告/CSV 记录；`--artifacts` 基线强制关闭。
- `docs/settings.md`、`hearclear.example.json` 同步新键。

### V7-06 会话头 / 轮转
- `src/plugin/mod.rs`：`SESSION_BOOTSTRAP` + `SESSION_HEADERS: Mutex<Vec<(Channel, String)>>` 取代单一 `SESSION_HEADER`；`record()` 轮转后写回 bootstrap 与全部频道头；NPC 热更新导致模式/开关变化时重写该频道头。

### V7-07 回放策略
- `src/benchmark.rs`：`ReplayPolicy`；`Plan.replay_policy`；`Replay.replay_policy` / `Replay.speed`；`set_offline_replay(policy == Deterministic)`（串行 + 并发）。
- `src/bin/hearclear-check.rs`：`--replay-policy deterministic|production`，帮助文本、manifest 列。

### V7-08 颜色回退
- `src/police_status/color.rs`：`resolve_color(label, key)` + 单测。
- `src/police_status/composer.rs`：载具 `vehicle_text_pieces` 与衣着 `person_text` 改用 `resolve_color`；衣着未知英文色不再原样进卡。

## 3. 新增测试

- `settings::tests::v7_02_npc_completion_startup_defaults_off_and_round_trips`
- `radio::…::v7_02_precision_keeps_its_startup_work_when_the_completion_switch_changes`
- `benchmark::replay_tests::v7_02_the_completion_startup_switch_is_recorded_by_both_replay_paths`
- `hearclear-check::tests::v7_02_npc_completion_startup_is_explicit_and_defaults_off`
- `benchmark::replay_tests::v7_07_the_replay_policy_is_recorded_by_both_replay_paths`
- `hearclear-check::tests::v7_07_replay_policy_defaults_to_deterministic_and_rejects_typos`
- `police_status::color::tests::resolve_color_falls_back_to_the_key_only_when_the_label_cannot_be_used`
- `police_status::tests::v7_08_unknown_color_label_falls_back_to_key_and_unknown_colors_are_omitted`

## 4. 验证命令与结果

见 `artifacts/v7/test_summary.json`（由 `scripts/v7_export_tests.py` 生成）。
本机（macOS）执行：`cargo fmt --check`、`cargo check --locked --all-targets`、
`cargo test --locked -- --test-threads=1`（719 通过 / 0 失败）。
Windows 侧 `src/plugin/**` 与 `src/bin/hearclear-setup/**` 为 `#[cfg(windows)]`，
macOS 无法编译，已由 Windows CI（`workflow_dispatch`）验证：

- run：`49581938943`（head `d411327`），结论 `success`
  - https://github.com/mpegavi/HearClear/actions/runs/49581938943
  - 步骤全绿：Build HearClear DLL / Verify settings round-trip / Verify radio resource installation / Upload Windows package
- 复现：`python3 -I scripts/v7_export_tests.py artifacts/v7/test_summary.json --ci-run <run id>`
  （脚本直接查 GitHub API 核对 run 结论，查不到就记 BLOCKED，不会伪造 PASS）
- 批次 2（紧凑包参考行）追加：run `49588535308`（head `737af77`），结论 `success`
  - https://github.com/mpegavi/HearClear/actions/runs/49588535308
- 批次 3（V7-01 诊断基线）追加：run `49590898708`（head `ff4be00`），结论 `success`
  - https://github.com/mpegavi/HearClear/actions/runs/49590898708
- 批次 4（上游匹配算法六项补强，见第 8 节）：run `49596696927`（head `e405533`），结论 `success`
  - https://github.com/mpegavi/HearClear/actions/runs/49596696927

## 5. 尚存限制（如实）

- NPC 实机 0 匹配的根因需要用户机器新日志中的 `search_npc gate ...` 计数才能逐项定位；
  V7-02 提供了此前无法开启的 Completion+Startup 对照开关与 CLI 入口，但真实音频 A/B/C
  召回对比缺素材 → BLOCKED。
- V7-01 / V7-03 / V7-04 / V7-05 / V7-09 未在本批实现。
- V7-10 的全部真实音频与压力项 BLOCKED。

## 6. 批次 2：紧凑包的参考行（上游同款能力）

用户反馈「NPC 一句都不出」之后，逐层核对上游对应实现，发现**上游的紧凑资源库能就地
给出已知录音的参考行，我们没有**：上游 `compact_postings.py:162-196` 把正向索引
（按哈希分组）按需转置出某条录音的参考行；我们只在「随库附带逐录音索引」或
「SQLite 指纹库」时才有参考行，紧凑包一律返回「没有参考」——于是每个候选都被判成
缺参考而丢掉，日志里只说“没有参考”，看起来就像“现场声音一次都没匹配上”。

### 改动

- `src/compact.rs`
  - `Compact::build_reference_index`：打开索引时**一次**扫过紧凑数组，把每条录音的
    参考行（`(frame, hash)`）收进 `reference_index`。上游是「按需转置 + 只留最近两条」，
    我们改成打开时一次算完：上游的转置发生在识别线程上，一次扫描会变成可听的停顿。
  - `Compact::reference_rows(track, first, last)`：按帧范围取参考行。
  - `Compact::serves_reference_rows()`：索引不含全部源行（`full_postings` 为假）或
    太大（超过 `TRANSPOSE_ROW_LIMIT`）时诚实回答「没有」——这种索引本来就缺行，
    转出来的“参考行”会比真实行数少，宁可报缺失也不能给假的。
- `src/library.rs`
  - `Library::reference_rows`：`References::None` 时改用紧凑索引的转置结果。
  - `Library::reference_source()`：报告参考行来自 `sqlite` / `track-postings` /
    `track-index` / `compact-transpose` / `none`。
- `src/radio.rs`
  - `WindowDiagnostics.npc_reference_rows`：复核时真正取到的参考行条数，与
    `npc_refbank_missing` 分开记——前者是 0 说明库里根本没有参考行可用。
  - 日志里 `npc_rank` / `search_npc` 两段都加上 `ref_rows`。
- `src/plugin/mod.rs`
  - 频道就绪行加 `references=<来源>`，`none` 一眼可见。
- `docs/npc-caption-triage.md`：实机排查清单（按日志计数定位是哪一道门挡住路人）。
- `docs/upstream-port.md`：`compact_postings.py` 一行补上转置说明。

### 新增测试

- `compact::tests::a_compact_index_transposes_one_recordings_reference_rows`
- `compact::tests::a_compact_index_without_all_rows_refuses_to_transpose`
- `library::compact_pack::a_compact_only_pack_still_serves_reference_rows`（真造一个
  紧凑包：SQLite 库 + counts/offsets/packed + index.json，再断言参考行一条不少）

### 仍然需要实机确认

紧凑包这条路只解决「参考行取不到」这一种病因。到底是哪一种病，要看用户机器上
`docs/npc-caption-triage.md` 列的那几行计数；本机没有游戏资源与真录音，无法自证。

## 7. V7-01 诊断基线（不改参数）

按方案「先做诊断基线（不调整参数）」实现阶段与触发原因的观测；没有改变
Rescue/Fast 的预算数值、阶段顺序、提前返回条件或提交间隔。

### 改动

- `src/discovery_scheduler.rs`
  - `RescueStage { Bandpass, ExtraPhase, HighDensity }`（`COUNT`/`ALL`/`index`/`id`）。
  - `StageOutcome { Complete, Partial, NotRun, Failed }`。不含 `Cancelled`：排队期间被取消
    的任务不会进入 `discover_rescue`（由调度器 `KindDelta.cancelled` 计数）；阶段一旦开跑
    当前调度器没有中途取消信号。
  - `StageStats`：按结局计数 + 候选数 + 耗时合计/最大，`record`/`since`/`merge`/`describe`。
- `src/radio.rs`
  - `WindowDiagnostics` 新增 `rescue_stages`、`rescue_trigger_voice`、`rescue_trigger_second`、
    `rescue_suppress_dual`、`rescue_suppress_load`、`rescue_suppress_rate`、`rescue_submitted`；
    `since()` 求区间增量（耗时 `micros_max` 保留累计最大，日志里如实标成 max），`merge()` 合并。
  - `discover_rescue`：每个阶段用 `Instant` 计时并记录结局——找到候选早返回 → 该阶段
    `Complete`（candidates=1），后续阶段 `NotRun`；`probe_pass` 中途撞预算会置
    `budget_limited`，阶段记 `Partial`，下一检查点把后续阶段记 `NotRun`；`probe_pass`
    返回错误记 `Failed`；模式跳过或进入前预算已耗尽记 `NotRun`。
  - 触发/抑制计数：`probe_with_discovery` 里 `voice_trigger = 无提名且 Fast 已结算`、
    `second_trigger = 已有主路且第二路空缺且有 runner_up`；`rescue_worth_trying` 为假记
    `suppress dual`；`request_police_rescue` 中视图数不足记 `suppress load`、同窗或 0.5 s
    速率闸记 `suppress rate`、`submit` 成功记 `subm`。
  - 警频诊断行新增：
    `rescue_stage bandpass [c.. p.. n.. f.. cand.. ms 合计/最大] extra_phase [...] high_density [...] rescue_trigger voice .. second .. suppress dual .. load .. rate .. subm ..`
  - Fast 结算状态沿用现有 `discovery_kind police_fast ...`（started/full/partial/cand/nocand/
    queue_timeout/hard_deadline/compute_budget/partial_budget/cancelled/invalid/replaced/
    worker_error/expired_result/replaced_result/stale）与 queue/compute/e2e 分位数。

### 验证

本机 `cargo fmt --check`、`cargo check --all-targets`、`cargo test -- --test-threads=1`：
724 通过 / 0 失败（其中新增 V7-01 用例 2 条，加强既有 2 条）。

### 新增/加强测试

- `discovery_scheduler::g01_tests::v7_01_stage_stats_record_since_merge_and_describe`
- `radio::…::v7_01_expired_rescue_budget_marks_every_stage_not_run`
- `t20_rescue_is_bounded_per_window_and_fast_busy_is_visible`：补 `rescue_submitted` 与
  `rescue_suppress_rate` 断言。
- `t21_background_rescue_reaches_bandpass_without_waveform_bank`：补三阶段 `complete=1`、
  有耗时、诊断行含 `rescue_stage bandpass [...]` 的断言。

### 仍缺（如实）

- 未细分 `probe_pass` 内部（FFT/滤波、倒排内循环、排序、谱峰提名、owner 定向复核）的
  子阶段耗时；当前只有 Rescue 三阶段级耗时与总 `probe_ms`。
- 未做逐任务 serial 关联的阶段 trace，也没有改阶段预算/轮转/实验矩阵（方案 C/D）。
- `rescue_budget.csv` 需要同一真实录音在旧单任务与分阶段模式下的实机日志，本机
  无素材 → BLOCKED。

## 8. 上游匹配算法六项补强（2026-12-15）

在 V7-01 诊断基线（commit `ff4be00`，Windows CI run `49590898708` `success`）之后，
按用户「上游好的匹配算法还有可以参考的吗」→「恩都做一下」把六项改进全部落地。
本轮不引入闭源 native，只移植 Python 规则；详细逐条对照见 `docs/upstream-port.md` 同日章节。

### 改动摘要

1. **警察流资格/margin 门**（`src/radio.rs`）：`Stream::push_views_layout` 的警频会话查询改为
   `floor=6, limit=32` 并按 `ContinuousPCM` lag 投影 position/age/span；
   `police_stream_eligible` 过滤 `pos<0`、`age>fresh`、`fresh_ends<2`、`span<0.5`，
   次候选票数不足首位 `margin` 倍（歧义）时放弃，不再把名额浪费在混合场景的偶然命中上。
2. **广播 lead 门与 `verify_landmarks`**（`src/radio.rs`）：`broadcast_lead` 统一要求
   `count >= max(min_votes, runner*margin)`、`fresh_ends>=2`、`support_span>=0.22`、
   `age<=fresh`，供锁定续跟/提名/发现路径共用；Music/Radio 通知改用 RMS dB 与 `silence_db`
   比较；新增两相位 landmarks 复核（端点须更新、postings 轨匹配 ±2 帧、唯一哈希/近期端点/span 门）。
3. **统一包变体感知投票**（`src/library.rs`、`src/radio.rs`）：`police-unified-source-variants-v1`
   资源按 `reference_sources.canonical_source_id` 把变体归并到最小代表行；
   `Library::canonical_track`/`unified_variants` 让倒排查询、探测输出与定向比较统一，
   波形复核池展开全部变体，避免同一录音的多个变体互相稀释票数或被当成不同曲目。
4. **SharedFrontend 特征缓存对齐**（`src/fingerprint.rs`）：原先三套独立缓存合并为单一
   `SharedKey` LRU(96)，跨重采样 / hashes / extraction 共享；`Extraction::Raw` 与
   `shared_hashes` 共用 `Landmarks` 槽（上游 `raw`/`adaptive` → `landmarks-fast` 口径）；
   `pending` + 全局 Condvar + epoch 实现单飞计算、panic 清理与 `forget_shared` 世代隔离。
5. **NPC 对话补全链**（`src/conversation_catalog.rs`、`src/radio.rs`、`src/library.rs`）：
   `ConversationState` 场景推进、角色声音过滤、候选/静音/下一句预测、`used_bridge` 单次与
   new_play serial；`ScopedMatcher` 多视图分相位匹配、quality 阈值、±1 票箱、1.6 裕量、
   consensus 与 `playbook` 的 Scene→边界→RMS onset 桥接；`bridge_begin` 只搜索
   `max(boundary, now-min(interval,window))` 之后的窗口；`Library::consensus` 改为严格
   非空且归一化双语一致、按时长中位选轨。
6. **资源准备侧**（`src/resource_prepare.rs`）：移植 `police_asset_ids` 命名规则
   （同 bank 重号追加 `_sNNNNN`）；Opus 解码依赖闭源 `提取单条原声.py` + libopus + 游戏资产，
   保持 **BLOCKED**，不伪造结果。

### 新增/加强测试

- `radio::…::v7_broadcast_lead_requires_margin_fresh_span_and_age`
- `radio::…::v7_police_stream_hits_apply_eligibility_and_margin_gates`
- `radio::…::v7_verify_landmarks_requires_same_track_and_newer_endpoints`
- `radio::…::v7_scoped_quality_and_voting_follow_conversation_rules`
- `radio::…::v7_context_match_checks_views_and_returns_consensus_candidates`
- `radio::…::v7_predict_bridge_uses_scene_and_single_use_allowance`
- `radio::…::a_catalog_reply_only_looks_at_recent_post_boundary_audio`（更新 `bridge_begin` 期望并校验 NaN 边界）
- `library::…::unified_pack_pools_variant_votes_onto_the_smallest_source_row`
- `library::…::a_reply_needs_one_agreed_nonempty_text`（按严格 consensus 口径更新）
- `fingerprint::…::raw_extraction_and_fast_hashes_share_one_cache_entry`
- `fingerprint::…::one_lru_is_shared_across_resample_hashes_and_extraction`
- `fingerprint::…::concurrent_requests_for_one_window_compute_once`
- `conversation_catalog::…::state_advances_scenes_and_filters_candidates_by_bound_voice`
- `conversation_catalog::…::state_refuses_same_speaker_follow_ups_and_handles_quiet_and_new_plays`
- `conversation_catalog::…::observing_possible_variants_uses_exact_clip_placements`
- `resource_prepare::…::asset_ids_preserve_known_ids_and_disambiguate_within_bank_collisions`

### 验证

本机（macOS，2026-12-15）：

- `cargo fmt --check`：通过
- `cargo check --all-targets`：通过
- `cargo test -- --test-threads=1`：**717 passed / 0 failed**（124.09 s）
- `git diff --check`：通过

Windows 侧 `#[cfg(windows)]` 代码未在本轮改动，但合并后的 Windows 构建已由
`workflow_dispatch` 再跑一次确认：run `49596696927`（head `e405533`），结论 `success`
  - https://github.com/mpegavi/HearClear/actions/runs/49596696927

### 尚存限制（如实）

- 多视图独立 stream session 尚未接入（当前单 mid 视图 + lag 投影）。
- 统一包变体仅有合成 SQLite fixture，缺真实 unified 资源包做实机验证。
- 特征缓存键不含采样率；`Resample` 是额外缓存种类。
- NPC 对话缺 NFKC、`details()` 诊断字段、独立 `caption_deadline` 租约与
  `_verify_position` 上下文路径接入。
- `police_fingerprint.py` 的 Opus 解码 / 游戏资产提取 / 312 样本跳过验证 **BLOCKED**。

## 9. 发布（v2.23.0）

- 版本：`Cargo.toml` / `Cargo.lock` 升级为 `2.23.0`，发布说明 `docs/releases/v2.23.0.md`。
- 分支：`main` 发布提交 `c5f24b5` 后同步至 `task/audio-v2-v4`；annotated tag `v2.23.0` 指向 `c5f24b5`（tag 对象 `f0953a72cf7a67394e0b22f19129254975aea38e`）。
- Windows tag 发布构建：run `49598291089`（https://github.com/mpegavi/HearClear/actions/runs/49598291089），`build` 与 `publish` 均 success；Release：https://github.com/mpegavi/HearClear/releases/tag/v2.23.0（published_at 2026-12-15T17:10:47Z），资产 `HearClear-v2.23.0-windows-x64.zip`（31,382,228 字节），`Mirror to the public update source` 步骤 success，公开更新源 `version.json` 已更新为 2.23.0（sha256 `0af2768f7c67dd05e9c25f1540c9fa6a358da5638caa8ce1f2cc5f563d7669fd`）。
- 发布前 `workflow_dispatch` 验证：run `49596696927`（head `e405533`）success，包含设置往返与资源安装验证；tag 构建仅执行编译/打包/发布（tag 触发的 build 不跑这两项测试）。

## 10. 日志驱动 NPC/警频整改与 v2.24.0（2026-12-16）

依据用户提供的 `hearclear.log` 与 I01–I11 清单完成整改，完整逐项说明见
`docs/upstream-algo-v2.24-delivery.md`。

- **状态**：I01–I10 已实现并有单测/代码证据；**I11 同源真实音频与上游识别效果对照 BLOCKED**
  （本机与上游仓库均无真实同源音频/标注、NPC 资源包；`police-db` 只有索引与 SQLite）。
  未伪造 PASS。
- **NPC 日志根因**：`queries 0 / ref_missing 18 / ref_rows 0` 对应紧凑库参考行无法恢复；
  I03/I04 按需恢复参考轨并跨 worker 共享只读参考缓存；Completion/Precision 质量门与
  上下文参考位置复核修复（I02/I08）；NFKC + 严格目录校验 + 字幕租约补齐（I09）。
- **警频**：同源变体不跨录音合票（I01）；Rescue 预算 500 ms + 40/70/100% 分阶段（I05）；
  池化候选共用 `verify_pooled_candidate`（I06）；多视图独立 `ContinuousPcm` +
  `StreamSession`（I07）；Music/Radio 共享连续流式前端复核（I10）。
- **警情卡复查**：修复空块残留、历史事件老化、过期追捕标题覆盖新目视、possible
  destination 45 s 隐藏寿命。
- **验证**：`cargo fmt --check`、`cargo check --all-targets --locked` 通过；
  `cargo test --locked -- --test-threads=1` lib **720 passed / 0 failed**（117.27 s），
  其余各测试二进制全部通过（0 failed）。
- **发布**：`Cargo.toml`/`Cargo.lock` 升级 `2.24.0`，发布说明 `docs/releases/v2.24.0.md`。
  - 分支：`main` 发布提交 `0c769d3` 同步至 `task/audio-v2-v4`；annotated tag `v2.24.0` 指向
    `0c769d3`（tag 对象 `4bba2b87dae48cc546176969830cdf2331e69df3`）。
  - Windows tag 发布构建：run `49608569604`
    （https://github.com/mpegavi/HearClear/actions/runs/49608569604），`build` 与 `publish`
    均 success（tag 触发的 build 按惯例跳过设置往返/资源安装两项 workflow_dispatch 验证）。
  - Release：https://github.com/mpegavi/HearClear/releases/tag/v2.24.0
    （published_at 2026-12-15T17:58:48Z），资产 `HearClear-v2.24.0-windows-x64.zip`
    （31,554,926 字节，sha256 `be11bfdbab82eeedb8fb9b1151238690c1dab96dac105251825f045df8a48094`）。
  - `Mirror to the public update source` success，公开更新源 `hearclear-updates` 的
    `version.json` 已更新为 2.24.0，zip/size/sha256 与 GitHub Release 资产一致。
