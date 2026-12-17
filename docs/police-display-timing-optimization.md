# 警情卡与警频：对照上游 v2.2.5.9 的显示与时序优化

日期：2026-12-17
范围：显示模型、时间调度、警力排序、可追溯性
对照对象：上游 `Veyra-LocalizationPlus` v2.2.5.9（2026-12-16，main `297171f6`）

## 0. 一句话结论

上游 v2.2.5.9 的**识别与语义**改动已在 v2.36.5–v2.36.7 全部移植；剩下的是它的
**视觉改版**（徽标、线索图标、嫌疑人双栏、字重、展开动效）。我们的需求文档
（`docs/police-card-v4-requirements.md` §9.1、`docs/police-card-v3-requirements.md`）
明确禁止图标/徽章/外边框，所以这一层不照搬。本轮只吸收其中**与时序、排版、
可追溯性有关且不冲突**的部分，并把「某条事实为什么没上卡」变成可查的追踪事件。

## 1. 上游的显示与时序要点，以及我们的现状

| 上游做法（v2.2.5.9 / `PoliceChannelOverlay.qml`） | 我们的现状 | 结论 |
|---|---|---|
| 时间列按当前字体的「999分钟前」**固定预留**宽度，秒跳动不撑宽 | `plugin/overlay.rs` 按常量预留 `age_size * 5` em；本轮把这个常量提成契约 `lifecycle::AGE_COLUMN_EM` 并加测试锁定 | 已对齐（常量换成有测试的契约） |
| 事实更新动效**按事实**做（150ms 上浮淡入、高亮 900ms 消退），时间跳动不重播，快照重建不闪 | `render_policy.rs` 把内容/可见/时间桶/布局四类变化分开；片段级高亮与幽灵行按 span 指纹走 | 已对齐 |
| 支援标识**按单位保留实例**，阶段变化原位更新，退场期间新报告取消退场 | 支援事实按 `unit` 归并（同一单位的新阶段替换旧阶段），片段指纹变化才重播动效 | 已对齐 |
| 警频字幕最多 3 条独立实例、满位**立即替换最旧**、每条独立计时 | `police_feed.rs` 队列按上限挤掉最旧；每条独立 `arrived_at` 与分页计时 | 已对齐 |
| 切句分「跨身份 / 同身份」两档动效，退场时锁住旧句排版 | 目前是整行 260ms 高度滑动 | 纯视觉，属 Windows 渲染端，未改 |
| 面板展开「点→竖线→横向」360ms、收起 300ms，退场期间保留最后一帧 | 卡/字幕退出为渐隐 + 保留上一帧快照 | 纯视觉，未改 |
| 支援默认至少显示 20 秒；同 `assetId` 的已确认字幕仍在显示时延长到字幕结束后约 5 秒 | 支援按生命周期规则自然老化（请求类 30 秒收起、在途 180 秒、到场 300 秒），比上游保底更久 | 不需要照搬 |
| 情报变旧只降亮度，不因静默删卡；撤回作为搜索状态显示 | 事实按规则老化到 stale/historical/hidden 逐档降权 | 我们的粒度更细 |
| 计时文案统一「刚刚 / N秒前 / N分钟前」，一小时封顶 | `lifecycle::format_age`：刚刚 → 5/10/20 秒档 → 整分钟 → 整小时 | 已对齐 |
| 状态徽标、线索图标、嫌疑人双栏、载具漆色、600/500 字重 | 纯文字卡面（无图标/徽章/外边框），语义色见 §9.2 | 按需求不采纳 |
| `policeDisplayMode`（简洁播报 / 详细信息） | `settings::PoliceDisplay`（`CardOnly`/`RadioOnly`/两者） | 已有等价项 |
| 警频位置/字号/底板透明度独立可调 | 设置项已有（位置、字号、透明度、保留条数） | 已有 |

## 2. 本轮改动

### 2.1 L17 `card.projection`：逐条事实的投影结论（新增）

- `src/police_status/display_model.rs`：新增 `Projection`（`fact_id`/`kind`/`decision`/
  `reason`/`freshness`/`observed_at`/`text`）。
- `src/police_status.rs::Intelligence::projection_report()`：按事实逐条给出结论——
  `projected`（上了卡）、`heading`（只驱动标题，如追捕/目视/搜寻阶段）、
  `filtered` + 原因（`expired` 生命周期到期、`no_payload` 没有可渲染内容、
  `empty_text` 文字为空、`not_rendered` 被块级归并或高度裁剪折进「还有 N 条」、
  `unknown_kind` 没有显示类别）。
- `trace_card_projection()`：只在追踪开启时计算，按 `card.projection:<轮次>:<事实>` 去重，
  结论变了才再写一行。
- 文档：`docs/trace-schema-v1.md` §4 增加 L17 行，§5 移除 L17 的「尚未接入」。

用途：`card.model`（L16）回答「卡上现在有哪些行」，L17 回答「某条事实为什么没上卡」。
实机再出现「只剩标题」时，日志里能直接看出每条事实的去向，不用再靠猜。

### 2.2 时间列宽度契约

- `src/police_status/lifecycle.rs`：新增 `AGE_COLUMN_EM`（5.0 em）与 `age_text_em()`
  （全角 1.0、数字/拉丁 0.55、空格 0.3 的宽度估算）。
- 新增测试 `every_bucket_text_fits_the_reserved_time_column`：遍历 4 小时的桶文字，
  断言最宽的一种（「1分20秒前」，约 4.65 em）不超过预留常量。
- `src/plugin/overlay.rs`：预留宽度改为读这个常量（原来是写死的 `age_size * 5`），
  数值不变，但从此有测试兜着：`format_age` 以后若变出更长的文字，测试会先失败。

### 2.3 警力阶段排序对齐上游尾部

- `src/police_status/composer.rs::support_priority()`：在「已到场 → 在途 → 请求」
  之后，把上游分开的尾部也分开：
  仅通报(3) → 不可用/加油(4) → 撤离/返航(5) → 已撤离(6)。
  此前这些阶段与「仅通报」同档，排序靠时间兜底，可能出现「已撤离」排在「加油中」前面。
- 新增测试 `the_support_order_follows_the_upstream_stage_ranking`。

## 3. 明确不采纳的上游设计

- **状态徽标 / 线索图标 / 嫌疑人双栏 / 载具漆色 / 字重**：与
  `docs/police-card-v4-requirements.md` §9.1「不使用图标、星形、徽章、Chip、外边框……纯文字，
  少量语义颜色」直接冲突。要改等于改设计，需先改需求文档。
- **支援 20 秒保底 + 字幕尾 5 秒续期**：我们的生命周期规则给出的窗口更长
  （请求类 30 秒、在途 180 秒、到场 300 秒），不照搬不会更差。
- **切句两档动效 / 展开阶段 / 退场保留滚动位置**：纯视觉，且只在 Windows 渲染端
  （`plugin/overlay.rs`），本轮未改；要做时单独排期并由 Windows CI 验证。

## 4. 可继续做的（待定）

1. **空标题卡兜底**：目前若所有事实都不可渲染，卡面可能只剩一个中性的「警情动态」。
   有了 L17 之后可以从日志确认这种情况是否真的发生，再决定是否在模型侧抑制。
2. **警频切句分层动效**（跨身份 / 同身份两档，退场锁旧排版）——Windows 渲染端。
3. **面板展开/收起阶段动效**——Windows 渲染端。

## 5. 验证

- `cargo test --locked --all-targets -- --test-threads=1`：904 passed（新增 4 项：
  2 项投影结论、1 项时间列契约、1 项警力排序）。
- `cargo fmt --check`：clean。
- `cargo check --locked --all-targets`：clean。
- `src/plugin/overlay.rs` 属于 `cfg(windows)` 模块，**本机（macOS）编译不到**；
  本轮对它只有一处常量替换，Windows 侧仍需 CI/实机复核。
