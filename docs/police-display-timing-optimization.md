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
| 切句分「跨身份 / 同身份」两档动效，退场时锁住旧句排版 | 第二轮已实现（见 §2.5）：退场 60ms 锁旧整屏，跨身份标签 5px 上浮 + 正文 6px / 同身份只正文 4px 滑入 |
| 面板展开「点→竖线→横向」360ms、收起 300ms，退场期间保留最后一帧 | 第二轮已实现警频面板（见 §2.6）：纯几何在 `hud_motion` 有单测，像素裁切在 Windows 渲染端 |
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

### 2.4 空标题卡兜底

- `src/police_status/composer.rs`：`Heading` 新增 `neutral` 标记，只有兜底标题
  「警情动态」为真；追捕/目视/警戒/报告等状态标题与终态「已结束」卡都是 false。
- `src/police_status.rs::Intelligence::display_card()`：标题是中性兜底且正文块为空时
  返回 `None`，不再显示一张只有「警情动态」四个字的空卡。只要正文还有任何一行
  （例如只有警力行），卡照常显示。
- 测试：`a_neutral_heading_without_rows_does_not_show_a_card`（只有车辆范围目视、
  既不进标题也不进正文 → 不出卡）与 `a_neutral_heading_with_rows_still_shows`
  （同样中性标题 + 警力行 → 正常出卡）。

### 2.5 警频切句分层动效（Windows 渲染端，`plugin/overlay.rs`）

- 身份 = 说话人（`police_label` 归一后的标签，调度中心 / 地面警员 / 空中单位…）。
- **跨身份**：旧句整屏退场 60ms（旧标签+正文透明度 255→0），60ms 到点原子换成新句，
  新句进入 140ms：标签从下方 5px 浮入、正文从左侧 6px 滑入并淡入，共 200ms。
- **同身份**：标签留在原地满亮不动，只有正文退场 60ms，再从左侧 4px 滑入 120ms，
  共 180ms。
- 退场阶段整屏锁住上一帧的行列表（`last_shown`），旧句排版与容器高度都不会先跳。
- 快速连播：退场途中又来新句时只把待提交的 `incoming` 换成最新的，中间句不上屏，
  退场时间轴不重来；已经进入新句后再来新句，则把屏上这句当成旧句重新退场。
- 清空 / 面板消失 / 切换为非最近模式 / 关闭动效（`reducedMotion`）立即取消待提交
  的切句，直接到终态。
- 去掉原来的「最新行从 0 高度长出来」整行高度滑动，改由上述分层过渡承担。

### 2.6 警频面板展开/收起阶段动效（Windows 渲染端 + 可测几何）

- 纯几何抽到跨平台模块 `src/hud_motion.rs`（有单测）：
  - 展开 360ms：点 50ms（`EDGE_PX` 见方，贴屏幕侧边、垂直居中）→ 竖线 80ms
    （高度展开到满）→ 横向面板 230ms（宽度展开到满）。
  - 收起 300ms 反向：横向收拢 230ms → 竖线收回 50ms → 点 20ms → 隐藏。
  - `reveal_rect` 把比例换成 Surface 坐标裁切矩形：贴面板所在半屏的一侧边缘，
    垂直居中；`anchor_right` 由渲染循环按面板中心相对视口中心判断。
- `src/plugin/alpha.rs::Surface::clip_to`：提交前把画布裁到矩形内（预乘 BGRA 清零）。
- `src/plugin/overlay.rs::CaptionWindow`：`panel_motion`（展开/收起状态）、
  `panel_collapse`（收起期间保留的最后一帧行列表与面板）、`reveal`（这一帧的裁切）。
  收起期间继续用最后一帧内容和原面板尺寸重画，只裁越来越小的可见区域，收完才隐藏
  并清空。展开/收起都是原位裁切，不从屏幕外滑入。
- 只用于警频面板（`Module::PoliceRadio` 的最近模式）；警情卡保持原有的整卡淡入、
  高度过渡与退出淡隐（`docs/police-card-v4-requirements.md` §8/§9.5），不叠加第二套
  展开/收起，避免两套时序互相打架。
- 关闭动效（`reducedMotion`）时展开/收起一律直接到终态。
- `Window::run` 的渲染循环按面板中心相对视口中心传入 `anchor_right`。

## 3. 明确不采纳的上游设计

- **状态徽标 / 线索图标 / 嫌疑人双栏 / 载具漆色 / 字重**：与
  `docs/police-card-v4-requirements.md` §9.1「不使用图标、星形、徽章、Chip、外边框……纯文字，
  少量语义颜色」直接冲突。要改等于改设计，需先改需求文档。
- **支援 20 秒保底 + 字幕尾 5 秒续期**：我们的生命周期规则给出的窗口更长
  （请求类 30 秒、在途 180 秒、到场 300 秒），不照搬不会更差。
- **退场保留滚动位置**：只保留最后一帧，不保留滚动位置；警频行数上限只有 12，
  滚动位置没有意义，不做额外状态。

## 4. 可继续做的

1. 实机复核窗口层的切句与展开/收起观感（Windows 构建后）。
2. 若后续需求允许，可把面板阶段展开也用于警情卡首帧出现（当前为遵守 §8 整卡淡入未改）。

## 5. 验证

第一轮（`9664a75`）：

- `cargo test --locked --all-targets -- --test-threads=1`：904 passed（新增 4 项：
  2 项投影结论、1 项时间列契约、1 项警力排序）。
- `cargo fmt --check`：clean；`cargo check --locked --all-targets`：clean。

第二轮（空标题卡兜底 + 切句分层 + 面板展开/收起）：

- 新增测试 6 项：`hud_motion` 4 项（三阶段几何、反向收起、单调性、贴边裁切矩形）、
  空标题卡 2 项。
- `cargo test --locked --all-targets -- --test-threads=1`：910 passed（9 suites）。
- `cargo fmt --check`：clean；`cargo check --locked --all-targets`：clean。
- `src/plugin/overlay.rs`、`src/plugin/alpha.rs` 属于 `cfg(windows)`
  模块，**本机（macOS）编译不到**：切句分层与面板展开/收起的渲染端改动、`clip_to`、
  `anchor_right` 传递以及 `overlay.rs` 内测试调用点均未在本机编译验证，**必须等
  Windows CI（`cargo test --lib --bin hearclear-setup --target x86_64-pc-windows-msvc`）
  通过才算确认**。纯几何部分（`hud_motion`）与模型/组合器部分已在本机验证。
