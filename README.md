# HearClear

HearClear 是一个 Windows 字幕插件，为使用 DelusionFix／LARP 模组管理器的 **GTA VI** 提供实时字幕。它在本机监听游戏音频，从已安装的字幕库中匹配当前声音，并把字幕叠加在游戏画面上。

HearClear 覆盖四类内容：

| 频道 | 字幕内容 |
| --- | --- |
| 电台／播客 | 车内电台的主持人、新闻、广告与播客对白 |
| 音乐歌词 | 车载音乐的滚动歌词或单行歌词，当前句高亮 |
| NPC 对白 | 已收录的路人、人物与电话对白 |
| 警频 | 警用频道通话、说话人标签，以及包含搜寻区域、路障与嫌疑人信息的警情卡 |

字幕识别全部在本机完成，不上传音频。首次安装需要联网下载字幕库，之后即可离线使用。

> 公开下载与更新源：[mpegavi/hearclear-updates](https://github.com/mpegavi/hearclear-updates/releases)。源码仓库为私有，用户请从该公开仓库的 Releases 下载安装包。

## 系统要求

- 64 位 Windows 11（内部版本 20348 或更高；HearClear 使用 Windows 进程音频采集，参见 [Microsoft Application Loopback Audio 示例](https://learn.microsoft.com/en-us/samples/microsoft/windows-classic-samples/applicationloopbackaudio-sample/)）。
- GTA VI，已安装并可正常通过 DelusionFix／LARP 启动。
- 游戏显示模式为**窗口化**或**无边框窗口**，字幕才能正确叠加在游戏画面上。
- 磁盘空间：四个资源库全部安装并解压约需 **12 GB**（警频库最大，解压和索引重建需要额外空间）。

## 安装

1. 在 [Releases](https://github.com/mpegavi/hearclear-updates/releases/latest) 页面下载最新的 `HearClear-vX.Y.Z-windows-x64.zip`。
2. 右键解压。解压目录中包含 `HearClear.dll`、`HearClear-Setup.exe`、`HearClear-fonts` 文件夹以及许可说明文件。
3. 退出游戏。把 `HearClear.dll`、`HearClear-Setup.exe` 和 `HearClear-fonts` 文件夹一起复制到 DelusionFix 的 `DF\mods` 目录。字体文件夹保留在 DLL 旁边，不需要单独安装字体。
4. 双击 `HearClear-Setup.exe` 打开设置程序，进入 **「资源下载」** 页。勾选需要的字幕库，点击 **「下载／更新所选」**，等待安装完成。
5. 启动游戏。进入车辆打开电台，有主持人、广告或新闻说话时即可看到字幕。

安装目录结构大致如下，其余文件会在首次运行后按需生成：

```text
DF\mods\
├─ HearClear.dll              插件本体
├─ HearClear-Setup.exe        设置与资源安装程序
├─ HearClear-fonts\           随包提供的字幕字体
├─ GameSub\                   已安装的字幕库与识别索引
├─ HearClear-downloads\       下载包缓存（校验通过后可删除）
├─ hearclear.json             保存的设置
├─ hud-layout.json            可选的自定义字幕布局
└─ hearclear.log              加载与识别日志
```

### 资源库说明

| 资源库 | 下载体积（约） | 说明 |
| --- | ---: | --- |
| 电台／播客 | 35 MB | 电台对白字幕 |
| 音乐歌词 | 48 MB | 歌词库，与电台库相互独立 |
| NPC 对白 | 79 MB | 路人与电话对白 |
| 警频字幕 | 1.87 GB | 警频通话与警情卡；下载后还需解包并重建识别索引，耗时较长，请耐心等待 |

四个库可以任意组合。电台与歌词库提供简体（`zh-Hans`）和繁体（`zh-Hant`）两套字幕；NPC 与警频当前为简体。警频安装完成后，需要退出并重新启动游戏。

字幕库来自 [Veyra LocalizationPlus](https://github.com/liusihang/Veyra-LocalizationPlus/releases/tag/localizationplus-db-2026.12.7)，由设置程序按官方发行版下载，并校验 SHA-256。

## 使用方法

### 快捷键

在游戏窗口处于前台时生效。所有快捷键都可以在设置中修改。

| 快捷键 | 功能 |
| --- | --- |
| `Ctrl + Shift + U` | 打开设置程序 |
| `Ctrl + Shift + Y` | 显示／隐藏全部字幕 |
| `Ctrl + Shift + 1` | 显示／隐藏电台字幕 |
| `Ctrl + Shift + 2` | 显示／隐藏音乐歌词 |
| `Ctrl + Shift + 3` | 显示／隐藏 NPC 对白 |
| `Ctrl + Shift + 4` | 显示／隐藏警频字幕与警情卡 |

### 设置程序

双击 `HearClear-Setup.exe` 打开设置。八个页面：

- **通用**：默认显示字幕、显示语言（译文／原文／双语）、数据库语言、资源目录、HUD 布局、全局快捷键。
- **频道状态**：四个频道的默认开关、快捷键，以及游戏内状态（未安装、待加载、已加载、加载失败、显示中）。
- **字体与同步**：每个区域独立的字体、字间距、显示语言与字幕时间微调（−5000 至 5000 毫秒）。
- **配色与字号**：每个区域的颜色、不透明度与字号。
- **警频与警情**：警频显示模式（仅播报／播报＋警情卡／仅警情卡）、播报条数、警情卡宽度与生命周期覆盖文件（旧「翻页时长」仅作兼容保留，不再影响显示）。
- **位置预览**：拖动或缩放各字幕区域，导出 `hud-layout.json`；也可导入已有布局。
- **资源下载**：下载或更新四个字幕库，显示上游版本与每个库的安装状态；可单独更新当前语言的字幕语言包（不重下识别库），旧音乐库会标注是否含剧情音乐。
- **关于**：版本信息、功能说明与许可；「检查新版本」可下载并安装程序更新。

修改后点击 **「保存设置」**，显示样式与快捷键会在游戏内立即生效。更换数据库语言或资源目录后需要重启游戏。

完整设置项与 JSON 键的对照见 [docs/settings.md](docs/settings.md)。

### 字幕显示行为

- **电台与 NPC 对白**按句子长度决定留屏时间，连续快句会保留最近一句以便阅读。
- **歌词**支持「滚动歌词」与「单行歌词」两种样式；滚动样式中当前句高亮、前后句淡显，间奏时保留歌曲信息。勾选「减少歌词动态效果」可关闭滚动与扫亮。
- **警情卡**不会自动消失，卡片随下一条通报更新；信息按时间老化（例如「最后已知载具」「上次通报：目视追捕」），同一目标的同一细节只保留最新版本。追捕结束或通报撤回时，结束提示保留约 5 秒。
- 只有字幕库收录过的声音会出字幕；未收录的声音不会显示，也不会凭空补全。

## 更新

**自动更新**：打开设置程序（游戏内按 `Ctrl + Shift + U` 或双击 `HearClear-Setup.exe`），进入 **「关于」** 页，点击 **「检查新版本」**。有新版本时会从公开更新源下载安装包，校验长度与 SHA-256 后自动替换。

**手动更新**：

1. 退出游戏。
2. 从 [Releases](https://github.com/mpegavi/hearclear-updates/releases/latest) 下载新版本的 `windows-x64.zip` 并解压。
3. 用解压出的 `HearClear.dll`、`HearClear-Setup.exe` 与 `HearClear-fonts` 替换 `DF\mods` 中的同名文件。
4. 重新启动游戏。已安装的字幕库和 `hearclear.json` 设置会保留。

字幕库本身的更新在设置程序的「资源下载」页完成：点击「检查更新」查看上游版本，勾选后下载，安装成功的项目会自动取消勾选，校验失败时旧库会保留。字幕文字有单独更新时，「字幕语言包」一项会列出可更新数量与体积；它只写入当前识别库的 `languages` 目录，与识别库 `audio_revision` 不匹配时不会提供安装。

## 卸载

1. 退出游戏。
2. 将 `HearClear.dll` 移出 `DF\mods`。
3. 如需释放空间，可删除 `GameSub`（字幕库）与 `HearClear-downloads`（下载缓存）。删除前请确认这些文件夹没有被其他工具共用。

## 故障排查

| 现象 | 处理 |
| --- | --- |
| 按快捷键没有反应 | 确认 `HearClear.dll` 位于游戏实际使用的 `DF\mods` 目录；回到游戏窗口再按一次；仍无效时在设置中更换快捷键。 |
| 频道显示「已安装 · 待加载」 | 在游戏内关闭该频道再重新打开；如果更换过资源目录或数据库语言，需要重启游戏。 |
| 频道显示「已加载」但没有字幕 | 检查该频道开关与「默认显示字幕」；确认游戏为窗口化或无边框窗口模式；先用有主持人说话的电台验证。库里没有收录的声音不会出字幕。 |
| 有电台对白但没有歌词 | 电台与歌词是两个独立的库，请在「频道状态」分别检查两者的加载状态；只有收录的歌曲会显示歌词。 |
| 资源下载失败 | 重新勾选同一个包继续下载，已下载并通过校验的部分会复用；检查磁盘剩余空间，警频包需要额外解压空间。 |
| 「检查新版本」失败 | 确认网络能访问公开更新源（`raw.githubusercontent.com` 或镜像地址）；稍后重试，或按「更新」一节的步骤手动下载替换。 |
| 加载失败或行为异常 | 用记事本打开 `DF\mods\hearclear.log`。`WASAPI process loopback ready` 表示音频采集已启动，`resource ready` 表示数据库已打开。反馈问题时请附上日志最后约 20 行，并说明涉及的频道。 |

## 从旧版（gamesub.dll）迁移

1. 退出游戏，把旧的 `gamesub.dll` 移出 `DF\mods`，避免两套字幕同时加载。
2. 放入 HearClear 的 `HearClear.dll`、`HearClear-Setup.exe` 与 `HearClear-fonts`。
3. 已安装的 `GameSub` 文件夹可以继续使用的；如需沿用旧设置，把 `gamesub.json` 复制一份并命名为 `hearclear.json`。

## 构建（开发者）

```bash
cargo build --release
```

产物为 `target/release/hearclear.dll`（CDN 注入式 DLL）与 `hearclear-setup.exe`（设置程序）。测试：

```bash
cargo test --locked
```

代码采用 Rust 2021，最低支持 Rust 1.88。Windows 专用代码（音频采集、覆盖层、插件入口）只在 Windows 上编译。

## 许可与鸣谢

- HearClear 源码采用 [GPL-3.0](LICENSE)。
- 字幕与识别资源来自 [Veyra LocalizationPlus](https://github.com/liusihang/Veyra-LocalizationPlus)，由设置程序按需下载，详见 [THIRD_PARTY.md](THIRD_PARTY.md)。
- 滚动歌词与字幕显示交互参考了 [GtaSub](https://github.com/k1447266100-alt/GtaSub)。
- 上游匹配算法为 GPL Python 规则的移植；闭源原生组件不移植、不复制。

## 问题反馈

请通过 [GitHub Issues](https://github.com/mpegavi/HearClear/issues) 反馈问题，附上：HearClear 版本（设置「关于」页）、Windows 版本、涉及的频道，以及 `hearclear.log` 的最后约 20 行。
