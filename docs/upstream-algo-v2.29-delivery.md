# 上游匹配算法整改交付（v2.29.0）

基线 v2.28.0（`f644135`）。本批依据用户列出的 N01–N06 清单继续整改警频第二路跨声道裁决、
流式候选收集、Fast/Rescue 证据身份与第二路备选/联合拟合预算，并补上双路跨声道成功发布的
正例测试。仍然只移植上游 GPL Python 规则，不复制闭源 native 代码与上游资产。

## N01–N06 状态

| 项 | 状态 | 改动与测试 |
|---|---|---|
| N01 第二路裁决覆盖全部有效声道，而非仅主路声道 | 已实现 | `radio.rs`：`adjudicate_second_lane_views` 接收全部视图 PCM，按当前复核窗口与有效非空视图筛选候选池条目；每条提名用自己的 `views[entry.identity.view]` 做声学复核并保存该声道 PCM 进提案，绝不用主路声道 PCM 验证别路提名。`analyze` 在警频多视图时为主视图之外的有效声道重采样出对应 PCM 并调用 `settle_window_views`；单视图测试入口 `adjudicate_second_lane` 保留。测试：`n01_second_lane_adjudication_covers_all_valid_views_with_their_own_pcm`（静音主路声道的条目失败、侧声道条目通过，且提案样本来自侧声道）；L03 用例同步更新为多视图/复核窗口语义。 |
| N02 流式候选收集不受主路声道提示及提前返回影响 | 已实现 | `radio.rs`：新增 `window_stream_hits`；`analyze` 在设置 `pool_window`/`view_probe` 后、NPC 音量门等任何探测分支与提前返回之前调用 `collect_window_stream_nominations`，一次覆盖全部非空视图（广播按视图独立过 lead 门，其余频道每视图取首条），记录证据并按 `hit.view` 与 `pool_window` 推入 Stream 候选池；`probe_with_discovery`/`push_stream_nomination` 复用当前视图已收集命中，不重复计数/入池；同步 `discover` 优先使用当前视图已收集提名；`independent_witness` 同时暂存 `session_hits` 与 `window_stream_hits` 保持见证独立；`begin_job`/`reset_segment`/`analyze` 清理该状态。测试：`n02_stream_nominations_are_collected_on_all_views_before_early_returns`（NPC 音量门提前返回下仍收集两路视图 Stream 条目）。 |
| N03 Fast、Rescue 候选分别保留原始证据身份 | 已实现 | `radio.rs`：新增 `PolledCandidate { matched, source, key, view }`；`Discovery::poll` 从 `Published` 填充每条候选自己的搜索类别、原始证据窗口 `key` 与视图 `view`；`poll_discovery` 合并 Rescue 时不再把 Fast 或 Rescue 的身份写进对方的字段；`probe_with_discovery` 逐条调用 `pool_push_evidenced_identity`，保留各自来源类别、原始证据窗口与视图（复核窗口仍为当前窗）。测试：`n03_fast_and_rescue_candidates_keep_their_original_evidence_identity`。 |
| N04 第二路备选独立证据及联合拟合预算 | 已实现 | `radio.rs`：`LaneProposal` 移除未复核的 `alternates` 字段，只保存已经用自己的来源声道 PCM 通过声学门的独立提案（仍受 `LANE_VERIFY_LIMIT` 复核预算与 `LANE_PROPOSAL_LIMIT` 上限约束），提交失败时按序尝试这些独立提案；新增每窗共享联合拟合预算 `LANE_JOINT_FIT_LIMIT = 2` 与 `lane_joint_fits`（随窗口重置），`commit_lane` 只在联合拟合结果能改变裁决（同声学组或候选未带波形确认）时调用 `two_sources`，预算耗尽记录 `joint_budget` 拒绝且不再拟合；不同声学组且已有波形确认的第二路保持不额外做联合拟合。测试：`n04_joint_fit_budget_bounds_verified_backup_proposals`、既有 `m06_commit_failure_tries_bounded_backup_proposals`。 |
| N05 双路警频跨声道成功发布正例测试 | 已实现 | `police_waveform.rs`：`Bank` 的 `packets` 改为 `Option<File>`，新增仅测试使用的 `Bank::with_cached`（缓存已解码/滤波参考，不依赖专有 packet 文件）；`reference` 命中缓存优先，缺失 packet 存储时返回 `None`。测试：`n05_cross_view_second_lane_publishes_with_its_own_evidence` 用合成参考缓存构造侧声道候选，经跨声道裁决、提交后验证 `partner` 落位、`second_published == 1`、警情事实计数增长且不同声学组已具备波形证据时不消耗联合拟合预算。 |
| N06 NPC音乐遮盖真实音频对照 | **BLOCKED** | 工作区没有可用的真实游戏/NPC 音频（含音乐遮盖）素材或标注：按扩展名检索整个工作区（排除 `target/`）仅命中 Cargo registry 中一个 `metadata-only.flac` 示例文件，没有可播放的真实音频；上游 GPL 参考仓库与 `police-db` 只有元数据/倒排索引/压缩参考，没有真实录音素材。缺少真实音频与标注时无法做可复现的 NPC 音乐遮盖对照，未伪造 PASS 结果，保持 BLOCKED，待提供真实素材与环境后执行。 |

## 验证

- `cargo fmt`、`cargo fmt --check`、`cargo check --all-targets --locked` 通过。
- `cargo test --locked -- --test-threads=1`：**776 passed / 0 failed**（10 个测试目标，含新增 N01–N05 用例）。
- 对本次改动相关代码的 clippy 输出已检查，无新增警告；仓库既有的全局 clippy 警告不在本批改动范围。
- Windows 专属 `plugin/overlay.rs`、`plugin/mod.rs` 仍由 Windows CI 编译验证；本批未改动这两个文件。

## 如实保留的差异与阻塞

- **N06 NPC 音乐遮盖真实音频对照为 BLOCKED**：缺少真实游戏/NPC 音频与标注素材，不伪造结果。
- **闭源上游 native 前端与索引格式不移植**；只按 GPL Python 规则重写。
- **Opus 解码、真实 unified 资源包、Windows 实机长时验收**仍需真实素材/环境。
- **真实同源音频对照（I11 对应项）仍为 BLOCKED**：本机与上游仓库都没有真实音频与标注。

## 发布记录

- 分支：`main` 发布提交 `cf175e1` 同步至 `task/audio-v2-v4`；annotated tag `v2.29.0` 指向
  `cf175e1`（tag 对象 `38722906b78a8f275f6488303f8d42032b5a466f`）。本段发布记录提交不在 tag 内。
- Windows tag 发布构建：run `49719901540`
  （https://github.com/mpegavi/HearClear/actions/runs/49719901540），success。
- Release：https://github.com/mpegavi/HearClear/releases/tag/v2.29.0
  （published_at 2026-12-16T04:41:31Z），资产 `HearClear-v2.29.0-windows-x64.zip`
  （31,608,336 字节，sha256 `b2cc0d5d1341964b2da04d52cecc93a4bc0ec88c09168616e9937c479342b6c5`）。
  已通过认证 API 资产地址下载复核：下载大小 31,608,336 字节、sha256 与 Release API 报告的
  `size` / `digest` 一致。
- 公开更新源 `hearclear-updates` 的 `version.json` 已更新为 2.29.0（published 2026-12-16，
  zip/size/sha256 与 Release 资产一致）；镜像 Release `v2.29.0` 资产大小与 sha256 同样一致。
