<div align="center">

<img src="docs/images/icon.png" width="112" alt="HearClear icon">

# HearClear

**Radio, songs, street talk and police radio — captioned live, recognised on your own machine.**

**电台、歌声、路人说话、警频通话——本机识别，实时上屏。**

GTA6 / GTA VI real-time subtitle mod with Chinese, Traditional Chinese, Korean and Russian support. Subtitles for everything the game plays, plus a police status card that keeps itself up to date.
GTA6（GTA VI）实时字幕 Mod：支持简体中文、繁體中文、한국어、Русский 字幕；游戏里放什么就显示什么，另外还有一张自己会维护的警情卡。

[English](#english) · [简体中文](#简体中文)

[Download HearClear](https://github.com/mpegavi/hearclear-mods/releases/latest) · [Subtitle & recognition packs](https://github.com/mpegavi/hearclear-mods/releases) · [Report an issue](https://github.com/mpegavi/HearClear/issues)

[![stars](https://img.shields.io/github/stars/mpegavi/HearClear?style=flat&label=stars&color=ffd166)](https://github.com/mpegavi/HearClear)
[![license](https://img.shields.io/github/license/mpegavi/HearClear?style=flat&label=license&color=orange)](LICENSE)
[![release](https://img.shields.io/github/v/release/mpegavi/hearclear-mods?style=flat&label=release&color=0078D4)](https://github.com/mpegavi/hearclear-mods/releases/latest)
[![platform](https://img.shields.io/badge/platform-Windows%20x64-0078D4?logo=windows&logoColor=white)](https://github.com/mpegavi/HearClear)
[![language](https://img.shields.io/badge/language-Rust-dea584?logo=rust&logoColor=white)](https://github.com/mpegavi/HearClear)

</div>

---

**In one sentence:** HearClear is a subtitle mod for GTA VI on PC. It puts subtitles on screen for the radio, the songs in your car, people talking nearby and the police radio — and draws a status card next to police calls. Everything is recognised on your own PC; nothing is uploaded.

**一句话：** HearClear 是 GTA6 的字幕 Mod——电台、车里的歌、路人说话、警频通话都会实时变成字幕，警频旁边还会画一张警情卡。识别都在你的电脑上完成，音频不会上传。

- **New here?** Read [Quick start](#quick-start) (English) or [三步开始用](#三步开始用) (中文).
- **Not sure which recognition mode to pick?** See [How it knows what is playing](#how-it-knows-what-is-playing) / [识别方式怎么选](#识别方式怎么选).

---

## English

### What it is

HearClear is a Windows x64 subtitle mod for **GTA6 / GTA VI**. It loads with the game, listens to the audio the game plays and shows subtitles for:

- **Radio & podcasts** — host talk, news, ads, podcasts.
- **Music lyrics** — songs in your car and story missions, scrolling or single line.
- **NPC dialogue** — people talking nearby, grouped by conversation.
- **Police radio** — calls with speaker labels, plus a **police status card** that collects location, vehicle, suspect description and units.

You can change fonts, sizes, colours, opacity, position and language for every region in the settings app (`HearClear-Setup.exe`). Subtitle text is available in Simplified Chinese, Traditional Chinese, Korean and Russian where upstream language packs cover the channel; the settings UI is available in Simplified Chinese and English.

It is a plain DLL in a `mods` folder, so any loader that reads that folder works (LarpCity, DelusionFix, Darner, VIctory, VODKA, …). Nothing is uploaded; once the packs are installed it works offline.

### Quick start

1. You need 64-bit Windows 11 (build 20348 or newer), the game running **windowed or borderless**, and a mod loader that reads a `mods` folder.
2. Download `HearClear-vX.Y.Z-windows-x64.zip` from [Releases](https://github.com/mpegavi/hearclear-mods/releases/latest) and extract it.
3. **Close the game**, then put `HearClear.dll`, `HearClear-Setup.exe` and the `HearClear-fonts` folder into your loader's `mods` folder — all three in the same folder. Not sure where that is? See the [loader table](#where-to-put-the-files).
4. Open `HearClear-Setup.exe` → **Resources** (资源下载). The page has an install mode at the top (`省空间` = space saver, needs ViceHook; `完整` = full, works without ViceHook). Rows that need installing are already ticked. Click **下载并安装所选**, check the confirmation list and confirm. The police pack is big (about 1.9 GB download, ~7 GB on disk) and takes a while.
5. Start the game, get in a vehicle and turn on the radio — subtitles appear when somebody talks.

> **If you only installed the DLL and no resources:** you will get no subtitles at all. The recognition packs contain the text and the lookup data; without them HearClear has nothing to show. The Resources page tells you which channels are still missing a pack.

### How it knows what is playing

There are two ways to recognise what the game is playing:

| | 声纹识别 (voiceprint recognition) | 游戏内获取 (in-game data) |
| --- | --- | --- |
| How it works | Listens to the game audio through Windows and matches it against the voiceprint library on disk | Reads from the game (through the optional [ViceHook](https://github.com/0x000NULL/vicehook) component) which audio is playing and where it is |
| Good at | Works with any loader, nothing extra to install | Very accurate, switches lines at the real playback position, lower CPU |
| Needs | The **Full** (完整) recognition resources | ViceHook 0.12+, game build 1.0.2.1, offline story mode; the **Space saver** (省空间) resources are enough |
| Also | — | Reads the wanted level so the police card closes when the stars are gone |

You choose this in **Channels (频道状态) → 识别方式 → 怎么识别**:

| Option | What it does |
| --- | --- |
| **自动（优先游戏内获取）** — default | Uses in-game data when it works; falls back to voiceprint recognition when it does not |
| **只用游戏内获取** | Never runs voiceprint recognition (lower CPU). If ViceHook is missing or stops working, that channel shows no subtitles |
| **只用声纹识别** | Does not read game data at all; works without ViceHook |

The **Resources** page has a matching choice, **怎么装 (install mode)**:

| Option | What gets downloaded | Works with |
| --- | --- | --- |
| **省空间 · 只用游戏内获取** (Space saver) | Subtitles, identity/lookup tables and engine config only — no voiceprint index, no audio templates | In-game data only |
| **完整 · 两种识别都能用** (Full) | Everything, including the voiceprint library and audio templates | Both in-game data and voiceprint |

The two pages are connected: if you install the Space saver resources, only in-game data can produce captions (the log says so). If you then switch the install mode to Full and reinstall the channel, both modes work. Switching mode marks already-installed channels as **需重装** (needs reinstall); the confirmation dialog lists exactly what will be downloaded and how big it is.

If you use in-game data without ViceHook installed, the settings page warns you and the log explains what happened.

### Where to put the files

Copy `HearClear.dll`, `HearClear-Setup.exe` and the `HearClear-fonts` folder together into the `mods` folder your loader reads:

| Loader / launcher | `mods` folder | Note |
| --- | --- | --- |
| LarpCity (`larp`) and its forks | `mods\` next to `larp.exe` or next to its `bin\` folder, else `%LOCALAPPDATA%\larp\mods` | — |
| Nerr | same as larp | turn on **Load local DLL and ASI mods** first |
| DelusionFix (DF) | `DF\mods\` | — |
| Darner | `mods\` next to `darner.exe` (also the `mods\` one level up), else `%LOCALAPPDATA%\darner\mods` | Darner loads `.dll`/`.asi` from `mods\` itself; `DARNER_NO_MODS=1` turns that off |
| VIctory and its forks (foxhound, VIctory-NVIDIA) | `%LOCALAPPDATA%\victory\mods` | — |
| VODKA and its forks | `mods\` next to `vodka.exe`, else `%LOCALAPPDATA%\VODKA\mods` | — |
| ReVIctory | `mods\` in the game folder, else `%LOCALAPPDATA%\revictory\mods` | needs `VICTORY_MODS=1` |
| GIMZZY's larp build | `mods\` next to `larp.exe` | that build loads no mods by itself; needs an ASI loader |

Only `.dll` and `.asi` files placed **directly** inside a `mods` folder are loaded — don't put them in a subfolder. HearClear uses its own folder for settings, logs and packs, so `HearClear-Setup.exe` must stay next to `HearClear.dll`. If you are not sure whether the loader found the folder: start the game once and look for `hearclear.log` in the `mods` folder.

### Hotkeys

Hotkeys only work while the game window is in front; you can change them in the settings app.

| Key | Action |
| --- | --- |
| `Ctrl + Shift + U` | Open the settings app |
| `Ctrl + Shift + Y` | Show / hide all subtitles |
| `Ctrl + Shift + 1` | Radio & podcasts |
| `Ctrl + Shift + 2` | Music lyrics |
| `Ctrl + Shift + 3` | NPC dialogue |
| `Ctrl + Shift + 4` | Police radio and status card |

### The settings app

Open `HearClear-Setup.exe` (or press `Ctrl + Shift + U` in game). There are eight pages:

- **General (通用)** — UI language, subtitle language, default channel switches, display mode, resource folder, global hotkeys.
- **Channels (频道状态)** — each channel's switch and hotkey, whether its pack is installed, whether it is loaded in game, and the **识别方式** choice (how to recognise).
- **Fonts & subtitles (字体与字幕)** — font and letter spacing per region, display mode per channel, lyric style.
- **Colours & sizes (配色与字号)** — colours, opacity and font size per region.
- **Police & card (警频与警情)** — police display mode, card appearance, number of radio lines, card width.
- **Layout preview (位置预览)** — the real in-game rendering; drag to move, drag edges to resize, snapping to edges and centres.
- **Resources (资源下载)** — install mode, packs for the four channels, subtitle language packs, update check, downloads and a confirmation dialog.
- **About (关于)** — versions, hotkeys overview, licence, app update, and ViceHook install/update.

Changes take effect in game after **Save**. Switching the subtitle language or the resource folder needs a game restart. Only one settings window runs at a time; launching it again brings the existing one to the front.

### Updating

Updates are done from the settings app; every download is checked against its size and SHA-256.

- **App itself:** About → **检查新版本**. It downloads, verifies and replaces the program automatically. You can also download the new zip and overwrite `HearClear.dll`, `HearClear-Setup.exe` and `HearClear-fonts` by hand.
- **Packs:** Resources → **检查更新**. Rows show whether a pack is up to date; tick the ones to update and click **下载并安装所选**. The confirmation dialog lists exactly what will be downloaded, in which mode and to which folder. Verified parts are reused after a retry, and a failed update leaves the old pack intact.
- **Subtitle language packs** only replace subtitle text; they do not replace the recognition library. Tick one and any required recognition pack is ticked automatically.
- The police pack also has a small incremental patch; in Full mode it is used automatically when available.

Updating the program keeps installed packs, `hearclear.json` and `hud-layout.json`.

### If something does not work

| Symptom | What to check |
| --- | --- |
| Hotkeys do nothing | Look for `hearclear.log` in the `mods` folder. No log = the loader never read that folder; move the three items to the folder the loader really reads. |
| No subtitles at all | Did you install the recognition packs on the **Resources** page? A freshly copied DLL without packs shows nothing. Then check the channel switch, "show subtitles by default", and that the game is windowed or borderless. |
| Channel says "installed · not loaded yet" | Toggle that channel off and on in game, or restart the game. |
| Radio talks but no lyrics | Radio and music are two separate packs; check both on the Channels page. Only songs in the library have lyrics. |
| ViceHook mode shows nothing / no speaker numbers | Check the top-right label and `hearclear.log` (`game probe:` / `npc probe:` lines). In-game data needs game build 1.0.2.1, ViceHook 0.12+ and the probe anchored (`anchors` not 0). |
| Resource download fails | Retry — already verified parts are reused. Make sure there is enough disk space (the police pack needs about 15 GB free while installing). |
| "只用游戏内获取" shows no subtitles in a channel | That mode needs ViceHook and a working probe. Install/update ViceHook from About, or switch to 自动 / 只用声纹识别 (needs the Full packs). |
| The beginning of the log is missing | The log rotates at 256 KB; the previous file is kept as `hearclear.log.old`. |

For any report, attach the last ~20 lines of `hearclear.log`, the HearClear version (About page), your Windows version and the channel involved.

### Technical notes (for the curious)

**Voiceprint recognition** does not guess with a model. Fingerprints are computed offline from the real recordings: resampled to 11 kHz, 512-point FFT every 256 samples, peaks picked from the speech band with an adaptive threshold, and frequency/time difference of neighbouring peaks packed into a 32-bit landmark. Audio captured in game goes through the same steps and is looked up in that index. A candidate only becomes a caption after several windows agree on the same audio id; doubtful candidates are dropped, so a line shows up a little late rather than wrong. The four channels search their own packs. NPC dialogue defaults to *completion*: from the conversation catalogue a predicted next line may be shown with a 「（推测）」 marker; once the audio confirms it the marker disappears and the text is swapped in place. *Precise* mode shows only lines the audio supports.

**In-game data** reads the game's playback identity (radio/music slot, active speech sounds) and the wanted level through ViceHook. The probe is read-only: it finds known code patterns with `patternFind` and reads memory with `memRead`; it does not inject code, write memory or call game functions. When the identity matches, that window skips fingerprint work; unknown audio, a different game build, a stalled probe or no ViceHook falls back to voiceprint recognition, and `hearclear.log` records why. ViceHook can be installed and updated from About → 游戏内获取（ViceHook 组件） (core components only, no menu) and removed with its own `install.bat -Uninstall`.

**NPC dialogue display.** With in-game data on, each conversation group numbers its own speakers from 1 (`路人¹`, `路人²`); named characters show their name instead. The current group shows the current line plus everyone still talking in that conversation; up to three other nearby conversations sit above it, nearest first. Lines being spoken are bright; finished lines stay for their reading time before dimming to about 56%. How many lines fit follows the height of the NPC area. When height hides speakers who are still talking, the group header shows `+N 人` / `+N more`. When a new main line arrives, the old main line slides up and dims while the new one slides in from below — the stack moves as one block, so text never overlaps. `npc probe:` lines in the log record active/visible line counts per group and the number actually drawn.

These limits are fixed in code, not settings (only the stereo filter has a switch, in General):

| Limit | Default |
| --- | --- |
| Stereo imbalance hides radio and lyrics | more than 8 dB for two consecutive windows; comes back after balanced measurements spanning 1.5 s within a 3 s window |
| Two views claim different recordings | the one at least 6 dB louder wins, provided it has no fewer votes |
| Radio and music: lowest level to lock a new recording | −52 dBFS (a recording already being followed keeps coasting) |
| NPC voice gate | −42 dBFS to start, −48 dBFS while continuing |
| Silence gate | −65 dBFS |
| Line hold and minimum gap between switches | reading time 2.4–7.0 s; minimum switch gap 0.85–1.45 s (police 0.8–1.2 s) |

### Documentation

- [Settings reference (Chinese)](docs/settings.md)
- [Release notes](docs/releases/)
- [License (GPL-3.0)](LICENSE) · [Third-party notices](THIRD_PARTY.md)

---

## 简体中文

### 它是什么

HearClear 是 GTA6（GTA VI）的 Windows 字幕 Mod。它跟着游戏一起启动，听游戏自己放出来的声音，把下面这些内容变成画面上的字幕：

- **电台与播客**：主持、新闻、广告、播客对白。
- **音乐歌词**：车里的歌和剧情任务歌曲，可以滚动显示，也可以只留一行。
- **NPC 对白**：附近路人的对话，按对话分组显示。
- **警频播报**：警用频道通话，带说话人标签；旁边还会画一张**警情卡**，记录地点、车辆、嫌疑人特征和警力调度。

字幕的字体、字号、颜色、透明度、位置和语言都能在设置程序（`HearClear-Setup.exe`）里按区域单独调整。字幕文字支持简体中文、繁體中文、한국어、Русский（按上游语言包覆盖的频道），设置界面支持简体中文和 English。

它是一个普通的 DLL，放进加载器的 `mods` 文件夹就能用（LarpCity、DelusionFix、Darner、VIctory、VODKA 等都可以）。识别在你自己电脑上完成，音频不会上传；识别库装好以后，断网也能用。

### 三步开始用

1. 需要 64 位 Windows 11（内部版本 20348 或更高），游戏用**窗口化**或**无边框窗口**模式运行，并且通过一个会读取 `mods` 文件夹的加载器启动。
2. 到 [Releases](https://github.com/mpegavi/hearclear-mods/releases/latest) 下载 `HearClear-vX.Y.Z-windows-x64.zip` 并解压。
3. **先退出游戏**，把 `HearClear.dll`、`HearClear-Setup.exe` 和 `HearClear-fonts` 文件夹一起放进加载器的 `mods` 目录（三个要放在同一个目录）。不知道放哪？看下面的[放哪里](#放哪里)。
4. 双击 `HearClear-Setup.exe` → **「资源下载」**。页面上方先选「怎么装」：**省空间**（需要 ViceHook）或**完整**（不需要 ViceHook 也能用）。需要装的频道已经自动勾好，点 **「下载并安装所选」**，在确认框里核对清单和体积后确认。警频包比较大（下载约 1.9 GB，装完约 7 GB），要等一会儿。
5. 启动游戏，上车打开电台，有人说话时字幕就会出来。

> **只复制了 DLL、没有下载识别库？** 那样游戏里不会出现任何字幕。识别库里有台词文字和对照数据，没装就没有内容可显示；「资源下载」页会告诉你哪些频道还缺识别库。

### 识别方式怎么选

HearClear 有两种知道「游戏现在在放什么」的办法：

| | 声纹识别 | 游戏内获取 |
| --- | --- | --- |
| 原理 | 通过 Windows 听游戏声音，和磁盘上的声纹库比对 | 通过可选组件 [ViceHook](https://github.com/0x000NULL/vicehook) 从游戏里读出正在放哪条录音、放到哪了 |
| 优点 | 任何加载器都能用，不需要额外组件 | 非常准、换句跟着真实播放位置、CPU 占用更低 |
| 需要 | **完整**识别资源 | ViceHook 0.12+、游戏 1.0.2.1、离线故事模式；识别资源装**省空间**就够了 |
| 额外 | — | 还能读出通缉星级，消星后警情卡及时收起 |

在 **「频道状态 → 识别方式 → 怎么识别」** 里三选一：

| 选项 | 作用 |
| --- | --- |
| **自动（优先游戏内获取）**（默认） | 游戏内获取能用就优先用它，不能用时回退声纹识别 |
| **只用游戏内获取** | 完全不运行声纹识别（更省 CPU）；没装 ViceHook 或探针失效时，这个频道没有字幕 |
| **只用声纹识别** | 不读取游戏数据，不需要 ViceHook |

「资源下载」页的 **「怎么装」** 与它对应：

| 选项 | 下载什么 | 适合 |
| --- | --- | --- |
| **省空间 · 只用游戏内获取** | 只下载台词、身份对照和引擎配置，不下载声纹索引和音频模板 | 只用游戏内获取 |
| **完整 · 两种识别都能用** | 全部下载，包含声纹库和音频模板 | 游戏内获取和声纹识别都能用 |

两页是联动的：装了省空间资源，就只有游戏内获取能出字幕（日志里会写明）；把安装方式切到完整并重装该频道后，两种识别都能用。切换安装方式后，已装但方式不同的频道会标成「需重装」，点安装时会弹出确认框，列清楚要下载什么、多大、装到哪。

如果选了只用游戏内获取但还没装好 ViceHook，设置页会提醒你，日志里也会写明。

### 放哪里

把 `HearClear.dll`、`HearClear-Setup.exe` 和 `HearClear-fonts` 文件夹一起放进加载器会读取的 `mods` 目录：

| 加载器／兼容层 | `mods` 目录 | 备注 |
| --- | --- | --- |
| LarpCity（`larp`）及其分支 | `larp.exe` 同级或 `bin\` 同级的 `mods\`，否则 `%LOCALAPPDATA%\larp\mods` | — |
| Nerr | 同 larp | 需要先在 Nerr 里打开 **Load local DLL and ASI mods** |
| DelusionFix（DF） | `DF\mods\` | — |
| Darner | `darner.exe` 同级的 `mods\`（也会看上一级的 `mods\`），否则 `%LOCALAPPDATA%\darner\mods` | Darner 自己加载 `mods\` 里的 `.dll`／`.asi`；环境变量 `DARNER_NO_MODS=1` 会整个关掉 |
| VIctory 及其分支（foxhound、VIctory-NVIDIA 等） | `%LOCALAPPDATA%\victory\mods` | — |
| VODKA 及其分支 | `vodka.exe` 同级的 `mods\`，否则 `%LOCALAPPDATA%\VODKA\mods` | — |
| ReVIctory | 游戏目录下的 `mods\`，否则 `%LOCALAPPDATA%\revictory\mods` | 需要 `VICTORY_MODS=1` |
| GIMZZY 的 larp 分支 | `larp.exe` 同级的 `mods\` | 这个分支自己不会加载 Mod，需要额外的 ASI 加载器 |

加载器只认 **`mods` 目录里直接放着**的 `.dll`／`.asi`，不要套子目录。HearClear 以自己所在的目录为根保存设置、日志和识别库，所以设置程序要和 `HearClear.dll` 放在一起。不确定加载器看哪个目录时，启动一次游戏，看目录里有没有出现 `hearclear.log`。

### 快捷键

快捷键只在游戏窗口处于前台时生效，可以在设置里修改。

| 快捷键 | 功能 |
| --- | --- |
| `Ctrl + Shift + U` | 打开设置程序 |
| `Ctrl + Shift + Y` | 显示／隐藏全部字幕 |
| `Ctrl + Shift + 1` | 显示／隐藏电台与播客字幕 |
| `Ctrl + Shift + 2` | 显示／隐藏音乐歌词 |
| `Ctrl + Shift + 3` | 显示／隐藏 NPC 对白 |
| `Ctrl + Shift + 4` | 显示／隐藏警频播报与警情卡 |

### 设置程序

双击 `HearClear-Setup.exe`，或在游戏里按 `Ctrl + Shift + U`。一共八个页面：

- **通用**：界面语言、字幕语言、默认显示开关、字幕显示方式、资源目录、全局快捷键。
- **频道状态**：四个频道各自的开关和快捷键、识别库是否已安装、游戏内是否已加载，以及**识别方式**（怎么识别）。
- **字体与字幕**：每个区域的字体和字间距、各频道的字幕显示方式、歌词样式。
- **配色与字号**：每个区域的颜色、不透明度和字号。
- **警频与警情**：警频显示模式、警情卡外观、播报条数、警情卡宽度。
- **位置预览**：看到的就是游戏里的实际渲染效果；拖动移动、拖边改大小，靠近边缘或中线自动对齐。
- **资源下载**：选安装方式，勾选四个频道和字幕语言包，检查更新、下载安装，确认框核对清单。
- **关于**：版本信息、快捷键一览、许可、程序更新，以及 ViceHook 的安装与更新。

改完点 **「保存设置」**，显示样式和快捷键会在游戏里立即生效；换字幕语言或资源目录需要重启游戏。设置程序同一时间只开一个窗口，再次打开会把已开的窗口调到前面。

### 更新

更新都在设置程序里完成，下载后先校验大小和 SHA-256。

- **程序本体**：「关于」→ **「检查新版本」**，下载、校验并自动替换；也可以手动下载新 zip，覆盖 `HearClear.dll`、`HearClear-Setup.exe` 和 `HearClear-fonts`。
- **识别库与字幕包**：「资源下载」→ **「检查更新」**。每一行会写状态（已是最新／可更新／需重装／未安装），勾选后点 **「下载并安装所选」**，确认框会列出这次按哪种方式装、下载什么、多大、装到哪。校验通过的部分重试时会复用，更新失败不会破坏旧库。
- **字幕语言包**只替换字幕文字，不替代识别库；勾选时会自动勾上需要的识别库。
- 警频包还有小体积的增量补丁（完整安装时自动使用）。

更新程序不会动已装的识别库、`hearclear.json` 设置和 `hud-layout.json` 布局。

### 常见问题

| 现象 | 怎么办 |
| --- | --- |
| 按快捷键没反应 | 先看 `mods` 目录有没有 `hearclear.log`：没有就是加载器没读这个目录，把三个文件移到它实际读取的 `mods` 目录；有日志就切回游戏窗口再按一次，或者在设置里换个快捷键。 |
| 完全没有字幕 | 先在「资源下载」页确认已经装了识别库（只复制 DLL 是不会有字幕的）；再检查频道开关、「默认显示字幕」和游戏是否窗口化／无边框。 |
| 频道显示「已安装 · 待加载」 | 在游戏里把该频道关掉再打开一次，或者重启游戏。 |
| 电台有人说话但没有歌词 | 电台和歌词是两个独立的库，到「频道状态」分别看是否已加载；只有库里收录的歌曲才有歌词。 |
| 游戏内获取模式没字幕／没有编号 | 看右上角标签和 `hearclear.log`（`game probe:` / `npc probe:` 行）。需要游戏 1.0.2.1、ViceHook 0.12+，且探针的 `anchors` 不是 0。 |
| 资源下载失败 | 重新勾选同一个包继续下载，校验过的部分会复用；同时检查磁盘空间（警频包安装时需要约 15 GB 空闲）。 |
| 选了「只用游戏内获取」但没字幕 | 这种方式需要 ViceHook 和可用的探针：到「关于」页装好／更新 ViceHook，或者切回「自动」／「只用声纹识别」（需要完整识别资源）。 |
| 日志开头的行不见了 | 日志到 256 KB 会轮转，上一份留在同目录的 `hearclear.log.old`。 |

反馈问题时请附上：HearClear 版本（「关于」页）、Windows 版本、涉及的频道，以及 `hearclear.log` 最后约 20 行。

### 技术细节（想深入了解再看）

**声纹识别**不靠模型猜。它给游戏里的真实录音离线算指纹：统一重采样到 11 kHz，512 点 FFT、每 256 个采样点取一帧，在人声频段用自适应阈值挑出谱峰，把相邻两峰的频率差和时间差压成 32 位地标指纹。游戏里采到的声音走同一条路算指纹，再去库里查候选。候选要多个窗口都指向同一个 audio_id 才算数；拿不准的候选直接丢掉，宁可晚一点，也不先错一屏。四个频道各查各的库。NPC 对白默认「补全」：按对话目录推测下一句时会在前缀标「（推测）」，被音频确认后标记消失、文字原地替换；切到「精确」就只显示有音频依据的句子。

**游戏内获取**通过 ViceHook 只读地读取音频播放身份（电台/音乐槽位、正在播的语音音效）和通缉星级：用 `patternFind` 找已知代码特征、用 `memRead` 读内存，不注入代码、不改内存、不调用游戏函数。身份对上的窗口跳过声纹计算；库里没收录、游戏版本不同、探针停了或没装 ViceHook 时回退声纹识别，`hearclear.log` 会写明原因。ViceHook 可以在「关于 → 游戏内获取（ViceHook 组件）」里安装和更新（只装核心组件，不含菜单），卸载用它自带的 `install.bat -Uninstall`。

**路人字幕的显示。** 打开游戏内获取后，每个对话组各自从 1 开始编号（`路人¹`、`路人²`），有名字的角色直接用名字。主对话显示当前句和同一场对话里正在说的人；附近其他对话最多 3 组、按距离由近到远排在主对话上方。正在说的句子点亮，刚说完的按朗读时间停留后再压暗到约 56%；每组显示几句由 NPC 区域高度决定，还有人在说话但被高度挤掉的组会在小标题显示 `+N 人`。新主句到来时，新句从下方滑入、旧句整体上移并渐暗，整摞字幕不会叠字。`npc probe:` 日志记录每组活跃/候选句数、实际显示句数和隐藏的活跃句数。

下面这些阈值固定写在代码里，不是设置项（只有立体声过滤有开关，在「通用」）：

| 阈值 | 默认值 |
| --- | --- |
| 左右声道失衡隐藏电台与歌词 | 连续 2 个窗口超过 8 dB 才隐藏；3 秒窗口内多次平衡测量跨满 1.5 秒才恢复 |
| 两路视图认出不同录音时的取舍 | 票数不比对方少、电平高出 6 dB 以上的那一路胜出 |
| 电台与音乐新锁一条录音的最低电平 | −52 dBFS（已在跟的录音照常续跟） |
| NPC 音量门 | 起始 −42 dBFS，续跟 −48 dBFS |
| 静音门 | −65 dBFS |
| 单句停留 / 换句最小间隔 | 朗读估计 2.4–7.0 秒；换句最小间隔 0.85–1.45 秒（警频 0.8–1.2 秒） |

完整设置项与 JSON 键对照见 [docs/settings.md](docs/settings.md)。

---

## 能做什么

| 频道 | 显示内容 |
| --- | --- |
| 电台与播客 | 电台主持、新闻、广告和播客对白的滚动字幕，连续快句会保留上一句方便阅读 |
| 音乐歌词 | 车载音乐与剧情任务歌曲的同步歌词，支持滚动或单行显示；当前句高亮、前后句淡显，间奏时显示歌曲信息 |
| NPC 对白 | 路人、剧情人物和电话对白，按说话人分组显示 |
| 警频播报 | 警用频道通话和说话人标签，旁边同步生成警情卡 |

### 警情卡

警情卡会把警频里的口头通报整理成一块持续更新的信息板：

- 随语音识别实时更新标题、事发地点、涉案人员与载具。
- 汇总人物外貌、衣着、威胁和行为特征；同一目标反复播报时只保留最新信息。
- 记录警力调度与到场进度，支援单位按阶段排序。
- 旧消息会自动改写成「最后已知载具」「上次通报：…」等说法，避免把旧情况当成当前状态。
- 追捕结束或通报撤回时显示结束提示并停留几秒（10 秒后自动收起）；其余时间卡片不会自动消失。
- 卡头按语气色分主副标题，右上角显示「更新于 N 秒前」；只有有时效的行（现场、警力、追踪）显示各自的时间。
- 内容超出卡高时折叠分页，底部写「第 x/y 页 · 还有 N 条情报」+ 页码点，每 6 秒轮换一页。
- 重大事件过期后收成标题下的「此前 · …」小字；只剩事件时转为「重大事件 · 已归档」，停几秒后淡出。
- 警频字幕条：当前播报是块式（竖线 + 说话人独占一行 + 正文缩进），旧行是灰色内联；切换时旧条斜左上滑进旧行位置。说话人标签默认跟随「标题/标签」颜色，可选按角色着色。
- 支持仅播报、播报＋警情卡、仅警情卡三种显示模式，可调播报条数和卡片宽度。
- 警情卡外观可选「常驻文字卡（静态）」或「动态状态卡」；两种外观共用「位置预览」里警情卡的位置。

---

## 界面截图

设置程序是重写后的新界面（Tauri 2，全部页面读写同一份 `hearclear.json`）：

### 简体中文界面

| 位置预览 | 配色与字号 |
| --- | --- |
| ![位置预览](docs/images/launcher/zh-Hans/06-preview.png) | ![配色与字号](docs/images/launcher/zh-Hans/04-appearance.png) |
| **通用（语言设置）** | **资源下载** |
| ![通用](docs/images/launcher/zh-Hans/01-general.png) | ![资源下载](docs/images/launcher/zh-Hans/07-resources.png) |
| **频道状态** | **字体与字幕** |
| ![频道状态](docs/images/launcher/zh-Hans/02-channels.png) | ![字体与字幕](docs/images/launcher/zh-Hans/03-font.png) |
| **警频与警情** | **关于（含 ViceHook 管理）** |
| ![警频与警情](docs/images/launcher/zh-Hans/05-police.png) | ![关于](docs/images/launcher/zh-Hans/08-about.png) |

### English interface（界面语言选 English）

| Layout preview | Colors & sizes |
| --- | --- |
| ![Layout preview](docs/images/launcher/en/06-preview.png) | ![Colors & sizes](docs/images/launcher/en/04-appearance.png) |
| **General (language settings)** | **Resources** |
| ![General](docs/images/launcher/en/01-general.png) | ![Resources](docs/images/launcher/en/07-resources.png) |
| **Channels** | **Fonts & timing** |
| ![Channels](docs/images/launcher/en/02-channels.png) | ![Fonts & timing](docs/images/launcher/en/03-font.png) |
| **Police & card** | **About (ViceHook)** |
| ![Police & card](docs/images/launcher/en/05-police.png) | ![About](docs/images/launcher/en/08-about.png) |

---

## 发布包说明

每次发布有两类东西：一个是**程序安装包**，直接下载解压即可；另一类是**资源包**，由设置程序在线下载安装。

### 程序安装包

`HearClear-vX.Y.Z-windows-x64.zip`（约 62 MB），在 [Releases](https://github.com/mpegavi/hearclear-mods/releases/latest) 下载。里面包含：

| 文件 | 作用 |
| --- | --- |
| `HearClear.dll` | Mod 本体，随游戏启动，负责识别音频并显示字幕 |
| `HearClear-Setup.exe` | 设置程序：改样式、调位置、下载和更新资源、检查程序新版本 |
| `HearClear-fonts\` | 随包提供的字幕字体，和插件放在同一目录即可，不需要安装到系统 |
| `hearclear.example.json`、`hud-layout.example.json` | 默认设置与布局示例，可供参考 |
| `LICENSE`、`THIRD_PARTY.md`、`licenses\` | 许可与第三方说明 |

安装包里**不包含识别库**，第一次使用需要在设置程序里下载。

### 资源包

在设置程序的「资源下载」页选择安装，可任意组合：

| 包 | 下载大小（约，完整） | 是什么 |
| --- | ---: | --- |
| 电台与播客 | 35 MB | 电台、新闻、广告和播客对白的识别库 |
| 音乐歌词 | 48 MB | 歌曲歌词识别库；剧情任务歌曲的识别数据也在里面（需要带 `mission-lyrics.json` 的音乐库） |
| NPC 对白 | 79 MB | 路人、剧情人物和电话对白的识别库 |
| 警频播报 | 1.87 GB | 警用频道语音与警情资料库；装完约 7 GB，安装时建议预留 15 GB |
| 字幕语言包 | 随更新变化 | 只换当前语言的字幕文字，不含声纹数据，不用重新下载识别库 |

**省空间安装**只取每个包里的文本层（台词、身份对照、目录），跳过声纹索引和音频模板，下载和占用都小很多；它需要配合「只用游戏内获取」或「自动」使用，具体体积以「资源下载」页显示的为准。

四个识别库各自独立，可以只装需要的（全装约占 12 GB）。上游语言包当前提供简体中文、繁體中文（四个频道齐全）、한국어（电台、NPC 对白、警频；音乐歌词暂无）和 Русский（目前只有电台的部分译文）；没有译文的频道会显示原文。字幕与识别资源由设置程序在线下载并校验完整性，版权归原权利人所有，详见 [THIRD_PARTY.md](THIRD_PARTY.md)。

### 安装后的目录

```text
Larp\mods\
├─ HearClear.dll              插件本体
├─ HearClear-Setup.exe        设置与资源安装程序
├─ HearClear-fonts\           随包提供的字幕字体
├─ GameSub\                   已安装的识别库与字幕文本
├─ HearClear-downloads\       下载缓存（校验通过后可删除）
├─ hearclear.json             用户设置
├─ hud-layout.json            可选的自定义字幕布局
└─ hearclear.log              运行日志
```

## 卸载

1. 退出游戏。
2. 把 `HearClear.dll`、`HearClear-Setup.exe` 和 `HearClear-fonts` 移出 Mod 目录。
3. 需要释放空间时，可以删除 `GameSub`（识别库）和 `HearClear-downloads`（下载缓存）。删除前确认这些文件夹没有被其他工具共用。

## 从旧版（gamesub.dll）迁移

1. 退出游戏，把旧的 `gamesub.dll` 移出 Mod 目录，避免两套字幕同时加载。
2. 放入 HearClear 的 `HearClear.dll`、`HearClear-Setup.exe` 和 `HearClear-fonts`。
3. 已经装好的 `GameSub` 文件夹可以继续用；想沿用旧设置的话，把 `gamesub.json` 复制一份改名为 `hearclear.json`。

## 自己构建（可选）

需要 Rust 1.88 或更高版本，在 Windows 上执行：

```bash
cargo build --release
cargo test --locked
```

产物是 `target/release/hearclear.dll` 和 `target/release/hearclear-setup.exe`。音频采集、覆盖层和插件入口等 Windows 专用代码只在 Windows 上编译。

新的设置程序（Tauri 2 + TypeScript）在 `launcher/` 目录里，需要 Node ≥ 20：

```bash
cd launcher
npm install
npm run build
cargo build --release --manifest-path src-tauri/Cargo.toml --features custom-protocol
```

产物是 `launcher/src-tauri/target/release/hearclear-launcher.exe`，发布时复制成 `HearClear-Setup.exe`。

## 许可与致谢

- HearClear 源码采用 [GPL-3.0](LICENSE)。
- 字幕与识别资源的版权归原权利人所有，分发与引用说明见 [THIRD_PARTY.md](THIRD_PARTY.md)。
- 随包字体采用 SIL Open Font License 1.1，许可文本位于 `HearClear-fonts` 目录。

## 问题反馈

请在 [项目页面](https://github.com/mpegavi/hearclear-mods) 反馈问题，并附上：HearClear 版本（设置「关于」页）、Windows 版本、涉及的频道，以及 `hearclear.log` 最后约 20 行。
