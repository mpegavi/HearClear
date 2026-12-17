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

## 二、识别侧（本次未移植，逐条列明）

上游这一版的识别改动集中在 `police_sequence.py`，都作用在「两个声音同时出现」的联合确认上，
以及「结果晚到」的宽限上：

| 上游改动 | 作用 | 我们的情况 |
|---|---|---|
| `_alternating()` | 交替说话的两个声音：把对方参考投影掉，在分开的短块上数各自的独立贡献 | 未移植。我们的 `src/police_sequence.rs` 有联合确认，但没有「交替说话」这一路 |
| `_has_distinct_audio()` | 弱的一方只有在最近有一块与赢家不相交的声音时才保留 | 未移植 |
| `_surrounds_last()` | 短促插话不能先锁定：要求插话开始前就有拟合、结束后还有不相交的正块 | 未移植 |
| `_process()` 拆出 `_evaluate()` 重试 | 早期种子对齐差几个采样时，换一个对齐再验一次 | 未移植 |
| `retrieval_lag` 宽限 | 晚到的救援结果按实测检索延迟给宽限，上限 750 ms | 未移植 |
| `recover_short_candidates(early=True)` | 统一序列路径用更早的提名窗口：6 秒录音、0.16 秒跨度 | 未移植（我们没有 early sequence 开关） |
| `police_residual._subtract()` | 残差提名里按块跟踪变化的增益再相减（只在 early sequence 下启用） | 未移植（我们没有 early sequence 开关） |
| `spreadpeaksinvector()` | 高斯峰扩散改成一次 NumPy 运算 | 不适用：等价实现已在我们 `fingerprint.rs` 里（Rust 侧没有 Python 循环开销） |

这些改动都在上游 Python 的联合确认实现内部，端口需要同时改 `src/police_sequence.rs` 的假设
结构与门限，收益（多说话人场景少漏一条）与风险（放宽确认门限）都比卡面语义大得多，
不适合和卡面修复混在同一个补丁版里。**建议单开一个版本做**，并在移植时同步移植上游
`scripts/gamesub/tests/` 里对应的回归用例。

## 三、结论

- 卡面语义这一轮补齐了三处与上游的差距：字段级交集不再整条作废、地点凭标准化标识合并、
  英文原名只当显示数据（v2.36.5）。
- 识别侧六项改动留到下一个版本逐条移植，不在本版冒险放宽确认门限。
