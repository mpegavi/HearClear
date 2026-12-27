import type { Bootstrap, ChannelLive, PreviewLayout, ResourceStatus, UpdateCheck, ViceHookStatus } from './api'
import { deletePath, getPath, sameJson, setPath } from './paths'

export interface Notice {
  text: string
  error: boolean
}

export interface State {
  boot: Bootstrap | null
  /// 界面正在编辑的配置（整份 hearclear.json 对象）。
  settings: Record<string, unknown>
  /// 最近一次成功读取/保存的配置快照：保存与「放弃修改」都以它为准。
  saved: Record<string, unknown>
  /// 各项默认值（来自 Rust 的 Settings::default），「恢复默认」用。
  defaults: Record<string, unknown>
  page: string
  search: string
  changedOnly: boolean
  /// 正在录制的快捷键字段路径（键帽按下后等待组合键）；null 表示没在录制。
  capturing: string | null
  /// 资源目录里各频道识别库的安装状态（来自 Rust 的 installed_details）。
  resources: ResourceStatus | null
  /// 频道页「资源 / 游戏内状态」（来自 Rust 的 channel_live，约 650ms 刷新一次）。
  channelLive: ChannelLive | null
  /// 当前「资源目录|数据库语言」组合：变了就要丢掉识别库状态 / 更新结果重新查。
  resourceScope: string
  resourcesBusy: boolean
  /// 最近一次“检查更新”的结果（识别库目录 + 语言包索引 + 已装状态）。
  updates: UpdateCheck | null
  updatesBusy: boolean
  updatesError: string | null
  updatesAt: string | null
  /// 资源更新页里勾选的项目：`pack:radio`、`upgrade`、`sub:radio` …
  selectedResources: string[]
  /// 识别库的安装方式：`slim` 只要文本层（需要 ViceHook），`full` 连指纹与音频模板一起装。
  installMode: 'slim' | 'full'
  /// 用户手动点过「怎么装」之后就不再按已装/识别方式自动初始化。
  installModeTouched: boolean
  /// 资源页的「确认安装」弹窗是否打开。
  installConfirm: boolean
  /// 由语言包联动自动勾上的识别库（取消语言包时一并取消）。
  autoSelectedPacks: string[]
  /// 安装任务的进行状态（进度条与阶段文字）。
  installing: boolean
  installLabel: string
  installDone: number
  installTotal: number
  installStatus: string
  installErrors: string[]
  /// 五个区域的几何（比例 0..1，来自 Rust 的 HudPanel::place）。
  preview: PreviewLayout | null
  previewBusy: boolean
  /// 位置预览里当前选中的模块（blocks 的键名）。
  selectedModule: string
  /// 位置预览是否处于全屏（全屏时按钮变成「退出全屏」）。
  previewFullscreen: boolean
  /// Windows 上由 PreviewPainter 渲染的预览帧（RGBA）与各模块可显示行数。
  previewImage: { width: number; height: number; pixels: Uint8ClampedArray } | null
  previewLines: Record<string, number | null> | null
  /// 程序自身更新（关于页）：状态文字、下载进度与是否正在处理。
  appUpdateBusy: boolean
  appUpdateText: string
  appUpdateDone: number
  appUpdateTotal: number
  /// 可选组件 ViceHook（关于页）：本地状态、状态文字、下载进度与是否正在处理。
  vicehook: ViceHookStatus | null
  vicehookBusy: boolean
  vicehookText: string
  vicehookDone: number
  vicehookTotal: number
  saving: boolean
  notice: Notice | null
}

export const state: State = {
  boot: null,
  settings: {},
  saved: {},
  defaults: {},
  page: 'general',
  search: '',
  changedOnly: false,
  capturing: null,
  resources: null,
  channelLive: null,
  resourceScope: '',
  resourcesBusy: false,
  updates: null,
  updatesBusy: false,
  updatesError: null,
  updatesAt: null,
  selectedResources: [],
  installMode: 'slim',
  installModeTouched: false,
  installConfirm: false,
  autoSelectedPacks: [],
  installing: false,
  installLabel: '',
  installDone: 0,
  installTotal: 0,
  installStatus: '',
  installErrors: [],
  preview: null,
  previewBusy: false,
  selectedModule: 'dialogue',
  previewFullscreen: false,
  previewImage: null,
  previewLines: null,
  appUpdateBusy: false,
  appUpdateText: '',
  appUpdateDone: 0,
  appUpdateTotal: 0,
  vicehook: null,
  vicehookBusy: false,
  vicehookText: '',
  vicehookDone: 0,
  vicehookTotal: 0,
  saving: false,
  notice: null,
}

export function isDirty(): boolean {
  return !sameJson(state.settings, state.saved)
}

/// 缺失字段与 null 在 Rust 侧都是 None，比较前统一成 null。
export const normalized = (value: unknown): unknown => (value === undefined ? null : value)

/// 某一行是否与默认值不同（「恢复默认」按钮与「恢复本页默认」按钮据此显示）。
export function isModified(paths: string[]): boolean {
  return paths.some(
    (path) => !sameJson(normalized(getPath(state.settings, path)), normalized(getPath(state.defaults, path))),
  )
}

/// 某一行相对「上次保存」是否有改动（未保存）：行上的橙色小圆点、页签橙点、
/// 「只看未保存」过滤与「本页未保存改动」计数据此显示，保存或放弃修改后消失。
export function isUnsaved(paths: string[]): boolean {
  return paths.some(
    (path) => !sameJson(normalized(getPath(state.settings, path)), normalized(getPath(state.saved, path))),
  )
}

/// 把一组路径恢复成默认值（默认里没有的字段删掉，与配置文件读出来的形态一致）。
export function resetPaths(paths: string[]): void {
  for (const path of paths) {
    const value = getPath(state.defaults, path)
    if (value === undefined) deletePath(state.settings, path)
    else setPath(state.settings, path, value)
  }
}

/// 记下改动后的界面状态刷新（由 render.ts 注入，避免循环依赖）。
let redraw: () => void = () => {}
export function setRedraw(fn: () => void): void {
  redraw = fn
}
export function redrawPage(): void {
  redraw()
}
