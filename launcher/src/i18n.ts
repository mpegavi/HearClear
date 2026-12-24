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
]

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
