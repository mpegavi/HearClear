# 上游匹配算法整改与警情卡复核交付（v2.28.0）

基线 v2.27.0（`37fd554`）。本批依据用户列出的 M01–M06 清单与上游 GPL Python 规则
（`Veyra-LocalizationPlus-main/scripts/gamesub/python/gamesub/`），补齐第二路候选的
统一裁决时机、Stream 提名遗漏、NPC 上下文胜出声道、候选双窗口证据、两种相关度的区分
以及最终提交失败后的有界备选；同时按用户要求复核警情卡的逻辑与显示实现，并修复发现的
显示问题。仍然只移植 Python 规则，不复制闭源 native 代码与上游资产。

## M01–M06 状态

| 项 | 状态 | 改动与测试 |
|---|---|---|
| M01 所有有效视图完成后再进行第二路统一裁决 | 已实现 | `radio.rs`：`probe_with_discovery` 的 `finish` 闭包里提前调用 `settle_window` 的分支删除；单路探测（`probe_channel` / 搜索线程收尾）不再自行裁决第二路。`analyze` 在主视图与所有侧声道探测完成、`resolve_views` 与 NPC 上下文匹配确定最终胜出视图及 PCM 之后统一调用一次 `settle_window`，保证五来源候选在同一份完整视图上下文里裁决。 |
| M02 防止普通主路提前返回导致 Stream 候选遗漏 | 已实现 | `radio.rs`：新增 `stream_nomination_for_view` 与 `push_stream_nomination`；`probe_channel` 的所有正常/提前返回分支（锁定续跟、单拍锁定等）在返回前先把当前视图的 Stream 提名记入候选池；`probe_with_discovery` 进入后立即 `push_stream_nomination` 并复用同一命中，搜索线程候选改以结果自带的原始窗口入池。 |
| M03 NPC 上下文匹配返回实际胜出声道 | 已实现 | `radio.rs`：`context_match` 返回 `Option<(usize, Match, Vec<i64>)>`，显式带出胜出视图下标；`analyze` 在该视图与 `chosen_view` 不同时切换到胜出声道 PCM、更新 `view_probe` 后再做参考谱复核与后续会话。测试：`audio_segment` 的上下文匹配用例新增副声道独有回复场景，验证返回 `view == 1` 且命中正确曲目。 |
| M04 保留候选原始证据窗口及当前复核窗口 | 已实现 | `radio.rs`：`PoolEntry` 新增 `review_window`，原始证据窗口继续保存在 `identity.window`；新增 `pool_push_evidenced_at`，搜索线程候选使用结果自带 `key`（缺省回退当前窗口），残差提名从 `ResidualOutcome` 的 `window / capture_start / capture_end` 重建原始窗口；裁决只复核来源声道一致且当前复核窗口等于本窗的条目，复核后把条目的复核窗口更新为当前窗口。测试：`m04_pool_keeps_original_evidence_window_and_current_review_window`。 |
| M05 区分残差消除相关度与候选验证相关度 | 已实现 | `radio.rs`：`PoolEvidence` 拆分 `correlation`（候选自身声学验证相关度）与新增的 `residual_correlation`（主路参考拟合/消除得到的相关度，只作诊断）；残差提名把 `outcome.corr` 写入 `residual_correlation`，`correlation` 置 0，候选质量排序只读取 `correlation`。测试：`m05_residual_elimination_correlation_is_not_candidate_correlation`。 |
| M06 第二路最终提交失败后尝试有界备选 | 已实现 | `radio.rs`：`LaneProposal` 保存有界的同源变体备选 `alternates`（来自裁决期 `variants`，过滤与主路同轨/同一发生实例，仍受 `pool_verify_attempts` 复核预算与 `LANE_VERIFY_LIMIT` 约束）；`check_partner_confirmed_with_alternates` → `stage_lane_with_alternates` 保留备选；`commit_lane` 对每个提案依次尝试主提名与备选，逐个走相同提交规则（发生实例、时长、波形库引用、联合拟合、车道分组、`note_lane`），首个通过即发布，全部失败才记拒绝/残差诊断。测试：`m06_commit_failure_tries_bounded_backup_proposals`（验证共享复核预算、备选被尝试、较弱候选不越界）。 |

## 警情卡逻辑与显示复核

按用户要求重新核对 `police_status.rs`、`composer.rs`、`display_model.rs`、`render_policy.rs`、
`lifecycle.rs`、`fact_view.rs` 与 `plugin/overlay.rs`、`plugin/mod.rs`、`hud_layout.rs` 的
状态生命周期、事实合成、显示模型、渲染策略、窗口动画、布局测量与绘制路径，并对照
`docs/police-card-v4-requirements.md`、`docs/police-card-full-plan.md`。

逻辑路径（状态应用与终止处理、标题事件时间与最后报告时间的 V5 P14 区分、生命周期规则与
覆盖、优先级、页脚「还有 N 条」按逻辑行计数、时间列、人物栅格/单列、威胁语气与既有测试
编码的策略）核查后未发现需要改动的问题，保持原逻辑。显示实现中发现并修复 4 个真实问题：

| 问题 | 修复 |
|---|---|
| 警情卡高度上限 420 设计像素被 `top_inset` 分支绕过：`HudPanel::place` 在 `top_inset` 存在时把 `max_height` 设为 `height - y`，窗口可长到剩余屏幕高度，折叠逻辑不生效 | `hud_layout.rs`：`Module::PoliceStatus` 或带 `size` 的块始终使用已按窗口高度缩放的 `panel_height`（1080p 为 420，随视口高度缩放）作为 `max_height`；`fit_content` 的测试可见性放开为 `any(windows, test)`，扩展 `the_police_card_never_grows_past_420_at_1080p` 并新增 `the_police_card_height_cap_scales_with_the_viewport`（1080p→420，1440p→560） |
| 标题以粗体绘制，但宽度/高度按常规字重测量，可能被裁切 | `plugin/overlay.rs`：新增 `CardText::measure_spans_weighted`，标题测量使用粗体字重（与绘制一致），原 `measure_spans` 保持常规字重 |
| 片段高亮用 `alpha.saturating_add(highlight)`，但前景 alpha 已是 255，高亮完全不可见 | `plugin/overlay.rs`：`fragment_ink` 改为保持 alpha 与色相、按高亮值提亮 RGB 通道 |
| 全局 `label_column` 取所有块中最宽的段名，一个长段名（如「未归属特征」）会压缩其他块带标签行的正文宽度，违反逐块标签宽度要求 | `plugin/overlay.rs`：`CardLayout` 改为逐块 `label_columns: Vec<i32>`，每段按自身段名宽度（上限内容区三分之一）留缩进列，测量与绘制按行所属块取列宽 |

## 验证

- `cargo fmt`、`cargo fmt --check`、`cargo check --all-targets --locked` 通过。
- `cargo test --locked -- --test-threads=1`：**771 passed / 0 failed**（含新增 M04–M06 与警情卡高度上限用例）。
- `plugin/overlay.rs` 与 `plugin/mod.rs` 只在 Windows 编译，本地 macOS 无法编译执行其
  `cfg(test)` 用例；相关改动由 Windows CI 编译验证。

## 发布记录

- 分支：`main` 发布提交 `f644135` 同步至 `task/audio-v2-v4`；annotated tag `v2.28.0` 指向
  `f644135`（tag 对象 `6fcc6f1338fde9fc701d1adbefb1ec1016384407`）。本段发布记录提交不在 tag 内。
- Windows tag 发布构建：run `49715279237`
  （https://github.com/mpegavi/HearClear/actions/runs/49715279237），success。
- Release：https://github.com/mpegavi/HearClear/releases/tag/v2.28.0
  （published_at 2026-12-16T04:08:11Z），资产 `HearClear-v2.28.0-windows-x64.zip`
  （31,604,903 字节，sha256 `8f5611aad1ea16d001ef45064fb31898fce4a0ee7fa12024ef1061a12e1a5602`）。
  已通过认证 API 资产地址下载复核：下载大小 31,604,903 字节、sha256 与 Release API 报告的
  `size` / `digest` 一致。
- 公开更新源 `hearclear-updates` 的 `version.json` 已更新为 2.28.0（published 2026-12-16，
  zip/size/sha256 与 Release 资产一致）；镜像 Release `v2.28.0` 资产大小与 sha256 同样一致。

## 如实保留的差异与阻塞

- **闭源上游 native 前端与索引格式不移植**；只按 GPL Python 规则重写。
- **Opus 解码、真实 unified 资源包、Windows 实机长时验收**仍需真实素材/环境。
- **真实同源音频对照（I11 对应项）仍为 BLOCKED**：本机与上游仓库都没有真实音频与标注。
- 警情卡 Windows 绘制实现（标题粗体测量、片段高亮、逐块标签列）由 CI 编译与测试验证，
  本地无 Windows 截图实机验收。
