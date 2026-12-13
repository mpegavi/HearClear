# 警情算法与 HUD 专项优化 · 交付清单

需求出处：`docs/police-hud-requirements.md`（2026-12-13 存档，十项）。本文按需求 §12 的交付清单逐项对账，标出证据位置与仍未完成的部分，供验收与后续排期。

## 一、十项总账

| # | 需求 | 状态 | 落点与证据 |
|---|---|---|---|
| 1 | 语义作用域规则 + 配方移植（含差异清单、回归测试） | **完成（主体）**；差异清单见 §二 | `tools/export_scope_recipes.py`、`assets/police_scope_recipes.json`（196 条配方 / 2 个 archive 分支 / 10 组恢复参数）、`src/police_status/scope.rs`（7 个测试）、`metadata.rs` 的 `reviewed_facts` 回退链；差异表在 `docs/upstream-port.md` §剩余差异 |
| 2 | 字段级共同事实抽取 | **完成** | 仅对 `mobility` + `location` 做字段级交集；`police_status.rs` 的 `common_facts()` (:949) / `merge_common_fact()` (:903)（要求 target/operation/subjectId/timeScope/evidenceCertainty/evidenceSource/subjectScope/observerScope 一致，破坏性 operation 不部分匹配，多解放弃） |
| 3 | 生命周期 Idle / Active / Ended，去时间重置 | **完成** | `Incident::{Idle, Active, Ended}` (:1168-1172)，`Ended` 由 `Report::standdown("追捕已结束")` 给出结束摘要；保留 `REPORT_LIMIT = 128` (:30)、`FACT_HISTORY = 90` (:29)、checkpoint、`pursuit_boundary`；测试 `new_pursuit_reports_extend_the_card_until_inactivity_or_standdown`、`a_native_suspect_down_call_ends_the_pursuit` |
| 4 | 支援 / 搜寻状态常驻 | **完成** | 部署行按 unit 常驻至被替换，`search` 状态常驻到 `standdown`；测试 `a_card_with_only_a_deployment_row_stays_on_screen_and_keeps_its_clock` |
| 5 | `composer.rs` 结构化组合层 | **完成** | `src/police_status/composer.rs`：`sections(card) -> Vec<CardSection>` 按标题 / 位置·载具 / 外貌·衣着 / 威胁·疑点 / 部署五个区组装，只吃已解析的字段，不碰原始 metadata |
| 6 | 纯文字紧凑卡（去图标/星星/翻页/呼吸） | **完成** | `overlay.rs` `CardLayout`（宽度由 HUD 版面决定、默认 300；内边距随字号、标题 18 / 正文 15 / 辅 12、行距 4、区间距 8、无外框无图标、无 chip 小方块）；`Card.stars/lost` 不再驱动描边呼吸，只保留颜色分级 |
| 7 | 片段级变化检测与渲染优化 | **完成（核心）**；两处过渡未做，见 §三 | `CardLine::revision()`（FNV-1a，年龄不参与）+ `CaptionWindow.line_since` + `CARD_HIGHLIGHT = 700ms` 亮度 +60 回落；测试 `a_line_revision_ignores_the_clock_and_tracks_the_text` |
| 8 | 重大事件提醒 | **完成** | `police_alert` 独立窗口，纯文字、事发后 3～6 s（门限 `age < 6`）单独显示，同一句重复不重弹，不遮挡/不清空主卡 |
| 9 | 离线对照 + Windows 验证 | **完成** | 离线：376 个 lib 测试全绿，含配方词表白名单交叉校验（`every_ported_recipe_is_inside_the_supported_vocabulary`、`every_branch_points_at_a_real_recipe`）与 scope 表哈希校验；Windows：CI 编译 + 全量测试 + 电台安装冒烟（见 §四） |
| 10 | `docs/upstream-port.md` + 交付清单 | **完成** | 上游差异表已更新、新增两节移植记录；本文件即交付清单 |

## 二、①的剩余差异（明确不移植的项与理由）

| 项 | 现状 | 说明 |
|---|---|---|
| `normalize_player_effects` | 部分 | 目视补条目已在本项目实现；`sanitize_player_effects` 的逐条边界未逐句对照 |
| `normalize_reviewed_effects` | 部分 | inline + 配方两条路都在；`police_semantics.py` 中 `VERIFIED` 白名单之外的降级分支未逐条核对 |
| `STANDALONE_NATIVE_BRANCHES` | 未移植 | 上游把某些整段独立成句、不绑 UI 的分支单列；本项目作曲器不需要该层 |
| 配方覆盖 | 196 / 488 | 其余 292 条是上游被否或重复分支，按上游口径同样不生效 |
| 旧 `ui_annotation` 组合 | 部分 | `schema_version < 2` 走配方回退已覆盖；`schema_version` 缺失且 `issues` 非空的组合未覆盖 |

## 三、⑦ 尚未做的两项（需求 §8 里属于「过渡」而非「检测」）

- 高度变化 150～220 ms 过渡：当前版面是即时重排。
- 删除事实的淡出：当前行直接消失。

两项都只影响观感平滑度，不影响「只有真正变化的片段才动」的核心行为。

## 四、验证证据

- 本机：`cargo test --lib` **376 passed / 0 failed**。
- Windows CI（`build-windows.yml`，compile_only=false）：编译 + 376 lib + 10 bin 测试 + `Verify settings round-trip` + `Verify radio resource installation` + 打包全绿，日志 **0 warning**。
- 配方资产与上游一致性：`python3 tools/export_scope_recipes.py --check` 无差异（资产由上游 `police_scope_recipes.py` 直接导出，含 `sha256` 校验钩子）。

## 五、改动文件清单

- 新增：`assets/police_scope_recipes.json`、`tools/export_scope_recipes.py`、`src/police_status/scope.rs`、`docs/police-hud-requirements.md`、`docs/police-optimization-delivery.md`
- 修改：`src/police_status.rs`（`CardLine::revision`、生命周期/共同事实）、`src/police_status/metadata.rs`（配方回退）、`src/police_status/composer.rs`、`src/plugin/overlay.rs`（纯文字卡、片段高亮、事件提醒门限）、`docs/upstream-port.md`
- 未动：配置编号与默认值、`hearclear.json` 格式、既有测试基线
