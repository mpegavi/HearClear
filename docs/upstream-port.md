# 上游算法逐文件对照（“全抄”台账）

上游 = `reference/Veyra-LocalizationPlus-main/scripts/gamesub/python/gamesub/`，共 15 697 行 Python。
本仓库 = `project/src/`，共约 25 000 行 Rust。这张表是两者的逐文件对照，也是后续每一阶段的施工单。

判定口径：

- **已**——同一套规则已经逐条落在我们的代码里（含常数与门限）。
- **部分**——主链路有，缺其中若干规则或口径。
- **等价**——上游靠 Python 做的事，我们换了一种实现（线程换进程、Rust 换 Python、SQLite 换 catalog），行为目标相同。
- **不可抄**——源码不在仓库里（闭源 native 前端），只能按对外语义重建。
- **不适用**——我们的产品形态里没有这个组件。

| 上游文件 | 行数 | 我们的对应 | 状态 | 说明 |
|---|---:|---|---|---|
| `fingerprint.py` | 377 | library.rs / sqlite.rs | 已 | 哈希、postings、(hash,track,frame) 持久化 |
| `compact_postings.py` | 396 | compact.rs | 已 | packed32、cap、grouped_votes 的 ±1 邻域 |
| `target_fingerprint.py` | 680 | fingerprint.rs / radio.rs | 已 | TargetExtractor 五种抽取、extra_phases、rescue 顺序、WaveformVerifier |
| `stream_provider.py` | 168 | radio.rs 发现线程 | 部分 | 视图/会话/lag/serial 的消费口径已在；`StreamSession` 累积器按文档语义重建 |
| `stream_native.py` | 224 | — | 不可抄 | 闭源 native 前端，索引格式故意不兼容 |
| `native_compat.py` | 187 | — | 不可抄 | 同上 |
| `unified_fingerprint.py` | 234 | — | 不可抄 | 同上 |
| `unified_catalog.py` | 151 | library.rs | 等价 | 我们用 SQLite catalog |
| `npc_native.py` | 218 | library.rs | 等价 | 路人的整库查询在 Rust 里 |
| `priority_verify.py` | 266 | radio.rs::nomination_votes / police_pass | 已 | 候选上限 3、票数门、fresh、position 门 |
| `police_sequence.py` | 463 | police_sequence.rs | 已 | 因果假设、续跟、优先确认 |
| `police_semantics.py` | 363 | police_status.rs | 部分 | 句式作用域修正 |
| `police_metadata.py` | 652 | police_status.rs | 部分 | 载具/移动/重要度投影 |
| `police_ui_metadata.py` | 972 | police_status.rs | 部分 | 事实→HUD 绑定 |
| `police_scope_recipes.py` | 3,324 | — | 数据未抄 | 488 条人工配方；不是算法 |
| `police_clothing.py` | 79 | police_status.rs | 已 | 衣着部位局部更新 |
| `police_support.py` | 105 | police_status.rs | 已 | 支援阶段词 |
| `police_discovery_process.py` | 299 | radio.rs 发现线程 | 等价 | 我们用线程而不是子进程 |
| `police_candidates.py` | 49 | radio.rs::recover_short | 已 | 短候选回收 |
| `police_residual.py` | 48 | radio.rs::police_residual_nominate | 已 | 抑制后残差提名 |
| `police_reset_audio.py` | 117 | police_reset.rs | 已 | 追捕结束音匹配滤波 |
| `spectral_templates.py` | 245 | spectral.rs | 已 | 短提示频谱模板 |
| `waveform_templates.py` | 155 | police_waveform.rs | 已 | DCT 波形模板 |
| `conversation.py` | 331 | conversation_catalog.rs | 部分 | NPC 会话目录与 text_key |
| `conversation_completion.py` | 397 | radio.rs npc_text_agrees / bridge | 部分 | 文字共识桥接 |
| `broadcast_stream.py` | 311 | radio.rs both_halves_stand | 部分 | 半窗交叉验证与 lead |
| `overlap.py` | 62 | overlap.rs | 已 | 重叠验证 |
| `media_balance.py` | 117 | media_balance.rs | 部分 | 左右证据 |
| `music.py` | 95 | radio.rs song/lyrics | 部分 | 歌曲快照与展示键 |
| `recognition_groups.py` | 130 | pcm_stream.rs / shared_hashes | 部分 | ContinuousPCM 已抄；SharedFrontend 对应我们的特征缓存 |
| `prepare_resources.py` | 253 | resource_prepare.rs | 已 | 展开/校验 |
| `police_fingerprint.py` | 135 | resource_prepare.rs | 部分 | Opus 解码、312 样本跳过、准备侧重采样 |
| `police_landmark_fast.py` | 92 | fingerprint.rs | 已 | 三个热点循环的等价实现 |
| `police_native_match.py` | 139 | — | 未抄 | 资源准备侧的语法展开 |
| `resources.py` | 206 | library.rs / database_version.rs | 等价 | 版本化资源 |
| `resource_files.py` | 17 | database_version.rs | 已 | bundle/manifest 路径 |
| `subtitles.py` | 44 | lyric_text.rs | 已 | 字幕安装 |
| `benchmark.py` | 153 | benchmark.rs | 已 | 离线回放打分 |
| `live.py` | 367 | plugin/ | 等价 | 采集/回放由宿主层负责 |
| `multi.py` | 836 | plugin/ + radio.rs Stream | 等价 | 采样窗、worker、定时字幕 |
| `headless.py` | 81 | — | 不适用 | 无头视图 |
| `audio.py` | 119 | plugin/audio.rs | 等价 | WASAPI loopback |
| `veyra_worker.py` | 804 | — | 不适用 | VASR sidecar |
| `update_manager.py` | 381 | bin/hearclear-setup | 等价 | 更新器 |

## 阶段计划

1. **连续 PCM 流**（模块与本轮用例已落，接入留下阶段）——`recognition_groups.py:ContinuousPCM` 移植成
   `src/pcm_stream.rs`：绝对网格上的多相重采样，块长度不影响任何一个输出样本，
   块边界不补零。四个用例钉住「整段送」与「137 样本一块地送」逐位一致、
   常数信号的接缝不掉、`lag` 有界；第五条与 `fingerprint::resample` 对照，
   稳定段逐样本一致（< 1e-5）。
   **接入暂缓**：把连续流直接塞进 `Radio::analyze` 之后，`tests/fixture.rs`
   从「0 个错拍」变成「5 个错拍」——参考侧还是「按录音起点批处理重采样」，
   查询侧换成连续网格后两侧相位口径不一致。要一并改参考准备（阶段 5）才能接。
2. **会话层**——上游 `StreamSession` 的源码不在仓库（`gs_stream_native` 闭源），
   按其对外语义重建：`window_seconds` 滚动窗、`min_votes`、`max_candidates`、
   `max_postings`、`vote_budget`、`fresh_ends`、`support_span_seconds`、
   `distinct_hashes`、`evidence_end_sample` / `samples_seen` 的 serial 去重。
3. **`conversation.py` / `conversation_completion.py`**——NPC 的文字共识桥接补齐。
4. **`police_semantics.py` / `police_metadata.py` / `police_ui_metadata.py`**——
   警情语义与 HUD 投影的剩余规则；`police_scope_recipes.py` 的 3 324 行是人工
   配方数据，不逐条抄，只抄它喂给上面的接口。
5. **`prepare_resources.py` / `police_fingerprint.py`**——准备侧解码与重采样口径
   核对（312 样本跳过、Kaiser 抽头）。
