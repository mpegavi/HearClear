// Settings launcher UI language. The DOM is translated in place: Chinese is the
// source language, English comes from `locales/en.ts`. Original texts are kept
// per node/attribute so switching back restores Chinese without a full reload.
import en from './locales/en'
import { uiLanguageFromSettings } from './languages'

export type UiLanguage = 'zh-Hans' | 'en'

let current: UiLanguage = 'zh-Hans'
interface Memory {
  zh: string
  shown: string
}
const originals = new WeakMap<Node, Memory>()
const attrOriginals = new WeakMap<Element, Map<string, Memory>>()
let observer: MutationObserver | null = null
let queued = false

/// 一些动态拼接的界面片段（版本号、状态行等）按短语替换；较长的放前面。
const FRAGMENTS: [string, string][] = [
  ['繁体中文优先', 'Traditional Chinese first'],
  ['韩语优先', 'Korean first'],
  ['俄语优先', 'Russian first'],
  ['中文优先', 'Chinese first'],
  ['双语（繁体中文 + 原文）', 'Bilingual (Traditional Chinese + original)'],
  ['双语（韩语 + 原文）', 'Bilingual (Korean + original)'],
  ['双语（俄语 + 原文）', 'Bilingual (Russian + original)'],
  ['双语（中文 + 原文）', 'Bilingual (Chinese + original)'],
  ['跟随全局（', 'Follow global ('],
  ['当前识别方式：', 'Recognition method: '],
  ['当前路径：', 'Current path: '],
  ['识别路径：游戏内获取', 'Recognition path: in-game data'],
  ['识别路径：声纹回退', 'Recognition path: voiceprint fallback'],
  ['识别路径：声纹识别', 'Recognition path: voiceprint'],
  ['识别路径：没有字幕', 'Recognition path: no subtitles'],
  ['全部频道走声纹识别（不读取游戏数据）', 'all channels use voiceprint (no game data is read)'],
  ['探针锚点 ', 'Anchors '],
  [' · 电台 ', ' · radio '],
  [' 对白 ', ' speech '],
  [' 通缉 ', ' wanted '],
  ['组件版本 ViceHook ', 'Component version ViceHook '],
  ['游戏构建 ', 'Game build '],
  ['电台/音乐', 'radio/music'],
  ['NPC/警频', 'NPC/police'],
  ['通缉星级', 'wanted level'],
  [' → 游戏内获取', ' → in-game data'],
  [' → 声纹回退', ' → voiceprint fallback'],
  [' → 没有字幕', ' → no subtitles'],
  ['提示：', 'Note: '],
  ['识别方式：游戏内获取 + 声纹回退', 'Mode: in-game data + voiceprint fallback'],
  ['识别方式：游戏内获取（部分）+ 声纹', 'Mode: in-game data (partial) + voiceprint'],
  ['识别方式：游戏内获取（待游戏内确认）', 'Mode: in-game data (confirm in game)'],
  ['识别方式：声纹识别（游戏内获取不可用）', 'Mode: voiceprint (in-game data unavailable)'],
  ['识别方式：只用游戏内获取（未安装组件）', 'Mode: in-game data only (component missing)'],
  ['识别方式：声纹识别（未安装组件）', 'Mode: voiceprint (component missing)'],
  ['识别方式：只用游戏内获取（组件需更新）', 'Mode: in-game data only (component needs update)'],
  ['识别方式：声纹识别（组件需更新）', 'Mode: voiceprint (component needs update)'],
  ['识别方式：只用游戏内获取（组件未加载）', 'Mode: in-game data only (component not loaded)'],
  ['识别方式：声纹识别（组件未加载）', 'Mode: voiceprint (component not loaded)'],
  ['识别方式：只用游戏内获取（组件不兼容）', 'Mode: in-game data only (component incompatible)'],
  ['识别方式：声纹识别（组件不兼容）', 'Mode: voiceprint (component incompatible)'],
  ['识别方式：只用游戏内获取（部分锚点）', 'Mode: in-game data only (partial anchors)'],
  ['识别方式：只用游戏内获取（锚点不可用）', 'Mode: in-game data only (anchors unusable)'],
  ['识别方式：声纹识别（锚点不可用）', 'Mode: voiceprint (anchors unusable)'],
  ['识别方式：只用游戏内获取（无锚点）', 'Mode: in-game data only (no anchors)'],
  ['识别方式：声纹识别（无锚点）', 'Mode: voiceprint (no anchors)'],
  ['识别方式：只用游戏内获取（待确认）', 'Mode: in-game data only (confirm in game)'],
  ['识别方式：游戏内获取（待确认）', 'Mode: in-game data (confirm in game)'],
  ['识别方式：只用游戏内获取', 'Mode: in-game data only'],
  ['识别方式：声纹识别', 'Mode: voiceprint'],
  ['只用游戏内获取（还没安装游戏内获取组件，不会有字幕）', 'In-game data only (the in-game component is not installed; no subtitles)'],
  ['只用游戏内获取（游戏内获取组件不兼容，需要更新；不会有字幕）', 'In-game data only (the in-game component is incompatible; update it; no subtitles)'],
  ['只用游戏内获取（游戏内获取组件在游戏里没有加载）', 'In-game data only (the in-game component was not loaded in game)'],
  ['只用游戏内获取（组件已加载，但没匹配到音频锚点；不会有字幕）', 'In-game data only (component loaded, but no audio anchors matched; no subtitles)'],
  ['只用游戏内获取（组件已加载，但音频锚点不可用：锚点 ', 'In-game data only (component loaded, but the audio anchors are unusable: anchors '],
  ['只用游戏内获取（音频锚点已对上 ', 'In-game data only (audio anchors matched '],
  ['）；不回退声纹识别', '); voiceprint fallback is off'],
  ['只用游戏内获取（部分锚点 ', 'In-game data only (partial anchors '],
  ['）；没有锚点的音频不会有字幕', '); audio without anchors shows no subtitles'],
  ['只用游戏内获取；进一次游戏后确认是否生效', 'in-game data only; start the game once to confirm it works'],
  [' 项未保存', ' unsaved'],
  ['识别方式：', 'Mode: '],
  ['游戏内获取可用：音频锚点已对上（', 'In-game data available: audio anchors matched ('],
  ['）；对不上时回退声纹识别', '); falls back to voiceprint when it does not match'],
  ['游戏内获取部分可用：音频锚点 ', 'In-game data partially available: audio anchors '],
  ['；其余回退声纹识别', '; the rest falls back to voiceprint'],
  ['声纹识别（游戏内获取组件已加载，但音频锚点不可用：锚点 ', 'Voiceprint (in-game component loaded, but the audio anchors are unusable: anchors '],
  ['声纹识别（游戏内获取组件已加载，但没匹配到音频锚点）', 'Voiceprint (in-game component loaded, but no audio anchors matched)'],
  ['游戏内获取优先，对不上时回退声纹识别', 'in-game data first, falling back to voiceprint'],
  ['游戏内获取优先；进一次游戏后确认是否生效', 'in-game data first; start the game once to confirm it works'],
  ['声纹识别（声纹库）', 'voiceprint (voiceprint library)'],
  ['声纹识别（游戏内获取组件在游戏里没有加载）', 'voiceprint (the in-game component was not loaded in game)'],
  ['声纹识别（游戏内获取组件不兼容，需要更新）', 'voiceprint (the in-game component is incompatible; update it)'],
  ['声纹识别（还没安装游戏内获取组件）', 'voiceprint (the in-game component is not installed)'],
  ['ViceHook：未安装（可在「关于」页安装）', 'ViceHook: not installed (install it from the About page)'],
  ['：导出齐全（', ': exports OK ('],
  [' 个导出）', ' exports)'],
  ['：缺少导出 ', ': missing exports '],
  ['（版本太旧或被裁剪，请到「关于」页更新）', ' (version too old or trimmed; update it from the About page)'],
  ['已打开，但没有找到 ViceHook.dll —— 装好并让 Mod 加载器加载它之后，游戏内获取才会生效；可在「关于」页安装。', 'Enabled, but ViceHook.dll was not found — in-game data works only after it is installed and loaded by your mod loader; install it from the About page.'],
  ['已打开，但 ViceHook 不兼容：缺少 ', 'Enabled, but ViceHook is incompatible: missing '],
  [' —— 版本太旧或被裁剪，请到「关于」页更新。', ' — version too old or trimmed; update it from the About page.'],
  ['已打开，但上一次游戏里的验证没有通过：', 'Enabled, but the last in-game check failed: '],
  ['ViceHook 文件与导出检查通过；启动一次游戏后，这里会显示游戏内的验证结果。', 'ViceHook file and exports check passed; start the game once to see the in-game verification result here.'],
  ['导出检查：齐全（', 'Export check: OK ('],
  [' 个导出）', ' exports)'],
  ['导出检查：不通过', 'Export check: failed'],
  [' —— 缺少 ', ' — missing '],
  ['（需要 ViceHook 0.12 或更高，请更新）', ' (needs ViceHook 0.12 or newer; please update)'],
  ['已打开。', 'Enabled. '],
  ['游戏内验证：还没有记录 —— 启动一次游戏就能确认 ViceHook 是否真的被加载。', 'In-game check: no record yet — start the game once to confirm ViceHook is really loaded.'],
  ['未加载 —— 游戏进程里没有 ViceHook.dll，检查 Mod 加载器是否加载了 mods 目录', 'not loaded — no ViceHook.dll in the game process; check that your mod loader loads the mods folder'],
  ['不兼容 —— ViceHook 缺少需要的导出函数，版本太老', 'incompatible — ViceHook is missing required exports; the version is too old'],
  ['正在等待 ViceHook.dll 被加载', 'waiting for ViceHook.dll to be loaded'],
  ['未启用（设置里没打开「从游戏里直接读取」）', 'not enabled (the "Read directly from the game" switch is off)'],
  ['已连接 —— 游戏内获取可用', 'connected — in-game data is available'],
  ['游戏内验证：', 'In-game check: '],
  [' · 数据库语言 ', ' · Subtitle language '],
  [' · 设置', ' · Settings'],
  ['数据库语言：', 'Subtitle language: '],
  ['内置识别库', 'Bundled library'],
  ['已安装', 'Installed'],
  ['未安装', 'Not installed'],
  ['可更新到', 'update available: '],
  ['已是最新', 'Up to date'],
  ['版本未知', 'version unknown'],
  ['版本 ', 'Version '],
  ['上传 ', 'uploaded '],
  ['项 · 约', 'items · about'],
  ['正在检查更新', 'Checking for updates'],
  ['游戏内：', 'In game: '],
  ['当前为默认色', 'Default color'],
  ['留空使用默认值', 'Empty uses default'],
  ['留空即跟随默认', 'Empty follows default'],
  ['当前版本', 'Current version'],
  ['跟随系统', 'Follow system'],
  ['正在下载', 'Downloading'],
  ['正在展开', 'Extracting'],
  ['已取消', 'Cancelled'],
  ['下载失败', 'Download failed'],
  ['校验失败', 'Verification failed'],
  ['配置格式有误', 'Invalid configuration'],
  ['无法创建目录', 'Cannot create folder'],
  ['无法创建下载目录', 'Cannot create download folder'],
  ['无法创建临时目录', 'Cannot create temp folder'],
  ['磁盘空间不足', 'Not enough disk space'],
  ['安装完成', 'Installation complete'],
  ['正在安装', 'Installing'],
  ['发布源连不上', 'Update source unreachable'],
  ['可安装与可更新的资源', 'Packs to install or update'],
  ['每一行是一个频道：左边是识别库（音频识别数据），右边是当前语言的字幕。勾选一行＝这一行需要的都装上。', 'Each row is a channel: the library (audio fingerprints) on the left and the subtitles for the current language on the right. Ticking a row installs everything that row needs.'],
  ['上次检查 ', 'Last checked '],
  ['已检查：识别库 ', 'Checked: library '],
  [' · 字幕语言包 ', ' · subtitle pack '],
  ['请勾选要安装或更新的频道', 'Tick the channels to install or update'],
  ['安装顺序：识别库 → 字幕语言包', 'Install order: library → subtitle pack'],
  ['需先更新识别库', 'Update library first'],
  ['字幕（', 'Subtitles ('],
  ['修订 ', 'rev '],
  ['可更新到 ', 'update available: '],
  ['可更新', 'Update available'],
  ['可安装', 'Install'],
  ['已是最新', 'Up to date'],
  ['已安装', 'Installed'],
  ['未安装', 'Not installed'],
  ['识别库', 'Library'],
  ['频道', 'Channel'],
]

export function translateErrorText(text: string): string {
  if (current !== 'en') return text
  let out = translateString(text)
  const rules: [RegExp, string][] = [
    [/^配置格式有误：/, 'Invalid settings format: '],
    [/^无法创建目录：/, 'Cannot create folder: '],
    [/^下载失败：\n?/, 'Download failed\n'],
    [/^校验失败：期望 ([^，]+)，实际 ([^，]+)，已丢弃。$/, 'Verification failed: expected $1, got $2; file discarded.'],
    [/^已取消。?$/, 'Cancelled.'],
    [/^更新源都连不上：/, 'Cannot reach any update source: '],
    [/^检查 ViceHook 最新版本失败：/, 'Failed to check the latest ViceHook version: '],
    [/^读取 ViceHook 校验值失败：/, 'Failed to read the ViceHook checksum: '],
    [/^ViceHook ([^ ]+) 的校验文件内容读不懂。$/, 'Cannot read the checksum file for ViceHook $1.'],
    [/^ViceHook 校验失败：期望 ([^，]+)，实际 ([^，]+)，已丢弃下载文件。$/, 'ViceHook checksum failed: expected $1, got $2; download discarded.'],
    [/^ViceHook 安装器失败（退出码 ([^）]+)）。/, 'ViceHook installer failed (exit code $1).'],
    [/^ViceHook 安装器已结束，但 mods 目录里没有找到 ViceHook\.dll。/, 'The ViceHook installer finished but ViceHook.dll was not found in the mods folder.'],
    [/^ViceHook 是 Windows 组件，只能在 Windows 上安装。$/, 'ViceHook is a Windows component and can only be installed on Windows.'],
    [/^下载 ViceHook 失败（curl 退出码 ([^）]+)）。$/, 'Failed to download ViceHook (curl exit code $1).'],
    [/^无法运行 ViceHook 安装器：/, 'Cannot run the ViceHook installer: '],
    [/^ViceHook 安装器超时，已终止。$/, 'The ViceHook installer timed out and was stopped.'],
    [/^ViceHook 安装包里没有 install\.ps1，无法安装。$/, 'The ViceHook package has no install.ps1.'],
    [/^请勾选要安装或更新的频道$/, 'Tick the channels you want to install or update.'],
    [/^请先关闭游戏$/, 'Close the game first.'],
    [/^无法获取所选目录的本地路径。$/, 'Cannot read the local path of the selected folder.'],
    [/^文件选择窗口只在 Windows 上可用，请直接填写路径。$/, 'The file picker is only available on Windows; type the path directly.'],
    [/^无法打开文件选择窗口（/, 'Cannot open the file picker ('],
    [/^无法初始化目录选择窗口（/, 'Cannot open the folder picker ('],
    [/^真实 HUD 预览只在 Windows 上可用。$/, 'The real HUD preview is only available on Windows.'],
    [/^无法创建预览画布。$/, 'Cannot create the preview canvas.'],
    [/^无法创建预览位图。$/, 'Cannot create the preview bitmap.'],
    [/^预览渲染失败。$/, 'Preview rendering failed.'],
    [/^预览渲染线程已退出。$/, 'The preview render thread has exited.'],
    [/^HearClear: 发布源没有提供可校验的电台库。$/, 'HearClear: the update source has no verifiable radio library.'],
    [/^更新源都连不上：/, 'Cannot reach any update source: '],
    [/^无法初始化更新源/, 'Cannot read the update source'],
  ]
  for (const [pattern, replacement] of rules) out = out.replace(pattern, replacement)
  return out
}

/// 把后端返回的错误或 JS 异常转成当前界面语言的文字。
export function errorText(error: unknown): string {
  const raw =
    typeof error === 'string'
      ? error
      : error instanceof Error
        ? error.message
        : error && typeof error === 'object' && 'message' in error
          ? String((error as { message: unknown }).message)
          : String(error)
  return translateErrorText(raw)
}

export function currentUiLanguage(): UiLanguage {
  return current
}

export function translateString(source: string): string {
  if (current !== 'en') return source
  const trimmed = source.trim()
  if (!trimmed) return source
  const exact = en[trimmed]
  if (exact !== undefined) return source.replace(trimmed, exact)
  let out = trimmed
  for (const [zh, eng] of FRAGMENTS) {
    if (out.includes(zh)) out = out.split(zh).join(eng)
  }
  return out === trimmed ? source : source.replace(trimmed, out)
}

function skipElement(element: Element): boolean {
  return Boolean(element.closest('#lp-stage, [data-no-i18n], script, style, code, pre, textarea'))
}

function translateTextNode(node: Node): void {
  const parent = node.parentElement
  if (parent && skipElement(parent)) return
  const value = node.textContent ?? ''
  const cached = originals.get(node)
  // The app may reuse the same text node for new text; treat anything that is
  // not exactly what we last rendered as fresh source text.
  const source = cached && cached.shown === value ? cached.zh : value
  const next = current === 'en' ? translateString(source) : source
  originals.set(node, { zh: source, shown: next })
  if (value !== next) node.textContent = next
}

const ATTRS = ['title', 'placeholder', 'aria-label'] as const

function translateAttributes(element: Element): void {
  for (const name of ATTRS) {
    const value = element.getAttribute(name)
    if (value == null) continue
    let saved = attrOriginals.get(element)
    if (!saved) {
      saved = new Map()
      attrOriginals.set(element, saved)
    }
    const cached = saved.get(name)
    const source = cached && cached.shown === value ? cached.zh : value
    const next = current === 'en' ? translateString(source) : source
    saved.set(name, { zh: source, shown: next })
    if (value !== next) element.setAttribute(name, next)
  }
}

export function localizeDom(root: ParentNode = document.body): void {
  if (!root) return
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT | NodeFilter.SHOW_TEXT)
  let node: Node | null = walker.nextNode()
  while (node) {
    if (node.nodeType === Node.TEXT_NODE) translateTextNode(node)
    else if (node.nodeType === Node.ELEMENT_NODE) {
      const element = node as Element
      if (!skipElement(element)) translateAttributes(element)
    }
    node = walker.nextNode()
  }
}

function scheduleLocalize(): void {
  if (queued) return
  queued = true
  queueMicrotask(() => {
    queued = false
    localizeDom(document.body)
  })
}

/// 启动时调用一次：按设置决定界面语言，并持续翻译之后新增的页面内容。
export function startI18n(settings: Record<string, unknown>): void {
  setUiLanguage(uiLanguageFromSettings(settings))
  if (typeof MutationObserver !== 'undefined' && !observer) {
    observer = new MutationObserver(scheduleLocalize)
    observer.observe(document.body, {
      childList: true,
      subtree: true,
      characterData: true,
      attributes: true,
      attributeFilter: [...ATTRS],
    })
  }
  localizeDom(document.body)
}

/// 切换界面语言（修改「界面语言」设置或启动时）。只翻译现有 DOM，不丢未保存的修改。
export function setUiLanguage(next: UiLanguage): void {
  current = next
  document.documentElement.lang = next === 'en' ? 'en' : 'zh-CN'
  localizeDom(document.body)
}

export function applyUiLanguageFromSettings(settings: Record<string, unknown>): void {
  setUiLanguage(uiLanguageFromSettings(settings))
  scheduleLocalize()
}
