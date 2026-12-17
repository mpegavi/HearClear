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
| `compact_postings.py` | 396 | compact.rs | 已 | packed32、cap、grouped_votes 的 ±1 邻域；`Compact::reference_rows` 按需转置某条录音的参考行（上游 `compact_postings.py:162-196`），紧凑包没有随库附带的逐录音索引时也能复核已知录音 |
| `target_fingerprint.py` | 680 | fingerprint.rs / radio.rs | 已 | TargetExtractor 五种抽取、extra_phases、rescue 顺序、WaveformVerifier |
| `stream_provider.py` | 168 | radio.rs 发现线程 | 部分 | 视图/会话/lag/serial 消费口径与 `StreamSession` 累积器已在；警察流候选补上 lag 投影的 position/age/span 与 fresh_ends/fresh/span≥0.5/margin 资格门；仍为单 mid 视图会话（上游按实际信号不同的视图各建会话） |
| `stream_native.py` | 224 | — | 不可抄 | 闭源 native 前端，索引格式故意不兼容 |
| `native_compat.py` | 187 | — | 不可抄 | 同上 |
| `unified_fingerprint.py` | 234 | — | 不可抄 | 同上 |
| `unified_catalog.py` | 151 | library.rs | 等价 | 我们用 SQLite catalog；统一变体按 canonical_source_id 并到最小代表行（`canonical_track`/`unified_variants`），投票/输出/复核池统一按代表行与全部变体展开 |
| `npc_native.py` | 218 | library.rs | 等价 | 路人的整库查询在 Rust 里 |
| `priority_verify.py` | 266 | radio.rs::nomination_votes / police_pass | 已 | 候选上限 3、票数门、fresh、position 门 |
| `police_sequence.py` | 584 | police_sequence.rs | 已 | 因果假设、续跟、优先确认已对齐 2026-07 快照；2026-12 新版的交替说话联合确认（`alternating_joint`）、弱声保留（`has_distinct_audio`）、插话不先锁定（`surrounds_last`）、重拟合重试（`evaluate`/`process`）、`retrieval_lag` 宽限、发布后移出活动假设已在 v2.36.6 落地，联合确认的 followers 上限守卫（`followers_allow_pair`）在 v2.36.7 补齐；保留我们既有门限差异（strong 0.50、nh≥4、尾块 1.20、修剪 1.5、续跟 0.60），见 `docs/upstream-vlp-2026-12-delta.md` |
| `police_semantics.py` | 363 | `police_status/metadata.rs` | 已 | 句式作用域修正 + LP 的 `normalize_player_effects`/`sanitize_player_effects` 逐条移植 |
| `police_metadata.py` | 673 | `police_status/metadata.rs` | 已 | 载具/移动/重要度投影；`project()` 各阶段逐条对齐；2026-12 新版的 10 个原生地点槽位、`unit_identity` 单位归并均已对齐，`*En` 英文原名为显示数据，我们的卡面只出中文故不产出 |
| `police_ui_metadata.py` | 1028 | `police_status/metadata.rs` + `police_status.rs` | 已 | `materialize_effects`/`common_effects` 逐条移植；`apply_reviewed_effects` 的 HUD 侧由我们的 `Status` 承担；2026-12 新版的 `original_slot` 宽松绑定、英文标签只当显示数据（`report_fields`/`shared_labels` 语义）、地点按 `placeKey` 配对已在 `merge_common_fact`/`semantic_values` 落地（v2.36.5） |
| `police_scope_recipes.py` | 3,324 | `police_status/scope.rs` + `assets/police_scope_recipes.json` | 已 | 196 条审核配方 + 分支索引 + 参数回收全部导出；`tools/export_scope_recipes.py` 可复现 |
| `police_clothing.py` | 80 | police_status.rs | 等价 | 衣着部位局部更新；2026-12 新版补的 `typeEn` 英文原名不产出（卡面只出中文），稳定键 `typeKey` 已有 |
| `police_support.py` | 119 | police_status.rs | 已 | 支援阶段词；2026-12 新版的 `unit_identity`（稳定单位 ID）与我们的 `UNIT_ALIASES` 等价 |
| `police_discovery_process.py` | 299 | radio.rs 发现线程 | 等价 | 我们用线程而不是子进程 |
| `police_candidates.py` | 50 | radio.rs::recover_short | 已 | 短候选回收已对齐 2026-07 快照；`early=True` 的回收窗口（6 秒录音、0.16 秒跨度）在 `supplement_short` 落地（v2.36.6），`probe_pass` 候选准入跨度门 0.16 与流式资格门 0.5 已在 v2.36.7 拆开 |
| `police_residual.py` | 75 | radio.rs::police_residual_nominate | 已 | 抑制后残差提名已对齐 2026-07 快照；`_subtract` 的逐块变增益相减在 `subtract_present` 落地（v2.36.6）；early 模式的 `_candidates(early=True, short_rescue=True)`（4 票种子、轨道索引补常见哈希、6 哈希/2 帧尾/0.16 秒跨度/位置门）在 v2.36.7 落地 |
| `police_reset_audio.py` | 117 | police_reset.rs | 已 | 追捕结束音匹配滤波 |
| `spectral_templates.py` | 245 | spectral.rs | 已 | 短提示频谱模板 |
| `waveform_templates.py` | 155 | police_waveform.rs | 已 | DCT 波形模板 |
| `conversation.py` | 331 | conversation_catalog.rs | 部分 | 目录与 text_key、ConversationState 场景/声音约束/quiet/predict/used_bridge/serial、ScopedMatcher 的 quality/多视图投票/consensus 已移植；缺 NFKC、诊断 details 与独立 caption_deadline 租约 |
| `conversation_completion.py` | 397 | radio.rs npc_text_agrees / bridge | 部分 | 文字共识桥接、多视图 ScopedMatcher 投票/质量门、场景候选与 predict（Scene→边界→RMS onset→单次 bridge）已移植；缺 `_verify_position` 在上下文路径的接入与逐任务诊断字段 |
| `broadcast_stream.py` | 311 | radio.rs both_halves_stand | 部分 | 半窗交叉验证与 lead 票数/runner 裕量/fresh_ends/span/age 门、RMS 静音门、verify_landmarks 两阶段复核已移植；BroadcastFront 的逐视图独立 session 未移植 |
| `overlap.py` | 62 | overlap.rs | 已 | 重叠验证 |
| `media_balance.py` | 117 | media_balance.rs | 部分 | 左右证据 |
| `music.py` | 95 | radio.rs song/lyrics | 部分 | 歌曲快照与展示键 |
| `recognition_groups.py` | 130 | pcm_stream.rs / shared_hashes | 部分 | ContinuousPCM 已抄；SharedFrontend 对应我们的特征缓存：单一 LRU(96) 跨 resample/hashes/extraction，Raw/adaptive 与 fast hashes 归一到 landmarks-fast 键，单飞计算与命中/未命中统计已移植；键不含采样率（我们的 Analyzer 无 rate 参数） |
| `prepare_resources.py` | 253 | resource_prepare.rs | 已 | 展开/校验 |
| `police_fingerprint.py` | 151 | resource_prepare.rs | 部分 | 准备侧重采样（Kaiser-5）已对齐；纯函数 `police_asset_ids` 命名规则（含同 bank 重号 `_sNNNNN` 后缀）已移植；2026-12 新版的向量化 `spreadpeaksinvector` 是 Python 侧性能优化，Rust 侧不适用；Opus 解码需闭源 `提取单条原声.py`、libopus 与游戏资产，BLOCKED |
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

## 2026-12-13 · 警情卡纯文字化与结构化组合层

本轮把「警情卡怎么显示」从「上游 QML 的复刻」改成「上游语义 + 本项目自己的纯文字排版」，
事实判断不变，只重做显示与生命周期。

### 生命周期

| 上游/旧实现 | 现在 |
|---|---|
| 每次新通报都重算整卡时钟，卡片像刚出现一样重新计时 | 新通报只更新它对应的**那一条事实**，卡片整体寿命不重置；没有新播报满 `police_idle_seconds`（默认 45 s）才淡出 |
| 支援单位（deployment）随阶段结束消失 | 支援行常驻到被**更新的同一单位阶段**替换；搜寻范围/路障/封路同样常驻到新的位置替换或案件结束 |
| 横幅 45 s 亮度阈值 | 历史情报只降到约 78% 亮度（`row_fade`：3 s 内满亮，3→120 s 线性到 200），仍可读 |

### 结构化组合层（新文件 `src/police_status/composer.rs`）

`Card::fields` 仍是「一条事实一行」的扁平列表（由 `field_text()` 产出，事实级测试不变）。
`Card::sections()` 改为委托 `composer::sections()`，把扁平事实按五个区域重组并合成自然中文：

| 区域 | 收哪些事实 | 合成规则 |
|---|---|---|
| 场景 | location / mobility / tracker / event | 多条位置只留最新一条；载具并进同一行「<位置> · <颜色><型号>」，颜色单独成段供标红 |
| 嫌疑人 | suspects（身份/分散/人数） | 原样成句 |
| 单人 | appearance / clothing / threat（带 subject） | 每人一段；多人才画「嫌疑人 A」表头；外貌按逗号串、衣着去掉「上装/下装」段名粘成「黑色夹克」，多件用「、」 |
| 警方行动 | police_location / support | 同一通报的部署点连成一行（「 / 」分隔）；支援单位并成一句「地面二组已到场、空中一号在途」 |
| 未归属 | 无 subject 的 appearance / clothing / threat | 同上句式，单独成段 |

显示层不再输出区段名称（原「现场线索/嫌疑人/警方部署/未归属特征」），因为没有标签就不会出现
「字段名+值」的冗余行。

### 渲染层（`src/plugin/overlay.rs`）

- 删掉部署段 chip 小方块（`CardBody::Chips`、`CardChip`、`chip_rows`、`chip_rank` 全部移除），改为纯文字行。
- 删掉卡片外框 `draw_tone_border`（星级变色 + `lost` 呼吸的虚线框）；不再因呼吸逐帧重画（`changed` 只看卡片内容与页号）。
- 底色由暖棕 `[31,25,21]` 改为中性黑 `[18,18,20]`，透明度 ~55%。
- 取消按时间自动翻页：始终第 1 页，放不下时页脚显示「还有 N 条」。

### 未采用的上游做法（有意不同）

- 未做 `DampedScalar` / `LayoutShift` 行迁移动画：纯文字卡不做逐行位移动画，避免频繁重绘。
- 未做「最后已知位置/载具」的固定前缀模板：位置/载具沿用 `field_text()` 已有的「角色 · 地点（来源）」
  措辞（如「最后目击 · 市中心（警员）」），信息量更大，也避免展示层再判一次时间语义。
- 未做事实白闪（700 ms）：与「取消描边/呼吸/自动翻页」的整卡静态化目标冲突。

## 2026-12-13 · 语义配方表移植（police_scope_recipes.py）

上游 3 324 行 Python 里没有算法，只有人工审核过的事实配方。以前它是「数据未抄」，
schema-1 目录里的老记录因此只剩标题、没有事实。本轮把数据整体搬进仓库：

| 上游对象 | 落地 | 说明 |
|---|---|---|
| `RECIPES`（196 条） | `assets/police_scope_recipes.json` `recipes[]` | `ui_relevance` + `effects`，slot/transform 原样保留 |
| `BRANCH_RECIPES`（2 个 archive / 96 条 rule） | 同文件 `branches` | `archive@hash → rule_hash → {line: recipe_index}` |
| `RECOVERED_PARAMETERS`（10 组） | 同文件 `recovered[]` | `{references, text, parameters}`，按分支引用 + 原文绑定 |
| 转换脚本 | `tools/export_scope_recipes.py` | `--check` 可做陈旧校验；重跑即复现，不手抄 |

Rust 侧 `src/police_status/scope.rs`：

- `effects(doc, reference)`：把 `native:archive@rule:line` 解析成三个键，先要求
  该 rule 在报告的 `confirmed.native_rule_hashes` 里（大小写不敏感），再查表，
  只接受 `ui_relevance == "update"` 的配方。
- `recovered_slots(reference, utterance)`：槽位回收必须同时命中分支引用和
  **逐字原文**（`confirmed.utterance_en`），否则不返回。
- 配方里的 `{slot:[...], transform}` / `join_slots` 不走第二套解析，直接交给
  `metadata.rs::bind()`——和 inline effect 同一条绑定路径，端口不会漂。

接入点 `metadata.rs::reviewed_facts()`：**只有**在 inline `effects` /
`contextual_effects` 一条都没产出时才查配方表；有 inline 事实时配方一律不参与
（`an_inline_annotation_outranks_the_recipe_table` 用例钉住这一点）。

### 剩余差异（①仍未做完的部分）

| 项 | 现状 | 还差什么 |
|---|---|---|
| `normalize_player_effects` | 部分（目视补条目已在 `police_status.rs`） | `sanitize_player_effects` 的逐条边界未对照 |
| `normalize_reviewed_effects` | 部分（inline + 配方两条路都在） | `police_semantics.py` 里 `VERIFIED` 白名单之外的降级分支未逐条核对 |
| `STANDALONE_NATIVE_BRANCHES` | 未移植 | 上游用于「整段独立成句、无 UI 绑定」的分支表 |
| 配方覆盖 | 196/488 条接受配方 | 其余 292 条为被否/重复分支，按上游口径不移植 |
| 旧版本 `ui_annotation` 兼容 | `schema_version < 2` 走配方回退 | `schema_version` 缺失 + `issues` 非空的组合未覆盖 |

## 2026-12-13 · 片段级变化检测（需求 §8）

上游靠 `structureKeys()` + `FactMotion` 只给变化过的事实播动画。HUD 是即时重绘，
没法照搬 QML 的动画树，改用「可见文字指纹」：

- `CardLine::revision()`（`src/police_status.rs`）对**最终上屏的文字**做 FNV-1a：
  整行文本 + 每个 span 的 `alert` 标记与文字。年龄增长、同一句重复播报都不改指纹；
  换字、加颜色分段、合并行变化都会改指纹。用例 `a_line_revision_ignores_the_clock_and_tracks_the_text` 钉住。
- 渲染端 `CaptionWindow` 维护 `line_since: HashMap<u64, Instant>`：每帧把当前卡面的
  指纹登记首次出现时刻，并清掉已消失的指纹（防止长会话涨表）。
- `draw_card_dim` 按 `revision` 查年龄：700ms 内亮度 `+60` 线性回落（`CARD_HIGHLIGHT`），
  其余行仍走 `row_fade(age)`。首次出现的整卡淡入、退出淡出沿用原有 `card_since` / `CARD_EXIT`。

高度过渡（需求 §8.3）：`CaptionWindow.card_height` 记住上一帧目标高度，`card_size_from`
存「原高度 + 起变时刻」，`CARD_GROW = 190ms` 内用 smoothstep 插值返回，窗口随内容平滑长/缩，
行不会被硬切。

## 2026-12-13 · 需求 §6 组合规则 / §7.6 语义配色 / §8 删除淡出（v2.3.9）

这一版把上条末尾的「尚未做：删除事实的淡出」补上，并按需求原文复核了组合与配色。

**§6 组合规则（`src/police_status/composer.rs`）** —— 上游是「一行一个事实槽」，
我们按需求表把同一主体的多个事实合成一句（体貌、衣着、威胁、支援），因此多了一层拼装：
- 体貌：`appearance_phrase` 把体貌词（高个子/健壮/瘦削…）并进性别名词 →「高个子男性，短发」，
  其余特征仍按原顺序逗号分隔；衣着丢掉「上装/下装/头饰/连身装」段名 →「黑色夹克」。
- 载具：`mobility.observed_at_us >= place.observed_at_us` 判「同一条报告」→ 行内「驾驶X」，
  跨报告 → 独立行「最后已知载具：X」（上游没有这条时间语义，是需求 §6.4 加的）。
- 分区：`tracker` 从 Scene 挪到 Deployments（对齐上游 `policeStatus` 模块分区）；
  归属不明的外貌/衣着/威胁统一前缀「未归属：」，不默认挂到某个嫌疑人。

**§7.6 语义配色（逐字段）** —— 上游用 `wantedTone` / `cInkPrimary` 一套固定色，
我们把「未确认」标记一路传到渲染端：
- `CardField.muted`（= `evidenceCertainty == "possible"`）→ `CardSpan.muted` → 渲染端 `CardRun.muted`
  → 该片段单独上 `#BFC4CC`；标题按「目视追捕 `#FFFFFF` / 失去目视 `#E8B66A` /
  明确危险 `#EF7777`（卡面有确认持械或重武器）」取色，分隔线跟随标题色。
- 仍是兜底：用户自己改过的颜色优先。

**§8 删除事实淡出** —— 上游是 QML 的 `LayoutShift` + 行淡出动画树，HUD 即时重绘没有动画树，
改成「上一帧快照 + 原位淡出」：
- `CaptionWindow.last_rows` 记上一帧每行的（指纹、文字、纵坐标），`draw_card_dim` 往 `out_rows` 里写本帧行。
- 两份对不上的行（指纹消失）进 `ghost_rows`，在原位按 `CARD_EXIT_FADE = 220ms` 线性淡出。
- 同时补齐「新增事实 150ms 淡入」（`CARD_APPEAR`）与「整卡首次出现 150ms 淡入」
  （`card_first_shown` + `CARD_FADE_IN`，内容变化不重放）。

## 2026-12-13 · 需求 §04 警频联动 / §05 事实寿命与四个时钟（v2.3.10）

这一版修的是「卡片上永远写着『刚刚』」的根因，并把寿命从「一张卡活多久」拆到「每个字段活多久」。

**§04 续期只能由「仍在播放的那一条」决定（`src/plugin/mod.rs`、`src/radio.rs`、`src/police_status.rs`）**
- 旧实现：`plugin` 每帧把 `hud.police_broadcasts` 里所有 `now < entry.show_until` 的句子
  收集成 id 列表交给 `note_visible_audio`；而 `POLICE_FEED::PERSIST_LINE = 24h`，等于
  「开服以来播过的每一条警频都还在播」。支援行的期限于是被不断用 `now + 5s` 往前推，
  一条十年前的部署也能显示成「刚刚上报」。这是「时间重置」的具体形态。
- 现在：只由本帧真正在屏的 `broadcast` / `partner` 构造 `ActiveSpeech { audio_id, onset, ends_at }`。
  `onset = started_at - cue.start`（句首的音频时刻，与事实的 `observed_at` 同一坐标系），
  `ends_at = started_at + (cue.end - cue.start)`。
- `Status::note_active_broadcasts`：按 `audio_id` 加句首误差 `SPEECH_ONSET_SLACK = 0.16s`
  认实例；期限 `until = (observed_at + SUPPORT_LIFE).max(ends_at + SUPPORT_TAIL)
  .min(observed_at + SUPPORT_HARD_CAP)`，其中 `SUPPORT_HARD_CAP = 65s`。**全部由实例自身
  推导，不含 `now`** —— 重复渲染、回看、改行数、翻页只是把同一条再报一遍，算出来一模一样。
  同一 `audio_id` 换个句首就是另一次播放，各自独立计时。

**§05 一条事实四个时钟（`KnownField`）**
- `first_seen_at`：第一次被通报；`last_reported_at`：最近一次被通报确认（提醒某地点也算
  通报，但**不**把那地点的 `observed_at` 变新）；`last_changed_at` 与 `revision`：只有内容
  真的变了才动，同一件事再说一遍只推 `last_reported_at`。这样「这条多久没变」与「这条
  多久没被提到」是两件事，渲染层才能分别决定「弱化」与「闪一下」。

**§05 字段级寿命规则表（新增 `src/police_status/lifecycle.rs`）**
- `Freshness{Fresh, Known, Stale, Historical, Hidden}`；`Rule{fresh, stale, historical, hide}`
  全部是「自 `observed_at` 起的秒数」，边界用 `>=`（19.999 仍是 Fresh，20.0 进 Known）。
- `rule(target, detail, values)` 按上游各字段的寿命编码：追捕 30/60、失去目视 15/30、
  已下达搜索 30/90、方向/路线 8/15/20 收起、可能地点 15/45、案发地永不老化、
  瞬时动作 10/20 收起、载具 30/60、衣着 60/120、身份与人数永不老化、
  已到场 60/120、在途 20/45、计划 15/30 收起、重大事件 6.5/20/30。
- 不知道的 target / stage 一律走 `Rule::NEVER`（不收起、不冒充新鲜）——安全默认。
- `format_age()` 提供「刚刚 / N 秒前 / N 分钟前 / N 小时前」的文案桶；`age_seconds()`
  的排版取整保持原样不动。
- 已接进 `Intelligence::card` 的条目过滤：`lifecycle::view(...).visible()` 为假的事实
  不再出现在卡上（方向/瞬时动作/计划阶段各自按窗口退场，身份与案发地永不收起）。
  回归测试 `a_travel_direction_leaves_the_card_when_its_window_closes`。

**渲染侧弱化**：`CardField.stale` 标出「已过新鲜窗口」的事实（`Freshness::Stale`
及以后），composer 把它和「可能」一起交给弱化色（#BFC4CC）；语义上仍分开记：
`muted` = 不确定，`stale` = 不新。

**验证**：`cargo test --lib` 393 passed（新增 3 条：实例匹配与幂等续期、65 秒硬上限、
同值复报不改 revision；另 `lifecycle` 11 条规则/边界/文案单测与 2 条卡面级回归（方向退场、老事实标 stale））；`cargo check --all-targets`
0 warning；`cargo fmt --check` 通过。

## 2026-12-13 · 语义层补全：reviewed / player 两层 + 上游离线逐条对照

这一轮把 ① 从“主体完成”推到“分层对齐”，并给出一份可复跑的上游对照。

### 上游的两层结构（这轮之前我们只有一层）

上游 `police_metadata.project()` 对 `ui_annotation` 文档走的是：

1. `police_semantics.normalize_reviewed_effects()` —— **两分支共用**：分支共识（`RECIPES` + `common_effects`）、`observed()` 目视补条目、`UNKNOWN_SHOOTER`/`a6a3d11a`/`000525`/`global_heat`/`tracker`/`deployment` 的作用域修补；末尾调 `normalize_player_effects()`。
2. `normalize_player_effects()` → `sanitize_player_effects()` —— **仅 LocalizationPlus**：把战斗播报投影成播放器 HUD 词汇。

我们此前只有第一层的 inline 效果，没有分支共识的完整接线，也没有第二层。这轮补齐：

- `metadata.rs::reviewed_effects()` = 上游第 1 层；`normalized_effects()` = 第 1 层 + `player_effects()`（第 2 层）。
- `player_effects()`：`visual` 的 `targetKind`（`found suspect in a new vehicle` ⇒ vehicle；场景动作/近战/目击衣着 ⇒ person）、`transition from heat to wanted` 清目视、`suspect abandoned vehicle` ⇒ `mobility{mode:foot}`、`suspect runs through roadblock` ⇒ `deployment{clear,unit:路障}`、近战规则 ⇒ `threat{confirmed,确认持械}`。
- `sanitize_player_effects()`：威胁措辞归一（疑似持械／确认持械／重武器）、`染料`⇒`dyeMarked`、部署单位归一到 `SUPPORT_UNITS` 词汇、地点去 `at the`/`在`/`位于` 前缀、微地点过滤、名字缩短（杰森·杜瓦尔⇒杰森）、去重。
- `enrich_effect()`：`extract_native_clothing`、`vehicleClassKey`/`modelKey`、`majorEvent.state→kind`、`removedItemKey`、`placeKey`/`placeLabelEn`。

### 离线逐条对照（新增，可复跑）

- `scripts/upstream_effects_dump.py`：直接 `import` 上游 `gamesub.police_metadata`，对 `--branch 2.2.5|lp` 的 fixture 目录跑 `project()`，导出 `tests/data/upstream_effects_<branch>.json`（每例含文档原文与上游效果）。
- `src/police_status/parity.rs`：`every_upstream_effect_survives_our_port`（effect 层）、`every_upstream_fact_survives_our_port`（fact 层）。按分支选层：2.2.5 只比 reviewed 层（该分支没有 player 层），LP 比两层；允许差异写在 JSON 的 `allowed_differences` 里，其余任何缺失/改变/多余都判失败。
- 当前结论：两个分支、两层，唯一允许差异是 `subject_scope=shooter` 的 visual 事实——上游各阶段都不做主体过滤，我们在 fact 层沿用 `apply_reviewed_effects` 的守卫丢弃它（`audio_6306f0000_02074f84`）。

### 这轮的行为变化（用户可见）

- 部署行只显示上游 `SUPPORT_UNITS` 词汇；`空中一号` → `空中单位`，`地面二组`/`2-9-1` 这类非支援单位不再进部署行（与上游一致）。
- 命中「发现嫌犯换了辆新车」的播报，卡上会给目视条补 `targetKind=vehicle`；衣着/场景动作补 `person`。
- 威胁行措辞统一为「疑似持械／确认持械／重武器」。

### 测试

`cargo test --lib` 398 passed / 0 failed。新增 `parity` 4 例；原 9 例支援/部署用例的 fixture 单位改为真实支援单位（`特警`/`空中单位`），断言与预期输出同步。

## 2026-12-13 · 事实层 P0（v2.4.0）：四处与上游的有意差异

这一轮改的是事实的语义与寿命，没有改绘制。逐条对照上游（`police_ui_metadata.py`、`police_metadata.py`）：

| 主题 | 上游 | 我们（有意差异 / 对齐） | 理由 |
| --- | --- | --- | --- |
| 纯方向播报（place 为空） | `police_ui_metadata.py:703-712`：把这些值并进**上一条** location 的 `direction`/`directionUpdatedAt`/`directionFact`，不单独成行 | 归一成独立的 `travel_direction` 事实键，卡上单独一行「通报方向：北向」 | 方案 §3.3「方向不要求 place、方向与地点各自键」；上游并入旧行会让「换个方向」覆盖上一条地点的时间语义 |
| 地点 + 方向同一条 effect | 写入同一条 location（`place` + `direction`） | **与上游一致**：仍是一条事实，方向作为字段内组件（`directionUpdatedAt`） | 拆分只在纯方向时发生；避免把一条播报拆成两行 |
| 移动描述（「沿街步行」）的过期 | `police_metadata.py:469-490`：`fact['updatedAt'] = min(model 时钟, 颜色/修饰/年代时钟)`，整行按最老组件算年龄，动作和车型一起走 | `lifecycle::component_rule` + `component_slice`：**瞬时动作 20 秒只删动作片段**，车型/颜色/方式到 60 秒才历史化 | 方案 D03 / §4.2；整行过期会把「车还在」的信息一起吞掉 |
| 来源字段 | `police_ui_metadata.py:493-505`：`value["source"] = q.get("evidence_source")` 仅在 `source` 为空/unknown 时回填 | 限定词落 `evidenceSource`，raw `values.source` 保留；缺 raw source 时同样回退 | 方案 D10；上游单字段混装，无法同时表达「谁看到的」和「哪来的」 |

另：`KnownField::renewed` 现在按 `keys::semantic_values`（剔除 `*UpdatedAt`/`audioId`/`reportTime` 等 12 个非语义键）判语义变化，`Card::same_facts` 比 `muted`/`stale` 而不再比 `observed_at_us`——上游没有 revision 概念，这两条是我们的实现约束（方案 D08）。

离线对照仍然通过：`src/police_status/parity.rs` 对 2.2.5 与 LocalizationPlus 两支、reviewed/player 两层逐条比对，白名单外零差异（上表四处都在效果层之前或之后，不改变效果到事实的映射）。

## 2026-12-13 · 显示层的两处有意差异

- 方向与地点：上游在 `police_ui_metadata.py` 里把「只有方向」的嫌疑方向并进上一条 location 的
  `direction` 字段显示；我们按方案 V2 §3.3 把方向归一成独立事实键（`travel_direction`），
  卡上单独一行「通报方向：向北」，并用自己的 8/15/20 秒窗口收口（上游跟着地点一起过期）。
- 直接目视：上游在直接目视时会让部分地点投影提前退出；我们保留所有位置角色（§6.4），
  只在措辞上区分「最后已知位置 / 警方搜寻范围 / 事发地」。

## 2026-12-13 · 字幕不再参与事实寿命（方案 §5.2 / D17）

上游的支援条以「字幕还在播」为续期依据（`factExpireSec=45` 一类的窗口）。本端删掉了
`ActiveSpeech` 整条链路：事实的有效期只由自己的生命周期规则决定，字幕只影响字幕。
这是与上游的有意差异，换来的是「回看/重播警频不会把旧线索顶成刚刚」。

## 2026-12-14 · 方案 V3 批次 1：组件时钟、方向独立、结束检查点（v2.9.0）

与上游 Veyra-2.2.5 的有意差异（本批）：

| 项 | 上游 | 我们 | 原因 |
| --- | --- | --- | --- |
| 方向 | `police_ui_metadata.py:704-712` 把方向并进同一条 location 的 `direction` 字段（带 `directionUpdatedAt`） | 拆成独立方向投影，与地点共享 `reportOccurrence`，显示层再按主体与播报关系合并 | 方向与地点的有效期不同（方向 8/15/20、地点 15/30），合成一条会让两者同生共死 |
| 方向与地点的组合 | 同一行「地点 · 方向」 | 方向独立计时，地点行在同一次播报时合并方向文字 | 地点重新确认不能延长方向（V3 §04.5） |
| 组件时钟 | 上游按 `labelKeyUpdatedAt` / `colorKeyUpdatedAt` 等别名分别记时钟，行时钟取最旧 | 统一写 `<component>UpdatedAt`，读时按别名表回退旧记录 | 别名键在新旧记录之间不对称会让「只报颜色」看起来像整车重新确认 |
| 结束边界 | 上游 `snapshot()` 直接给 ended 快照 | `end_pursuit` 写检查点后重放 `onset > stamp` 的报告 | 重放不能洗掉「追捕已结束」（V3 §05.2） |

上游 `police_metadata.py:469-490` 的 `_mobility()` 与本批组件时钟表一致（行时钟 = 显示组件里最旧的一个），未改。

## 2026-12-14 · 方案 V3 批次 2–3：显示模型与渲染层（v2.10.0）

上游（Veyra-2.2.5 `police_overlay` 一族）把卡片当成「一行字符串 + 一个整行颜色」来画，
颜色靠关键字判断，超宽就截断或整行换色。本端改成结构化的显示模型，渲染层只负责把它排出来：

| 项 | 上游 | 我们 | 原因 |
| --- | --- | --- | --- |
| 颜色来源 | 整行一个颜色，按关键字（`重武器` / `确认持械`）判危险 | 每个片段自带语义语气（确认 / 疑似 / 历史 / 行动 / 追踪 / 时间…），渲染端逐段上色 | 一条行里同时有「确认」与「历史」时不再被整行同化（方案 §08.2） |
| 换行 | 超宽整行退回单色或截断 | 逐字贪心折行，换行后每段保留原色，标点不落行首 | 换行不能吞掉语义，也不能把线索切掉（§09.1） |
| 颜色通道 | 直接把 sRGB 常量传给 BGRA 接口 | 只在 `settings::police_ink` 一处做 RGB→BGRA，其余全用 sRGB | 修 `#FF8B85` 之类被当 BGR 渲染成蓝紫的问题（§08.3） |
| 行老化 | 越老越暗，直到读不清 | 不按年龄压暗；历史事实改用历史语气色 | 旧线索要可读，只是语气不同（§09.2 / D19） |
| 超高 | 自动分页 | 不翻页、不设详情键：按优先级排到可用高度，剩余折叠成「还有 N 条」 | 操作者要求「全显示，放不下显示到放得下的位置」（§09.3） |
| 人物 | 竖排逐条 | 恰两名明确主体且卡够宽时两列并排，否则单列、人名单独一行 | 省高度又不串行（§09.1） |
| 动画 | 按行重绘 | 按片段稳定 ID（块 + 行 + 片段序号 + 语义修订号）驱动淡入/高亮/淡出 | 同值重新确认不闪、时间桶变化不动画（§09.2） |

## 2026-12-14 · 方案 V4 批次 4：事实身份、片段动画与整条裁剪（v2.15.0）

| 项 | 上游 | 我们 | 原因 |
| --- | --- | --- | --- |
| 衣着与载具的拼法 | 按片段顺序用「 · 」拼（`上装 · 棕色 · 开衫`） | 结构化连写：颜色贴型号、款式贴颜色、年代写成 `型号（年代）`、修饰语用「的」 | 颜色和款式本来就是一件衣服（V4 §07.4 / E09） |
| 方向与载具 | 永远各占一行 | 同主体 + 同一轮报告 + 双方都新鲜 + 方向组件未过期时才合并 | 同一辆车同一轮的方向值得合并，别人的不行（V4 §07.2 / E10） |
| 人物身份 | 由渲染端猜（`suspect_a` → `嫌犯 A`），两人以下压平 | 事实层给 `subject.label`，每个主体一段，两人且都有名字时双列 | 身份是事实的一部分，不该由渲染端推断（V4 §07.3 / E11） |
| 组件时效 | 整条事实一个过期时钟 | `FactView.components` 逐组件算 `Freshness`（行驶方式 20 秒、方向自己的时钟） | 车型还在不等于「还在高速行驶」（V4 §04.2 / E12） |
| 片段 ID | 行内位置序号 | 事实 + 槽位 + 序号 | 前面插入一行不该改掉旧片段的身份（V4 §04.2 / E12） |
| 动画 | 整行一个键，一段变整行重播 | 逐片段取动画键，逐片段淡入与高亮 | 只有变化的那段该闪（V4 §04.2 / E13） |
| 放不下时 | 按视觉行裁剪，「还有 N 条」数视觉行 | 整条裁剪 + 跨区域按 `priority` 取舍，N 数情报条数 | 半截情报和错的计数都不该出现（V4 §04.3 / D-08 / E16） |

## 2026-12-14 · 方案 V4 批次 3：语气分级、人数摘要与主体归属（v2.14.0）

| 项 | 上游 | 我们 | 原因 |
| --- | --- | --- | --- |
| 历史口吻的判定 | 只有 `timeScope = historical` 才换过去时，事实自然老化后仍用现在时 | `composer::dimmed` = 时态历史 **或** 生命周期已 Stale/Historical，载具/方向/衣着都随之改写 | 三分钟前的载具不该继续说「驾驶」（V4 §07.2 / E03） |
| 人数与身份 | 上游只给 `suspects` 结构化字段，卡面一度完全不显示 | `people_block` 先出摘要（`2名嫌犯` / `多名嫌犯` / `身份已确认` / `嫌犯已分散`），再逐人展开 | 人数是接警后最重要的一条信息（V4 §07.3 / E05） |
| 现场行的主体 | 上游位置/载具事实不带人称，多目标时两行分不清 | 多主体时行首加 `嫌犯 A：`；单人明确时不重复 | 看卡的人必须知道哪辆车是谁的（V4 §07.2 / E06） |
| 威胁文字 | 上游 `label` 常直接是「确认持械」，目击者转述也照抄 | `threat_view` 按来源（警员/目击者/监控/未知）与两个确定度重写：`目击者报告持械`、`疑似持械`、`通报持械`、`未发现武器` | 转述与确认不能同色同字（V4 §07.5 / E07） |
| 威胁颜色 | 一律确认红 | `ThreatConfirmed` / `ThreatPossible` / `ThreatHistorical` 三档，由来源与确定度决定；`event_block` 也按事件种类分色 | 红是「现在有枪」，不能给传言用（V4 §07.5 / E08） |
| 称谓 | 「嫌疑人 A / 多名嫌疑人 / N 人」 | 统一「嫌犯 A / 多名嫌犯 / 2名嫌犯」 | D-05 文案口径 |

## 2026-12-14 · 方案 V4 批次 2：状态投影、过期语义与结构化入库（v2.13.0）

| 项 | 上游 | 我们 | 原因 |
| --- | --- | --- | --- |
| 标题状态来源 | 上游 QML 里按「当前阶段 + 若干个 `_STALE_AFTER` 常量」拼标题 | `StatusContext` 一次性投影（追捕 / 跟丢 / 目视 / 重新目视 / 搜寻 / 警戒 / 目击 / 疑似），标题只读投影与事实自己的 `Freshness` | 常量一改就和用户配置的有效期打架（V4 §06.6 / E14） |
| 观察者口径 | 单个观察者的 lost 可能直接改全局状态 | 只有 `subject` 为空的 `visual.lost` / 阶段级 `visual_lost` 才算全局跟丢；目击者与监控的报告进 `witness_report` | 一个路人说跟丢不代表警方跟丢（V4 §06.3） |
| 不确定/历史报告 | possible / future / historical 与当前状态混在一起比新旧 | 三类都不参与「现在是什么状态」；历史 + 疑似两个维度可以同时成立（`CertaintyProfile`） | 一句「可能在北边」不该把标题改成跟丢（V4 §05.1 / E18） |
| 事实能否入库 | 中文模板决定 | `keys::has_renderable_payload` 结构化判定，中文投影只是缓存；投影为空时用结构化字段兜底，兜不出就整行不画 | 上游字段加一条就整条消失/重现，与本端无关（V4 §05.4 / E19） |
| 搜寻独立性 | 「搜寻」命令与「跟丢」混写 | `search.ordered/requested` 写「失去目视 · 已下令搜寻」，只有 `active` 才写「正在搜寻」 | 下令不等于已经在找（V4 §06.5） |
| 生命周期的目的地/外貌/载具 | 目的地 45 秒收起、外貌按分钟级老化、徒步与乘车两套判定 | 目的地 `fading(15,45,45)`、外貌 `known_after(5)`、载具统一 `aged(30,60)` | 方案 §05.3 表（D-01 / D-02 / D-04） |

## 2026-12-15 · 上游匹配算法六项补强

用户要求把前一轮列出的六项上游匹配改进全部落地。本轮不引入闭源 native 前端，
只移植 Python 规则；每项都有单测钉住。

| 项 | 上游依据 | 本仓库改动 | 测试 |
|---|---|---|---|
| 1. 警察流资格与 margin 门 | `stream_provider.py:126-158` | `radio.rs`：`Stream::push_views_layout` 的警频查询用 `(floor=6, limit=32, max_postings)` 并按转换器 lag 投影 `position/age/span`；`police_stream_eligible` 要求 `pos>=0`、`age<=fresh`、`fresh_ends>=2`、`support_span>=0.5`，多候选首位票数不足 runner-up 乘 `margin` 即放弃 | `v7_police_stream_hits_apply_eligibility_and_margin_gates` |
| 2. 广播 lead 门与 landmarks 复核 | `broadcast_stream.py:26-66` | `radio.rs`：`broadcast_lead` 要求 `count >= max(min_votes, runner*margin)`、`fresh_ends>=2`、`support_span>=0.22`、`age<=fresh`；持续/提名/发现路径统一走它。Music/Radio 通知改用 RMS dB `>= silence_db`；新增 `Radio::verify_landmarks`（两相位 `[0,HOP/2]`、`shared_hashes`、postings 轨匹配 ±2 帧、端点须比上次更新、唯一哈希≥`min_votes`、近期端点≥2、span≥0.22、返回 age） | `v7_broadcast_lead_requires_margin_fresh_span_and_age`、`v7_verify_landmarks_requires_same_track_and_newer_endpoints` |
| 3. 统一包变体感知投票 | `unified_catalog.py` / 统一源变体元数据 | `library.rs`：Police 库识别 `reference_identity == "police-unified-source-variants-v1"`，按 `reference_sources.canonical_source_id` 建代表行（组内最小成员）与 `variant_groups`；新增 `canonical_track`/`unified_variants`；`postings`、`probe_pass`、`Lookup` 输出都映射回代表行，定向跳过按 canonical 比较；`radio.rs` 波形复核池用 `unified_variants` 展开全部变体后用 `variant_of` 去重 | `unified_pack_pools_variant_votes_onto_the_smallest_source_row` |
| 4. SharedFrontend 特征缓存对齐 | `recognition_groups.py:20-72` | `fingerprint.rs`：三套独立缓存改为统一 `SharedKey` LRU(96)（`Resample`/`Landmarks`/`Extraction`）+ 单飞计算（`pending` 集合 + 全局 Condvar + epoch；panic 的 owner 自动清理并唤醒等待者）；`Extraction::Raw` 与 `shared_hashes` 共用 `Landmarks` 槽（对应上游 `raw`/`adaptive` → `landmarks-fast`）；命中/未命中统计与 `forget_shared` 保留 | `raw_extraction_and_fast_hashes_share_one_cache_entry`、`one_lru_is_shared_across_resample_hashes_and_extraction`、`concurrent_requests_for_one_window_compute_once` |
| 5. NPC 对话补全链 | `conversation.py`、`conversation_completion.py` | `conversation_catalog.rs`：`Placement`/`Scene`/`Anchor`/`ConversationState`，实现 observe 场景推进与声音角色过滤、choices/candidates、quiet、prediction_ids、used_bridge 单次与 new_play serial；catalog 校验 slots 连续号并建 clip/acoustic placements。`radio.rs`：`ScopedQuality`/`scoped_quality` 逐阈值移植；`ScopedOutcome`/`scoped_match_mono` 多视图分相位哈希、±1 票箱、fresh ends、1.6 裕量、consensus；`context_match` 处理多视图冲突；`bridge_begin` 按 `max(boundary, now-min(interval,window))` 定位窗口起点；`predict_bridge` 按 Scene→边界→RMS onset（0.02 s，`10^(silence_db/20)`）桥接且每场景只用一次；`observe_conversation` 记录候选供下一句消歧；锁定/低音量/全局静音路径接入 `quiet`/`predict_bridge`。`library.rs::consensus` 要求所有 cue 的 source/translation 非空且归一化文本一致，取按时长排序的中位轨 | `v7_scoped_quality_and_voting_follow_conversation_rules`、`v7_context_match_checks_views_and_returns_consensus_candidates`、`v7_predict_bridge_uses_scene_and_single_use_allowance`、`state_advances_scenes_and_filters_candidates_by_bound_voice`、`state_refuses_same_speaker_follow_ups_and_handles_quiet_and_new_plays`、`observing_possible_variants_uses_exact_clip_placements`、`a_reply_needs_one_agreed_nonempty_text` |
| 6. 资源准备侧 | `police_fingerprint.py:26-49` | `resource_prepare.rs`：新增纯函数 `police_asset_ids(bank, stream_ids)`，按 `audio_{bank}_{id:08x}` 生成资源 id，同 bank 出现重号时追加 `_s{index:05}`；准备侧重采样此前已按 Kaiser-5 对齐 | `asset_ids_preserve_known_ids_and_disambiguate_within_bank_collisions` |

### 如实保留的差异与阻塞

- **stream_provider / broadcast_stream**：尚未按「实际信号不同的视图」各建独立 stream session，
  当前仍是单 mid 会话 + lag 投影；上游多视图会在两个不同说话人同时出现时分别累积证据。
- **统一包**：工作区没有真实 unified 资源包，只有合成 SQLite fixture 单测；真实包待实机/资源验证。
- **特征缓存**：键不含采样率，因为我们的 `Analyzer::hashes` 没有 rate 参数；
  `Resample` 是上游 `SharedFrontend` 没有的额外缓存种类（为核对 `ContinuousPCM` 接入前保留）。
- **NPC 对话**：未做 NFKC 归一化（标准库能力所限，仅做 alnum + lowercase 归一）；
  未移植 `ConversationEngine.details()` 诊断字段与独立 `caption_deadline` 租约（沿用现有锁定时钟 + bridge 时长）；
  `conversation.py` 的 `_verify_position` 上下文路径未接入（startup 探测已有 `npc_startup_verify`）；
  `conversation_catalog::replies` 旧辅助保留给测试，不参与识别主链。
- **police_fingerprint Opus 解码**：`提取单条原声.py` 不在上游仓库/本工作区，缺 libopus 与游戏原始资产，
  Opus 解码与资产提取 → **BLOCKED**；312 样本跳过口径随真实资产解码一起验证。

## 2026-12-16 · 日志驱动 NPC/警频整改（I01–I11，v2.24.0）

用户给出实机 `hearclear.log` 与 I01–I11 清单，要求把上游好的匹配算法继续移植并修好 NPC。
逐项交付、证据与限制见 `docs/upstream-algo-v2.24-delivery.md`。要点：

- 紧凑库按需恢复参考轨并进程级共享只读参考索引（I03/I04），修复日志中 NPC
  `ref_missing 18 ref_rows 0`。
- 统一包同源变体不再跨录音合票（I01），实际变体身份贯通定向验证与续验（I02）；
  警频多视图各建独立 `ContinuousPcm` + `StreamSession`（I07），跨视图只去重不求和。
- Rescue 任务预算 200→500 ms、阶段累计 40%/70%/100% 切分（I05）；
  Fast/Rescue/Residual 池化候选共用 `verify_pooled_candidate`（I06）。
- NPC 上下文参考位置复核（I08）；文本 NFKC + 大小写折叠（I09），对话目录严格校验
  resource/revision/clip 集合，bridge 与 Precision 字幕加入独立保持租约（I09）。
- Music/Radio 与其它频道共享连续流式前端（I10，既有主路径复核）。
- 警情卡空块/历史事件/过期追捕标题/possible 目的地寿命修复，见交付文档。
- **I11 同源真实音频对照 BLOCKED**：工作区与上游均无真实音频/标注素材，不伪造结果。
- 上游 `conversation.py` 的 `details()` 诊断字段与 `_verify_position` 全路径仍未移植；
  Opus 解码与闭源 native 保持 BLOCKED/不移植。

## 2026-12-16 · 索引预生成与统一候选整改（J01–J09，v2.25.0）

按用户清单 J01–J09 继续移植上游规则：大型 NPC 参考索引在准备阶段预生成并随资源下发（J01），
参考缓存改为真正 LRU 并对并发转置单飞去重（J02）；流式提名带视图身份、证据按视图独立（J03），
流式候选在来源声道 PCM 上复核（J04）；同源变体保留有限备选而不跨变体求和（J05）；
Residual 真正进入统一候选池（J06）；Fast/Rescue 候选跨 worker 边界保留（J07）；
Rescue 阶段预算与精验截止检查补齐（J08）；电台与音乐共享同一套流式前端实例（J09，
新增 `broadcast_front.rs`，对齐上游 `BroadcastFront`）。逐项交付与证据见
`docs/upstream-algo-v2.25-delivery.md`。

## 2026-12-16 · 同步与逐声道判定、候选池与位置验证（K01–K08，v2.26.0）

按用户清单 K01–K08 继续补齐：共享 `BroadcastFront` 增加 generation 与断点同步（K01）；
警频领先门与 margin 门按声道独立判定（K02）；旧 NPC 资源在播放线程禁止整库参考转置，
共享参考索引的线程等待改为有上限（K03）；安装自检断言 NPC 包实际使用逐录音索引
`track-postings`（K04）；候选池提升为这一窗的共享 `Radio::pool`，Residual 与其它来源
真正进同一集合（K05）；第二路候选按质量序复核并保留同源变体备选（K06）；Rescue 阶段份额
到点未轮到记 `NotRun` 而非开跑再被掐断（K07）；NPC 参考峰位置验证绑定同一观测并补齐
`{hash_count, age, position_error}` 诊断（K08）。逐项交付与证据见
`docs/upstream-algo-v2.26-delivery.md`。

## 2026-12-16 · 空档同步、实时线程与候选池证据排序（L01–L06，v2.27.0）

按用户清单 L01–L06 继续整改：共享广播前端检测到音频空档时与显式断点一样推进共享
generation 并重置所有视图时间线（L01）；NPC 播放线程的紧凑库从打开起禁止参考扫描，
查询参考行时先于等待拒绝扫描、只读缓存（L02）；候选池条目保留来源声道与窗口身份，
裁决只用当前身份条目（L03）；候选质量按实际声学证据（复核状态、票数、相关度、年龄、
新鲜度）排序，五来源都把各自证据带入候选池（L04）；五来源提名在统一时机
`settle_window` 裁决一次并共享 `pool_verify_attempts` 复核预算（L05）；NPC 参考验证缓存
绑定 PCM 地址 / 长度 / 内容哈希与声道视图（L06）。逐项交付与证据见
`docs/upstream-algo-v2.27-delivery.md`。

## 2026-12-16 · 第二路统一裁决、候选证据与警情卡复核（M01–M06，v2.28.0）

按用户清单 M01–M06 继续整改：主视图、侧声道与上下文匹配全部确定最终胜出视图与 PCM 后
再统一结算候选池（M01）；普通主路各提前返回分支先把当前视图 Stream 提名记入候选池（M02）；
NPC 上下文匹配返回实际胜出视图并切换到该声道 PCM 复核与续跟（M03）；候选保留原始证据
窗口并另记当前复核窗口（M04）；候选验证相关度与残差消除相关度分开保存，只有前者参与质量
排序（M05）；第二路最终提交失败后按顺序尝试受共享预算约束的同源变体备选（M06）。
同时复核警情卡逻辑与显示实现，修复 420 高度上限被 `top_inset` 绕过、标题粗体测量、片段
高亮对已饱和 alpha 加法无效与全局标签列压缩其他块正文四处显示问题。逐项交付与证据见
`docs/upstream-algo-v2.28-delivery.md`。

## 2026-12-16 · 第二路跨声道裁决、流式收集与候选证据身份（N01–N06，v2.29.0）

按用户清单 N01–N06 继续整改：第二路裁决覆盖全部有效声道，每条候选只用自己来源声道的
PCM 复核并保存该声道样本（N01）；流式候选在 `analyze` 入口一次收集全部有效视图，不受
主路声道提示与提前返回影响（N02）；Fast/Rescue 候选分别保留搜索类别、原始证据窗口与视图
身份（N03）；第二路提案只保存独立通过声学门的候选，取消未复核的同源变体备选，并增加
每窗共享联合拟合预算（N04）；新增缓存参考测试入口与双路警频跨声道成功发布正例测试
（N05）；NPC 音乐遮盖真实音频对照因缺少真实音频/标注素材保持 BLOCKED，未伪造结果
（N06）。逐项交付与证据见 `docs/upstream-algo-v2.29-delivery.md`。

## 2026-12-16 · 第二路来源声道、跨声道续验与流式备选（O01–O07，v2.30.0）

按用户清单 O01–O07 继续整改：第二路正式状态保留来源声道，提案携带来源视图到提交点
（O01）；第二路续验从单路探测移至跨声道最终裁决阶段，使用第二路自己的来源声道 PCM
（O02）；新增双路持续播放多窗口正例测试（O03）；每视图保留有限流式备选并进入统一候选池
（O04）；Fast 与 Rescue 完整保留全部有界候选，每条候选带自己发布结果的独立证据质量
（O05）；第二路续验与提交共享每窗复核/联合拟合预算（O06）；双路真实音频与上游对照因缺少
真实音频/标注素材保持 BLOCKED，未伪造结果（O07）。逐项交付与证据见
`docs/upstream-algo-v2.30-delivery.md`。

## 2026-12-17 · 剧情音乐字幕与上游资源线兼容

按上游 `v2.2.5.9` 与 2026-12 资源梳理，移植 `mission_song_probe.py` / `mission_lyrics.py`
到 `src/mission_song_probe.rs`、`src/mission_lyrics.rs`，并在 `Library` 中实现 drop-in 语言包
发现/校验、`source_only` 与 `mission-lyrics.json` 自动发现，接入 Music 频道 `Radio` 的窗口推进
与歌词输出；安装器在资源包携带可选剧情文件时一并提取。上游数据库独立包不含 `mission-lyrics.json`
和 670 条 mission cue（全功能包/翻译仓库语言包才提供），真实资源已实测加载；随后补齐剧情
会话持久化（应用实例临时目录、原子写入与 worker 重启/语言切换恢复）、Music 频道 125 ms
focused 额外扫描（不改动普通窗口时序）以及扁平倒排索引和 `Arc` 歌词缓存，详见
`docs/upstream-vlp-2026-12-delta.md` 第三节。

## 2026-12-17 · 字幕语言包更新与升级界面

在设置窗口「资源下载」页新增独立「字幕语言包」更新：`src/subtitle_updates.rs` 实现翻译仓库
protocol 1 索引解析校验、按识别库 `audio_revision` 判定可用性、`.sqlite.gz` 基线解压/绑定/
完整性校验以及原子 drop-in 安装；`release_catalog::subtitle_index` 拉取索引，
`resources::install_subtitle_updates` 依次下载并安装；索引含 `patches` 时先按最少字节选链
（同价取完整基线），严格校验补丁绑定/译文操作后在副本事务中应用并校验，失败自动回退完整
基线。旧数据库包、增量更新包、旧 manifest 与旧字幕路径保持兼容，语言包只追加
`languages/<locale>/<resource>.sqlite`；界面标注可更新项数/体积、已是最新、需先更新识别库，
旧 Music 包缺剧情音乐时标注「不含剧情音乐」。真实翻译仓库 v1.2.0 的 Music 基线与旧 Music
识别库已实测安装通过；Windows 图形分支需 CI/实机验证。
