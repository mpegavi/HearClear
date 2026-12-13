HearClear v2.3.13 警情卡二次改造实施方案 V2.0
——结构化情报组合、独立有效期、警频解耦与纯文字 HUD
2026-12-13 | 开发任务书 | 可直接交给 DeepSeek
================================================================

00  本次任务的定位
----------------------------------------------------------------
以用户最新提供的 HearClear-main (1).zip 为基线，而不是重新实施 V1.0 的全部任务。
基线：Cargo.toml version=2.3.13；ZIP commit=0ef305c29c0a325d8d2a8eca7ee97d16f617c923。
参考：此前 HearClear_警情卡完整改造方案.txt、Veyra-LocalizationPlus-main(1).zip，以及上游警情卡显示形态梳理。
本次重新读取了最新 Rust 源码及上游 QML 的相关实现。未重新扫描 SQLite 全库，未编译或运行游戏。以下“当前问题”是静态审查结论；“目标规则”是本次建议的产品设计，时间阈值需要实测校准。

本轮必须完成的结果：
1. 由结构化事实直接生成警情卡，不再以中文字符串拆分、拼接作为主要语义算法。
2. 同一警情保留有效线索；方向、动作、位置、载具组件及支援状态独立过期，过期后正确表达最后已知、疑似或隐藏。
3. 整卡更新时间、各事实确认时间、内容变化时间互不混淆。
4. 新确认警频驱动情报；历史字幕、显示偏移、字幕配置不影响事实及有效期。维持现有警频功能不变。
5. 纯文字、无图标、无星形、无 Chip、无粗边框；使用统一字体、语义配色、紧凑布局、片段级局部高亮。
6. 保持当前卡宽、缩放及最高 420 设计像素的约束，全部情报直接排版显示；超高时按优先级显示到可用高度，不自动翻页，也不设手动详情键。

禁止扩大改造范围：不重写音频采集、指纹、波形复核、连续音频识别、SQLite 资源格式或已正确工作的语义规则；不引入大模型运行时，不新建平行状态机。保留现有 Rust 架构及兼容旧配置。

01  当前版本验收差异清单
----------------------------------------------------------------
以下位置以函数名为准，行号仅对应本次 ZIP。

ID | 优先级 | 当前实际实现及问题 | 目标
D01 | P0 | composer.rs sections(card) 输入为 CardField.value；scene_lines() 以时间先后决定“驾驶/最后已知” | 直接读结构化语义，禁止从位置与载具时间比较推断状态
D02 | P0 | police_status.rs location_role(): suspect_travel_direction/lane/route 均归 known；Fact::key() 依赖它；apply_fact() 还用 field_text() 判是否可入库，而 location 的 field_text() 必须有 place | 方向和路线独立事实键、结构化有效性检查，支持无 place 的方向
D03 | P0 | lifecycle.rs rule(mobility) 在 movementDetail/actionDetail 非空时对整条 mobility 使用20秒 hide | 仅对应动作组件隐藏，车型、颜色、方式保留
D04 | P0 | Intelligence::card() 将完整 Freshness 压为 CardField.stale；部分 composer 分支丢失 stale/muted | 状态保留到文字片段，并生成语义明确的历史前缀
D05 | P0 | Intelligence::card() 标题时间优先取 phase 或 search_heading 的 observed_at | 标题右侧取最后有效通报 self.updated（结束则结束时间）
D06 | P0 | composer.rs deployment_lines() 所有支援拼成一句取 min(age)；其他警方行动用相同 age 判断同通报 | 按单位、阶段、来源及时间分别显示；同报告关系不能用同秒代替
D07 | P0 | overlay.rs draw_card_dim() RGB 常量传给 InkStyle::bgra() 的 BGR fallback；rounded_fill 直接传 [18,18,20,A]；正文威胁没有独立颜色 | 统一 RGB token 到最终 BGRA，危险只强调对应威胁文字
D08 | P0 | KnownField::renewed() 直接比较 values（可能含 *UpdatedAt）；Card::same_facts() 比较 observed_at_us 但不比 stale/muted | 区分语义 revision、确认时间、显示状态和布局变化
D09 | P0 | Intelligence::card() direct_visual 时隐藏全部 CardFieldKind::Location，位置跨主体取 newest_sighting；composer 只选第一条载具、最新一条位置 | 按主体和位置角色选取，不能全局丢弃不同角色/人物信息
D10 | P0 | metadata.rs effect 规范化把 evidence_source 放入 values.source，KnownField.source 又用于音频资源标识；现有威胁格式化不足以表达来源 | 区分证据来源、地点来源、音频实例，保留历史/可能/确认语义
D11 | P0 | lifecycle.rs 配置覆盖首个匹配优先，通用 target 可能遮蔽 detail；checked_rule() 把 historical 设成 stale；部分规则按未经规范化的 role/stage 匹配 | 统一分类，明确阶段和优先级，配置严格校验
D12 | P0 | Status::end_pursuit() 结束音路径直接 default 后重放，并未写入 terminal 结束摘要；build_card() 仍有 last_activity 的“收到警频通报”回退 | 统一结束边界；无有效事实的警频不创建或刷新警情卡
D13 | P1 | CardSection.shows_time 按区域控制；CardText::draw() 时间使用 LEFT；measure_spans() 超宽返回 None 并退回单色 | 行级时间、右对齐、保留片段颜色的换行
D14 | P1 | CardSpan 仅 text/alert/muted；CardLine::revision() 对整行文字取哈希；overlay line_since 用行哈希 | 稳定片段 ID、语义内容 revision、局部动画
D15 | P1 | Subject 按块纵排，未归属每行加前缀；CardSectionKind 枚举把 Unassigned 放在 Deployments 后 | 人物块统一，明确两人且空间足够可双列，未归属只标一次，固定区域顺序
D16 | P1 | draw_card_dim() page=0，超高只显示“还有 N 条” | 全部事实直接排版，超高按优先级显示到可用高度，剩余条数只作计数提示，不做手动翻页
D17 | P1 | support_line_open() 恒 true；note_active_broadcasts() 仍维护 support_until；closed_support_fields() 实际不可达 | 清理废弃续时路径及误导性注释，不破坏警频
D18 | P1 | row_fade() 已改为3~120秒降至200/255，并非旧版70/255 | 保留可读性改进，按语义状态上色，不再对有效身份按年龄衰减
D19 | P1 | common_facts() 贪心先部分配对，逐候选折叠；merge_common_fact() 仅允许型号冲突 | 独立验证歧义、多候选排列不变性及限定词，不把算法扩大为不安全合并

已经完成、禁止重复重做：
- 新增 scope.rs 与语义配方资源，保留现有 reviewed/player 规范化、parity 测试。
- Intelligence 已有 Incident 生命周期、取消单纯超时清空；build_card() 已 hold=true。不要再写一个并行 Incident 管理器。
- 历史警频不再整队列参与支援续时；当前实现已按 ActiveSpeech 实例及硬上限计算，且续时已不影响实际支援可见性。
- KnownField 已有 first_seen_at、last_reported_at、last_changed_at、revision；载具、衣着已有部分 *UpdatedAt。应复用并修正，不要复制字段。
- 纯文字、无星形及粗描边、取消自动分页、动态高度、320宽/420高已初步实现。
- search_heading() 当前在 hold=true 下没有旧版固定90秒删除组合标题的问题；现有“此前失去目视”逻辑仍需纳入统一时效表达，但不要错误地重复删除旧版不存在的90秒分支。

02  目标架构及数据契约
----------------------------------------------------------------
沿用现有识别及状态归并入口：

已确认音频实例 -> Catalog::resolve / metadata / scope
              -> Report / Fact
              -> Status::apply（乱序重放）
              -> Intelligence / FieldKey / KnownField
              -> 结构化事实视图 FactView（含组件、限定词、来源及时间）
              -> lifecycle（只读投影）
              -> composer（自然语言、选择、分组）
              -> DisplayModel / Card / CardSpan
              -> overlay（测量、换行、时间、颜色、动效）

另一条独立路径：同一音频实例 -> police_feed / 警频字幕。禁止将字幕显示文本作为警情语义输入。

2.1 目标模块
src/police_status.rs：保留公共 Status、Card、CardFieldKind、事实归并与重放；移除以 field_text 作为事实存在判定的依赖；对外 Card 可兼容保留旧字段供日志、测试和其他调用方使用。
src/police_status/metadata.rs：继续规范化上游限定词；尽量保留原始 values，不把展示用“可能：”永久写入事实内容；兼容现有经过审核的兜底逻辑。
src/police_status/lifecycle.rs：复用现有模块，统一分类、阈值和显示动作。
src/police_status/composer.rs：重写输入，按 FactView 组合；禁止从 CardField.value 反向解析原字段。
src/police_status/display_model.rs（建议新增）：表示纯显示用的稳定 ID、片段、行、人物分组、状态语义、时间列。具体拆文件方式可调整，不允许形成第二套事实真相。
src/police_status/support.rs：复用现有单位规范化、支援阶段、动作规则。
src/plugin/overlay.rs：只消费 DisplayModel，不推断语义、不计算事实有效期。
src/hud_layout.rs：沿用锚点、缩放、视口与420px限制，补充双列与超高裁剪顺序。
src/settings.rs / settings_layout.rs（按实际存在的模块定位）：新增独立 PolicePalette、有效期配置兼容。

2.2 FactView 最小数据（建议 Rust 接口，名称可适配现有代码）

struct FactView<'a> {
    key: &'a FieldKey,
    field: &'a KnownField,
    subject_id: Option<&'a str>,
    component: Option<&'a str>,
    time_scope: TimeScope,
    evidence_certainty: EvidenceCertainty,
    evidence_source: EvidenceSource,
    action_phase: Option<&'a str>,
    observer_scope: Option<&'a str>,
    subject_scope: Option<&'a str>,
    occurrence: Option<OccurrenceId>,
    time: FactTimes,
    lifecycle: LifecycleView,
}

TimeScope / EvidenceCertainty 等可用轻量枚举或经过规范化的字符串。未知枚举必须保守回退，不必强行新增上游字段。
CardFieldKind 仍然使用现有13种类型。上游13个 target 中 clear 是控制操作，location 在显示层拆为 Location 与 PoliceLocation。

2.3 上游字段映射（原始键名以真实元数据和现有 metadata.rs 为准）
上游 target | 现有 CardFieldKind | 结构化选择依据
wantedPhase | Phase | state、level/stars（内部保留，不默认渲染）
visual | Visual | state、targetKind、observerId/observerScope、subjectId、来源及确认度
search | Search | state、actionPhase、主体及范围
mobility | Mobility | mode、model/modelKey、vehicleClass/vehicleClassKey、colorLabel/colorKey、modifier、era、movementDetail/actionDetail（存在时）、description
location | Location / PoliceLocation | role、place/placeKey/placeLabelEn、direction/heading、source、主体、时间范围
appearance | Appearance | attributes 拆分后 attribute、name、identityConfirmed/identityCandidate、description、height、build、demographics、marking 等实际键
clothing | Clothing | parts 拆分后 part、type/typeKey、colorLabel/colorKey、description、pattern（存在时）、replacement
suspects | Suspects | state、人数/身份/分头行动相关有效键、主体范围
threat | Threat | certainty、label、description、weapon/weaponClass（存在时）、subjectId、evidenceCertainty、source
deployment | Support | unit、stage、action、instanceScope、label、direction（存在时）
tracker | Tracker | state、trackerId、trackedObject、subjectId 及已验证信号/位置关系
majorEvent | Event | kind、label、description 及来源
clear | 非显示字段 | all、scope、subjectId、removedItem/removedItemKey、reference

raw.qualifiers.time_scope -> timeScope；certainty -> evidenceCertainty；evidence_source 当前转成 values.source；action_phase -> actionPhase；observer_id/scope -> observerId/observerScope；subject_scope -> subjectScope。values.source 与 KnownField.source 不可混用：后者现有部署路径主要存 asset ID。
如 raw values.source 与 qualifiers.evidence_source 同时存在且语义不同，保留两者并明确各自用途，不静默覆盖。字段列表为映射与兼容要求，不宣称每个可选键都已在所有资源版本出现。

03  事实归并、键与时间改造（P0）
----------------------------------------------------------------
3.1 在现有 KnownField 上扩展组件元信息
保留原 values、observed_at、source、first_seen_at、last_reported_at、last_changed_at、revision。
建议新增 component_meta: BTreeMap<ComponentKey, ComponentMeta>；不要将显示期限写回 SQLite。
每个组件保存：首次获得时间、最近有效通报时间、最近内容变化时间、原始观察时间（可选）、来源/确定程度/时间范围、音频实例标识、内容 revision。
组件粒度：
- mobility：移动方式、车型/型号（及 key）、颜色（及 label）、修饰/年代、瞬时动作。
- location：地点、方向/朝向、路线等；方向独立事实键为主，混合 effect 需规范化拆分。
- clothing：同一 part 内的类型、颜色、款式，保留现有组件时间语义。
- appearance：按已拆分 attribute 管理，必要时对 description 等真实复合字段保留组件；未知描述整段处理，不能凭中文猜拆。
- deployment：单位及阶段状态、已明确绑定的行动/地点。

OccurrenceId 应至少包含音频流 epoch、稳定识别实例 ID（若已有）或 audio_id+规范化 onset。不要用字幕显示开始时间，也不要用当前渲染时钟。主匹配/并行匹配/别名路径对同一发生实例只入账一次；不同 onset 的同一 asset 是不同实例。沿用当前 0.65 秒去重策略，先做测试确认对重叠播报的影响，不随意缩小或扩大阈值。

3.2 三类时钟必须分离
- last_reported_at：最近一条被接受的有效播报起点，使用同一音频时钟。重复识别同一次音频不更新。独立新播报再次确认相同事实可更新。
- last_changed_at / revision：语义内容真正变化才更新；排除 *UpdatedAt、音频 ID、报告时间、来源文件标识等非语义内部字段；来源/确认程度/timeScope 发生实质变化属于语义变化。
- observed_at：沿用现有事实有效时间，明确它常是播报推定时间而非游戏真实目击发生时刻。历史叙述且实际观察时间未知时，不把播报时间冒充真实目击时间。可以增加 observed_event_at: Option；不得编造。
- 有效期锚点：当前状态/同一事实被明确重新确认时，使用该组件最近有效确认时间；历史叙述从一开始就是历史，仅刷新通报时间，不升级为 current。重复 majorEvent 等原本不续期的瞬时事件应保持既有安全规则。
- 整卡 header_age = age(now, Intelligence.updated)，前提 updated 只在被接受的有效事实/真实清除/结束后改变。标题内部的状态新鲜度仍取相关状态自身时钟。

3.3 位置键细化（必须同时修复写入、清除、历史重放和共识，不是只改显示）
现有 location_role() 负责语义分组。建议在兼容基础上明确：
incident：incident、incident_site、possible_incident_site 等已知案发角色。
known：observed、reported、caller_reported、nearby 等有效位置。
historical：last_seen、last_sighting、historical 的有效位置；可保留独立历史槽，不能覆盖更新的当前位置。
possible：疑似目击/疑似位置，不能替代同主体更强证据。
travel_direction：suspect_travel_direction 以及 effect 中明确的 direction/heading 组件。
travel_route：route、lane（保留各自角色，车道不等于方向）。
destination：suspect_destination/destination/intended_destination。
search_area / roadblock / road_closure / deployment：沿用现有警方位置分组，保留实际 raw role 与可用单位标识。

不改变未知 role 的安全白名单策略。明确主体不同的事实必须具有不同键。警方位置不能归入嫌犯位置。若原 effect 同时含 place 与 direction，拆成对应位置和方向两个投影，并共享 occurrence；仅含方向且角色有效时允许保存。方向不要求 place，不使用地点字段作为唯一入库条件。

3.4 将结构化有效性验证与 field_text() 分离
当前 apply_fact() 和 merge_common_fact() 均依赖 field_text() 非空，这会导致显示不能表达的有效结构化事实直接丢失。
新增 has_renderable_semantic_payload / validate_fact_payload（按 target 检查真实内容和限定词）。方向允许只含方向；mobility 允许已有的 mode/车型/颜色等有效内容；location 地点类仍需真实地点。未知事实保守拒绝或使用已验证安全回退，不能无条件接受任何非空 map。
field_text() 只保留兼容旧日志和未知显示回退，不负责决定事实准确性。

3.5 组件合并、替换及清除
- 新报告只更新它实际支持的组件，不更新旧组件确认时间，不将新限定词套到所有继承组件。
- 明确 operation=replace / newVehicle / 弃车 / 已确认不同车辆时清除旧载具相关组件；不能用不同主体的车辆覆盖。
- 颜色变化不一定意味着换车：保留当前已验证替换规则，增加只补颜色、明确换车、颜色冲突、旧车型仍否等测试；不能因猜测自动继承或删除旧车型。无可靠同车关系则不组合。
- 历史载具首次获得可以保留为历史；已有当前载具时不能覆盖它。可采用独立 historical 槽或保守忽略（记录差异）；不能因播报更晚显示正在驾驶。
- 位置新通报不自动延长之前的方向；若明确变更移动方式或载具且旧方向只属于旧移动对象，立即撤销对应方向显示。
- 衣着按 subject+part 更新；换装/摘除用已有 clear/replacement 机制；完整衣着与分件冲突按上游已验证规则处理。
- clear 按现有 scope/subject/part/item/observer 语义执行；细分键后必须保持全局 location clear 能覆盖所有细分角色，局部 direction clear 不误删地点。局部清除不能结束整轮警情。
- 组件被清除后删除其时间和对应显示片段；旧报告重放不得使它重新出现。

3.6 警情周期及结束边界
复用 Incident::{Idle,Active,Ended}。无新播报不改变周期。读取星级失败或归零不能作为唯一清理依据；保留可靠结束音及明确全局撤回规则。
Status::end_pursuit(stamp)：当前实现清空 checkpoint/facts 后重放，没有写结束摘要。改为在 stamp 创建 Ended 快照及 terminal=追捕已结束，设置 pursuit_boundary/checkpoint_at，随后重放 onset>stamp 的可接受报告；不得把在边界之前的延迟报告放回新周期。
Intelligence::apply() 的 terminal 与 clear 规则继续使用现有经验证的全局/局部区别；新增未来、历史、可能的终止语句不得错误结束的测试。
保留现有 snapshot rollback 防止无有效事实清空结束摘要。建议明确“新一轮开始”资格：新报案、有效追捕/目视或能独立证明新事件的有效事实；孤立的迟到撤离/旧事件通报不应自动成为新一轮。如果现有资源无法可靠判断跨轮关联，保守保留结束摘要，不仅以时间差猜测新警情；具体可接受类型需结合上游事件及测试确定。
删除 last_activity 用于无事实“收到警频通报”的卡片回退。Idle 收到只有字幕的音频仍无卡；Active 无有效事实保持原卡；Ended 无有效事实保留结束摘要。若只有瞬时事实自然隐藏，Active 可显示“上次通报：警情动态”及有效通报时间，不由无关字幕创建。
保留90秒、128条的重放窗口和 checkpoint；不等于情报寿命。重放和压缩必须对相同报告序列产生相同语义/组件时间，不得每次重放生成新 revision 或重新播放旧动画。

04  生命周期模块：统一的有效期及过期表现（P0）
----------------------------------------------------------------
4.1 状态定义
Fresh：刚收到且有当前语义的有效信息（不等于持续高亮）。
Known：最近已掌握；正常显示。
Stale：仅为最后通报/最后已知，保留来源及历史限定。
Historical：归档意义，按规则可保留主卡，必要时以弱化样式显示。
Hidden：从默认卡隐藏，底层不删除；同轮有效新报告可以恢复。
Invalidated：明确替换/清除/失效，由归并层删除，不能与 Hidden 混同。

Freshness 与 certainty、timeScope 是三个维度。历史事实第一次接收也不能标记为实时；疑似事实即使 Fresh 也不变成已确认；时间过去不会自动推出警力已到场、已撤回、嫌犯已脱下衣物或警方失去目视。

LifecycleView 建议包括 state、age、display_action（Keep/LastKnown/LastReported/HideFromMain/Archive）、next_transition_at。生命周期只读，不删除 Intelligence 中的事实。Rule::NEVER 不应永远为 Fresh：稳定身份允许刚获得时短暂 Fresh（例如5秒）后一直 Known。

4.2 默认有效期表（秒）
记法 F=新鲜期，S=转陈旧时间，H=主卡隐藏时间；“-”表示无该时间限制。>= 阈值生效；所有规则只针对本轮警情。表中角色/阶段为规范化类别，实际源枚举需映射，不能照表直接假设 raw key 全部存在。

类别/规范化分支                     F       S       H       到 S 或 H 的表达
wantedPhase.reported/responding     30      60      -       上次通报：接到报案/正在响应
wantedPhase.pursuit                30      60      -       上次通报：正在追捕
wantedPhase.visual_lost            30      60      -       上次通报：失去目视
wantedPhase.heat                   60      120     -       上次通报：区域警戒
visual.visual                      15      30      -       上次通报：发现目标/目视追捕
visual.regained                     5      30      -       5秒后可简写为目视记录；30秒后上次通报
visual.lost                        30      60      -       上次通报：失去目视
visual.reported/suspected          15      30      -       保留目击/疑似来源，最后通报
search.active                      30      90      -       上次通报：区域搜寻
search.ordered                     30      60      -       最后搜寻命令（非正在搜寻）
search.requested                   15      30      30      隐藏未完成请求
search.standdown                    5      10      30      搜寻停止的历史行动，不自行结束全警情
mobility.车辆/徒步/其他移动方式      30      60      -       最后已知载具/移动方式
mobility.型号/颜色/修饰/年代         30      60      -       对应组件保留，必要时表达最后已知
mobility.瞬时动作                   10      20      20      仅隐藏动作片段
location.direction/heading           8      15      20      15秒后可标最后通报方向，20秒隐藏
location.route/lane                 15      30      -       最后通报路线（次要，超高可折叠）
location.observed/reported           15      30      -       最后已知/通报位置
location.possible                   15      45      -       历史疑似线索，不能改为确定位置
location.suspect_destination        15      45      45      隐藏旧推测，不得变成到达事实
location.incident / last_seen         5      -       -       保留案发地点/最后已知位置及来源
location.police_search_area         30      90      -       最后通报搜寻区域
location.roadblock/road_closure      60      120     -       最后通报道路管制地点
location.police_destination          20      45      -       最后行动通报，保留命令/执行区别
appearance.身份/基础外貌              5      -       -       本轮持续保留（非跨轮永久）
clothing.各部位                      60      120     -       对过期部位加“最后已知衣着”语义
suspects.人数/身份                    5      -       -       本轮持续保留
suspects.split                      30      60      -       最后通报：分头行动
threat.possible/suspected           30      90      -       最后通报：疑似持械
threat.confirmed                    60      120     -       最后已知威胁；仍保留证据来源
threat.明确正在发生的动作            15      30      -       曾发生/最后通报；不等于威胁解除
 deployment.requested/plan          15      30      30      旧请求隐藏（不隐藏现有已到场单位）
 deployment.ordered/authorized      20      45      -       最后命令/批准通报
 deployment.dispatched/en_route     30      60      -       最后通报：在途
 deployment.arriving/deploying       30      60      -       最后通报：即将到场/部署中
 deployment.on_scene/arrived        60      120     -       最后通报：已到场
 deployment.deployed/set            60      120     -       最后通报：已部署/已设置
 deployment.withdrawing/returning   15      30      -       最后通报：撤离中/返航中
 deployment.withdrawn/明确已撤回      5      10      10      移出活动区，详情可查
 deployment.unavailable             15      30      30      隐藏旧不可用通报
 tracker.active                     60      120     -       最后追踪状态
 tracker.新信号/定位/lost             15      30      -       最后信号/定位通报；无位置不造位置
 majorEvent                          6.5    20      30      顶部提醒6.5秒，短期历史到30秒后收起

说明：majorEvent 的独立 police_alert 提醒与主卡历史记录可采用不同显示窗口，不重复弹出；原本不进入状态的支援 reported 类不要因为本表新增显示。stage_word()、support canonical_fact() 及真实枚举是映射依据。对于未审查的新增类型，保守保留为“通报：...”或维持原拒绝规则，不冒充 current。

4.3 规则配置实现
沿用已有 police_lifecycle.json 的 rules 数组、fresh/stale/hide 键，兼容旧配置。扩展可选 component、role、state、stage、historical、on_stale/on_hide（如需要）。示例是目标扩展格式，需实现解析后方可使用：
{
  "rules": [
    {"target":"mobility", "fresh":30, "stale":60, "hide":null},
    {"target":"mobility", "component":"movementDetail", "fresh":10, "stale":20, "hide":20},
    {"target":"location", "detail":"travel_direction", "fresh":8, "stale":15, "hide":20},
    {"target":"deployment", "stage":"en_route", "fresh":30, "stale":60, "hide":null},
    {"target":"deployment", "stage":"on_scene", "fresh":60, "stale":120, "hide":null},
    {"target":"appearance", "fresh":5, "stale":null, "hide":null}
  ]
}
优先级：显式且更细的 selector（component/role/state/stage/detail） > target+detail > target > 内置规则；同等特异性重复配置明确告警及固定取值规则，不依赖随意数组顺序。未知 selector、非法枚举、负数、NaN/Infinity、倒序阈值记录告警并跳过。historical 独立解析，不能默认设为 stale；要求存在的阈值按 fresh<=stale<=historical<=hide（允许省略中间阶段）。空缺不是0。支持不设置 hide 的持续线索。配置只在加载/修改时解析，避免每帧锁或读磁盘；使用不可变规则快照。提供内置默认表测试及示例配置。

05  警频对警情卡的影响（P0，维持已修复部分）
----------------------------------------------------------------
上游 QML 的关键机制：factExpireSec=45（亮度阈值），statusIdleTimeoutSec=30（卡片退场），deploymentDurationSec=20，deploymentCaptionTailSec=5；updateDeploymentHolds() 关联字幕与支援显示；syncCaptionClock() 做同音频时间同步；statusRestingOpacity 根据字幕/支援通知可见性改变卡片亮度。
HearClear 现有 police_feed 历史常驻模式与上游短时字幕不同。v2.3.13 已用 ActiveSpeech + 固定 onset/ends_at + 硬上限避免旧字幕无限续期，并使 support_line_open 恒 true。因此本轮不再把“无限续期仍然发生”当作新版本问题。

5.1 事件矩阵
输入事件 | 事实行为 | 整卡更新时间 | 视觉行为
新确认音频，产生新事实 | 增量归并 | 更新 | 仅变化片段高亮
独立新播报再次确认同事实 | 更新该组件确认时间 | 更新 | 不重放内容高亮；过期恢复正常可读
同一次音频重复识别 | 不变 | 不变 | 不变
临时候选/未确认字幕 | 不入事实 | 不变 | 保持警频现有显示规则
已确认但最终无有效事实 | 不变 | 不变 | 只影响警频
历史警频保留/翻页/重新出现 | 不变 | 不变 | 只影响警频
字幕延迟/提前/显示时长/行数变化 | 不变 | 不变 | 可触发布局避让
关闭警频字幕 | 不变 | 不变 | 警情卡继续更新
关闭警情卡 | 事实处理可保持 | 正常记录 | 仅隐藏警情卡，不改变警频
明确结束音/有效全局撤回 | 按边界清除 | 结束时间 | 结束摘要
本轮新有效事实到来 | 归并 | 更新 | 不因旧字幕还在而延迟

5.2 修改动作
- src/plugin/mod.rs 现有 active broadcast/partner 收集不再用于延长事实寿命；若无其他消费者，连同 radio.rs::note_active_police、Status::note_active_broadcasts、support_until、support_hold_key、support_line_open、closed_support_fields 死路径一起清理。先 rg 调用并补测试，再删，不能破坏其他字幕或音频代码。
- 若保留 ActiveSpeech，仅用于诊断/有界视觉提示；不参与事实确认时间、lifecycle 及主卡可见性。不得恢复 now+5 的不断续期。
- 保留 PoliceRuntime 已确认事件入口及原有音频发生实例识别；同一识别结果两路投影。caption_only 标记不等于一定无有效事实，以审核后的最终 facts 为准。
- 不采用上游“警情卡抑制重复字幕”的反向逻辑，不删完整警频历史；不采用有字幕亮度100%/无字幕88%的视觉联动。
- 布局：继续使用独立警频和警情模块、独立开关和用户锚点。默认位置发生重叠时先按模块安全边界安排空间；主卡固定锚点优先，使用必要的字幕空间避让，不频繁移动用户卡片。用户手动布局尊重其设置；必要时提示重叠，不静默重置位置。
- 保留旧配置 police_idle_seconds 的反序列化兼容性；它不再控制事实清除或自动分页，界面隐藏/标注已停用，不能误导用户。

06  结构化中文组合器（P0）
----------------------------------------------------------------
6.1 规则总纲
输入 FactView/组件，输出有来源和时间的文字片段。组合不回写事实、不产生额外事实、不依赖中文关键词推断确认程度/状态。只在源数据明确支持时组合主体、行动和地点；同一秒不等于同一事件。所有时间及颜色由片段语义决定。
固定显示顺序：标题 -> 短期重大事件 -> 现场（位置/载具/方向） -> 威胁 -> 人物（含未归属） -> 警方行动 -> 追踪。威胁若明确属于某人，保留在该人物块或在全局威胁区注明主体，不重复。空区域不占空间。原 composer 中 Phase/Visual/Search 余留条目仅在包含标题未表达的真实补充信息时保留。

6.2 标题
复用现有已验证的 action_label/search_heading/traits_known、全局与单观察者归约。新标题选择只整合兼容状态：目视+追捕 -> 目视追捕；全局 lost+search.active -> 失去目视 · 正在搜寻；search.ordered -> 已下令搜寻，不等于执行；heat+已掌握特征 -> 区域警戒 · 特征已知。保留报案、响应、疑似发现、监控发现、目击者报告等来源区别。不得因单个单位失去目视覆盖其他有效目视。
标题陈旧依据每个组成状态自身的生命周期。例：loss 已旧而 search 仍新 -> 正在搜寻 · 此前失去目视；两者均旧 -> 上次通报：区域搜寻（或最后通报组合）；新衣着不刷新目视或搜寻状态。重新目视短期强调后可以显示普通目视记录，不推断新动作。标题时间统一取整卡最近有效通报，而不是标题组成事实中最新一个。
无状态但有持续有效线索时用“警情动态”。结束摘要由 terminal 产生。

6.3 现场：载具及移动
- 优先级：明确具体型号 > 类型 > mode 泛称 > 经验证 description 回退；同义词去重，不显示“车辆·红色·轿车”。
- 同一载具且语义兼容的颜色、修饰、年代、类型组成中文短语，例如“红色经典跑车”“深蓝色绝致刺刑官”。颜色名称用现有本地化标签或经验证映射，不输出英文 key（无中文映射允许原有安全回退）。
- mode=foot/on_foot -> 徒步移动；swimming -> 游泳；parachute -> 跳伞；motorcycle/bicycle/boat/aircraft/train 依现有语义表达。无明确驾驶关系时用中性名词，不给所有 mobility 加“驾驶”。
- timeScope=historical 从第一帧显示“最后已知载具：...”或“曾驾驶...”；Stale 或明确全局失去目视且无更新当前车辆证据时，当前车辆变“最后已知载具：...”；possible -> 疑似使用/疑似载具，不能只变灰。
- 组件存在不同时间或来源时，优先保守表达整体为“已知载具”，不能把单独更新的颜色视为车型已重新确认。若组件不属于同一对象，则分别显示或省略不可靠组合。
- 瞬时动作独立 span；20秒隐藏只删动作。载具替换立即删除旧对象的组件显示。
- 方向和载具仅同主体、同移动对象、来源/时间语义兼容时组合为“红色经典跑车 · 向北行驶”。否则单独显示“通报方向：向北”。方向独立过期；单独方向可以显示。

6.4 现场：位置
保留角色文字，避免无标签位置产生歧义。当前直接观测可简写“目视位置：某地”；reported 为“通报位置：某地”；historical/last_seen 为“最后已知位置：某地”或“最后目视：某地”（仅确知为目视时）；witness/cctv/tracker 分别标明“目击者报告”“监控曾发现”“最后定位”等。
案发地点、嫌犯位置、警方行动地点是不同信息；不能只选全局最新地点。每个主体按角色保留最新有效版本；仅在同角色、同主体且新证据足以取代旧证据时去重。可能地点不能覆盖确定地点；可将旧疑似线索放详情。
取消 direct_visual 一刀切隐藏全部 Location。若位置已由明确新状态否定或已失去关联则隐藏/历史化，否则可继续显示最后已知。时间列只给有时效意义的嫌犯位置/追踪/警方动态位置，静态案发地默认不显示时间。
地点与载具默认两行；只有同 occurrence 且原始关系明确支持，才允许形成一句“在某地驾驶某车”。不允许仅通过时间先后推断。

6.5 人物
以现有 subjectId 和绑定规则分组。不要改变底层单人绑定、several_people 的安全机制；suspect_c 等现有已验证排除规则继续有效。名称仅在身份确认时显示为姓名；疑似身份显示“可能为...”。单人且身份无歧义时可不显示“嫌犯A”；多人且主体明确显示人物标题。未归属集中一块“未归属特征”，不每行重复前缀，不把其随机归给某个人，也不因出现多个属性而推断多人或全体都具备该特征。
组合优先级：身份/姓名 -> 性别、年龄、身高、体型 -> 发型/外观 -> 特殊标记 -> 衣着。只有明确的结构化属性支持时才合成“高个子男性，棕色短发”。若只有原始描述，不再按“·”盲拆为属性；使用可信完整描述回退。身高英尺英寸转换为厘米（1ft=30.48cm、1in=2.54cm），只对无歧义格式转换，约数保留“约”，范围保留范围；例如5英尺11英寸约180cm。转换仅显示，不改事实值。
衣着按头部、上身、下身、连身装等现有 part 顺序。颜色+款式，例如“黑色棒球帽”“棕色开衫、蓝色牛仔裤”。部分衣着旧时，仅该件标“最后已知”或将旧衣着组合成单独行“最后已知衣着：棕色开衫”；不能写“已更换”或“曾穿”暗示已确认脱下。
双列仅当恰有两个明确主体且可读宽度满足测量，未归属放在两列下方。单列为默认回退，不强行塞两列，不截断文字。

6.6 威胁
分开 values.certainty（威胁本身描述）、evidenceCertainty（证据确定程度）、source（证据来源）、timeScope。示例：confirmed+officer 且确切支持 -> 确认持械；confirmed+witness -> 目击者报告持械；possible -> 疑似持械；unknown source -> 通报持械/原有可信威胁标签，不擅自加“警方确认”。过期后“最后通报：目击者报告持械”仍保留来源与可能性。历史危险不是解除危险。
标题不因为任意威胁字符串包含“重武器”而整体变色；威胁文本本身使用对应色。重大事件和确认威胁优先保留于默认视图。不可从旧危险事实推断当前正在使用武器。

6.7 警方行动、支援与追踪
按单位、实际 stage/action/instanceScope 管理，复用现有 support 规则。requested=请求、ordered=奉命、authorized=获批准、dispatched/en_route=已派遣/在途、arriving=即将到场、on_scene/arrived=已到场、deploying=部署中、deployed/set=已部署、returning/withdrawing=返航/撤离中、withdrawn=已撤回。实际枚举和同义映射以源码/数据为准，不能将阶段命令直接当成实际行动。
同一单位的额外支援请求不覆盖正在执行的单位。当前已有 plan/plan_bare 细分，保留并按短有效期处理。
同一阶段、主体范围、来源/确定度、生命周期状态和显示时间桶一致时，才允许不同单位合并：“空中支援、特警在途”。每个单位仍独立 span 和时钟。不同阶段或时间桶分别显示。不得取最新 age 作为所有单位年龄。时间列显示该组合共同的桶；若两个实际年龄不同但在同一桶，允许显示共同向下取整桶。
单位+地点：只在同一 occurrence 及明确单位绑定关系下组合，例如“6-2-9 奉命前往大鹅礁岛”。没有关系时分别显示警方目的地和调度状态。roadblock_site 仅表示地点，必须有部署阶段证据才可说“路障已设置”。
tracker：状态、信号、位置分开。收到信号但无定位事实时只写“收到追踪器通报”；不能自动生成具体地点。时间独立显示。

07  显示模型与时间格式（P0/P1）
----------------------------------------------------------------
建议 DisplayModel 结构（示意接口，不要求逐字照抄）：
struct DisplayCard { incident_id: IncidentId, title: DisplayLine, updated_age: Option<AgeBucket>, blocks: Vec<DisplayBlock> }
struct DisplayBlock { id: BlockId, kind: BlockKind, lines: Vec<DisplayLine>, people: Vec<PersonBlock> }
struct DisplayLine { id: LineId, spans: Vec<DisplaySpan>, time: Option<DisplayTime>, priority: Priority }
struct DisplaySpan { id: SpanId, text: String, semantic_tone: Tone, freshness: Freshness, certainty: EvidenceCertainty, revision: SemanticRevision, fact_refs: Vec<FactRef> }

稳定 ID 取 incident + FieldKey + component + 语义角色，不取文字 hash 或 age；组合标点用稳定的装饰 ID，无需独立高亮。多片段共用一个事实可加语义片段序号。身份名称变化不应改变同一人物的主体 ID。布局行 ID 可以因换行调整，片段 ID 不变。
同值重新确认可刷新时间及 freshness，不改变内容 revision；同一实例重复不刷新。时间桶变化只重绘时间，不重新测量全部内容。语义状态变化（Known→Stale）需要重算前缀、颜色与布局，但不作为新播报警情的闪烁。清除或新轮时清理旧 motion 缓存。
Card::same_facts() 若仍被外部使用，改为明确比较内容与语义状态；另设 time_changed、geometry_changed、incident_changed，不把 observed_at_us 单独作为内容变化；也不能遗漏 stale/muted/来源变化。避免全卡反复重置动画。

7.1 时间规则
标题右侧：最后一次被接受的有效情报通报时间，短文本“刚刚”“10秒前”。在设置或布局预览中注明这是整卡更新时间，不是标题状态时间。
正文独立时间：嫌犯位置/最后目视、支援动态、追踪信号、动态警方位置。载具、方向、人物基础属性、衣着、威胁默认不显示逐条时间；底层依然有时间及生命周期。必要时用“最后通报”“最后已知”表达。
未知实际目视发生时间时，右侧显示通报年龄，使用“目视通报：某地”等不误导表述；不可用通报时钟伪造真实观察时间。
统一使用现有 lifecycle::format_age() 的桶格式：0~<5秒 刚刚；5~<30秒 按5秒下取整；30~<60秒 按10秒；60~<300秒 按20秒（1分20秒前）；300秒以上按分钟；3600秒以上按小时。负数钳制或诊断，未知时间不显示。现有格式若与此一致直接复用。
右对齐；多行地点正文从左边自然换行，时间只在第一行显示（所有时间列右边缘一致）。不要因时间列变长导致整卡宽度抖动。

08  视觉规范（P1，但颜色通道错误 P0）
----------------------------------------------------------------
8.1 最终样式
纯文字情报简报，固定宽度、动态高度。没有图标、星形图案、Chip、徽章、外描边、呼吸、滚动跑马灯。默认仅标题下方一条1px细线，区域间使用留白。避免整卡不同颜色、每字段加标签及无意义英文。通缉星级继续内部使用，不默认绘制。
设计基准1920x1080，随游戏有效视口高度和用户已有 scale 缩放，不能重复缩放。默认宽320，允许260~420；最大高420并夹到真实可用视口。保留现有布局配置，不强制覆盖用户位置。
背景 #121214，默认不透明度62%（158/255）；圆角4px；水平内边距12px、垂直10px；标题与细线间隔5px，细线与正文6px；普通行间距4~5px，组间距9~10px，双列间距12px。位置与时间间最少8px。时间列默认64~76px（根据最长年龄测量），在本轮固定或按预计算上限，不因数字变化跳动。
默认字体：项目已有 SourceHanSansSC-Regular/Medium；英文字母数字可用已有 RobotoCondensed-Regular/Medium，保留现有字体回退/用户设置。不要新增字体文件或要求额外运行时。优先统一基线，字体族切换不造成行高异常。
主标题18px Medium；现场核心正文15px Regular；人物及警方行动14px Regular；人物名12px Medium；辅助标签12px Regular；时间11px Regular。长标题换行，不缩到不可读；标题时间优先留列，过窄时单独右对齐一行。字号随现有用户字号与缩放同比调整，需尊重高度上限。
双列条件：恰好两个明确主体、实际测量每列有效宽度足够（建议≥120设计px且最小可读字号），否则单列。双列各自独立换行，以较高列作为区块高度，不发生跨列覆盖。未归属和全局威胁使用全宽。

8.2 完整颜色 token（设计值统一为 sRGB HEX）
Token                      HEX       Alpha默认   使用场景
background                 #121214   158/255     独立卡背景
text_primary               #F1F2F4   255         正常核心情报、衣着
text_secondary             #B0B4BB   255         人物名、辅助标签
text_historical            #C0C5CC   255         最后已知情报，保持可读
text_uncertain             #BFC4CC   255         普通疑似情报（仍写疑似）
text_time                  #ADB4BE   255         右侧时间
status_visual              #FFFFFF   255         目视/重新目视/追捕
status_reported            #D1D6DE   255         报案/目击报告
status_responding           #A9C8DC   255         正在响应
status_search               #E8B66A   255         跟丢/搜寻/警戒
status_ended                #B0B4BB   255         结束摘要
threat_confirmed            #FF8B85   255         确认威胁及明确重大事件
threat_possible             #E7C48B   255         疑似威胁
threat_historical           #E0A09C   255         历史确认威胁，文字仍有最后通报
police_action               #A9C8DC   255         警方部署/行动
tracker                     #A5D0CC   255         追踪通报
separator_normal            #FFFFFF    55/255     标题细线
separator_search            #E8B66A    90/255     搜寻细线
highlight                   #FFFFFF   短时       内容变化局部强调（不是红色）

颜色优先级：事实语义（威胁/状态/部署/追踪） -> 确认程度及历史状态变体 -> 用户明确自定义的对应 token -> 临时高亮。用户配置只影响视觉，不改变语义；必要的“疑似”“最后已知”文字不得因颜色自定义而消失。
车辆颜色默认以文字表示，不把每个颜色词都画成危险红，也不直接将黑色/深蓝色车名绘制为不可读深色。可选车辆颜色强调必须符合对比度，且不能与威胁色混用，默认关闭。
不使用用户通用 body 颜色无条件覆盖所有警情语义 token。建议独立 PolicePalette；旧配置的警情卡自定义正文/字体等保留兼容，其他警频/对白模块不改。

8.3 RGB/BGRA 修复（实际代码问题）
当前 InkStyle::bgra(fallback, opacity) 在无自定义 color 时直接把 fallback 当 [b,g,r]；当前 overlay 将 #E8B66A 等按 [r,g,b] 传入。禁止直接改变全局 InkStyle::bgra 契约（可能破坏其他字幕颜色）。新增 police_palette_rgb_to_bgra() 或为警情卡转换 fallback，再传原函数；所有绘制路径包括 background rounded_fill、separator、spans、ghosts 都必须一致。
验收字节：#FF8B85 -> [0x85,0x8B,0xFF,A]；#E8B66A -> [0x6A,0xB6,0xE8,A]；#121214 -> [0x14,0x12,0x12,158]；#A9C8DC -> [0xDC,0xC8,0xA9,A]。若 Surface 要求预乘 alpha，按实际 Surface 契约在唯一边界转换，不重复预乘；增加像素/单元测试确认。
row_fade() 已有最低200/255，不是旧版27%；新实现对持续有效线索不按年龄无条件衰减。历史 token 本身控制亮度，避免历史色又叠加过低 alpha。背景透明度独立，不由 prefix/body 文字透明度取 max 推导。

09  布局、局部动效、超高与性能（P1）
----------------------------------------------------------------
9.1 渲染结构
CardLayout::measure() 从 DisplayBlock / DisplayLine / DisplaySpan 计算正文和时间。固定卡宽；每组内有行，双列独立测量；不存在的块不占高度。右边时间列独立，不再用 CardSection.shows_time。长文字使用支持 run 的多行布局：按可测量字形宽度换行，在中文/英文适当边界断行，每个换行片段保留原 SpanId、语义颜色、revision。时间独立右对齐，不能沿用 LEFT | SINGLE。不要在 measure_spans() 超宽时回退整个单色文本；必须保留威胁/历史/来源对应的颜色。禁止截断重要语义前缀。
渲染层以已选择的语义 token 画文字，不使用 CardSpan.alert 借用 age_ink 绘制车色，也不通过“包含确认持械”文字搜索改变整卡标题。

9.2 动画
事件 | 默认效果 | 时间
本轮首个有效卡片出现 | 整卡一次淡入 | 150ms
新事实片段 | 局部淡入 | 150ms
已存在事实语义更新 | 仅变化文字亮度短暂增强 | 800ms
明确删除/过期隐藏 | 局部淡出，不影响其余事实 | 180~220ms
高度变化 | 保持锚点，平滑过渡 | 190~220ms
标题状态变化 | 文字与细线颜色过渡 | 200ms
仅时间桶变化 | 时间文字直接替换 | 无
相同事实重新确认 | 更新时钟及必要语义状态 | 无闪烁
自然历史化 | 更新前缀/颜色，必要时平滑换行 | 不触发新情报高亮
警情结束 | 旧正文清除并平滑收缩至结束摘要 | 180~220ms
用户关闭或断流清场 | 整卡淡出 | 180ms

当前 line_since 按 CardLine::revision() 的文字哈希登记，两个相同文本会共用身份、不同片段合成一行时整行闪动。改为 SpanId -> {revision, since, prior_rect, prior_style}。在整个 DisplayModel 中比较，不因换行、可见范围切换重播；仅真实新内容触发。删除动画使用原片段矩形及其原样式；与新内容重叠时停止 ghost，避免旧文字遮挡新文字。新旧轮隔离，保留有限缓存，不无限积累。
当前已有 CARD_GROW、CARD_EXIT、CARD_HIGHLIGHT 等动画常量，可沿用实现并调整时长，无需复制另一套动画。不要新增每帧全量后台线程。

9.3 超高处理
保留默认420设计像素上限。不设手动详情键，不做手动分页或滚动翻页。当前 draw_card_dim page=0 只有“还有N条”的占位，改为直接排布全部可见情报：
- 全部保留情报都进入排版，按优先级稳定排序：标题、重大提醒、主要位置/移动、明确威胁在前；其后人物与警方行动、追踪；最后次要历史、额外人物属性、旧部署。不能因为支援信息较多把威胁藏掉。
- 只受高度上限约束：按上述顺序逐行排入，显示到可用高度为止（高度不够就显示到放得下的位置），超出部分不再绘制；不为塞入而缩小字号。
- 底部以一行纯文本提示“还有 N 条”，只做计数，不提供翻页键或详情键。N 按逻辑事实/显示条目一致计数，不把长文本每个物理换行当成不同事实。
- 不为塞入420px而把正文字号降至不可读。若用户字号过大使核心仍容纳不下，优先标题+紧急威胁，必要时缩短非关键标签，不静默删除核心事实。

9.4 性能与重绘
插件现有定时更新机制可保留（检查实际轮询周期）；区分语义内容变更、时间桶变更、生命周期跨阈值、布局配置变更和动画帧。稳定常驻卡片不重复生成纹理/重新测量所有文字；缓存 key 包含字体、字号、视口、片段内容及语义布局，而非精确 now。计算下一次可见时间桶或 lifecycle 阈值，跨过时及时更新，即使没有新警频。不能因只监听音频而导致方向永不过期。使用单调音频时钟判事实时间，动画使用渲染单调时钟；暂停、断流、重连及 seek/reset 按现有采集机制明确处理，避免跨流复活事实。

10  完整模拟案例（用于 UI 快照和算法验收）
----------------------------------------------------------------
所有案例均为模拟输入序列，字段类型依据上游与 HearClear 已有处理路径。不是数据库中真实连续录音，不保证文字逐字等同原始警频。每个例子按上述默认阈值推导；方括号内说明是测试说明，不绘制在卡上。实际中文渲染按像素测量，不使用 ASCII 字符强行对齐。卡片无外框，警频独立显示。

案例 A：同源警频、独立方向、载具组件及历史字幕
输入：t=0 有效 pursuit/visual + 当前红色经典跑车 + 同主体方向向北；t=10 外貌棕色短发（不假设该播报必然产生新 visual，测试 fixture 只含 appearance）；t=35 支援在途；t=100 无新播报。警频 Recent 可一直显示 t=0 的历史文本。

 t=0                        [标题白；正文白；时间灰]
  目视追捕                           刚刚
  ────────────────────────────────
  红色经典跑车 · 向北行驶

 t=10                       [仅棕色短发新高亮]
  目视追捕                           刚刚
  ────────────────────────────────
  红色经典跑车 · 向北行驶

  棕色短发

 t=20                       [方向刚到隐藏边界；车不消失]
  目视追捕                         10秒前
  ────────────────────────────────
  红色经典跑车

  棕色短发

 t=35                       [目视已旧；整卡因支援更新显示刚刚]
  上次通报：目视追捕                 刚刚
  ────────────────────────────────
  红色经典跑车

  棕色短发

  空中支援在途                       刚刚

 t=100                      [车60秒后历史化；支援65秒，最后通报]
  上次通报：目视追捕             1分钟前
  ────────────────────────────────
  最后已知载具：红色经典跑车

  棕色短发

  最后通报：空中支援在途          1分钟前

 注：65秒向下取60秒。历史警频不刷新方向、支援或整卡时间。

案例 B：只有方向、动作过期、当前位置不被覆盖
 t=0 已知位置显化水库；t=5 只通报向北移动（无 place）；t=10 同主体当前红色经典跑车及瞬时动作“正在逃逸”，源数据明确绑定；t=30 动作过20秒。
 t=5
  警情动态                           刚刚
  ────────────────────────────────
  通报位置：显化水库                5秒前
  通报方向：向北
 t=30
  警情动态                         20秒前
  ────────────────────────────────
  最后通报位置：显化水库           30秒前
  红色经典跑车
  [方向25秒，已隐藏；动作20秒，已隐藏；地点和车保留]

案例 C：历史载具、目击者来源、未归属特征
 t=0 reported 报案状态及案发地点显化水库；t=5 车辆历史通报深蓝色绝致刺刑官；t=10 witness 通报持械（values.certainty=confirmed）；t=15 多人情报且 appearance/clothing 无明确主体。
  接到报案                           刚刚
  ────────────────────────────────
  案发地点：显化水库
  最后已知载具：深蓝色绝致刺刑官

  目击者报告持械

  多名嫌犯
  未归属特征
  身高约180厘米，棕色短发
  黑色棒球帽、棕色开衫
  [不把历史车写成驾驶，不标成警方确认，不将特征随机分给A/B]

案例 D：明确双人及局部衣着更新
 t=0 确认目视追捕、红色经典跑车、明确 A/B 的人物衣着及未归属染料标记；t=15 A 的裤子被有效更新（不改变上衣、B或未归属）；其余事实时间未更新。
  目视追捕                           刚刚
  ────────────────────────────────
  红色经典跑车

  嫌犯 A              嫌犯 B
  男性，棕色短发       女性，体型瘦小
  黑色夹克             白色上衣
  深色长裤             蓝色牛仔裤

  未归属特征
  身上有染料包墨迹
  [仅A的深色长裤高亮，两个同文片段不共用动画ID；狭窄屏幕自动单列]

案例 E：支援状态、时间独立、警频历史不续期
 t=0 空中支援在途；t=110 特警已到场；t=115 路障地点西桥但无设置阶段；t=120 显示。
  警情动态                           5秒前
  ────────────────────────────────
  最后通报：空中支援在途           2分钟前
  特警已到场                       10秒前
  路障位置：西桥                    5秒前
  [不得合成“空中支援在途、特警已到场 5秒前”；不得从路障位置推断已设置]
 若后续同一有效报告明确特警与另一单位同阶段、同时间桶及语义，可合并成“特警、空中支援已到场 刚刚”，各单位仍保留独立时间与ID。

案例 F：跟丢/搜寻及状态独立过期
 t=0 确认目视追捕、显化水库位置、红色经典跑车及棕色短发；t=20 确认全局跟丢；t=25 有效 search.active；t=45 新衣着黑色棒球帽；t=120 无新播报。
 t=45
  失去目视 · 正在搜寻                 刚刚
  ────────────────────────────────
  最后已知位置：显化水库           40秒前
  最后已知载具：红色经典跑车

  棕色短发、黑色棒球帽
  [位置/载具在t0已获得，失去目视后以最后已知表达；衣着不刷新标题状态]
 t=120
  上次通报：区域搜寻               1分钟前
  ────────────────────────────────
  最后已知位置：显化水库           2分钟前
  最后已知载具：红色经典跑车

  棕色短发、黑色棒球帽
  [按最后有效通报 t45，75秒向下取60秒，标题时间为1分钟前；衣着75秒仍Known。]

案例 G：结束音、无关警频、迟到报告及新轮
 t=0 追捕及载具；t=100 可靠结束音；t=101 无有效事实警频；t=102 延迟确认 onset=90 的旧报告；t=110 新报案。
 t=100
  追捕已结束                         刚刚
  ────────────────────────────────
 t=105
  追捕已结束                        5秒前
  ────────────────────────────────
 t=110
  接到报案                           刚刚
  ────────────────────────────────
  案发地点：大鹅礁岛
  [旧车、旧人物和旧支援均不得复活；无关字幕可以仍显示]

案例 H：信息很多且超过420px
  区域警戒 · 特征已知               5秒前
  ────────────────────────────────
  最后已知位置：加泰罗尼亚大道      30秒前
  停车库
  最后已知载具：黑色轿跑车

  确认持械

  嫌犯 A              嫌犯 B
  男性，棕色短发       女性，体型瘦小
  黑色夹克             白色上衣
  深色长裤             蓝色牛仔裤

  空中支援在途                     20秒前
  特警已到场                       10秒前
  还有 4 条
  [数量为示意，实际由逻辑条目计算；标题、威胁、关键地点优先。超高时按该顺序显示到可用高度，其余只提示条数，未绘制的追踪、部署和历史线索不再单独查看。长地点保留颜色、时间右对齐。]

11  测试计划（必须新增，不能仅引用403项旧测试）
----------------------------------------------------------------
A. 归并及语义（跨平台 lib 测试）
A01 纯方向无 place 可入库、显示，20秒后隐藏。
A02 同一位置 effect 含方向，拆分后地点重新确认不延长方向。
A03 不同主体/位置角色互不覆盖，直接目视不全局清除案发位置。
A04 车辆含 movementDetail，19.999仍可显示，20.0只隐藏动作，60.0车辆历史化。
A05 历史车辆不覆盖当前车辆；首次历史车辆不显示正在驾驶；徒步不会出现驾驶徒步。
A06 只更新颜色/衣着组件，不刷新未提及的组件；明确替换不继承旧色/型号。
A07 可能/来源/历史限定词一直保留；witness confirmed 不冒充警方确认。
A08 同主体和非同主体组合、未归属、suspect_c排除、两人姓名与衣着归属保持上游行为。
A09 单观察者 lost 与全局 lost 区分；命令与执行区分；追踪信号无位置不造位置。
A10 局部 clear 新键匹配、全局 clear、局部衣着删除、撤销后旧报告不复活。
A11 相同语义 values 不因 *UpdatedAt 变化触发 revision；来源实质变化触发 revision。
A12 旧版 JSON 配置兼容；细粒度规则优先；非法阈值/未知选择器报错；historical 不等于 stale；边界准确。

B. 生命周期与警频
B01 30/90/300秒无播报仍保留稳定身份、案发地和最后已知线索。
B02 5分钟后新同轮有效播报不清旧事实。
B03 不同音频实例重复确认与同一次重复识别分别更新/不更新时钟。
B04 只有字幕的报告不创建卡、不刷新更新时间；Ended 状态不被无关字幕覆盖。
B05 Recent 历史字幕长期存在，支援仍按 stage 阈值历史化；切换字幕行数/翻页/延迟/关闭不改变事实。
B06 两路同时播报、乱序报告重放、相同资产不同 onset；最终事实/时间一致。
B07 结束音创建摘要，边界前报告被丢弃，真正新轮不继承旧事实。
B08 checkpoint + >128条报告、>90秒时间窗口，压缩后仍保留有效事实，不重播动画。
B09 断流重连/时钟重置，旧 epoch 不污染新轮；用户显示开关不破坏归并。
B10 自然时间跨阈值时没有新警频也能更新显示；历史化不能自动生成新事实。

C. 多候选共识专项（保持现有正确逻辑）
C01 完整事实按重复计数保留；完整匹配应优先于部分匹配，不能先被贪心部分匹配消费。
C02 mobility 颜色/类型/型号冲突：仅在上游允许且作用域相同的安全情况下保留共同字段；不凭猜测补型号；对 replace/clear/terminal 不做无约束部分交集。
C03 location 角色、标准化地点、主体、来源、timeScope、observerId/Scope、subjectScope、actionPhase 等限定词不一致不得错误组合。
C04 三个及以上候选排列后结果一致；有多个无法唯一配对候选时放弃歧义部分。复用上游 common_effects 思路，先测试再改，不为了提高召回牺牲准确性。
C05 同一音频不同星级规则只保留共识，无法确定星级不猜。

D. 显示与渲染（DisplayModel 快照 + Windows 实际验证）
D01 案例A~H的预期结构、文本、时间、颜色token逐一测试。
D02 标题右侧取最后有效通报；新人物信息不让旧目视状态变新。
D03 支援不同时间/阶段不共享最新时间；同桶兼容单位可以合并。
D04 行级 time：只位置/支援/追踪及需要时的警方动态位置显示，载具不带时间；右对齐。
D05 两主体双列与单列回退，未归属独立一块；长中文、英文/编号混合、数字时间不溢出。
D06 RGB/BGRA转换及用户覆盖颜色，至少检查危险红、搜寻琥珀、部署蓝、背景色；换行保持每片段颜色。
D07 更新A的裤子仅A裤子高亮；同文不同主体不共用ID；确认相同事实不闪；时间桶变化不重播动画。
D08 高度增减平滑，固定锚点；超高按优先级显示到可用高度并提示剩余条数；不自动翻页、无手动详情键；关键情报不静默裁切。
D09 1080p、2560×1440、4K，以及用户极端字号/缩放、窗口边缘、字幕同时存在场景。
D10 默认字体/自定义字体、深浅及动态游戏背景下的可读性；历史信息不能暗到难以阅读。
D11 稳定卡片不持续重复测量或重建纹理；只因动画、时间桶、生命周期阈值、内容/布局实际变更而重绘。记录修改前后 CPU/内存/绘制次数，避免承诺未经实测的性能提升比例。

12  实施顺序与交付（DeepSeek 执行要求）
----------------------------------------------------------------
第1批 P0：先建立回归 fixture，修复 D02/D03/D08/D10（事实键、组件、时钟及限定词），保证归并和 clear 正确。此批不要先改 UI；现有正确测试不得删除。
第2批 P0：D11/D12 生命周期规则、结束边界、无有效警频回退，清理历史字幕续期影响；确认重放及时钟测试通过。
第3批 P0：D01/D04/D05/D06/D09 结构化 composer 和 DisplayModel，按全部字段组合、历史化、时间分配。可以暂用旧 renderer 适配输出，但不得继续从字符串反向提取语义。
第4批 P0/P1：D07/D13/D14/D15/D16/D18 颜色通道、字体、换行、双列、局部动画及性能。修正显示设置和布局编辑器预览，使预览与实际使用同一 renderer。
第5批 P1：D17 清理死路径，D19 扩充上游共识对照；不要把新未验证规则混入稳定识别流程。更新 docs/police-card-change-index.md、police-card-full-plan.md、police-optimization-delivery.md 以及实际版本发布记录。

每批独立提交，提交说明写清受影响函数、已通过/失败测试和剩余风险。不得为通过测试删掉原有安全语义。新旧逻辑适配完成后移除无调用的旧字符串组合器和重复时间参数，但保留公共接口/配置迁移的必要部分。

建议命令（依 Cargo.toml、Cargo.lock 和现有 CI 为准）：
  cargo fmt --check
  cargo test --lib --locked
  cargo check --all-targets --locked
  cargo clippy --all-targets --locked
在有 Windows MSVC 工具链时完成 Windows 目标 check/build/test，并按仓库现有 DelusionFix/LARP 构建流程验证插件实际加载与 HUD。不要把 Linux lib 测试通过当作 Windows 渲染通过；若当前环境缺少目标工具链，明确记录，不伪造结果。

最终交付：
1. 完整修改后的 HearClear 源码及变更 commit，保持当前项目结构。
2. D01~D19 逐项完成状态及对应源码/测试位置，明确保留、修改或有理由延后的项目。
3. 默认有效期规则表、可用的 police_lifecycle.json 示例及兼容说明。
4. 结构化 DisplayModel 及字段/组件映射；语义颜色表和可用配置。
5. 案例 A~H 的自动化文本快照、关键边界测试、上游差异回归；Windows 条件允许时附实际 HUD 截图及性能测量。
6. 全部测试/编译日志，区分本机实际执行结果、CI 结果及尚未验证项目。

验收底线：信息准确性优先于信息数量；纯文字、无图标；警频独立；没有新情报不丢失有效线索；每种动态事实独立过期；时间真实；保留情报按优先级完整排版，超高时显示到可用高度并提示剩余条数；不得仅把旧字符串拼接移动到新文件就称为结构化完成。

13  核对说明与限制
----------------------------------------------------------------
此次静态审查直接依据最新 ZIP 的 Cargo.toml、src/police_status.rs、src/police_status/{composer,lifecycle,metadata,support}.rs、src/plugin/overlay.rs、src/settings.rs、src/plugin/mod.rs、src/radio.rs，以及 docs/releases/v2.3.13.md；同时参考原 V1.0 TXT 和上游 QML 的时间/字幕联动常量。最新发布文档自报403项 lib 测试通过、cargo check无 warning、fmt通过，本次未独立重跑。未做数据库全量字段统计、原始音频 A/B 识别准确率或实际 Windows 像素验证。方案中的新数据结构是实施建议，不是对当前源码已经存在字段的声明；可按现有类型调整。时间阈值、默认色值和视觉尺寸为建议默认值，需要实际游戏场景验证后微调。
