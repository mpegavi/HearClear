# 全频道音频识别专项改造 V1 · 交付记录

基线：HearClear v2.15.0（`bcb2333`）
交付：v2.16.0
需求：[audio-recognition-v1-requirements.md](audio-recognition-v1-requirements.md)

本轮按「先改有用的」落实 V1 中可独立验收的部分：音频识别 B1–B5 五批，
以及警情卡 U01–U06 六项收尾。其余需要实录标定或更大调度的条目列在文末「未做项」。

## 提交一览

| 批次 | 提交 | 范围 | 分支 |
| --- | --- | --- | --- |
| B1 | `da19449` | 视图顺序无关的冲突判定；广播类固定 mid；单声道按立体声缺测 | `task/audio-b1`（未单独推送，含在 B2） |
| B2 | `2473ddc` | 重采样/会话清理；流式提名准入与证据去重；独立全库见证 | `task/audio-b2` |
| B3 | `d6ad9f6` | masked 续跟喂媒体立体声门；音乐换曲需独立近期证据 | `task/audio-b3` |
| B4 | `2fa743d` | NPC 流式提名走参考峰门；锁定 NPC 低频挑战；补全字幕标记 predicted | `task/audio-b4` |
| B5 | `3ab607e` | 警频残差第二路可达、序列两路结论、残差阶段诊断 | `task/audio-b5` |
| U01–U06 | `b3fe2cb` | 警情卡文案、场景配对、组件动画、动画终态帧 | `task/audio-u1` |

## B1 · 查询视图与冲突判定

- `loudest_view` / `query_view`：广播类（音乐、电台）固定用 mid 查询，不再被最响的
  原始声道替换；NPC 与警频保留最响视图策略。
- stereo 视图只在采集确实给出左右两路时才算数；单声道或布局未知返回缺测，
  不把同一份 mid 复制成 L/R 去算「均衡」。
- 同一冲突出现多个竞争者时取最强的那条（波形确认优先，其次票数），
  结果不再依赖视图遍历顺序。

## B2 · 声学段、流式提名与独立见证

- `apply_rate` / `Stream::reset` / `Radio::reset` 清理连续会话、重采样器、
  会话候选与已用证据，设备或格式变化后不再复用旧状态。
- 流式会话提名只作为线索：在合并处校验 `only_track`、NPC 范围与库内位置，
  同一份证据身份 `(track, latest_end)` 不会被当作两次新确认。
- `witness_verdict`：流式定向复核之后还要有一次不受提名范围影响的全库见证；
  见证缺席不锁定，见证另有结果时以见证为准。
- 会话命中的提名计入 `session_nominated` / `session_votes`，测试可从包里读到
  会话层贡献。

## B3 · 媒体立体声门与音乐换曲

- `overlap::verify_rows_matched` 返回 `VerifiedRows`，带每个被接受峰对的
  `(hash, query frame)`；`Radio::masked` 命中时把这批峰对记入 `media_pairs`
  并标记 `media_queried`，快速 masked 续跟也能推动媒体立体声门恢复。
- 媒体门仍要求平衡 L/R 观测；单声道缺测不会把 blocked 状态错误恢复。
- `switch_needs_distinct_evidence` 扩大到 Music：换曲同样要拿出旧录音解释
  不了的近期证据，避免旧曲被背景盖住时凭自己的峰换人。

## B4 · NPC 准入、说话人挑战与预测字幕

- `probe_with_discovery` 的流式提名分支按频道分流：Npc 改走
  `npc_confirm(seed, samples, time)`（参考峰对齐门），不再调用恒为 None 的
  `directed` / `landmark_only`。
- `npc_reference_agrees` 从 `npc_startup_verify` 拆出；锁定 NPC 每
  `NPC_CHALLENGE_SECONDS = 2.0` 秒低频调用 `npc_challenge` 整库（受
  `npc_scope` 限制）看有没有新说话人通过参考峰复核，有 challenger 就返回它，
  落空则照旧续跟。`npc_challenge_at` 在 reset 时清空。
- `Caption` 新增 `predicted: bool`（serde 默认 false 且 false 不序列化），
  目录桥接补全置 true；真实识别字幕与预测字幕在数据结构上分开。

## B5 · 警频残差第二路与序列两路

- `police_residual_nominate` 不再依赖 `self.locked`，接受显式已确认主路
  `Match`、原始样本与时间，提取参考 Bank、排除同轨同变体并保留最小重叠、
  相关度与残差能量门。
- 主线程在 `probe_with_discovery` 确认主路后（以及 `probe_channel` 的
  Police 早退路径）调用 `residual_partner`，每 `RESIDUAL_SECONDS = 1.0` 秒
  最多一次：残差提名 → `directed` / `PoliceStandard::Base` 独立声学验证 →
  `check_partner_confirmed` 联合验证（同源变体不允许）→ `adopt_partner`。
  任何一步失败只记账，不动主路。
- `WindowDiagnostics` 新增五个阶段计数并在 Police 诊断行输出：
  `residual_requested / nominated / verified / rejected / published`。
- 序列同窗最多两路不再丢弃：`Sequenced` 带 `second` 与 `continued_second`；
  `police_sequence_verdict` 消费 `step_many` / `continuations` 的全部结果并计数；
  `partner_lane` 按 Sequence→second、Continuation→continued_second 配对，
  且排除主路自身；第二路要自己过声学门，再经 `check_partner_confirmed`
  与主路联合验证，没有独立支撑时只发布主路。

## U01–U06 · 警情卡收尾

- **U01 历史化文案**：`aged_line` 对已过期（dimmed）的事实统一加
  「上次通报：」前缀（已有「上次通报/最后通报/最后已知」不重复），颜色转入
  Historical / 保持 ThreatHistorical；用于威胁、警方行动、追踪与人物行。
  `tracker_block` 不再硬编码 `Tone::Tracker`，改用 `tone_for(view)`。
- **U02 威胁来源与确定度**：监控来源写「监控报告持械/疑似持械」，目击者写
  「目击者报告持械/疑似持械」，恒为可能档；只有 `confirmed && !is_possible()`
  才允许「重武装嫌犯/确认持械」；未确认的重型词命中或 possible 一律
  「疑似持械」；否定仍写「未发现武器」。
- **U03 方向与载具**：`FactView` 新增 `report_source`（`KnownField.source`）；
  只有同一非空主体、同一报告（相同非空 `report_source` 或相同
  `reportOccurrence`）、`last_reported_at` 相等、时态/时间范围/确定度与
  报告来源相容时才合并。合并行的方向与载具片段各自带自己的
  `fact_refs`（`line_of_pieces` / `span_of_scope`），不再全算在载具上。
- **U04 组件级动画**：`KnownField` 派生 `component_revisions`（只看组件语义
  值键、不含组件时钟，时钟刷新与老化都不变）；`DisplaySpan` 新增
  `component` 与 `component_revision`；`span_of` / `span_of_scope` 标注组件
  身份与修订号；overlay 的 `row_revision` / `fragment_key` 在组件存在时用
  组件身份 + 组件修订号，整条事实级片段仍用原 `semantic_revision`。
- **U05 动画终态帧**：`render_policy::AnimationSettlement` 记录「上一帧上屏
  时动画尚未结束」的待提交状态。`redraw` 在有待提交时强制画一帧；
  `after` 只在 Commit 时按本帧 `animation_active` 更新，失败（Failed）或
  跳过（Skipped）保持待提交，隐藏（Hidden）清除。overlay 在绘帧后调用
  `after`，退出结束处重置。
- **U06 搜寻标题**：`heading` 先看当前 search 状态是否为 active，再决定
  历史跟丢的措辞：`("active", true)` →「正在搜寻 · 此前失去目视」，
  `("active", false)` →「失去目视 · 正在搜寻」，非 active 写「已下令搜寻 ·
  此前失去目视」或「失去目视 · 已下令搜寻」。

## 验证

| 项目 | 结果 |
| --- | --- |
| 本地 `cargo test --lib` | **514 passed / 0 failed** |
| 本地 `cargo test --bin hearclear-setup` | **9 passed / 0 failed** |
| 本地 `cargo check --all-targets` | 0 warning |
| `cargo fmt --check` | 通过 |
| Windows CI · B2（含 B1） | run `49249275016` · success |
| Windows CI · B3 | run `49250320351` · success |
| Windows CI · B4 | run `49251960108` · success |
| Windows CI · B5 | run `49254204883` · success |
| Windows CI · U01–U06 | run `49258289029` · success |

说明：本机为 macOS，`src/lib.rs` 中 `mod plugin` 仅在 `windows` 编译，
`src/plugin/overlay.rs` 的 U04/U05 改动由 Windows CI 编译与测试验证。

## 未做项

- **R15**：快搜主路、已有主路复核、第二路发现、增强残差救援四类任务的
  有界预算与调度表未拆；本轮只是让残差在主线程可达并做 1 秒节流。
- **R16 / R17**：连续会话仍只吃 `views.first()`；音乐/电台的共享重采样与
  共享哈希、流式前端共享仍需重采样链路改造。
- **R18**：发现线程队列的重复搜索、超时替换与自适应降频未改。
- **R19 / R20**：基准/CLI 未支持四频道与多视图、重叠实例的真实 WAV 评测；
  只补了会话音量计数与残差五阶段计数，尚无真实游戏实录的准确率、确认延迟
  与 CPU 占用标定。
- NPC 首锚点救援按包内数据统计的门限（`max(12, min_votes + 3)`、200ms、
  2× 领先）未在本轮单独调参；B4 的挑战以合成参考峰单测覆盖，未做实机
  对话回放。
- 警频残差的端到端真实 Bank 路径依赖本地真实资源包，单测只覆盖无 Bank
  时的 no-op 守卫；真实引擎复核仍需带资源包的 Windows 运行验证。
- U05 的终态帧只做调度层单测与 Windows 编译测试，未做真实桌面逐帧回放。
