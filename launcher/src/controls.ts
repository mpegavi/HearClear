// 设置项元数据：每个字段的路径（hearclear.json 里的位置）、标题、说明与控件形态。
// 界面只按这份描述生成行；校验与落盘在 Rust 侧（hearclear 库的 Settings）。
import { SUBTITLE_LANGUAGES, languageNote, uiLanguageFromSettings } from './languages'
import { setPath } from './paths'

export type RecognitionMode = 'auto' | 'game_data' | 'voiceprint'

/// 把「游戏内获取开关 + 是否回退声纹」两个配置合并成界面上的三选一。
export function recognitionModeChoice(s: Record<string, unknown>): RecognitionMode {
  if (s.game_data !== true) return 'voiceprint'
  return s.fingerprint_fallback === false ? 'game_data' : 'auto'
}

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
    desc: '字幕默认显示与语言、资源目录与全局快捷键。',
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
        title: '资源目录',
        fields: [
          { path: 'resource_dir', label: '资源目录', desc: '字幕库与识别索引所在目录，默认是程序目录下的 GameSub；可填相对路径或绝对路径', control: 'text', wide: true, placeholder: 'GameSub', badge: '需重启游戏', browse: 'directory' },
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
    desc: '四个频道的默认开关与切换快捷键，以及字幕行为、NPC 对白与游戏内获取选项。',
    tips: [
      '「默认」开关是进入游戏时的初始显示状态，游戏里用快捷键单独切换。',
      '频道快捷键不要和全局快捷键重复；重复时游戏里只有其中一个生效。',
      '字幕只对已安装对应识别库的频道生效，识别库可以在「资源下载」页安装与更新。',
      '「识别方式」三选一：自动＝游戏内获取优先、不可用时回退声纹识别；只用游戏内获取＝不跑声纹识别、更省 CPU（需要 ViceHook，探针失效时该频道没字幕）；只用声纹识别＝不读取游戏数据。',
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
            path: 'npc_nearby_lines',
            label: '附近其他对话组数',
            desc: '装好 ViceHook 并打开「从游戏里直接读取」后，在主对话上方分组显示附近其他对话（按离玩家由近到远，最多 3 组，不含当前对话组）；正在说的句子点亮，刚说完的句子按朗读时间停留后压暗。每组显示几句由 NPC 区域高度决定：放不下时优先当前对话组，再按由近到远显示；关闭＝0 组',
            control: 'segmented',
            options: [
              { value: '0', label: '关闭' },
              { value: '1', label: '1 组' },
              { value: '2', label: '2 组' },
              { value: '3', label: '3 组' },
            ],
            disabled: (s) => s.game_data !== true,
          },
        ],
      },
      {
        title: '识别方式',
        fields: [
          {
            path: 'recognition_mode',
            label: '怎么识别',
            desc: '决定 HearClear 怎么知道游戏现在在放什么：从游戏里直接读出来（需要 ViceHook 组件），还是靠声纹识别库比对声音。',
            control: 'segmented',
            options: [
              { value: 'auto', label: '自动（优先游戏内获取）' },
              { value: 'game_data', label: '只用游戏内获取' },
              { value: 'voiceprint', label: '只用声纹识别' },
            ],
            synthetic: {
              read: (s) => recognitionModeChoice(s),
              write: (s, value) => {
                if (value === 'voiceprint') {
                  setPath(s, 'game_data', false)
                } else if (value === 'game_data') {
                  setPath(s, 'game_data', true)
                  setPath(s, 'fingerprint_fallback', false)
                } else {
                  setPath(s, 'game_data', true)
                  setPath(s, 'fingerprint_fallback', true)
                }
              },
            },
            hint: (s) => {
              switch (recognitionModeChoice(s)) {
                case 'voiceprint':
                  return '只用声纹识别：不读取游戏数据（不需要 ViceHook），靠声纹识别库比对声音；识别库必须装「完整」（含声纹识别库）。'
                case 'game_data':
                  return '只用游戏内获取：不运行声纹识别，CPU 更低；需要 ViceHook 组件，识别库装「省空间」就够；探针失效时该频道没有字幕。'
                default:
                  return '自动：游戏内获取可用时优先用它（更准、更省），不可用时回退声纹识别；装了游戏内获取组件时装「省空间」就够，否则要装「完整」。'
              }
            },
          },
        ],
      },
    ],
  },
  {
    id: 'font',
    label: '字体与字幕',
    title: '字体与字幕',
    desc: '每个区域的字体、字间距、字幕显示方式，以及歌词历史与音乐符号。',
    tips: [
      '字体候选来自本机系统字体与随包字体（HearClear-fonts）；配置里写着、但列表里没有的字体也会保留。',
      '字间距范围 −2 到 12 像素。',
      '输入框里的灰字是默认值：可留空的项（字体、颜色、字号、条数）留空即跟随默认。',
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
            path: 'subtitle_styles.police_trigger',
            label: '警频显示范围',
            desc: '自动＝有星/追捕时全部显示，无星时只显示确认听得到的（所乘车辆警用电台或附近警车/警员的接收器）；只在追捕期间＝无星时一律不显示；总是显示＝全部显示',
            control: 'segmented',
            options: [
              { value: 'auto', label: '自动（听到才显示）' },
              { value: 'wanted-only', label: '只在追捕期间' },
              { value: 'always', label: '总是显示' },
            ],
          },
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
    desc: '四个频道各有一份识别库（台词 + 声纹数据）和当前语言的字幕；勾选一行＝这一行需要的都装上。',
    tips: [
      '识别库状态按资源目录实际检查（version / revision 取自已安装的库）。',
      '字幕语言包只换字幕文字，需要对应识别库匹配（音频修订一致），否则会提示先更新识别库。',
      '警频播报更新时，如果上游有和当前警频库匹配的增量补丁会自动用补丁，否则下载完整库（无需手动选择）。',
      '「怎么装」决定下载什么：省空间＝只装台词与对照（配合游戏内获取；没有声纹索引，不能回退声纹识别）；完整＝连声纹库与音频模板一起装。完整版包含省空间版的全部内容，装过完整的频道选省空间不用重装；只有省空间版要换成完整版时才会标「需重装」。点下载先弹确认框核对清单和体积。',
      '装哪一档由「频道状态 → 识别方式」决定：只用声纹识别必须装完整，只用游戏内获取装省空间就够，自动模式看游戏内获取组件能不能用。装的方式和当前识别方式对不上的频道会标「不可用」。',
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

/// 字体与字幕页的 5 行（Module::ALL 顺序）：模块名、blocks 键名、对应的频道键名。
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
