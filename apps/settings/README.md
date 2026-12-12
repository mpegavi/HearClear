# HearClear 设置界面（Dioxus）

这是「真实的」设置界面：它不模拟、不占位，打开的就是 `hearclear.json`，改完写回去的也是同一份文件。

## 为什么它能算「真实」

| 界面上的东西 | 真实来源 |
| --- | --- |
| 字段与取值范围 | `hearclear::Settings`（`project/src/settings.rs`），和 HUD 读的是同一个结构体 |
| 保存前的校验 | `Settings::validate()`，和服务端/安装器同一份规则（字号 6–1000、条数 2–12、翻页 10–90 秒……） |
| 读写文件 | `Settings::read` / `Settings::save`，路径默认取 exe 同级的 `hearclear.json`，可用 `HEARCLEAR_CONFIG` 指定 |
| 位置预览的坐标 | 直接落到 `subtitle_styles.blocks.<区域>.position / size`，存的是画面比例（0–1），界面按 1920×1080 换算成像素来画 |
| 版本号 | `hearclear::VERSION`（`env!("CARGO_PKG_VERSION")`），也就是 `Cargo.toml` 里那一个 |
| 检查更新 | 真去拉 `hearclear-updates/main/version.json`，用 `release_feed::parse_manifest` 解析 |
| 已装字幕库列表 | 真去读 `<资源目录>/.hearclear-libraries/*/resources.json` |

界面里没有一个是假开关：每一项都能在 `settings.rs` 里找到对应字段，找不到的字段就不出现在界面上。

## 版式照抄 VODKA

界面不是「像」VODKA，是把它的 shell 规则搬过来了（`skuza-oss/vodka` 的 `launcher/src/shell.css`，
我们抄成 `src/ui.css`，颜色只从 `design/tokens.css` 派生）：

| VODKA 的规则 | 在这里的样子 |
| --- | --- |
| 深色框包一块稍亮的页 | `--frame`（标题栏/侧栏/底栏）＋ `--page`（内容区） |
| 分区不画框，靠发丝线 | `.card` 无底色无边框，`.card-head` 下一条 `--line`，行间也是 `1px --line` |
| 大号页标题 | `.pane-head h1` 30px / 800 / `letter-spacing:-.015em` |
| 「标签在上、控件在右」的设置行 | `.field` = `minmax(min(35%,230px),1fr) auto`，控件列 232px |
| 控件填充、无描边、一个圆角 | `.input`/`.select` 36px 高、`--well` 底、`border:1px transparent`，聚焦才亮 accent 边框 |
| 主操作在底栏最右 | 底栏 `保存`（accent）＋ `取消`（填充灰） |
| 只有 wordmark 是斜体 | 我们不斜，标题一律等宽/窄体正立 |

字体随包：`HCRoboto`（Roboto Condensed 500/700，Latin 数字与英文）＋ 系统中文（雅黑/PingFang）。
数字全部 `font-variant-numeric: tabular-nums`，改字号时列不会跳。

## 发版里叫什么

Windows 包（`HearClear-vX.Y.Z-windows-x64.zip`）里它叫 **`HearClear-Settings.exe`**，和
`HearClear.dll` 放在同一目录（exe 旁边的 `hearclear.json` 就是它读的那份）。

它也是唯一的设置/安装程序：`HearClear-Setup.exe` 已在合并中删除，装库、应用增量包这些
命令行活都搬进了这里：

```text
HearClear-Settings.exe                                        打开界面
HearClear-Settings.exe --install-radio <zip> <mods 目录>       装本地电台库
HearClear-Settings.exe --download-radio <mods 目录>            下载并安装上游电台库
HearClear-Settings.exe --apply-upgrade <包> <mods 目录>        应用警频增量包
```
`hearclear-setup` 的更新包白名单里也加了它，所以「检查新版本」会连它一起换掉。

## 跑起来

```sh
cd project/apps/settings
cargo run
```

首次编译会拉 dioxus（约 400 个 crate），后面就快了。窗口 1280×800，固定尺寸。

Windows 上同理（`cargo run --release`），跑的是系统 WebView2 —— 和 VODKA 的启动器同一条技术路线。Win10/11 自带 WebView2，不用额外装。

跑之前想换一份配置：`HEARCLEAR_CONFIG=/path/to/hearclear.json cargo run`。

## 验证

```sh
cargo test     # 4 个
```

- `the_window_edits_the_same_file_the_hud_reads`：走真实的 `Settings::save` → `Settings::read` 往返，顺手确认越界的位置会被 `validate` 拒掉；
- `a_version_compares_the_way_a_user_expects`：`2.2.9 < 2.2.23`，不是字符串比较；
- `a_colour_survives_the_round_trip_through_the_picker`：`#f97316` 存成 `[249, 115, 22]` 再读回来不变；
- `every_area_has_a_default_rect_inside_the_stage`：五个区域的默认矩形都在 1920×1080 之内。

## 各页对应关系

| 页面 | 写进配置的字段 |
| --- | --- |
| 通用 | `resource_dir`、`language`、`display`、`show_subtitles`、`bottom_margin`、`use_custom_layout`、两个热键 |
| 频道状态 | `channels.*`、`channel_hotkeys`、`police_display`、`steady_lyrics`、`media_stereo_filter`、`npc_mode` |
| 位置预览 | `blocks.<区域>.position` / `.size` |
| 字体与同步 | `blocks.<区域>.font_family` / `.letter_spacing`、`<通道>.offset_ms`、`lyrics_mode` |
| 配色与字号 | `blocks.<区域>.paint.*`、`.text_size`、`.secondary_text_size`、`.heading_text_size`、`.fit_text` |
| 警频与警情 | `police_display`、`police_feed`、`police_recent_lines`、`police_idle_seconds`、`police_card_scale` |
| 资源下载 | 读上游目录、装四库、应用增量包（与安装器同一套 `hearclear::install`） |
| 关于 | 只读 + 检查更新 + 下载更新包并自替换 |

## 功能是完整的

装资源、应用增量包、检查并安装新版本，这三件事和 `hearclear-setup.exe` 用的是同一份代码：

| 事 | 落在哪 |
| --- | --- |
| 读上游目录 | `hearclear::release_catalog::check_catalog`（走发布页，不吃 API 配额） |
| 下载 / 校验 / 解包 / 重建索引 | `hearclear::install::fetch` |
| 应用增量更新包 | `hearclear::install::fetch_upgrade`（校验底库版本，装完写 `.applied`） |
| 检查新版本 / 下载更新包 | `hearclear::app_update::{check, check_and_prepare}` |
| 替换自己 | `resources::update_script` 生成的 `apply-hearclear-update.cmd`，退出本进程后执行 |

界面侧只有一个信箱（`src/jobs.rs`）：工作线程往里写字，页面每 250 ms 取一次，所以下载 2 GB 的时候窗口不会卡。

## 还没做的

- **字体下拉**目前是文本框（填字体名），没做系统字体枚举 —— 枚举要 `EnumFontFamiliesExW`，是 Windows-only 的一段代码，等界面确定要用了再补。
- **热键录入**是文本框（`Ctrl+Shift+F10` 这种写法），没做「按下即记录」的键盘捕获。
- 拖动只移动位置，不支持拖右下角改尺寸（尺寸可以在配色页/配置里填）。
- 非 Windows 平台上「资源下载 / 更新」只做展示，点了会明说只有 Windows 版能装。

## 目录

```
apps/settings/
  Cargo.toml        # 独立 crate，不并入 hearclear 构建
  src/main.rs       # 状态 + 八个页面 + 四个通用控件
  src/jobs.rs       # 后台线程到界面的信箱
  src/ui.css        # 在 design/hearclear-settings 的 tokens.css/app.css 之上补运行时类
```

样式在设计目录 `design/hearclear-settings/{tokens.css,app.css}` 里改，然后用
`scripts/sync-settings-css.sh` 同步进本 crate（`src/design/`）——CI 只结代码，够不到仓库外面的设计目录，
所以 crate 里必须有实体文件。改样式之后跑一次这个脚本，再构建。
