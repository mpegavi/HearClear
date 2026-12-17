# 上游 LocalizationPlus 2026-12 新版差异对照

对照对象：`/Users/mpeg/Downloads/Veyra-LocalizationPlus-main (1).zip`（解压到独立目录
`/tmp/hc-vlp-new/Veyra-LocalizationPlus-main/`），与仓库内的既有参照
`reference/Veyra-LocalizationPlus-main/`（2026-07-10 快照）逐文件比对。
上游 `scripts/gamesub/python/gamesub/` 目录下有变化的文件：
`police_candidates.py`、`police_clothing.py`、`police_fingerprint.py`、`police_metadata.py`、
`police_residual.py`、`police_scope_recipes.py`、`police_sequence.py`、`police_support.py`、
`police_ui_metadata.py`；新增文件 `data_updates.py`、`mission_lyrics.py`、
`mission_song_probe.py`、`recognition_offers.py`、`recognition_queue.py`、`resource_updates.py`、
`subtitle_updates.py`、`update_assets.py`、`update_workflow.py`。

判定口径同 `docs/upstream-port.md`：**已**＝逐条落在我们的代码里；**等价**＝换了实现但行为
目标相同；**部分**＝主链路有、缺若干规则；**不适用**＝我们的产品形态没有这个组件；
**不抄**＝理由是产品差异或风险，不是缺时间。

## 一、卡面语义（本次已移植）

### 1.1 原始语言标签只当显示数据

上游新增 `ORIGINAL_LABELS`（`typeEn`/`colorEn`/`modelEn`/`vehicleClassEn`/`descriptionEn`/
`modifierEn`/`eraEn`/`colorLabelEn`/`markingEn`/`nameEn`/`labelEn`/`movementDetailEn`），
配套两个函数：

- `report_fields()`：比较事实时把这些键摘掉——换个英文写法不等于换了一条情报；
- `shared_labels()`：只有所有候选都说一样的英文标签才留下。

上游同时把这些标签作为 `*En` 字段写进事实（`police_metadata.py::_project_rule`、
`police_clothing.py::clothing_update`），
并在上游自己的 `_mobility()` 里做「中文字段更新了、新的英文标签没跟上就丢掉旧英文标签」。

**我们的情况**：我们的卡面只出中文，不需要 `*En` 字段本身；但「显示数据不是独立证据」这条
规则要照做，否则英文原名一改，整条地点/载具就作废了。

**已移植**：

- `src/police_status.rs::merge_common_fact()` 改成上游 `common_effects()` 的逐字段求交集：
  只有两边都说出、且说得一致的字段才写进共识；说不一致的字段**只丢这一项**，不再整条作废。
  型号冲突（轿车 / 跑车）照旧只丢型号；**载具种类冲突**（轿车 / 摩托）与地点冲突仍然整条
  不合（`docs/police-hud-requirements.md` §4.2 的硬要求）。
- `src/police_status/keys.rs::semantic_values()` 把原始语言标签排除在「内容变了吗」之外，
  英文标签变了不会让卡片重新高亮。
- 地点的英文原名仍然只在两边一致时保留。

### 1.2 地点按标准化地点标识合并

上游的未配对分支用 `placeKey`（标准化地点标识）配对地点：同一个地方的两种叫法（上游注释
写的「同一艘船/同一个地方的别名」）凭标识合并，绝不凭名字相似合并；合并后只保留两边一致的
字段，地点名缺失时退回英文标签或标识本身。

**我们的情况**：`docs/police-hud-requirements.md` §4.2 早就写着「位置必须验证其标准化地点标识
以及位置角色，不能仅凭名称相似进行合并」，但代码一直只按中文地点名比对——要求与实现对不上。

**已移植**：`src/police_status.rs::same_place()`——两边都有 `placeKey` 时凭标识比对，
没有标识时才退回按名称（老归档没有标识）。地点角色仍必须落在同一个槽位。

### 1.3 显示元数据不再作废已接受的事实

上游新增 `original_slot()`：「显示元数据是可选的；一个没翻译或含糊的英文值，不能作废一条
在素材包里已经被接受的事实。」上游还把 `field + 'Key'` 改成复用同一次英文绑定结果，避免
二次绑定失败。

**我们的情况**：已经是这样——`src/police_status/metadata.rs` 里英文地点绑定失败时只是不写
`placeKey`/`placeLabelEn`，事实本身照旧成立。

### 1.4 其余已对齐的上游改动

| 上游改动 | 我们的状态 |
|---|---|
| 原生地点槽位加宽到 10 个（`in area` / `at location` / `specific building` / `building name on street` / `street crossing` / `street` / `area` …） | 已（`police_status/metadata.rs::native_place`） |
| 单位用稳定 ID 合并（`军方`/`军方增援`、`警犬单位`/`警犬`、`坦克支援`/`坦克`） | 已（`police_status/support.rs::UNIT_ALIASES`） |
| 衣着部位补稳定键 `typeKey` 与英文原名 `typeEn` | 等价：我们只存中文显示名 + 稳定键，不存英文原名（卡面不出英文） |
| 原生地点补 `placeLabelEn` | 不适用：我们的卡面只出中文；地点的英文标签由 reviewed effects 提供 |

## 二、识别侧（v2.36.6 已移植）

上游这一版的识别改动集中在 `police_sequence.py`，作用在「两个声音同时出现」的联合确认、
「结果晚到」的宽限和「短候选回收」上，另有一条 `police_residual.py` 的逐块变增益相减。
v2.36.6 已逐条移植：

| 上游改动 | 作用 | 我们的落地 |
|---|---|---|
| `_alternating()` | 交替说话的两个声音：恒增益联合检验不成立时，把对方参考投影掉，在分开的短块上数各自的独立贡献；拟合窗口不计入，对方范围之外的干净句首/句尾正块可补第二个证据块 | 已：`police_sequence.rs::alternating_joint()`，作为 `police_waveform::two_sources` 之后的补充路径，只对公开 ID 不同的两条假设尝试 |
| `_has_distinct_audio()` | 被压制的弱假设，最近有一块与赢家参考不相交（相关系数 < 0.25）的声音才保留，不能凭它直接确认 | 已：`police_sequence.rs::has_distinct_audio()`；重置循环里据此跳过保留的假设 |
| `_surrounds_last()` | 短促插话先锁定后，晚到的长句要重新显示，必须在插话开始前已拟合、上一句停止后又有一个不相交的正块（共享前缀不算） | 已：`police_sequence.rs::surrounds_last()`，接入可见性判断的 `revisit` |
| `_process()` 拆出 `_evaluate()` 重试 | 早期种子对齐差几个采样时，换一个对齐（只用还没试过的块）再验一次；独立验证成功、位置动了超过 1 个采样、且原来没确认或新分数高 0.10 以上才替换 | 已：`evaluate()` + `process()` 包装；沿用原 `Hyp` 对象原地更新 |
| `retrieval_lag` 宽限 | 晚到的救援结果按实测检索延迟给宽限：`0.35 + retrieval_lag`，上限 0.75 秒；提名时声音已经放完的窗口不给 | 已：`Hyp.retrieval_lag = end - arrival.stamp`；此前我们统一的 1.20 秒放行窗口被这条替换 |
| 发布后从活动假设移除 | 已发布的那条假设从 `states` 拿走（留在 followers 续跟），否则它的旧结论留在 rows 里当「势均力敌的对手」 | 已：`self.states.retain(...)`；上游用例 `a_longer_voice_confirmed_after_a_short_interruption` 正是由此暴露我们此前缺这一步 |
| 联合确认的 followers 上限守卫 | 同一时刻最多两路真实声源（含 follower）：已有 follower 不属于拟选的这一对时，不再起新的联合确认对 | 已（v2.36.7）：`police_sequence.rs::followers_allow_pair()` |
| `recover_short_candidates(early=True)` / `_candidates(early=True)` | 短候选回收放到 6 秒以内、候选准入跨度门 0.16 秒；流式资格门仍是 0.5 秒 | 已（v2.36.7）：`radio.rs::supplement_short()` 的种子上限 6 秒、抬票跨度 0.16 秒；`probe_pass` 的候选准入改用 `POLICE_CANDIDATE_MINIMUM_SPAN = 0.16`，流式资格门单独保留 `POLICE_STREAM_MINIMUM_SUPPORT = 0.5` |
| `police_residual._subtract()` + early 残差提名 | 残差提名里按 90 ms 块估局部增益再相减；early 模式残差候选也走 `_candidates(early=True, short_rescue=True)`：种子 4 票（短录音靠轨道索引补回常见哈希），最终要 6 个不同哈希、最近窗口 2 个以上帧尾、跨度 ≥ 0.16 秒、位置合法 | 已（v2.36.6/v2.36.7）：`radio.rs::subtract_present()` 逐块变增益；`police_residual_nominate` 按 early 口径重建候选证据（`residual_hits`/`residual_evidence`），用逐轨参考行补回被封顶倒排挡掉的常见哈希 |
| `spreadpeaksinvector()` | 高斯峰扩散改成一次 NumPy 运算 | 不适用：等价实现已在我们 `fingerprint.rs` 里（Rust 侧没有 Python 循环开销） |

### 保留的既有差异（不是漏移植）

我们在更早的版本里为了让短促警频活下来，专门放宽过几道门限；这版只补上游的新语义，
不把这些既有差异回退：

- `strong` 强块和门限 0.50（上游 0.60）；
- `ok` 的哈希数 `nh >= 4`、尾块时限 `end - last < 1.20`（上游 6 / 0.75）；
- 活动假设修剪 `end - last <= 1.5`（上游 1.0）、续跟发布时限 0.60 秒（上游 0.35）。

### 上游用例移植情况

- 已移植并作为回归测试：`a_delayed_rescue_of_a_short_voice_does_not_replay_stale_audio`、
  `a_longer_voice_confirmed_after_a_short_interruption`（`police_sequence.rs`），
  `variable_gain_subtraction_reduces_the_known_voice_without_erasing_the_other`（`radio.rs`）。
- 上游的端到端交替用例 `test_alternating_dominance_without_constant_gain` 依赖假指纹行
  在 `verify_rows` 里碰巧命中的频谱复核，才能让两路同时达到 `ok`（我们的 `Analyzer` 与
  上游 `stft` 实现不同，搭同一夹具时第二路走不到 `ok`，实际从未进入联合分支）。因此改成
  直接验证 `alternating_joint` 的单元测试（交替确认、单路不确认、第二路证据过期需句尾正块），
  外加端到端 `a_similar_prefix_then_wrong_tail_cannot_supply_an_independent_voice`
  （共享前缀不能当第二路独立声音）。

## 三、音乐剧情字幕（mission lyrics）与上游资源线

### 3.1 上游三套资源线

| 资源线 | 内容 | 与剧情音乐的关系 |
|---|---|---|
| `localizationplus-db-*`（如 2026.12.7 数据库独立发行） | 四个整库 zip；Music 包只有 `tracks.sqlite`、`postings.*`、旧字幕库 | 不含 `mission-lyrics.json`，旧 Music 字幕库 32172 条 cue、无 mission cue；tracks 无 mission id |
| 全功能发布 `v2.2.5.9`（应用三分卷约 5GB） | 完整 `GameSub/`：`resources.json`、`music/tracks.sqlite`、`music/mission-lyrics.json`、`languages/zh-Hans/music.sqlite` 等 | 含剧情音乐指纹库与新版字幕语言包；`resources.json` 的 music 行没有 `mission_lyrics` 字段，靠目录发现 `music/mission-lyrics.json` |
| 翻译仓库 `GTAVI-LocalizationPlus-Translations`（v1.2.0） | `pack.zh-Hans.zip` / `pack.zh-Hant.zip` 与单库 `.sqlite.gz`，解压到 `GameSub/languages/` | 只有字幕（含 670 条 `mission_edit_*`/`mission_scene_*`），没有 `mission-lyrics.json` 和音频指纹；必须匹配识别库的 `audio_revision` |

实测全功能包资源：`mission-lyrics.json`（v2，约 17.9 MB，fingerprint `[1,11025,70,512,256]`，29 edits / 18 scenes，约 118 万条指纹，不含 cues）；
`languages/zh-Hans/music.sqlite`（32846 条 cue，其中 670 条 mission cue；`schema_version=1`、`subtitle_db_format=1`、`audio_revision` 与全功能 Music 指纹库一致）。

### 3.2 已移植

- **指纹探针**：`src/mission_song_probe.rs`——与上游 `mission_song_probe.py` 同口径的 5 kHz 带通/滤波、Kaiser-5 重采样、MSB-first packbits + base64 编解码与相关峰匹配，含 scipy 固定向量回归测试。
- **剧情歌词银行**：`src/mission_lyrics.rs`——完整移植 edit/scene/takes/splices、focused 命中规则、播放时钟与预测、`shadows` 遮盖、edit/scene 切换及替代结尾规则，并保留上游校验错误语义；28 个合成用例覆盖主要分支（含上游 `weak_music` 与 worker 重启/语言切换后的会话恢复用例）。
- **会话持久化/恢复**：`src/mission_lyrics.rs::persist()` / `restore_session()` 按上游格式原子写入 `armed`、`last_cue`、`scene`、`edit`（同目录临时文件 + rename，相同或近似状态跳过重写，失败即关闭持久化不影响识别）；`Radio::open_channel_with_session` 在 Music 频道加载时恢复；插件 `run()` 为每个应用实例创建独立临时目录 `hearclear-mission-session-<pid>`，退出时清理，因此 worker 重启/切换语言仍保留一次性剧情进度。
- **focused 额外扫描**：`Stream::push_views_layout` 在 Music 频道 `mission.waiting()` 时，于普通窗口之间按 125 ms 插入 `Radio::mission_focus`（2.2 秒末尾 PCM、只查已 armed 目标、使用 `focused=true`），不改动 `until_query`、普通窗口时钟与锁定状态；正常窗口仍用 4 秒末尾 PCM、`focused=false`，两种路径都在 `mission_tick` 后调用 `persist()`。
- **资源兼容**：`src/library.rs` 按上游规则发现并校验 `languages/<locale>/<rid>.sqlite` drop-in 语言包（优先于 manifest 字幕、拒绝 symlink 跳转、校验 `resource_id`/`audio_revision`/`language`/schema/必需列），实现 `source_only` 时清空译文；manifest 缺 `mission_lyrics` 时自动发现 `music/mission-lyrics.json`。
- **播放集成与缓存优化**：`src/radio.rs` 在 Music 频道加载剧情银行，每个正常窗口用重采样末尾 4 秒 PCM/哈希调用 `mission.step`，采集重开时 `reset_capture`；`lyrics()` 优先输出剧情时钟/场景呈现，`shadows` 命中时抑制普通歌词，否则回退原音乐歌词。剧情倒排索引改为按哈希排序的扁平 `Vec<Posting>` + 两次二分定位；edit/scene/普通歌词/剧情呈现的 cue 列表改为 `Arc<[Cue]>` 并预生成跳过首句版本，避免每次呈现深拷贝整份歌词。
- **安装器**：`src/bin/hearclear-setup/resources.rs` 的 Music 紧凑包解压遇到 `music/mission-lyrics.json` 或 `languages/<locale>/music.sqlite` 时一并解出，并在 manifest 写入 `mission_lyrics`；数据库独立发行旧包没有这些文件时保持原行为。
- **独立字幕语言包与升级界面**：新增 `src/subtitle_updates.rs`，读取翻译仓库 `index.json`（protocol 1），校验格式/安全文件名/HTTPS/摘要，按已安装识别库的 `audio_revision` 计算每项状态（可更新 / 已最新 / 缺少识别库 / 音频修订不匹配 / 不同 tier）；下载 `.sqlite.gz` 基线后校验解压大小、`resource_id`/`language`/`pack_tier`/`audio_revision`/`structure_sha256`/`resource_revision` 与 SQLite `quick_check`，通过后才原子替换到 `<pack>/languages/<locale>/<resource>.sqlite`，拒绝 symlink 路径、活动 WAL/SHM/journal 与跨 tier 覆盖。设置窗口「资源下载」页新增「字幕语言包」复选框：显示可更新项数与体积、已是最新、需先更新识别库等状态，可与四个整库分开只更新语言包；检查数据库目录时并行检查语言包索引，失败不影响识别库目录。旧数据库包的旧升级流程、版本跳过、manifest 字段与旧字幕路径保持不动，新语言包只追加 drop-in 文件（老程序忽略，新程序优先并校验失败时回退旧字幕）；同样版本的旧 Music 包缺剧情音乐时，界面标注「不含剧情音乐」并提示需上游完整资源包。
- **字幕增量补丁链**：`subtitle_updates.rs::plan_update()` 按上游 `select_assets` 做最少字节 Dijkstra 选路（只考虑解压后 ≤32 MiB 的补丁，同价保留完整基线，缺修订/跨 gap/更贵时回退基线，目标修订比索引新时不降级）；`Status::Available` 显示计划实际下载字节。`install_patch_chain()` 严格校验补丁解压大小、JSON 绑定（`patch_format=1`、`resource_id`/`language`/`pack_tier`/`audio_revision`/`structure_sha256`、起止修订号与操作数）、`set_translation`/`clear_translation` 规则与同补丁 cue 去重；在副本上用 `BEGIN IMMEDIATE` 事务逐条 `UPDATE subtitle_cue SET zh=? WHERE cue_id=? AND source_rev=?` 并校验 `changes()==1`，最后更新 `meta.resource_revision`，提交后走同一套完整性/绑定检查再原子替换，失败不改动原库。`install_subtitle_updates` 优先下载并应用补丁链，任一补丁下载/校验/应用失败（非用户取消）自动回退下载完整基线，并在结果消息区分增量/完整更新。
- **真实资源校验**：用上游全功能包的真实 `mission-lyrics.json` + `music-zh-Hans.sqlite` 跑临时实测（未提交数据）：drop-in 语言包被优先选中并校验通过，mission cue 670 条，`MissionLyrics::load` 成功；全量测试 878 项通过，`cargo fmt --check`、`cargo check --locked --all-targets` 通过。

### 3.3 尚未移植 / 已知限制

- 剧情 focused 调度已接入滚动采集窗之间的 125 ms 额外扫描；离线回放也会在任务 armed 时按同样条件执行（不影响普通窗口时序）。
- 当前上游数据库独立发行包不含剧情数据；安装器只有在压缩包实际携带上述文件时才能安装剧情字幕。全功能应用三分卷的下载/解压安装不在安装器流程内，仓库也不内置第三方数据。
- 上游 `recognition_offers.py` / `recognition_queue.py` / `resource_updates.py` 的签名识别目录与整块资源增量更新仍属于安装器/更新基础设施，未纳入本地运行时识别算法。
- 新版语言包更新界面与下载执行分支位于 Windows-only 的 `src/bin/hearclear-setup/*`，本机 macOS 只编译检查了库、CLI 与非 Windows 测试，Windows 图形界面与 `download` 分支需由 GitHub Windows CI/实机确认。

## 四、结论

- 卡面语义这一轮补齐了三处与上游的差距：字段级交集不再整条作废、地点凭标准化标识合并、
  英文原名只当显示数据（v2.36.5）。
- 识别侧七项改动在 v2.36.6 逐条移植（交替说话联合确认、弱声保留、插话不先锁定、重拟合重试、
  检索延迟宽限、发布后移出活动假设、残差逐块变增益）。
- v2.36.7 再补三项：联合确认的 followers 上限守卫、候选准入跨度 0.16 与流式资格门 0.5 拆开、
  残差提名走 early `_candidates(early=True, short_rescue=True)`（4 票种子、轨道索引补常见哈希、
  6 哈希/2 帧尾/0.16 秒跨度/位置门）；`spreadpeaksinvector` 不适用。
- 后续优化补齐剧情会话持久化、Music 125 ms focused 调度、扁平剧情索引与 cue 共享缓存，
  以及字幕增量补丁链的规划/事务应用/自动回退；对应真实资源与 Windows-only 安装界面仍需
  CI/实机确认。
