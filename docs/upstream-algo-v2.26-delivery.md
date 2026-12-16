# 上游匹配算法整改交付（v2.26.0）

基线 v2.25.0（`9a13286`）。本批依据用户列出的 K01–K08 清单与上游 GPL Python 规则
（`Veyra-LocalizationPlus-main/scripts/gamesub/python/gamesub/`），处理共享广播前端的
generation 同步、警频领先/margin 的逐声道判定、旧 NPC 资源在主线程上的整库扫描与无限等待、
NPC 逐录音索引的安装后验证、Residual 真正进入同一个候选集合、第二路候选质量排序与同源变体
保留、Rescue 阶段预算与 NPC 上下文位置验证的剩余路径。仍然只移植 Python 规则，不复制闭源
native 代码与上游资产。

## K01–K08 状态

| 项 | 状态 | 改动与测试 |
|---|---|---|
| K01 共享 BroadcastFront 增加 generation 同步 | 已实现 | `broadcast_front.rs`：`FrontState` 增加 `generation` 与 `break_at`；`BroadcastFront::generation()` / `note_break(at)`，断点推进 generation、重置所有视图时间线，并只喂入 `max(covered_end, break_at)` 之后的样本，返回 `(start, end]` 区间的指纹。`radio.rs`：`Stream` 持有 `front_generation` / `last_end`，`reset_acoustic_segment` 调用 `note_break(last_end)`；共享路径在探针前后检查 generation，任何消费者发现变化就重置本窗所有 `StreamSession` 并同步。测试：`a_break_invalidates_the_shared_timeline_for_everyone`、`a_gap_in_the_input_restarts_that_view_timeline`（输入时间线上的空档仍重启该视图重采样器，不移动共享 generation）。 |
| K02 警频 Lead/Margin 按声道独立判定 | 已实现 | `radio.rs`：新增 `group_hits_by_view`；`broadcast_lead_grouped` 拆出 `broadcast_lead_in_view`，领先与 margin 只在同一声道（view）内比较，多声道都有领头时取票数高者；`police_stream_eligible_grouped` 的 margin 门逐声道判定，某声道不过只放弃那一批。测试：`k02_broadcast_lead_is_judged_per_view`、`k02_police_stream_margin_is_judged_per_view`。 |
| K03 NPC 旧资源禁止主线程全库扫描及无限等待 | 已实现 | `compact.rs`：`Compact` 新增 `scan_allowed` 与 `forbid_reference_scan()`，禁止时只服务已缓存行、拒绝整库转置；两处 `Condvar::wait` 改为 `wait_timeout`（`REFERENCE_WAIT_TIMEOUT`，测试用短等待），超时返回错误而不是永久挂起，`building_full` 超时放弃共享全量表。`library.rs`：`Library::forbid_full_reference_scan()`。`radio.rs`：播放线程（`open_with(..., discover = true)`）的 NPC 频道禁止整库参考扫描。测试：`k03_forbidden_scan_refuses_the_whole_library_transpose`、`k03_a_stuck_scanner_times_out_instead_of_waiting_forever`。 |
| K04 验证 NPC 安装后实际使用逐录音索引 | 已实现 | `radio.rs`：`Radio::validate_installed` 对 NPC 频道断言 `reference_source() == "track-postings"`，不再静默接受只能整库转置的资源包（安装器与升级校验本来就调用它）。测试：`k04_an_installed_npc_pack_uses_its_track_postings_index`（合成 NPC compact 包 + `npc/track-postings.*` + 清单 `track_index`，断言 `reference_source() == "track-postings"`、参考行来自逐录音索引、安装自检通过）。 |
| K05 Residual 真正进入同一个候选集合 | 已实现 | `radio.rs`：候选池从 `probe_with_discovery` / `take_residual` 的局部变量改为 `Radio::pool` 字段（每窗在 `analyze` / `begin_job` 重置），`pool_push` / `adjudicate_second_lane` 改为操作这一个共享池；残差提名与 Fast/Rescue/Stream/Sequence 在同一池里按同一发生实例去重、同一质量序复核，`tried` 标志保证同一窗不重复做波形复核。测试：`k05_residual_nominations_share_the_window_pool`。 |
| K06 第二路候选质量排序及同源变体保留 | 已实现 | `radio.rs`：新增 `candidate_quality`（元组越小越先复核：有无波形证据 → 来源优先级 Fast > Sequence > Rescue > Stream > Residual → 证据新鲜度 → 提名先后）；`PoolEntry` 改存 `quality`，`adjudicate_second_lane` 按质量序复核；同一发生实例的另一种录音（同源变体）由 `retain_variant` 留作有界备选（`VARIANT_ALTERNATE_LIMIT`），主提名没过声学门时用留存变体顶一次（`VARIANT_VERIFY_LIMIT`，计入同一次复核预算）；新增诊断 `variant_alternate` / `variant_verified` / `variant_verify_failed`。测试：`k06_variant_nominations_are_retained_as_alternates`、`k06_adjudication_verifies_candidates_in_quality_order`。 |
| K07 完善 Rescue 阶段预算检查 | 已实现 | `radio.rs`：抽出 `rescue_stage_cap`（累计终点且以整轮截止封顶）；每个阶段开跑前先看自己的份额是否已经过期——过期就不开跑，本阶段及后续阶段记 `NotRun` 并置 `budget_limited`；阶段因预算出错提前返回时恢复外层 `budget_deadline`。测试：`k07_rescue_stage_caps_are_cumulative_and_bounded`。 |
| K08 NPC 上下文位置验证剩余路径 | 已实现 | `radio.rs`：`NpcReferenceCheck` 增加 `position_error`；新增 `npc_verify_position`，按 `(track, position, time)` 把参考峰位置验证绑定在当前观测上（同一观测只复核一次，对齐上游 `conversation._startup_verification` 的缓存语义）；准入走参考峰位置验证时记录通过/被拒次数与最近一次的 `{hash_count, age, position_error}`（`npc_ref_verified` / `npc_ref_rejected` / `npc_ref_sample`，并进 `describe()`）。测试：`k08_position_verification_is_bound_to_one_observation_and_diagnosed`。 |

## 设计说明

- **K01 与 K03 的分工**：K01 处理共享前端在静音/断流时的代数同步，保证每个消费者的
  `StreamSession` 与共享时间线一致，不会读到断点前的旧指纹；K03 处理旧 NPC 资源没有
  逐录音索引时主线程会整库转置、且等待其他线程时没有超时上限的问题，两处都改为有界/拒绝。
- **K02 与 J03/J04 一致**：证据按声道独立记录（J03）、在来源声道 PCM 上复核（J04），
  领先与 margin 也按声道独立判定（K02），票数、次席与 margin 都不跨声道。
- **K05 与 K06**：统一候选池是「这一窗」的集合；质量序决定复核先后，预算仍是
  `LANE_VERIFY_LIMIT` 个来源级复核；同源变体不改变第二路是哪一句，只在主提名未过
  声学门时顶上，且数量有界。
- **K07**：阶段预算是整轮预算上的累计终点（40% / 70% / 100%）；前面的阶段超支会吃掉后面
  阶段的份额，到点没轮到的阶段记 `NotRun`，而不是开跑再被中途掐断。
- **K08**：`_match_quality` 的参考峰后备门只在「未锚定、候选是当前窗口发现胜出且领先
  亚军两倍、证据属于当前窗口」时触发；结果与观测绑定并在同一观测上复用，诊断保留
  `reference_verification` 的三项数字。

## 验证

- `cargo fmt`、`cargo check --all-targets --locked` 通过。
- `cargo clippy --all-targets --locked` 无新增告警（既有告警未动）。
- `cargo test --locked -- --test-threads=1`：**762 passed / 0 failed**（含新增 K01–K08 用例）。

## 发布记录

- 分支：`main` 发布提交 `754978a` 同步至 `task/audio-v2-v4`；annotated tag `v2.26.0` 指向
  `754978a`（tag 对象 `57bb56f445bf5864984011242d753a3bfd46f424`）。本段发布记录提交不在 tag 内。
- Windows tag 发布构建：run `49705604613`
  （https://github.com/mpegavi/HearClear/actions/runs/49705604613），success。
- Release：https://github.com/mpegavi/HearClear/releases/tag/v2.26.0
  （published_at 2026-12-16T02:59:19Z），资产 `HearClear-v2.26.0-windows-x64.zip`
  （31,588,753 字节，sha256 `798cb55cf8d6e43e617ae7080bdb3756dbc3c17fa9a6619ab9a3631c037fd50f`）。
  已下载资产复核：大小与 sha256 和 Release API 报告一致。
- 公开更新源 `hearclear-updates` 的 `version.json` 已更新为 2.26.0，zip/size/sha256 与
  GitHub Release 资产一致；镜像 Release `v2.26.0` 资产大小与 sha256 同样一致。

## 如实保留的差异与阻塞

- **闭源上游 native 前端与索引格式不移植**；只按 GPL Python 规则重写。
- **Opus 解码、真实 unified 资源包、Windows 实机长时验收**仍需真实素材/环境。
- **真实同源音频对照（I11 对应项）仍为 BLOCKED**：本机与上游仓库都没有真实音频与标注。
- 上游 `conversation.py` 的 `details()` 字段结构与完整 `conversation` 场景上限（64）未移植；
  `_verify_position` 的参考峰后备门已按 K08 接入并补齐诊断与观测绑定。
- `plugin/mod.rs` 只在 Windows 编译，本地只能做跨平台的 `BroadcastFront` / `Stream` 单测，
  Windows 端由 CI 验证。
