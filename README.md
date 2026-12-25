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

Subtitles appear live in the game, styled and placed by you, with one-click online updates for the recognition packs, the subtitle text and the program itself.

字幕在游戏里实时出现，样式和位置随你调；识别库、字幕文字和程序本体都能一键在线更新。

## English

HearClear is a Windows x64 subtitle mod for **GTA6 / GTA VI**. It starts with the game, listens to the audio the game plays and puts subtitles on the screen for the radio, the songs in your car, people talking nearby and the police radio. Subtitle text is available in Simplified Chinese, Traditional Chinese, Korean and Russian where upstream language packs cover the channel, with English and Chinese settings UI. Recognition stays on your machine, so nothing is uploaded, and it keeps working once the packs are installed and the network is gone.

Radio and podcasts, music lyrics, street dialogue and police radio are four separate channels: each one has its own switch, its own styling and its own downloads. Next to the police radio there is a status card that keeps itself up to date.

It is a plain DLL in a `mods` folder, so DelusionFix, LARP or any other loader that reads that folder works. The settings app is a separate program, `HearClear-Setup.exe`.

Only one settings window runs at a time: launching it again brings the existing window to the front instead of opening another. The settings app is available in Simplified Chinese and English (or follows the system language), and the subtitle language can be chosen from the upstream packs: Simplified and Traditional Chinese for all four channels, Korean for radio, NPC dialogue and police radio, and Russian for radio where translated; channels without a translation show the original text.

### Two ways it recognises what is playing

HearClear can recognise in two ways. They are not either-or: fingerprints are always there, and game data is an optional extra that is tried first when enabled.

| | Speech recognition by audio fingerprints — always on | Game data — optional (ViceHook) |
| --- | --- | --- |
| How it knows | Listens to the game through the Windows audio loopback and matches the sound against the fingerprint packs on disk | Reads the audio identity the game is playing and its playback position from game memory through the ViceHook script hook |
| Accuracy | Very high: several windows must agree and the same audio must be seen again, so a wrong line is rare — a doubtful line shows up late instead of wrong | Identity-level: it does not compare how similar sounds are, so a similar-sounding line cannot be mistaken for another, and timing follows the real playback position |
| Speed and CPU | Each window computes and looks up fingerprints, then waits for confirmation | When the identity matches, that window skips the fingerprint work completely: quicker line changes and lower CPU use |
| Also | — | Reads the in-game wanted level so the police card closes when the stars are gone |
| Needs | Nothing extra; any loader, and it keeps working after game updates | ViceHook 0.12+ installed, game build 1.0.2.1, and the experimental switch on |
| If unavailable | — | Unknown audio, missing anchors, a stalled probe or no ViceHook: the same window falls back to fingerprints, and the log says why |

By default only fingerprints are used. Install ViceHook from the settings app and turn on 「读取游戏状态（ViceHook）」 in the Channels tab to let game data be tried first. A line recognised from game data still goes through the same subtitle, styling and timing pipeline, so nothing changes visually. You can switch it off again at any time.

### Speech recognition: how the audio fingerprints work

It does not guess with a model. Fingerprints are computed offline from the real recordings of the game: resampled to 11 kHz, a 512-point FFT every 256 samples, peaks picked out of the speech band with an adaptive threshold, and the frequency and time difference of two neighbouring peaks packed into a 32-bit landmark. A recognition library is those landmarks — a `fp(h, n, t)` table with a hash index — so every fingerprint points at a known recording and a known audio id.

Audio captured in game goes through the same steps and is looked up in that index. Candidates are compared with the timeline aligned across several phases; the same stretch of audio is only analysed once and the phases share one set of candidates. A candidate has to clear two checks before it is used: several windows agreeing on the same audio id, and that id being seen again in a neighbouring window. Candidates that fail are dropped — the line shows up a moment late rather than showing up wrong. The same audio id arriving in adjacent windows is counted once, so a sentence does not appear twice. The two checks cover each other: a stray hash collision rarely survives to the screen, while real speech that keeps matching across windows is locked quickly.

The four channels search their own libraries, so they do not step on each other; police radio additionally runs four phases and a sequence check so one call does not get split into several sentences. NPC dialogue defaults to completion: when the audio does not carry enough evidence, the next line is inferred from the conversation catalogue, and such lines show a 「（推测）」 marker in their prefix instead of being mixed into confirmed dialogue; once the audio confirms them, the marker goes away and the text is swapped in place. Switch it to precise mode to show only lines that the audio supports. When the left and right channels differ by more than 8 dB — usually the game switching sources — radio and lyric subtitles are hidden once two windows in a row measure it, so they are not triggered by accident, and they come back only after several balanced measurements spanning at least 1.5 seconds, so one odd window never makes them flicker. Level is used to separate overlapping sources too: when two audio views claim different recordings with near-equal votes, the view that is at least 6 dB louder is taken; radio and music also have to be audible above a low floor before they can lock a new recording, so quiet background bleed cannot start a line on its own.

Timing follows the audio too. A dialogue line stays up for whichever is longer: the time it takes to read, or the line's own spoken length from the subtitle catalogue, so a slow speaker does not lose a line halfway through. Fast lines do not pile up — the newest takes the screen and the one before it moves into the reading history. When real audio confirms a predicted NPC line, the text on screen is swapped in place at once, without waiting for the next switch and without a second copy in the history; predicted lines are never treated as something that was said.

These limits are fixed in the code and are not settings; only the stereo filter has a switch (General → "hide when left and right differ"). They are tuned for normal in-game volume:

| Limit | Default |
| --- | --- |
| Stereo imbalance hides radio and lyrics | more than 8 dB for two consecutive windows; comes back after balanced measurements spanning 1.5 s within a 3 s window |
| Two views claim different recordings | the one at least 6 dB louder wins, provided it has no fewer votes |
| Radio and music: lowest level to lock a new recording | −52 dBFS (a recording already being followed keeps coasting) |
| NPC voice gate | −42 dBFS to start, −48 dBFS while continuing |
| Silence gate | −65 dBFS |
| Line hold and minimum gap between switches | reading time 2.4–7.0 s; minimum switch gap 0.85–1.45 s (police 0.8–1.2 s) |

### Game data (optional: ViceHook)

Game data is the optional second path. It needs [ViceHook](https://github.com/0x000NULL/vicehook), a third-party script hook for GTA VI, which the settings app can install and update for you. It is off by default, only works on game build 1.0.2.1 (the build ViceHook supports) with ViceHook 0.12 or newer, and only in offline story mode.

**What it reads.** The game's audio playback identity — for radio and music the active slot (entry hash, stream id, duration and play position), for street dialogue and police radio the active speech sounds (container, wave, elapsed milliseconds) — plus the in-game wanted level. The probe is read-only: it finds known code patterns with `patternFind` and reads memory with `memRead`; it does not inject code, write memory or call game functions.

**What changes when it is on.**
- **Recognises by identity, not similarity.** If the game says it is playing asset X, HearClear looks X up in the subtitle library and locks that line directly. Two lines that sound alike cannot be confused, and the cue timing follows the real playback position.
- **Skips the fingerprint work when it hits.** The matching window is treated as confirmed, so no FFT, landmark hashing, index lookup, multi-view check or multi-window wait is needed for it. That is where the lower CPU use and shorter delay come from — most noticeable on the police and music channels, which have the largest libraries.
- **Wanted level for the police card.** The card closes when the stars go away instead of waiting for an idle timeout; while the stars are up it also keeps its last known details (position, vehicle, description) instead of letting them expire.
- **Nothing else changes on screen.** Lines still go through the same caption hold times, history, styling and position previews.

**When it falls back.** Unknown audio that is not in the library, a game build whose anchors do not match, a probe that stops updating, or no ViceHook at all: the same window is handled by audio fingerprints, and `hearclear.log` records why (`game data:` / `game probe:` lines). You can switch the setting off at any time without restarting; installing or updating ViceHook itself needs the game closed.

**Install and update.** Settings app → **About** → **游戏数据（ViceHook）** → **安装 / 更新 ViceHook**. It downloads the latest `ViceHook-<version>-windows-x64.zip` from the official release page, checks the `.sha256` beside it, unpacks it and runs the official `install.ps1 -ModsFolder <mods folder> -Menu None -NoPrompt` with no console window. Only the core components are installed (no menu), next to `HearClear.dll` and into any other loader folders ViceHook detects. The installed version is read from `ViceHook-installed.json` or `hearclear-vicehook.json`; when it is already the latest, nothing is downloaded again.

**Check that it works.** Turn on 「读取游戏状态（ViceHook）」 in Channels → other display options, start the game and look at `hearclear.log`: a working setup shows `game data: ViceHook <version> detected (game ...); wanted stars script registered, audio probe started` and `game probe: anchors <n>/<total> (radio=true, speech=true)`, then `game probe: radio entry=...` / `game probe: speech container=...` when sounds play. If you see `ViceHook.dll not loaded`, `memory exports unavailable` or `no usable anchors`, the probe is not running and fingerprints are in use. ViceHook itself can be removed with its own `install.bat -Uninstall`.

The probe waits for ViceHook to finish its own start-up (it finds the game image and scans the natives on its own schedule) before it resolves anything, and if `patternFind` cannot give a unique match it scans the game's `.text` section itself. Street dialogue is identified by the speaker's voice hash plus the stream id from the subtitle library, which is what makes the per-pedestrian numbers and the nearby speakers work. The log rotates at 256 KB; the previous one is kept as `hearclear.log.old` so the start-up lines survive.

### How it looks

Lyrics can scroll or stay on a single line, with the current line picked out and the neighbours dimmed. Radio history stays on screen while people talk quickly, so you can read back instead of replaying. Street dialogue uses the speaker's name from the subtitle catalogue as its prefix, falling back to a generic label when the catalogue has no name.

The police card follows the radio: every call updates the board with the location, the vehicle, who was described and how they looked, and which units are on the way. The same person reported twice is merged, and details that have gone stale are rewritten as "last known vehicle" so they are not read as current.

The heading carries the state in the game's own colour — warm orange while the suspect is being seen, amber while the area is cordoned, grey once the report is history — with a shorter second line for the detail that follows ("targets' features known"). The top right shows when the card was last updated, and only the rows whose age matters (where, which units, tracker) get a time of their own. When the board grows past the space it has, the rest folds into pages: the footer says how many items are left, a row of dots says which page you are on, and the pages turn every six seconds, so nothing stays hidden for good. A major event that has gone quiet collapses into one small grey line under the heading ("previously · …"); when it is the only thing left the card becomes an archived notice that folds itself away after a few seconds — the same happens to the end-of-pursuit summary.

The police radio underneath is styled the same way. The line being spoken right now is a block: a coloured bar on the left, the speaker's name on its own line, the text indented to the right of the bar. Older lines stay inline as "speaker: text" in grey. When the next line arrives, the line that was being spoken slides diagonally up-left into the grey inline row instead of jumping. Speaker labels take the "title / label" colour from the settings; a switch there gives each role (dispatch, air support, ground officer, military) its own colour.

With game data on, each conversation group numbers its own speakers starting from 1 (`路人¹`, `路人²`), and the same person keeps that number for the whole session; the main group shows the current line plus everyone still talking in that conversation, and up to three other nearby conversations sit above the main one, nearest first. Lines whose speaker is still talking stay bright; lines that just finished remain for their reading time before dimming so they stay readable. How many lines each group shows follows the NPC area height, keeping the main group first when space is short; when height hides speakers who are still talking, that group's small header (or the main group's) shows `+N more`, and lines pushed out of the stack fade out instead of vanishing. New lines fade in, brightness changes blend smoothly and moved lines slide into place. Everything uses the same font size and weight. The `npc probe:` log line also records each group's active/visible lines and the number actually drawn, so height clipping can be checked from `hearclear.log`. The settings app keeps a label in its title bar saying which recognition path is running right now — game data with an audio fallback, or audio fingerprints — and the channel page repeats it together with the probe's own result.

You decide how it looks. Fonts, sizes, colours, opacity, letter spacing and which language to show (translation first, original only, or both — the choices follow the subtitle language) are set per region. The position preview lets you drag each region where you want it, snapping to edges and centres, and it shows the real in-game rendering while you do it.

### Updates

Updates come from the settings app: new recognition libraries, new subtitle text and new builds of the program, each download checked against its size and SHA-256 before it is unpacked. The police library also comes as a small patch. Once everything is installed the mod keeps working with the network unplugged.

Captions are drawn on a transparent overlay, so the game keeps the keyboard, and every channel has its own shortcut to mute it in one keystroke.

### Install

1. 64-bit Windows 11 (build 20348 or newer), the game running **windowed or borderless**, and a loader that reads a `mods` folder.
2. Download the latest `HearClear-vX.Y.Z-windows-x64.zip` (about 62 MB) from [Releases](https://github.com/mpegavi/hearclear-mods/releases/latest) and extract it.
3. **Close the game**, then copy `HearClear.dll`, `HearClear-Setup.exe` and the `HearClear-fonts` folder into the `mods` directory your loader reads (for example `Larp\mods\` or `Larp\bin\mods\`). All three belong together.
4. Run `HearClear-Setup.exe`, open the **Resources** page and install the recognition packs you want. The police pack is large (about 1.9 GB, roughly 7 GB once extracted) and takes a while.
5. Start the game. Tune the radio in a vehicle and subtitles appear as soon as somebody talks.

### Hotkeys

| Key | Action |
| --- | --- |
| `Ctrl + Shift + U` | Open the settings app |
| `Ctrl + Shift + Y` | Show / hide all subtitles |
| `Ctrl + Shift + 1` | Radio & podcasts |
| `Ctrl + Shift + 2` | Music lyrics |
| `Ctrl + Shift + 3` | NPC dialogue |
| `Ctrl + Shift + 4` | Police radio and status card |

Hotkeys only fire while the game window is in the foreground, and can be changed in the settings app.

### Troubleshooting

| Symptom | What to check |
| --- | --- |
| Hotkeys do nothing | Look for `hearclear.log` next to the DLL — no log means the loader never read that folder. |
| Channel says "installed · not loaded yet" | Toggle that channel off and on in game, or restart the game. |
| Channel loaded but no subtitles | Check the channel switch, the "show subtitles by default" option, and that the game runs windowed or borderless. |
| Resource download fails | Retry the same pack — verified parts are reused. The police pack needs plenty of free disk space. |
| ViceHook switch is on but nothing changed | Check `hearclear.log` for `game data:` / `game probe:` lines: install or update ViceHook from About (game closed), confirm the game is build 1.0.2.1 and ViceHook 0.12+, and that `game probe: anchors` has no missing radio/speech anchors. Without them HearClear falls back to fingerprints on purpose. |
| NPC lines have no number and no nearby speakers | The title bar chip should read "game data + audio fallback"; in `hearclear.log` the `npc probe:` line must say `snapshot_fresh=true` and `with_speaker` above zero. |
| Game data reports `anchors 0/10` | The anchors were taken from game build 1.0.2.1; a different build cannot match them and the probe stays off. |
| The start-up lines are missing from the log | The log rotates; the previous one is kept as `hearclear.log.old` next to it. |

### Documentation

- [Settings reference (Chinese)](docs/settings.md)
- [Release notes](docs/releases/)
- [License (GPL-3.0)](LICENSE) · [Third-party notices](THIRD_PARTY.md)

---

## 简体中文

### 它是什么

HearClear 是个跟着游戏一起起来的 GTA6（GTA VI）中文字幕 Mod：它在后台听游戏自己放的声音，把电台和播客、车里的歌、路人的对话、警频里的通话变成画面上的字幕。字幕语言可选简体中文、繁體中文、한국어、Русский（按上游语言包覆盖的频道），设置界面支持简体中文和 English。识别跑在这台机器上，音频不会上传；识别库装好以后，拔网线照样能用。

### 两种识别方式

HearClear 有两条识别路径，它们不是二选一：音频指纹一直开着，游戏数据是可选的加速路径，打开后优先尝试。

| | 语音识别：音频指纹——一直启用 | 游戏数据——可选（ViceHook） |
| --- | --- | --- |
| 怎么知道放了什么 | 通过 Windows 音频回环听游戏声音，和磁盘上的指纹库比对 | 通过 ViceHook 脚本钩子只读游戏内存，读出当前在放哪条音频和播放位置 |
| 准确度 | 很高：要多个窗口一致、并且在邻近窗口再次看到才算，所以认错很少——拿不准的句子宁肯晚一点，也不会先错一屏 | 身份级：不是比较声音像不像，相近的两句不会被认混；换句时间也按真实播放位置走 |
| 速度和 CPU | 每个窗口都要算指纹、查库、等确认 | 身份对上的窗口完全跳过指纹计算：换句更快、CPU 占用更低 |
| 额外好处 | — | 读游戏里的通缉星级，消星后警情卡及时收起 |
| 依赖 | 不需要额外组件；任何加载器都行，游戏更新后也能用 | 安装 ViceHook 0.12+、游戏为 1.0.2.1，并打开实验开关 |
| 用不了时 | — | 库里没收录、锚点对不上、探针停止或没有 ViceHook：同一个窗口照常走指纹，日志会写原因 |

默认只用音频指纹。在设置程序「关于」页装好 ViceHook，再到「频道状态 → 其它显示选项」打开「读取游戏状态（ViceHook，实验）」，就会先尝试游戏数据；从游戏数据认出来的句子照样走原来的字幕、样式和停留时间，画面上不会有区别。开关随时可以关掉。

### 语音识别：音频指纹是怎么做的

它不靠模型去猜，而是给游戏里的真实录音离线算指纹：统一重采样到 11 kHz，512 点 FFT、每 256 个采样点取一帧频谱，在人声频段用自适应阈值挑出谱峰，把相邻两个峰的频率差和时间差压成一个 32 位地标指纹。识别库就是这些指纹（一张 `fp(h, n, t)` 表加哈希索引），指纹对应哪一段录音、属于哪个 audio_id 都是确定的。

游戏里采到的音频走同一条路算出指纹，再去库里查候选。比较按时间对齐做多相位匹配，同一段音频只算一次，几个相位复用同一批候选。候选要过两道关才算数：多个窗口指向同一个 audio_id（一致性），以及这个 audio_id 在邻近窗口里被反复看到（重复见证）。过不了关的候选直接丢掉——宁可这句晚点出现，也不给一句错的。同一个 audio_id 在相邻窗口重复命中会去重，不会同一句话刷两遍。两道关互相补位：偶然撞上的哈希很难走到屏幕上，真实说出的话只要连续几个窗口都对上，很快就能锁定。

四个频道各查各的库，互不串台；警频另外做四相位和序列确认，避免把一句通报拆成几句。NPC 对白默认「补全」：音频依据不够时按对话目录推测下一句，这类句子会在前缀里标「（推测）」，不混进已确认的对白，被音频确认后标记消失、文字原地替换。想要严格就切「精确」，只显示有音频依据的句子。左右声道连续两个窗口都差超过 8 dB（多半是游戏在切音源）时，电台和歌词字幕才隐藏，免得被误触发；要等至少 1.5 秒里多次测量都恢复平衡才重新露出，单个窗口的偶然偏移不会让字幕闪一下。几路视图各认出不同录音、票数又咬得很紧时，电平高出 6 dB 以上的那一路才算数；电台和音乐还要音量高过一条很低的下限才允许新锁一条录音，背景里几乎听不见的漏音不能自己起一行字幕。

时间同样按音频来定。对话句在屏幕上停留的时长取「读完它需要的时间」和「这句语音本身的长度（字幕目录里的 cue 结束时间）」里更长的那个，说得慢的人不会让句子说到一半就消失；快句接连到来时不会堆叠，屏幕留给最新的一句，前一句退进阅读历史。NPC 的预测句被真实音频确认后，屏幕上的文字当场原地换成确认的版本，不用等下一个换句间隔，历史里也不会多出重复的一条；预测句本身从来不会当成说过的话留下来。

这些阈值固定写在代码里，不是设置项；只有立体声过滤有开关（通用 → 左右声道差异过大时隐藏）。默认值按游戏正常音量取：

| 阈值 | 默认值 |
| --- | --- |
| 左右声道失衡隐藏电台与歌词 | 连续 2 个窗口超过 8 dB 才隐藏；3 秒窗口内多次平衡测量跨满 1.5 秒才恢复 |
| 两路视图认出不同录音时的取舍 | 票数不比对方少、电平高出 6 dB 以上的那一路胜出 |
| 电台与音乐新锁一条录音的最低电平 | −52 dBFS（已在跟的录音照常续跟） |
| NPC 音量门 | 起始 −42 dBFS，续跟 −48 dBFS |
| 静音门 | −65 dBFS |
| 单句停留 / 换句最小间隔 | 朗读估计 2.4–7.0 秒；换句最小间隔 0.85–1.45 秒（警频 0.8–1.2 秒） |

### 游戏数据（可选：ViceHook）

游戏数据是第二条可选路径。需要第三方脚本钩子 [ViceHook](https://github.com/0x000NULL/vicehook)，设置程序可以帮你下载、安装和更新它。这个开关默认关闭，只在游戏 1.0.2.1（ViceHook 当前支持的版本）、ViceHook 0.12 以上、离线故事模式下工作。

**它读什么。** 游戏音频的播放身份——电台和音乐读当前槽位的 entry hash、stream id、时长和播放位置；路人对话和警频读正在播放的语音音效的 container、wave 和已播毫秒——另外读游戏里的通缉星级。探针是只读的：用 `patternFind` 找已知代码特征、用 `memRead` 读内存，不注入代码、不改内存、不调用游戏函数。

**打开后有什么变化。**
- **按身份识别，不靠像不像。** 游戏说在放资产 X，HearClear 就直接在字幕库里找 X 并锁定那一句；听起来相近的两句不会被认混，换句时间也跟着真实播放位置走。
- **命中的窗口跳过指纹计算。** 这一窗直接当作已确认，不用再做 FFT、地标哈希、查倒排表、多视图复查和多窗口等待；CPU 占用更低、字幕出现更快，警频和音乐这两个库最大的频道最明显。
- **通缉星级接进警情卡。** 消星后卡片及时收起，不用再等空闲超时；星级还在时，卡片会保留最后已知的信息（位置、载具、人物描述），不按 120 秒静默或事实寿命提前收起。
- **画面上没有别的变化。** 句子照样走原来的停留时间、历史、样式和位置预览。

**什么时候回退。** 库里没收录的音频、锚点对不上的游戏版本、探针超过 1.5 秒没更新，或者根本没装 ViceHook：同一个窗口照常交给音频指纹处理，`hearclear.log` 里会用 `game data:` / `game probe:` 行写明原因。开关随时可以关，不用重启游戏；安装或更新 ViceHook 本身需要先退出游戏。

**安装与更新。** 设置程序 → **关于** → **游戏数据（ViceHook）** → **安装 / 更新 ViceHook**。它从官方发布页取最新 `ViceHook-<版本>-windows-x64.zip`，按旁边的 `.sha256` 校验，解压后无窗口运行官方 `install.ps1 -ModsFolder <mods 目录> -Menu None -NoPrompt`，只装核心组件、不装菜单，文件放到 `HearClear.dll` 旁边以及 ViceHook 识别到的其它加载器目录。版本从 `ViceHook-installed.json` 或 `hearclear-vicehook.json` 读取，已经是最新就不会重复下载。

**怎么确认生效。** 在「频道状态 → 其它显示选项」打开「读取游戏状态（ViceHook）」后启动游戏，看 `hearclear.log`：正常会看到 `game data: ViceHook <版本> detected (game ...); wanted stars script registered, audio probe started` 和 `game probe: anchors <n>/<total> (radio=true, speech=true)`，有声音时还会出现 `game probe: radio entry=...` / `game probe: speech container=...`。如果看到 `ViceHook.dll not loaded`、`memory exports unavailable` 或 `no usable anchors`，说明探针没起来，正在走音频指纹。ViceHook 本身可以用它自带的 `install.bat -Uninstall` 卸载。

### 表现形式

歌词可以滚动也可以只留一行，当前行亮一点、前后两句淡一点。电台说得快的时候会把上一句留在屏幕上，回头看不用重播。路人对话带上说话人的名字作前缀（字幕库没给名字时显示「路人：」）。

警情卡跟着警频走：每通报一次，右边的信息板就更新一次——地点、车辆、涉案人员长什么样、警力怎么调度。同一个人被说过两次只留一条，过期信息会改写成「最后已知载具」，不会被当成现在的情况。

卡头用游戏里的语气色写当前状态（目视追捕暖橙、区域警戒琥珀、过期灰蓝），后面跟一行小字副标题（「目标特征未知」）；右上角是「更新于 N 秒前」，只有真的有时效的行（现场、警力、追踪）才带自己的时间。内容超出卡高时会折叠分页：底部写「第 x/y 页 · 还有 N 条情报」+ 页码点，每 6 秒轮换一页，不会永远看不到。重大事件过期后收成标题下一行灰蓝小字「此前 · …」；只剩它一条时整张卡变成「重大事件 · 已归档」，停几秒后自动收起——追捕结束的摘要同样会收起。

下面的警频字幕条是同一个风格：正在播的那一条是块式（左侧一条标签色竖线、说话人独占一行、正文缩进到竖线右侧），旧行是「说话人：正文」的内联灰字；新一句进来时，刚才那条斜左上滑进旧行位置，不会硬跳。说话人标签默认用设置里的「标题/标签」颜色，也可以在设置里打开「按角色着色」，让调度中心／空中支援／地面警员／军方各用一色。

打开游戏数据后，每个对话组各自从 1 开始编号（`路人¹`、`路人²`），同一个人在整个会话里保持同一个组内编号；主对话显示当前句和同一场对话里所有正在说的人，附近其他对话最多 3 组、按距离由近到远排在主对话上方。正在说的句子点亮；刚说完的句子会按朗读时间停留一会儿再压暗，保证看得清。每组显示几句由 NPC 区域高度决定，高度不够时优先保留主对话组；还有人在说话但被高度挤掉的组（或主对话组）会在小标题上显示 `+N 人`，被挤出显示区的行会淡出而不是瞬间消失；新句淡入、亮度变化和上下位移都有平滑过渡。`npc probe:` 日志会记录每组活跃/候选句数、实际显示句数和隐藏的活跃句数，方便从 `hearclear.log` 核对高度裁切。设置程序顶栏常驻一行「识别方式：…」，任何页面都能一眼看出现在走的是游戏数据还是音频指纹。

样式由你定。字体、字号、颜色、透明度、字距、显示哪种语言（译文优先／仅显示原文／双语，选项跟着「数据库语言」变化）都能按区域分开设置。位置预览里可以把每个区域直接拖到想要的地方，靠近边缘或中线会自动对齐，而且看到的就是游戏里的实际渲染效果。

设置程序同一时间只允许开一个窗口：再次打开会把已开的窗口调到前面，不会多开。设置程序界面支持简体中文和 English（也可以跟随系统）；字幕语言可以选上游语言包：简体中文和繁體中文覆盖四个频道，한국어 覆盖电台、NPC 对白和警频，Русский 目前只有电台的部分译文；没有译文的频道会显示原文。界面语言在「通用 → 语言」里选，字幕语言在同一区域选择，旁边会标出各频道的覆盖情况。

### 更新

更新在设置程序里一键完成：识别库、字幕文字、程序本体都能在线更新，下载后按大小和 sha256 校验再安装；警频播报还有小体积的补丁。装好之后拔网线照常用。

字幕画在透明层上，不抢键盘；每个频道都有快捷键，一键静音。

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
- 警情卡外观可选「常驻文字卡（静态）」或「动态状态卡」（含 30 秒无更新自动收起、淡入淡出与位置阻尼、通缉描边与脉冲等；警情卡与警频一起切换，动态外观下警频固定最多 3 行）；两种外观共用「位置预览」里警情卡的位置。

### 显示与操作

- 四个频道可以单独开关、设置快捷键和默认显示状态。
- 字幕可按区域分别设置字体、字号、颜色、不透明度、字间距、字幕显示方式（译文优先／仅显示原文／双语，选项跟着「数据库语言」变化）；时间偏移只在配置里调整。
- 在设置程序的「位置预览」页可以预览并拖动、缩放各个字幕区域；`hud-layout.json` 布局文件仍可在配置里启用（`use_custom_layout` / `hud_layout_file`）。
- 字幕以透明覆盖层绘制，不会抢走游戏焦点。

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

## 发布包说明

每次发布有两类东西：一个是**程序安装包**，直接下载解压即可；另一类是**字幕库和更新包**，由设置程序在线下载安装。

### 程序安装包

`HearClear-vX.Y.Z-windows-x64.zip`（约 62 MB），在 [Releases](https://github.com/mpegavi/hearclear-mods/releases/latest) 下载。里面包含：

| 文件 | 作用 |
| --- | --- |
| `HearClear.dll` | Mod 本体，随游戏启动，负责识别音频并显示字幕 |
| `HearClear-Setup.exe` | 设置程序：改样式、调位置、下载和更新字幕库、检查程序新版本 |
| `HearClear-fonts\` | 随包提供的字幕字体，和插件放在同一目录即可，不需要安装到系统 |
| `hearclear.example.json`、`hud-layout.example.json` | 默认设置与布局示例，可供参考 |
| `LICENSE`、`THIRD_PARTY.md`、`licenses\` | 许可与第三方说明 |

安装包里**不包含字幕库**，第一次使用需要在设置程序里下载。

### 字幕库与更新包

在设置程序的「资源下载」页选择安装，可任意组合：

| 包 | 下载大小（约） | 是什么 |
| --- | ---: | --- |
| 电台与播客 | 35 MB | 电台、新闻、广告和播客对白的识别库 |
| 音乐歌词 | 48 MB | 歌曲歌词识别库，和电台与播客识别库互相独立；剧情任务歌曲的识别数据也在识别库里（需要音乐库带 `mission-lyrics.json`，独立数据库发行版的 Music 包目前不含该文件） |
| NPC 对白 | 79 MB | 路人、剧情人物和电话对白的识别库 |
| 警频播报 | 1.87 GB | 警用频道语音与警情资料库；装完要解包并建立识别索引，耗时较长，需要额外预留临时空间 |
| 警频播报增量补丁 | 随发布变化 | 只升级警频播报识别库的小补丁（不是程序更新），必须已有或同批安装警频播报完整库，不能单独使用 |
| 字幕语言包 | 随更新变化 | 只更新当前语言的字幕文字，不含音频指纹或识别数据，不用重新下载识别库；勾选时会自动带上对应识别库的安装/更新 |

四个识别库各自独立，可以只装需要的，也可以全装（全部安装后约占 12 GB）。上游语言包当前提供简体中文、繁體中文（四个频道齐全）、한국어（电台、NPC 对白、警频；音乐歌词暂无）和 Русский（目前只有电台且只翻译了部分条目）；没有译文的频道会显示原文。设置程序界面本身可以在「通用 → 语言」里选简体中文或 English（也可跟随系统）。剧情歌曲需要含剧情识别数据的音乐库，并配合字幕语言包补齐文字；仅更新字幕语言包不会让不含 `mission-lyrics.json` 的旧音乐库获得剧情歌曲识别。字幕与识别资源由设置程序在线下载并校验完整性，版权归原权利人所有，详见 [THIRD_PARTY.md](THIRD_PARTY.md)。

## 安装要点

1. 确认系统是 64 位 Windows 11（内部版本 20348 或更高），游戏通过一个支持 `mods` 文件夹的加载器启动（DelusionFix／LARP 或其他兼容加载器），并且用**窗口化**或**无边框窗口**模式运行。
2. 打开 [Releases](https://github.com/mpegavi/hearclear-mods/releases/latest)，下载最新的 `HearClear-vX.Y.Z-windows-x64.zip` 并解压。
3. **先退出游戏**，把解压出来的 `HearClear.dll`、`HearClear-Setup.exe` 和 `HearClear-fonts` 文件夹一起放进加载器会读取的 `mods` 目录。常见位置：
   - DelusionFix／LARP：`Larp\mods\` 或 `Larp\bin\mods\`（也可以放到 `%LOCALAPPDATA%\larp\mods\`）
   - 使用 `DF\mods\` 结构的 DelusionFix 整合包：对应的 `DF\mods\`
   - 其他 Mod 加载器：它自己的 `mods` 文件夹

   三个项目必须放在同一个目录里。HearClear 会以自己所在的目录作为根目录保存设置、日志和字幕库，所以设置程序也要和 `HearClear.dll` 放在一起。
4. 双击 `HearClear-Setup.exe`，切到 **「资源下载」** 页。打开后会自动检查最新版本（也可以点 **「检查更新」** 重新查）；勾选需要的字幕库，点 **「下载并安装所选」**，在确认框里核对安装顺序和目录。
5. 等下载、校验和安装完成。警频播报识别库要从完整包解出约 7 GB 并建立索引，耗时较久，**建议预留 15 GB 空间**；装完后启动游戏，进入车辆并打开电台，有对白或歌词时字幕就会出现在画面上。

首次运行后，Mod 目录（例如 `Larp\mods`）大致如下：

```text
Larp\mods\
├─ HearClear.dll              插件本体
├─ HearClear-Setup.exe        设置与资源安装程序
├─ HearClear-fonts\           随包提供的字幕字体
├─ GameSub\                   已安装的字幕库与识别索引
├─ HearClear-downloads\       下载缓存（校验通过后可删除）
├─ hearclear.json             用户设置
├─ hud-layout.json            可选的自定义字幕布局
└─ hearclear.log              运行日志
```

## 使用

### 快捷键

快捷键仅在游戏窗口处于前台时生效，可以在设置里修改。

| 快捷键 | 功能 |
| --- | --- |
| `Ctrl + Shift + U` | 打开设置程序 |
| `Ctrl + Shift + Y` | 显示／隐藏全部字幕 |
| `Ctrl + Shift + 1` | 显示／隐藏电台与播客字幕 |
| `Ctrl + Shift + 2` | 显示／隐藏音乐歌词 |
| `Ctrl + Shift + 3` | 显示／隐藏 NPC 对白 |
| `Ctrl + Shift + 4` | 显示／隐藏警频播报与警情卡 |

### 设置程序

双击 `HearClear-Setup.exe`，或者在游戏内按 `Ctrl + Shift + U` 打开。设置分为八个页面：

- **通用**：界面语言（跟随系统／简体中文／English）、数据库语言（简体中文、繁體中文、한국어、Русский，选择时会提示各频道覆盖情况）、默认显示开关、字幕显示方式（译文优先／仅显示原文／双语，选项跟着「数据库语言」变化）、资源目录与全局快捷键。
- **频道状态**：四个频道各自的开关、快捷键，以及资源状态和游戏内状态（未安装、已安装 · 待加载、已加载、加载失败、显示中）。
- **字体与字幕**：每个区域的字体和字间距，四个频道各自的字幕显示方式（译文优先／仅显示原文／双语），以及歌词样式；时间微调（`offset_ms`，−5000 至 5000 毫秒）只在配置里调整。
- **配色与字号**：每个区域的颜色、不透明度和字号（含警频播报与警情卡的小字）；「放不下时自动缩字」（`fit_text`）只在配置里调整。
- **警频与警情**：警频显示模式（仅播报／播报＋警情卡／仅警情卡）、警情卡外观（常驻文字卡／动态状态卡）、播报条数、警情卡宽度（260–420 像素）；卡片宽度只作用于常驻文字卡。
- **位置预览**：Windows 上用真实的 HUD 渲染器画出字幕、歌词、警情卡的实际样子；拖动即可移动、拖边改大小，靠近边缘或中线会自动吸附并显示参考线，空格切换选区、方向键微调，可一键「重置位置与大小」，也可全屏预览。
- **资源下载**：一张表列出四个频道，每行左边是识别库（音频指纹）、右边是当前语言的字幕文字；勾选一行即安装这一行需要的内容，进度、下载大小与安装状态都在同一屏里；警频播报的增量补丁在需要时自动使用（不用手动选择）。
- **关于**：版本信息、内置语音库版本、功能分组说明、快捷键一览、许可与致谢，以及「检查新版本」——自动下载、校验并替换程序本体。

修改后点 **「保存设置」**，显示样式和快捷键会在游戏内立即生效。更换数据库语言或资源目录后需要重启游戏。

完整设置项与 JSON 键对照见 [docs/settings.md](docs/settings.md)。

### Mod 是怎么加载的

- HearClear 是一个普通的 Windows x64 DLL Mod。加载器启动游戏时会扫描 `mods` 目录，把里面的 `.dll`／`.asi` 依次加载；HearClear 被加载后会在后台启动自己的线程，开始采集音频、绘制字幕并响应快捷键。
- 不需要安装额外的运行库、脚本钩子或代理 DLL，也不需要修改游戏文件；不加载这个 `mods` 目录的话，Mod 不会被启动，快捷键也不会有反应。
- 支持多个 `mods` 目录的加载器（例如 LARP 会同时查看 `Larp\mods\`、`Larp\bin\mods\` 和 `%LOCALAPPDATA%\larp\mods\`）都可以用，只要把文件放进其中一个能被读到的目录，并保持 `HearClear.dll`、`HearClear-Setup.exe` 和 `HearClear-fonts` 在一起。
- 不确定加载器看哪个目录时，启动一次游戏，看目录里有没有出现 `hearclear.log`：出现了就说明 Mod 已经被加载。

### 使用小贴士

- 只有字幕库里收录过的声音才会出字幕；没收录的音频不会显示，也不会自动补全。
- 有电台对白但没有歌词是正常的：电台与播客和音乐歌词是两个独立的识别库，可以在「频道状态」分别确认是否加载。
- 勾选「减少歌词动态效果」可以关闭滚动、扫亮等歌词动画。
- 第一次打开某个频道时如果显示「已安装 · 待加载」，在游戏里把该频道关掉再打开一次即可。

## 更新要点

### 更新程序本身

- **自动更新**：打开设置程序，在 **「关于」** 页点 **「检查新版本」**。发现有新版本后会从公开更新源下载安装包，校验大小和摘要后自动替换。
- **手动更新**：退出游戏，从 [Releases](https://github.com/mpegavi/hearclear-mods/releases/latest) 下载新版 `HearClear-vX.Y.Z-windows-x64.zip` 并解压，用新的 `HearClear.dll`、`HearClear-Setup.exe` 和 `HearClear-fonts` 覆盖 Mod 目录里的同名项目，再启动游戏。
- 更新程序不会动已经安装的字幕库，`hearclear.json` 设置和 `hud-layout.json` 布局也会保留。

### 更新字幕库

在设置程序 **「资源下载」** 页，打开后会自动检查最新版本（也可点 **「检查更新」**）。列表按真实资源关系分三层：**① 识别库**（电台与播客、音乐歌词、NPC 对白、警频播报，四个频道各自独立）→ **② 警频播报增量补丁**（只升级警频识别库）→ **③ 字幕语言包**（只换当前语言的字幕文字，需要的识别库会一起安装）：

- 每行左侧是复选框，右侧写着当前状态和该包的上传日期：`已安装 2026.12.7 · 可更新到 2026.12.20 · 1.24 GB · 上传 2026-12-20` 表示可更新；`已安装 2026.12.20 · 已是最新 · 上传 2026-12-20` 的库没有可下载的内容，会自动取消勾选并停用。识别库和警频补丁的日期来自发布页；字幕语言包的日期来自翻译仓库最新发布（索引本身不带日期，拿不到时只省略日期）。
- 识别库是各频道的基础，四个库互不依赖，可以只装需要的或单独更新；没装识别库的频道不会因为装了字幕语言包而获得识别能力。
- 勾选要安装或更新的资源后，进度条下方会显示 `已选 N 项 · 约 X GB`；点 **「下载并安装所选」**，确认框会按实际执行顺序列出编号清单（识别库 → 警频播报增量补丁 → 字幕语言包）。
- 装好的项目会自动取消勾选，右侧状态随即改成已安装的版本。
- 更新失败或校验不通过时，旧库不会被破坏，可以重新勾选再试；已经下载并通过校验的部分会复用，失败详情会留在状态区。
- **警频播报增量补丁**只改警频播报识别库里的部分内容，不是程序更新，也不是字幕语言包；必须配合警频播报完整识别库使用（同批勾选也可以），且底库版本要与补丁基线一致。如果还没装，把「警频播报」一起勾上即可。
- **字幕语言包（简体中文／繁體中文／한국어／Русский）**只替换当前语言的字幕文字，不用重新下载识别库。勾选它时，如果对应识别库还没安装或需要更新，会自动把所需识别库一并勾选并安装（确认框里会列出）；状态行按频道分组列出 `可更新 / 需先更新库 / 未安装 / 已是最新`。识别库已经是最新时，字幕包会自动选用当前识别库可用的版本，暂时没有对应字幕更新的频道会保持原有字幕，正常安装其余频道即可。
- **剧情歌曲**需要含 `mission-lyrics.json` 的音乐识别库（完整版内置）；字幕语言包只提供剧情歌词文字，不含识别数据，所以当前音乐库若注明「不含剧情歌曲」，仅更新字幕语言包无法补齐，状态区会提示先更新音乐识别库或说明现有数据库包暂不含剧情识别数据。
- 安装完成后，回到游戏里把对应频道关掉再打开就会加载新内容（刚装完警频播报识别库的建议重启游戏）。

## 故障排查

| 现象 | 处理 |
| --- | --- |
| 按快捷键没有反应 | 先看 Mod 目录里有没有 `hearclear.log`：没有的话说明加载器没有读取这个目录，把三个文件移到加载器实际读取的 `mods` 目录；有日志的话切回游戏窗口再按一次，仍无效时在设置里换个快捷键。 |
| 频道显示「已安装 · 待加载」 | 在游戏里关掉该频道再重新打开；刚换过资源目录或数据库语言的话需要重启游戏。 |
| 频道显示「已加载」但没有字幕 | 检查频道开关和「默认显示字幕」；确认游戏处于窗口化或无边框窗口模式；先用有人说话的电台测试。没收录的声音不会出字幕。 |
| 有电台对白但没有歌词 | 电台与播客和音乐歌词是两个独立的识别库，在「频道状态」分别看一下是否已加载；只有收录的歌曲才会显示歌词。 |
| 资源下载失败 | 重新勾选同一个包继续下载，已校验过的部分会复用；同时检查磁盘剩余空间，警频播报识别库需要额外解压空间。 |
| 打开 ViceHook 开关后没有变化 | 看 `hearclear.log` 里的 `game data:` / `game probe:` 行：先在关于页安装或更新 ViceHook（先退出游戏），确认游戏是 1.0.2.1、ViceHook 0.12 以上，并且 `game probe: anchors` 里电台/语音锚点没有缺失；缺失时 HearClear 会按设计退回指纹识别。 |
| 路人字幕没有编号、也没有附近说话人 | 顶栏标签应显示「识别方式：游戏数据 + 声音识别回退」；`hearclear.log` 的 `npc probe:` 行必须是 `snapshot_fresh=true` 且 `with_speaker` 大于 0。 |
| 游戏数据报 `anchors 0/10` | 锚点取自游戏 1.0.2.1，其它版本匹配不上，探针不会启动。 |
| 日志开头的行不见了 | 日志会轮转，上一份完整日志留在同目录的 `hearclear.log.old`。 |
| 字幕语言包有频道没有更新 | 该频道的字幕包暂时没有适配当前识别库的版本，安装器会跳过它并保留已有字幕，其余频道正常更新。先确认对应识别库已安装并更新到最新（勾选字幕语言包时会自动带上），之后点「检查更新」再试即可。 |
| 音乐歌词显示「不含剧情歌曲」 | 剧情歌曲的识别数据在音乐识别库（`mission-lyrics.json`）里，不在字幕语言包里。若状态区提示有新版音乐识别库，先勾选「音乐歌词」更新识别库，再用字幕语言包补齐歌词文字；若提示现有数据库包不含剧情识别数据，只能等待发布带剧情数据的识别库，单独更新字幕语言包不会生效。 |
| 「检查新版本」失败 | 确认网络能访问公开更新源（`raw.githubusercontent.com` 或其镜像）；稍后重试，或按上面「手动更新」下载替换。 |
| 加载失败或行为异常 | 用记事本打开 Mod 目录里的 `hearclear.log`。看到 `WASAPI process loopback ready` 表示音频采集已启动，看到 `resource ready` 表示字幕库已打开。反馈问题时请附上日志最后约 20 行，并说明涉及的频道。 |

## 卸载

1. 退出游戏。
2. 把 `HearClear.dll`、`HearClear-Setup.exe` 和 `HearClear-fonts` 移出 Mod 目录。
3. 需要释放空间时，可以删除 `GameSub`（字幕库与索引）和 `HearClear-downloads`（下载缓存）。删除前确认这些文件夹没有被其他工具共用。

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

构建产物是 `target/release/hearclear.dll` 和 `target/release/hearclear-setup.exe`。音频采集、覆盖层和插件入口等 Windows 专用代码只在 Windows 上编译。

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
