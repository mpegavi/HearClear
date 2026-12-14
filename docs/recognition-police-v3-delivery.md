# HearClear V3 识别与警情卡联合整改交付记录

基线：v2.18.0（`3fcffb2` / 发布 tag `v2.18.0`），方案见
`docs/recognition-police-v3-requirements.md`，真实日志夹见
`tests/data/police_log_20261215.json`。

## 1. 实际改动

### 警情状态与显示（`src/police_status.rs`、`composer.rs`、`lifecycle.rs`）

- 标题统一裁决：`composer.rs::heading` / `core_key` 以同轮规范化阶段、目视、
  请求/进行中搜寻和来源/作用域裁决；独立 `visual_lost` 无 search 时输出
  「失去目视」，有 search 时按请求/下令/进行中组合；旧阶段降为「上次通报」。
- 来源与作用域：新增 `is_police_visual_source`、`report_source`、`StatusContext::scoped_loss`、
  `fact_starts_incident`。车辆/单位丢失只记 `scoped_loss`，不清除另一主体现行目视；
  未知来源、目击者、监控、追踪器不冒称警方重新目视。
- 警情周期：`Intelligence::apply` 在 `Incident::Ended` 时只接受明确的
  `fact_starts_incident`；空事实、补充外貌、旧报告与迟到事件不复活旧轮；
  `heat` 不等于终止。`Status::observe` 对同一实例去重。
- 方向：`split_location` / `direction_fact` 将 `route` 中仅有合法方向且无地点的
  情况转 `suspect_travel_direction` 独立槽，保留来源、主体、时间、确定度与
  actionPhase；`Fact::key` 分槽，方向不因车型/地点更新续期，20 秒自然隐藏。
- 车辆与人物：`vehicle_prefix` 区分确认观察「驾驶」、报告「通报载具：」、
  历史/疑似文案；`people_block` / `appearance_attribute_text` 将同人外貌属性
  自然组合并保持独立 span；`tracker_label_redundant` / `field_text` 去掉重复文案，
  按状态输出恢复/丢失/正常/未知；部署单位与阶段合并为自然 phrasing。
- 生命周期：`lifecycle.rs` 新增追踪器与部署阶段的新鲜/历史/隐藏窗口，可在
  `police-lifecycle.json` 覆盖；隐藏只影响投影，不改写 incident 状态。
- 真实回放：`tests::real_catalog_replays_all_35_fixture_events` 经
  `Catalog::resolve` → `Status::observe` → `Status::display_card` 执行 35 条真实
  Audio ID，并逐条断言标题/方向/追踪器/载具/卡面；新增 7 组合成场景测试覆盖
  heading、方向时间、tracker、部署、人物组合、轮次边界、同实例去重。

### NPC（`src/radio.rs`）

- `probe_pass` 统一真实语音质量门，新增受控 rescue 池（`NPC_RESCUE_TOP_K = 3`）：
  `npc_rescue_eligible` 只允许 fresh/span/coverage 边缘失败且 votes/hash/ends/age
  仍达标的候选；`npc_reference_check` 在原主视图 PCM 上做参考谱峰独立复核，
  decoy 与文本共识单独计数；普通路径阈值与默认模式不变。
- `probe_channel` / `probe_with_discovery` 共享 `npc_admit`、`independent_witness`、
  `npc_scope_for_nomination`；Completion 仍不新增每窗全库扫描；保留 2 秒挑战并
  增加覆盖下降/临近结束/竞争候选事件触发，同窗去重，最小间隔 0.5 秒。
- 诊断：`npc_nominated`、`npc_reject_{fresh,span,hashes,ends,coverage,age,volume,votes,text_consensus}`、
  `npc_rescue_*`、`npc_accepted_regular`、`npc_displayed`、`npc_display_suppressed`、
  `npc_expired`、`npc_rescue_sample`，`delta`/`merge` 同步；预测生成/显示/被纠正
  与挑战次数保留并区分，预测不写入警情事实。

### 警频与调度（`src/radio.rs`）

- 残差后台：`ResidualTask`/`ResidualOutcome` 携带 epoch、window、view、主路实例、
  capture 起止、priority、deadline；`ResidualMailbox` 有界 1 在途 + 1 最新待处理，
  `take_result_for_view` 不消费错视图结果，旧 epoch/错窗/过期/负年龄/位置不一致不发布；
  `residual_search` 有 deadline 与 generation 检查点，半跳时间轴、相邻偏移簇合并、
  同变体过滤、top-K = 3 提名；票数门槛保持 `RESIDUAL_VOTES = 6`，每个提名都在主线程
  重新 `directed(... Base)` + `check_partner_confirmed`。
- 双路生命周期：`note_lane` 拒第三车道和同组/主路重复；`reconcile_partner_on_main_lock`
  在主路切换时保留仍有效第二路并提升去重；`lane_proposals` 有界 3 并在 `commit_lane`
  原子提交；`commit_lane` 的最终提交量写入 `residual_published`（不是此前
  `adopt_partner` 中间计数）。
- 多视图：`distinct_remaining_views` 跳过与已查询视图字节相同的 PCM，保留原有
  预算/visited 门；新增 `view_probe` 绑定。
- 诊断新增残差候选票数、偏移簇、corr/gain/energy_ratio、队列与计算微秒、
  视图/年龄/范围拒绝、pending kept、inflight；`describe`/`since`/`merge` 同步。

### 可观测性（`src/plugin/mod.rs`、`src/plugin/audio.rs`）

- 启动日志记录模块路径/大小/修改时间/sha256、构建版本/commit、资源根、语言、频道、
  NPC 模式、媒体立体声过滤、警频空闲时间、采集采样率/声道/mask/视图来源。
- `record` 增加进程内互斥，串行轮转与追加，避免多线程日志拼行。

## 2. 真实元数据回放结果

命令：

```text
HEARCLEAR_POLICE_METADATA=/Users/mpeg/Develop/ai/ai-gta6-hud/police-db/police-metadata.sqlite \
  cargo test --lib real_catalog_replays_all_35_fixture_events -- --nocapture
```

结果：

```text
real replay: 35 events, resolved_some=35, resolved_none=0, reports_with_facts=22, total_facts=33, rejected_effects=0
test police_status::tests::real_catalog_replays_all_35_fixture_events ... ok
```

- 35 条真实日志 Audio ID 全部在 metadata DB 中解析成功；0 条未解析；22 条产生事实，
  13 条经规范化与作用域后无事实；33 条规范化事实；0 条 report fact 被标记 reject。
- L63 方向在修复后进入 `location` 目标、`detail = travel_direction` 槽，值为「向西」；
  后续 L65 车型更新不改变其 `observed_at`，20 秒生命周期独立隐藏方向而不清除载具/
  地点。真实日志中的 `audio_9bebe000_14b5c86b`、`audio_1fb19000_1f26deee` 已由该测试覆盖。
- L111/L130 的 `visual_lost` 无 search 时标题为「失去目视」；车辆作用域 lost 只写
  车辆失去目视，不覆盖警方对人物的目视。
- L68/L70 的 tracker 恢复/丢失输出规范化文案，不显示「收到追踪器通报」重复标签，
  不虚构新定位；无 `hasNewLocation=true` 时不显示「获得新定位」。
- L35/L142 经实际 `Catalog::resolve` 的 heat/terminal 语义由真实回放测试覆盖，
  heat 为 `风险/区域警戒` 而非 Ended；raw effects 为空的条目仍由配方补齐。

未提供真实 WAV / 完整 GameSub 资源的声学验收标 `BLOCKED`：无法在本机给出真实 TP/FP、
NPC 两种模式召回、真实双路混音、全频道性能或 55 次残差请求的音频归因结论。

## 3. 验证命令与结果

```text
cargo fmt --check
cargo check --all-targets
cargo test --lib
cargo test
```

结果：`cargo check --all-targets` 0 warning；`cargo test --lib` 588 passed / 0 failed；
`cargo test` 全目标通过（lib 588、hearclear-check 4、setup 9、各集成测试全绿）；
真实 metadata 回放 1 passed。

新增/相关测试：

- `police_status::tests::real_catalog_replays_all_35_fixture_events`
- `synthetic_heading_prefers_newest_phase_and_scopes_observers_and_sources`
- `synthetic_direction_only_route_keeps_its_own_clock_across_model_updates`
- `synthetic_tracker_merges_state_and_suppresses_duplicate_labels`
- `synthetic_police_deployment_dedupes_and_keeps_per_item_time`
- `synthetic_person_appearance_combines_naturally_with_ordered_spans`
- `synthetic_incident_boundary_rejects_old_reports_and_does_not_inherit_facts`
- `synthetic_observe_dedupes_same_instance_and_allows_late_replay`
- `radio::tests::npc_rescue_gating_keeps_its_scope_narrow`
- `radio::tests::duplicate_views_are_skipped_and_bounded`
- `radio::tests::shift_clusters_merge_adjacent_and_dedupe_hashes`
- `radio::tests::main_switch_preserves_valid_partner_and_promotes_without_duplicate`
- `radio::tests::single_lane_and_noise_never_create_a_partner`
- 残差视图/年龄、旧 epoch、 deadline 与队列边界单测。

## 4. 门禁对照

| 项 | 状态 | 证据 / 限制 |
| --- | --- | --- |
| C01/C02 标题与作用域 | PASS（语义链路） | 真实回放 + synthetic；Windows 画面未验 |
| C03 方向独立槽/20 秒 | PASS（逻辑） | 真实 L63/L65 + `a_direction_expires_on_its_own_clock` |
| C04/C05 轮次边界/晚到/未知 wanted | PASS（逻辑）/ BLOCKED（wanted 接口） | Ended 边界与旧报告 synthetic 通过；真实 wanted 读取未接入，保持 Unknown |
| C06/C10 来源/确定度/载具/威胁 | PASS（逻辑） | `vehicle_prefix`、source 测试与回放断言；真实 Windows 渲染未验 |
| C07/C09 历史项、部署、tracker 生命周期 | PASS（逻辑） | lifecycle 配置与回放；产品 CSS/画面未验 |
| C08 人物组合/span | PASS（逻辑） | `people_block` 与 synthetic；无 Windows 截图 |
| C11 trace 文件 | PARTIAL | 真实回放逐条断言已执行；未生成 `artifacts/police_replay_*.jsonl` 持久 trace |
| C12 合成场景 | PASS（逻辑） | 7 组合成场景通过 |
| B01/B02/B03 NPC 救援与诊断 | PASS（代码/纯逻辑）/ BLOCKED（真实声学） | 无真实 WAV/GameSub，不能给真实召回/FP |
| B04/B05 残差诊断与归并 | PASS（逻辑）/ BLOCKED（真实双路声学） | 票数门槛未降；无真实双路 WAV |
| B06/B07 双路生命周期/结果绑定 | PASS（逻辑） | 单测与诊断计数；无真实双路声学 |
| B08 多视图去重/调度 | PASS（逻辑） | 字节相同视图跳过单测 |
| B09 共享前端重构 | DEFERRED | 基准证明收益前不改，保留为后续项 |
| B11 声学回放/复杂混音 | BLOCKED | 缺少真实 WAV 与完整 GameSub 资源 |
| Windows 实机画面 | BLOCKED（本机）/ CI 构建验证 | 本机为 macOS，无游戏运行环境 |

## 5. 剩余风险与未宣称项

1. 真实声学召回、双路第二路真实检出率、复杂混音性能没有在本机执行，不能由
   588 个测试通过推导准确率提升。
2. 真实游戏 wanted 星级接口缺失，静默退出、未知星级与结束边界仍按 Unknown 处理。
3. 旧 `status.card()` 测试/兼容路径未全部迁到新 heading 语义；生产链路
   `Status::display_card → DisplayCard → Overlay` 已覆盖，Windows 画面需实机复核。
4. `artifacts/` 下的 before/after JSONL trace 与 Windows 截图未生成；本次以测试内
   逐条断言与 CI 构建证据替代，真实画面门禁仍需在 Windows/游戏环境执行。
5. legacy 空 `source` 为兼容历史配方仍按警方观察处理；显式 `source=unknown`、
   witness/monitor/tracker 已严格区分。新资源应显式携带 source。

## 6. 构建与发布证据

- Windows CI（tag `v2.19.0`，commit `6d0a85e`）：run `49372090622`，status `success`，
  build 与 publish 均完成。
- GitHub Release：<https://github.com/mpegavi/HearClear/releases/tag/v2.19.0>，
  资产 `HearClear-v2.19.0-windows-x64.zip`（31,233,817 bytes）。
