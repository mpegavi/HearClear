# 第三方源码与格式

频谱地标检测器参考 Veyra-LocalizationPlus 的 GameSub 实现，包括其中的 audfprint 峰值筛选、峰值配对和哈希编码。GameSub 的相关参考实现采用 GPL-3.0，audfprint 的 MIT 版权和许可证见 [audfprint-MIT.txt](licenses/audfprint-MIT.txt)。

电台节目的录音哈希索引（`src/audio_rpf.rs`：读游戏 `audio.rpf` 的 bank / entry / sound 三张元数据表、按 stream / 时长 / 波形对到电台库，并读取上游格式的 `recordings.v1.json`）移植自 LeonidaSub 的 `leonida-pack`（`index_radio.rs` 与 `index_radio/metadata.rs`）。LeonidaSub 采用 MIT License，版权和许可证见 [leonidasub-MIT.txt](licenses/leonidasub-MIT.txt)。

DelusionFix / LARP 源码用于核对原生 Mod 的 DLL 加载方式，GHST Trainer 用于核对 Windows 透明覆盖窗口的用法。HearClear 使用 Windows API 绘制覆盖层和采集游戏音频。

HUD 布局的文件格式、基准尺寸与坐标换算参考 Veyra-LocalizationPlus 的布局编辑器、`VideoOverlayLayer.qml` 和 `GameSubCaption.qml`。Mod 可直接读取原版编辑器导出的布局。

警频 DCT 模板的解码、元数据读取和识别流程参考 Veyra-LocalizationPlus。字幕与指纹库由安装器从上游发布页下载，版权归原权利人。

随包分发的思源黑体为 Adobe Source Han Sans 2.005R 简体中文 Regular 和 Medium。Roboto Condensed 为 Roboto 3.008 的 Regular、Medium 和 Italic。字体以 SIL Open Font License 1.1 原样分发。[思源黑体许可](HearClear-fonts/OFL-SourceHanSans.txt) · [Roboto Condensed 许可](HearClear-fonts/OFL-RobotoCondensed.txt)
