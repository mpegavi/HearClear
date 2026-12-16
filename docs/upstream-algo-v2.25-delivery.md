# 上游匹配算法整改交付（v2.25.0）

基线 v2.24.0（`0c769d3`）。本批依据用户列出的 J01–J09 清单与上游 GPL Python 规则
（`Veyra-LocalizationPlus-main/scripts/gamesub/python/gamesub/`），处理大型 NPC 参考索引、
参考缓存、同源变体、统一候选集合、Rescue 预算与广播流式计算共享。仍然只移植 Python
规则，不复制闭源 native 代码与上游资产。

## J01–J09 状态

| 项 | 状态 | 改动与测试 |
|---|---|---|
| J01 大型 NPC 参考索引提前生成，避免实时全库扫描 | 已实现 | `resource_prepare.rs`：新增 `restore_postings_prefix` 通用前缀恢复（police / npc 共用解码、重建与校验），`restore_npc` 校验 `prepare-needed.txt` 令牌与 `recipe.json`、要求 `postings["npc/"]`、版本为 1、文件集合与 `POSTINGS` 完全一致；新增 `NPC_PACKED`（6 个文件）。`src/bin/hearclear-setup/resources.rs`：`Pack::Npc` 改为 `install_npc`，检测 packed 资源后提取 `NPC_PACKED`、调用 `restore_npc`、清理 `.distribution` 与 `prepare-needed.txt`，并写出 `track_index` 清单。运行期 `Library` 命中 `track_postings` 时走预生成的按轨索引（`reference_source() == "track-postings"`），只有缺失该索引时才回落到逐录音扫描。测试：`npc_packed_list_carries_every_file_restore_npc_reads`。 |
| J02 参考缓存真正 LRU 及并发计算去重 | 已实现 | `compact.rs`：`ReferenceCache` 改为 `recent: VecDeque`（命中即移到队首，`REFERENCE_RECENT = 2`），`pending` 集合 + `Condvar` 实现单飞：同一录音的并发请求只有一个线程扫描，其余等待并复用结果；小包全量映射也走 `building_full` 单飞。测试：`j02_reference_cache_moves_hits_to_the_front`、`j02_concurrent_reference_scans_are_deduplicated`。 |
| J03 SessionHit 保留 ViewId 及独立证据身份 | 已实现 | `radio.rs`：`SessionHit` 增加 `view: ViewId`；`ViewStream` 记录自己的视图号；流式选举按 `(canonical group, view)` 分别保留最佳观察，不再因为另一视图见过同一录音而丢证据；`SessionEvidence` 的水位键改为 `(track, view, latest_end)`，证据身份按视图独立。测试：`j05_session_election_keeps_alternates_and_per_view_evidence`。 |
| J04 流式候选使用来源声道 PCM 复核 | 已实现 | `radio.rs`：流式提名按 `self.view_probe` 过滤出产生它的视图，Music/Radio 走 `broadcast_lead_grouped`，落位前在**该视图**的 PCM 上复核（`verify_landmarks` / `npc_confirm` / `directed`），别的视图的提名留给自己的探测拍。 |
| J05 同源变体保留有限备选，避免过早淘汰 | 已实现 | `radio.rs`：`elect_variant_votes` 与 `elect_session_variant_hits` 按 canonical group 保留最多 `VARIANT_ALTERNATE_LIMIT = 3` 个变体（最佳在前），票数仍按变体分别计算、绝不跨变体求和；`probe_pass` 准入改为「按独立源计上限、同源保留有限备选」，波形复核阶段仍用 `unified_variants` 展开全部变体依次验证。lead/margin 门用分组口径，同源备选不算竞争对手。测试：`j05_variant_election_keeps_bounded_alternates`、`j05_session_election_keeps_alternates_and_per_view_evidence`。 |
| J06 Residual 真正进入统一候选集合 | 已实现 | `radio.rs`：`take_residual` 不再自建局部池并单独验证，改为把残差提名 `pool_push(CandidateSource::Residual)` 进统一 `CandidatePool`，由 `adjudicate_second_lane` 按同一套发生实例去重、同一套复核与预算裁决；来源标记仍为 Residual，诊断（`residual_verified`/`residual_reject_fit`/`residual_reject_lane`）分开记。 |
| J07 防止 Fast 与 Rescue 候选提前丢失 | 已实现 | `radio.rs`：`Published`/`Polled` 增加 `alternates`（`Vec<(SearchKind, Match)>`），worker 把本窗最多 `CANDIDATE_ALTERNATES_LIMIT = 4` 条候选连同来源带回；owner 侧 `probe_with_discovery` 把它们推进统一候选池。补查没过主路门槛时不再清掉 `runner_up`，Rescue 提名可继续作为第二路提名。测试：`j07_published_alternates_are_polled_with_their_source`。 |
| J08 完善 Rescue 计算阶段预算检查 | 已实现 | `radio.rs`：`discover_rescue` 三个阶段（Bandpass 40% / ExtraPhase 70% / HighDensity 100%）在阶段预算用尽时置 `budget_limited`，并把阶段结局记为 `Partial`；全局预算耗尽时后续阶段记 `NotRun`。波形精验循环除 200 ms 内部上限外，同时检查任务/阶段截止时刻，预算用尽即收手并计入 `over_budget`。测试：`j08_stage_budget_marks_the_job_limited`、`v7_01_expired_rescue_budget_marks_every_stage_not_run`。 |
| J09 音乐电台共享实际流式计算实例 | 已实现 | 新增 `src/broadcast_front.rs`：`BroadcastFront` 按采集率与视图维护一条共享时间线（`ContinuousPcm` 重采样 + `Extractor` 指纹），先到的消费者推进时间线，后到的消费者按自己的时间区间取指纹与位置，两个频道各用**自己的** `StreamSession` 与库查 postings，票数绝不跨频道合并。`StreamSession::push_prints` 支持直接套用共享指纹。`plugin/mod.rs`：Radio 与 Music 共享同一个 `BroadcastFront` 实例（对齐上游 `BroadcastFront`「一个下混抽取器由电台与音乐共享」）。测试：`two_consumers_share_one_extractor_and_see_the_same_fingerprints`、`a_lagging_consumer_reads_the_same_prints_without_refeeding`、`consumers_with_different_packet_splits_get_every_print_once`。 |

## 设计说明

- **J01 与 J02 的分工**：J01 让「按轨索引」在准备阶段就生成并随资源下发，运行期不再整库扫描；
  J02 保证在没有预生成索引、需要现场转置时，转置结果按真实 LRU 缓存、并发请求只算一次。
  两者一起覆盖上游 `compact_postings.py` 的 `track_postings` 优先与 `_reference_tracks` LRU 语义。
- **J05 与「不跨变体求和」不冲突**：备选只解决「过早淘汰」，票数、位置与证据身份仍按变体分开记录；
  最终仍是单一胜者，第二路/备选要过 owner 侧独立声学复核。
- **J07 与候选预算**：`alternates` 只携带提名，不携带事实；第二路仍由 `adjudicate_second_lane`
  按 `LANE_VERIFY_LIMIT` 逐个复核，避免一次窗口做无界的波形验证。
- **J09 的时间线**：共享前端按输入时间区间分发指纹，容忍两个频道的包边界不同、进度不同；
  断流或格式变化时按 GAP/BACKLOG 判定为新段并重建前端。

## 验证

- `cargo fmt`、`cargo check --all-targets --locked` 通过。
- `cargo test --locked -- --test-threads=1`：**750 passed / 0 failed**（含新增 J02/J05/J07/J08/J09 用例）。

## 发布记录

- 分支：`main` 发布提交 `9a13286` 同步至 `task/audio-v2-v4`；annotated tag `v2.25.0` 指向
  `9a13286`（tag 对象 `f6b8ef2283131ad6338cb22eabcbffc871b75afa`）。发布后 `3a0fd4c`
  （runner-up 注释补充）已同步两个分支；该提交不在 tag 内。
- Windows tag 发布构建：run `49688015898`
  （https://github.com/mpegavi/HearClear/actions/runs/49688015898），success。
- Release：https://github.com/mpegavi/HearClear/releases/tag/v2.25.0
  （published_at 2026-12-16T00:59:19Z），资产 `HearClear-v2.25.0-windows-x64.zip`
  （31,584,779 字节，sha256 `754eacfba7387dc3176c0c3f031ca8dca71687acf33480f937cbbdcc4486a1d5`）。
- 公开更新源 `hearclear-updates` 的 `version.json` 已更新为 2.25.0，zip/size/sha256 与
  GitHub Release 资产一致。

## 如实保留的差异与阻塞

- **闭源上游 native 前端与索引格式不移植**；只按 GPL Python 规则重写。
- **Opus 解码、真实 unified 资源包、Windows 实机长时验收**仍需真实素材/环境。
- **真实同源音频对照（I11 对应项）仍为 BLOCKED**：本机与上游仓库都没有真实音频与标注。
- 上游 `conversation.py` 的 `details()` 诊断字段与 `_verify_position` 全路径仍未移植。
- `plugin/mod.rs` 只在 Windows 编译，本地只能做跨平台的 `BroadcastFront` 与 `Stream` 单测，
  Windows 端由 CI 验证。
