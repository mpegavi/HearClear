# 上游匹配算法整改交付（v2.31.0）

基线 v2.30.0（`4088054`）。本批依据用户列出的 P01–P09 清单继续整改警频第二路与候选证据：
第二路续验脱离当前主路命中的依赖、区分缺证据/失败/真实结束、修复短警频频谱救援被跳过、
候选证据与序列提名独立存储、统一真实证据年龄，并补齐生产路径的主路结束/双路切换与双路
持续字幕输出测试；P08 独立句首指纹索引实验因缺少可验证实验定义而保留 deferred，P09 同源
真实音频对照因缺少真实素材保持 BLOCKED。仍然只移植上游 GPL Python 规则，不复制闭源
native 代码与上游资产。

## P01–P09 状态

| 项 | 状态 | 改动与测试 |
|---|---|---|
| P01 第二路续验不再依赖当前主路命中 | 已实现 | `radio.rs`：`analyze` 在每窗判定主路后、启动/尾部门提前返回前调用 `continue_partner_lane`；续验按 `partner_view` 取第二路自己的来源声道 PCM，主路上下文使用本窗命中或已锁定车道（`matched.or(self.locked)`），不因本窗主路未命中而跳过。测试：`p01_partner_continuation_is_independent_of_current_main_match`（主路已结束且本窗未命中，第二路仍续验推进）。 |
| P02 区分续验失败、缺少证据与真实结束 | 已实现 | `radio.rs`：新增 `PartnerRefresh`（`Verified` / `Failed` / `Missing` / `Ended` / `Skipped`）与 `CandidateStats` 的 `continuation_verified` / `continuation_failed` / `continuation_missing` / `continuation_ended` 诊断计数；缺来源 PCM、缺库/参考/模板、缺轨道时长、缺主路上下文或共享复核/联合拟合预算耗尽时保留第二路并记 missing；只有真实录音结尾（`lane_end` 明确且 `time > end`）或声学拒绝/矛盾/联合拟合不成立时清理并分别记 ended / failed；缺时长的旧车道不再被误清。`partner_caption` / `expire_partner_lane` 同步只按明确 lane end 到期。测试：`p02_partner_continuation_separates_missing_failure_and_end`（缺来源视图、缺预算、缺参考、缺时长保留；真实结束与声学失败清理）。 |
| P03 修复短警频续验频谱救援被跳过 | 已实现 | `radio.rs`：`refresh_partner` 调用 `directed` 时改回传入原始 `partner`，不再构造 `observed_at = time` 的种子；频谱分支因此看到真实非零 `age = time - partner.observed_at`，短录音（`< SHORT_SECONDS`）的频谱救援分支正常执行。`partner_verification_available` 预先检查波形参考或短轨频谱参考，避免缺参考被误记成声学失败。测试：`p03_short_track_spectral_continuation_is_not_skipped`（1.5 s 短轨、仅频谱库缓存参考，续验成功并推进到 1.25 s）。 |
| P04 候选证据与序列提名独立存储 | 已实现 | `radio.rs`：`WindowFeed` 移除 `candidate_votes`，`Published` 新增独立 `candidate_votes: Vec<(i64, f64, usize)>`；新增 `export_window_feed`，每次导出候选全量票数到 `exported_candidate_votes`，即使没有候选达到序列 ≥5 票门槛、序列 `props` 为空也保留；worker 发布时独立携带候选票数；`Polled` 消费 `published.candidate_votes` 计算证据，不再依赖序列 feed。测试：`p04_candidate_evidence_is_independent_of_sequence_feed`（3 票时 feed 为空但证据票数保留；5 票时 feed 与证据并存，入池证据为 3 票）。 |
| P05 统一候选真实证据年龄 | 已实现 | `radio.rs`：新增 `evidence_age(now, capture_end)` 与 `sequence_evidence_basis(&Polled, now, fallback)`；Fast/Rescue 使用各自发布结果 `key.capture_end`；序列证据使用原 feed 窗口的 `feed_key.capture_end`，不被合并进 `Polled.key` 的复核窗口覆盖；Residual 提名年龄改用 `outcome.capture_end`；Stream 保留其自身 `hit.age.max(0)`。`ResidualOutcome.time` 冗余字段移除。测试：`p05_candidate_evidence_age_is_true_window_age`（Fast/Rescue 三候选均按 10.25 - 9.5 = 0.75；序列 basis 在 proposal key 与 feed key 不同时仍取 feed key）。 |
| P06 主路结束及双路切换生产逻辑测试 | 已实现 | 新增生产 `analyze` 路径测试：`p06_main_lane_end_production_path_keeps_partner_lane`（主路 lane end 已过且本窗无主路命中，第二路按来源视图保留并推进）；`p06_dual_lane_switch_keeps_partner_through_analyze`（真实录音切换主路 track 0 → track 2，旧第二路 track 1 仍按视图 1 续验保留）。 |
| P07 实际双路Caption持续输出测试 | 已实现 | 新增 `p07_dual_lane_captions_are_emitted_continuously`：连续三窗 `12.0 / 12.25 / 12.5` 调用生产 `analyze`，每窗调用 `caption` 与 `partner_caption`，验证两张卡均有真实输出、`audio_id` 对应各自轨道、文本分别为各自 cue、第二路 onset 保持为 10.0。 |
| P08 独立句首指纹索引实验 | **DEFERRED（未实现）** | 仓库与用户清单中没有给出该实验的独立索引格式、启用方式、验收指标或对比基线；在缺少真实标注音频（与 P09 同源缺口）时也无法验证收益。为避免把未经基准验证的实验路径接入生产识别，本批不实现、不伪造结论，保留为 P2 deferred，待明确实验方案与素材后单独分支验证。 |
| P09 HearClear、ViceSub、Veyra同源音频对照 | **BLOCKED** | 工作区没有真实同源警频/广播音频及标注素材（仅有合成 fixture 与 Cargo registry 中不可播放的 `metadata-only.flac` 示例），上游 native 前端闭源不可取得；缺少同源真实音频、时间对齐与字幕标注，无法进行可复现对照，未伪造 PASS 结果，保持 BLOCKED。 |

## 验证

- `cargo fmt`、`cargo fmt --check`、`cargo check --all-targets --locked` 通过。
- `cargo test --locked -- --test-threads=1`：**790 passed / 0 failed**（10 个测试目标，含新增 P01–P07 生产路径与单元测试）。
- Windows 专属 `plugin/overlay.rs`、`plugin/mod.rs` 仍由 Windows CI 编译验证；本批未改动这两个文件。

## 如实保留的差异与阻塞

- **P08 独立句首指纹索引实验为 DEFERRED**：缺少实验协议、验收指标与真实标注素材，未接入生产路径。
- **P09 同源真实音频对照为 BLOCKED**：缺少真实同源音频与标注，不伪造结果。
- **闭源上游 native 前端与索引格式不移植**；只按 GPL Python 规则重写。
- **Opus 解码、真实 unified 资源包、Windows 实机长时验收**仍需真实素材/环境。

## 发布记录

- 分支：`main` 发布提交 `c81ac5afec0948ad82da08f41989d236c74bf515` 已同步至
  `task/audio-v2-v4`；annotated tag `v2.31.0` 指向
  `c81ac5afec0948ad82da08f41989d236c74bf515`（tag 对象
  `407306ce4b02f3f29304193bfb738ff382b33981`）。本段发布记录提交不在 tag 内。
- Windows tag 发布构建：run `49729525183`
  （https://github.com/mpegavi/HearClear/actions/runs/49729525183），success
  （created_at 2026-12-16T05:49:05Z，updated_at 2026-12-16T05:52:52Z）。
- Release：https://github.com/mpegavi/HearClear/releases/tag/v2.31.0
  （published_at 2026-12-16T05:52:45Z），资产 `HearClear-v2.31.0-windows-x64.zip`
  （31,592,227 字节，sha256 `69c4856f52d86a77cc6d6c9d57c320f5947527e3493b53c80c5c0ab9cda72218`）。
  已通过认证 API 资产地址下载复核：下载大小 31,592,227 字节、sha256 与 Release API
  报告的 `size` / `digest` 一致。
- 公开更新源 `hearclear-updates` 的 `version.json` 已更新为 2.31.0（published 2026-12-16，
  zip/size/sha256 与 Release 资产一致）；镜像 Release `v2.31.0`
  （https://github.com/mpegavi/hearclear-updates/releases/tag/v2.31.0）资产大小与 sha256
  同样一致（镜像资产已通过认证 API 下载复核，31,592,227 字节，sha256
  `69c4856f52d86a77cc6d6c9d57c320f5947527e3493b53c80c5c0ab9cda72218`）。
