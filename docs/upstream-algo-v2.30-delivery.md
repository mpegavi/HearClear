# 上游匹配算法整改交付（v2.30.0）

基线 v2.29.0（`cf175e1`）。本批依据用户列出的 O01–O07 清单继续整改警频第二路：正式状态保留
来源声道、续验移至跨声道最终裁决阶段、补双路多窗口正例、每视图保留有限流式备选、Fast/Rescue
完整保留候选及独立证据质量、续验与提交共享计算预算；真实双路音频与上游对照因缺少真实素材
保持 BLOCKED。仍然只移植上游 GPL Python 规则，不复制闭源 native 代码与上游资产。

## O01–O07 状态

| 项 | 状态 | 改动与测试 |
|---|---|---|
| O01 第二路正式状态保留来源声道 | 已实现 | `radio.rs`：新增 `partner_view: Option<ViewId>`，与正式 `partner` 同步维护；`LaneProposal` 新增 `view: ViewId`，`stage_lane` / `check_partner_confirmed_in_view` / `commit_lane` / `note_lane_in_view` 传递并保留提案来源声道；`partner_view` 在刷新、替换、过期、主路切换、重置与新段清空时保持一致，`note_lane` 兼容测试旧入口。测试：`o01_partner_formal_state_retains_source_view`（侧声道视图 1 的提案提交后正式状态保留 `ViewId(1)`）。 |
| O02 第二路续验移至跨声道最终裁决阶段 | 已实现 | `radio.rs`：移除 `probe_with_discovery` 中 `Beat::Continuation` / 普通胜出分支的 `refresh_partner` 调用；`settle_window_views` 在主路确认、全部有效声道 PCM 就绪后统一执行第二路续验，按 `partner_view` 取第二路自己的来源声道 PCM，来源声道缺失时绝不改用主路 PCM。测试：`o02_second_lane_continuation_runs_in_cross_view_settle`（主路声道为静音、侧声道有效，续验成功并推进位置/事实）。 |
| O03 双路持续播放多个窗口的正例测试 | 已实现 | 新增 `o03_dual_lanes_keep_playing_across_multiple_windows`：使用 `Bank::with_cached` 缓存主路（视图 0）与第二路（视图 1）合成参考，连续三窗 `12.0 / 12.25 / 12.5` 调用 `analyze`；验证两条车道持续保留、`partner_view == ViewId(1)`、第二路观察时间与位置随窗口推进、警情事实持续增加、不同声学组不消耗联合拟合预算。 |
| O04 每视图保留有限流式备选 | 已实现 | `radio.rs`：新增 `STREAM_ALTERNATE_LIMIT = 2` 与 `window_stream_alternates`；`collect_window_stream_nominations` 每视图保留领头命中并保留最多 2 条备选，逐条登记流式证据、按自己的视图/证据身份推入统一 Stream 候选池（`pool_push_stream_hit`），领头仍单独留在 `window_stream_hits`；`analyze` / `begin_job` / `reset_segment` 清理，`independent_witness` 暂存并恢复。测试：`o04_stream_collection_keeps_bounded_alternates_per_view`（视图 0 只保留领头 + 2 条备选，超界候选不被标记，视图 1 独立保留自己的领头）。 |
| O05 Fast、Rescue完整保留候选及独立证据质量 | 已实现 | `radio.rs`：`PolledCandidate` 新增 `evidence: PoolEvidence`；`WindowFeed` 新增 `candidate_votes` 保存 worker 有界候选全量票数（不受序列 ≥5 票门限制），Rescue 阶段同样导出自己的 feed 供证据计算；`Discovery::poll_with_tolerance` 用每条发布结果自己的 `candidate_votes` / `feed.props` / diagnostics 计算证据，Fast 与 Rescue 不共用证据；`poll_discovery` 合并 Rescue 时把 partner / proposal / alternatives 全部保留进候选槽或备选，不再因槽位已占而丢弃；`probe_with_discovery` 入池直接使用候选自身证据。测试：`o05_fast_and_rescue_keep_all_candidates_with_independent_evidence`（Fast 3 条 + Rescue 3 条全部保留，Rescue 低于序列票门的候选仍带各自精确票数进池，身份窗口不变）。 |
| O06 第二路续验与提交共享计算预算 | 已实现 | `radio.rs`：`refresh_partner` 续验消耗同一窗 `pool_verify_attempts`（达到 `LANE_VERIFY_LIMIT` 时不运行定向声学检查、不改车道状态）；同声学组联合拟合消耗同一 `lane_joint_fits`（达到 `LANE_JOINT_FIT_LIMIT` 时不再调用 `two_sources`）；`commit_lane` 沿用同一对预算计数，续验花掉的额度提交点不能重复获得。测试：`o06_second_lane_continuation_and_commit_share_compute_budgets`（复核预算耗尽后续验跳过，剩 1 次时由续验消耗；联合拟合预算由续验花掉最后一次后，提交点直接按预算拒绝）。 |
| O07 双路真实音频与上游对照 | **BLOCKED** | 工作区（含 `/Users/mpeg/Develop/ai/ai-gta6-hud`，排除 `target/`）按音频扩展名检索仅命中 Cargo registry 中一个不可播放的 `metadata-only.flac` 示例文件，没有真实双路警频音频及标注素材；上游 GPL 参考仓库与 `police-db` 只有元数据/倒排索引/压缩参考，没有真实录音。缺少真实音频与标注无法复现对照，未伪造 PASS 结果，保持 BLOCKED，待提供真实素材与环境后执行。 |

## 验证

- `cargo fmt`、`cargo fmt --check`、`cargo check --all-targets --locked` 通过。
- `cargo test --locked -- --test-threads=1`：**782 passed / 0 failed**（10 个测试目标，含新增 O01–O06 用例）。
- 对本次改动相关代码的 clippy 输出已检查，无新增警告；仓库既有全局 clippy 警告不在本批改动范围。
- Windows 专属 `plugin/overlay.rs`、`plugin/mod.rs` 仍由 Windows CI 编译验证；本批未改动这两个文件。

## 如实保留的差异与阻塞

- **O07 双路真实音频与上游对照为 BLOCKED**：缺少真实双路警频音频与标注素材，不伪造结果。
- **闭源上游 native 前端与索引格式不移植**；只按 GPL Python 规则重写。
- **Opus 解码、真实 unified 资源包、Windows 实机长时验收**仍需真实素材/环境。
- **真实同源音频对照（I11 / N06 对应项）仍为 BLOCKED**：本机与上游仓库都没有真实音频与标注。

## 发布记录

- 分支：`main` 发布提交 `4088054a19d3c365d20aa44e4880a6e9df13b05f` 同步至
  `task/audio-v2-v4`；annotated tag `v2.30.0` 指向 `4088054a19d3c365d20aa44e4880a6e9df13b05f`
  （tag 对象 `290b06f192fa4442f2dd6966542c06d195066d9e`）。本段发布记录提交不在 tag 内。
- Windows tag 发布构建：run `49725122581`
  （https://github.com/mpegavi/HearClear/actions/runs/49725122581），success
  （completed_at 2026-12-16T05:20:20Z）。
- Release：https://github.com/mpegavi/HearClear/releases/tag/v2.30.0
  （published_at 2026-12-16T05:20:12Z），资产 `HearClear-v2.30.0-windows-x64.zip`
  （31,593,040 字节，sha256 `6712eb23072c253da72ca8a423ad9e239bf1b7f77148f14a08fd43f990175b50`）。
  已通过认证 API 资产地址下载复核：下载大小 31,593,040 字节、sha256 与 Release API 报告的
  `size` / `digest` 一致。
- 公开更新源 `hearclear-updates` 的 `version.json` 已更新为 2.30.0（published 2026-12-16，
  zip/size/sha256 与 Release 资产一致）；镜像 Release `v2.30.0`
  （https://github.com/mpegavi/hearclear-updates/releases/tag/v2.30.0）资产大小与 sha256
  同样一致（镜像资产已下载复核）。
