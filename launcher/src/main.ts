import './style.css'
import { listen } from '@tauri-apps/api/event'
import { bootstrap, saveSettings } from './api'
import {
  drawCurrentPage,
  refreshChannelLive,
  refreshResourceStatus,
  refreshViceHookStatus,
  renderShell,
  resetPreviewCache,
  setNotice,
  setSaving,
  syncResourceScope,
  wireShell,
} from './render'
import { state } from './state'
import { errorText, startI18n } from './i18n'

async function main(): Promise<void> {
  const boot = await bootstrap()
  state.boot = boot
  state.settings = boot.settings
  state.saved = structuredClone(boot.settings)
  state.defaults = boot.defaults
  state.resourceScope = `${String(boot.settings.resource_dir ?? '')}|${String(boot.settings.language ?? '')}`

  startI18n(boot.settings)
  document.getElementById('app')!.innerHTML = renderShell()
  wireShell(handleSave, handleDiscard)
  wireWindowControls()
  await listen<{ label: string; text: string }>('install-status', (event) => {
    state.installLabel = event.payload.label
    state.installStatus = event.payload.text
    // 安装/更新在后台继续跑；只有停留在资源页才重绘进度，别打断别的页面的操作。
    if (state.page === 'resources') drawCurrentPage()
  })
  await listen<{ label: string; done: number; total: number }>('install-progress', (event) => {
    state.installLabel = event.payload.label
    state.installDone = event.payload.done
    state.installTotal = event.payload.total
    if (state.page === 'resources') drawCurrentPage()
  })
  await listen<{ text: string }>('app-update-status', (event) => {
    state.appUpdateText = event.payload.text
    if (state.page === 'about') drawCurrentPage()
  })
  await listen<{ done: number; total: number }>('app-update-progress', (event) => {
    state.appUpdateDone = event.payload.done
    state.appUpdateTotal = event.payload.total
    if (state.page === 'about') drawCurrentPage()
  })
  await listen<{ text: string }>('vicehook-status', (event) => {
    state.vicehookText = event.payload.text
    if (state.page === 'about') drawCurrentPage()
  })
  await listen<{ done: number; total: number }>('vicehook-progress', (event) => {
    state.vicehookDone = event.payload.done
    state.vicehookTotal = event.payload.total
    if (state.page === 'about') drawCurrentPage()
  })
  await refreshResourceStatus()
  void refreshViceHookStatus()
  if (boot.loadError) setNotice(boot.loadError, true)
  drawCurrentPage()
  // 频道页的「游戏内状态」跟着游戏里的快捷键刷新：停留在频道页时约 650ms 轮询一次。
  window.setInterval(() => {
    if (state.page === 'channels') void refreshChannelLive()
    else void refreshViceHookStatus()
  }, 650)
}

function wireWindowControls(): void {
  // 自绘标题栏：窗口控制走 Tauri 窗口 API（权限见 capabilities/default.json）。
  void import('@tauri-apps/api/window').then(({ getCurrentWindow }) => {
    const win = getCurrentWindow()
    document.querySelectorAll<HTMLElement>('[data-win]').forEach((button) => {
      button.addEventListener('click', () => {
        const action = button.dataset.win
        if (action === 'min') void win.minimize()
        else if (action === 'max') void win.toggleMaximize()
        else void win.close()
      })
    })
  })
}

async function handleSave(): Promise<void> {
  setSaving(true)
  setNotice(null)
  try {
    const saved = await saveSettings(state.settings)
    state.settings = saved
    state.saved = structuredClone(saved)
    await refreshResourceStatus()
    setNotice('已保存', false)
  } catch (error) {
    setNotice(errorText(error), true)
  } finally {
    setSaving(false)
    drawCurrentPage()
  }
}

function handleDiscard(): void {
  state.settings = structuredClone(state.saved)
  // 位置预览的几何是拖动时在前端改过的，放弃修改后要重新向后端算一遍。
  resetPreviewCache()
  syncResourceScope()
  setNotice('已放弃修改', false)
  drawCurrentPage()
}

void main()
