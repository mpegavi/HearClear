# 上游匹配算法整改交付（v2.32.0）

基线 v2.31.0（`d379a4e`）。本批依据用户列出的 Q01–Q07 清单整改警频双路续验、证据不足/反证
判定、第二路独立确认、短句频谱首次提交与续验规则统一、Rescue 多阶段候选票数保留，并补齐
双路音乐干扰/短暂断证/恢复测试；Q07 独立句首指纹索引实验因缺少可验证实验定义与真实素材
保持 deferred。仍然只移植上游 GPL Python 规则，不复制闭源 native 代码与上游资产。

## Q01–Q07 状态

| 项 | 状态 | 改动与测试 |
|---|---|---|
| Q01 主路 Hold 不再隐式阻断第二路续验 | 已实现 | `radio.rs`：`analyze` 的 `Heard::Hold` 分支在 `observe_media` 和早退前调用 `continue_partner_lane(views, rate, time, self.locked)`，按第二路来源视图继续复核；仅测试用 `simulate_main_hold` 钩子让 `probe` 可确定地返回 Hold。测试：`q01_main_hold_continues_partner_lane`（主路 Hold 时第二路仍推进并记 verified）。 |
| Q02 区分声学证据不足与明确反证，防止字幕闪烁 | 已实现 | `radio.rs`：新增 `DirectedVerdict::{Matched,Insufficient,Contradicted}` 与 `directed_verdict`；`directed` 保持原 Option 接口供既有调用方使用。波形尝试中重叠不足（`overlap < minimum`）、短参考覆盖不足/未接受、缺模板或参考均为 `Insufficient`，`refresh_partner` 保留第二路及原观测时间并记 `continuation_missing`；达到最小重叠且被拒绝（相关度/诱饵失败）为 `Contradicted`，清理并记 `continuation_failed`。测试：`q02_insufficient_evidence_keeps_partner_caption_until_recovery`（0.5 s 残缺窗保留车道与 `partner_caption`，下一完整窗恢复推进，完整零信号反证才清理）。 |
| Q03 第二路独立确认后不再强制依赖主路上下文 | 已实现 | `radio.rs`：`refresh_partner` 在定向复核成功后不再要求 `main` 存在；仅当主路存在、仍活动且与第二路同变体组时才取主路时长/参考做 `two_sources` 联合拟合；无主路或主路已结束时直接 `set_partner` 并记 verified。测试：`q03_partner_verifies_without_main_context`（`main=None` 时第二路独立续验推进并增加 facts）。 |
| Q04 短句频谱首次提交与续验规则统一 | 已实现 | `spectral.rs`：`verify` 把非正/非有限 age 视为当前窗新候选，新鲜尾取完整窗并统一封顶 0.35 s；正 age 仍按 `min(age,0.35)` 只查独立新尾。`radio.rs`：`directed_verdict` 只拒绝负年龄，不再因 `age==0` 跳过短轨频谱；worker `probe_pass` 首次提交（age 0.0）与续验因此共用同一规则。测试：`q04_short_track_first_commit_uses_unified_spectral_rule`（1.5 s 合成轨经生产 `analyze` 首次提交锁定）。 |
| Q05 Rescue 多阶段候选票数完整保留 | 已实现 | `radio.rs`：`export_window_feed` 对同一任务同时间的多次调用改为合并：序列 feed 提案按 rid 与位置容差去重并保留更高票数，后续低票/空阶段不清空已有 feed；`exported_candidate_votes` 按录音与位置合并保留最大票数而非整批替换。测试：`q05_rescue_stage_votes_are_merged`（三阶段分别验证 feed 保留、候选票数合并与同位置票数更新不重复）。 |
| Q06 双路音乐遮盖、短暂断证及恢复测试 | 已实现 | 新增生产路径测试 `q06_dual_lane_music_masking_brief_gap_and_recovery`：先经 `analyze` 建立主/第二路并输出字幕；第二路叠入背景音乐干扰仍复核成功且双路字幕保持；随后 0.5 s 残缺证据窗只记 missing，第二路与原观测时间保留、字幕不闪烁；下一完整干净窗恢复推进并继续输出字幕。 |
| Q07 独立句首指纹索引实验 | **DEFERRED（未实现）** | 与 P08 同源：仓库与用户清单没有给出独立索引格式、启用方式、验收指标或对比基线，且缺少真实标注音频无法验证收益。为避免把未经基准验证的实验路径接入生产识别，本批不实现、不伪造结论，保留为 P2 deferred，待明确实验方案与素材后单独分支验证。 |

## 验证

- `cargo fmt`、`cargo fmt --check`、`cargo check --all-targets --locked` 通过。
- `cargo test --locked -- --test-threads=1`：**796 passed / 0 failed**（10 个测试目标，含新增 Q01–Q06 测试）。
- Windows 专属 `plugin/overlay.rs`、`plugin/mod.rs` 仍由 Windows CI 编译验证；本批未改动这两个文件。

## 如实保留的差异与阻塞

- **Q07 独立句首指纹索引实验为 DEFERRED**：缺少实验协议、验收指标与真实标注素材，未接入生产路径。
- **闭源上游 native 前端与索引格式不移植**；只按 GPL Python 规则重写。
- **Opus 解码、真实 unified 资源包、Windows 实机长时验收**仍需真实素材/环境。

## 发布记录

- 分支：`main` 发布提交 `159502530492c83f075351634fc572d16da2dac9` 已同步至
  `task/audio-v2-v4`；annotated tag `v2.32.0` 指向
  `159502530492c83f075351634fc572d16da2dac9`（tag 对象
  `a8283a8024e59154dfba616da6a4dc8e31266fa9`）。本段发布记录提交不在 tag 内。
- Windows tag 发布构建：run `49736135259`
  （https://github.com/mpegavi/HearClear/actions/runs/49736135259），success
  （created_at 2026-12-16T06:35:09Z，updated_at 2026-12-16T06:39:01Z）。
- Release：https://github.com/mpegavi/HearClear/releases/tag/v2.32.0
  （published_at 2026-12-16T06:38:52Z），资产 `HearClear-v2.32.0-windows-x64.zip`
  （31,596,059 字节，sha256 `8cf38c96862efa7a7b4af08698607c289578bc7f61097342c8b80acbe5a40634`）。
  已通过认证 API 资产地址下载复核：下载大小 31,596,059 字节、sha256 与 Release API
  报告的 `size` / `digest` 一致。
- 公开更新源 `hearclear-updates` 的 `version.json` 已更新为 2.32.0（commit
  `5988ddafc4e1`，published 2026-12-16，zip/size/sha256 与 Release 资产一致）；镜像
  Release `v2.32.0`（https://github.com/mpegavi/hearclear-updates/releases/tag/v2.32.0）
  资产大小与 sha256 同样一致（镜像资产已通过认证 API 下载复核，31,596,059 字节，sha256
  `8cf38c96862efa7a7b4af08698607c289578bc7f61097342c8b80acbe5a40634`）。
