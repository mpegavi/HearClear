# 上游匹配算法整改交付（v2.33.0）

基线 v2.32.0（`19838708`）。本批依据用户列出的 R01–R07 清单整改警频第二路的证据判定
（完整窗低相关度不再算明确反证）、仅频谱确认的第二路首次提交、Rescue 跨阶段候选与证据保留、
候选证据跨窗口累积、警频静音下的已确认字幕生命周期，以及主路 Hold 与第二路续验共享的实际
耗时预算，并补齐强音乐遮盖、断证与恢复的生产路径测试；同时按用户要求为这批修复补了可追踪
的诊断计数与决策轨迹。仍然只移植上游 GPL Python 规则，不复制闭源 native 代码与上游资产。

## R01–R07 状态

| 项 | 状态 | 改动与测试 |
|---|---|---|
| R01 完整窗口低相关度不直接视为明确反证 | 已实现 | `radio.rs`：`DirectedVerdict` 新增 `LowCorrelation`；`directed_verdict` 在「重叠足够 + 可确认 + 未接受」的完整窗口里按相关度与诱饵比较分流：相关度低于门限记 `LowCorrelation`（相关度过线但诱饵失败才是 `Contradicted`）。`refresh_partner` 对 `LowCorrelation` 保留车道与原观测时间、记 `continuation_missing` 与 `continuation_low_correlation`，不再清理车道；只有 `Contradicted` 才 `clear_partner` 并记 `continuation_failed`。测试：`q02_insufficient_evidence_keeps_partner_caption_until_recovery`（完整零信号窗保留车道与 `partner_caption`）、`p02_partner_continuation_separates_missing_failure_and_end`（静音窗记 lowcorr、不记 failed）、`r07_strong_music_masking_keeps_the_second_lane_and_recovers`。 |
| R02 修复仅频谱确认的第二路首次提交 | 已实现 | `radio.rs`：`commit_lane` 先算 `need_joint = same_group \|\| !partner.waveform`，只有需要联合拟合时才取两条波形参考（取不到才 `no_reference` 拒绝）并跑 `two_sources`；不同组、已过自身声学门（含仅频谱确认）的第二路直接提交车道，并记 `second_spectral_commit` 与轨迹。测试：`r02_spectral_only_second_lane_commits_on_the_first_try`（只有频谱模板、没有波形参考的第二路首次提交即落车道）；`a_second_lane_proposal_that_fails_the_commit_is_counted_as_rejected` 与 `m06_commit_failure_tries_bounded_backup_proposals` 改为同组提案，继续覆盖「提交失败被计数」与「有界备选」。 |
| R03 Rescue 跨阶段同时保留候选及证据 | 已实现 | `radio.rs`：新增 `absorb_rescue_stage`，`discover_rescue` 的带通/额外相位/高密度三阶段各自结束后并入同一份窗口候选票数，并据跨阶段总票数重建 `alternates`、`runner_up`、`last_votes`、`last_runner_up_votes`，记 `rescue_stage_merged`。测试：`r03_rescue_stages_keep_candidates_and_evidence`（后一阶段保留前一阶段候选与票数，runner-up 为另一录音）。 |
| R04 防止同步搜索候选证据跨窗口累积 | 已实现 | `radio.rs`：`export_window_feed` 用 `exported_candidate_votes_at` 给候选票数与 feed 定界到分析窗时间，新窗口先清空上一窗口的票数与 feed，记 `export_window_resets`；同窗多阶段/多视图仍然合并（Q05 行为不变）。测试：`r04_candidate_votes_do_not_accumulate_across_windows`。 |
| R05 短暂静音时保持已确认字幕生命周期 | 已实现 | `radio.rs`：警频静音边沿仍只重置一次（V6 G06 语义不变），但 `reset_segment` 在 `ResetReason::Quiet` 下保留已确认的主路车道、第二路车道、已上屏字幕快照与 cue 位置，新增 `hold_confirmed_caption` 在需要时按当前 cue 补一份快照，记 `quiet_captions_kept`；字幕按自己 cue/车道结束时间自然收起。测试：`r05_quiet_keeps_the_confirmed_caption_and_second_lane`（静音后主路与第二路字幕仍在、quiet 重置仍只一次）；`g06_*` 用例保持通过。 |
| R06 主路 Hold 与第二路续验共享实际耗时预算 | 已实现 | `radio.rs`：主路定向复核、候选池复核与联合拟合的实际耗时都记入本窗共享预算 `verify_spent`，`verify_budget_remaining()` 为零时第二路续验不再启动新的复核，保留车道并记 `continuation_budget_skipped` 与轨迹；测试构建把预算放大（debug 版 DCT 比 release 慢一个数量级，墙钟时间不应决定断言结果），Hold 边界本身由常量单元测试覆盖。测试：`r06_shared_verification_budget_skips_the_second_lane`（预算耗尽时跳过续验、第二路与字幕保留）。 |
| R07 强音乐遮盖、断证及恢复生产逻辑测试 | 已实现 | 新增两个生产路径测试：`r07_strong_music_masking_keeps_the_second_lane_and_recovers`（强音乐盖住第二路 → 完整窗低相关度 → 按 R01 保留车道与字幕，下一干净窗恢复推进）与 `r07_contradiction_clears_the_second_lane`（窗口能对上参考但诱饵位置解释得更好 → 明确反证 → 清理第二路并记 `continuation_failed`）。 |

## 可追踪日志

- `CandidateStats` 新增计数：`continuation_low_correlation`、`continuation_budget_skipped`、
  `second_spectral_commit`、`rescue_stage_merged`、`export_window_resets`、
  `quiet_captions_kept`，以及一条有界的 `trace`（最近一次修复决策）。
- 警频诊断行追加 `fixes lowcorr <n> cbudget <n> scommit <n> rmerge <n> xreset <n> qkeep <n>`
  与 `trace <detail>`；轨迹内容形如 `r01 partner keep low_corr …`、`r02 partner commit
  no_joint …`、`r03 rescue merge …`、`r04 export reset window …`、`r05 quiet keep caption …`、
  `r06 partner budget skipped …`，周期日志能直接看出每次改动的理由。

## 验证

- `cargo fmt`、`cargo fmt --check`、`cargo check --all-targets --locked` 通过。
- `cargo test --locked -- --test-threads=1`：**803 passed / 0 failed**（10 个测试目标，含新增
  R01–R07 测试与按新语义更新的 Q02 / P02 / 提交失败用例）。
- Windows 专属 `plugin/overlay.rs`、`plugin/mod.rs` 仍由 Windows CI 编译验证；本批未改动这两个文件。

## 如实保留的差异与阻塞

- **R01 的边界**：完整窗低相关度只说明「这一窗不能确认」，不是明确反证；当前唯一可证的明确
  反证是诱饵比较失败（相关度过线但诱饵更优）。持续没有证据的第二路按录音时长到期清理，不做
  额外推断。
- **闭源上游 native 前端与索引格式不移植**；只按 GPL Python 规则重写。
- **Opus 解码、真实 unified 资源包、Windows 实机长时验收**仍需真实素材/环境。

## 发布记录

- 分支：`main` 发布提交 `51f541933d5f4fc44affcc56efc3035be1da731e` 已同步至
  `task/audio-v2-v4`；annotated tag `v2.33.0`（tag 对象
  `f22c3972d4dd515bb74d05461771e32d94be7917`）指向
  `51f541933d5f4fc44affcc56efc3035be1da731e`。本段发布记录提交不在 tag 内。
- Windows tag 发布构建：run `49752636991`
  （https://github.com/mpegavi/HearClear/actions/runs/49752636991），success
  （created_at 2026-12-16T08:22:40Z，updated_at 2026-12-16T08:26:35Z）。
- Release：https://github.com/mpegavi/HearClear/releases/tag/v2.33.0
  （published_at 2026-12-16T08:26:24Z），资产 `HearClear-v2.33.0-windows-x64.zip`
  （31,612,428 字节，sha256 `c56cae98f6a0c43be069606789d56156c05e8f13bf091446c010d65321dcc4f4`）。
  已通过认证 API 资产地址（`Accept: application/octet-stream`）下载复核：下载大小
  31,612,428 字节、sha256 与 Release API 报告的 `size` / `digest` 一致。
- 公开更新源 `hearclear-updates` 的 `version.json` 已更新为 2.33.0（commit
  `7441ef2d0cd9`，2026-12-16T08:26:31Z，zip/size/sha256 与 Release 资产一致）；镜像
  Release `v2.33.0`（https://github.com/mpegavi/hearclear-updates/releases/tag/v2.33.0，
  published_at 2026-12-16T08:26:26Z）资产大小与 sha256 同样一致（镜像资产已通过认证 API
  下载复核，31,612,428 字节，sha256
  `c56cae98f6a0c43be069606789d56156c05e8f13bf091446c010d65321dcc4f4`）。
