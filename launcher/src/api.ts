import { invoke } from '@tauri-apps/api/core'

export interface ModuleInk {
  prefix: string
  body: string
}

export interface PanelDefault {
  fontSize: number
  prefixSize: number
  secondarySize: number
  headingSize: number
}

export interface Bootstrap {
  settings: Record<string, unknown>
  defaults: Record<string, unknown>
  version: string
  /// 内置语音库版本（来自 database_version::BUNDLED_VERSION）。
  bundledVersion: string
  directory: string
  platform: string
  fonts: string[]
  /// 五个模块的默认色：原版外观与动态状态卡外观各一套（来自 Rust 的 default_inks_for）。
  inks: { persistent: Record<string, ModuleInk>; upstream: Record<string, ModuleInk> }
  /// 五个模块在默认设置下的字号（来自 Rust 的 HudPanel::place），字号输入框占位提示用；
  /// 静态常驻文字卡与动态状态卡外观各一套。
  panelDefaults: { persistent: Record<string, PanelDefault>; upstream: Record<string, PanelDefault> }
  /// 当前设置下歌词实际生效的显示模式（scroll / single-line）；lyrics_mode 留空时用它显示。
  lyricsMode: 'scroll' | 'single-line'
  loadError: string | null
}

export const bootstrap = () => invoke<Bootstrap>('bootstrap')

export const saveSettings = (settings: Record<string, unknown>) =>
  invoke<Record<string, unknown>>('save_settings', { settings })

export interface ChannelResource {
  installed: boolean
  /** 已安装的是哪种方式：`slim` 只装了文本层，`full` 连指纹与音频模板一起装了。 */
  mode?: 'slim' | 'full' | null
  version?: string
  revision?: string | null
  error?: string
}

export interface ResourceStatus {
  root: string
  channels: Record<string, ChannelResource>
}

export interface ChannelLiveEntry {
  resource: string
  live: string
  detail: string
}

export interface ChannelLive {
  running: boolean
  note: string
  channels: Record<string, ChannelLiveEntry>
  /** 游戏内探针（ViceHook）的实际验证结果。 */
  game_data?: GameDataRuntime | null
}

export const channelLive = (settings: Record<string, unknown>) =>
  invoke<ChannelLive>('channel_live', { settings })

export interface PreviewFileAnchor {
  x: number
  y: number
  scale: number
  wrap: number
}

export interface PreviewInk {
  color: [number, number, number] | null
  opacity: number
}

export interface PreviewModule {
  x: number
  y: number
  width: number
  height: number
  pxX: number
  pxY: number
  pxWidth: number
  pxHeight: number
  readoutY: number
  topAligned: boolean
  /// 样例字幕的样式（1920×1080 设计像素 / 0–100 不透明度 / RGB）。
  fontSize: number
  prefixSize: number
  secondarySize: number
  headingSize: number
  letterSpacing: number
  paint: { prefix: PreviewInk; body: PreviewInk }
  file: PreviewFileAnchor | null
  scalePct: number | null
  wrapPct: number | null
}

export interface PreviewLyrics {
  /// follow-layout / left / right / top / bottom
  position: string
  /// scroll / single-line
  mode: string
}

export interface PreviewLayout {
  viewport: [number, number]
  hasLayout: boolean
  lyrics: PreviewLyrics
  modules: Record<string, PreviewModule>
}

export const resourceStatus = (settings: Record<string, unknown>) =>
  invoke<ResourceStatus>('resource_status', { settings })

export const previewLayout = (settings: Record<string, unknown>) =>
  invoke<PreviewLayout>('preview_layout', { settings })

export interface UpdatePackage {
  version: string
  filename: string
  size: number | null
  /** 轻量安装（只要台词文本与身份对照）需要的下载体积；后端还没算出来时为空。 */
  slim_size?: number | null
  published: string | null
  revision: string | null
  source: { kind: string; tag?: string }
  /** 后端按「版本号 + 修订号」判断的内容是否已经一致（和安装用的是同一套逻辑）。 */
  upToDate?: boolean
}

export interface UpdateUpgrade {
  filename: string
  size: number | null
  published: string | null
  url: string
}

export interface UpdateCatalog {
  newest: string
  offline: boolean
  cached: boolean
  status: string | null
  packages: Record<string, UpdatePackage>
  upgrade: UpdateUpgrade | null
  bundle: { tag: string; published: string | null } | null
}

export type SubtitleState =
  | 'current'
  | 'update'
  | 'install'
  | 'needs-library'
  | 'missing'
  | 'tier'
  | 'unsupported'
  | 'unavailable'

export interface SubtitleItem {
  resource: string
  state: SubtitleState
  revision?: number
  fromRevision?: number | null
  toRevision?: number
  bytes?: number
  detail?: string
  tier?: string
}

export interface SubtitleCheck {
  locale?: string
  label?: string
  published?: string | null
  items?: SubtitleItem[]
  error?: string
}

export interface UpdateCheck {
  root: string
  language: string
  catalog: UpdateCatalog
  installed: Record<string, ChannelResource>
  subtitles: SubtitleCheck
}

export const checkUpdates = (settings: Record<string, unknown>) =>
  invoke<UpdateCheck>('check_updates', { settings })

export interface InstallItem {
  kind: 'library' | 'subtitles'
  channel: string
}

export const installSelected = (
  settings: Record<string, unknown>,
  items: InstallItem[],
  freeOld = false,
  mode: 'slim' | 'full' = 'full',
) =>
  invoke<{ status: string; messages?: string[]; errors?: string[] }>('install_selected', {
    settings,
    items,
    freeOld,
    mode,
  })

export const cancelInstall = () => invoke<void>('cancel_install')

/// 原生文件/目录选择窗口：`kind` = 'file' | 'directory'，取消返回 null。
export const pickPath = (kind: 'file' | 'directory') => invoke<string | null>('pick_path', { kind })

export interface AppUpdateResult {
  /// 准备好的新版本号；空串表示已是最新。
  version: string
  current: string
}

export const checkAppUpdate = () => invoke<AppUpdateResult>('check_app_update')

export const launchAppUpdate = () => invoke<void>('launch_app_update')

/// 位置预览的一帧（Windows）：返回 ArrayBuffer：4 字节头长 + JSON 头 + RGBA 像素。
export const previewFrame = (
  settings: Record<string, unknown>,
  width: number,
  height: number,
  selected: string,
  dragging: boolean,
) => invoke<ArrayBuffer>('preview_frame', { settings, width, height, selected, dragging })

/// 探针的锚点健康度：解出来几个、三个能力分别可用不可用。
export interface ProbeHealth {
  resolved: number
  total: number
  radio: boolean
  speech: boolean
  wanted: boolean
}

/// 一条提示：某个能力在这个游戏版本里没有，或被降级了。
export interface ProbeNotice {
  code: string
  detail: string
}

/// 探针的结构化信息（组件版本 / 游戏构建 / 锚点健康度 / 提示）。
export interface ProbeParts {
  vicehook?: string | null
  game_build?: string | null
  probe?: ProbeHealth | null
  notices?: ProbeNotice[]
}

/// 游戏里上一次跑出来的探针结果（`hearclear-status.json` 里的 `game_data`）。
export interface GameDataRuntime {
  state: 'disabled' | 'waiting' | 'not_loaded' | 'incompatible' | 'attached'
  label: string
  detail: string
  at: number
  /** 结构化信息；旧版本插件写的状态文件里没有这个字段。 */
  parts?: ProbeParts | null
}

export interface ViceHookStatus {
  installed: boolean
  version: string | null
  directory: string
  dll: string
  /** 文件里的导出函数是否齐全（不启动游戏就能查）。 */
  exports_ok?: boolean
  /** 缺少的导出函数名。 */
  missing?: string[]
  /** 文件里一共找到多少个导出函数。 */
  export_count?: number
  /** 游戏内的实际验证结果；没跑过游戏就是 null。 */
  runtime?: GameDataRuntime | null
}

/// 可选组件 ViceHook 的本地安装状态。
export const vicehookStatus = () => invoke<ViceHookStatus>('vicehook_status')

/// 下载、校验并安装/更新 ViceHook（仅 Windows）。
export const installViceHook = () => invoke<ViceHookStatus>('install_vicehook')
