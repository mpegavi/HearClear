# HearClear 设置界面（Tauri）

用 **Tauri 2 + 无框架 TypeScript（Vite）** 重写设置程序（目标：替换旧的 Win32 `hearclear-setup`）。
视觉与结构参考 `reference/vodka`（GPL-3.0）的设置界面：顶部 tab、左信息右控件的设置行、卡片分组、自制开关 / 分段控件 / 下拉 / 输入框。

- 前端：`src/`（TypeScript，无 React/Vue）
- 后端：`src-tauri/`（Rust），复用主 crate 的 `hearclear::Settings` 读写与校验
- 界面字体：随包的 Source Han Sans SC / Roboto Condensed（`../HearClear-fonts/`，OFL 1.1）

## 在 macOS 上运行

需要 Node ≥ 20、npm、Rust ≥ 1.95。

```bash
cd project/launcher
npm install          # 只第一次

# 方式 A：开发模式（前端热更新 + 自动 cargo run）
npm run tauri dev

# 方式 B：先构建前端，再编译带内嵌资源的二进制
npm run build
cargo build --manifest-path src-tauri/Cargo.toml --features custom-protocol
./src-tauri/target/debug/hearclear-launcher
```

### 配置文件在哪

| 场景 | 目录 |
| --- | --- |
| 开发模式（`npm run tauri dev` / debug 构建） | `project/launcher/.dev-data/hearclear.json` |
| 正式构建 | 可执行文件所在目录（与 `HearClear-Setup.exe` 相同） |
| 手动指定 | 环境变量 `HEARCLEAR_DIR=/path/to/dir` |

没有 `hearclear.json` 时使用 `Settings::default()`；点「保存设置」后由 Rust 侧 `Settings::save` 校验并原子写入。
> 开发模式下故意不读游戏目录里的真实配置，避免误改。

## 当前完成度

| 页面 | 状态 |
| --- | --- |
| 通用 | ✅ 真实读写（字幕默认显示、显示方式、数据库语言、资源目录、布局开关与文件、全局快捷键） |
| 频道状态 | ✅ 真实读写（频道表：默认显示 + 切换快捷键；其它显示选项：歌词动态效果、单声道过滤、NPC 模式与实验开关） |
| 字体与同步 | ✅ 真实读写（5 个区域的字体 / 字间距 / 显示语言 / 同步偏移，歌词模式、字幕历史、音乐符号）；字体下拉来自系统字体 + 随包字体 |
| 配色与字号 | ✅ 真实读写（5 个区域的段名 / 正文颜色、不透明度、字号，小字与标题字号，自动缩字）；默认色与默认字号由 hearclear 库算出 |
| 警频与警情 | ✅ 真实读写（警频模式、外观、显示条数、保留条数、卡片宽度，含灰显联动） |
| 位置预览 | ✅ 按上游布局编辑器的显示方式：画布上方是模块选择条（电台字幕 / 音乐歌词 / NPC 对白 / 警频播报 / 警情卡）与歌词模式提示，画布内是当前样式的样例字幕（字号、字距、颜色、不透明度、字体、显示语言取自设置）；默认夜城背景，可点「背景图」换本地截图；拖动移动、拖右/下/右下角改大小、空格切选区、方向键微调、读数浮层、重置、全屏。Windows 上 `preview_frame` 用专用线程里的 `PreviewPainter` 渲染真实 HUD（含「可显示 N 行」），帧到达后替换 HTML 样例 |
| 资源下载 | ✅ 检查 + 下载 + 安装：`check_updates` 拉上游发布页目录与语言包索引；`install_selected` 按勾选的频道逐项执行（curl 下载 → sha256/大小校验 → 解包 → `Radio::validate_installed` → 原子发布到资源目录；字幕语言包按 `audio_revision` 匹配后写入 `languages/<locale>/`），带进度事件与取消。合并成一张四行两列的表（识别库 / 字幕）；警频增量补丁只作说明文字。联调入口：`./target/debug/hearclear-launcher --install radio` / `--install-subtitles` |
| 关于 | ✅ 版本 / 内置语音库版本 / 平台、功能说明、使用要点、更新与反馈、许可与致谢；「检查新版本」读公开更新源 `version.json` → 校验大小与 sha256 → 展开 → 写替换脚本（Windows 上存盘后启动脚本并退出，非 Windows 提示手动下载） |

界面能力：页面切换与斜切指示块、搜索过滤、只看已修改、行级恢复默认（↺）、本页恢复默认、
未保存修改计数、保存 / 放弃修改、同步状态提示、自绘标题栏与窗口控制。

## 操作说明

- 改了任何一项后，行旁会出现橙色小圆点，「保存设置」亮起，右侧显示修改计数；点「只看已修改」可以只看改过的行。
- 「放弃修改」回到上次保存的状态。
- 输入框里的灰字是**默认值**：留空表示跟随默认（对应 Rust 侧的 `None`）。
- 颜色：点色块取色，或直接填六位十六进制；清空 = 用默认色。
- 快捷键：点键帽进入录制，直接按组合键（Ctrl／Shift／Alt + 字母／数字／F1–F24）；Backspace 清除，Esc 取消；点 × 也可清除。重复的快捷键会在行内提示，保存时 Rust 侧也会拒绝。
- 搜索：`/` 或 `Ctrl/⌘+K` 聚焦搜索框，匹配文字会高亮（`<mark>`），`Esc` 清空。
- 位置预览：点画布里的框或上方模块按钮选中（空格循环切换）；拖动移动，选中后拖右边 / 下边 / 右下角改大小（有 `hud-layout.json` 时为等比缩放 + 字幕换行宽度），方向键微调（Shift 每次 10 像素）。页面不滚动、画布固定 16:9 等比缩放；「全屏」切到整屏预览（Esc 退出）。
- 标签页右上角的小圆点表示该页有相对默认值的修改；行标题旁的「需重启游戏」表示该项要重启游戏才生效。
- 动态状态卡外观下，「显示条数」「多条最多保留」「卡片宽度」会灰显并保留旧值，不写回配置。

## 数据通道

```
前端 ── invoke('bootstrap') ──▶ Rust：读 hearclear.json（或默认值），返回
                             { settings, defaults, version, directory, platform,
                               fonts, inks, panelDefaults, loadError }
前端 ── invoke('save_settings', { settings }) ──▶ Rust：serde 反序列化成 Settings
                             → Settings::save()（validate + 原子写）→ 返回规范化后的配置
```

前端按 `hearclear.json` 的字段路径（如 `subtitle_styles.blocks.dialogue.letter_spacing`）读写整份 JSON；
所有校验与落盘都在 Rust 侧，界面不碰文件。

`bootstrap` 里除配置以外的数据都是真的、由 hearclear 库算出来的：

| 字段 | 来源 |
| --- | --- |
| `fonts` | `font-kit` 枚举系统字体 + 数据目录（及上级）下的 `HearClear-fonts/`；顺序与旧程序一致（自动、默认字体、随包字体、常用字体…） |
| `inks` | `Module::default_inks_for(false/true)`：原版外观与动态状态卡外观各一套默认色（BGR → `#RRGGBB`） |
| `panelDefaults` | `HudPanel::place(module, [1920,1080], &Settings::default(), None)` 的字号，用作字号输入框的灰色占位 |
| `channel_hotkeys` | `Settings::channel_hotkeys()` 展开的内置默认值 |
| `resource_status`（命令） | `database_version::installed_details(resource_root, channel)`：每个频道识别库的安装状态 / version / revision |
| `preview_layout`（命令） | `HudPanel::place(module, [1920,1080], settings, layout)`：五个区域的归一化矩形、像素值、读数基准（`readoutY` / `topAligned`）与布局文件锚点（`file` / `scalePct` / `wrapPct`），位置预览与读数共用 |

后端单元测试（`cargo test --manifest-path src-tauri/Cargo.toml`）覆盖：默认值与派生数据、
保存后再读回的往返、非法值拒写、字体候选含随包字体且无重复、资源状态读取、预览几何
（归一化矩形 + position/size 生效）。

## 目录结构

```
launcher/
├── index.html
├── package.json / vite.config.ts / tsconfig.json
├── src/
│   ├── main.ts        启动、保存 / 放弃修改、窗口控制
│   ├── state.ts       界面状态、脏标记、已修改判定
│   ├── api.ts         Tauri invoke 封装
│   ├── paths.ts       点分路径读写
│   ├── controls.ts    设置项元数据（各页字段、选项、范围、联动、使用说明）
│   ├── render.ts      外壳、设置行、控件、字体表、配色表、占位页
│   └── style.css      token + 控件 + 布局样式（参考 vodka）
└── src-tauri/
    ├── tauri.conf.json / capabilities/default.json
    ├── build.rs       带上主 crate 的版本号
    ├── src/main.rs    bootstrap / save_settings 两个命令
    └── examples/dump_bootstrap.rs   打印默认配置（无头浏览器截图用）
```

## 命令行（兼容旧设置程序）

```
hearclear-launcher --download-radio <mods 目录>          # 下载并安装电台库（CI 用）
hearclear-launcher --install radio|music|npc|police      # 用默认配置装一个识别库
hearclear-launcher --install-subtitles                   # 装当前语言的字幕包
hearclear-launcher --install-radio <zip> <mods 目录>     # 本地内置电台包校验安装
hearclear-launcher --apply-upgrade <包> <mods 目录> [--version x.y.z]
```

## 替换旧设置程序的状态

已接入：全部设置页、资源下载/安装、位置预览（含 Windows 真实帧）、程序自身更新、
资源目录/布局文件的原生选择对话框、频道页「资源 / 游戏内状态」轮询（650ms）、
旧版 `--download-radio` / `--install-radio` / `--apply-upgrade` 命令行。

打包与 CI：`tauri.conf.json` 配了图标（`icons/icon.ico` 等）；`.github/workflows/build-windows.yml`
现在会构建前端、构建 launcher（`--features custom-protocol`）、跑 launcher 测试、用
`--download-radio` 验证安装，并把 `hearclear-launcher.exe` 复制成 `HearClear-Setup.exe` 打进发布包。
launcher 的 `Cargo.toml` 版本号需与主 crate 的 `Cargo.toml` 保持一致（界面显示的版本来自主 crate）。

还差：在 Windows 上实际编译/跑一遍（Windows 专用代码 `preview.rs` 透明底、`dialogs.rs`、
`launch_app_update` 无法在 macOS 上编译验证），通过后再从发布与仓库里移除旧 `hearclear-setup`。

## 来源与许可

- 本程序：GPL-3.0-only（与主 crate 一致）
- 样式参考：VODKA `reference/vodka`（GPL-3.0）
- 字体：Source Han Sans SC、Roboto Condensed（SIL Open Font License 1.1，见 `../HearClear-fonts/OFL-*.txt`）
