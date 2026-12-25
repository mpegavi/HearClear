// 设置项元数据：每个字段的路径（hearclear.json 里的位置）、标题、说明与控件形态。
// 界面只按这份描述生成行；校验与落盘在 Rust 侧（hearclear 库的 Settings）。
import { SUBTITLE_LANGUAGES, languageNote, uiLanguageFromSettings } from './languages'
import { setPath } from './paths'

export interface FieldOpts {
  value: string
  label: string
}

export type Control = 'toggle' | 'segmented' | 'select' | 'text' | 'number' | 'hotkey'

export interface Synthetic {
  read: (s: Record<string, unknown>) => unknown
  write: (s: Record<string, unknown>, value: unknown) => void
}

export interface Field {
  /// hearclear.json 里的路径，例如 subtitle_styles.blocks.dialogue.letter_spacing。
  path: string
  label: string
  desc?: string
  control: Control
  options?: FieldOpts[]
  /// 空值对应 Rust 的 None（JSON null）。
  nullable?: boolean
  min?: number
  max?: number
  unit?: string
  placeholder?: string
  wide?: boolean
  mono?: boolean
  disabled?: (s: Record<string, unknown>) => boolean
  hint?: (s: Record<string, unknown>) => string
  /// 行标题旁的小标签（例如「需重启游戏」）。
  badge?: string
  /// 一个开关同时改多个字段时（例如 fit_text 作用于五个区域）用它读写。
  synthetic?: Synthetic
  /// 文本字段旁的「浏览…」按钮：选文件（布局 JSON）或选目录（资源目录）。
  browse?: 'file' | 'directory'
  /// 选项跟着其它设置变化时（例如字幕显示方式跟着数据库语言）用这个。
  optionsFor?: (s: Record<string, unknown>) => FieldOpts[]
  /// 配置里该字段留空（null/undefined）时，界面上显示与选中的值。
  effective?: (s: Record<string, unknown>) => unknown
}

export interface Section {
  title: string
  /// 分组标题下的一行说明。
  desc?: string
  fields: Field[]
}

export interface TabDef {
  id: string
  label: string
  title: string
  desc?: string
  /// 页面右侧「使用说明」卡片里的几条提示。
  tips?: string[]
  sections?: Section[]
}

/// 「字幕显示方式」的选项跟着「数据库语言」变：选了韩语就不该再写“中文优先”。
function languageShortName(language: string): string {
  switch (language) {
    case 'zh-Hant':
      return '繁体中文'
    case 'ko':
      return '韩语'
    case 'ru':
      return '俄语'
    default:
      return '中文'
  }
}

export function displayOptionsFor(language: string): FieldOpts[] {
  const name = languageShortName(language)
  return [
    { value: 'translation', label: `${name}优先` },
    { value: 'source', label: '仅显示原文' },
    { value: 'bilingual', label: `双语（${name} + 原文）` },
  ]
}

const displayLanguage = (s: Record<string, unknown>): string => String(s.language ?? 'zh-Hans')

/// 全局「字幕显示方式」下面的说明，同样按数据库语言换词。
function displayModeHint(s: Record<string, unknown>): string {
  const name = languageShortName(displayLanguage(s))
  return `各频道没有单独指定时都跟随这里：${name}优先＝显示「数据库语言」里的译文，没有译文就显示原文；仅显示原文＝不显示译文；双语（${name} + 原文）＝原文与译文同时显示`
}

const NONE = (path: string) => (s: Record<string, unknown>) => {
  let cur: unknown = s
  for (const part of path.split('.')) {
    if (cur == null || typeof cur !== 'object') return ''
    cur = (cur as Record<string, unknown>)[part]
  }
  return typeof cur === 'string' ? cur : ''
}

export const tabs: TabDef[] = [
  {
    id: 'general',
    label: '通用',
    title: '通用',
    desc: '字幕默认显示与语言、资源目录、界面布局与全局快捷键。',
    tips: [
      '改完点右下角「保存设置」才会写入 hearclear.json；「放弃修改」回到上次保存的状态。',
      '快捷键点键帽后直接按组合键录制（Ctrl、Shift 或 Alt 加字母/数字/F1–F24）；Backspace 清除，Esc 取消。',
      '更换数据库语言或资源目录后需要重启游戏才会生效。',
    ],
    sections: [
      {
        title: '界面与字幕语言',
        fields: [
          {
            path: 'ui_language',
            label: '界面语言',
            desc: '选择设置程序使用的语言；选「跟随系统」时，中文系统显示中文，其它系统显示 English。数据库语言（字幕用）在下方单独选择',
            control: 'select',
            options: [
              { value: 'auto', label: '跟随系统' },
              { value: 'zh-Hans', label: '简体中文' },
              { value: 'en', label: 'English' },
            ],
          },
          {
            path: 'language',
            label: '数据库语言',
            desc: '这里选择译文来自哪套上游语言包（简体中文／繁體中文／한국어／Русский）；「字幕显示方式」决定显示译文、原文还是两者，更换后需要重启游戏',
            control: 'select',
            options: SUBTITLE_LANGUAGES.map((lang) => ({ value: lang.id, label: lang.nativeName })),
            hint: (s) => languageNote(String(s.language ?? 'zh-Hans'), uiLanguageFromSettings(s)),
          },
        ],
      },
      {
        title: '字幕显示',
        fields: [
          { path: 'show_subtitles', label: '默认显示字幕', desc: '进入游戏时的初始总开关；游戏里可用快捷键临时隐藏全部字幕', control: 'toggle' },
          {
            path: 'display',
            label: '字幕显示方式',
            desc: '决定字幕显示译文、原文还是两者；选项跟着「数据库语言」变化',
            hint: displayModeHint,
            control: 'segmented',
            optionsFor: (s) => displayOptionsFor(displayLanguage(s)),
          },
        ],
      },
      {
        title: '资源与布局',
        fields: [
          { path: 'resource_dir', label: '资源目录', desc: '字幕库与识别索引所在目录，默认是程序目录下的 GameSub；可填相对路径或绝对路径', control: 'text', wide: true, placeholder: 'GameSub', badge: '需重启游戏', browse: 'directory' },
          { path: 'use_custom_layout', label: '使用导入的界面布局', desc: '按 hud-layout.json 摆放各字幕区域的位置与大小（不启用时用默认位置）；在「位置预览」里拖过的位置与缩放优先于布局文件', control: 'toggle' },
          {
            path: 'hud_layout_file',
            label: '界面布局文件',
            desc: '留空则自动查找：程序目录下的 hud-layout.json，其次是资源目录下的 ui/hud-layout.json',
            control: 'text',
            nullable: true,
            wide: true,
            placeholder: '留空自动查找',
            browse: 'file',
            disabled: (s) => s.use_custom_layout === false,
            hint: (s) =>
              s.use_custom_layout === false
                ? '没有启用「使用导入的界面布局」时不会读取布局文件（保留原值）'
                : '',
          },
        ],
      },
      {
        title: '全局快捷键',
        fields: [
          { path: 'settings_hotkey', label: '打开设置窗口', desc: '全局快捷键，默认 Ctrl+Shift+U；游戏窗口在前台时生效。点击键帽后按组合键录制（Ctrl／Shift／Alt ＋ 字母、数字或 F1–F24），Backspace 清除，Esc 取消', control: 'hotkey' },
          { path: 'toggle_hotkey', label: '显示／隐藏全部字幕', desc: '全局快捷键，默认 Ctrl+Shift+Y；录制方式同上', control: 'hotkey' },
        ],
      },
    ],
  },
  {
    id: 'channels',
    label: '频道状态',
    title: '频道状态',
    desc: '四个频道的默认开关与切换快捷键，以及字幕行为、NPC 对白与游戏数据选项。',
    tips: [
      '「默认」开关是进入游戏时的初始显示状态，游戏里用快捷键单独切换。',
      '频道快捷键不要和全局快捷键重复；重复时游戏里只有其中一个生效。',
      '字幕只对已安装对应识别库的频道生效，识别库可以在「资源下载」页安装与更新。',
    ],
    sections: [
      {
        title: '字幕行为',
        fields: [
          { path: 'steady_lyrics', label: '减少歌词动态效果', desc: '关闭歌词的滚动、扫亮等动画，只保留静态高亮', control: 'toggle' },
          { path: 'media_stereo_filter', label: '左右声道差异过大时隐藏', desc: '左右声道差超过 8 dB 时隐藏电台、播客与歌词字幕；识别照常进行，只是不再显示这些音频', control: 'toggle' },
        ],
      },
      {
        title: 'NPC 对白',
        fields: [
          {
            path: 'npc_mode',
            label: 'NPC 对白模式',
            desc: '补全＝没识别到时按对话目录补全下一句（显示更连贯）；精确＝只显示有音频依据的句子（可能漏句，但不会凭空多出一句）',
            control: 'segmented',
            options: [
              { value: 'completion', label: '补全' },
              { value: 'precision', label: '精确' },
            ],
          },
          {
            path: 'npc_completion_startup',
            label: '补全模式：额外首句探测（实验）',
            desc: '在对话开头多尝试识别一次首句；只在「补全」模式下生效，切到「精确」时灰显但保留设置',
            control: 'toggle',
            disabled: (s) => s.npc_mode !== 'completion',
          },
          {
            path: 'npc_nearby_lines',
            label: '显示附近其他对话',
            desc: '装好 ViceHook 并打开「读取游戏状态」后，在主行上面用分隔线隔开显示附近其他对话组（每组只显示最新一句，按离玩家由近到远，最多 3 组）；同一场对话的人按句序接在主对话里。实际显示条数还受区域高度和「最多显示条数」限制',
            control: 'toggle',
            disabled: (s) => s.game_data !== true,
            synthetic: {
              // 配置里仍存条数：0＝关闭，打开＝默认 2（只作旧配置兼容，实际条数由条数设置和空间决定）。
              read: (s) => Number(s.npc_nearby_lines ?? 2) > 0,
              write: (s, value) => setPath(s, 'npc_nearby_lines', value ? 2 : 0),
            },
          },
          {
            path: 'npc_max_lines',
            label: '最多显示条数',
            desc: 'NPC 字幕最多显示几行（含主行、其他对话组和历史句），范围 1–6，默认 2；放不下时先丢最远的其他对话组，再丢最旧的历史句，实际还受 NPC 区域高度限制',
            control: 'number',
            min: 1,
            max: 6,
            unit: '条',
            placeholder: '2',
          },
        ],
      },
      {
        title: '游戏数据',
        fields: [
          { path: 'game_data', label: '读取游戏状态（ViceHook，实验）', desc: '安装 ViceHook 后读取游戏内的通缉星级等状态，让警情卡与字幕时机更准；未安装或游戏版本不支持时自动忽略。ViceHook 可在「关于」页安装与更新（只装核心组件，不含菜单）', control: 'toggle' },
        ],
      },
    ],
  },
  {
    id: 'font',
    label: '字体与同步',
    title: '字体与同步',
    desc: '每个区域的字体、字间距、字幕显示方式与同步偏移，以及歌词历史与音乐符号。',
    tips: [
      '字体候选来自本机系统字体与随包字体（HearClear-fonts）；配置里写着、但列表里没有的字体也会保留。',
      '字间距范围 −2 到 12 像素，同步偏移范围 −5000 到 5000 毫秒。',
      '输入框里的灰字是默认值：可留空的项（字体、颜色、字号、条数）留空即跟随默认；同步偏移留空按 0 算。',
    ],
  },
  {
    id: 'appearance',
    label: '配色与字号',
    title: '配色与字号',
    desc: '每个区域的「标题／标签」与「正文」颜色、不透明度和字号；留空跟随默认（灰色斜体是默认值）。',
    tips: [
      '「标题／标签」就是旧版的「段名」：频道前缀、说话人标签、卡片分组标题与图标；「正文」是字幕、数值与描述。',
      '点色块取色，也可以直接填六位十六进制色值（如 #FF8800）；清空 = 用默认色；灰色斜体数字是默认值（留空即跟随）。',
      '颜色的默认值、字号输入框的灰色占位数字都由 hearclear 库按当前外观算出（「动态状态卡」有另一套默认色）。',
      '字号以 1920×1080 画面为基准，范围 8–80 像素。',
      '「放不下时自动缩字」作用于对白、歌词、NPC，以及静态外观下的警频与警情卡；动态状态卡与动态警频按上游规则排版。',
    ],
  },
  {
    id: 'police',
    label: '警频与警情',
    title: '警频与警情',
    desc: '警频模式、警情与警频外观、播报条数与警情卡宽度。',
    tips: [
      '「动态状态卡」下警频固定最多 3 行，「警频显示条数」「多条时最多保留」「标签按角色着色」与「警情卡宽度」会灰显并保留旧值。',
      '警情卡宽度只作用于静态常驻文字卡（260–420 像素）。',
      '「语音播报＋警情卡」会同时显示警频播报与实时警情卡。',
    ],
    sections: [
      {
        title: '显示内容',
        fields: [
          {
            path: 'subtitle_styles.police_display',
            label: '警频模式',
            desc: '只播报＝仅显示警频文字；播报＋卡＝同时显示实时警情卡；只显示卡＝隐藏警频文字',
            control: 'segmented',
            options: [
              { value: 'radio-only', label: '只显示语音播报' },
              { value: 'radio-and-card', label: '语音播报＋警情卡' },
              { value: 'card-only', label: '只显示警情卡' },
            ],
          },
          {
            path: 'subtitle_styles.police_card_style',
            label: '警情与警频外观',
            desc: '常驻文字卡（静态）＝经典样式，警频条数与卡片宽度可调；动态状态卡＝新版样式，警频固定最多 3 行，显示条数与卡片宽度不可调',
            control: 'segmented',
            options: [
              { value: 'persistent', label: '常驻文字卡（静态）' },
              { value: 'upstream', label: '动态状态卡' },
            ],
          },
        ],
      },
      {
        title: '警频对话',
        fields: [
          {
            path: 'subtitle_styles.police_feed',
            label: '警频显示条数',
            desc: '单条＝只显示最新一条通报；多条＝多条从底部滑入并保留最近几条（见下方「多条时最多保留」）',
            control: 'segmented',
            options: [
              { value: 'latest', label: '单条（最新通报）' },
              { value: 'recent', label: '多条（从底部滑入）' },
            ],
            disabled: (s) => policeIsUpstream(s) || !policeShowsRadio(s),
            hint: (s) =>
              policeIsUpstream(s)
                ? '动态状态卡下警频按上游算法并发，固定最多 3 行，此项不可调（保留原值）'
                : !policeShowsRadio(s)
                  ? '警频模式为「只显示警情卡」时没有警频文字播报，此项不可调（保留原值）'
                  : '',
          },
          {
            path: 'subtitle_styles.police_recent_lines',
            label: '多条时最多保留',
            desc: '范围 1–10 条，留空跟随默认（6 条）；只作用于「多条」模式',
            control: 'number',
            nullable: true,
            min: 1,
            max: 10,
            unit: '条',
            placeholder: '6',
            disabled: (s) =>
              policeIsUpstream(s) || !policeShowsRadio(s) || policeFeedIsSingle(s),
            hint: (s) => {
              if (policeIsUpstream(s)) return '动态状态卡下警频固定最多 3 行，此项不可调（保留原值）'
              if (!policeShowsRadio(s)) return '警频模式为「只显示警情卡」时没有警频文字播报，此项不可调（保留原值）'
              if (policeFeedIsSingle(s)) return '警频显示条数为「单条」时此项不可调（保留原值）'
              return ''
            },
          },
          {
            path: 'subtitle_styles.police_role_colors',
            label: '说话人标签按角色着色',
            desc: '关闭（默认）＝所有说话人标签统一用设置里的「标题/标签」颜色；打开＝调度中心、空中支援、空中单位、地面警员、军方各用各的颜色（旧行仍为灰色）。只作用于静态警频',
            control: 'toggle',
            disabled: (s) => policeIsUpstream(s) || !policeShowsRadio(s),
            hint: (s) => {
              if (policeIsUpstream(s)) return '动态状态卡下警频配色由上游样式决定，此项不可调（保留原值）'
              if (!policeShowsRadio(s)) return '警频模式为「只显示警情卡」时没有警频文字播报，此项不可调（保留原值）'
              return ''
            },
          },
        ],
      },
      {
        title: '警情卡',
        fields: [
          {
            path: 'subtitle_styles.police_card_width',
            label: '警情卡宽度',
            desc: '范围 260–420 像素，留空跟随默认（360）；只作用于静态常驻文字卡',
            control: 'number',
            nullable: true,
            min: 260,
            max: 420,
            unit: 'px',
            placeholder: '360',
            disabled: (s) => policeIsUpstream(s) || !policeShowsCard(s),
            hint: (s) => {
              if (policeIsUpstream(s)) return '动态状态卡下宽度随内容自适应，此项不可调（保留原值）'
              if (!policeShowsCard(s)) return '警频模式为「只显示语音播报」时没有警情卡，此项不可调（保留原值）'
              return ''
            },
          },
        ],
      },
    ],
  },
  {
    id: 'preview',
    label: '位置预览',
    title: '位置预览',
    desc: '拖动各字幕区域调整位置与大小；真实 HUD 画面在 Windows 上渲染。',
    tips: [
      '拖动字幕移动。拖右边或下边改变宽高，右下角可一起调；空格切换选中的区域，方向键微调（按住 Shift 每次 10 像素）。',
      '几何由 hearclear 库的 HudPanel::place 算出，和游戏内摆放一致；改动写回各区域 position / size。打开布局文件时角上是缩放（50%–200%），对白 / 路人的右边是换行宽度（5% 一档）。',
      '真实 HUD 画面在 Windows 上复用 PreviewPainter 渲染成位图；本机只显示几何框，读数里的「可显示 N 行」同样需要 Windows 预览。',
    ],
  },
  {
    id: 'resources',
    label: '资源下载',
    title: '资源下载',
    desc: '四个频道的识别库与字幕语言包：勾选一行即可安装或更新这一行需要的内容。',
    tips: [
      '识别库状态按资源目录实际检查（version / revision 取自已安装的库）。',
      '字幕语言包只换字幕文字，需要对应识别库匹配（音频修订一致），否则会提示先更新识别库。',
      '警频播报更新时，如果上游有和当前警频库匹配的增量补丁会自动用补丁，否则下载完整库（无需手动选择）。',
    ],
  },
  {
    id: 'about',
    label: '关于',
    title: '关于',
    desc: '版本、功能说明、更新与反馈、许可与致谢。',
    tips: [
      '版本号来自主程序（Cargo.toml）；内置语音库版本来自 hearclear 库。',
      '界面字体使用随包的 Source Han Sans SC 与 Roboto Condensed（OFL 1.1）。',
    ],
  },
]

export function policeIsUpstream(s: Record<string, unknown>): boolean {
  return NONE('subtitle_styles.police_card_style')(s) === 'upstream'
}

/// 警频模式：默认「语音播报＋警情卡」。
function policeDisplay(s: Record<string, unknown>): string {
  return NONE('subtitle_styles.police_display')(s) || 'radio-and-card'
}

/// 有没有警频文字播报（「只显示警情卡」时没有）。
function policeShowsRadio(s: Record<string, unknown>): boolean {
  return policeDisplay(s) !== 'card-only'
}

/// 有没有警情卡（「只显示语音播报」时没有）。
function policeShowsCard(s: Record<string, unknown>): boolean {
  return policeDisplay(s) !== 'radio-only'
}

/// 警频显示条数是单条还是多条（默认多条）。
function policeFeedIsSingle(s: Record<string, unknown>): boolean {
  return NONE('subtitle_styles.police_feed')(s) === 'latest'
}

/// 字体与同步页的 5 行（Module::ALL 顺序）：模块名、blocks 键名、对应的频道键名。
export const FONT_ROWS: { label: string; block: string; channel?: string; channelLabel: string }[] = [
  { label: '电台与播客', block: 'dialogue', channel: 'radio', channelLabel: '电台与播客' },
  { label: '音乐歌词', block: 'lyrics', channel: 'music', channelLabel: '音乐歌词' },
  { label: 'NPC 对白', block: 'npc', channel: 'npc', channelLabel: 'NPC 对白' },
  { label: '警频播报', block: 'policeRadio', channel: 'police', channelLabel: '警频播报' },
  { label: '警情卡', block: 'policeStatus', channelLabel: '' },
]

export const globalDisplayLabel = (s: Record<string, unknown>): string => {
  const value = NONE('display')(s)
  const options = displayOptionsFor(displayLanguage(s))
  return options.find((opt) => opt.value === value)?.label ?? options[0].label
}

export const channelDisplayField = (channel: string, s: Record<string, unknown>): Field => {
  const options = displayOptionsFor(displayLanguage(s))
  return {
    path: `subtitle_styles.${channel}.display`,
    label: '字幕显示方式',
    control: 'select',
    options: [{ value: '', label: `跟随全局（${globalDisplayLabel(s)}）` }, ...options],
    nullable: true,
  }
}

/// 频道状态页的四行（顺序与 `Channel::ALL` 一致）。
export const CHANNEL_ROWS: { label: string; channel: string; index: number; hotkeyDefault: string; desc: string }[] = [
  { label: '电台与播客', channel: 'radio', index: 0, hotkeyDefault: 'Ctrl+Shift+1', desc: '电台主持、新闻、广告和播客对白' },
  { label: '音乐歌词', channel: 'music', index: 1, hotkeyDefault: 'Ctrl+Shift+2', desc: '车载音乐与剧情歌曲的同步歌词' },
  { label: 'NPC 对白', channel: 'npc', index: 2, hotkeyDefault: 'Ctrl+Shift+3', desc: '路人、剧情人物和电话对白' },
  { label: '警频播报', channel: 'police', index: 3, hotkeyDefault: 'Ctrl+Shift+4', desc: '警用频道通话与说话人标签' },
]

export const APPEARANCE_ROWS: { label: string; block: string; role: string; group: 'subtitle' | 'police' }[] = [
  { label: '电台与播客', block: 'dialogue', role: '频道前缀与对白', group: 'subtitle' },
  { label: '音乐歌词', block: 'lyrics', role: '歌词与歌名信息', group: 'subtitle' },
  { label: 'NPC 对白', block: 'npc', role: '说话人标签与对白', group: 'subtitle' },
  { label: '警频播报', block: 'policeRadio', role: '说话人标签与播报', group: 'police' },
  { label: '警情卡', block: 'policeStatus', role: '卡片分组标题与正文', group: 'police' },
]

export { NONE }
