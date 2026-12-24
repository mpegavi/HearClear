import { getPath } from './paths'

export interface SubtitleLanguage {
  id: string
  nativeName: string
  /** 上游当前语言包覆盖的频道（v1.3.0 实测）。 */
  channels: string[]
  note: { zh: string; en: string }
}

/// 上游字幕语言（GTAVI-LocalizationPlus-Translations 当前发布的语言包）。
export const SUBTITLE_LANGUAGES: SubtitleLanguage[] = [
  {
    id: 'zh-Hans',
    nativeName: '简体中文',
    channels: ['radio', 'music', 'npc', 'police'],
    note: { zh: '四个频道都有简体中文字幕。', en: 'Simplified Chinese subtitles for all four channels.' },
  },
  {
    id: 'zh-Hant',
    nativeName: '繁體中文',
    channels: ['radio', 'music', 'npc', 'police'],
    note: { zh: '四个频道都有繁体中文字幕。', en: 'Traditional Chinese subtitles for all four channels.' },
  },
  {
    id: 'ko',
    nativeName: '한국어',
    channels: ['radio', 'npc', 'police'],
    note: {
      zh: '电台、NPC 对白和警频有韩语字幕；音乐歌词暂无韩语，将显示原文。',
      en: 'Korean for radio, NPC dialogue and police radio; music lyrics have no Korean pack and show the original text.',
    },
  },
  {
    id: 'ru',
    nativeName: 'Русский',
    channels: ['radio'],
    note: {
      zh: '目前只有电台与播客有俄语译文（部分条目）；其余频道将显示原文。',
      en: 'Radio only for now (partial); other channels show the original text.',
    },
  },
]

export function languageLabel(id: string): string {
  return SUBTITLE_LANGUAGES.find((lang) => lang.id === id)?.nativeName ?? id
}

export function languageNote(id: string, uiLanguage: string): string {
  const entry = SUBTITLE_LANGUAGES.find((lang) => lang.id === id)
  if (!entry) return ''
  return uiLanguage === 'en' ? entry.note.en : entry.note.zh
}

/// 当前界面语言是中文还是英文（用于后端返回的固定说明文字）。
export function uiLanguageFromSettings(settings: Record<string, unknown>): 'zh-Hans' | 'en' {
  const preference = String(getPath(settings, 'ui_language') ?? 'auto')
  if (preference === 'zh-Hans' || preference === 'en') return preference
  const languages = typeof navigator !== 'undefined' ? navigator.languages ?? [navigator.language] : []
  return languages.some((tag) => /^zh/i.test(tag)) ? 'zh-Hans' : 'en'
}
