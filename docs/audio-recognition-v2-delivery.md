# 全频道音频识别收尾改造 V2 · 交付记录

基线：HearClear v2.16.0（main `67630dc`）
发布：HearClear v2.19.0（上一版本 v2.18.0）
需求与评审结论：[audio-recognition-v2-requirements.md](audio-recognition-v2-requirements.md)
前序交付：[audio-recognition-v1-delivery.md](audio-recognition-v1-delivery.md)
V3 联合整改（警情卡、NPC、双路警频与真实元数据回放）：
[recognition-police-v3-delivery.md](recognition-police-v3-delivery.md)

本轮做了两件事：修掉「警情卡标题出现 2 个」这个可见缺陷；把上游 V2 方案
（A01–A13）逐条拉回 v2.16.0 源码核对，给出实施批次与取舍。
识别链的 P0 改造按核对结论排批次，批次 0–4 与批次 6 已完成（见第三、四节）；
批次 5 只保留基准要求，未做共享前端重构。

## 提交一览

| 项 | 提交 | 范围 | 分支 | 验证 |
| --- | --- | --- | --- | --- |
| 双标题修复 | `63a7a63` | 警情卡内渲染重大事件，不再额外弹独立警情窗口 | `task/police-dual-title` | `cargo test --lib` 515 passed；Windows CI run 49286937304 success |
| 批次 0 · 基础 | `d4154c9` | 回放保留原始声道 + 多实例评分（A11 前半） | `task/audio-v2-b0` | `cargo test --lib` 541 passed；Windows CI run 49327172314 success |
| 批次 1 · P0 | `175e36b` | A01 + A02 + A04：双路提交原子化、窗口身份节流 | `task/audio-v2-b1` | `cargo test --lib` 全绿；Windows CI run 49326566053 success |
| 批次 2 · P0 | `5001aa4` | A03 + A07 + A10：视图计划、段重置、视图证据 | `task/audio-v2-b2` | `cargo test --lib` 546 passed；Windows CI run 49328500525 success |
| 批次 3 · P0 | `f088ca3` | A05 残差后台有界任务；A11 双路 / 实时混音回放 | `task/audio-v2-b3` | `cargo test --lib` 568 passed；Windows CI run 49348215820 success |
| 批次 4 · P1 | `8a99cfb` | A06 NPC 确认与动态挑战；A08 证据集合有界；A12 诊断补全 | `task/audio-v2-b4` | `cargo test --lib` 570 passed；Windows CI run 49356167783 success |
| 批次 6 · 独立 | `273f5ce` | A13 警情卡收尾：位置老化、威胁来源、徒步方向、车辆独立高亮 span | `task/audio-v2-b6` | `cargo test --lib` 573 passed；Windows CI run 49356167783 success |

## 一 · 警情卡标题出现 2 个

### 根因

警情卡本来有两套渲染路径：

1. `HudPanel::render` 里的警情卡本体 —— 标题「警情动态」在卡内第一行。
2. `police_alert` 独立窗口 —— 一块半透明横幅，y 落在 154..242。

卡片的标题行正好在 y 152..182，两块区域重叠，横幅把卡片标题那一行盖住了，
用户看到的就是「上面一个标题、下面又冒出一个标题」。

### 修复

删掉独立的 `police_alert` 路径，重大事件改成卡内一行普通行：

- 移除 `police_alert` 窗口、`alert_panel` / `simple_card` / `notice_panel` 入口，
  以及 `LayoutInputs.alert` 字段与对应布局计算。
- 警情卡内部新增 `Event` 块：级别用 `Tone::ThreatConfirmed` / `ThreatPossible`，
  事件描述走 `fact_text` + `tone_for`，与其它块同一套行高与配色。
- 一行事件在卡里只出现一次，不会被当成第二个卡头。

### 测试

- `src/police_status.rs::a_major_event_is_written_once_on_the_card`
  —— 警情事件只写一遍。
- `src/plugin/overlay.rs::the_major_event_line_is_drawn_once_inside_the_card`
  —— 用 `CardLayout::measure` 排版后统计含事件文本的行数恰好为 1，
  并断言卡头里不含事件文本。
  改动前该测试不存在；改动后 `cargo test --lib` 515 passed / 0 failed。

`src/plugin/` 整体是 Windows-only，本机没有 `x86_64-pc-windows-msvc` 目标，
类型正确性由 Windows CI（build-windows.yml）把关。

## 二 · V2 方案 A01–A13 评审

结论：13 条里 12 条成立，1 条（A06）部分成立且已有基础；**没有一条被判不成立**。
逐条证据、需求与验收见 [audio-recognition-v2-requirements.md](audio-recognition-v2-requirements.md)。

### 结论速览

| 编号 | 结论 | 落点 |
| --- | --- | --- |
| A01 双路提交被新主路清空 | 成立 | 批次 1 |
| A02 候选阶段写事实 | 成立 | 批次 1 |
| A03 多视图重复 / 遗漏 | 成立 | 批次 2 |
| A04 同窗残差节流失效 | 成立 | 批次 1 |
| A05 残差跑在实时线程 | 成立 | 批次 3 |
| A06 NPC 参考峰确认不完整 | 部分成立（B4 已做参考峰门 / 挑战 / predicted） | 批次 4 |
| A07 格式 / 布局切换 | 成立 | 批次 2 |
| A08 `session_evidence` 无淘汰 | 成立 | 批次 4 |
| A09 音乐 / 电台不共享连续指纹 | 成立 | 批次 5 |
| A10 视图证据作用域缺失 | 成立（部分已有） | 批次 2 / 5 |
| A11 回放评估缺口 | 成立 | 批次 0 / 3 |
| A12 诊断口径不足 | 成立 | 批次 4 |
| A13 警情卡收尾 | 部分成立（U01–U06 已做，4 个剩余点成立） | 批次 6 |

### 修正后的批次计划

| 批次 | 范围 | 退出条件 |
| --- | --- | --- |
| 0 · 基础 | 回放读取保留原始声道 + 格式日志；P0 失败复现测试 | 每个 P0 有一条会失败的测试；真实资源基准标 BLOCKED 不阻塞 bug 修复 |
| 1 · P0 | A01 + A02 + A04 同一提交 | 新锁与续跟一致；失败复现转绿；断言最终广播输出与警情事实 |
| 2 · P0 | A03 + A07 + A10 必要部分 | L 为 primary 时仍有 mid 救援；hint 失败不重复执行；格式变化无旧状态残留 |
| 3 · P0 | A05 残差后台有界任务；A11 双路 / 实时混音回放 | 注入 2.9 秒慢任务时主路仍能续跟；队列有界；旧结果不发布 |
| 4 · P1 | A06 NPC 两种模式与动态挑战；A08 集合淘汰；A12 全链路统计 | 两种模式分别回放并分别报告；60 分钟压力容量有上限 |
| 5 · P1 | A09 / A10 剩余共享特征与性能调度 | 基准证明收益才落地；单独可回退 |
| 6 · 独立 | A13 警情卡小修；全量 Windows CI 与实录验收 | 不影响识别链；独立提交 |

与原方案批次的三处差异：

1. 回放工具提到批次 0 —— 所有 P0 验收都依赖它，且它同时是 A11 的前提。
2. A01 / A02 / A04 合并为同一提交 —— 三者是同一个根因（候选期副作用），
   分开做会出现「修了车道又污染事实」的中间态。
3. A05 残差后台化推迟到批次 3 —— 先把候选污染修掉再搬后台，否则要搬两遍。

### 主要取舍

- **A05 实现选项**：选方案 (a) —— 主线程从既有缓存提取有界、不可变 `Arc` 参考波形与对齐参数，
  后台只做残差提取与检索。理由：主线程的 `Police.bank` 可变，直接借用会争抢。
  仍不跨线程共享 Radio / Status / Overlay。
- **A03 不上完整 ViewPlan 框架**：分两步做（mid 优先选主视图 + `visited` 集合跳过已查视图），
  真正「近似去重」等回放数据证明收益再做。
- **A07 业务层不随格式变化自动推断追捕结束**；`status.forget` 仍只在真正断流时调用。
  「格式变化是否清警情业务事实」列为产品决策项。
- **A13 剩余四点**（普通位置无「最后已知位置」文案、威胁来源不要求 Police、
  徒步方向固定写「行驶」、车辆组件单 span）单独提交，不改配色、布局与 420 px 高度。

### 门禁

方案 §10.3 的「复杂混音召回 +5 个百分点 / 全频道 CPU −15%」没有真值标注支撑，
本轮只作观测指标，不作验收门禁。P0 硬门禁是这四类必须为 0：
状态污染、双路丢失、未确认事实提交、旧段结果发布。

## 三 · V2 识别链 P0 改造（批次 0–3）

### 批次 0 · 基础 —— 回放读取 / 多实例评分（`d4154c9`，`task/audio-v2-b0`）

- `src/wav.rs`：新增保留原始声道的 `WavViews` 与 `read_views` / `read_all_views`；
  旧 `Wav::read` 的声道平均语义不变，不能分离的格式直接拒绝。
- `src/benchmark.rs`：`MultiLabels` 标注格式（channel / lane / audio_id / occurrence /
  start / end / 参考位置 / aliases / allow_prediction / negative）与 `score_truths`；
  按频道、车道、录音、发生实例、时间窗匹配，支持重叠实例、负样本、别名。
- `src/bin/hearclear-check.rs`：`--score-multi`（`--pace realtime|offline`、
  `--interval`、`--single-push`、`--speed`）。
- `src/radio.rs`：`Stream::partner_locked` 暴露第二路。
- 新测试：`benchmark::…`（`one_detection_satisfies_at_most_one_instance`、
  `the_two_lanes_are_matched_separately` 等）、`wav::…`。
- 验证：`cargo test --lib` 541 passed / 0 failed；Windows CI run 49327172314 success。

### 批次 1 · P0 —— A01 + A02 + A04（`175e36b`，`task/audio-v2-b1`）

- A01 / A02：第二路提名只写入 `lane_proposal`（`stage_lane` 候选），候选期不碰已提交的
  `partner` 与警情事实；主路这一窗确认落位时 `commit_lane` 与主路一起做联合拟合、
  车道规则与事实写入，主路没落位就随窗口丢掉。
- A04：`residual_window_open` 按窗口身份节流：同一时刻（同一窗）只算一次请求，时钟回跳不算重复。
- 新测试：`a_partner_proposal_waits_for_the_main_route`、
  `a_failed_candidate_does_not_drop_the_committed_partner`、
  `a_residual_request_in_the_same_window_is_not_asked_again`。
- 验证：Windows CI run 49326566053 success。

### 批次 2 · P0 —— A03 + A07 + A10（`5001aa4`，`task/audio-v2-b2`）

- A03：`primary_view`：NPC / 警频有声时优先 mid，mid 静音才退到最响的原始声道；
  `remaining_views` 让每条视图每窗最多查一次；`view_hint` 指向胜出视图。
- A07：采集率 / 视图布局变化即新声学段，`reset_acoustic_state` 清声学层（锁定、第二路、
  视图提示、发现线程、序列、待定候选），不动业务事实；视图长度不一致退化成只用 mid
  并记 `view_missing`。
- A10：`ViewHit` 带视图下标（`view`），胜出视图的音频用来复核 / 续接 / 会话。
- 新测试：`every_channel_queries_the_mid_when_it_hears_sound`、
  `a_view_is_searched_at_most_once_per_window`、`a_layout_change_resets_the_acoustic_state`、
  `an_unaligned_packet_is_counted_as_missing_views`、`the_chosen_view_reports_which_channel_won`。
- 验证：`cargo test --lib` 546 passed / 0 failed；Windows CI run 49328500525 success。

### 批次 3 · P0 —— A05 残差后台有界任务 + A11 双路 / 实时混音回放（`f088ca3`，`task/audio-v2-b3`）

- A05：`ResidualWorker`（仅警频、`Radio::open_searcher` 自开线程）收 `ResidualTask`：
  主线程只持有界不可变 `Arc` 参考快照与对齐参数并入队（1 在途 + 1 最新待处理）；
  后台做滤波、相减、哈希、倒排检索；搜索循环有 deadline 与 epoch 检查点。
  结果落地前核对 epoch / 窗口 / 主路实例并按当前位置重对齐，再在原始 PCM 上独立复核
  （残差票数只提名，不直接确认警情）。诊断新增 `residual_attempted` / `suppressed` /
  `throttled` / `queued` / `expired` 与拒绝原因。
- A11：`--score-multi` 支持 `--mix WAV [--mix-offset] [--mix-gain] [--mix-channel] [--mix-lane]`
  （可重复），`WavViews::mix` / `trim` 按 offset 把混音折进指定频道的车道；实时 / 离线
  都能回放，主路 / 第二路各对自己的真值实例评分。
- 新测试：`residual_worker::…` 6 个；`benchmark::replay_tests` / `wav::…` /
  `hearclear-check` 的 mix 相关测试。
- 验证：`cargo test --lib` 568 passed / 0 failed；`cargo check --all-targets` 0 warning；
  Windows CI run 49348215820 success。

## 四 · V2 批次 4–6 交付

### 批次 4 · P1 —— A06 + A08 + A12（`8a99cfb`，`task/audio-v2-b4`）

- A06：NPC 提名的真实语音确认走统一 `npc_admit`（参考峰确认 + 作用域检查 +
  独立见证），正常路径与后台发现路径共用；`Completion` 不再绕过声学准入。
  保留 2 秒周期挑战，并加入接近录音结束、旧锚点覆盖下降、新鲜候选竞争等事件触发，
  同一窗口去重、最小间隔 0.5 秒；新增 `npc_predicted_generated` / `shown` / `corrected`
  与 `npc_challenges` / `npc_challenge_events` 计数，预测仍不写警情事实、不计独立证据。
- A08：`session_evidence` 改为高水位表 + 硬容量 256 的 `SessionEvidence`，
  按轨道保留高水位、淘汰最低水位并记下淘汰下界，旧身份不会被重新当作新证据；
  `reset` 清空全部水位。
- A12：`residual_published` 只按 `commit_lane` 最终提交计数，拒绝原因补到
  lane / main_duration / partner_duration / no_reference / fit / commit lane busy；
  新增显示抑制 `display_suppressed` 与 NPC 预测/挑战统计，补齐 `since` / `merge` 增量。
- 新测试：`npc_challenge_fires_near_the_end_and_deduplicates_a_window`、
  `evidence_stays_bounded_and_never_reuses_a_consumed_identity` 等。
- 验证：`cargo test --lib` 570 passed / 0 failed；`cargo check --all-targets` 0 warning。

### 批次 6 · 独立 —— A13 警情卡收尾（`273f5ce`，`task/audio-v2-b6`）

- 普通位置自然老化时写「最后已知位置：…」，保留已知位置的来源前缀与原有地点语义。
- `threat_view` 的 confirmed 只在来源为 Police 时才用确认文案；未知来源 confirmed
  改为「通报持械 / 通报重武装」并保留可能级配色。
- 徒步（foot / on_foot）方向文案由「向北行驶」改为「向北移动」。
- 车辆拆成颜色、型号、年代、级别、方式、修饰、动作等独立文字 span，仅对应组件
  改色时只重画该片段；车型 span 不再因颜色变化而重画。
- 新测试：`a_walking_direction_says_moving_not_driving`、
  `a_confirmed_threat_without_a_police_source_is_reported_not_confirmed`、
  `a_stale_known_location_becomes_a_last_known_position` 及组件 revision 断言更新。
- 验证：`cargo test --lib` 573 passed / 0 failed；`cargo test` 全绿；`cargo fmt` 通过。

## 未做项

- 批次 5 未实施：A09 / A10 共享连续指纹与调度重构只保留基准要求，未在基准证明收益前
  改动连续特征与多视图路径。
- 真实资源回放基准：真实资源包当前不可得，基准标 BLOCKED，
  批次 0 先用合成 fixture 与注入式慢任务做端到端，不用合成结果冒充真实识别率。

## 验证记录

| 范围 | 结果 |
| --- | --- |
| `cargo test --lib`（双标题修复后） | 515 passed / 0 failed |
| `cargo test --lib`（批次 0 后） | 541 passed / 0 failed |
| `cargo test --lib`（批次 2 后） | 546 passed / 0 failed |
| `cargo test --lib`（批次 3 后） | 568 passed / 0 failed |
| `cargo test --lib`（批次 4 后） | 570 passed / 0 failed |
| `cargo test --lib`（批次 6 后） | 573 passed / 0 failed |
| `cargo fmt` | 通过 |
| Windows CI（`task/police-dual-title`） | run 49286937304 success |
| Windows CI（main v2.16.0） | run 49259124486 success |
| Windows CI（`task/audio-v2-b0`） | run 49327172314 success |
| Windows CI（`task/audio-v2-b1`） | run 49326566053 success |
| Windows CI（`task/audio-v2-b2`） | run 49328500525 success |
| Windows CI（`task/audio-v2-b3`） | run 49348215820 success |
| Windows CI（v2.17.0 发布，tag） | run 49350576001 success |
| GitHub Release v2.17.0 | `HearClear-v2.17.0-windows-x64.zip`（31,160,069 bytes） |
| Windows CI（v2.18.0 发布，tag） | run 49356167783 success |
| GitHub Release v2.18.0 | `HearClear-v2.18.0-windows-x64.zip`（31,168,172 bytes） |
