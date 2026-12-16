# 上游匹配算法整改交付（v2.27.0）

基线 v2.26.0（`aa05a98`）。本批依据用户列出的 L01–L06 清单与上游 GPL Python 规则
（`Veyra-LocalizationPlus-main/scripts/gamesub/python/gamesub/`），处理共享前端音频空档
时的 generation 同步、NPC 实时线程等待后台参考扫描、统一候选池的来源声道与窗口身份、
按实际声学证据排序、五来源候选统一裁决时机与复核预算，以及 NPC 参考验证缓存与声道 /
PCM 的绑定。仍然只移植 Python 规则，不复制闭源 native 代码与上游资产。

## L01–L06 状态

| 项 | 状态 | 改动与测试 |
|---|---|---|
| L01 修复共享前端音频空档时 generation 未变化 | 已实现 | `broadcast_front.rs`：抽出 `advance_generation`（推进 generation、记录 `break_at`、重置所有视图时间线），`note_break` 与 `process` 共用；`process` 在检测到当前视图时间线出现超过 `GAP_SECONDS` 的空档时调用它，旧的「只重置发现空档的视图」分支删除。空档与显式断点现在对共享代数完全等价，其它消费者下一次 `process` 也会看到新 generation 并一起重置。测试：`a_gap_in_the_input_moves_the_shared_generation_for_every_view`（视图 0 出现空档后 generation 0→1，视图 1 下一块也看到 gen 1，空档前时间段的旧指纹不再重放）。 |
| L02 NPC 实时线程禁止等待后台参考扫描 | 已实现 | `compact.rs`：新增 `Compact::open_for_player`（`open_with_policy(..., scan_allowed = false)`），打开时不再调用 `prepare_reference_cache`，`reference_rows` 在 `pending` 等待之前就拒绝禁止扫描的实例，只读取共享缓存里已有的行。`library.rs`：新增 `Library::open_player`，`Radio::open_with` 对播放线程的 NPC 频道使用它。`scan_allowed = true` 的既有实例仍走原单飞等待路径。测试：`l02_forbidden_player_never_waits_for_a_background_scan`（后台扫描占住 `pending` 时，禁止扫描实例立即返回 "not allowed" 错误而不阻塞；共享缓存里的行照常命中）。 |
| L03 统一候选池保留来源声道及窗口身份 | 已实现 | `radio.rs`：新增 `PoolIdentity { view, window }` 与 `Radio::pool_window`（`analyze` 每窗用 `window_key` 更新），`PoolEntry` 保存 `identity`；`pool_push_evidenced` 的同一发生实例去重只在本窗同一声道身份内进行，不同视图 / 不同窗口的提名各自成条；`adjudicate_second_lane` 只挑当前身份的条目复核，别路 PCM 绝不拿来复核别路身份的提名。测试：`l03_pool_keeps_source_view_and_window_identity`（同一发生实例跨 view / 跨窗口各成条，重复计数为 0，裁决只动当前身份条目）。 |
| L04 按实际声学证据进行候选质量排序 | 已实现 | `radio.rs`：新增 `PoolEvidence { votes, correlation, verified, age }`；`candidate_quality` 改为按（是否已过声学复核 → 不同哈希票数 → 声学相关度 → 证据年龄 → 观测新鲜度 → 提名先后）排序，来源标签不再参与排序；`pool_push_evidenced` 用证据计算质量并在更好提名到来时替换旧条目。证据接线：Sequence 取 `SeqMatch.hashes`（`Sequenced` 新增 `*_votes` 字段）；Fast/Rescue 取本窗 `feed.props` 中同轨同位置（`track_error` 容差内）的最大票数，退回 `diagnostics.best_votes`；Stream 取 `SessionHit.votes` / `age`；Residual 在 `ResidualOutcome` 新增 `nomination_votes` 并随提名回传，相关度取 `outcome.corr`、年龄取结果年龄。测试：`k06_adjudication_verifies_candidates_in_quality_order`（按证据而非来源排序）、`l04_candidate_quality_orders_by_acoustic_evidence_not_source`（残差提名证据最强先复核，并直接核对质量序比较规则）。 |
| L05 五来源候选统一裁决时机及复核预算 | 已实现 | `radio.rs`：新增 `settle_window`（先收上一窗后台残差提名，再统一调用 `adjudicate_second_lane`，最后只在第二路仍空且本窗无提案时请求下一窗残差）与 `residual_eligible`；`probe_with_discovery` 的 `finish` 闭包统一走 `settle_window`，原序列 / 流式 / 提案路径上的三处提前 `adjudicate_second_lane` 调用删除；直接警频路径的 `residual_partner` 改为同一 `settle_window`。复核预算挂在 `Radio::pool_verify_attempts`（每窗重置），主提名与同源变体顶替都计入同一份 `LANE_VERIFY_LIMIT`，同一窗后续裁决看到已花次数；`take_residual` 拆为 `take_residual_nominations`（生产路径，交统一裁决）与测试包装。测试：`l05_five_sources_share_one_window_budget`（五来源同窗入池，第一次裁决恰好复核 `LANE_VERIFY_LIMIT` 次，第二次裁决不再新增复核与预算消耗）。 |
| L06 NPC 参考验证缓存绑定实际声道及 PCM | 已实现 | `radio.rs`：新增 `NpcStartupVerification`（PCM 指针 / 长度 / FNV-1a 内容哈希、view、time、track、position、核验结果）与 `pcm_identity`；`npc_verify_position` 只在全部字段匹配时复用缓存，同地址但 PCM 内容被改写会重新核验，声道（view）变化同样重新核验；`reset_segment` 清空缓存。测试：`l06_position_verification_cache_is_bound_to_view_and_pcm`（同观测复用不增参考行；原地改写 PCM 增加参考行；切换 `view_probe` 再增加参考行）。 |

## 设计说明

- **L01 与 K01**：K01 引入了共享 generation 与显式断点，但输入时间线空档当时只重置了
  发现空档的那一路视图。L01 把空档提升为共享前端事件，使每个消费者的流式会话、票数与
  候选都在同一段边界上丢弃旧证据。
- **L02 与 K03**：K03 禁止了实时线程的整库转置与无上限等待，但 `reference_rows` 仍可能
  在别的线程正在扫描该录音时先进入 `pending` 条件的 `wait_timeout`。L02 让播放线程实例
  在打开时就不触发后台预扫描，并在查询时先于等待拒绝扫描，只读共享缓存。
- **L03 与 L04**：候选池条目带来源声道与窗口身份，保证复核始终使用产生该提名的 PCM；
  质量序只看可核对的声学证据，来源只用于诊断计数与残差标记，不再决定谁先拿到复核预算。
- **L05**：五来源提名先全部进入池子，主路确认后在同一时机结算一次；预算计数挂在
  `Radio` 上而不是某一次裁决调用里，避免同窗迟到来源获得额外预算。
- **L06**：上游 `conversation._startup_verification` 把验证结果绑定到 PCM 对象、结束
  位置与完整命中。Rust 侧没有 Python 对象身份，改用 slice 地址 + 长度 + 内容哈希 + view
  作为稳定身份，并随声道切换或 PCM 变化失效。

## 验证

- `cargo fmt`、`cargo fmt --check`、`cargo check --all-targets --locked` 通过。
- `cargo clippy --all-targets --locked`：改动处无新增告警（既有告警未动）。
- `cargo test --locked -- --test-threads=1`：**767 passed / 0 failed**（含新增用例）。

## 发布记录

- 分支：`main` 发布提交 `4402409` 同步至 `task/audio-v2-v4`；annotated tag `v2.27.0` 指向
  `4402409`（tag 对象 `17361ee51a2565fdf42ce0b8fcedd561ef67eed6`）。本段发布记录提交不在 tag 内。
- Windows tag 发布构建：run `49710145818`
  （https://github.com/mpegavi/HearClear/actions/runs/49710145818），success。
- Release：https://github.com/mpegavi/HearClear/releases/tag/v2.27.0
  （published_at 2026-12-16T03:31:19Z），资产 `HearClear-v2.27.0-windows-x64.zip`
  （31,600,224 字节，sha256 `dc691521ff07d742c8eaa62de9319d736ea1ee9950713d4e442d100fdc7371b8`）。
  已通过认证 API 资产地址下载复核：下载大小 31,600,224 字节、sha256 与 Release API 报告的
  `size` / `digest` 一致。
- 公开更新源 `hearclear-updates` 的 `version.json` 已更新为 2.27.0（published 2026-12-16，
  zip/size/sha256 与 Release 资产一致）；镜像 Release `v2.27.0` 资产大小与 sha256 同样一致。

## 如实保留的差异与阻塞

- **闭源上游 native 前端与索引格式不移植**；只按 GPL Python 规则重写。
- **Opus 解码、真实 unified 资源包、Windows 实机长时验收**仍需真实素材/环境。
- **真实同源音频对照（I11 对应项）仍为 BLOCKED**：本机与上游仓库都没有真实音频与标注。
- `plugin/mod.rs` 只在 Windows 编译，本地只能做跨平台的 `BroadcastFront` / `Stream` 单测，
  Windows 端由 CI 验证。
