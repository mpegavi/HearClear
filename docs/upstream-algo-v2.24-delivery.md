# 上游匹配算法整改交付（v2.24.0）

基线 v2.23.0（`c5f24b5`）。本批依据用户提供的实机日志 `hearclear.log`、上游 GPL Python
规则（`Veyra-LocalizationPlus-main/scripts/gamesub/python/gamesub/`）与用户列出的
I01–I11 清单，完成 NPC 识别修复、警频变体/紧凑库/调度/流式窗口整改、NPC 文本与字幕租约
补全，以及警情卡状态逻辑复查。本轮仍只移植 Python 规则，未复制闭源 native 代码/资产。

## 日志诊断（`hearclear.log`）

- NPC：`queries 0 caption=false matched 0`；`search_npc gate nom 273 ... rescue elig 0 att 0 ... ref_missing 18 ref_rows 0`。
  紧凑库缺少可恢复参考行，NPC 搜索没有参考指纹；同时完成链在默认模式下无法通过质量门。
- `police_rescue`：`sub 1823 ... skip 1722 budget 1722`，`discovery_kind police_rescue started 20 full 0 ... compute_budget 20`；
  三阶段全部 0，说明 200 ms 任务预算在进入 Rescue 前或第一阶段就被耗尽。
- `police_fast`：`compute_budget 436`；同源变体与多视图流式证据存在跨录音合并票数风险。

## I01–I11 状态

| 项 | 状态 | 改动与测试 |
|---|---|---|
| I01 修复警频同源变体跨录音合并票数 | 已实现 | `library.rs` 统一包变体不再把票数池化到同一源；`radio.rs` 变体选举按 canonical source 组去重，保留最高票，再按 `fresh_ends`、最早位置、最小轨号决胜，不跨录音求和。`compact.rs`/`library.rs` 相关单测通过。 |
| I02 保留实际参考变体身份，贯通定向验证及续验 | 已实现 | `library.rs` 记录 `reference_identities` 与实际变体映射；`police_sequence.rs` 的 `SeqMatch`/`Row` 携带 `variant`，定向验证、续验与获胜候选保留真实变体身份。 |
| I03 解决大型 NPC 紧凑库无法恢复参考指纹 | 已实现 | `compact.rs` 打开紧凑包时按需恢复/扫描参考轨（`scan_reference_track`，LRU(2)），`serves_reference_rows` 仅在完整 postings 可用时声明可服务；`library.rs` 回退路径接上恢复结果，修复日志中的 `ref_missing`/`ref_rows 0` 根因路径。 |
| I04 共享只读参考索引，避免多 worker 重复转置 | 已实现 | `compact.rs` 引入 `ReferenceKey`/`ReferenceCache` 与进程级 `REFERENCE_CACHES`（Weak 表，按路径共享），多 worker 共享 `Arc<Mutex<ReferenceCache>>`，同一包的参考索引只转置一次。 |
| I05 根据实际日志优化 Rescue 分阶段预算 | 已实现 | `discovery_scheduler.rs`：`PoliceRescue` 默认任务预算 200→500 ms、`max_compute_ms` 100→400 ms（队列等待仍 100 ms，硬截止 500 ms 不变）。`radio.rs::discover_rescue` 把任务预算按累计 40% / 70% / 100% 分给 Bandpass / ExtraPhase / HighDensity，全局截止前每阶段检查到期并记 `NotRun`，阶段自身超时记 `Partial`，诊断 `rescue_stage` 可区分。`v7_01_expired_rescue_budget_marks_every_stage_not_run` 覆盖全局过期。 |
| I06 Fast、Rescue、Residual 真正统一候选裁决 | 已实现 | `radio.rs` 新增 `verify_pooled_candidate`：池化候选统一先走 `directed(...Base)`，失败再走 `landmark_only`；第二通道与残差提名循环共用该裁决路径，继续经 `CandidatePool` 记录 `CandidateSource`。 |
| I07 警频多视图独立 StreamSession | 已实现 | `radio.rs` 用 `ViewStream { pcm: ContinuousPcm, session: StreamSession }` 按实际视图数各建独立重采样相位、提取器与会话；非对齐包退化为单 mid 会话。跨视图命中经 `elect_session_variant_hits` 按 canonical 组去重，不合并票数。`each_audio_view_runs_an_independent_stream_session` 覆盖视图数、推进与 reset 清空。 |
| I08 NPC 上下文参考位置复核 | 已实现 | `radio.rs` Precision 参考校验在上下文路径上用 `npc_reference_check` / 上下文匹配检查参考位置，确认失败不落锁。`v7_context_match_checks_views_and_returns_consensus_candidates` 等测试通过。 |
| I09 NPC 文本 NFKC 及字幕保持期限 | 已实现 | `Cargo.toml` 增加 `unicode-normalization 0.1`。`library.rs::consensus_text` 使用 NFKC + 字母数字 + 大小写折叠（`ß/ẞ→ss`、词尾 `ς→σ`）；`a_reply_needs_one_agreed_nonempty_text` 覆盖全角/连字/`ß`。`conversation_catalog.rs::Catalog::load` 对齐上游校验：`version==1`、`resource_id`/`audio_revision` 必须存在且与 DB 元数据一致、`clips` 必须与音频轨 ID 集合完全一致、别名必须已知、`context`/`voice` 必填；新增 `catalog_requires_matching_resource_identity_and_exact_clip_set`。字幕租约：`radio.rs` 新增 `bridge_lease_active`（`position∈[0,duration]` 且 `time<=fresh_at+fresh`，`fresh_at` 随每次预测续期）与 Precision 对话锚 `NPC_CONVERSATION_COAST=2.0` 到期判断；`a_catalog_bridge_caption_is_marked_predicted` 覆盖租约边界。 |
| I10 音乐电台共享连续流式前端 | 已实现/已验证 | Music/Radio 与 Police/NPC 共用 `Stream::push_views_layout` 的连续增量通道：`ContinuousPcm` 跨块相位守恒重采样 + `StreamSession`；有分帧参考索引时走增量会话，无索引时退回整窗重算。`music_reads_its_session_index_out_of_the_pack`、`a_new_segment_drops_the_previous_evidence`、`a_layout_change_resets_the_acoustic_state` 覆盖。 |
| I11 同源真实音频与上游识别效果对照 | **BLOCKED** | 本工作区及上游仓库均无真实同源音频/标注素材：`/Users/mpeg/Develop/ai/ai-gta6-hud/police-db` 只有索引与 SQLite，无 wav/pcm；上游仓库无音频 fixture；无 NPC 资源包。不能伪造 PASS，真实音频对照需用户提供同源录音与标注后再跑。 |

## 警情卡状态与显示逻辑复查

复查 `police_status.rs`、`display_model.rs`、`render_policy.rs`、`composer.rs`、`lifecycle.rs`
与 `plugin/overlay.rs` 的状态生命周期、结束/遗忘、优先级、可见行计数与动作快照，修复：

1. **空块/空标签残留**（`composer.rs`）：在排序前 `blocks.retain(...)`，去掉无任何行且无人物
   行的块，避免只剩标题/空壳占位。
2. **历史事件未统一老化**（`composer.rs::event_block`）：事件行改走 `aged_line` + `fact_text`
   + `event_tone`，历史事件正确带前缀与语气，不再绕过老化处理。
3. **过期目视追捕劫持新目视**（`composer.rs` 标题）：只有追捕未过期或信号本身已过期时才显示
   `目视追捕`；陈旧旧追捕不再把新的目视发现误标为进行中追捕。
4. **possible 目的地寿命过短**（`lifecycle.rs::location_rule`）：`destination` 槽先于通用
   `possible` 快捷分支判断，始终保持 15 s 明确 / 45 s 隐藏规则；新增
   `a_possible_destination_still_hides_after_45_seconds`。

其余状态（终态、`end_pursuit`、`forget`、回放、`status_context`、优先级与 `remaining` 计数）
经核对与现有单测一致，未发现进一步逻辑缺陷。

## 验证

- `cargo fmt --check`：通过。
- `cargo check --all-targets --locked`：通过（`hearclear v2.24.0`）。
- `cargo test --locked -- --test-threads=1`：**lib 720 passed / 0 failed**（117.27 s），
  bin/integration 各套件全部通过（6 + 9 + 1 + 1 + 1 + 1 passed，0 failed），合计 0 失败；
  环境 macOS，日期 2026-12-16。
- 新增/加强单测：`each_audio_view_runs_an_independent_stream_session`、
  `catalog_requires_matching_resource_identity_and_exact_clip_set`、
  `a_reply_needs_one_agreed_nonempty_text`（NFKC/casefold 断言）、
  `a_catalog_bridge_caption_is_marked_predicted`（bridge 租约边界）、
  `a_possible_destination_still_hides_after_45_seconds`。
- Windows CI 与发布证据见 `docs/recognition-police-v7-delivery.md` 第 10 节与
  `docs/releases/v2.24.0.md`。

## 如实保留的限制

- I11 真实同源音频对照 **BLOCKED**（缺真实音频/标注与 NPC 资源包），本批所有结论来自
  合成 fixture、上游 Python 规则对照与既有单测。
- 闭源上游 native（`stream_native`、`npc_native` 的 C++ 索引格式）不可移植；仍只使用 GPL
  Python 规则重写。
- 真实 unified 包、Windows 实机长时运行与 Opus 解码仍未在本机验证（Windows 构建由 CI
  验证；Opus 解码仍缺资产与 libopus）。
