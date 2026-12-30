// 界面渲染：外壳、设置行、控件、以及各页的特殊布局（字体表、配色表、占位页）。

import {
  APPEARANCE_ROWS,
  CHANNEL_ROWS,
  FONT_ROWS,
  channelDisplayField,
  policeIsUpstream,
  recognitionModeChoice,
  type Field,
  type FieldOpts,
  type TabDef,
  tabs,
} from './controls'
import { cancelInstall, channelLive, checkAppUpdate, checkUpdates, installSelected, installViceHook, launchAppUpdate, pickPath, previewFrame, previewLayout, resourceStatus, saveSettings, vicehookStatus, type InstallItem, type ViceHookStatus } from './api'
import { languageLabel } from './languages'
import { applyUiLanguageFromSettings, errorText } from './i18n'
import { deletePath, getPath, sameJson, setPath } from './paths'
import { isDirty, isModified, isUnsaved, normalized, redrawPage, resetPaths, setRedraw, state } from './state'

const ICON_REVERT = `<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><path d="M3 8a5 5 0 1 0 1.5-3.5"/><path d="M3 3v2.5h2.5"/></svg>`
const ICON_RESET = `<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><path d="M3 8a5 5 0 1 0 1.5-3.5"/><path d="M3 3v2.5h2.5"/></svg>`
const ICON_CHEVRON = `<svg class="select-chevron" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="m4 6 4 4 4-4"/></svg>`

export const esc = (text: string): string =>
  text.replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c] as string)

const el = <T extends HTMLElement = HTMLElement>(id: string): T => document.getElementById(id) as T

/// 把搜索词在文本里高亮成 <mark>（先转义再替换）。
function markText(text: string): string {
  const safe = esc(text)
  const term = state.search.trim()
  if (!term) return safe
  const pattern = esc(term).replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
  return safe.replace(new RegExp(pattern, 'gi'), (hit) => `<mark>${hit}</mark>`)
}

const safeId = (path: string): string => 'f-' + path.replace(/[^a-zA-Z0-9]/g, '-')

const rgbToHex = ([r, g, b]: number[]): string =>
  '#' + [r, g, b].map((v) => Math.max(0, Math.min(255, Math.round(v))).toString(16).padStart(2, '0')).join('').toUpperCase()

function parseHex(text: string): number[] | null {
  const raw = text.trim().replace(/^#/, '')
  if (!/^[0-9a-fA-F]{6}$/.test(raw)) return null
  return [parseInt(raw.slice(0, 2), 16), parseInt(raw.slice(2, 4), 16), parseInt(raw.slice(4, 6), 16)]
}

// ---------------------------------------------------------------- 快捷键

const HOTKEY_PATHS = [
  'settings_hotkey',
  'toggle_hotkey',
  'channel_hotkeys.0',
  'channel_hotkeys.1',
  'channel_hotkeys.2',
  'channel_hotkeys.3',
]

function hotkeyLabel(path: string): string {
  if (path === 'settings_hotkey') return '打开设置'
  if (path === 'toggle_hotkey') return '切换字幕'
  const match = /^channel_hotkeys\.(\d)$/.exec(path)
  if (match) return CHANNEL_ROWS[Number(match[1])]?.label ?? `频道 ${match[1]}`
  return path
}

/// 同一组合键被分配给两个功能时，返回另一个占用者的路径。
function hotkeyConflict(path: string): string | null {
  const value = getPath(state.settings, path)
  if (typeof value !== 'string' || !value) return null
  for (const other of HOTKEY_PATHS) {
    if (other !== path && getPath(state.settings, other) === value) return other
  }
  return null
}

/// 从键盘事件得到主键：只接受字母、数字与 F1–F24（与 src/hotkey.rs 一致）。
function hotkeyPrimaryKey(event: KeyboardEvent): string | null {
  const code = /^Key([A-Z])$/.exec(event.code)
  if (code) return code[1]
  const digit = /^Digit([0-9])$/.exec(event.code)
  if (digit) return digit[1]
  const fn = /^F([1-9]|1[0-9]|2[0-4])$/.exec(event.code)
  if (fn) return `F${fn[1]}`
  if (/^[a-zA-Z0-9]$/.test(event.key)) return event.key.toUpperCase()
  if (/^F([1-9]|1[0-9]|2[0-4])$/.test(event.key)) return event.key.toUpperCase()
  return null
}

/// 把一次按键转成 `Ctrl+Shift+U` 这样的文本；只按修饰键时返回 null（继续等）。
function hotkeyFromEvent(event: KeyboardEvent): { ok: true; text: string } | { ok: false; error: string } | null {
  if (['Control', 'Shift', 'Alt', 'Meta'].includes(event.key)) return null
  if (event.metaKey) return { ok: false, error: '组合键使用 Ctrl、Shift 或 Alt，例如 Ctrl+Shift+1。' }
  const key = hotkeyPrimaryKey(event)
  if (!key) return { ok: false, error: '使用字母、数字或 F1–F24 作为主键。' }
  const mods: string[] = []
  if (event.ctrlKey) mods.push('Ctrl')
  if (event.shiftKey) mods.push('Shift')
  if (event.altKey) mods.push('Alt')
  if (!mods.length) return { ok: false, error: '请至少加一个修饰键，例如 Ctrl+Shift+1。' }
  return { ok: true, text: `${mods.join('+')}+${key}` }
}

// ---------------------------------------------------------------- 外壳

export function renderShell(): string {
  const boot = state.boot
  return `<div class="app-frame">
    <div class="titlebar" data-tauri-drag-region>
      <div class="win-controls" role="group" aria-label="窗口控制">
        <button type="button" class="win-btn" data-win="min" title="最小化" aria-label="最小化"><svg viewBox="0 0 12 12"><path d="M1 6h10" stroke="currentColor" stroke-width="1.2"/></svg></button>
        <button type="button" class="win-btn" data-win="max" title="最大化" aria-label="最大化"><svg viewBox="0 0 12 12" fill="none" stroke="currentColor" stroke-width="1.2"><rect x="1.5" y="1.5" width="9" height="9" rx="1"/></svg></button>
        <button type="button" class="win-btn close" data-win="close" title="关闭" aria-label="关闭"><svg viewBox="0 0 12 12"><path d="M2 2l8 8M10 2l-8 8" stroke="currentColor" stroke-width="1.2"/></svg></button>
      </div>
    </div>
    <header class="top" data-tauri-drag-region>
      <div class="brand"><img class="brand-mark" src="/icon.png" alt=""><b>HearClear</b><small>v${esc(boot?.version ?? '')} · 设置</small></div>
      <div class="grow"></div>
      <span class="recognition-chip" id="recognition-chip" title="${esc(recognitionModeText())}">${esc(recognitionModeShort())}</span>
    </header>
    <nav class="tabs" role="tablist" aria-label="设置分类">
      <div class="tab-track" id="tab-track">
        ${tabs
          .map(
            (tab) =>
              `<button type="button" role="tab" class="tab" data-tab="${tab.id}" aria-controls="settings-content">${esc(tab.label)}<span class="tab-count" hidden></span></button>`,
          )
          .join('')}
        <span class="ul" id="tab-ul"></span>
      </div>
      <div class="grow"></div>
      <div class="search-wrap">
        <svg class="search-icon" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round"><circle cx="7" cy="7" r="4.5"/><path d="m10.5 10.5 3 3"/></svg>
        <input id="search" class="input" type="text" placeholder="搜索设置项" autocomplete="off" spellcheck="false" aria-label="搜索设置项">
        <button type="button" class="search-clear" id="search-clear" aria-label="清空搜索" hidden>×</button>
      </div>
    </nav>
    <div class="notice" id="notice" hidden></div>
    <div class="settings-shell">
      <div class="settings-scroll" id="settings-scroll">
        <div class="settings-layout">
          <div id="settings-content"></div>
          <aside class="inspector" id="inspector"></aside>
        </div>
      </div>
    </div>
    <footer class="footer">
      <span class="sync-pill" id="sync-pill"><span class="dot"></span><span id="sync-text">已保存</span></span>
      <div class="grow"></div>
      <button type="button" class="btn ghost" id="discard-btn">放弃修改</button>
      <button type="button" class="btn primary" id="save-btn">保存设置</button>
    </footer>
  </div>`
}

export function wireShell(onSave: () => void, onDiscard: () => void): void {
  const track = el('tab-track')
  // tab 宽度会因未保存徽标显隐、字体加载或界面语言切换而变化：布局一变就重算指示块。
  if (typeof ResizeObserver !== 'undefined') {
    const observer = new ResizeObserver(() => placeTabIndicator())
    observer.observe(track)
    track.querySelectorAll<HTMLElement>('[data-tab]').forEach((button) => observer.observe(button))
  }
  window.addEventListener('resize', () => placeTabIndicator())
  if (document.fonts?.ready) {
    void document.fonts.ready.then(() => placeTabIndicator())
  }
  function goToPage(id: string): void {
    if (id !== 'preview') leavePreviewFullscreen()
    state.page = id
    state.capturing = null
    if (id === 'preview') resetPreviewCache()
    if (id === 'channels' || id === 'resources') state.resources = null
    // 切到资源页时自动重试：之前检查失败过、或还没检查过，就清掉错误重新查一次；
    // 正在检查（比如安装完在后台刷新）则只显示进度，不重复发起。
    const retryUpdates =
      id === 'resources' && !state.updatesBusy && (!state.updates || !!state.updatesError)
    if (id === 'resources' && !state.updatesBusy) state.updatesError = null
    state.search = ''
    state.changedOnly = false
    const search = el<HTMLInputElement>('search')
    if (search) search.value = ''
    drawCurrentPage()
    if (retryUpdates) void runUpdateCheck()
    if (id === 'channels') {
      void refreshChannelLive()
      void refreshViceHookStatus()
    }
    if (id === 'about') void refreshViceHookStatus()
  }
  track.addEventListener('click', (event) => {
    const tab = (event.target as HTMLElement).closest<HTMLElement>('[data-tab]')
    if (!tab) return
    goToPage(tab.dataset.tab!)
  })

  const search = el<HTMLInputElement>('search')
  search.addEventListener('input', () => {
    state.search = search.value
    el('search-clear').hidden = !state.search
    drawCurrentPage({ keepFocus: true })
  })
  el('search-clear').addEventListener('click', () => {
    state.search = ''
    search.value = ''
    el('search-clear').hidden = true
    drawCurrentPage()
  })

  el('save-btn').addEventListener('click', onSave)
  el('discard-btn').addEventListener('click', onDiscard)

  const content = el('settings-content')
  content.addEventListener('pointerdown', (event) => {
    const target = event.target as HTMLElement
    const stage = target.closest<HTMLElement>('#lp-stage')
    if (!stage || !state.preview) return
    const [x, y] = lpPoint(stage, event)
    const hit = lpTarget(x, y)
    if (!hit) return
    event.preventDefault()
    stage.focus({ preventScroll: true })
    if (state.selectedModule !== hit.module) {
      state.selectedModule = hit.module
      drawCurrentPage()
    }
    const stage2 = document.getElementById('lp-stage')
    if (stage2) lpStartDrag(event, stage2, hit.module, hit.gesture)
  })

  content.addEventListener('pointermove', (event) => {
    if (lpDragging) return
    const stage = (event.target as HTMLElement).closest<HTMLElement>('#lp-stage')
    if (!stage || !state.preview) return
    const [x, y] = lpPoint(stage, event)
    const hit = lpTarget(x, y)
    stage.style.cursor = hit ? LP_CURSOR[hit.gesture] : 'default'
  })

  content.addEventListener('keydown', (event) => {
    const stage = (event.target as HTMLElement).closest<HTMLElement>('#lp-stage')
    if (!stage || !state.preview) return
    if (event.key === ' ') {
      event.preventDefault()
      const index = LP_ORDER.indexOf(state.selectedModule)
      state.selectedModule = LP_ORDER[(index + 1) % LP_ORDER.length]
      drawCurrentPage()
      return
    }
    const offsets: Record<string, [number, number]> = {
      ArrowLeft: [-1, 0],
      ArrowRight: [1, 0],
      ArrowUp: [0, -1],
      ArrowDown: [0, 1],
    }
    const dir = offsets[event.key]
    if (!dir) return
    event.preventDefault()
    const module = state.selectedModule
    const m = previewModule(module)
    if (!m) return
    const step = event.shiftKey ? 10 : 1
    const nx = Math.min(Math.max(m.pxX + dir[0] * step, 0), Math.max(0, 1920 - m.pxWidth))
    const ny = Math.min(Math.max(m.pxY + dir[1] * step, 0), Math.max(0, 1080 - m.pxHeight))
    setPath(state.settings, `subtitle_styles.blocks.${module}.position`, { x: nx / 1920, y: ny / 1080 })
    lpSetModulePx(module, [nx, ny, m.pxWidth, m.pxHeight])
    void commitPreview()
  })

  content.addEventListener('change', (event) => {
    const target = event.target as HTMLElement
    if (target.matches('[data-select]')) {
      toggleSelection(target.dataset.select!, (target as HTMLInputElement).checked)
      return
    }
    if (target.matches('[data-color-path]')) {
      const rgb = parseHex((target as HTMLInputElement).value)
      if (rgb) {
        setPath(state.settings, target.dataset.colorPath!, rgb)
        commit()
      }
      return
    }
    if (target.matches('[data-path]')) applyInputChange(target)
  })
  content.addEventListener('input', (event) => {
    const target = event.target as HTMLElement
    if (target.matches('[data-color-path]')) {
      // 取色器拖动时同步旁边 HEX 框的文字，不触发整页重绘。
      const hex = (target as HTMLInputElement).value.toUpperCase()
      const sibling = target.parentElement?.querySelector<HTMLInputElement>('input.hex')
      if (sibling) sibling.value = hex
    }
    if (target.matches('[data-path]')) applyLiveInput(target as HTMLInputElement)
  })
  content.addEventListener('click', (event) => {
    const target = event.target as HTMLElement
    const moduleBtn = target.closest<HTMLElement>('[data-lp-select]')
    if (moduleBtn) {
      state.selectedModule = moduleBtn.dataset.lpSelect!
      drawCurrentPage()
      return
    }
    const jump = target.closest<HTMLElement>('[data-goto-tab]')
    if (jump) {
      goToPage(jump.dataset.gotoTab!)
      return
    }
    const modeBtn = target.closest<HTMLElement>('[data-install-mode]')
    if (modeBtn) {
      const mode = modeBtn.dataset.installMode === 'full' ? 'full' : 'slim'
      if (state.installMode !== mode) {
        state.installMode = mode
        state.installModeTouched = true
        autoSelectNeeded()
        drawCurrentPage()
      }
      return
    }
    const seg = target.closest<HTMLElement>('[data-seg-path]')
    if (seg && !seg.hasAttribute('disabled')) {
      const path = seg.dataset.segPath!
      const raw = seg.dataset.segValue === '' ? null : seg.dataset.segValue
      const field = findField(path)
      const hadGameData = getPath(state.settings, 'game_data') === true
      if (field?.synthetic) {
        field.synthetic.write(state.settings, raw)
      } else {
        const previous = getPath(state.settings, path)
        setPath(state.settings, path, typeof previous === 'number' && raw !== null ? Number(raw) : raw)
      }
      if (path === 'recognition_mode') {
        // 识别方式一变，「怎么装」默认跟着它需要的那一档走（用户之后仍可手动换）。
        state.installModeTouched = false
        state.installMode = resourceRequirement().needsFull ? 'full' : 'slim'
        if (state.updates) autoSelectNeeded()
      }
      commit()
      if (!hadGameData && getPath(state.settings, 'game_data') === true) {
        void verifyGameDataEnable()
      }
      return
    }
    const capture = target.closest<HTMLElement>('[data-hotkey-capture]')
    if (capture) {
      state.capturing = capture.dataset.hotkeyCapture!
      setNotice(null)
      drawCurrentPage()
      return
    }
    const clear = target.closest<HTMLElement>('[data-hotkey-clear]')
    if (clear) {
      setPath(state.settings, clear.dataset.hotkeyClear!, null)
      state.capturing = null
      commit()
      return
    }
    if (target.closest('[data-action="check-updates"]')) {
      void runUpdateCheck()
      return
    }
    if (target.closest('[data-action="check-app-update"]')) {
      void runAppUpdate()
      return
    }
    if (target.closest('[data-action="install-vicehook"]')) {
      void runViceHookInstall()
      return
    }
    if (target.closest('[data-action="install-selected"]')) {
      if (!state.installing && installItems().length) {
        state.installConfirm = true
        drawCurrentPage()
      }
      return
    }
    if (target.closest('[data-action="confirm-install"]')) {
      state.installConfirm = false
      void startInstall()
      return
    }
    if (target.closest('[data-action="cancel-confirm"]')) {
      state.installConfirm = false
      drawCurrentPage()
      return
    }
    const browse = target.closest<HTMLElement>('[data-browse-path]')
    if (browse) {
      const kind = browse.dataset.browsePath as 'file' | 'directory'
      const path = browse.dataset.browseTarget!
      void pickPath(kind)
        .then((chosen) => {
          if (chosen == null) return
          setPath(state.settings, path, chosen)
          if (path === 'hud_layout_file') state.preview = null
          commit()
        })
        .catch((error) => setNotice(errorText(error), true))
      return
    }
    if (target.closest('[data-action="install-free-space"]')) {
      void startInstall(true)
      return
    }
    if (target.closest('[data-action="cancel-install"]')) {
      void cancelInstall()
      return
    }
    if (target.closest('#changed-filter')) {
      state.changedOnly = !state.changedOnly
      drawCurrentPage()
      return
    }
    if (target.closest('#reset-page-btn')) {
      resetPage(tabs.find((item) => item.id === state.page))
      commit()
      return
    }
    if (target.closest('[data-action="toggle-fullscreen"]')) {
      void togglePreviewFullscreen()
      return
    }
    if (target.closest('[data-action="reset-preview"]')) {
      for (const row of APPEARANCE_ROWS) resetPaths(previewPaths(row.block))
      void commitPreview()
      return
    }
    if (target.closest('[data-hotkey-cancel]')) {
      state.capturing = null
      drawCurrentPage()
      return
    }
    const revert = target.closest<HTMLElement>('[data-revert]')
    if (revert) {
      const field = findField(revert.dataset.revert!)
      if (field?.synthetic) field.synthetic.write(state.settings, field.synthetic.read(state.defaults))
      else resetPaths([revert.dataset.revert!])
      commit()
      return
    }
  })

  el('inspector').addEventListener('click', (event) => {
    const target = event.target as HTMLElement
    if (target.closest('#changed-filter')) {
      state.changedOnly = !state.changedOnly
      drawCurrentPage()
      return
    }
    if (target.closest('#reset-page-btn')) {
      resetPage(tabs.find((t) => t.id === state.page))
      commit()
    }
  })

  let resizeTimer: number | undefined
  window.addEventListener('resize', () => {
    if (state.page !== 'preview') return
    fitPreviewStage()
    if (resizeTimer !== undefined) window.clearTimeout(resizeTimer)
    resizeTimer = window.setTimeout(() => {
      resizeTimer = undefined
      if (state.page === 'preview') schedulePreviewFrame(10)
    }, 180)
  })

  // 搜索快捷键：/ 或 Ctrl/⌘+K 聚焦搜索，Esc 清空。
  window.addEventListener('keydown', (event) => {
    if (state.capturing) return
    if (state.previewFullscreen && event.key === 'Escape') {
      event.preventDefault()
      void togglePreviewFullscreen(false)
      return
    }
    const target = event.target as HTMLElement | null
    const typing = !!target && ['INPUT', 'SELECT', 'TEXTAREA'].includes(target.tagName)
    if ((event.key === '/' && !typing) || ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'k')) {
      event.preventDefault()
      el<HTMLInputElement>('search').focus()
      return
    }
    if (event.key === 'Escape' && target?.id === 'search' && state.search) {
      state.search = ''
      const input = el<HTMLInputElement>('search')
      if (input) input.value = ''
      el('search-clear').hidden = true
      drawCurrentPage()
    }
  })

  // 录制快捷键：全局监听按键，捕获到组合键就写回配置。
  window.addEventListener(
    'keydown',
    (event) => {
      const path = state.capturing
      if (!path) return
      event.preventDefault()
      event.stopPropagation()
      if (event.key === 'Escape') {
        state.capturing = null
        drawCurrentPage()
        return
      }
      if (event.key === 'Backspace' || event.key === 'Delete') {
        setPath(state.settings, path, null)
        state.capturing = null
        commit()
        return
      }
      if (event.repeat) return
      const result = hotkeyFromEvent(event)
      if (!result) return
      if (!result.ok) {
        setNotice(result.error, true)
        return
      }
      setPath(state.settings, path, result.text)
      state.capturing = null
      setNotice(null)
      commit()
    },
    true,
  )

  setRedraw(() => drawCurrentPage())
}

// ---------------------------------------------------------------- 数据变更

function applyInputChange(target: HTMLElement): void {
  const path = target.dataset.path!
  const kind = target.dataset.kind
  const nullable = target.dataset.nullable === '1'
  const input = target as HTMLInputElement | HTMLSelectElement
  let value: unknown

  if (kind === 'bool') {
    value = (input as HTMLInputElement).checked
  } else if (kind === 'number') {
    const raw = input.value.trim()
    if (raw === '') {
      // 不可留空的数字项（不透明度、NPC 条数、字间距）：清空时回到灰字占位里写明
      // 的默认值，避免把不透明度清成 0、把条数清成 0 后保存报错。
      const placeholder = input.getAttribute('placeholder')?.trim() ?? ''
      const fallback = placeholder !== '' ? Number(placeholder) : NaN
      value = nullable ? null : Number.isFinite(fallback) ? fallback : 0
    } else {
      const num = Number(raw)
      if (!Number.isFinite(num)) {
        setNotice('请输入数字。', true)
        return
      }
      value = num
    }
  } else if (kind === 'color') {
    const raw = input.value.trim()
    if (raw === '') value = null
    else {
      const rgb = parseHex(raw)
      if (!rgb) {
        setNotice('颜色请输入六位十六进制色值，例如 #EAD09A。', true)
        return
      }
      value = rgb
    }
  } else if (kind === 'select') {
    value = input.value === '' && nullable ? null : input.value
  } else {
    const raw = input.value
    value = raw.trim() === '' && nullable ? null : raw
  }
  setPath(state.settings, path, value)
  if (path === 'resource_dir') state.resources = null
  if (path === 'ui_language') applyUiLanguageFromSettings(state.settings)
  commit()
  // 打开「从游戏里直接读取」时马上检查 ViceHook：文件在不在、导出齐不齐、
  // 上一次游戏里的验证有没有通过，不让用户等到进了游戏才发现没生效。
  if (path === 'game_data' && value === true) void verifyGameDataEnable()
}

/// 输入框打字过程中的实时更新：立刻写进内存里的配置并刷新保存按钮 / 页签未保存计数，
/// 但不整页重绘（重绘会让输入框失焦）。空值或还没输完的数先不写，失焦/回车时由
/// `applyInputChange` 按原规则收尾。
function applyLiveInput(target: HTMLInputElement): void {
  const path = target.dataset.path!
  const kind = target.dataset.kind
  if (kind !== 'number' && kind !== 'text') return
  let value: unknown
  if (kind === 'number') {
    const raw = target.value.trim()
    if (raw === '') return
    const num = Number(raw)
    if (!Number.isFinite(num)) return
    value = num
  } else {
    const nullable = target.dataset.nullable === '1'
    value = target.value.trim() === '' && nullable ? null : target.value
  }
  setPath(state.settings, path, value)
  if (path === 'resource_dir') state.resources = null
  if (path === 'ui_language') applyUiLanguageFromSettings(state.settings)
  refreshDirtyUi()
}

/// 轻量刷新未保存状态：页签徽标、顶栏状态胶囊、保存/放弃按钮和右侧「本页未保存改动」，
/// 不重绘页面内容。
function refreshDirtyUi(): void {
  const tab = tabs.find((t) => t.id === state.page) ?? tabs[0]
  updateChrome(tab)
  const changed = changedCount(tab)
  const differs = changedCount(tab, 'default')
  const stat = document.querySelector<HTMLElement>('#inspector .stat-value b')
  if (stat) stat.textContent = String(changed)
  const filter = document.getElementById('changed-filter')
  if (filter) {
    filter.setAttribute('aria-pressed', String(state.changedOnly))
    const badge = filter.querySelector('b')
    if (badge) badge.textContent = `(${changed})`
  }
  const reset = document.getElementById('reset-page-btn') as HTMLButtonElement | null
  if (reset) reset.disabled = differs === 0
}

/// 资源目录或数据库语言变了：识别库状态、可更新目录、频道状态都要重新查。
/// 以前只改了配置不回查，切到频道/资源页会看到旧目录的结果。
export function syncResourceScope(): void {
  const scope = `${String(getPath(state.settings, 'resource_dir') ?? '')}|${String(getPath(state.settings, 'language') ?? '')}`
  if (scope === state.resourceScope) return
  state.resourceScope = scope
  state.resources = null
  state.updates = null
  state.updatesError = null
  state.channelLive = null
  state.selectedResources = []
}

function commit(): void {
  syncResourceScope()
  drawCurrentPage()
}

function findField(path: string): Field | undefined {
  for (const tab of tabs) {
    for (const section of tab.sections ?? []) {
      const found = section.fields.find((f) => f.path === path)
      if (found) return found
    }
  }
  return undefined
}

/// 把本页所有字段恢复成默认值。
function resetPage(tab: TabDef | undefined): void {
  if (!tab) return
  if (tab.sections) {
    for (const section of tab.sections) {
      for (const field of section.fields) {
        if (field.synthetic) field.synthetic.write(state.settings, field.synthetic.read(state.defaults))
        else resetPaths([field.path])
      }
    }
  }
  if (tab.id === 'channels') {
    for (const row of CHANNEL_ROWS) resetPaths([`channels.${row.channel}`, `channel_hotkeys.${row.index}`])
  }
  if (tab.id === 'font') {
    for (const row of FONT_ROWS) {
      resetPaths([
        `subtitle_styles.blocks.${row.block}.font_family`,
        `subtitle_styles.blocks.${row.block}.letter_spacing`,
        ...(row.channel ? [`subtitle_styles.${row.channel}.display`] : []),
      ])
    }
    for (const field of fontExtraFields()) {
      if (field.synthetic) field.synthetic.write(state.settings, field.synthetic.read(state.defaults))
      else resetPaths([field.path])
    }
  }
  if (tab.id === 'preview') {
    for (const row of APPEARANCE_ROWS) resetPaths(previewPaths(row.block))
    void commitPreview()
  }
  if (tab.id === 'appearance') {
    for (const row of APPEARANCE_ROWS) {
      resetPaths(appearancePaths(row.block))
    }
  }
}

// ---------------------------------------------------------------- 通用控件

function controlHtml(field: Field, value: unknown, disabled: boolean, id: string): string {
  const path = esc(field.path)
  switch (field.control) {
    case 'toggle':
      return `<label class="switch"><input id="${id}" type="checkbox" data-path="${path}" data-kind="bool" ${value ? 'checked' : ''} ${disabled ? 'disabled' : ''}><span class="switch-track"></span></label>`
    case 'segmented': {
      const current = String(value ?? '')
      const options = field.optionsFor?.(state.settings) ?? field.options ?? []
      return `<div class="segmented" id="${id}" role="radiogroup">${options
        .map(
          (opt) =>
            `<button type="button" role="radio" class="seg-btn" data-seg-path="${path}" data-seg-value="${esc(opt.value)}" aria-checked="${current === opt.value}" ${disabled ? 'disabled' : ''}>${esc(opt.label)}</button>`,
        )
        .join('')}</div>`
    }
    case 'select': {
      const current = value == null ? '' : String(value)
      const opts = (field.optionsFor?.(state.settings) ?? field.options ?? [])
        .map((opt) => `<option value="${esc(opt.value)}" ${current === opt.value ? 'selected' : ''}>${esc(opt.label)}</option>`)
        .join('')
      return `<div class="select-wrap"><select id="${id}" class="select-native" data-path="${path}" data-kind="select" data-nullable="${field.nullable ? 1 : 0}" ${disabled ? 'disabled' : ''}>${opts}</select>${ICON_CHEVRON}</div>`
    }
    case 'hotkey': {
      const text = typeof value === 'string' ? value : ''
      if (state.capturing === field.path) {
        return `<div class="kb-capture-box" id="${id}">
          <span class="kb-capture-prompt">按下组合键…</span>
          <button type="button" class="btn sm ghost" data-hotkey-cancel="1">取消</button>
        </div>`
      }
      return `<div class="kb-pills"><span class="kb-pill">
        <button type="button" id="${id}" class="kb-pill-key${text ? '' : ' is-empty'}" data-hotkey-capture="${path}" title="点击重新录制">${esc(text || '未设置')}</button>
        ${text ? `<button type="button" class="kb-pill-remove" data-hotkey-clear="${path}" title="清除快捷键" aria-label="清除快捷键">×</button>` : ''}
      </span></div>`
    }
    case 'number': {
      const shown = value == null ? '' : String(value)
      return `<input id="${id}" class="input small" type="number" data-path="${path}" data-kind="number" data-nullable="${field.nullable ? 1 : 0}" ${field.min != null ? `min="${field.min}"` : ''} ${field.max != null ? `max="${field.max}"` : ''} value="${esc(shown)}" placeholder="${esc(field.placeholder ?? '')}" ${disabled ? 'disabled' : ''}>${
        field.unit ? `<span class="unit">${esc(field.unit)}</span>` : ''
      }`
    }
    default: {
      const shown = value == null ? '' : String(value)
      const input = `<input id="${id}" class="input${field.mono ? ' mono' : ''}" type="text" data-path="${path}" data-kind="text" data-nullable="${field.nullable ? 1 : 0}" value="${esc(shown)}" placeholder="${esc(field.placeholder ?? '')}" ${disabled ? 'disabled' : ''}>`
      if (!field.browse) return input
      return `<div class="input-with-browse">${input}<button type="button" class="btn sm ghost browse-btn" data-browse-path="${field.browse}" data-browse-target="${path}" ${disabled ? 'disabled' : ''}>${field.browse === 'directory' ? '浏览…' : '选择文件…'}</button></div>`
    }
  }
}

/// 某个配置对象里这一行实际显示的值：配置留空但有效值来自自动推导时
/// （如歌词显示模式的「自动」），按推导结果比较，避免显式选回同一个值后
/// 仍被判成有改动。
function fieldValueIn(field: Field, source: Record<string, unknown>): unknown {
  if (field.synthetic) return field.synthetic.read(source)
  const own = getPath(source, field.path)
  if (own == null && field.effective) return field.effective(source)
  return own
}

function fieldValue(field: Field): unknown {
  return fieldValueIn(field, state.settings)
}

/// 相对默认值有改动（决定是否显示「恢复默认」按钮）。
function fieldModified(field: Field): boolean {
  return !sameJson(
    normalized(fieldValueIn(field, state.settings)),
    normalized(fieldValueIn(field, state.defaults)),
  )
}

/// 相对上次保存有改动（未保存）：决定橙点、「只看未保存」过滤与页签橙点。
function fieldUnsaved(field: Field): boolean {
  return !sameJson(
    normalized(fieldValueIn(field, state.settings)),
    normalized(fieldValueIn(field, state.saved)),
  )
}

/// 依赖 ViceHook 的设置项：没装（或文件里的导出不全）时灰显，装了才让改。
const VICEHOOK_FIELDS = new Set(['npc_nearby_lines'])

function vicehookUsable(): boolean {
  const status = state.vicehook
  return Boolean(status && status.installed && status.exports_ok)
}

/// 当前识别方式对识别资源的要求：装「省空间」行不行、哪一档是硬要求。
///
/// 资源页与设置页都从这里取一句话，不再各写各的：
/// - 「只用声纹识别」：必须装「完整」（省空间版没有声纹识别库，一点字幕都不会有）；
/// - 「只用游戏内获取」：装「省空间」就够（前提是游戏内获取组件可用）；
/// - 「自动」：组件可用时装「省空间」就够，组件不可用时只能靠声纹识别回退，必须装「完整」。
interface ResourceRequirement {
  /** 装「省空间」能不能用。 */
  slimWorks: boolean
  /** 必须装「完整」才不会有字幕。 */
  needsFull: boolean
  /** 一句话说明，显示在资源页。 */
  label: string
}

function resourceRequirement(): ResourceRequirement {
  const mode = recognitionModeChoice(state.settings)
  if (mode === 'voiceprint') {
    return {
      slimWorks: false,
      needsFull: true,
      label: '当前识别方式是「只用声纹识别」：识别库必须装「完整」（含声纹识别库），省空间版不会有字幕。',
    }
  }
  if (mode === 'game_data') {
    return {
      slimWorks: true,
      needsFull: false,
      label: '当前识别方式是「只用游戏内获取」：识别库装「省空间」就够（需要游戏内获取组件可用）；装「完整」也行，只是体积大很多。',
    }
  }
  const usable = vicehookUsable()
  return {
    slimWorks: usable,
    needsFull: !usable,
    label: usable
      ? '当前识别方式是「自动」：游戏内获取组件可用时装「省空间」就够；组件不可用时要靠声纹识别回退，那时必须装「完整」。'
      : '当前识别方式是「自动」，但现在没有可用的游戏内获取组件：必须装「完整」，否则回退不了。',
  }
}

/// 第一次拿到资源清单时，把「怎么装」初始化成用户实际装的那一档：
/// 已装频道的方式一致就照它，一个都没装（或装得参差不齐）就按当前识别方式
/// 需要的那一档。用户手动点过就不再覆盖——否则一刷新资源页就把选择改回去了。
function syncInstallMode(): void {
  if (state.installModeTouched) return
  const installed = state.updates?.installed ?? {}
  const modes = new Set<'slim' | 'full'>()
  for (const key of Object.keys(installed)) {
    const info = installed[key]
    if (info?.installed) modes.add(info.mode ?? 'full')
  }
  if (modes.size === 1) {
    state.installMode = [...modes][0]
  } else if (modes.size === 0) {
    state.installMode = resourceRequirement().needsFull ? 'full' : 'slim'
  }
}

function rowHtml(field: Field): string {
  const value = fieldValue(field)
  const modified = fieldUnsaved(field)
  const differs = fieldModified(field)
  // ViceHook 还没检测完（或检测失败）时先不灰，免得页面闪一下；检测结果出来后
  // 没有安装或导出不全就把这几个开关置灰。已经打开的「从游戏里直接读取」始终允许关掉。
  const vicehookLocked =
    VICEHOOK_FIELDS.has(field.path) && state.vicehook !== null && !vicehookUsable()
  const canTurnOff = field.path === 'game_data' && getPath(state.settings, 'game_data') === true
  const disabled =
    (field.disabled?.(state.settings) ?? false) || (vicehookLocked && !canTurnOff)
  const hint = field.hint?.(state.settings)
  const conflict = field.control === 'hotkey' ? hotkeyConflict(field.path) : null
  const id = safeId(field.path)
  return `<div class="setting-row${modified ? ' is-modified' : ''}${disabled ? ' is-dimmed' : ''}" data-row-key="${esc(field.path)}">
    <div class="setting-info">
      <div class="setting-label-line">
        <label class="setting-label" for="${id}">${markText(field.label)}</label>
        ${field.badge ? `<span class="row-badge">${esc(field.badge)}</span>` : ''}
      </div>
      ${field.desc ? `<p class="setting-desc">${markText(field.desc)}</p>` : ''}
      ${hint ? `<p class="setting-desc">${markText(hint)}</p>` : ''}
      ${field.path === 'recognition_mode' ? `<div class="game-data-status" id="game-data-status">${gameDataStatusLines().map((line) => `<p class="setting-desc">${esc(line)}</p>`).join('')}</div>` : ''}
      ${conflict ? `<p class="setting-desc kb-warn">与「${esc(hotkeyLabel(conflict))}」重复，保存前请改掉其中一个。</p>` : ''}
    </div>
    <div class="setting-control-cell${field.wide ? ' wide' : ''}">
      ${controlHtml(field, value, disabled, id)}
      <button type="button" class="revert-btn" data-revert="${esc(field.path)}" title="恢复默认" aria-label="恢复默认" ${differs ? '' : 'hidden'}>${ICON_REVERT}</button>
    </div>
  </div>`
}

function matchesSearch(label: string, desc: string): boolean {
  const term = state.search.trim().toLowerCase()
  if (!term) return true
  return label.toLowerCase().includes(term) || desc.toLowerCase().includes(term)
}

const noMatch = (): string => `<div class="placeholder"><p>没有匹配的设置项。</p></div>`

function renderSections(tab: TabDef): string {
  return (tab.sections ?? [])
    .map((section) => {
      const rows = section.fields
        .filter((f) => matchesSearch(f.label, f.desc ?? ''))
        .filter((f) => !state.changedOnly || fieldUnsaved(f))
        .map(rowHtml)
      if (!rows.length) return ''
      return `<section class="adv-section card"><h3 class="adv-section-title">${esc(section.title)}</h3>${
        section.desc ? `<p class="section-desc">${esc(section.desc)}</p>` : ''
      }<div class="flat-rows">${rows.join('')}</div></section>`
    })
    .join('')
}

// ---------------------------------------------------------------- 频道状态页

function channelStatusText(channel: string): { resource: string; live: string } {
  const entry = state.channelLive?.channels[channel]
  if (entry) return { resource: `识别库：${entry.resource}`, live: `游戏内：${entry.live}` }
  const info = state.resources?.channels[channel]
  const resource = !info
    ? '识别库：读取中…'
    : info.error
      ? '识别库状态读取失败'
      : info.installed
        ? `识别库：已安装${info.version ? ` ${info.version}` : ''}`
        : '识别库：未安装'
  return { resource, live: '游戏内：—' }
}

/// 把轮询到的频道状态写进当前 DOM（不整页重绘，避免打断快捷键录制等操作）。
function patchChannelLive(): void {
  if (state.page !== 'channels' || !state.channelLive) return
  const live = state.channelLive
  for (const [key, entry] of Object.entries(live.channels)) {
    const res = document.getElementById(`ch-res-${key}`)
    if (res) {
      const detail = entry.live === '加载失败' && entry.detail ? `（${entry.detail}）` : ''
      res.textContent = `识别库：${entry.resource}${detail}`
      res.classList.toggle('kb-warn', entry.resource === '加载失败' || entry.live === '加载失败')
    }
    const liveEl = document.getElementById(`ch-live-${key}`)
    if (liveEl) liveEl.textContent = `游戏内：${entry.live}`
    const pathEl = document.getElementById(`ch-path-${key}`)
    if (pathEl) pathEl.textContent = channelPathLabel(key)
  }
  const note = document.getElementById('channels-live-note')
  if (note) note.textContent = live.note
  patchGameDataStatus()
  patchRecognitionMode()
}

/// 只更新「当前识别方式」那一行，以及顶栏常驻的识别方式标签。
function patchRecognitionMode(): void {
  const element = document.getElementById('recognition-mode')
  if (element) element.textContent = `当前识别方式：${recognitionModeText()}`
  const chip = document.getElementById('recognition-chip')
  if (chip) {
    chip.textContent = recognitionModeShort()
    chip.title = recognitionModeText()
    chip.dataset.mode = recognitionModeKind()
  }
}

/// 拉取一次频道状态（进入频道页与定时轮询时调用）。
export async function refreshChannelLive(): Promise<void> {
  if (state.page !== 'channels') return
  try {
    const live = await channelLive(state.settings)
    if (state.page !== 'channels') return
    state.channelLive = live
    patchChannelLive()
  } catch {
    // 读取失败保留上一次显示，不打断界面
  }
}

function renderChannelsPage(): string {
  const rows = CHANNEL_ROWS.filter((row) => matchesSearch(row.label, row.desc))
    .filter((row) => !state.changedOnly || isUnsaved([`channels.${row.channel}`, `channel_hotkeys.${row.index}`]))
    .map((row) => {
    const toggle: Field = { path: `channels.${row.channel}`, label: `${row.label} 默认显示`, control: 'toggle' }
    const hotkey: Field = {
      path: `channel_hotkeys.${row.index}`,
      label: `${row.label} 切换快捷键`,
      control: 'hotkey',
    }
    const conflict = hotkeyConflict(hotkey.path)
    const unsaved = isUnsaved([toggle.path, hotkey.path])
    const status = channelStatusText(row.channel)
    const entry = state.channelLive?.channels[row.channel]
    const warn = entry?.resource === '加载失败' || entry?.live === '加载失败'
    return `<div class="channel-row${unsaved ? ' is-modified' : ''}" data-row-key="${esc(row.label)}">
      <div class="channel-name">
        <span class="mod-name">${markText(row.label)}</span>
        <span class="channel-desc">${markText(row.desc)}</span>
        ${conflict ? `<span class="channel-desc kb-warn">快捷键与「${esc(hotkeyLabel(conflict))}」重复</span>` : ''}
      </div>
      <div class="mod-cell">${controlHtml(toggle, getPath(state.settings, toggle.path), false, safeId(toggle.path))}</div>
      <div class="mod-cell">${controlHtml(hotkey, getPath(state.settings, hotkey.path), false, safeId(hotkey.path))}</div>
      <div class="channel-status">
        <span class="channel-desc${warn ? ' kb-warn' : ''}" id="ch-res-${row.channel}">${esc(status.resource)}</span>
        <span class="channel-desc" id="ch-live-${row.channel}">${esc(status.live)}</span>
        <span class="channel-desc" id="ch-path-${row.channel}">${esc(channelPathLabel(row.channel))}</span>
      </div>
    </div>`
  })
  const note = state.channelLive?.note ?? ''
  const table = rows.length
    ? `<section class="adv-section card"><h3 class="adv-section-title">频道、默认显示与切换快捷键</h3>
        <p class="section-desc">默认显示＝进入游戏时的初始显示状态；游戏里可用对应的切换快捷键临时开关该频道。快捷键留空表示不绑定，且不要与全局快捷键重复。</p>
        <p class="channel-live-note" id="recognition-mode">${esc(`当前识别方式：${recognitionModeText()}`)}</p>
        <div class="mod-table">
          <div class="channel-head"><span>频道</span><span>默认显示</span><span>切换快捷键</span><span>资源 / 游戏内状态</span></div>
          ${rows.join('')}
        </div>
        <p class="channel-live-note" id="channels-live-note">${esc(note)}</p>
      </section>`
    : ''
  return table + renderSections(tabs.find((t) => t.id === 'channels')!) || noMatch()
}

// ---------------------------------------------------------------- 字体页

function fontOptionsField(block: string): Field {
  const fonts = state.boot?.fonts ?? []
  const options: FieldOpts[] = [
    { value: '', label: '自动（中英分开）' },
    ...fonts.filter((f) => f !== '自动（中英分开）').map((f) => ({ value: f, label: f })),
  ]
  // 配置里已有、但本机字体列表里没有的字体保留在末尾，免得保存时被悄悄换掉。
  for (const row of FONT_ROWS) {
    const family = getPath(state.settings, `subtitle_styles.blocks.${row.block}.font_family`)
    if (typeof family === 'string' && family && !options.some((opt) => opt.value === family)) {
      options.push({ value: family, label: family })
    }
  }
  return {
    path: `subtitle_styles.blocks.${block}.font_family`,
    label: '字体',
    control: 'select',
    options,
    nullable: true,
  }
}

function fontExtraFields(): Field[] {
  return [
    {
      path: 'subtitle_styles.lyrics_mode',
      label: '歌词显示模式',
      desc: '不手动指定时按歌词方位自动决定（顶部/底部或紧凑布局用单行，其余用滚动）；这里可以固定为 QQ 式滚动歌词或单行歌词，点行尾的恢复默认回到自动',
      control: 'select',
      nullable: true,
      options: [
        { value: 'scroll', label: 'QQ 式滚动歌词' },
        { value: 'single-line', label: '单行歌词' },
      ],
      // 配置里留空（自动）时，按当前实际生效的模式显示选中项。
      // 比较 saved/defaults 时不能借用当前预览/启动值，要按那个配置本身推算。
      effective: (s) => {
        const own = getPath(s, 'subtitle_styles.lyrics_mode')
        if (own === 'scroll' || own === 'single-line') return own
        const boot = state.boot
        if (
          boot &&
          s === state.settings &&
          sameJson(own, getPath(boot.settings, 'subtitle_styles.lyrics_mode')) &&
          (boot.lyricsMode === 'scroll' || boot.lyricsMode === 'single-line')
        ) {
          return boot.lyricsMode
        }
        if (s === state.settings) {
          const preview = state.preview?.lyrics?.mode
          if (preview === 'scroll' || preview === 'single-line') return preview
        }
        const position = getPath(s, 'subtitle_styles.lyrics_position')
        return position === 'top' || position === 'bottom' ? 'single-line' : 'scroll'
      },
    },
    {
      path: 'subtitle_styles.caption_history',
      label: '字幕历史',
      desc: '电台、NPC 对白与警频的历史句在停顿后清除还是继续保留（音乐歌词不受影响）',
      control: 'segmented',
      options: [
        { value: 'clear', label: '停顿后清除' },
        { value: 'keep', label: '停顿后保留' },
      ],
    },
    {
      path: 'subtitle_styles.blocks.lyrics.music_note',
      label: '音乐符号（歌词两端）',
      desc: '歌词行两端的符号，单个字符（如 ♪ ♫ ♩ ♬ 🎵）；留空用默认 ♪',
      control: 'text',
      nullable: true,
      placeholder: '♪',
      wide: true,
      hint: (s) => {
        const note = getPath(s, 'subtitle_styles.blocks.lyrics.music_note')
        const shown = typeof note === 'string' && note.trim() ? note.trim() : '♪'
        return `预览：${shown} 歌词正文 ${shown}`
      },
    },
  ]
}

function fontRowPaths(row: (typeof FONT_ROWS)[number]): string[] {
  const base = `subtitle_styles.blocks.${row.block}`
  return [
    `${base}.font_family`,
    `${base}.letter_spacing`,
    ...(row.channel ? [`subtitle_styles.${row.channel}.display`] : []),
  ]
}

function renderFontPage(): string {
  const rows = FONT_ROWS.filter((row) => matchesSearch(row.label, ''))
    .filter((row) => !state.changedOnly || isUnsaved(fontRowPaths(row)))
    .map((row) => {
    const font = fontOptionsField(row.block)
    const spacing: Field = {
      path: `subtitle_styles.blocks.${row.block}.letter_spacing`,
      label: '字间距',
      control: 'number',
      min: -2,
      max: 12,
      unit: 'px',
      placeholder: '0',
    }
    const display = row.channel ? channelDisplayField(row.channel, state.settings) : undefined
    const cell = (field: Field | undefined, placeholder: string): string => {
      if (!field) return `<span class="fg-cell muted">${placeholder}</span>`
      return `<div class="mod-cell" title="${esc(field.label)}">${controlHtml(field, getPath(state.settings, field.path), false, safeId(field.path))}</div>`
    }
    return `<div class="font-row${isUnsaved(fontRowPaths(row)) ? ' is-modified' : ''}" data-row-key="${esc(row.label)}">
      <span class="mod-name">${markText(row.label)}</span>
      ${cell(font, '—')}
      ${cell(spacing, '—')}
      ${cell(display, '—')}
    </div>`
  })
  const extras = fontExtraFields()
    .filter((f) => matchesSearch(f.label, f.desc ?? ''))
    .filter((f) => !state.changedOnly || fieldUnsaved(f))
    .map(rowHtml)
    .join('')

  const table = rows.length
    ? `<section class="adv-section card"><h3 class="adv-section-title">分频道字体与语言</h3>
        <p class="section-desc">每行一个区域。字体：自动＝中英文分别用推荐字体（随包的 Source Han Sans SC 与 Roboto Condensed）；字间距 −2 到 12 像素；显示语言：跟随全局＝用「通用」页的显示方式。</p>
        <div class="mod-table">
          <div class="font-head"><span>频道</span><span>字体</span><span>字间距</span><span>显示语言</span></div>
          ${rows.join('')}
        </div>
      </section>`
    : ''
  const extraSection = extras
    ? `<section class="adv-section card"><h3 class="adv-section-title">歌词与字幕历史</h3><div class="flat-rows">${extras}</div></section>`
    : ''
  return table + extraSection || `<div class="placeholder"><p>没有匹配的设置项。</p></div>`
}

// ---------------------------------------------------------------- 配色页

function appearancePaths(block: string): string[] {
  const base = `subtitle_styles.blocks.${block}`
  return [
    `${base}.paint.prefix.color`,
    `${base}.paint.prefix.opacity`,
    `${base}.paint.prefix_size`,
    `${base}.paint.body.color`,
    `${base}.paint.body.opacity`,
    `${base}.text_size`,
  ]
}

function colorField(path: string, defaultHex: string, label: string): string {
  const raw = getPath(state.settings, path)
  const hex = Array.isArray(raw) ? rgbToHex(raw as number[]) : ''
  return `<div class="color-cell" title="${esc(label)}">
    <input type="color" class="swatch-picker" data-color-path="${esc(path)}" value="${hex || defaultHex}" aria-label="${esc(label)} 颜色" title="${hex ? '点击取色' : `当前为默认色 ${defaultHex}，留空即跟随默认`}">
    <input class="input hex" type="text" data-path="${esc(path)}" data-kind="color" data-nullable="1" value="${esc(hex)}" placeholder="${defaultHex}" aria-label="${esc(label)} 色值">
  </div>`
}

function numberCell(path: string, min: number, max: number, nullable: boolean, placeholder = ''): string {
  const raw = getPath(state.settings, path)
  const shown = raw == null ? '' : String(raw)
  const title = placeholder && shown === '' ? `留空使用默认值 ${placeholder}` : ''
  return `<input class="input small" type="number" data-path="${esc(path)}" data-kind="number" data-nullable="${nullable ? 1 : 0}" min="${min}" max="${max}" value="${esc(shown)}" placeholder="${esc(placeholder)}"${title ? ` title="${esc(title)}"` : ''}>`
}

function renderAppearancePage(): string {
  const upstream = policeIsUpstream(state.settings)
  const inkSet = upstream ? state.boot?.inks.upstream : state.boot?.inks.persistent
  const defaults = (upstream ? state.boot?.panelDefaults.upstream : state.boot?.panelDefaults.persistent) ?? {}

  const sheet = (rows: typeof APPEARANCE_ROWS): string => {
    const body = rows
      .filter((row) => matchesSearch(row.label, row.role))
      .filter((row) => !state.changedOnly || isUnsaved(appearancePaths(row.block)))
      .map((row) => {
        const base = `subtitle_styles.blocks.${row.block}`
        const inks = inkSet?.[row.block] ?? { prefix: '#FFFFFF', body: '#FFFFFF' }
        const panel = defaults[row.block]
        const extra: string[] = []
        if (row.block === 'policeRadio' || row.block === 'policeStatus') {
          const sub =
            row.block === 'policeStatus'
              ? upstream
                ? '分组标签、年龄、徽标、支援芯片'
                : '年龄列、时间列、特征标签、页码'
              : '原文行'
          extra.push(
            `<label><span class="extra-label">小字字号<small>${sub}</small></span>${numberCell(`${base}.secondary_text_size`, 8, 80, true, panel ? String(panel.secondarySize) : '')}<span class="unit">px</span></label>`,
          )
        }
        if (row.block === 'policeStatus') {
          extra.push(
            `<label><span class="extra-label">卡片标题字号<small>留空＝按正文自动排版</small></span>${numberCell(`${base}.heading_text_size`, 8, 80, true, panel ? String(panel.headingSize) : '')}<span class="unit">px</span></label>`,
          )
        }
        const modified = isUnsaved(appearancePaths(row.block))
        return `<div class="mod-row${modified ? ' is-modified' : ''}" data-row-key="${esc(row.label)}">
          <div class="mod-label">
            <span class="mod-name">${markText(row.label)}</span>
            <span class="mod-sub">${esc(row.role)}</span>
          </div>
          <div class="mod-cell">${colorField(`${base}.paint.prefix.color`, inks.prefix, `${row.label}标题／标签`)}</div>
          <div class="mod-cell">${numberCell(`${base}.paint.prefix.opacity`, 0, 100, false, '100')}</div>
          <div class="mod-cell">${numberCell(`${base}.paint.prefix_size`, 8, 80, true, panel ? String(panel.prefixSize) : '')}</div>
          <div class="mod-cell">${colorField(`${base}.paint.body.color`, inks.body, `${row.label}正文`)}</div>
          <div class="mod-cell">${numberCell(`${base}.paint.body.opacity`, 0, 100, false, '100')}</div>
          <div class="mod-cell">${numberCell(`${base}.text_size`, 8, 80, true, panel ? String(panel.fontSize) : '')}</div>
          ${extra.length ? `<div class="mod-extra">${extra.join('')}</div>` : ''}
        </div>`
      })
      .join('')
    if (!body) return ''
    return `<div class="mod-table">
      <div class="mod-groups">
        <span></span>
        <span class="grp">标题／标签（旧称段名）</span>
        <span class="grp">正文</span>
      </div>
      <div class="mod-head">
        <span>区域</span><span>颜色</span><span>不透明度 %</span><span>字号 px</span>
        <span>颜色</span><span>不透明度 %</span><span>字号 px</span>
      </div>
      ${body}
    </div>`
  }

  const subtitleSheet = sheet(APPEARANCE_ROWS.filter((row) => row.group === 'subtitle'))
  const policeSheet = sheet(APPEARANCE_ROWS.filter((row) => row.group === 'police'))

  const subtitleCard = subtitleSheet
    ? `<section class="adv-section card"><h3 class="adv-section-title">字幕区域（对白与歌词）</h3>
        <p class="section-desc">每行一个区域：「标题／标签」控制频道前缀、说话人标签与图标（旧称段名），「正文」控制对白或歌词本身。颜色与字号留空＝跟随默认（灰色斜体数字是默认值）；不透明度 0–100；字号以 1920×1080 画面为基准。</p>
        ${subtitleSheet}
      </section>`
    : ''
  const policeCard = policeSheet
    ? `<section class="adv-section card"><h3 class="adv-section-title">警频与警情卡</h3>
        <p class="section-desc">${
          upstream
            ? '「标题／标签」控制说话人标签、角色标签与卡片分组标题，「正文」控制播报内容与卡片正文。小字用于标签、徽标、支援芯片与警频原文行；卡片标题留空时按正文字号自动排版。'
            : '「标题／标签」控制说话人标签与卡片分组标题，「正文」控制播报内容与卡片正文。小字用于警频原文行，以及卡片里的年龄列、时间列、特征标签与页码；卡片标题留空时按正文字号自动排版。'
        }</p>
        ${policeSheet}
      </section>`
    : ''
  return subtitleCard + policeCard || noMatch()
}

// ---------------------------------------------------------------- 位置预览（按旧设置程序还原）

const LP_LABELS: Record<string, string> = {
  dialogue: '电台字幕',
  lyrics: '音乐歌词',
  npc: 'NPC 对白',
  policeRadio: '警频播报',
  policeStatus: '警情卡',
}
/// Module::ALL 的顺序
const LP_ORDER = ['dialogue', 'lyrics', 'npc', 'policeRadio', 'policeStatus']
// 旧设置程序的画布坐标：512×288 设计单位（16:9）
const LP_W = 512
const LP_H = 288
const LP_GRIP = 12 // 边缘拖拽容差（画布单位）：手柄小的时候更容易抓住

type LpGesture = 'move' | 'width' | 'height' | 'both'
const LP_CURSOR: Record<LpGesture, string> = {
  move: 'move',
  width: 'ew-resize',
  height: 'ns-resize',
  both: 'nwse-resize',
}

let lpDragging = false
let previewError = false
let resourceError = false

const previewModule = (key: string) => state.preview?.modules[key]

/// 歌词当前呈现方式（来自后端 `lyrics_mode(layout)`）：顶部/底部是单行横排，
/// 左右是侧边滚动；「跟随布局」时随布局文件里的歌词锚点切换。
function lpLyricsLabel(): string {
  const lyrics = state.preview?.lyrics
  if (!lyrics) return ''
  const single = lyrics.mode === 'single-line'
  let text: string
  switch (lyrics.position) {
    case 'left':
      text = single ? '歌词：左侧横排' : '歌词：左侧滚动'
      break
    case 'right':
      text = single ? '歌词：右侧横排' : '歌词：右侧滚动'
      break
    case 'top':
      text = '歌词：顶部横排'
      break
    case 'bottom':
      text = '歌词：底部横排'
      break
    default:
      text = single ? '歌词：跟随布局 · 横排' : '歌词：跟随布局 · 侧边滚动'
  }
  // 单行横排歌词与电台字幕框相交时，两者共用同一块显示区。
  const lyricsBox = previewModule('lyrics')
  const dialogueBox = previewModule('dialogue')
  if (
    single &&
    lyricsBox &&
    dialogueBox &&
    lyricsBox.pxX < dialogueBox.pxX + dialogueBox.pxWidth &&
    dialogueBox.pxX < lyricsBox.pxX + lyricsBox.pxWidth &&
    lyricsBox.pxY < dialogueBox.pxY + dialogueBox.pxHeight &&
    dialogueBox.pxY < lyricsBox.pxY + lyricsBox.pxHeight
  ) {
    text += ' · 与电台字幕共用区域'
  }
  return text
}

// ---------------------------------------------------------------- 位置预览：样例字幕（参考上游的真实样式预览）

type LpDisplay = 'translation' | 'source' | 'bilingual'

interface LpSample {
  prefix?: string
  text: string
  original?: string
}

/// 当前区域的显示语言（频道单独设置优先，其次全局 display）。
function lpDisplayOf(channel: string): LpDisplay {
  const own = getPath(state.settings, `subtitle_styles.${channel}.display`)
  const raw = typeof own === 'string' && own ? own : getPath(state.settings, 'display')
  return raw === 'source' || raw === 'bilingual' ? raw : 'translation'
}

/// 当前区域的墨色：设置里填的值优先，留空用默认色（随警情卡外观切换）。
function lpInk(block: string, role: 'prefix' | 'body'): { color: string; opacity: number } {
  const inkSet = policeIsUpstream(state.settings) ? state.boot?.inks.upstream : state.boot?.inks.persistent
  const fallback = inkSet?.[block]?.[role] ?? '#FFFFFF'
  const base = `subtitle_styles.blocks.${block}.paint.${role}`
  const raw = getPath(state.settings, `${base}.color`)
  const color = Array.isArray(raw) ? rgbToHex(raw as number[]) : fallback
  const opacity = getPath(state.settings, `${base}.opacity`)
  return { color, opacity: typeof opacity === 'number' ? Math.max(0, Math.min(1, opacity / 100)) : 1 }
}

/// 当前区域字体：自动（中英分开）时用内置的 Roboto Condensed + 思源黑体。
function lpFontOf(block: string): string {
  const raw = String(getPath(state.settings, `subtitle_styles.blocks.${block}.font_family`) ?? '')
  if (!raw || raw === '自动（中英分开）') return 'var(--font-sans)'
  return `"${raw.replace(/["\\]/g, '')}", var(--font-sans)`
}

/// 样例文案与 Windows `PreviewPainter` 的 `draw_sample` 用的是同一组句子。
const LP_SAMPLE_DIALOGUE: { history: LpSample[]; current: LpSample } = {
  history: [
    {
      prefix: '播客',
      text: '施工方补充说，如果今晚天气允许，他们会尽量提前一小时拆除围挡，请留意最新路况播报。',
      original: 'The contractor may remove the barriers an hour early if weather holds, so watch the latest traffic report.',
    },
    {
      prefix: '电台',
      text: '还有听众问夜里隧道安不安全，交警说灯光偏暗但通行正常，骑车经过记得开灯。',
      original: 'A listener asked about the tunnel at night; police say it is dim but open, so cyclists should use lights.',
    },
  ],
  current: {
    prefix: '电台',
    text: '滨海路车多，出发前记得看看路况。',
    original: 'Check traffic before taking the coast road.',
  },
}

const LP_SAMPLE_NPC: { history: LpSample[]; current: LpSample } = {
  history: [
    {
      prefix: '路人',
      text: '要是店里没有你要的充电线，就问一下老板，他柜台下面还放着一箱没拆封的配件。',
      original: 'If they do not have the cable you need, ask the owner, he keeps an unopened box of accessories under the counter.',
    },
    {
      prefix: '路人',
      text: '我得赶紧过去了，谢谢你指路，这么晚还能碰到人问清楚，真是帮了大忙。',
      original: 'I should get going, thanks for the directions; it is lucky to find someone to ask this late, you really helped.',
    },
  ],
  current: {
    prefix: '路人',
    text: '便利店就在前面那个路口。',
    original: 'The store is at the next corner.',
  },
}

const LP_SAMPLE_POLICE: LpSample[] = [
  { prefix: '调度', text: '各单位注意，最后位置在旧码头。', original: 'All units, last seen at the old pier.' },
  {
    prefix: '警员',
    text: '地面单位已到达旧码头入口，正在封锁两侧通道。',
    original: 'Ground unit has reached the old pier entrance and is closing both access lanes.',
  },
]

const LP_SAMPLE_LYRICS = {
  title: '沿海夜路',
  artist: '示例歌手',
  prev: { text: '路灯在身后亮起', original: 'The streetlights come on' },
  current: { text: '沿着海岸走到天亮', original: 'Follow the coast until dawn' },
  next: { text: '风还没停', original: 'The wind keeps blowing' },
}

const LP_SAMPLE_STATUS: { label: string; lines: string[] }[] = [
  { label: '现场', lines: ['深蓝色绝致刺刑官 · 向北行驶', '目击者报告：西风群岛'] },
  { label: '威胁', lines: ['目击者报告持械'] },
  { label: '嫌犯 A', lines: ['白人男性 · 30 多岁 · 短发'] },
  { label: '警方行动', lines: ['空中单位 · 在途'] },
]

function lpSampleLine(sample: LpSample, display: LpDisplay, cls = ''): string {
  const main = display === 'source' ? sample.original ?? sample.text : sample.text
  const sub = display === 'bilingual' ? sample.original ?? '' : ''
  const prefix = sample.prefix ? `<span class="lp-pfx">${esc(sample.prefix)}</span>` : ''
  return `<div class="lp-line${cls ? ` ${cls}` : ''}">${prefix}<span class="lp-txt">${esc(main)}${
    sub ? `<span class="lp-sub">${esc(sub)}</span>` : ''
  }</span></div>`
}

/// 每个模块框里的样例字幕：用当前设置的字号、字距、颜色与字体画在框内
/// （Windows 真实帧到达后由 `.has-image` 隐藏）。尺寸统一换算成 `cqw`，
/// 随画布等比缩放，与 1920×1080 设计像素一一对应。
function lpSampleHtml(key: string): string {
  const m = previewModule(key)
  if (!m || !m.paint) return ''
  const cqw = (px: number): string => `${Math.max(0.12, px / 19.2).toFixed(3)}cqw`
  const body = lpInk(key, 'body')
  const prefix = lpInk(key, 'prefix')
  const style = [
    `--fs:${cqw(m.fontSize)}`,
    `--pfs:${cqw(m.prefixSize)}`,
    `--sfs:${cqw(m.secondarySize)}`,
    `--hfs:${cqw(m.headingSize)}`,
    `--ls:${cqw(m.letterSpacing)}`,
    `--body:${body.color}`,
    `--prefix:${prefix.color}`,
    `--bo:${body.opacity.toFixed(3)}`,
    `--po:${prefix.opacity.toFixed(3)}`,
    `--ff:${lpFontOf(key)}`,
  ].join(';')
  let inner = ''
  let extra = ''
  if (key === 'dialogue' || key === 'npc') {
    const sample = key === 'dialogue' ? LP_SAMPLE_DIALOGUE : LP_SAMPLE_NPC
    const display = lpDisplayOf(key === 'dialogue' ? 'radio' : 'npc')
    inner =
      sample.history.map((line) => lpSampleLine(line, display, 'is-history')).join('') +
      lpSampleLine(sample.current, display, 'is-current')
  } else if (key === 'policeRadio') {
    const display = lpDisplayOf('police')
    inner = LP_SAMPLE_POLICE.map((line) => lpSampleLine(line, display, 'is-current')).join('')
  } else if (key === 'lyrics') {
    const display = lpDisplayOf('music')
    const mode = state.preview?.lyrics?.mode ?? 'scroll'
    const position = state.preview?.lyrics?.position ?? 'follow-layout'
    const center = (m.pxX + m.pxWidth / 2) / 1920
    const note = String(getPath(state.settings, 'subtitle_styles.blocks.lyrics.music_note') ?? '♪')
    if (mode === 'single-line') {
      const current = LP_SAMPLE_LYRICS.current
      const main = display === 'source' ? current.original : current.text
      extra = ' is-single align-center'
      inner = `<span class="lp-pfx">${esc(note)}</span><span class="lp-txt">${esc(main)}</span><span class="lp-pfx">${esc(note)}</span>`
    } else {
      const align =
        position === 'left' || (position === 'follow-layout' && center <= 0.5)
          ? 'align-left'
          : position === 'top' || position === 'bottom'
            ? 'align-center'
            : 'align-right'
      const line = (sample: { text: string; original: string }, cls: string) =>
        lpSampleLine({ text: sample.text, original: sample.original }, display, cls)
      extra = ` ${align}`
      inner =
        `<div class="lp-lyrics-head"><b>${esc(LP_SAMPLE_LYRICS.title)}</b><span>${esc(LP_SAMPLE_LYRICS.artist)}</span></div>` +
        line(LP_SAMPLE_LYRICS.prev, 'is-history') +
        line(LP_SAMPLE_LYRICS.current, 'is-current') +
        line(LP_SAMPLE_LYRICS.next, 'is-history')
    }
  } else if (key === 'policeStatus') {
    inner = LP_SAMPLE_STATUS.map(
      (block) =>
        `<div class="lp-card-block"><span class="lp-card-label">${esc(block.label)}</span>${block.lines
          .map((text) => `<div class="lp-line">${esc(text)}</div>`)
          .join('')}</div>`,
    ).join('')
  }
  return `<div class="lp-sample lp-sample-${key}${extra}" style="${esc(style)}" aria-hidden="true">${inner}</div>`
}

function lpCanvasRect(key: string): [number, number, number, number] | null {
  const m = previewModule(key)
  if (!m) return null
  return [
    (m.pxX / 1920) * LP_W,
    (m.pxY / 1080) * LP_H,
    ((m.pxX + m.pxWidth) / 1920) * LP_W,
    ((m.pxY + m.pxHeight) / 1080) * LP_H,
  ]
}

/// 拖动时的对齐参考线（画布比例 0..1）：靠齐到画布边/中线或别的模块的边/中线。
let lpGuides: { v: number[]; h: number[] } = { v: [], h: [] }

function lpUpdateGuides(): void {
  const layer = document.getElementById('lp-guides')
  if (!layer) return
  const lines = [
    ...lpGuides.v.map((x) => `<span class="lp-guide is-v" style="left:${(x * 100).toFixed(3)}%"></span>`),
    ...lpGuides.h.map((y) => `<span class="lp-guide is-h" style="top:${(y * 100).toFixed(3)}%"></span>`),
  ]
  layer.innerHTML = lines.join('')
}

function lpClearGuides(): void {
  if (lpGuides.v.length || lpGuides.h.length) {
    lpGuides = { v: [], h: [] }
    lpUpdateGuides()
  }
}

/// 移动时的磁吸：把正在拖的框的左边/中线/右边对到画布或其他模块的边/中线上。
function lpSnapMove(
  module: string,
  width: number,
  height: number,
  x: number,
  y: number,
  viewW: number,
  viewH: number,
): { x: number; y: number; v: number[]; h: number[] } {
  const threshold = 8
  const vertical = [0, viewW / 2, viewW]
  const horizontal = [0, viewH / 2, viewH]
  for (const key of LP_ORDER) {
    if (key === module) continue
    const other = previewModule(key)
    if (!other) continue
    vertical.push(other.pxX, other.pxX + other.pxWidth / 2, other.pxX + other.pxWidth)
    horizontal.push(other.pxY, other.pxY + other.pxHeight / 2, other.pxY + other.pxHeight)
  }
  const best = (anchors: number[], lines: number[]): { delta: number; line: number | null } => {
    let result: { delta: number; line: number | null } = { delta: 0, line: null }
    for (const anchor of anchors) {
      for (const line of lines) {
        const delta = line - anchor
        if (Math.abs(delta) <= threshold && (result.line === null || Math.abs(delta) < Math.abs(result.delta))) {
          result = { delta, line }
        }
      }
    }
    return result
  }
  const sx = best([x, x + width / 2, x + width], vertical)
  const sy = best([y, y + height / 2, y + height], horizontal)
  const guides = { v: [] as number[], h: [] as number[] }
  if (sx.line !== null) guides.v.push(sx.line / viewW)
  if (sy.line !== null) guides.h.push(sy.line / viewH)
  return {
    x: Math.min(Math.max(x + sx.delta, 0), Math.max(0, viewW - width)),
    y: Math.min(Math.max(y + sy.delta, 0), Math.max(0, viewH - height)),
    v: guides.v,
    h: guides.h,
  }
}

/// 命中测试：先看选中模块的右/下边（缩放手势），再按绘制顺序倒着找模块框。
function lpTarget(x: number, y: number): { module: string; gesture: LpGesture } | null {
  const selected = state.selectedModule
  const bounds = lpCanvasRect(selected)
  if (bounds) {
    const [left, top, right, bottom] = bounds
    const underRight = Math.abs(x - right) <= LP_GRIP && y >= top - LP_GRIP && y <= bottom + LP_GRIP
    const underBottom = Math.abs(y - bottom) <= LP_GRIP && x >= left - LP_GRIP && x <= right + LP_GRIP
    const laidOut = !!state.preview?.hasLayout
    const reflow = selected === 'dialogue' || selected === 'npc'
    let gesture: LpGesture | null = null
    if (underRight && underBottom) gesture = 'both'
    else if (underRight) gesture = laidOut && !reflow ? null : 'width'
    else if (underBottom) gesture = laidOut ? null : 'height'
    if (gesture) return { module: selected, gesture }
  }
  const order = [...LP_ORDER.filter((key) => key !== selected), selected]
  const hit = ([l, t, r, b]: [number, number, number, number]) => x >= l && x < r && y >= t && y < b
  for (const key of [...order].reverse()) {
    const box = lpCanvasRect(key)
    if (box && hit(box)) return { module: key, gesture: 'move' }
  }
  return null
}

function lpPoint(stage: HTMLElement, event: { clientX: number; clientY: number }): [number, number] {
  const rect = stage.getBoundingClientRect()
  if (!(rect.width > 0) || !(rect.height > 0)) return [0, 0]
  return [((event.clientX - rect.left) / rect.width) * LP_W, ((event.clientY - rect.top) / rect.height) * LP_H]
}

/// 旧程序 `update_readout()` 的那一行读数：分段排版的 HTML。
function lpReadoutHtml(): string {
  const preview = state.preview
  const viewport = preview?.viewport ?? [1920, 1080]
  const source = '参考画面'
  const m = previewModule(state.selectedModule)
  if (!m) {
    return `<span class="rd"><i>${source}</i><b>${viewport[0]} × ${viewport[1]}</b></span><span class="rd dim">点选区域查看位置</span>`
  }
  const parts: string[] = [
    `<span class="rd"><i>${source}</i><b>${viewport[0]}×${viewport[1]}</b></span>`,
    `<span class="rd"><i>选区</i><b>${esc(LP_LABELS[state.selectedModule] ?? state.selectedModule)}</b></span>`,
    `<span class="rd"><i>位置</i><b>${m.pxX},${m.readoutY}</b></span>`,
    `<span class="rd"><i>区域</i><b>${m.pxWidth}×${m.pxHeight}</b><em>像素</em></span>`,
  ]
  if (preview?.hasLayout && m.scalePct != null) {
    parts.push(`<span class="rd"><i>缩放</i><b>${Math.round(m.scalePct)}%</b></span>`)
    if (m.wrapPct != null) parts.push(`<span class="rd"><i>换行</i><b>${Math.round(m.wrapPct)}%</b></span>`)
  }
  if (state.selectedModule === 'policeStatus') {
    parts.push(`<span class="rd dim">行数不适用（按内容条数）</span>`)
  } else if (typeof state.previewLines?.[state.selectedModule] === 'number') {
    parts.push(`<span class="rd"><i>可显示</i><b>${state.previewLines[state.selectedModule]}</b><em>行</em></span>`)
  }
  return parts.join('')
}

const lpPct = (value: number): string => `${value.toFixed(3)}%`

function lpBoxStyle(m: { pxX: number; pxY: number; pxWidth: number; pxHeight: number }): string {
  return `left:${lpPct((m.pxX / 1920) * 100)};top:${lpPct((m.pxY / 1080) * 100)};width:${lpPct((m.pxWidth / 1920) * 100)};height:${lpPct((m.pxHeight / 1080) * 100)}`
}

/// 选中模块的三个拖拽手柄：右边中点、下边中点、右下角。
function lpGripStyles(key: string): string[] {
  const bounds = lpCanvasRect(key)
  if (!bounds) return []
  const [left, top, right, bottom] = bounds
  const points: [number, number][] = [
    [right, (top + bottom) / 2],
    [(left + right) / 2, bottom],
    [right, bottom],
  ]
  return points.map(([x, y]) => `left:${lpPct((x / LP_W) * 100)};top:${lpPct((y / LP_H) * 100)}`)
}

/// 画布上只有模块框（框内是样例字幕）和选中模块的拖拽手柄——与上游一致，
/// 标签不压在画面上；选区在画布上方的模块条里。
function lpStageHtml(): string {
  const preview = state.preview
  if (!preview) return ''
  const selected = state.selectedModule
  const order = [...LP_ORDER.filter((key) => key !== selected), selected]
  const boxes = order
    .map((key) => {
      const m = previewModule(key)
      if (!m) return ''
      return `<div class="lp-box${key === selected ? ' is-selected' : ''}" data-lp-box="${key}" title="${esc(LP_LABELS[key] ?? key)}" style="${lpBoxStyle(m)}">${lpSampleHtml(key)}</div>`
    })
    .join('')
  const grips = lpGripStyles(selected)
    .map((style, index) => `<span class="lp-grip" data-lp-grip="${index}" style="${style}"></span>`)
    .join('')
  return `<div class="lp-guides" id="lp-guides" aria-hidden="true"></div>` + boxes + grips
}

/// 拖动过程中只更新几何相关的样式（不重建 DOM，也不重画整块画布）。
function lpUpdateDom(): void {
  const preview = state.preview
  if (!preview) return
  const selected = state.selectedModule
  for (const key of LP_ORDER) {
    const m = previewModule(key)
    if (!m) continue
    document.querySelector<HTMLElement>(`[data-lp-box="${key}"]`)?.setAttribute('style', lpBoxStyle(m))
  }
  const grips = lpGripStyles(selected)
  document.querySelectorAll<HTMLElement>('[data-lp-grip]').forEach((element, index) => {
    if (grips[index]) element.setAttribute('style', grips[index])
  })
  const mode = document.getElementById('lp-mode')
  if (mode) mode.textContent = lpLyricsLabel()
  const readout = document.getElementById('lp-readout')
  if (readout) readout.innerHTML = lpReadoutHtml()
}

function lpRedraw(): void {
  const overlay = document.getElementById('lp-overlay')
  if (overlay) overlay.innerHTML = lpStageHtml()
  const mode = document.getElementById('lp-mode')
  if (mode) mode.textContent = lpLyricsLabel()
  const readout = document.getElementById('lp-readout')
  if (readout) readout.innerHTML = lpReadoutHtml()
  paintPreviewCanvas()
}

/// 把模块几何写回本地预览状态并更新画布上的元素。
function lpSetModulePx(module: string, [x, y, width, height]: [number, number, number, number]): void {
  const m = previewModule(module)
  if (!m) return
  if (![x, y, width, height].every(Number.isFinite)) return
  m.pxX = Math.round(x)
  m.pxY = Math.round(y)
  m.pxWidth = Math.max(1, Math.round(width))
  m.pxHeight = Math.max(1, Math.round(height))
  m.x = m.pxX / 1920
  m.y = m.pxY / 1080
  m.width = m.pxWidth / 1920
  m.height = m.pxHeight / 1080
  m.readoutY = m.topAligned ? m.pxY : m.pxY + m.pxHeight
  lpUpdateDom()
  requestDragPreviewFrame()
}

/// 旧程序 `hud_layout::footprint` 的移植：1920×1080 上的名义尺寸。
function lpFootprint(module: string, x: number, y: number): [number, number] {
  if (module === 'dialogue' || module === 'npc') return [840, 128]
  if (module === 'lyrics') return y >= 0.6 && x >= 0.1 && x <= 0.65 ? [840, 96] : [396, 420]
  if (module === 'policeStatus') return [300, 568]
  return [620, 324]
}

/// 旧程序 `scale_after_drag` 的移植：角落拖动改整块缩放（50%–200%）。
function lpScaleAfterDrag(start: number, dx: number, dy: number, [width, height]: [number, number]): number {
  const denom = width * width + height * height
  const delta = denom > 0 ? (dx * width + dy * height) / denom : 0
  return Math.min(2, Math.max(0.5, start + delta))
}

/// 旧程序 `wrap_after_drag` 的移植：右边拖动改换行宽度（5% 一档）。
function lpWrapAfterDrag(module: string, nominal: number, scale: number, start: number, dx: number): number {
  if (module !== 'dialogue' && module !== 'npc') return start
  const clamped = Math.min(2, Math.max(0.5, scale))
  const step = nominal * clamped === 0 ? 0 : dx / (nominal * clamped)
  const requested = start + step
  const maxSteps = Math.min(30, Math.floor((1920 / (nominal * clamped)) * 20))
  return Math.min(Math.max(Math.round(requested * 20), 10), maxSteps) / 20
}

function lpStartDrag(event: PointerEvent, stage: HTMLElement, module: string, gesture: LpGesture): void {
  const preview = state.preview
  const m = previewModule(module)
  if (!preview || !m) return
  const origin: [number, number, number, number] = [m.pxX, m.pxY, m.pxWidth, m.pxHeight]
  const block = `subtitle_styles.blocks.${module}`
  const saved = {
    position: getPath(state.settings, `${block}.position`),
    size: getPath(state.settings, `${block}.size`),
    scale: getPath(state.settings, `${block}.scale`),
    wrap: getPath(state.settings, `${block}.wrap_width`),
  }
  const fileAnchor = m.file
  const laidOut = !!preview.hasLayout && !!fileAnchor
  const stageRect = stage.getBoundingClientRect()
  // 画布还没被量出尺寸（0 宽高）时不要开始拖：坐标换算会得出 NaN 并写坏配置。
  if (!(stageRect.width > 0) || !(stageRect.height > 0)) return
  const toCanvas = (ev: { clientX: number; clientY: number }): [number, number] => [
    ((ev.clientX - stageRect.left) / stageRect.width) * LP_W,
    ((ev.clientY - stageRect.top) / stageRect.height) * LP_H,
  ]
  const [startX, startY] = toCanvas(event)
  const [viewW, viewH] = preview.viewport
  let moved = false
  lpDragging = true

  const restoreSaved = () => {
    const put = (key: string, value: unknown) => {
      if (value === undefined) deletePath(state.settings, key)
      else setPath(state.settings, key, value)
    }
    put(`${block}.position`, saved.position)
    put(`${block}.size`, saved.size)
    put(`${block}.scale`, saved.scale)
    put(`${block}.wrap_width`, saved.wrap)
    lpClearGuides()
    lpSetModulePx(module, origin)
  }

  const applyAt = (ev: PointerEvent) => {
    const [cx, cy] = toCanvas(ev)
    if (cx === startX && cy === startY) {
      if (moved) restoreSaved()
      return
    }
    moved = true
    const dx = ((cx - startX) * viewW) / LP_W
    const dy = ((cy - startY) * viewH) / LP_H
    if (!Number.isFinite(dx) || !Number.isFinite(dy)) return
    if (gesture === 'move') {
      const rawX = Math.min(Math.max(origin[0] + dx, 0), Math.max(0, viewW - origin[2]))
      const rawY = Math.min(Math.max(origin[1] + dy, 0), Math.max(0, viewH - origin[3]))
      const snapped = lpSnapMove(module, origin[2], origin[3], rawX, rawY, viewW, viewH)
      const nx = Math.round(snapped.x)
      const ny = Math.round(snapped.y)
      lpGuides = { v: snapped.v, h: snapped.h }
      lpUpdateGuides()
      const current = previewModule(module)
      if (current && current.pxX === nx && current.pxY === ny) return
      setPath(state.settings, `${block}.position`, { x: nx / 1920, y: ny / 1080 })
      lpSetModulePx(module, [nx, ny, origin[2], origin[3]])
      return
    }
    if (laidOut && fileAnchor) {
      const fit = Math.min(viewW / 1920, viewH / 1080)
      const savedPos = (saved.position ?? null) as { x?: number; y?: number } | null
      const x0 = typeof savedPos?.x === 'number' ? savedPos.x : fileAnchor.x
      const y0 = typeof savedPos?.y === 'number' ? savedPos.y : fileAnchor.y
      const startScale = saved.scale == null ? fileAnchor.scale : Number(saved.scale)
      const startWrap = saved.wrap == null ? fileAnchor.wrap : Number(saved.wrap)
      const nominal = lpFootprint(module, x0, y0)
      if (gesture === 'both') {
        const scale = lpScaleAfterDrag(startScale, dx / fit, dy / fit, nominal)
        setPath(state.settings, `${block}.scale`, scale)
        deletePath(state.settings, `${block}.size`)
        const factor = scale / Math.max(0.01, startScale)
        lpSetModulePx(module, [
          origin[0],
          origin[1],
          Math.min(viewW - origin[0], Math.max(1, origin[2] * factor)),
          Math.min(viewH - origin[1], Math.max(1, origin[3] * factor)),
        ])
      } else if (gesture === 'width') {
        const wrap = lpWrapAfterDrag(module, nominal[0], startScale, startWrap, dx / fit)
        setPath(state.settings, `${block}.wrap_width`, wrap)
        deletePath(state.settings, `${block}.size`)
        // 换行宽度改了框宽，立刻让框和画布跟着变（后端在松手时再精确重算）。
        const width = Math.min(
          viewW - origin[0],
          Math.max(1, nominal[0] * wrap * startScale * fit),
        )
        lpSetModulePx(module, [origin[0], origin[1], width, origin[3]])
      }
      return
    }
    // 自由矩形：右边改宽、下边改高、角上一起改；至少 48×24
    const resizeW = gesture === 'width' || gesture === 'both'
    const resizeH = gesture === 'height' || gesture === 'both'
    const maxW = Math.max(1, viewW - origin[0])
    const maxH = Math.max(1, viewH - origin[1])
    const width = Math.min(maxW, Math.max(Math.min(48, maxW), origin[2] + (resizeW ? dx : 0)))
    const height = Math.min(maxH, Math.max(Math.min(24, maxH), origin[3] + (resizeH ? dy : 0)))
    setPath(state.settings, `${block}.position`, { x: origin[0] / 1920, y: origin[1] / 1080 })
    setPath(state.settings, `${block}.size`, { width: width / 1920, height: height / 1080 })
    lpSetModulePx(module, [origin[0], origin[1], width, height])
  }

  let pending: PointerEvent | null = null
  let frame = 0
  const onMove = (ev: PointerEvent) => {
    pending = ev
    if (frame) return
    frame = requestAnimationFrame(() => {
      frame = 0
      if (pending) {
        const current = pending
        pending = null
        applyAt(current)
      }
    })
  }
  const stop = () => {
    window.removeEventListener('pointermove', onMove)
    window.removeEventListener('pointerup', onUp)
    window.removeEventListener('pointercancel', onUp)
    window.removeEventListener('keydown', onKey, true)
    window.removeEventListener('blur', onBlur)
    if (frame) cancelAnimationFrame(frame)
    frame = 0
    lpClearGuides()
    lpDragging = false
  }
  const onUp = (ev: PointerEvent) => {
    applyAt(ev)
    stop()
    if (moved) void commitPreview()
  }
  const onKey = (ev: KeyboardEvent) => {
    if (ev.key !== 'Escape') return
    ev.preventDefault()
    ev.stopPropagation()
    stop()
    if (moved) restoreSaved()
  }
  // 拖到窗口外面丢焦点时也要结束拖动，不然鼠标松开后还在跟着走。
  const onBlur = () => {
    stop()
    if (moved) void commitPreview()
  }
  window.addEventListener('pointermove', onMove)
  window.addEventListener('pointerup', onUp)
  window.addEventListener('pointercancel', onUp)
  window.addEventListener('keydown', onKey, true)
  window.addEventListener('blur', onBlur)
}

// ---------------------------------------------------------------- 资源与预览数据

/// 向 Rust 要一份最新的几何（失败后不再反复重试）。
function ensurePreview(): void {
  if (state.preview || state.previewBusy || previewError) return
  state.previewBusy = true
  previewLayout(state.settings)
    .then((layout) => {
      state.preview = layout
      previewError = false
    })
    .catch(() => {
      previewError = true
    })
    .finally(() => {
      state.previewBusy = false
      if (state.page === 'preview') drawCurrentPage()
    })
}

/// 向 Rust 要识别库的安装状态。
function ensureResources(): void {
  if (state.resources || state.resourcesBusy || resourceError) return
  state.resourcesBusy = true
  resourceStatus(state.settings)
    .then((status) => {
      state.resources = status
      resourceError = false
    })
    .catch(() => {
      resourceError = true
    })
    .finally(() => {
      state.resourcesBusy = false
      if (state.page === 'channels' || state.page === 'resources') drawCurrentPage()
    })
}

export async function refreshResourceStatus(): Promise<void> {
  resourceError = false
  try {
    state.resources = await resourceStatus(state.settings)
  } catch {
    state.resources = null
    resourceError = true
  }
}

export function resetPreviewCache(): void {
  state.preview = null
  previewError = false
}

async function commitPreview(): Promise<void> {
  try {
    state.preview = await previewLayout(state.settings)
    previewError = false
  } catch {
    previewError = true
  }
  if (state.page === 'preview') drawCurrentPage()
}

const previewPaths = (block: string): string[] => {
  const base = `subtitle_styles.blocks.${block}`
  return [`${base}.position`, `${base}.size`, `${base}.scale`, `${base}.wrap_width`]
}

// ---------------------------------------------------------------- 位置预览：视口适配 / 全屏 / Windows 帧

/// 位置预览页不滚动：画布按可用区域等比缩放（宽不超过栏宽，高不超过剩余高度）。
export function fitPreviewStage(): void {
  const apply = () => {
    const wrap = document.querySelector<HTMLElement>('.lp-stage-wrap')
    const stage = document.getElementById('lp-stage')
    if (!wrap || !stage) return
    const width = wrap.clientWidth
    const height = wrap.clientHeight
    if (width <= 0 || height <= 0) return
    const canvasWidth = Math.min(width, (height * 512) / 288)
    stage.style.width = `${Math.floor(canvasWidth)}px`
    stage.style.height = `${Math.floor((canvasWidth * 288) / 512)}px`
  }
  // 先同步套一次：刚重绘完就按下拖动（点别的框直接拖）时，拖拽起点的画布矩形
  // 必须已经是最终尺寸，否则坐标换算会用到 0 宽高得出 NaN。
  apply()
  requestAnimationFrame(apply)
}

/// 全屏预览：窗口切到全屏并隐藏标题栏/导航/底栏，画布铺满整屏（Esc 退出）。
///
/// 按钮文案跟着状态变（全屏 ↔ 退出全屏），再点一次即可退出。
export async function togglePreviewFullscreen(force?: boolean): Promise<void> {
  const next = force ?? !state.previewFullscreen
  try {
    const { getCurrentWindow } = await import('@tauri-apps/api/window')
    await getCurrentWindow().setFullscreen(next)
  } catch {
    // 非 Tauri 环境（例如无头浏览器预览）：只用 CSS 全屏
  }
  state.previewFullscreen = next
  document.documentElement.classList.toggle('lp-fullscreen', next)
  if (state.page === 'preview') drawCurrentPage()
  fitPreviewStage()
  window.setTimeout(() => fitPreviewStage(), 120)
  window.setTimeout(() => fitPreviewStage(), 300)
  if (state.page === 'preview') schedulePreviewFrame(120)
}

export function leavePreviewFullscreen(): void {
  if (state.previewFullscreen) void togglePreviewFullscreen(false)
}

const PREVIEW_FRAME_WIDTH = 1024
const PREVIEW_FRAME_HEIGHT = 576
/// 静止帧与拖动中的同步帧用同一分辨率（按画布设备像素，最高 4K）：
/// 拖动时如果换一档分辨率，画布位图会被重新缩放，字会先糊一下再变清楚。
const PREVIEW_FRAME_MAX_WIDTH = 3840
const PREVIEW_DRAG_INTERVAL = 60
let previewFrameTimer: number | undefined
let previewDragTimer: number | undefined
let previewFrameSeq = 0

function windowsPreview(): boolean {
  return state.boot?.platform === 'windows'
}

/// 当前画布在屏幕上的像素尺寸（CSS 宽 × devicePixelRatio），用来决定渲染分辨率。
function previewFrameSize(maxWidth = PREVIEW_FRAME_MAX_WIDTH): [number, number] {
  const stage = document.getElementById('lp-stage')
  const rect = stage?.getBoundingClientRect()
  const cssWidth = rect && rect.width > 0 ? rect.width : PREVIEW_FRAME_WIDTH
  const dpr = Math.max(window.devicePixelRatio || 1, 1)
  let width = Math.round(Math.min(maxWidth, Math.max(960, Math.ceil(cssWidth * dpr))))
  width = Math.max(16, Math.round(width / 16) * 16)
  return [width, Math.round((width * 9) / 16)]
}

/// 安排一次真实渲染帧（切进页面、拖动松手、重置、缩放之后调用，50ms 去抖）。
function schedulePreviewFrame(delay = 50): void {
  if (!windowsPreview() || state.page !== 'preview') return
  if (previewDragTimer !== undefined) {
    window.clearTimeout(previewDragTimer)
    previewDragTimer = undefined
  }
  if (previewFrameTimer !== undefined) window.clearTimeout(previewFrameTimer)
  previewFrameTimer = window.setTimeout(() => {
    previewFrameTimer = undefined
    void loadPreviewFrame(false)
  }, delay)
}

/// 拖动中的同步帧：节流（不是去抖），让画布上的文字跟着框一起动，而不是松手才动。
function requestDragPreviewFrame(): void {
  if (!windowsPreview() || state.page !== 'preview') return
  if (previewDragTimer !== undefined) return
  // 高分屏下整帧数据更大，刷新间隔放宽一点换流畅度。
  const stageWidth = document.getElementById('lp-stage')?.clientWidth ?? 1000
  const heavy = stageWidth * Math.max(window.devicePixelRatio || 1, 1) > 1700
  previewDragTimer = window.setTimeout(() => {
    previewDragTimer = undefined
    void loadPreviewFrame(true)
  }, heavy ? 100 : PREVIEW_DRAG_INTERVAL)
}

async function loadPreviewFrame(dragging = false): Promise<void> {
  if (!windowsPreview() || state.page !== 'preview' || !state.preview) return
  const seq = ++previewFrameSeq
  try {
    // 拖动帧与静止帧同分辨率：位图尺寸不变，浏览器不会重新缩放。
    const [frameWidth, frameHeight] = previewFrameSize(PREVIEW_FRAME_MAX_WIDTH)
    const buffer = await previewFrame(
      state.settings,
      frameWidth,
      frameHeight,
      state.selectedModule,
      dragging,
    )
    if (seq !== previewFrameSeq) return
    const view = new DataView(buffer)
    const headerLength = view.getUint32(0, true)
    const header = JSON.parse(new TextDecoder().decode(new Uint8Array(buffer, 4, headerLength))) as {
      width: number
      height: number
      lines: Record<string, number | null>
    }
    const pixels = new Uint8ClampedArray(buffer, 4 + headerLength)
    // Windows 帧把没画东西的地方填成 #1b2127 的底色；把正好是这个底色的像素
    // 抠成透明，页面里那层夜城背景才能透出来（画了字/卡片的像素保持不透明）。
    for (let index = 0; index < pixels.length; index += 4) {
      if (pixels[index] === 0x1b && pixels[index + 1] === 0x21 && pixels[index + 2] === 0x27) {
        pixels[index + 3] = 0
      }
    }
    state.previewImage = {
      width: header.width,
      height: header.height,
      pixels,
    }
    state.previewLines = header.lines
    paintPreviewCanvas()
    const readout = document.getElementById('lp-readout')
    if (readout) readout.innerHTML = lpReadoutHtml()
  } catch {
    // Windows 渲染不可用或失败：保持几何框显示
  }
}

/// 把最近一帧 RGBA 画到画布上（画布只在 Windows 上有）。
function paintPreviewCanvas(): void {
  const canvas = document.getElementById('lp-canvas') as HTMLCanvasElement | null
  const image = state.previewImage
  if (!canvas || !image) return
  if (canvas.width !== image.width) canvas.width = image.width
  if (canvas.height !== image.height) canvas.height = image.height
  const context = canvas.getContext('2d')
  if (!context) return
  context.imageSmoothingEnabled = true
  context.imageSmoothingQuality = 'high'
  context.putImageData(new ImageData(image.pixels as Uint8ClampedArray<ArrayBuffer>, image.width, image.height), 0, 0)
  document.getElementById('lp-stage')?.classList.add('has-image')
}

// ---------------------------------------------------------------- 资源更新

const RESOURCE_OF: Record<string, string> = {
  radio: 'radio',
  music: 'music',
  npc: 'npc',
  police: 'police_unified',
}

function formatBytes(bytes: number | null | undefined): string {
  if (bytes == null || !Number.isFinite(bytes) || bytes <= 0) return '—'
  if (bytes >= 1_000_000_000) return `${(bytes / 1_000_000_000).toFixed(2)} GB`
  return `${(bytes / 1_000_000).toFixed(1)} MB`
}

function compareVersions(a: string, b: string): number {
  const left = a.split('.').map((part) => Number.parseInt(part, 10) || 0)
  const right = b.split('.').map((part) => Number.parseInt(part, 10) || 0)
  for (let index = 0; index < Math.max(left.length, right.length); index++) {
    const diff = (left[index] ?? 0) - (right[index] ?? 0)
    if (diff !== 0) return diff
  }
  return 0
}

/// 和 Rust 端 `database_version::same_content` 同一套判断：版本号更大算新；
/// 两边都有修订号时以修订号为准（完整版可能只升了程序版本，识别库没变）。
function samePackContent(
  installedVersion: string,
  installedRevision: string | null,
  offeredVersion: string,
  offeredRevision: string | null,
): boolean {
  if (compareVersions(installedVersion, offeredVersion) > 0) return true
  if (installedRevision && offeredRevision) return installedRevision === offeredRevision
  return compareVersions(installedVersion, offeredVersion) >= 0
}

function resourceLanguageLabel(): string {
  const language = String(getPath(state.settings, 'language') ?? 'zh-Hans')
  return languageLabel(language)
}

interface PackRow {
  key: string
  resource: string
  label: string
  desc: string
  size: number | null
  /** 轻量安装的下载体积（后端还没算出来时为空）。 */
  slimSize: number | null
  published: string | null
  sourceTag: string | null
  badge: 'ok' | 'avail' | 'warn' | 'muted'
  badgeText: string
  detail: string
  selectable: boolean
  /** 已安装的方式和当前选的方式不一致时为真（要重新安装这个频道）。 */
  modeSwitch: boolean
  installedMode: 'slim' | 'full' | null
}

function packRows(): PackRow[] {
  const installed = state.updates?.installed ?? {}
  const packages = state.updates?.catalog?.packages ?? {}
  return CHANNEL_ROWS.map((row) => {
    const resource = RESOURCE_OF[row.channel] ?? row.channel
    const info = installed[row.channel]
    const pkg = packages[row.channel]
    const installedVersion = info?.installed ? info.version ?? null : null
    const availableVersion = pkg?.version ?? null
    const installedRevision = info?.installed ? info.revision ?? null : null
    const availableRevision = pkg?.revision ?? null
    // 完整包里识别库的修订号没变、只是完整版日期变了时，不算有更新；
    // 否则每次上游发新完整版都会一直挂着「可更新」。
    const sameContent =
      pkg?.upToDate ??
      (installedVersion && availableVersion
        ? samePackContent(installedVersion, installedRevision, availableVersion, availableRevision)
        : false)
    let badge: PackRow['badge'] = 'muted'
    let badgeText = '暂无可用包'
    let detail = installedVersion ? `已安装 ${installedVersion}` : '未安装'
    if (installedVersion && availableVersion) {
      if (sameContent) {
        badge = 'ok'
        badgeText = '已是最新'
        if (
          installedRevision &&
          availableRevision &&
          installedRevision === availableRevision &&
          compareVersions(installedVersion, availableVersion) < 0
        ) {
          detail = `已安装 ${installedVersion} · 修订 ${installedRevision}（与 ${availableVersion} 内容一致）`
        } else {
          detail = `已安装 ${installedVersion}`
        }
      } else {
        badge = 'avail'
        badgeText = '可更新'
        detail = `已安装 ${installedVersion} → 可更新到 ${availableVersion}`
      }
    } else if (installedVersion) {
      badge = 'ok'
      badgeText = '已是最新'
    } else if (availableVersion) {
      badge = 'avail'
      badgeText = '可安装'
      detail = `未安装 → 可安装 ${availableVersion}`
    }
    const sourceTag = pkg?.source?.kind === 'bundle' ? pkg.source.tag ?? null : null
    // 完整版包含省空间版的全部内容：已装完整版时选「省空间」不用重装（两种识别都能用）；
    // 只有装的是省空间版、却要用「完整」版（缺声纹识别库）时，才要按新方式重装。
    const installedMode = info?.installed ? (info.mode ?? 'full') : null
    const modeSwitch = installedMode === 'slim' && state.installMode === 'full'
    if (installedMode !== null && !modeSwitch) {
      detail = `已安装 ${installedVersion}（${installModeLabel(installedMode)}）`
      if (installedMode === 'full' && state.installMode === 'slim') {
        detail += ' · 已含省空间版的全部内容，不用重装'
      }
    }
    if (modeSwitch) {
      badge = 'avail'
      badgeText = '需重装'
      detail = `已装${installModeLabel(installedMode)}版，改成${
        installModeLabel(state.installMode)
      }版要重新下载这个频道`
    }
    // 已装的方式不满足当前识别方式：这个频道现在不会有字幕（省空间版没有声纹
    // 识别库，而当前识别方式只能靠声纹识别）。和「需重装」是两件事，分开说。
    const need = resourceRequirement()
    const unusable = installedMode === 'slim' && !need.slimWorks && !modeSwitch
    if (unusable) {
      badge = 'warn'
      badgeText = '不可用'
      detail = `已装${installModeLabel(installedMode)}版，但当前识别方式需要含声纹识别库的完整版，这个频道不会有字幕；把上面的「怎么装」改成完整再重装`
    }
    return {
      key: row.channel,
      resource,
      label: row.label,
      desc: row.desc,
      size: pkg?.size ?? null,
      slimSize: pkg?.slim_size ?? null,
      published: pkg?.published ?? null,
      sourceTag,
      badge,
      badgeText,
      detail,
      selectable: !!pkg && badge === 'avail',
      modeSwitch,
      installedMode,
    }
  })
}

/// 安装方式的名字（界面与提示里统一用这两个说法）。
function installModeLabel(mode: 'slim' | 'full'): string {
  return mode === 'slim' ? '省空间' : '完整'
}

interface SubtitleRow {
  resource: string
  key: string
  label: string
  badge: 'ok' | 'avail' | 'warn' | 'muted'
  badgeText: string
  detail: string
  size: number | null
  selectable: boolean
}

function subtitleRows(): SubtitleRow[] {
  const items = state.updates?.subtitles?.items ?? []
  return CHANNEL_ROWS.map((row) => {
    const resource = RESOURCE_OF[row.channel] ?? row.channel
    const item = items.find((entry) => entry.resource === resource)
    const base: SubtitleRow = {
      resource,
      key: row.channel,
      label: row.label,
      badge: 'muted',
      badgeText: '该语言暂无此项',
      detail: '当前语言没有这个频道的语言包',
      size: null,
      selectable: false,
    }
    if (!item) return base
    switch (item.state) {
      case 'current':
        return { ...base, badge: 'ok', badgeText: '已是最新', detail: `修订 ${item.revision ?? '—'}` }
      case 'update':
        return {
          ...base,
          badge: 'avail',
          badgeText: '可更新',
          detail: `修订 ${item.fromRevision ?? '—'} → ${item.toRevision ?? '—'}`,
          size: item.bytes ?? null,
          selectable: true,
        }
      case 'install':
        return {
          ...base,
          badge: 'avail',
          badgeText: '可安装',
          detail: `— → 修订 ${item.toRevision ?? '—'}`,
          size: item.bytes ?? null,
          selectable: true,
        }
      case 'needs-library':
        return {
          ...base,
          badge: 'warn',
          badgeText: '需先更新识别库',
          detail: item.detail ?? '识别库未安装或与语言包不匹配',
        }
      case 'tier':
        return { ...base, badge: 'warn', badgeText: '语言层级不同', detail: `语言包层级：${item.tier ?? '—'}` }
      case 'unsupported':
        return { ...base, badge: 'muted', badgeText: '不支持', detail: '当前版本不支持这个语言包资源' }
      case 'unavailable':
        return { ...base, badge: 'warn', badgeText: '暂不可用', detail: '语言包索引里这一项暂时无法生成安装计划' }
      default:
        return base
    }
  })
}

interface ChannelCell {
  badge: 'ok' | 'avail' | 'warn' | 'muted'
  badgeText: string
  detail: string
  meta: string
  size: number | null
  slimSize: number | null
  selectable: boolean
}

interface ChannelResourceRow {
  key: string
  label: string
  desc: string
  library: ChannelCell
  subtitle: ChannelCell
}

function channelRows(): ChannelResourceRow[] {
  const packs = packRows()
  const subs = subtitleRows()
  return CHANNEL_ROWS.map((row) => {
    const pack = packs.find((item) => item.key === row.channel)
    const sub = subs.find((item) => item.key === row.channel)
    const library: ChannelCell = {
      badge: pack?.badge ?? 'muted',
      badgeText: pack?.badgeText ?? '—',
      detail: pack?.detail ?? '未检查',
      meta: pack?.published ? `上传 ${pack.published}` : '',
      size: pack?.size ?? null,
      slimSize: pack?.slimSize ?? null,
      selectable: pack?.selectable ?? false,
    }
    const subtitle: ChannelCell = {
      badge: sub?.badge ?? 'muted',
      badgeText: sub?.badgeText ?? '—',
      detail: sub?.detail ?? '未检查',
      meta: '',
      size: sub?.size ?? null,
      slimSize: null,
      selectable: sub?.selectable ?? false,
    }
    return { key: row.channel, label: row.label, desc: row.desc, library, subtitle }
  })
}

function selectionSummary(): { count: number; bytes: number } {
  const rows = channelRows()
  let count = 0
  let bytes = 0
  for (const key of state.selectedResources) {
    const row = rows.find((item) => item.key === key)
    if (!row) continue
    count++
    if (row.library.selectable) {
      bytes +=
        (state.installMode === 'slim'
          ? row.library.slimSize ?? row.library.size
          : row.library.size) ?? 0
    }
    if (row.subtitle.selectable) bytes += row.subtitle.size ?? 0
  }
  return { count, bytes }
}

function reconcileSelection(): void {
  const allowed = new Set(
    channelRows()
      .filter((row) => row.library.selectable || row.subtitle.selectable)
      .map((row) => row.key),
  )
  state.selectedResources = state.selectedResources.filter((key) => allowed.has(key))
}

/// 按当前安装方式自动勾选需要安装 / 更新 / 切换方式的频道（含字幕更新）。
function autoSelectNeeded(): void {
  const rows = channelRows()
  state.selectedResources = rows
    .filter((row) => row.library.selectable || row.subtitle.selectable)
    .map((row) => row.key)
}

/// 确认弹窗里的一行：频道、要做什么、大概多少体积。
interface ConfirmItem {
  key: string
  label: string
  action: string
  bytes: number | null
}

function confirmItems(): ConfirmItem[] {
  const packs = packRows()
  const subs = subtitleRows()
  const items: ConfirmItem[] = []
  for (const key of state.selectedResources) {
    const pack = packs.find((item) => item.key === key)
    const sub = subs.find((item) => item.key === key)
    if (pack?.selectable) {
      const action = pack.modeSwitch
        ? `重装为${installModeLabel(state.installMode)}`
        : pack.installedMode === null
          ? '安装'
          : '更新'
      const bytes = state.installMode === 'slim' ? pack.slimSize ?? pack.size : pack.size
      items.push({ key, label: pack.label, action: `识别库 · ${action}`, bytes })
    }
    if (sub?.selectable) {
      const action = sub.badgeText === '可安装' ? '安装字幕' : '更新字幕'
      items.push({ key: `${key}:sub`, label: sub.label, action: action, bytes: sub.size ?? null })
    }
  }
  return items
}

function renderInstallConfirm(): string {
  if (!state.installConfirm) return ''
  const items = confirmItems()
  if (!items.length) return ''
  const slim = state.installMode === 'slim'
  const bytes = items.reduce((sum, item) => sum + (item.bytes ?? 0), 0)
  const modeLine = slim ? '省空间 · 只要台词' : '完整 · 含声纹识别库'
  const rows = items
    .map(
      (item) =>
        `<li><span class="rc-name">${esc(item.label)}</span><span class="rc-action">${esc(
          item.action,
        )}</span><span class="rc-size">${item.bytes != null ? esc(formatBytes(item.bytes)) : '—'}</span></li>`,
    )
    .join('')
  const warn =
    slim && !vicehookUsable()
      ? `<p class="rc-warn">还没装游戏内获取组件（ViceHook）：省空间方式装完后不会有字幕，先去「关于」页装上它。</p>`
      : ''
  const need = resourceRequirement()
  const needWarn =
    slim && !need.slimWorks
      ? `<p class="rc-warn">${esc(need.label)}</p>`
      : ''
  return `<div class="rc-backdrop" role="dialog" aria-modal="true" aria-label="确认安装">
    <div class="rc-card">
      <h3 class="rc-title">确认安装</h3>
      <p class="rc-mode">安装方式：<b>${esc(modeLine)}</b></p>
      <ul class="rc-list">${rows}</ul>
      <p class="rc-total">共 ${items.length} 项 · 约 ${esc(formatBytes(bytes))}${
        state.updates?.root ? ` · 安装到 <code>${esc(state.updates.root)}</code>` : ''
      }</p>
      ${needWarn}
      ${warn}
      <div class="rc-actions">
        <button type="button" class="btn ghost" data-action="cancel-confirm">取消</button>
        <button type="button" class="btn primary" data-action="confirm-install">确认安装</button>
      </div>
    </div>
  </div>`
}

function toggleSelection(key: string, checked: boolean): void {
  const selected = new Set(state.selectedResources)
  if (checked) {
    selected.add(key)
  } else {
    selected.delete(key)
  }
  state.selectedResources = [...selected]
  drawCurrentPage()
}

/// 把勾选的内容整理成安装清单：识别库逐个装，字幕语言包按当前语言统一装。
function installItems(): InstallItem[] {
  const rows = channelRows()
  const items: InstallItem[] = []
  for (const key of state.selectedResources) {
    const row = rows.find((item) => item.key === key)
    if (!row) continue
    if (row.library.selectable) items.push({ kind: 'library', channel: row.key })
    if (row.subtitle.selectable) items.push({ kind: 'subtitles', channel: row.key })
  }
  return items
}

export async function startInstall(freeOld = false): Promise<void> {
  const items = installItems()
  if (!items.length || state.installing) return
  state.installConfirm = false
  state.installing = true
  state.installDone = 0
  state.installTotal = 0
  state.installStatus = '准备中…'
  state.installLabel = ''
  state.installErrors = []
  drawCurrentPage()
  try {
    const result = (await installSelected(state.settings, items, freeOld, state.installMode)) ?? {}
    const errors = result.errors ?? []
    state.installErrors = errors
    if (errors.length) {
      setNotice(errors.join('\n'), true)
    } else {
      setNotice((result.messages ?? []).join('\n') || '安装完成。', false)
    }
  } catch (error) {
    state.installErrors = [errorText(error)]
    setNotice(state.installErrors.join('\n'), true)
  } finally {
    state.installing = false
    await runUpdateCheck()
  }
}

/// 关于页「检查新版本」：检查 → 下载 → 展开 → 存盘 → 启动替换脚本并退出（Windows）。
/// 非 Windows 只做检查与下载准备，最后一步会给出提示。
export async function runAppUpdate(): Promise<void> {
  if (state.appUpdateBusy) return
  state.appUpdateBusy = true
  state.appUpdateText = '正在检查新版本…'
  state.appUpdateDone = 0
  state.appUpdateTotal = 0
  drawCurrentPage()
  try {
    const result = await checkAppUpdate()
    if (!result.version) {
      state.appUpdateBusy = false
      state.appUpdateText = `已经是最新版本（v${result.current}）。`
      if (state.page === 'about') drawCurrentPage()
      return
    }
    // 替换程序前先把当前设置存盘；存不下就不替换（与旧设置程序一致）。
    const saved = await saveSettings(state.settings)
    state.settings = saved
    state.saved = structuredClone(saved)
    state.appUpdateText = `v${result.version} 已准备好，正在关闭程序并安装…`
    if (state.page === 'about') drawCurrentPage()
    await launchAppUpdate()
  } catch (error) {
    state.appUpdateText = errorText(error)
    state.appUpdateBusy = false
    drawCurrentPage()
  }
}

/// 关于页：读取 ViceHook 的本地安装状态（未安装 / 版本 / 位置）。
/// 只比较界面真正会显示的字段（忽略每次轮询都会变的时间戳 `at`）。
function viceHookSignature(status: ViceHookStatus | null): string {
  if (!status) return ''
  const runtime = status.runtime
  return JSON.stringify([
    status.installed,
    status.version ?? '',
    status.directory,
    status.dll,
    status.exports_ok ?? false,
    status.export_count ?? 0,
    status.missing ?? [],
    runtime?.state ?? '',
    runtime?.detail ?? '',
    runtime?.label ?? '',
  ])
}

export async function refreshViceHookStatus(): Promise<void> {
  if (state.vicehookBusy) return
  try {
    const before = state.vicehook
    const status = await vicehookStatus()
    state.vicehook = status
    const changed = viceHookSignature(before) !== viceHookSignature(status)
    if (changed) {
      if (state.page === 'about') {
        drawCurrentPage()
      } else if (state.page === 'channels') {
        // 仅当「能不能用 ViceHook」变了才需要整页重绘（游戏开关的灰显状态跟着变）；
        // 其余情况只更新那一行状态文字，避免 650ms 轮询把整页焦点/下拉框打断。
        const locked = (s: ViceHookStatus | null) => s !== null && !(s.installed && Boolean(s.exports_ok))
        if (locked(before) !== locked(status)) drawCurrentPage()
        else patchGameDataStatus()
      }
      patchRecognitionMode()
    }
  } catch {
    // 检测失败（例如开发预览没有后端）不打扰界面，状态按未检测显示。
  }
}

/// 关于页：下载、校验并安装/更新 ViceHook（官方仓库，Windows）。
export async function runViceHookInstall(): Promise<void> {
  if (state.vicehookBusy) return
  state.vicehookBusy = true
  state.vicehookText = '正在检查 ViceHook 最新版本…'
  state.vicehookDone = 0
  state.vicehookTotal = 0
  if (state.page === 'about') drawCurrentPage()
  try {
    const status = await installViceHook()
    state.vicehook = status
    if (!state.vicehookText) {
      state.vicehookText = status.installed
        ? `ViceHook 已就绪${status.version ? `（v${status.version}）` : ''}。在「频道状态」打开「从游戏里直接读取」后生效。`
        : '安装完成，但没有检测到 ViceHook.dll。'
    }
  } catch (error) {
    state.vicehookText = errorText(error)
  } finally {
    state.vicehookBusy = false
    if (state.page === 'about') drawCurrentPage()
  }
}

export async function runUpdateCheck(): Promise<void> {
  if (state.updatesBusy) return
  state.updatesBusy = true
  state.updatesError = null
  // 检查在后台跑：用户切去别的页时不要整页重绘打断操作，等切回资源页自然带上结果。
  if (state.page === 'resources') drawCurrentPage()
  try {
    const result = await checkUpdates(state.settings)
    state.updates = result
    state.resources = { root: result.root, channels: result.installed }
    syncInstallMode()
    state.updatesAt = new Date().toLocaleTimeString('zh-CN', { hour: '2-digit', minute: '2-digit' })
    reconcileSelection()
    if (!state.selectedResources.length) autoSelectNeeded()
  } catch (error) {
    state.updatesError = errorText(error)
  } finally {
    state.updatesBusy = false
    if (state.page === 'resources') drawCurrentPage()
  }
}

function resBadge(badge: string, text: string): string {
  return `<span class="res-badge b-${badge}">${esc(text)}</span>`
}

function resourceStatusLine(): string {
  if (state.updatesError) {
    return `<p class="res-status warn">检查更新失败：${esc(state.updatesError)}</p>`
  }
  if (!state.updates) {
    return state.updatesBusy ? '<p class="res-status">正在检查上游的最新版本…</p>' : ''
  }
  const catalog = state.updates.catalog
  const parts: string[] = [`识别库 ${esc(catalog.newest)}`]
  if (state.updates.subtitles.published) parts.push(`字幕语言包 ${esc(state.updates.subtitles.published)}`)
  const prefix = catalog.offline ? '离线：可下载内置兼容版 · ' : catalog.cached ? '显示的是上次缓存的结果 · ' : '已检查：'
  const status = catalog.status ? `<p class="res-status warn">${esc(catalog.status)}</p>` : ''
  return `<p class="res-status">${prefix}${parts.join(' · ')}</p>${status}`
}

// ---------------------------------------------------------------- 占位页

function renderPreviewPage(): string {
  const preview = state.preview
  if (!preview) {
    return `<section class="adv-section card"><h3 class="adv-section-title">位置预览</h3>
      <p class="section-desc">${previewError ? '无法计算各区域位置（配置格式可能有问题）。' : '正在按当前配置计算各区域位置…'}</p></section>`
  }
  return `<section class="adv-section card lp-card">
    <div class="lp-bar" title="拖动移动 · 拖右边/下边改大小 · 空格切换选区 · 方向键微调（Shift ×10）">
      <span class="lp-title">位置预览</span>
      <span class="lp-modules" role="group" aria-label="显示模块">
        ${LP_ORDER.map(
          (key) =>
            `<button type="button" class="lp-mod-btn${key === state.selectedModule ? ' is-selected' : ''}" data-lp-select="${key}" aria-pressed="${
              key === state.selectedModule
            }">${esc(LP_LABELS[key] ?? key)}</button>`,
        ).join('')}
      </span>
      <span class="grow"></span>
      <span class="lp-mode" id="lp-mode">${esc(lpLyricsLabel())}</span>
      <span class="lp-readout" id="lp-readout">${lpReadoutHtml()}</span>
      <button type="button" class="btn sm ghost lp-btn" data-action="reset-preview" title="把各区域的位置与大小恢复默认">${ICON_RESET}<span>重置</span></button>
      <button type="button" class="btn sm ghost lp-btn" data-action="toggle-fullscreen" title="${
        state.previewFullscreen ? '退出全屏预览（Esc）' : '全屏预览（Esc 退出）'
      }"><span>${state.previewFullscreen ? '退出全屏' : '全屏'}</span></button>
    </div>
    <div class="lp-wrap">
      <div class="lp-stage-wrap">
        <div class="lp-stage${windowsPreview() ? ' is-native' : ''}" id="lp-stage" tabindex="0" role="application" aria-label="字幕位置预览">${
          windowsPreview() ? '<canvas class="lp-canvas" id="lp-canvas" aria-hidden="true"></canvas>' : ''
        }<div class="lp-overlay" id="lp-overlay">${lpStageHtml()}</div></div>
      </div>
    </div>
  </section>`
}

/// 资源页顶部的「安装方式」：轻量只要文本层（需要 ViceHook），完整连指纹与音频模板一起装。
///
/// 这一块只说「两种安装方式各装什么」；当前识别方式需要哪一档，由 `resourceRequirement`
/// 单独一行说明，两件事不再混在一句话里。
function installModeBlock(): string {
  const slim = state.installMode === 'slim'
  const need = resourceRequirement()
  const vicehookMissing = !vicehookUsable()
  const modeNote = slim
    ? '「省空间」：只装台词和识别对照，不下载声纹识别库和音频模板；靠游戏内获取知道游戏现在放的是哪句。'
    : '「完整」：连声纹识别库和音频模板一起装；游戏内获取和声纹识别两种都能用，体积大很多。'
  // 选的方式和当前识别方式对不上：这是真正会让用户白装一次的错，在这里说清楚。
  const broken = slim && !need.slimWorks
  const warn = broken
    ? need.label
    : slim && vicehookMissing
      ? '还没装游戏内获取组件（ViceHook）：省空间方式装完后不会有字幕，先到「关于」页装上它。'
      : ''
  // 识别方式只在「频道状态 → 识别方式」里改：这一页不再放一份同样的控件，
  // 免得两处重复、两处状态还对不上。这里只显示当前是哪一种，以及它对「怎么装」
  // 的要求；改了识别方式，「怎么装」会自动跟着换。
  const mode = recognitionModeChoice(state.settings)
  const modeLabel =
    mode === 'voiceprint'
      ? '只用声纹识别'
      : mode === 'game_data'
        ? '只用游戏内获取'
        : '自动（优先游戏内获取）'
  return `<div class="res-mode">
    <div class="res-mode-head">
      <span class="res-mode-label">怎么识别</span>
      <span class="res-mode-current">${esc(modeLabel)}</span>
    </div>
    <p class="res-mode-note">识别方式在「频道状态 → 识别方式」里修改。它决定要装哪一档识别库：只用游戏内获取装「省空间」就够；自动、只用声纹识别要装「完整」。改了识别方式，「怎么装」会自动跟着换。游戏内获取需要游戏内获取组件（ViceHook）。<button type="button" class="res-mode-jump" data-goto-tab="channels">去「频道状态」改识别方式</button></p>
    <div class="res-mode-head">
      <span class="res-mode-label">怎么装</span>
      <div class="segmented" role="radiogroup">
        <button type="button" role="radio" class="seg-btn" data-install-mode="slim" aria-checked="${slim}">省空间 · 只要台词</button>
        <button type="button" role="radio" class="seg-btn" data-install-mode="full" aria-checked="${!slim}">完整 · 含声纹识别库</button>
      </div>
    </div>
    <p class="res-mode-note">${esc(modeNote)}</p>
    <p class="res-mode-note${broken ? ' warn' : ''}">${esc(need.label)}</p>
    ${warn && !broken ? `<p class="res-mode-note warn">${esc(warn)}</p>` : ''}
  </div>`
}

/// 一行识别库的体积：只显示当前选的那种方式，另一档在「需重装」时才提。
function librarySizeMeta(row: ChannelCell, meta: string): string {
  const size = state.installMode === 'slim' ? row.slimSize ?? row.size : row.size
  const parts: string[] = []
  if (size != null) parts.push(esc(formatBytes(size)))
  if (meta) parts.push(esc(meta))
  return parts.join(' · ')
}

function renderResourcesPage(): string {
  const updates = state.updates
  const header = `<section class="adv-section card res-top">
    <div class="res-top-row">
      <div>
        <h3 class="adv-section-title">资源更新</h3>
        <p class="section-desc res-context">资源目录：<code>${esc(updates?.root ?? String(getPath(state.settings, 'resource_dir') ?? ''))}</code> · 数据库语言：${esc(resourceLanguageLabel())}</p>
      </div>
      <div class="res-top-actions">
        <span class="res-checked">${state.updatesBusy ? '正在检查更新…' : state.updatesAt ? `上次检查 ${esc(state.updatesAt)}` : '尚未检查'}</span>
        <button type="button" class="btn sm" data-action="check-updates" ${state.updatesBusy ? 'disabled' : ''}>${state.updatesBusy ? '检查中…' : '检查更新'}</button>
      </div>
    </div>
    ${resourceStatusLine()}
    ${installModeBlock()}
  </section>`

  if (!updates) {
    return (
      header +
      `<section class="adv-section card"><p class="section-desc res-empty">${
        state.updatesBusy ? '正在检查上游的最新版本…' : state.updatesError ? '检查更新失败，请稍后重试。' : '尚未检查更新。点右上角「检查更新」查看可安装的识别库与字幕。'
      }</p></section>`
    )
  }

  const rows = channelRows()
  const body = rows
    .map((row) => {
      const checked = state.selectedResources.includes(row.key)
      const selectable = row.library.selectable || row.subtitle.selectable
      return `<div class="res-row res-row-merged">
        <input type="checkbox" class="res-check" data-select="${esc(row.key)}" ${checked ? 'checked' : ''} ${selectable ? '' : 'disabled'} aria-label="选择 ${esc(row.label)}">
        <div class="res-name"><span class="mod-name">${esc(row.label)}</span><span class="mod-sub">${esc(row.desc)}</span></div>
        <div class="res-state">${resBadge(row.library.badge, row.library.badgeText)}<span class="res-detail">${esc(row.library.detail)}</span><span class="res-meta">${librarySizeMeta(row.library, row.library.meta)}</span></div>
        <div class="res-state">${resBadge(row.subtitle.badge, row.subtitle.badgeText)}<span class="res-detail">${esc(row.subtitle.detail)}</span><span class="res-meta">${row.subtitle.size != null ? esc(formatBytes(row.subtitle.size)) : ''}</span></div>
      </div>`
    })
    .join('')

  const table = `<section class="adv-section card"><h3 class="adv-section-title">可安装与可更新的资源</h3>
    <p class="section-desc">每一行是一个频道：左边是识别库（台词 + 声纹数据），右边是当前语言的字幕。完整版包含省空间版的全部内容：装过完整版的频道选省空间不用重装，只有省空间版要换成完整版时才会标成「需重装」。</p>
    <div class="res-table res-merged">
      <div class="res-head"><span></span><span>频道</span><span>识别库</span><span>字幕（${esc(resourceLanguageLabel())}）</span></div>
      ${body}
    </div>
  </section>`

  const { count, bytes } = selectionSummary()
  const summary = count > 0
    ? `已选 ${count} 项 · 约 ${formatBytes(bytes)}（${installModeLabel(state.installMode)}方式）`
    : '请勾选要安装或更新的频道'
  const footer = state.installing
    ? `<div class="res-footer res-footer-busy">
        <span class="res-summary">${esc(state.installLabel || '正在处理')} ${esc(state.installStatus)}</span>
        <div class="res-progress"><div class="res-progress-bar" style="width:${
          state.installTotal > 0
            ? Math.min(100, (state.installDone / state.installTotal) * 100).toFixed(1)
            : '100'
        }%"></div></div>
        <span class="res-order">${state.installTotal > 0 ? `${(state.installDone / 1048576).toFixed(1)} / ${(state.installTotal / 1048576).toFixed(1)} MB` : '总量未知'}</span>
        <button type="button" class="btn ghost" data-action="cancel-install">取消</button>
      </div>`
    : `<div class="res-footer">
        <span class="res-summary">${esc(summary)}</span>
        <span class="res-order">安装顺序：识别库 → 字幕语言包</span>
        <button type="button" class="btn primary" data-action="install-selected" ${count > 0 ? '' : 'disabled'}>下载并安装所选</button>
      </div>`

  const lowOnSpace = state.installErrors.some((error) => error.includes('磁盘空间不足'))
  const errors = state.installErrors.length
    ? `<section class="adv-section card res-error-card" role="alert"><h3 class="adv-section-title">上次安装的错误</h3><ul class="res-error-list">${state.installErrors
        .map((error) => `<li>${esc(error)}</li>`)
        .join('')}</ul>${
        lowOnSpace
          ? `<div class="res-error-actions"><button type="button" class="btn sm" data-action="install-free-space">删除旧版本识别库并重试</button><span class="res-error-hint">会先删掉该频道已装的旧库腾出空间；新库没装好之前该频道不可用。</span></div>`
          : ''
      }</section>`
    : ''
  return header + table + errors + footer + renderInstallConfirm()
}

function renderAboutPage(): string {
  const boot = state.boot
  const platform = boot?.platform === 'windows' ? 'Windows 64 位' : 'macOS 开发预览'
  const language = resourceLanguageLabel()
  const tags = [
    platform,
    'GPL-3.0-only',
    `内置识别库 ${boot?.bundledVersion ?? ''}`,
    '本地识别 · 不上传音频',
    '离线可用',
  ]
  const features: { title: string; items: string[] }[] = [
    {
      title: '识别与字幕',
      items: [
        '电台与播客、音乐歌词（含剧情歌曲）、NPC 对白、警频播报四个独立频道，各装各的。',
        '识别方式三选一：自动（游戏内获取优先、不可用时回退声纹识别）、只用游戏内获取、只用声纹识别；游戏内获取需要 ViceHook 组件。',
        '每个频道可单独选字幕显示方式，选项跟着「数据库语言」变化。',
        '警频播报可以同时上屏多条，并配一张实时更新的警情卡（常驻文字卡 / 动态状态卡两种外观）。',
      ],
    },
    {
      title: '样式与排版',
      items: [
        '每个区域独立设置字体、字间距、颜色、不透明度与字号；字号以 1920×1080 为基准。',
        '字幕的位置与大小在「位置预览」里直接拖动，也能用 hud-layout.json 导入；歌词支持滚动与单行两种样式。',
        '可关闭歌词的滚动、扫亮等动态效果；识别库与字幕语言包都能增量更新。',
      ],
    },
    {
      title: '资源与更新',
      items: [
        '四个识别库各自独立安装与更新，可选「省空间」（配合游戏内获取）或「完整」两种安装方式，装之前弹确认框核对清单；字幕语言包按语言单独更新。',
        '设置程序可以检查并安装程序新版本：下载后校验大小与摘要，再自动替换。',
        '识别库装好以后，断网也能继续识别与显示字幕。',
      ],
    },
    {
      title: '快捷键与隐私',
      items: [
        'Ctrl+Shift+U 打开设置，Ctrl+Shift+Y 切换全部字幕，Ctrl+Shift+1–4 分别开关四个频道。',
        '音频识别全部在本机完成，不上传任何录音；配置与资源都只存在本地目录。',
        '程序随 Mod 目录一起分发，不绑定特定加载器。',
      ],
    },
  ]
  return `<section class="adv-section card about-hero-card">
    <div class="about-head">
      <img class="about-logo" src="/icon.png" alt="">
      <div class="about-name">
        <b>HearClear</b>
        <span class="about-version">版本 ${esc(boot?.version ?? '')} · 数据库语言 ${esc(language)}</span>
      </div>
    </div>
    <div class="about-tags">${tags.map((tag) => `<span class="about-tag">${esc(tag)}</span>`).join('')}</div>
    <div class="about-body">
      <p>它把游戏里的电台与播客、音乐歌词、NPC 对白和警频播报实时识别成字幕，直接叠加在游戏画面上；警频播报可以同时上屏多条，也可以另附一张实时更新的警情卡（追捕 / 区域警戒 / 目标特征 / 载具）。</p>
      <p>所有识别都在本机完成，音频不会上传。字幕库装好以后，断网也能正常使用。</p>
      <p>字幕库在「资源下载」页安装与更新；设置程序本身有新版本时，用下方「程序更新」里的「检查新版本」下载并自动安装。</p>
    </div>
  </section>
  <section class="adv-section card">
    <h3 class="adv-section-title">功能要点</h3>
    <div class="about-features">${features
      .map(
        (group) => `<div class="about-feature">
          <span class="about-feature-title">${esc(group.title)}</span>
          <ul>${group.items.map((item) => `<li>${esc(item)}</li>`).join('')}</ul>
        </div>`,
      )
      .join('')}</div>
  </section>
  <section class="adv-section card about-update-card">
    <div class="about-update-row">
      <div class="about-update-info">
        <h3 class="adv-section-title">程序更新</h3>
        <p class="about-update-lead">当前版本 <b>v${esc(boot?.version ?? '')}</b> · 从公开更新源检查新版，下载并校验大小与摘要后自动替换，设置与识别库都会保留。</p>
        <p class="about-update-status" id="about-update-status">${esc(state.appUpdateText || '尚未检查更新')}</p>
        ${
          state.appUpdateBusy && state.appUpdateTotal > 0
            ? `<div class="about-update-progress"><div style="width:${Math.min(100, (state.appUpdateDone / state.appUpdateTotal) * 100).toFixed(1)}%"></div></div>`
            : ''
        }
      </div>
      <button type="button" class="btn primary about-update-btn" data-action="check-app-update" ${state.appUpdateBusy ? 'disabled' : ''}>${state.appUpdateBusy ? '正在处理…' : '检查新版本'}</button>
    </div>
  </section>
  <section class="adv-section card about-update-card">
    <div class="about-update-row">
      <div class="about-update-info">
        <h3 class="adv-section-title">游戏内获取（ViceHook 组件）</h3>
        <p class="about-update-lead">${
          state.vicehook?.installed
            ? `已安装${state.vicehook.version ? ` <b>v${esc(state.vicehook.version)}</b>` : '（版本未知）'} · ${esc(state.vicehook.directory)}`
            : '未安装 · 可选组件'
        }。安装后可以在「频道状态」打开「从游戏里直接读取（ViceHook 组件，实验）」；没有安装时 HearClear 照常用声纹识别。</p>
        <p class="about-update-lead">只从官方仓库 <b>0x000NULL/vicehook</b> 下载，按发布页的 SHA-256 校验后调用官方安装器，只装核心组件（不含菜单）；需要先关闭游戏。安装与更新都会自动识别本机加载器（LARP / VODKA / VIctory 等）。</p>
        <p class="about-update-lead">${esc(`当前识别方式：${recognitionModeText()}`)}</p>
        <p class="about-update-lead">${esc(vicehookExportLine())}</p>
        <p class="about-update-lead">${esc(gameDataRuntimeLine())}</p>
        <p class="about-update-status" id="about-vicehook-status">${esc(state.vicehookText || (state.vicehook ? (state.vicehook.installed ? '已安装' : '尚未安装') : '尚未检测'))}</p>
        ${
          state.vicehookBusy && state.vicehookTotal > 0
            ? `<div class="about-update-progress"><div style="width:${Math.min(100, (state.vicehookDone / state.vicehookTotal) * 100).toFixed(1)}%"></div></div>`
            : ''
        }
      </div>
      <button type="button" class="btn primary about-update-btn" data-action="install-vicehook" ${state.vicehookBusy ? 'disabled' : ''}>${state.vicehookBusy ? '正在处理…' : state.vicehook?.installed ? '更新 ViceHook' : '安装 ViceHook'}</button>
    </div>
  </section>
  <section class="adv-section card">
    <h3 class="adv-section-title">使用要点</h3>
    <ul class="about-list">
      <li><b>第一次使用：</b>在「资源下载」页安装需要的识别库（电台与播客 / 音乐歌词 / NPC 对白 / 警频播报，各自独立，可只装需要的），装完后在游戏里把对应频道关掉再打开，或重启游戏。</li>
      <li><b>调整外观：</b>「字体与字幕」改每个区域的字体、字间距与显示语言；「配色与字号」改颜色、不透明度与字号；「警频与警情」改警频模式与警情卡外观。</li>
      <li><b>摆放位置：</b>「位置预览」里拖动各区域，拖右边 / 下边改大小；空格切换选区，方向键微调，靠近边缘或中线会自动吸附。</li>
      <li><b>快捷键：</b>默认 Ctrl+Shift+U 打开本设置、Ctrl+Shift+Y 切换全部字幕、Ctrl+Shift+1–4 分别开关四个频道；游戏窗口在前台时生效。</li>
      <li><b>保存：</b>改完后点右下角「保存设置」，显示样式和快捷键立即生效；更换数据库语言或资源目录后需要重启游戏。</li>
    </ul>
    <div class="about-shortcuts">
      <div class="about-shortcut"><kbd>Ctrl</kbd><kbd>Shift</kbd><kbd>U</kbd><span>打开设置窗口</span></div>
      <div class="about-shortcut"><kbd>Ctrl</kbd><kbd>Shift</kbd><kbd>Y</kbd><span>显示 / 隐藏全部字幕</span></div>
      <div class="about-shortcut"><kbd>Ctrl</kbd><kbd>Shift</kbd><kbd>1</kbd><span>电台与播客</span></div>
      <div class="about-shortcut"><kbd>Ctrl</kbd><kbd>Shift</kbd><kbd>2</kbd><span>音乐歌词</span></div>
      <div class="about-shortcut"><kbd>Ctrl</kbd><kbd>Shift</kbd><kbd>3</kbd><span>NPC 对白</span></div>
      <div class="about-shortcut"><kbd>Ctrl</kbd><kbd>Shift</kbd><kbd>4</kbd><span>警频播报与警情卡</span></div>
    </div>
  </section>
  <section class="adv-section card">
    <h3 class="adv-section-title">更新与反馈</h3>
    <ul class="about-list">
      <li><b>下载与更新：</b>github.com/mpegavi/hearclear-mods（Releases 页提供程序安装包与字幕库更新）。</li>
      <li><b>问题反馈：</b>在项目页面反馈时请附上：HearClear 版本（本页可见）、Windows 版本、涉及的频道，以及 hearclear.log 最后约 20 行。</li>
      <li><b>故障排查：</b>按快捷键没反应先看 Mod 目录里有没有 hearclear.log；频道显示「已加载」却没有字幕，检查频道开关与默认显示，并先确认游戏使用窗口化或无边框窗口模式。</li>
    </ul>
  </section>
  <section class="adv-section card">
    <h3 class="adv-section-title">许可与致谢</h3>
    <ul class="about-list">
      <li><b>程序：</b>采用 GPL-3.0-only 许可，详见随附 LICENSE。</li>
      <li><b>字体：</b>随包的 Source Han Sans SC、Roboto Condensed 采用 SIL Open Font License 1.1，许可文本见 HearClear-fonts/OFL-*.txt。</li>
      <li><b>字幕与识别资源：</b>版权归原权利人所有；字幕数据 © Veyra-LocalizationPlus 各贡献者，详见随附 THIRD_PARTY.md 与 licenses/ 目录。</li>
    </ul>
  </section>`
}

// ---------------------------------------------------------------- 页装配

export function drawCurrentPage(options: { keepFocus?: boolean } = {}): void {
  const tab = tabs.find((t) => t.id === state.page) ?? tabs[0]
  const content = el('settings-content')
  if (tab.id === 'preview') ensurePreview()
  if (tab.id === 'channels') ensureResources()

  // 记录焦点与选区，重绘后恢复（vodka 的 replaceContent 做法）。
  let focusId: string | null = null
  let selection: [number, number] | null = null
  if (options.keepFocus !== false && document.activeElement instanceof HTMLElement && content.contains(document.activeElement)) {
    focusId = document.activeElement.id
    if (document.activeElement instanceof HTMLInputElement && document.activeElement.type === 'text') {
      selection = [document.activeElement.selectionStart ?? 0, document.activeElement.selectionEnd ?? 0]
    }
  }

  const pageHead = `<header class="page-head"><h1>${esc(tab.title)}</h1>${tab.desc ? `<p>${esc(tab.desc)}</p>` : ''}</header>`
  content.innerHTML =
    pageHead +
    (tab.id === 'channels'
      ? renderChannelsPage()
      : tab.id === 'font'
      ? renderFontPage()
      : tab.id === 'appearance'
        ? renderAppearancePage()
        : tab.id === 'preview'
          ? renderPreviewPage()
          : tab.id === 'resources'
            ? renderResourcesPage()
            : tab.id === 'about'
              ? renderAboutPage()
              : renderSections(tab) || noMatch())

  if (focusId) {
    const again = document.getElementById(focusId) as HTMLInputElement | null
    if (again) {
      again.focus({ preventScroll: true })
      if (selection && again.type === 'text') again.setSelectionRange(selection[0], selection[1])
    }
  }

  const preview = tab.id === 'preview'
  el('inspector').innerHTML = preview ? '' : renderInspector(tab)
  el('settings-scroll').classList.toggle('is-preview', preview)
  document.querySelector<HTMLElement>('.settings-layout')?.classList.toggle('is-preview', preview)
  document.querySelector<HTMLElement>('.settings-layout')?.classList.toggle('is-wide', preview)
  content.classList.toggle('is-preview', preview)
  if (preview) {
    fitPreviewStage()
    paintPreviewCanvas()
    schedulePreviewFrame()
  }
  updateChrome(tab)
}

function renderInspector(tab: TabDef): string {
  const changed = changedCount(tab)
  const differs = changedCount(tab, 'default')
  return `<div class="inspector-card">
      <span class="stat-label">本页未保存改动</span>
      <div class="stat-value"><b>${changed}</b><span>项</span></div>
      <div class="inspector-actions">
        <button type="button" class="btn sm ghost" id="changed-filter" aria-pressed="${state.changedOnly}">只看未保存 <b>(${changed})</b></button>
        <button type="button" class="btn sm ghost" id="reset-page-btn" ${differs ? '' : 'disabled'}>恢复本页默认</button>
      </div>
    </div>
    ${
      tab.tips?.length
        ? `<div class="inspector-card">
            <span class="stat-label">使用说明</span>
            <ul class="tips">${tab.tips.map((tip) => `<li>${esc(tip)}</li>`).join('')}</ul>
          </div>`
        : ''
    }
`
}

/// 统计本页符合 mode 的行数：unsaved＝相对上次保存有改动（橙点/页签）；
/// default＝相对默认值有改动（「恢复本页默认」是否可用）。
function changedCount(tab: TabDef, mode: 'unsaved' | 'default' = 'unsaved'): number {
  const rowCheck = mode === 'unsaved' ? isUnsaved : isModified
  const fieldCheck = mode === 'unsaved' ? fieldUnsaved : fieldModified
  let count = 0
  if (tab.sections) {
    for (const section of tab.sections) for (const field of section.fields) if (fieldCheck(field)) count++
  }
  if (tab.id === 'channels') {
    for (const row of CHANNEL_ROWS) if (rowCheck([`channels.${row.channel}`, `channel_hotkeys.${row.index}`])) count++
  }
  if (tab.id === 'font') {
    for (const row of FONT_ROWS) {
      const paths = [
        `subtitle_styles.blocks.${row.block}.font_family`,
        `subtitle_styles.blocks.${row.block}.letter_spacing`,
        ...(row.channel ? [`subtitle_styles.${row.channel}.display`] : []),
      ]
      if (rowCheck(paths)) count++
    }
    for (const field of fontExtraFields()) if (fieldCheck(field)) count++
  }
  if (tab.id === 'appearance') {
    for (const row of APPEARANCE_ROWS) if (rowCheck(appearancePaths(row.block))) count++
  }
  if (tab.id === 'preview') {
    for (const row of APPEARANCE_ROWS) if (rowCheck(previewPaths(row.block))) count++
  }
  return count
}

/// 把斜切指示块对齐到当前 tab。用 tab 按钮当前实际尺寸计算，并在徽标显隐、
/// 字体或翻译替换等布局变化后再调用一次，避免第一次切换时停在旧尺寸/位置。
function placeTabIndicator(tabId?: string): void {
  const track = document.getElementById('tab-track')
  const ul = document.getElementById('tab-ul')
  if (!track || !ul) return
  const id = tabId ?? (tabs.find((item) => item.id === state.page) ?? tabs[0]).id
  const active = Array.from(track.querySelectorAll<HTMLElement>('[data-tab]')).find(
    (button) => button.dataset.tab === id,
  )
  if (!active) return
  const trackRect = track.getBoundingClientRect()
  const rect = active.getBoundingClientRect()
  ul.style.setProperty('--x', `${rect.left - trackRect.left + track.scrollLeft}px`)
  ul.style.setProperty('--w', `${rect.width}px`)
  ul.classList.add('placed')
}

function updateChrome(tab: TabDef): void {
  const track = el('tab-track')
  const buttons = Array.from(track.querySelectorAll<HTMLElement>('[data-tab]'))
  buttons.forEach((button) => {
    button.setAttribute('aria-selected', String(button.dataset.tab === tab.id))
    const def = tabs.find((item) => item.id === button.dataset.tab)
    const count = def ? changedCount(def) : 0
    button.classList.toggle('has-changes', count > 0)
    const badge = button.querySelector<HTMLElement>('.tab-count')
    if (badge) {
      badge.textContent = String(count)
      badge.hidden = count === 0
      badge.title = count > 0 ? `${count} 项未保存` : ''
    }
  })

  // 指示条跟随当前 tab；下一帧再校正一次，防止徽标/翻译/字体导致宽度晚一拍。
  placeTabIndicator(tab.id)
  requestAnimationFrame(() => placeTabIndicator())

  const dirty = isDirty()
  const pill = el('sync-pill')
  const pillText = el('sync-text')
  pill.classList.toggle('is-dirty', dirty)
  pill.classList.toggle('is-busy', state.saving)
  if (state.saving) pillText.textContent = '保存中…'
  else if (dirty) pillText.textContent = '有未保存修改'
  else pillText.textContent = '已保存'

  el<HTMLButtonElement>('save-btn').disabled = !dirty || state.saving
  el<HTMLButtonElement>('discard-btn').disabled = !dirty || state.saving
  el<HTMLButtonElement>('save-btn').classList.toggle('primary', true)
  el('search-clear').hidden = !state.search

  const notice = el('notice')
  if (state.notice) {
    notice.textContent = state.notice.text
    notice.classList.toggle('error', state.notice.error)
    notice.hidden = false
  } else {
    notice.hidden = true
  }
}

let noticeTimer: number | undefined

export function setNotice(text: string | null, error = false): void {
  if (noticeTimer !== undefined) {
    window.clearTimeout(noticeTimer)
    noticeTimer = undefined
  }
  state.notice = text ? { text, error } : null
  const notice = el('notice')
  if (notice) {
    if (state.notice) {
      notice.textContent = state.notice.text
      notice.classList.toggle('error', state.notice.error)
      notice.hidden = false
    } else {
      notice.hidden = true
    }
  }
  // 成功提示过一会儿自己消失；错误提示留着直到用户处理。
  if (text && !error) {
    const shown = text
    noticeTimer = window.setTimeout(() => {
      if (state.notice?.text === shown) {
        state.notice = null
        const current = el('notice')
        if (current) current.hidden = true
      }
    }, 2500)
  }
}

export function setSaving(saving: boolean): void {
  state.saving = saving
  const tab = tabs.find((t) => t.id === state.page) ?? tabs[0]
  updateChrome(tab)
}

/// 文件本身的接口检查：不启动游戏，直接看 DLL 导出表是否齐全。
function vicehookExportLine(): string {
  const status = state.vicehook
  if (!status) return ''
  if (!status.installed) return ''
  if (status.exports_ok) {
    return `导出检查：齐全（${status.export_count ?? 0} 个导出）`
  }
  const missing = (status.missing ?? []).join('、')
  return `导出检查：不通过${missing ? ` —— 缺少 ${missing}` : ''}（需要 ViceHook 0.12 或更高，请更新）`
}

/// 在「频道状态」页打开「从游戏里直接读取」时立刻检查一次：文件在不在、导出齐不齐、
/// 上一次游戏里有没有验证通过；不等到进游戏才知道。
async function verifyGameDataEnable(): Promise<void> {
  try {
    const status = await vicehookStatus()
    state.vicehook = status
    patchGameDataStatus()
    if (!status.installed) {
      setNotice('已打开，但没有找到 ViceHook.dll —— 装好并让 Mod 加载器加载它之后，游戏内获取才会生效；可在「关于」页安装。', true)
      return
    }
    if (!status.exports_ok) {
      const missing = (status.missing ?? []).join('、')
      setNotice(`已打开，但 ViceHook 不兼容：缺少 ${missing} —— 版本太旧或被裁剪，请到「关于」页更新。`, true)
      return
    }
    const runtime = status.runtime
    if (runtime && (runtime.state === 'not_loaded' || runtime.state === 'incompatible')) {
      setNotice(`已打开，但上一次游戏里的验证没有通过：${gameDataRuntimeLine()}`, true)
      return
    }
    if (runtime?.state === 'attached') {
      setNotice(`已打开。${gameDataRuntimeLine()}`)
      return
    }
    setNotice('已打开。ViceHook 文件与导出检查通过；启动一次游戏后，这里会显示游戏内的验证结果。')
  } catch (error) {
    setNotice(errorText(error), true)
  }
}

type RecognitionKind = 'ok' | 'partial' | 'fingerprint'

interface RecognitionModeInfo {
  /** 顶栏常驻的短标签。 */
  short: string
  /** 频道页 / 关于页的完整说明。 */
  text: string
  /** 顶栏标签配色：ok＝蓝色（可用）；partial＝琥珀色（待确认/部分）；fingerprint＝灰色。 */
  kind: RecognitionKind
}

/// 当前的识别方式：把设置（自动 / 只用游戏内获取 / 只用声纹识别）和 ViceHook 运行状态
/// 合成界面要显示的三段文字。选「只用游戏内获取」（fingerprint_fallback=false）时，
/// 文字和配色都要和自动模式区分开，不能再说「回退声纹识别」。
function recognitionModeInfo(): RecognitionModeInfo {
  const enabled = getPath(state.settings, 'game_data') === true
  const fallback = getPath(state.settings, 'fingerprint_fallback') !== false
  const only = enabled && !fallback
  if (!enabled) {
    return { short: '识别方式：声纹识别', text: '声纹识别（声纹库）', kind: 'fingerprint' }
  }
  const status = state.vicehook
  if (status && !status.installed) {
    return only
      ? { short: '识别方式：只用游戏内获取（未安装组件）', text: '只用游戏内获取（还没安装游戏内获取组件，不会有字幕）', kind: 'fingerprint' }
      : { short: '识别方式：声纹识别（未安装组件）', text: '声纹识别（还没安装游戏内获取组件）', kind: 'fingerprint' }
  }
  if (status && status.installed && !status.exports_ok) {
    return only
      ? { short: '识别方式：只用游戏内获取（组件需更新）', text: '只用游戏内获取（游戏内获取组件不兼容，需要更新；不会有字幕）', kind: 'fingerprint' }
      : { short: '识别方式：声纹识别（组件需更新）', text: '声纹识别（游戏内获取组件不兼容，需要更新）', kind: 'fingerprint' }
  }
  const runtime = status?.runtime ?? state.channelLive?.game_data
  if (runtime?.state === 'not_loaded') {
    return only
      ? { short: '识别方式：只用游戏内获取（组件未加载）', text: '只用游戏内获取（游戏内获取组件在游戏里没有加载）', kind: 'fingerprint' }
      : { short: '识别方式：声纹识别（组件未加载）', text: '声纹识别（游戏内获取组件在游戏里没有加载）', kind: 'fingerprint' }
  }
  if (runtime?.state === 'incompatible') {
    return only
      ? { short: '识别方式：只用游戏内获取（组件不兼容）', text: '只用游戏内获取（游戏内获取组件不兼容，需要更新；不会有字幕）', kind: 'fingerprint' }
      : { short: '识别方式：声纹识别（组件不兼容）', text: '声纹识别（游戏内获取组件不兼容，需要更新）', kind: 'fingerprint' }
  }
  if (runtime?.state === 'attached') {
    const summary = probeSummary()
    if (summary) {
      if (!summary.usable) {
        return only
          ? { short: '识别方式：只用游戏内获取（无锚点）', text: '只用游戏内获取（组件已加载，但没匹配到音频锚点；不会有字幕）', kind: 'fingerprint' }
          : { short: '识别方式：声纹识别（无锚点）', text: '声纹识别（游戏内获取组件已加载，但没匹配到音频锚点）', kind: 'fingerprint' }
      }
      const { resolved, total, radio, speech } = summary
      if (radio && speech) {
        return only
          ? { short: '识别方式：只用游戏内获取', text: `只用游戏内获取（音频锚点已对上 ${resolved}/${total}）；不回退声纹识别`, kind: 'ok' }
          : { short: '识别方式：游戏内获取 + 声纹回退', text: `游戏内获取可用：音频锚点已对上（${resolved}/${total}）；对不上时回退声纹识别`, kind: 'ok' }
      }
      if (radio || speech) {
        return only
          ? { short: '识别方式：只用游戏内获取（部分锚点）', text: `只用游戏内获取（部分锚点 ${resolved}/${total}）；没有锚点的音频不会有字幕`, kind: 'partial' }
          : { short: '识别方式：游戏内获取（部分）+ 声纹', text: `游戏内获取部分可用：音频锚点 ${resolved}/${total}；其余回退声纹识别`, kind: 'partial' }
      }
      return only
        ? { short: '识别方式：只用游戏内获取（锚点不可用）', text: `只用游戏内获取（组件已加载，但音频锚点不可用：锚点 ${resolved}/${total}）`, kind: 'fingerprint' }
        : { short: '识别方式：声纹识别（锚点不可用）', text: `声纹识别（游戏内获取组件已加载，但音频锚点不可用：锚点 ${resolved}/${total}）`, kind: 'fingerprint' }
    }
    return only
      ? { short: '识别方式：只用游戏内获取（待确认）', text: '只用游戏内获取；进一次游戏后确认是否生效', kind: 'partial' }
      : { short: '识别方式：游戏内获取（待确认）', text: '游戏内获取优先，对不上时回退声纹识别', kind: 'partial' }
  }
  return only
    ? { short: '识别方式：只用游戏内获取（待确认）', text: '只用游戏内获取；进一次游戏后确认是否生效', kind: 'partial' }
    : { short: '识别方式：游戏内获取（待游戏内确认）', text: '游戏内获取优先；进一次游戏后确认是否生效', kind: 'partial' }
}

/// 频道页 / 关于页上的一句「当前识别方式」：用大白话说明当前走的是哪条路。
function recognitionModeText(): string {
  return recognitionModeInfo().text
}

/// 顶栏常驻标签用的分类：ok＝游戏内获取可用；partial＝部分可用；fingerprint＝声纹识别。
function recognitionModeKind(): RecognitionKind {
  return recognitionModeInfo().kind
}

/// 顶栏常驻的一句短文案：在任何页面都能一眼看出现在用的是哪条路。
function recognitionModeShort(): string {
  return recognitionModeInfo().short
}

/// 探针的锚点健康度。优先读状态文件里的结构化字段（新版插件写的），
/// 旧状态文件才退回从说明文字里抠。
interface ProbeSummary {
  resolved: number
  total: number
  radio: boolean
  speech: boolean
  wanted: boolean
  /** 至少一条音频链路可用（电台或对白）。 */
  usable: boolean
}

function probeSummary(): ProbeSummary | null {
  const runtime = state.vicehook?.runtime ?? state.channelLive?.game_data
  const probe = runtime?.parts?.probe
  if (probe) {
    return {
      resolved: probe.resolved,
      total: probe.total,
      radio: probe.radio,
      speech: probe.speech,
      wanted: probe.wanted,
      usable: probe.radio || probe.speech,
    }
  }
  const detail = runtime?.detail ?? ''
  const match = /game probe: anchors (\d+)\/(\d+)\s*\(radio=(true|false), speech=(true|false)(?:, wanted=(true|false))?\)/.exec(
    detail,
  )
  if (!match) {
    return /no usable anchors/i.test(detail)
      ? { resolved: 0, total: 0, radio: false, speech: false, wanted: false, usable: false }
      : null
  }
  const [, got, total, radio, speech, wanted] = match
  return {
    resolved: Number(got),
    total: Number(total),
    radio: radio === 'true',
    speech: speech === 'true',
    wanted: wanted === 'true',
    usable: radio === 'true' || speech === 'true',
  }
}

const yesNo = (value: boolean): string => (value ? '✓' : '✗')

/// 一个频道当前走哪条识别路径：电台锚点喂电台与音乐，对白锚点喂 NPC 与警频。
/// 能力缺失时自动模式回退声纹识别，「只用游戏内获取」则那个频道不会有字幕。
function channelPathLabel(channel: string): string {
  const mode = recognitionModeChoice(state.settings)
  if (mode === 'voiceprint') return '识别路径：声纹识别'
  const summary = probeSummary()
  if (!summary) return ''
  const ok = channel === 'radio' || channel === 'music' ? summary.radio : summary.speech
  if (ok) return '识别路径：游戏内获取'
  const fallback = getPath(state.settings, 'fingerprint_fallback') !== false
  return fallback ? '识别路径：声纹回退' : '识别路径：没有字幕'
}

/// 每个频道当前实际走哪条识别路径：探针的三个能力分别喂哪几个频道。
///
/// 电台锚点 → 电台与播客 / 音乐歌词；对白锚点 → NPC 对白 / 警频播报；
/// 通缉锚点 → 通缉星级（警情卡）。能力缺失时，自动模式回退声纹识别，
/// 「只用游戏内获取」则那个频道不会有字幕。
function recognitionPathLine(): string {
  const mode = recognitionModeChoice(state.settings)
  if (mode === 'voiceprint') return '当前路径：全部频道走声纹识别（不读取游戏数据）'
  const summary = probeSummary()
  if (!summary) return ''
  const fallback = getPath(state.settings, 'fingerprint_fallback') !== false
  const path = (ok: boolean, label: string): string => {
    if (ok) return `${label} → 游戏内获取`
    return fallback ? `${label} → 声纹回退` : `${label} → 没有字幕`
  }
  return [
    '当前路径：',
    [
      path(summary.radio, '电台/音乐'),
      path(summary.speech, 'NPC/警频'),
      path(summary.wanted, '通缉星级'),
    ].join(' · '),
  ].join('')
}

/// 「识别方式」下面的结构化状态：分行列出可用性、组件与版本、每个频道当前
/// 走的路径、逐条提示——不用再把一整句英文说明原样贴在界面上。
function gameDataStatusLines(): string[] {
  const lines: string[] = []
  const status = state.vicehook
  const runtime = state.vicehook?.runtime ?? state.channelLive?.game_data
  if (!status && !runtime) return lines

  if (status) {
    if (!status.installed) {
      lines.push('ViceHook：未安装（可在「关于」页安装）')
    } else {
      const version = status.version ? ` v${status.version}` : ''
      if (status.exports_ok) {
        lines.push(`ViceHook${version}：导出齐全（${status.export_count ?? 0} 个导出）`)
      } else {
        const missing = (status.missing ?? []).join('、')
        lines.push(`ViceHook${version}：缺少导出 ${missing}（版本太旧或被裁剪，请到「关于」页更新）`)
      }
    }
  }
  if (
    recognitionModeChoice(state.settings) === 'game_data' &&
    status &&
    (!status.installed || !status.exports_ok)
  ) {
    lines.push('只用游戏内获取需要先装好 ViceHook')
  }

  if (runtime) {
    const phrases: Record<string, string> = {
      disabled: '未启用（识别方式选了「只用声纹识别」）',
      waiting: '正在等待 ViceHook.dll 被加载',
      not_loaded: '未加载 —— 游戏进程里没有 ViceHook.dll',
      incompatible: '不兼容 —— ViceHook 缺少需要的导出函数',
      attached: '已连接 —— 游戏内获取可用',
    }
    const summary = probeSummary()
    const probeText = summary
      ? `探针锚点 ${summary.resolved}/${summary.total} · 电台 ${yesNo(summary.radio)} 对白 ${yesNo(summary.speech)} 通缉 ${yesNo(summary.wanted)}`
      : ''
    lines.push(
      ['游戏内验证：', phrases[runtime.state] ?? runtime.label, probeText ? ` · ${probeText}` : '']
        .join('')
        .trim(),
    )
    const parts = runtime.parts
    const build: string[] = []
    if (parts?.vicehook) build.push(`组件版本 ViceHook ${parts.vicehook}`)
    if (parts?.game_build) build.push(`游戏构建 ${parts.game_build}`)
    if (build.length) lines.push(build.join(' · '))
    const path = recognitionPathLine()
    if (path) lines.push(path)
    for (const notice of parts?.notices ?? []) {
      lines.push(`提示：${notice.code} — ${notice.detail}`)
    }
  }
  return lines
}

/// 只更新开关旁边那行，不整页重绘（频道页每 650ms 轮询一次）。
function patchGameDataStatus(): void {
  const element = document.getElementById('game-data-status')
  if (element) {
    element.innerHTML = gameDataStatusLines()
      .map((line) => `<span class="setting-desc">${esc(line)}</span>`)
      .join('')
  }
  patchRecognitionMode()
}

/// 游戏内探针（ViceHook）的实际验证结果：文件在不在，和游戏里有没有真的
/// 加载上，是两件事。状态由游戏里的 DLL 写进 `hearclear-status.json`。
function gameDataRuntimeLine(): string {
  const runtime = state.vicehook?.runtime ?? state.channelLive?.game_data
  if (!runtime) {
    return state.vicehook?.installed
      ? '游戏内验证：还没有记录 —— 启动一次游戏就能确认 ViceHook 是否真的被加载。'
      : ''
  }
  const phrases: Record<string, string> = {
    disabled: '未启用（识别方式选了「只用声纹识别」）',
    waiting: '正在等待 ViceHook.dll 被加载',
    not_loaded: '未加载 —— 游戏进程里没有 ViceHook.dll，检查 Mod 加载器是否加载了 mods 目录',
    incompatible: '不兼容 —— ViceHook 缺少需要的导出函数，版本太老',
    attached: '已连接 —— 游戏内获取可用',
  }
  const phrase = phrases[runtime.state] ?? runtime.label
  const when = runtime.at ? new Date(runtime.at * 1000).toLocaleString() : ''
  const parts = [`游戏内验证：${phrase}`]
  const summary = probeSummary()
  if (summary) {
    parts.push(
      `探针锚点 ${summary.resolved}/${summary.total} · 电台 ${yesNo(summary.radio)} 对白 ${yesNo(summary.speech)} 通缉 ${yesNo(summary.wanted)}`,
    )
  }
  const build: string[] = []
  if (runtime.parts?.vicehook) build.push(`组件版本 ViceHook ${runtime.parts.vicehook}`)
  if (runtime.parts?.game_build) build.push(`游戏构建 ${runtime.parts.game_build}`)
  parts.push(...build)
  if (runtime.detail) parts.push(runtime.detail)
  if (when) parts.push(when)
  return parts.join(' · ')
}

export { redrawPage }
