HearClear v2.18.0 识别与警情卡联合整改及回放验收方案 V3.0

适用对象：DeepSeek / HearClear Rust MOD 开发者
基线：HearClear-main (2)(1).zip，Cargo.toml version=2.18.0
数据：hearclear.log、hearclear 12.34.58.log、police-metadata.sqlite（schema user_version=3）、上游 Veyra-LocalizationPlus 源码包
配套文件：HearClear_真实警频日志回放夹具_v1.json

================================================================
00 任务定义与总原则
================================================================
本轮不是重新做一套识别引擎或重新设计 HUD，而是修复现有版本中真实存在的识别、语义归并、警情状态与显示问题。优先处理警情卡显示错误和 NPC/重叠警频识别问题，确保音乐、电台已获得的性能收益不回退。

本方案统一承接上一轮 B01–B11（识别）和 C01–C12（警情卡）。此外补充跨层接口、诊断、模拟回放与发布门禁。V1/V2 和警情卡 V4 已完成的功能不要重复开发。源码行号以 v2.18.0 ZIP 为参考，实施时先用函数名定位，不要按行号机械修改。

必须遵守：
1. 一个 MOD、一份游戏进程 PCM；物理音频声道与业务识别频道不是一回事。音乐/电台/播客继续中混音识别；NPC/警频继续使用混音及有区别的原始声道。不要假定 GTA 提供四条可独立获取的业务音轨。
2. 保留现有音频指纹、资源索引、音乐/电台的中混音快路径、媒体声道平衡机制、警频序列确认、残差有界后台任务、音频段隔离、候选阶段与提交阶段分离。
3. 保留现有 Status → Intelligence → FactView → Composer → DisplayCard → Overlay 生产显示链路。不要恢复测试专用的旧 Card/sections 路径，不要新增未接入生产路径的第二套状态机或显示模型。
4. 警频字幕继续独立保留，由新消息替换历史显示。警情卡根据已确认音频的结构化事实更新；旧字幕、翻页、显示开关、文字动画均不得续期事实。卡片常驻不等于每项旧情报始终处于当前状态，也不等于所有旧警情永久有效。
5. 警情事实只由最终接受的识别实例及合法游戏状态事件提交。不得根据字幕中文文本猜测字段；不得将低置信度候选、预测 NPC 文本、被撤销的第二路提案直接当作警方通报。
6. 不降低最终声学确认门槛来换取表面识别率，不允许使用真值 ID 辅助搜索。通过低成本候选发现、受控救援、独立确认改善召回。
7. 每个 P0 要先复现失败，再修复并运行实际生产调用链的回归。禁止只更改快照预期来宣称修复；禁止以测试总数或版本号代替正确性。
8. 必须同时提供两种回放：警情语义回放（无需音频，从真实 Audio ID 进入生产元数据链）与声学回放（真实 WAV+标注进入生产识别链）。二者不能混为一谈。

交付要求：先将本方案及配套夹具纳入 docs/ 和 tests/data/，提交当前基线的失败复现报告。按后文批次开发，最终给出实际执行的命令、完整结果、关键失败样本、前后差异、阻塞原因。真实资源缺失时标记 BLOCKED，不得伪造通过；无需等待资源才能修复可用现有元数据复现的警情逻辑问题。

================================================================
01 当前事实基线、证据与需要纠正的认识
================================================================
1.1 基线核对
- v2.18.0 源码与 ZIP 中 Cargo.toml、radio.rs、police_status.rs、composer.rs 已逐文件核对一致。
- 项目交付记录 docs/audio-recognition-v2-delivery.md 报告 573 个 lib 测试通过；这是项目自报结果，不是本方案独立重跑结果。
- 最新日志缺少完整启动信息，不能确定实际构建就是 ZIP 对应的最终 v2.18.0。必须补版本、commit、资源版本、采集格式与运行模式信息。
- 日志中没有带真值的 PCM 或游戏画面。能判断运行路径、匹配/拒绝计数与卡片摘要，不能从零匹配推断整段没有说话或断言召回率为 0%，也不能由字幕行数推算准确率。
- 实际重新按模块拆分日志（首行有两个模块日志相连），新日志每频道 49 条诊断。旧日志 41–42 条。以下用相同字段重新统计，替换上一轮答复中音乐 135 / 电台 14 次匹配观测的误差：新日志是 music matched=163、radio matched=43、NPC=0、police=97。它们是匹配观测，不是独立识别实例数。

指标                                旧日志             新日志
music probe_ms last 中位数           163                29
radio probe_ms last 中位数           138.5              17
npc probe_ms last 中位数             239                126
police probe_ms last 中位数          2                  3
music probe_ms max                  468                108
radio probe_ms max                  372                77
npc probe_ms max                    673                350
police probe_ms max                 24                 95
police search_ms max                2921               1612
music late 合计                     456                0
radio late 合计                     213                0
npc late 合计                       2143               78
police late 合计                    0                  0

说明：last 的中位数不是逐查询的全量 P50；max 可能是周期或会话最大值。新旧日志来自不同游戏片段，时长不同，late 总数不直接等于相同负载下的降幅，耗时也不直接等于 CPU 百分比。性能趋势有明显改善，但必须同录音对照才能量化效果。

1.2 NPC 基线
分析次数 2946；检索窗口 25614；no_candidate=25614；matched=0；字幕匹配日志=0。
rej_fresh=53564，rej_span=14420，weak=5105（均为候选级，不能加总当作真实漏句数）。日志是 Completion 模式；旧版本也没有 NPC 匹配。代表性弱候选 hashes=3、ends=3、coverage=0.03、span=0.09、age=0.03。当前要做的是定位真实 NPC 样本在哪一级被拒绝，而非一概放宽门槛。

1.3 警频基线
主路：匹配观测 97，字幕匹配记录 35；seq props=74、confirmed=28、used=20。序列路径已产生实际输出。
残差：att=449、sup=38、thr=356、req=55、nom=0、ver=0、pub=0、rej=48、exp=8。存在跨日志周期的请求/返回，不要求这段计数守恒。已运行不等于已成功识别第二路；也不能证明录音里确实存在第二路。last residual 多次为 votes，hashes 189、246 等，说明生成了残差 Hash，但未获得符合条件的提名。需要真实重叠样本、候选最高票数、偏移和拒绝分布。

1.4 警情卡真实证据（以原日志物理行号为准）
- L63 audio_9bebe000_14b5c86b：原始审阅效果含 mobility(mode=car, vehicleClass=超级跑车) 与 location(direction=向西, role=route, 无 place)，qualifiers 来源 unknown、action_phase=reported。L65 audio_1fb19000_1f26deee：车型通报 匹西亚狂热，同样 reported。L69 卡片「驾驶匹西亚狂热」，未展示方向。方向丢弃有明确代码路径；但 L69 的实际方向年龄未知，不能仅凭该周期快照判断应一直显示方向。
- L68 audio_60c8d000_1d6b37aa：tracker restored / hasNewLocation=false；L70 audio_15520000_0af41f74：tracker lost / hasNewLocation=false。L69、L76 显示「信号恢复 · 恢复追踪器通报」「信号丢失 · 追踪器信号中断」。这是重复文案，不代表两项事实。
- L110 audio_66a8e0000_056d873d：失去车辆目视，主体作用域 suspect_vehicle。L111 audio_1ebb4000_1cd494da：visual lost + wantedPhase visual_lost。随后日志显示「警情动态」。L121 audio_431803000_15636454：警员看到目标；随后「重新目视」。L127 与 L130 又是失去车辆目视和调度失去目视报告，之后又变为「警情动态」。需要生产回放断言标题与作用域；不能把任意单个警员的失去目视都升级为全局。
- L35 audio_6a2b4000_1cb36e86，L142 audio_d620f000_16b17fcf：原始文字分别是摆脱追捕、失去目视并要求附近单位注意目标；native rule hash=edf57901，属于 wanted → heat 阶段配方。raw effects 为空，不能据此认定语义为空，也不能把 heat 当成追捕终止。应验证实际 scope recipe 投影；若只得到 heat，则「区域警戒」本身合理，缺失哪项信息必须区分配方、归并、标题三层。
- L208–229：长期保留老车辆、外貌、水警在途、追踪信号丢失。该日志没有实际通缉星级/结束事件；不能证明玩家已经脱离通缉，也不能断言人物外貌保留就是 bug。水警等动态项的最终隐藏属于产品规则调整。
- L228 audio_d4af9000_062ea69d 是「各单位请注意」caption_only、raw effects=[]；不应单独刷新情报时间/开启新警情。L230–232 有新描述及疑似目标报告。是否属于下一轮缺少边界证据，必须提供独立边界模拟测试。

================================================================
02 实施总表（所有剩余问题）
================================================================
B 系列：识别及回放
B01 P0 NPC 首句识别、参考谱峰救援、错位对照
B02 P0 NPC 候选各阶段拒绝/通过原因及证据分布
B03 P0 Precision/Completion 双模式真实回放
B04 P0 警频残差诊断，候选票数、偏移、消除效果
B05 P0 残差相邻偏移归并、Top-K 提名与最终验证
B06 P0 双路警频各自生命周期、最终提交与去重
B07 P0 残差结果绑定原视图、实例、窗口及音频段
B08 P1 NPC 多视图有界救援、新说话人挑战及调度
B09 P2 音乐/电台共享连续指纹前端（基准驱动，非本轮硬门禁）
B10 P0 构建/资源/模式/声道启动日志及版本对齐
B11 P0 同源 PCM 回放、跨频道实录和噪声混合基准

C 系列：警情正确性与显示
C01 P0 独立失去目视标题（无 search 也能正确显示）
C02 P0 阶段/目视/搜寻的作用域、时间和确定程度裁决
C03 P0 方向只有 role=route、无 place 时有效投影及独立时间
C04 P0 警情周期边界、Ended 保持、未知通缉状态处理
C05 P0 新旧警情隔离，晚到报告、别名、主体、检查点
C06 P0 来源、领域确定度、timeScope、actionPhase 完整传递
C07 P1 动态历史情报最终隐藏规则（产品建议，集中配置）
C08 P1 人物特征自然语言组合、主体独立及局部高亮
C09 P1 追踪器/警力文案去重、状态归并、独立时间
C10 P0 载具通报不等于正在驾驶，移动语义及跨事实组合
C11 P0 警频实例→原始元数据→投影→归并→卡片逐级诊断
C12 P0 真实日志序列、人工真值、逻辑与 Windows 显示回归

依赖：B10+B11/C11+C12 基础先行；C01–06/C10 优先消除玩家实际看到的错误。B06+B07 同一提交保证不会先修一条车道而污染事实。B04 先于 B05；B01/02/03 一组。C07–09 后续独立提交，B09 不阻塞本次发布。

================================================================
03 警情卡：状态、事实及语义修复（优先）
================================================================
3.1 C01/C02 统一标题裁决（不重建事实层）
定位：src/police_status/composer.rs::heading（1914–2005）；src/police_status.rs::status_context（2167+）、StatusContext（1364+）、PhaseSignal、Intelligence::apply_fact（2541+）。
已确认：heading 中 loss 只有与 search 同时出现的分支；其后没有独立 loss 分支。它可能被旧 pursuit/visual、heat 覆盖，或者退回「警情动态」。StatusContext 已包含 loss、visual、regained、sighting、search、heat、pursuit、last_sighting，不需要另建独立存储。sighted_after_loss 目前把任何可靠 sighting（含目击者、监控）视为又看到，不能直接等同警方重新目视；status_context 对 visual/regained 的非 witness/monitor 来源走警方目视分支，Unknown/Tracker 需要明确区分。原数据的单位作用域、目标主体以及显式 wantedPhase 仍应由归并层保留和判断。

改造方法：在 StatusContext 投影中区分 authoritative phase、police visual、scoped loss、search command/active、witness/monitor/tracker/unknown 观测；保留事件 ID、报告时间、主体/观察者、来源、确认程度和新鲜度。使用同一 incident 内的兼容时间轴选出当前主状态，不能只按枚举固定优先级，也不能单看时间把无关晚到报告覆盖全局。明确阶段变化以规范化事实为准。

建议纯函数（示意）：
  resolve_heading(ctx, now, lifecycle_config):
    terminal -> 结束摘要
    从可靠、同作用域的阶段/目视信号建立当前主状态（事件顺序+明确状态转换）
    如果最新阶段明确是 heat 且未被后续追捕/目视取代 -> 区域警戒
       同报告存在 loss/search 时按语义补充，勿把热阶段等同结束
    如果有效警方重新目视晚于兼容 loss -> 重新目视/目视追捕
    如果有效全局 loss 且没有更新警方目视/明确阶段取代 -> 失去目视
       search=ordered/requested -> 已下令/请求搜寻（按真实枚举）
       search=active -> 正在搜寻
       search=standdown -> 不再宣称搜寻
    如果仅单位/车辆 loss -> 单位/车辆失去目视提示（不覆盖其他可靠警方目视）
    如果仅 witness/monitor/unknown -> 目击/监控/通报发现/疑似发现
    如果仅有其他事实 -> 警情动态
    按所选阶段自己的 freshness 生成当前或「上次通报」文字

注意：上述是裁决约束，不是要求照抄固定 if 顺序。不同事件关系需要用事实归并后的同主体状态、观察者状态与明确阶段时间比较。保留已存在的 last_contact / last_sighting 含义，不要将任意衣着、支援、追踪器更新当成目视恢复。所有时间规则使用 lifecycle.rs，不重新引入硬编码的标题 TTL。新事实的卡头右侧时间可以更新，但不能让旧主状态文案恢复为当前。没有可见新信息时，旧的阶段历史摘要仍可保留。

验收（必须执行生产路径）
- 仅 wantedPhase=visual_lost，无 search，得到「失去目视」，而非警情动态。
- 先目视，再 loss，再新目视，再 loss，四步状态正确，无旧搜索覆盖。
- 同一时刻的两名警员：A 失去目标，B 仍看到；不得称全局失去目视。
- 仅 suspect_vehicle 的 loss 不清除不同主体的当前人物目视；可单列车辆失去目视。
- 未知来源、目击者或追踪器恢复不得使卡头变成警方重新目视。
- search=ordered/requested 不得说「正在搜寻」；后续 active 才改变。
- heat 由明确的规范化阶段事实建立；heat 不是 Ended，不删除本轮身份/外貌。
- 过期状态保持历史语义，配置变更能作用于标题；无新情报不自行变成 loss。

3.2 C03 方向独立存储与 route 无地点修复
定位：police_status.rs::split_location（1771+）、keys.rs::location_slot/has_payload（150+）、Fact::key、apply_fact、component lifecycle、composer.rs::scene_lines_fact。
已确认：当前 split_location 在非 travel_direction 的 suspect side slot 中要求 place 存在，否则原样返回；keys 的 travel_route 要求 place_of(values).is_some()。L63 的 raw route 只含 direction，可能在载荷校验时丢失。
这是相对部分上游显示规则的有意改进：保留有证据的方向，但不虚构地点。不要把所有 route 无地点一概变成方向，只有合法、明确的方向值且角色/语义确实为嫌犯移动方向才转换。

具体实现：
- 在归一化/拆分阶段（键生成和有效性检查之前）区分 place、direction、route。route+direction 无 place 时转换为 suspect_travel_direction 槽；保留 source、subject、scope、timeScope、certainty、actionPhase、报告实例键；绝不生成空地点行。
- route+place+direction 拆为 route/位置与独立方向；仅实际 route place 可留在 travel_route。police deployment 的方向不能归给嫌犯。
- 同主体的独立方向由更新的有效报告替换；地点、车型更新不得刷新方向时间。不同主体/未归属方向不能互相覆盖。清除方向不清除载具与地点。
- 方向现有 lifecycle 8/15/20 秒继续使用；达到 hide 时从可见卡收起，不因旧字幕、同一句重复识别、模型更新而延期。
- 真正同一确认实例的方向与载具可合并（见 C10）；仅相隔不到1秒、同 Audio ID、同 place、空主体相等都不是充分证据。无可靠关联时保留独立「通报方向：向西」。

验收：将 audio_9bebe000_14b5c86b 经实际 Catalog 解析进入 Status，确认 travel_direction=向西 存在；紧接 audio_1fb19000_1f26deee 时方向未被抹除或重置；方向自观察时刻+20秒按规则隐藏。测试在边界前后，不能用12秒采样日志代替逐帧逻辑。对未知来源的报告使用「通报载具」「通报方向」，不擅自称警方确认正在驾驶。

3.3 C04/C05 警情周期及跨轮污染
定位：src/wanted.rs::player_stars（目前恒 None）、police_status.rs::Status::{observe,apply,end_pursuit,forget,display_card}（1926–2052）、Intelligence::{reset_incident,apply}（2324+）、plugin/mod.rs 状态输入、radio.rs 警频确认与结束音。
当前已完成：end_pursuit 把结束摘要写进 checkpoint；Intelligence::apply 对无事实或无有效落点报告保持原状态；按 onset 重放最近报告；真正断流有 forget 路径。这些保留。
尚有风险：Intelligence::apply 遇到 Ended 后的任何有效事实就尝试开启新警情；没有真实 wanted 星级，漏识别结束音时可能长期保留旧事实。当前 Status::display_card 直接返回 facts.display_card，set_wanted_stars 并未自动带来结束行为。不要仅把 stub 改成返回0；这是把未知伪装成已结束。

明确事件与边界：
  Idle / Active / Ended 保持已有模型；可增加轻量 boundary evidence/Unknown 标记，勿另建并行状态机。
  A. 已可靠确认的结束报告/结束音 -> 使用现有 end_pursuit 或等价带时间边界的 terminal 路径，清活动事实、保留结束摘要、推进 incident epoch。
  B. wanted 可靠读取（如果已有安全合法游戏线程接口）：Some(n>0) 到稳定 Some(0) 经去抖后才产生边界；None、接口错误、读数缺失不等于0。禁止音频线程直接调用不安全游戏 native。没有接口时维持 None 并报告 BLOCKED。
  C. 可靠新事件（新报案/新追捕等经过人工审阅的 starts_incident 条件） -> 在已结束或明确新轮证据时开启新 incident，不继承旧人物、载具、警力、tracker、last_contact。
  D. 单条补充外貌、一般支援、询问、空事实、疑似报告、旧确认迟到，不自动断言开始新轮。Ended 期间非开启类信息可暂存有界待定或忽略，默认保持结束摘要；真正有新轮证据后仅重放同轮相关报告。首次启动处于未知/Idle，可接受有效补充事实展示「警情动态」，不得宣称知道整段此前发生过什么。
  E. 没有结束或新轮证据：保留「上次通报」；不凭静默时间猜测结束。可配置长静默提示「未收到新通报」，它是 UI 提示不是 incident boundary。若产品以后选择静默收起，作为显示行为独立配置，不得伪造游戏状态。
  F. 普通音频格式变化与业务警情边界不同。声学段必须重置；是否业务事实保留按已有真实断流/游戏重启策略执行，日志写明理由，不因改采样率假装追捕结束。

时间及重放：沿用 onset 作为播报顺序和旧段隔离；confirmed_at 另记为确认时刻供诊断及选定的确认时间显示；observed/event time 没有独立来源时不能杜撰。以实际确认实例为去重键（至少 segment/incident epoch、规范化 Audio ID/别名组、onset 容差、车道实例身份）；同一播报跨窗续跟不反复写事实。同句真实重新播放可刷新确认时间；不能令历史观察变成新观察。若晚到事件早于 terminal boundary/checkpoint，拒绝或进入专门受控重放，不得复活旧轮。若两个车道同一语句同一物理实例，不能产生两个事实副本。不同实例在语义一致时按现有规则归并。

必须覆盖以下确定性模拟：
  t=0 轮1目视+黑色载具，t=10 支援，t=20 结束，t=25 空字幕，t=30 迟到 onset=15，t=35 无关补充，t=45 新报案，t=50 新轮白色载具。
  断言：20之后仅结束摘要；25/30/35不复活旧轮；45启动新 epoch；50无黑色载具、旧人员及旧部署。每次记录全量事实和卡面。另跑「星级一直None」「格式改变」「音频断流」「结束后正常补充」「两次有效的新案件」「旧段异步结果」边界测试。

3.4 C06/C10 来源、时间、确定度和载具表达
定位：FactView、CertaintyProfile、status_context、metadata.rs::project/归一化、composer.rs::vehicle_prefix（1240+）、vehicle_text_pieces、scene_lines_fact。
必须使用独立的原始时间语义（当前/历史/未来/事件时间）、领域确定度、证据确定度、证据来源、动作阶段（reported/observed/ordered/executed 等规范化值）、显示 Freshness。不得将「asserted 的报告」等同现场观察；不得将 source=unknown 或 tracker 等同 officer 目视；不得丢失 historical+possible。

载具文案决策：
  来源/动作证明嫌犯正在驾驶且当前可靠：驾驶红色跑车（或更紧凑「红色跑车」）
  当前仅收到车型/车辆报告：通报载具：匹西亚狂热
  可能/疑似：疑似载具：红色跑车
  历史或自然过期：最后已知载具：匹西亚狂热；原本疑似则「此前通报的疑似载具：…」
  明确只是车辆类别/车型：不声称人物与车辆的驾驶关系
  徒步、游泳等：徒步/游泳；有方向证据时使用「向北移动」等，勿写行驶
  多主体：嫌犯 A：…、嫌犯 B：…；单人无可靠归属时不强制绑定
  新载具替换必须区分同一主体更新、不同主体各自载具、报告同一辆车的补充属性与新车辆；不要把不相容的旧颜色/车型拼在新车上。

已有结构化组件级 revision/FactView 继续保留；补充真实 occurrence 关系（不是现在 split_location 的字面 inline|place 或仅时间差），组合前验证同一主体或同一明确报告指向同一对象、兼容来源/时间/确定度、方向尚有效。无充分关系时宁可分行。组合后每个 span 使用自身 fact/component ID、时间和 revision。既保留局部高亮又不会让方向续期载具。

威胁：警方确认持械、目击者报告持械、疑似持械、未发现武器、历史疑似/历史确认按独立来源与确定度处理；不因重武器词而无条件升级；无武器报告不能红色表示当前确认威胁，也不能消除其他主体的威胁。没有任何证据不得自行补出威胁或追捕状态。

================================================================
04 警情卡：紧凑显示及生命周期（C07–C09）
================================================================
4.1 C07 动态历史情报收口
保持常驻卡面、基础身份/外貌5秒新鲜后本轮持续保留；最后已知位置/载具保留到替换、清除或结束；方向、瞬时动作各自20秒隐藏；destination 45秒隐藏；衣着60/120按现有语义历史化。现有 clothing 全部老化时只显示「衣着信息未更新」是 v2.18.0 的实现；建议默认保留最后已知衣着文字+统一未更新提示（不逐件刷提示），有空间则显示，高度不够时可降优先级，避免失去有用线索。此项是产品显示调整，不是断言旧规则有 bug。

新增建议默认值（集中在 lifecycle.rs / police_lifecycle.json；保留自定义覆盖；不是上游固定算法）：
类型                 新鲜/历史化/隐藏（秒）                 说明
部署 dispatched/en_route/arriving/deploying   30/60/180        历史显示「上次通报：…」；180从卡面隐藏
部署 on_scene/arrived/deployed/set             60/120/300       300从卡面隐藏
部署 reported          沿用当前60/120，默认300隐藏          reported≠已到场；原始阶段不能被升级
部署 requested/plan     15/30/30（现有）                     保留
部署 ordered/authorized 20/45/180（建议）                    命令≠执行
部署 withdrawn/unavailable 等沿用现有短时规则               明确撤销即时替换旧状态
tracker lost            15/30/120                            恢复替换同追踪对象；120隐藏
tracker restored/active 现有15/30或60/120，建议180/300隐藏     不把恢复信号等同有新定位
search active/ordered   沿用30/90、30/60；老的执行命令降优先级 不删除唯一有意义的历史阶段标题
其他动态警力/追踪状态   保持现有 fresh/stale，统一按阶段配置 hide 若有明确需求才调整
重大事件                沿用6.5/20/30                        只在卡内，不重建独立事件窗口

这里的 hide 只控制投影可见性；如果没有明确清除事实，可保留有界的历史/诊断数据用于同轮归并，不重新显示过期事实。不要用 hide 改写 incident 状态。测试 hide 前一刻、恰好到期、后一刻，用户覆盖是否生效；同条旧字幕反复绘制不得改变任何事实时钟。TTL 的计时起点仍遵从现有观察时钟，不能直接用 GPU 绘制或采样时刻。

4.2 C08 人物自然组合
定位：composer.rs::people_block（1320+）、person_text、person_line_text、DisplayPerson。
目前同一人物的年龄、体型、性别/族裔属性分别生成行，实际日志「30多岁 | 健壮 | 白人男性」。保留原始身份字段及独立组件：在同一明确人物，或同一明确报告的描述属性内，可以组合「30多岁，健壮，白人男性」；不确定归属的事实不能因为都是匿名而拼成一个确定的人。明确单人关系可由现有 note_people / bind_anonymous 提供，多人或 split 后不得把匿名属性绑定到最新人物。对未知归属的各项使用「未归属特征」区域、保持来源边界（不假定同人）。
- 两名明确人物继续双列，窄宽度回退单列；超过两人保留 DisplayPerson 主体标签，不丢失人员。
- 发型、发色、帽子、上衣/裤子自然组合；优先中文 label，内部 key 不直接显示；没有中文可回退已有术语映射。
- 组合后的每个属性是稳定 span，单一体型或衣着更新只高亮对应文字；分隔符不重放高亮。保持已有整体重绘与动画终态逻辑，不做新的框架。

4.3 C09 追踪器与警方行动
定位：police_status.rs::field_text tracker 分支（3978+）把 object/state/location/note 用 · 连接；composer.rs::tracker_block（1628+）继续使用 fact_text。这是重复文案的直接原因。
- 用结构化 state 与 trackedObject、hasNewLocation 等生成规范文案：追踪器信号恢复；追踪器信号丢失；追踪器信号正常；收到追踪器通报（状态未知时）；有明确新定位才显示「获得新定位」，若带实际地点显示地点。label 为同义时不重复，为独立新信息才补充。
- active=false/lost 覆盖同一对象旧 active/restored；两个不同 trackerId 不得误合并；没有 trackerId 时以既有受控作用域处理，不做任意跨人物绑定。
- 警方行动「水警在途」「特警已到场」「空中支援已请求」等去掉机械分隔；reported/ordered/arriving 等不得互相升级。每个单位独立右侧时间，历史项「上次通报：水警在途」；不同阶段、不同时间不合成一行共用最新时间。

4.4 显示规范（沿用之前确认的设计，不重画 UI）
1080p 设计宽 320px、高度上限420px（按现有分辨率缩放和设置），4px圆角、62%背景不透明度，固定锚点与宽度、动态高度。现有字体、字号、间距、时间右对齐、完整逻辑行裁剪与剩余逻辑情报计数保留。无图标、徽章、星形、粗描边、呼吸、分页或额外详情键。重要情报优先，超高不切断逻辑行。重大事件只出现在卡内一处。警频单独显示，避免遮挡。
RGB 统一：背景 #121214；正文 #F1F2F4；目视标题 #FFFFFF；报案 #D1D6DE；失去目视/区域搜寻 #E8B66A；确认威胁 #FF8B85；疑似/目击者威胁 #E7C48B；历史威胁 #E0A09C；警方行动 #A9C8DC；历史警方行动 #A4B7C6；追踪 #A5D0CC；普通历史 #C0C5CC；人物名称 #B0B4BB；时间 #ADB4BE。色彩依结构化语义，不用字符串识别颜色；保留自定义透明度与 BGRA 转换。相同事实重新确认只更新时间；自然老化不重新高亮；局部变化用原稳定组件 ID，高亮按现有参数正常结束。静态无变化不重绘；时间桶变化与动画终态需要重绘。

4.5 具体模拟卡面（以下为验收样例，不是原日志完整逐帧复刻）
场景 S1：t=0 收到 L63 车型类别/向西报告；t=4 L65 车型报告。无明确警方目视，无确证驾驶，两个播报不能无条件合成同一行。模拟确认时刻 t=5，方向仍在有效期：
  警情动态                       刚刚
  ──────────────────────────────
  通报载具：匹西亚狂热
  通报方向：向西

场景 S2：t=21 方向过期，车型仍保留：
  警情动态                      约20秒前
  ──────────────────────────────
  通报载具：匹西亚狂热
  （括号是测试说明：方向行已消失，不显示此括号）

场景 S3：明确单人、同轮已有外貌，收到 L111 规范化的全局 visual_lost（同时假定没有更晚的警方目视）：
  失去目视                       刚刚
  ──────────────────────────────
  最后已知载具：匹西亚狂热
  30多岁，健壮，白人男性
  追踪器信号丢失                 40秒前

场景 S4：t+10收到可靠警方重新目视，已有旧搜索：
  重新目视                       刚刚
  ──────────────────────────────
  最后已知载具：匹西亚狂热
  30多岁，健壮，白人男性
说明：重新目视人物不自动确认此前载具或刷新衣着；该车辆保持历史。

场景 S5：明确阶段 heat，长时间无新报告；水警在途和 tracker lost 已超过建议隐藏时间：
  上次通报：区域警戒             4分钟前
  ──────────────────────────────
  最后已知载具：匹西亚狂热
  30多岁，健壮，白人男性
说明：仍是同轮，不是判定已经结束；如果实际存在新的已确认动态事实，按自己的时钟显示。若实际为多个未归属主体，不使用该合并人物行。

场景 S6：已确认结束，随后普通警频：
  追捕已结束                     25秒前
  ──────────────────────────────
说明：旧活动事实不再出现；普通警频仍按原方式显示。收到可靠新轮开启事件才重建新卡。

场景 S7：双人+未知归属，方向来源不同：
  目视追捕                       刚刚
  ──────────────────────────────
  嫌犯 A：红色跑车
  嫌犯 B：通报载具：白色摩托车
  通报方向：向北（未归属）
  嫌犯 A              嫌犯 B
  棕色短发            金色长发
  黑色夹克            白色上衣
  目击者报告持械
  特警已到场                     10秒前
说明：威胁来源/主体未知时不自动归到 A；不把向北合并到任意一辆车。未知归属提示可用分区代替括号。

================================================================
05 C11/C12：必须实际运行警情逻辑，不允许只画模拟文本
================================================================
5.1 两层真实数据回放与人工 oracle
第一层：真实日志回放（metadata replay）。配套 JSON 已从实际 hearclear.log 提取 35 条 police_unified caption matched 的 Audio ID、物理行号、原始数据库中对应的语句/参数/审阅 effects 与 49 条卡片摘要；35 条均在提供的 metadata DB 中查到。JSON 的 simulated_onset_s/confirmed_s 是人为固定4秒间隔的顺序测试时间，不是实录时间。原始日志从会话中间开始、没有完整别名集合或精确时间；49 条旧卡片摘要仅供定位，不是正确答案。
第二层：确定性模拟序列（synthetic scenario）。构造合法的结构化 Report/可控事件及虚拟时钟覆盖阶段、边界、过期、作用域、乱序、同实例去重等；预期由需求和原始语义人工审阅，不从当前输出自动生成。

建议将配套 JSON 放入 tests/data/police_log_20261215.json。另准备人工 review 的 expectations 文件，关键断言独立书写。可以加 tests/data/police_scenarios.json；必须包含 before 与 after 两套输出，不允许盲目 regenerate snapshots。

5.2 生产入口和测试实现方法
当前 Catalog::open(Path) 要求 schema user_version=3；Catalog::resolve 私有并进行别名事实交集、语义配方和规范化；Status::observe(catalog,id,onset,now,aliases闭包) 是现有公开入口；Status::display_card(now) 当前 gated 为 cfg(any(windows,test))。police_status 在 lib.rs 是私有模块。最小改造是在 police_status.rs 内部增加 test module 或使用适当的 crate-private harness，调用真实入口；不要为了测试公开整个内部数据结构或重新实现一套 Python/Rust 简化状态机。可选增加 --replay-police-log CLI，需要把共享的生产逻辑通过受控接口暴露给工具并处理非 Windows 编译条件。下述命令中的新增测试名和 CLI 是实施要求，当前 ZIP 未提供该命令；不能宣称已有。

测试伪代码（需按实际 Rust 签名完善）：
  let catalog = Catalog::open(metadata_path)?;
  let mut status = Status::default(); // 如实际构造不同，用现有构造函数
  let replay_clock = ...;              // 注入模拟时间，不依赖系统 wall clock
  for event in fixture.events {
      // fixture 没有别名，只用实际打印的 asset_id 进行诊断性单ID测试。
      // 实际别名集合另用资源表查询与专门测试，不能凭空编造。
      status.observe(Some(&catalog), &event.asset_id,
                     event.simulated_onset_s, event.simulated_confirmed_s,
                     || Ok(vec![event.asset_id.clone()]))?;
      let card = status.display_card(event.simulated_confirmed_s);
      // 从同一个 Status 打印 resolve 结果、事实、状态投影、DisplayCard，使用 cfg(test) 的诊断访问方法。
      assert_expected(event, &card, &state_dump);
      record_trace(event, &card, &state_dump);
      // 同一事件重复一次、插入虚拟 tick、乱序回放另立测试，不污染主用例。
  }
  tick without new reports: t=last+5/15/20/30/45/60/90/120/180/240/300;
  // 真实的 display_card 重新投影，并断言状态历史化与可见性。

不得直接使用 fixture.reviewed_effects_raw 构造最终 Report 来代替 Catalog；某些原始效果为空但通过 scope/recipe 补齐。可以把完整元数据原始行复制到最小测试 SQLite（schema、规则资源、必要翻译及修复表完整保留），前提是证明与完整库相同的这些 ID 的 Catalog 投影一致；正式验收仍使用实际完整资源目录。找不到 DB 时必须标记 BLOCKED；不要用假元数据充当真实回放。对缺失别名/时间/边界的信息不要编造，只在单独 synthetic 用例中明确构造。

5.3 C11 逐步 trace 格式（建议 JSONL，可选诊断开关，默认限流）
每个最终提交实例一条事件，携带：build_id, resource_revision, audio_segment_id, incident_epoch, occurrence_id, channel, view_id, lane_instance_id, audio_id, aliases, onset_at, confirmed_at, observation_at(if known), resolution_result, native_rule/context, raw_effect_count, normalized_effects, applied_fact_keys, rejected_facts(reason), changed_components, state_before/after, heading_reason, visible_text/tone, time_reference, hidden_facts(reason), state_boundary(reason)。
另区分 audio_caption_printed / recognized / semantic_lookup_missing / common_facts_empty / applied / duplicate / stale / rejected / display_hidden。日志不要输出重复每帧的大量完整元数据；trace 仅在调试开启时保留有界文件。卡面摘要每周期仅用于观察。新增诊断字段写明 counter reset/cumulative 口径。

必须生成如下流程的对照输出：
  Audio ID 及原始语义
    → Catalog 规范化事实（含别名共识及配方）
    → Intelligence 归并结果（明确拒绝原因）
    → StatusContext 阶段判定及理由
    → FactView（组件时间、Freshness、确定度）
    → DisplayCard（所有文字、颜色、归属、独立时间）
    → Overlay（最终可见内容、被裁剪原因）

示例输出（预期样式，不是假装已运行的日志）：
  [fixture L63] id=audio_9bebe000_14b5c86b
    raw: mobility(car,超级跑车); location(role=route,direction=向西)
    normalized: mobility(...) + location(role=suspect_travel_direction,direction=向西)
    fact: direction present, observed_at=t, expires_at=t+20
    display: 通报载具：超级跑车 | 通报方向：向西
    assert: has_direction=true; no_fake_place=true; no_confirmed_driving=true
  [fixture L68] tracker.state=restored,hasNewLocation=false
    display: 追踪器信号恢复
    assert: no_duplicate_label=true; no_new_location=true
  [fixture L111] wantedPhase=visual_lost after normalized effects and scope check
    heading: 失去目视（前提：无更新的兼容目视及明确阶段取代）
    assert: not_generic_when_global_loss=true

5.4 真实 Audio ID 最小回归集（完整35条亦必须跑）
P-R01 L63、L65：方向唯一槽/无 place/独立时间、车型通报不写驾驶、无无依据合并。
P-R02 L68、L70：tracker 恢复→丢失，状态替换、无新定位、文案去重、各自时间。
P-R03 L110、111、116、121、127、130、133：车辆/全局失去目视、后续无效通报、重新目视、再跟丢、疑问句。先给一条明确目视作为 synthetic 初始事实，再分别运行真实 ID；没有初始事实的全量 replay 另跑。断言 scoped loss 不覆盖无关主体，L111/L130 的全局阶段在没有更新目视/阶段时不退为警情动态。
P-R04 L35、142：实际跑 edf57901 配方并打印得到的 facts；与上游语义比较，heat 不误作 terminal。只有配方确实给 loss/search 时才要求对应文案；如果语义缺失，先核对上游 raw→recipe，不可硬编码这两个 ID。
P-R05 L228、230、231、232：普通注意通报不会刷新事实；实际投影外貌/发型/疑似状态。不能把疑似看见当作警方确认目视；分轮边界未知，另加真实终止/新报案模拟。
P-R06 所有35条按日志顺序注入：输出每步结构化 trace；逐条标注 expected/actual/PASS/FAIL/BLOCKED；核查原49个卡面摘要中可解释的变化。没有精确时间的原日志不要求复刻旧卡每个年龄值，不以旧错误文字为正确答案。
P-R07 完整序列再跑一次：将同一实例重复提交、改变识别完成顺序（保留真实/模拟 onset）、插入旧段报告，最终状态在合法重放范围内保持一致；独立模拟别名冲突同义与无交集。

5.5 确定性逻辑测试矩阵（至少执行以下；每项对 facts 和 DisplayCard 双断言）
T01 只有全局 loss，无 search。
T02 目视→loss→再目视→loss。
T03 单位 loss 与另一单位仍有目视；车辆 vs 人物 loss。
T04 witness/monitor/tracker/unknown vs officer 目视竞争。
T05 新 heat 与旧 pursuit、旧 heat 与新 pursuit 的两个顺序。
T06 search requested/ordered/active/standdown；同一来源乱序。
T07 stale 标题与刚更新人物信息并存，标题更新时间不冒充阶段新鲜。
T08 route(direction only)，route(place+direction)，普通 place，警力 route，未知 role。
T09 方向 t=19.99/20/20.01；新车型不续期旧方向；新方向替换旧方向。
T10 有证明的驾驶、仅报告车型、疑似、历史疑似、徒步/游泳、换车不继承旧属性。
T11 组合条件：同一报告/同一明确主体 vs 相同时间/空主体/不同报告；不安全组合拆开。
T12 同一报告重复窗口，不触发第二次事实提交、更新时间/高亮不伪刷新。
T13 真正再次播报同句；只更新正确的确认时间，不改变历史事件时间。
T14 terminal→普通警频→迟到旧报告→无关补充→新轮开启。
T15 可靠 wanted>0→0、None→None、Some→None、单次误读0；没有接入则真实读星级标 BLOCKED，注入状态信号测试仍执行。
T16 断流/格式变化分别测试；声学状态清除不自动推断结束。
T17 部署阶段独立更新、不同单位时间、历史化/隐藏边界及配置覆盖。
T18 tracker restored/lost/active、hasNewLocation false/true、双追踪对象、旧 tracker 隐藏。
T19 人物属性同主体合并、两个匿名描述不乱绑定、多主体双列/窄宽单列。
T20 确认威胁、疑似、目击者、历史疑似、未知来源、未发现武器的文字/颜色。
T21 过期衣着仍可见最后信息或未更新提示；不覆盖新部件。
T22 旧警频字幕保持24小时队列的显示逻辑（不延长警情）；关闭/偏移/换页字幕不改变事实。
T23 卡片在没有新警频时 5 分钟 tick，时间正常、旧动态事实收口、无虚假结束。
T24 只有头部时间桶变化，不重播高亮；没有重绘不清 last_rows。
T25 组件变更，只相应 span 高亮；淡入/淡出/高度终态有最终绘制。
T26 重大事件仅卡内一次；不同模块 HUD 不重叠。
T27 320/420设计尺寸、长中文换行、完整行裁剪、剩余逻辑条数与优先级；不分页。
T28 主题/透明度及中文字体正常，威胁/追踪/时间颜色正确；Windows Overlay 真实渲染链输出截图或逐步绘制记录。

门禁：T01–23 为逻辑测试，其中缺实际资源的部分独立标 BLOCKED；T24–28 需 Windows 或已有渲染测试验证，至少真实截图/视频验证一轮。所有 P0 在相应环境下执行且通过才能宣布 P0 完成。禁止把文字快照通过当作 Windows 图形验证。

================================================================
06 B01/B02/B03/B08：NPC、路人、普通对白专项
================================================================
目标：在音乐、汽车及环境声覆盖下，提高有真实 NPC 发声时的正确召回与首句速度。不是把路人语音识别改成通用 ASR，不增加预测字幕数量来掩盖识别失败，不默认提高搜索频率。

6.1 当前路径与问题
定位：src/radio.rs::probe_pass（约6028–6210）、NpcQuality（3757+）、npc_startup_verify / npc_reference_agrees（4978+）、npc_challenge_due / npc_challenge_event、probe_with_discovery、传统匹配和异步发现、src/overlap.rs 参考谱峰验证、conversation_catalog.rs、settings.rs 中 NpcMode。
已实现：正常候选、fresh/span 门槛、近期 NPC 质量检查、参考峰救援、文本共识、两个模式、动态挑战、predicted 字段、增量提名与传统验证隔离。不要重复实现。
当前 probe_pass 中 fresh.len()<2 直接 continue；span 不足且不满足强候选例外也直接 continue；之后才进入 NpcQuality，普通质量不合格时调用 npc_startup_verify。后者在 locked 已存在时直接 false，仅服务首次锚定。由此，部分有潜力但未过前置 fresh/span 的候选以及换说话人候选，可能没有机会进入参考峰救援。
当前参考峰验证约束：reference_rows 按候选位置读取，verify_rows 验证，floor=(min_votes+3).max(12)，近期 age≤min(0.20,config.fresh)，position 偏差≤track_error。NpcQuality 中不同 Hash、结束点、覆盖率、跨度、证据年龄是不同指标，不要互相代替。当前普通覆盖率10%等阈值保持为对照组，不先放宽。

参考上游 docs/GAMESUB_NPC_SYNC_2026_12_06.md：音乐遮盖样本先全库确定身份和位置，命中占比不足时用参考谱峰与错位时间对照补证，仍要求候选区分度、近期目标证据、位置一致、声道无冲突、音量。没有累积重叠弱窗口，也没有靠预测显示补首句。其报告特定样本5.502→1.559秒、干净电话1.772→1.531秒；这是上游指定条件的记录，不是本项目验收值。

6.2 统一两级准入，救援候选不得直接确认
建议在现有 probe_pass 内拆出受控 CandidateAssessment，而不是新增平行识别引擎：
  1) 指纹提名：全库/合规场景范围；候选 track、position、原视图、不同 Hash、fresh ends、span、候选竞争、声学组身份。
  2) 分流：满足普通规则 -> 现有确认路径；证据不足但有可验证潜力 -> 受控 rescue pool；纯噪声/无新鲜支持/时间段不符 -> 拒绝。
  3) rescue pool：只保留少量 Top-K（初始建议 K=3，真实 profile 决定）；按独立证据而非不同算法票数混加排序。仅 fresh/span/coverage 中可由新声学证据补偿的不足进入，要求非零近期线索、合理身份及位置、绝对时间仍可验证、同段原始 PCM 可用。不要让大量随机指纹碰撞进入昂贵复核。
  4) 参考峰复核：真实原视图原始 PCM + reference_rows，正确位置匹配与错位对照（及最强竞争候选）。保持参考峰数量、近期结束点、覆盖时间、对照领先、位置一致及音量等要求。若候选身份/位置不独立，或同声学组台词无共识，拒绝。
  5) 最终输出：通过普通或救援专用完整准入后才正式确认。只产生一次证据事件；重复窗口、不同视图上的同一证据不得充当两次连续确认。不得仅因参考峰过一次就无条件绕过全部确认标准。

关键约束：不取消 freshness。救援的意义是让当前原始 PCM 提供新的、可验证的证据，而不是把已经过期的证据当有效。如果没有足够的新证据、无法区分候选或错位对照不明确，宁可不显示。先保留当前门槛为 control，救援改动使用清晰的配置/实验开关及消融测试。

6.3 B02 新增诊断（统计与样本分离）
为每条候选标记唯一诊断 key=(segment,window,view,track,position_bucket)，在各阶段记录：
  nominated / reject_out_of_scope / reject_volume / reject_votes / reject_fresh / reject_span / reject_hashes / reject_ends / reject_coverage / reject_age / rescue_eligible / rescue_attempted / rescue_missing_reference / rescue_peak_count / rescue_decoy / rescue_alignment / rescue_age / rescue_view_conflict / reject_text_consensus / accepted_regular / accepted_rescue / locked / predicted / displayed / display_suppressed / expired。
其中 reject 的定义是最终拒绝还是普通路径不通过要写清；不要一条候选多项失败重复当作独立候选总数。记录 rescue 的通过率、CPU 时间、实际首次字幕延迟。
每周期保留 P50/P95/P99 或采样直方图；记录少量最强被拒候选和通过候选的完整证据（实际数值/阈值/位置/来源/窗口/视图）。现有 last npc 可能只是最后一个弱候选，不代表正确候选。要能对已知真值 ID 的离线回放额外统计正确录音在哪一级被淘汰，但真值不进入搜索算法。

6.4 B03 双模式、预测隔离
Precision 和 Completion 使用相同真实 PCM、资源、搜索时间预算独立测试。不要把 Completion 的零后台任务直接定性为线程坏了，按实际模式调用链判断。不要在本次发布中未经用户选择偷偷改 NPC 默认模式。建议准确率测试先以 Precision 为基准，再测 Completion。默认模式是否调整由实测决定。
- Precision：对真实识别输出、有限的原有对话补全行为分别统计；若当前实现允许补全，不能宣传为100%无预测。
- Completion：保持原产品可选补全能力，预测只发生在有可靠对话锚点且上下文可支持时；预测、真实声学确认、后续证实/否定分别记录，不将预测计入声学识别 TP。
- 两种模式的首次锚定和新说话人真实声学确认必须使用同等可靠的核心校验。对被旧锚定状态挡住的潜在新句，可独立 challenge/rescue 验证，但不能破坏旧锁；只在确实有新说话人/新实例证据时切换。

6.5 B08 多视图与调度
最新版本已有 mid 优先和 visited 计划、动态 NPC 挑战（见 docs/audio-recognition-v2-delivery.md），先运行断言验证，不再按 v2.16 的重复查询问题重复修一遍。
- 单窗混音优先、历史成功视图可作提示；发现弱候选、噪声遮盖、冲突或新说话人时按需查询尚未搜索的不同 PCM 视图。
- 同一 window/view/phase/密度不可无理由重复计算；相同 PCM 视图去重，不能因左右相同信号双倍累计票数。不同视图独立证据，比较最强有效竞争者；可靠快路径保留必要的定期新句挑战机会，不能一直锁住旧声音。
- 高频全库任务受 budget 限制；NPC 已有动态挑战条件优先复用（覆盖下降、接近结束、新鲜竞争），不要固定把2秒调成更小来暴力提高召回。参考峰救援和异步首句任务 latest-wins、有界队列、段 generation、截止时间、原视图身份；普通查询与救援调度不相互倒退已确认时钟。
- 真实复现之前不大改 shared front。检查 NPC 查询增加从旧典型12次到新中位数较高的原因；按真实样本和延迟预算决定减少哪类无效查询，避免误删有效的首句发现路径。

NPC 验收：干净单句、电话/路人短句、音乐遮盖、弱音、两人接话、外部背景无对白、同音不同文本、断流/格式变化；分别输出两种模式真实 TP/FP/FN、预测数、首句延迟、每秒检索次数及 probe P95；不能只提供 0 matched 的统计作为通过。至少给出一条真实遮盖样本正确候选从哪个失败阶段经 rescue 获得独立声学验证的 trace，或明确为什么仍失败，不宣称提高召回。

================================================================
07 B04/B05/B06/B07：警频重叠声音与双路独立生命周期
================================================================
7.1 保留当前有效的主路
src/radio.rs、police_sequence.rs、police_waveform.rs。新日志已有 seq confirmed=28/used=20；不要重写 Sequence，不随意调低相关度或覆盖率。日志中 corr 0.319/0.350、0.347/0.350、overlap 1.16/1.25 等临界值仅供分析，不能直接据此放宽门槛：这些候选不一定是真值。确认失败、之后另一窗口确认、重复候选的统计应按发生实例分开。

7.2 B04 残差诊断及对齐验证
定位：ResidualTask/Outcome/Mailbox/Worker（3348+），residual_search（3544–3688），request_residual / take_residual（4511+），check_partner_confirmed，stage_lane/commit_lane。
当前代码在后台对原始 query 过滤，参考波形对齐后估计增益、减去主路，检查相关性、剩余能量、生成残差 Hash。随后 tally 按精确 (track,shift) 计票，每 track 只保留最强 shift，至少6票，只返回第一名。已有节流和有界任务，禁止重新放回实时线程。

诊断每次请求（有界采样），记录 epoch、window_id、view_id、main_instance_id、主路位置及 reference 资源状态、capture start/end、deadline、queue wait、compute time、finish age、max_votes、top tracks/positions、main corr/gain、原始能量/残差能量比、raw hash count、distinct hash count、offset cluster count、filtered same_variant count、提名/独立验证/联合验证/最终发布拒绝原因。
失败原因须区分：无波形/对齐不够、corr、energy、hash、votes、同组去除、位置冲突、deadline/cancel、已过期、原始视图缺失、独立验证失败、联合拟合失败、双路满、重复实例、最终主路变化。last residual 不等于每次失败，按实际计数汇总。
首先用已知 A+B 的参考录音跑：A 单独、B 单独、A+B，分别观察残差前后 B 的正确候选票数和主路消除量。必要时在有限邻域做对齐微调（候选声学已知时间附近，不能无约束搜索）；验证主路重建偏差、剩余噪声、波形滤波口径及两相位坐标是否一致。不要因为生成了200个 Hash 就认定有足够有效投票。

7.3 B05 残差候选偏移归并与 Top-K
当前精确 shift 单点计票可能让相邻偏移上的证据分散。参考现有普通 probe_pass 的 shift±1 证据归并，保持同一 track+兼容位置范围；按不同 Hash/独立 endpoint 去重后统计支撑，不简单加所有 posting 或把重复相位票数相加。对 half-hop 相位必须按真实帧坐标转换到统一时间轴，不能把不同时间位置错误合并。保留同一录音的不兼容位置竞争。
建议返回最多 K=3 个候选及各自证据（可配置、预算有界），排序稳定，优先经过新鲜证据及位置一致性检查；保留与主路同声学组/别名/真实 onset 关系。残差只是提名，不是锁定：逐个在原始 PCM 上做独立声学验证，再按现有双路联合规则确认，避免同一句声音在两个车道重复发布。若独立证据不足、同组冲突、decoy 竞争不能排除则拒绝；不得为了提高 pub 计数无条件接纳 Top1。
初始保持 RESIDUAL_VOTES=6 及最终波形门槛为基线；只有经过双路标注回放及负例验证后才调整提名阈值。单路 A+噪声必须保持无虚假第二路。

7.4 B07 结果绑定原视图、时间和主路实例
已确认风险：take_residual 当前取出后台唯一 outcome 后，检查 epoch/window/TTL/main_track/位置；但没有在 directed(samples,time,seed,...) 前验证 samples 对应 outcome.view。结果可能在不同视图上被消费；错视图、过期检查失败后不能把正常可用结果误丢。并且 residual_window 代表最近请求的窗口，若新请求替代旧请求，必须明确哪些旧结果已经作废，不可混用。
具体方法：
  - Task/Outcome 绑定 segment generation、request identity、view identity、main occurrence（track+onset+lane generation）、捕获起止时间、采样率/声道布局、对齐信息、期限。
  - 结果消费只能在同一有效音频段、仍存在兼容主路实例、合法 TTL 内；将 seed 位置按实际 time delta 前推并检查范围。time<outcome.time 的结果拒绝/延后，不接受负年龄。跨窗口续跟只在主路实例一致、采样连续并能用原始证据重新验证时允许。
  - 原视图优先验证：如果实时分析当前不是 outcome.view，不要无条件 take 后丢弃；在本窗保存 pending outcome，原视图可用时取；或把有界的原始 PCM 视图快照带入受控验证。若需要跨视图补证，明确标记并对该视图重新验证，不能用错误的证据冒充原视图。
  - 验证失败、过期、被新段/主路替代均有明确原因；不得更新字幕/警情；保留 latest-wins、有界任务、节流、generation、max TTL。每窗口只提交一次残差请求，不因多视图相同 time 多次请求；后端工作慢时保护主路实时性。
  - 预估上游的快速/救援任务分工，不直接移植闭源流式 native 实现；使用现有 Rust worker 和资源结构即可。

7.5 B06 两个车道独立、最终确认后统一发布
定位：radio.rs 主路正式 lock（约2495–2497）无条件 self.partner=None、partner_cached=None；note_lane（2657+）、stage_lane（2687+）、commit_lane（2702+）、adopt_partner、lane_end、警频输出、Police::observe。
已修复：候选期 stage_lane 不写事实；commit_lane 以最终主路重新校验。这部分不退回旧实现。仍有真实生命周期风险：旧主路 A 结束/切换成 C 时，正在播放的 B 会被直接清除，即使本窗没有新的第二路提案。另需核查 stage_lane 第一提案胜出策略：如果同窗另一个视图有更强、不同实例的有效候选，先到不一定最好。不要无依据让后到覆盖已确认车道，使用有界提案池及最终验证裁决。

推荐状态管理（沿用现有 locked/partner 或最小封装为 LaneState）：
  每车道独立 instance_id、track、canonical audio/alias group、origin、last_confirmed_at、position、duration、view_id、cached cues、status。
  主路 A 正常结束、新主路 C 被接受：仅清 A 相关状态；检查 B 是否自然结束、音频段是否有效、与 C 是否同一实例/冲突/重复。B 有效则保留。若 C 实际就是已确认的 B，做车道角色切换或去重，不重新发布该实例，不清除另一个仍有效实例。两路均已占用时，根据当前证据与有效性决定是否接纳第三条，默认不驱逐仍可靠的录音，只支持最大两路。
  stage_lane 只存临时证据，不调用 police.observe。最终主路及 partner 通过视图裁决、声学验证、冲突/重复检查后，形成 AcceptedBroadcast 集合；原子提交车道状态、字幕及警情事实事件。若只有主路通过，可立即发布主路，不等昂贵第二路搜索；第二路后续通过时以独立实例发布。失败提案不能改变已发布状态。
  commit 成功且有可加载的字幕/资源时记录真正接受的实例，区分候选验证成功与字幕是否因显示策略隐藏。警情事实入口以已确认实例为准，不由字幕是否可见决定。
  相同 Audio ID 的不同实际起始实例不能被单纯 ID 去重；同声学组同一物理声音在不同声道/候选路径不能算两条。相近起始时间、同一资源变体按既有 occurrence/声学兼容策略判断；不自动制造多说话人。

P0 测试：
  LANE01：A(t0–4) 与 B(t2–8) 重叠，t4.5 C(t4.5–7) 成主路，B 保持到8，不出现字幕/事实丢失。
  LANE02：已确认 B 被提升为主路，不重复提交同一 B 实例，不误清仍在播放的 A；单路/双路结束各自独立。
  LANE03：多个视图返回相同物理音源，只有一个实例；相同 Audio ID 在确有新起始证据时允许再次播放。
  LANE04：主路最终裁决失败或改变，旧提案不得进入事实层；接受的第二路只提交一次。
  LANE05：左声道生成 residual outcome，先处理混音、再左声道；正确结果未被错视图消费；原视图缺失有诊断。
  LANE06：慢 worker 注入2.9秒延迟、generation 改变、main instance 替换、队列满、deadline/TTL 过期；主路正常处理，旧结果不发布。
  LANE07：A 单独、A+噪声，不产生第二路；两个同声学组变体无独立证据时不得双发。
  LANE08：真实 A+B 同音量、强弱差6/12dB，重叠/错开、双声道位置不同。统计第二路真实召回、误报及首句延迟，验证 residual nominated/verified/published 的完整路径。
  LANE09：警频确认正确但没有字幕 cue 或字幕被用户隐藏，语义链按可用的合法结构化事实处理；不得由可见性刷新 TTL。

================================================================
08 B09/B10：公共底座、音乐、电台及性能保持
================================================================
8.1 B10 先确认正在运行什么
启动日志至少输出：版本、commit/build hash、运行 DLL 路径及修改时间/哈希（调试可选）、资源目录及各 channel 的版本/索引类型/绑定版本、metadata schema/版本、词库语言、采集采样率/实际原始声道数/channel mask、是否混音视图、各频道开启状态、NPC 模式、候选门槛/实验开关、警频 sequence/residual 是否实际启用、参考波形/谱峰库是否可用。日志版本与测试 ZIP 对不上时不可用源码直接解释所有运行现象。
旧日志缺启动格式，不能从 windows/queries 比值可靠推断物理声道数。采集格式由 WASAPI 实际协商结果确认。不要假定一定2ch；如果实际2ch，则只有 L/R 和派生 mixed view，不是3个物理声道。资源索引缺失/不完整/不匹配要记录降级而非静默归零。

8.2 已完成公共改造的回归保护
保留 reset_acoustic_segment、格式重置、session evidence 有界淘汰、view visited 去重、独立候选准入、异步任务 epoch、媒体快速续跟声道平衡证据；它们属于前轮已实现的功能。复核实际生产路径后只修复新发现的遗漏，不再重做 A01–A13。
- 采样率/声道布局变化、音频设备变化/断流时，重采样、增量指纹、待确认候选、序列、异步请求、锁定时钟/媒体平衡状态遵循完整声学段重置。业务警情的 forget/terminal 与声学重置区分。
- SessionEvidence 容量/滚动淘汰已存在，追加60分钟压力回归；无需重加一个无界集合。
- 不同声道、不同算法的票数不直接相加；同一候选跨窗口 evidence 新鲜度、身份/位置及独立验证原则保留。

8.3 音乐、电台及播客（保持）
中混音检索已生效（典型 music 48、radio 120 windows / 12s 量级），新日志中 probe last 中位数显著降低。保留独立节目/曲目时钟、重复副歌不同位置竞争、换曲/换台区别性证据、连续两窗确认、媒体时频峰左右平衡过滤和快速续跟更新 media_pairs。不要再为所有广播增加独立声道全库查询；原始声道仍供目标媒体的平衡证据和 NPC/警频使用。
测试干净歌曲、重复副歌、快速切歌、两车音乐相遇、静音后恢复、广告/节目相似片头、同一节目不同位置、播客、媒体 stereo gate 隐藏→恢复；分别统计身份、位置误差、字幕抑制与恢复，避免把已识别但抑制显示当漏识别。确保已有修复不回退。

8.4 B09 共享连续指纹（后置）
上游 scripts/gamesub/native/README.md 明确实验配置下 music+radio 共用中混音连续重采样/流式候选；两频道独立验证 ID 与位置。已锁定后减少新的共享查询。我们的 v2.18.0 尚未完成完整共享前端，现有整窗特征 cache 复用偏低（此前按日志计数估约1.8%，共享计数可能重复，需重新加全局唯一统计；不要当精确全局命中率）。
本轮不强行重构。先统计重复重采样、hash 计算、倒排查找、cache hit/miss 与分频道耗时。若仍是显著瓶颈，做单独 feature branch：共享 immutable PCM/连续基础特征与兼容 index query，按各资源绑定分流候选；music/radio 独立 tracker、锁定、时间轴、切换；两个都已锁定且无需挑战时减少全库流式发现。索引格式/词库不兼容则仅共享重采样/可安全共享的特征，不把不同 ID 和票数混在一起。无收益则不合并，标 deferred，不算未修 P0。

================================================================
09 B11：声学回放与真实复杂混音验收
================================================================
9.1 使用现有工具，不新增假模拟替代实际识别
src/bin/hearclear-check.rs 已支持 --score-multi、--pace realtime|offline、--interval、--mix、--mix-offset、--mix-gain、--mix-channel、--mix-lane；src/benchmark.rs::replay::replay 使用 Wav::read_all_views()，保留原始声道，输出 Replay、detections、score。先检查资源目录可用性、labels schema（MultiLabels、实例标签、coverage、时间范围）及现有真值格式，不自己编造不存在的命令参数。

现有命令示例（用实际路径/标签文件替换占位符）：
  cargo run --release --bin hearclear-check -- --score-multi --pace offline <GameSub目录> <实录.wav> <labels.json> zh-Hans
  cargo run --release --bin hearclear-check -- --score-multi --pace realtime <GameSub目录> <实录.wav> <labels.json> zh-Hans
  cargo run --release --bin hearclear-check -- --score-multi --pace realtime --mix <第二警频.wav> --mix-offset 1.0 --mix-gain 0.5 --mix-channel police --mix-lane second <GameSub目录> <第一警频.wav> <labels.json> zh-Hans

注意现有 --mix 的定义是给指定业务频道输入叠加第二条录音（channel_views）；适合双路单频道隔离测试，但不是一个真实游戏 MOD 的全频道共享混音。全频道联合验收必须预先生成一份混有音乐、电台、NPC、警频、环境噪声的 PCM WAV，再将完全相同的 WAV 喂给四个频道；不要按 channel 把声音人为分离后宣布复杂环境通过。需保留真实 stereo/多声道布局，不把 WAV 预先单声道化。
当前 Replay::Plan 没有独立 NPC mode 参数；如果工具无法切换两种模式，增加 --npc-mode precision|completion 或 test harness 配置传递，实际构造同生产运行模式，并输出 mode。该参数是建议新增，不能假装已有。类似地可增加诊断导出、same-capture version baseline 等选项。预期 ID 只用于评分，不传给 matcher。

9.2 数据准备
至少准备以下两类，数据必须记录来源及资源绑定，许可范围内使用本地游戏录音/已有原声：
A. 已知 ID 的参考音频混合（可控真值）：各频道干净参考、同一主路混入第二路、加真实环境底噪、加音乐或电台、不同声道相对音量和时移。以 RMS/有效语音段定义 SNR，避免 clipping；输出实际采样率、声道、混音比例、时间标签、随机种子和 WAV hash。不能根据当前算法是否识别出来筛掉难例。
B. 实际游戏连续录音：完整混音、人工标注所有可听清的目标 ID/字幕、起止时间、无法确认的片段、背景音乐/警笛/引擎等干扰、游戏设置、实际 wanted 状态及警情截图（如可用）。无法可靠标注的片段标 unknown，不强制视作 FP/FN。
当前附件只有日志及元数据，没有真实 WAV 或完整 GameSub 声学资源，所以本方案准备的 JSON 只能执行警情语义回放，不能声称已经完成声学准确率实验。开发者应在有资源的环境运行，缺失则明确 BLOCKED。

9.3 测试矩阵（最少，实际可扩大）
A01 音乐干净，重复副歌/重复位置；正确歌曲 ID 与歌词时轴。
A02 音乐被引擎/环境噪声遮盖，短时静音恢复。
A03 快速换歌、两车不同歌曲，正确切换与 stereo gate 恢复。
A04 电台干净新闻/口播/主持人；连续节目时钟。
A05 重复广告/片头/相似节目；独立全库身份与位置竞争。
A06 播客/音乐/电台混合，验证不会错频道、不会错误切换。
A07 目标媒体左右不平衡触发隐藏，后续平衡恢复；隐藏不停止识别。
A08 NPC 干净单句，电话，1秒级短句；首句延迟。
A09 NPC + 音乐遮盖：SNR +10/0/-5/-10 dB 分组，不要求所有极端组都达到同一召回。
A10 NPC + 引擎/警笛/环境声，弱音与局部视图救援。
A11 两名 NPC 连续接话及重叠，当前锁定时新说话人挑战。
A12 NPC 同音不同字幕/场景外相似音，文本共识、防误报。
A13 无 NPC 语音，仅背景音乐或环境音（负例）；Precision/Completion 分别评分，预测单列。
A14 警频干净单路及短句；序列确认、正确时间位置。
A15 单路警频 + 音乐/警笛/引擎；残差负例不得误生第二路。
A16 双路警频等音量、错开起始与高重叠。
A17 双路强弱差6/12dB，SNR分组；主路识别不因救援退化。
A18 双路同声学组变体、同 ID 不同实例、不同真实视图；去重与冲突处理。
A19 主路 A 结束、C 新主路、B 未结束；双路生命周期与事实提交。
A20 立体声 L/R 不同信号、相同声道、混音相消、mono/多声道输入（环境支持时）；视图计划和竞争。
A21 音频断流、采样率/布局变化、异步旧结果、游戏卡顿；旧候选污染0。
A22 四频道同一份真实混合录音（不是按 channel 分离）；并发任务、真实延迟、CPU、内存、gaps/late。
A23 人为注入后台慢任务、长期60分钟运行；队列容量、降级策略、内存上限。
A24 同一段声学确认输出送入真实警情语义链；逐实例对比 expected facts、card；不得重复/提前提交。

9.4 评分口径与结果表
按标注实例进行一对一身份及时间匹配，记录 TP、FP、FN；正确 ID 但位置错误单列；多路重复输出单列，不能一条真值被多次 TP。Precision=TP/(TP+FP)，Recall=TP/(TP+FN)，F1；首句检测延迟 P50/P95、最差值，确认时间与实际字幕展示时间分离。没有真值/分母为0则 N/A，不填0%或100%。NPC 预测单独评分。媒体识别/显示抑制分别统计。警频第二路 recall 只在真实存在第二路的样本上计算；residual req/nom/ver/pub 是路径指标，不是准确率。
性能：同机同资源同 WAV 同采样切片和模式，至少3次或可重复测量，记录 probe/search 的全量或抽样分布、队列等待、音频时钟落后、总 CPU、RSS、帧率/帧时间（游戏内）、cache 全局唯一请求、late/gaps。新旧版本分开记录并报告实验开关。
输出表每行一个样本+频道+模式+版本：audio_hash / label_version / truth_instances / TP / FP / FN / wrong_position / duplicate / predicted / suppressed / latency_p50/p95 / query_count / CPU / RSS / dropped / notes。聚合时不能把不同模式、不同 SNR 混成一个误导数字。

建议目标（不是实测承诺）：干净样本不退化；复杂样本召回争取提高5个百分点、FP 不增加；第二路真实召回改善且单路负例无虚假 partner；音乐电台维持已有性能；NPC 首句延迟和无效搜索下降；四频道 CPU 争取降低15%（相对 v2.18 必须先有同源基线，必要时修正目标）。P0 硬门禁是确定性状态污染、未确认事实提交、同实例重复发布、旧段结果发布、仍有效第二路被错误清除均为0。性能目标不能通过漏识别或关闭频道达成。未完成真值声学回放时，只能报告静态修复/逻辑验收，不能宣称准确率全面提升。

================================================================
10 开发批次、提交与验收门禁
================================================================
批次0：B10+C11/C12+B11 基础。确认运行版本与资源，保存当前基线日志与源码；将真实35条 fixture 纳入项目，跑语义链，生成失败复现及基准。现有生产逻辑先跑，不先改快照。声学资源缺失标 BLOCKED 并继续其他可执行批次。
批次1（警情 P0，用户目前明确看到错误）：C01/C02/C03/C06/C10。先修标题、方向、来源、车辆语义。真实 ID 的最小回归集和全序列重新执行，前后逐项对照；不碰声学识别参数。
批次2（警情 P0）：C04/C05。完善结束/新轮/晚到/重复/未知 wanted 的边界；保留结束 checkpoint；真实结束事件和 synthetic 注入都测试。无法读取真实游戏星级的接口为独立 blocker，不能假装已解决静默退出。修复可验证的现有边界问题。
批次3（识别 P0）：B06+B07 原子提交、双路独立生命周期、结果视图/实例绑定。复现 lane 丢失、错视图/晚结果、主路切换及两个路输出，使用实际声学/模拟调度回归。
批次4（识别 P0）：B01+B02+B03，NPC 分阶段诊断和受控参考峰救援。先跑两种模式真实样本基线，再改变候选准入，保留负例及消融结果。
批次5（识别 P0）：B04+B05，残差诊断和相邻偏移/Top-K 独立验证；B11 双路样本完整验收。先诊断0提名原因，再确定具体优化，不盲目降阈值。B08 按同源回放数据调整多视图/调度。
批次6（警情 P1）：C07/C08/C09，动态历史项收口、紧凑人物、追踪及警力文案、保留已有视觉设计。新增 TTL 是显式产品默认建议，独立可回退；不能把隐藏历史当成已退出通缉。Windows 截图/短视频核对字体、颜色、时间、两列和警频独立显示。
批次7：全量回归、同机实际游戏、长运行测试；B09 只有基准证明必要才另开分支。交付不等待 B09 大型重构。

每个批次必须提供：实际改动的函数/文件、基线失败复现、修复后的实际命令输出、相关快照/trace 前后、是否生产链路、未完成事项和限制。P0 修复尽量单独提交，不让大量样式改动掩盖语义问题。记录 Git commit 及构建版本；如果没有 Windows runner，至少真实 CI 结果和游戏画面验收状态单独列出。

建议命令（现有）：
  cargo fmt --check
  cargo check --locked
  cargo test --locked --lib
  cargo test --locked --all-targets
  cargo test --locked --lib police_status -- --nocapture
  cargo test --locked --lib radio -- --nocapture
  cargo run --release --bin hearclear-check -- --help
  按项目 .github/workflows/build-windows.yml 运行 Windows CI 和 release 构建。
新增实际回放测试入口后，提供可复制的专项执行命令（例如通过环境变量指向 metadata 路径，运行新命名的真实日志 replay 测试）；命令在目标环境验证后才写进交付文档。不能用 --ignored 跳过核心验收再宣称全部通过。

================================================================
11 最终交付物与验收报告（必须填真实结果）
================================================================
建议仓库文件：
  docs/recognition-police-v3-requirements.md  本整改方案
  tests/data/police_log_20261215.json          附件真实 Audio ID 夹具
  tests/data/police_expected.json             人工审核的期望断言
  tests/data/police_scenarios.json            虚拟时钟、边界及负例
  docs/recognition-police-v3-delivery.md       实际改动及结果
  artifacts/police_replay_before.jsonl        生产基线 trace
  artifacts/police_replay_after.jsonl         修改后 trace
  artifacts/acoustic_eval_baseline.json       真值回放基线
  artifacts/acoustic_eval_new.json            新版真值回放
  artifacts/overlay_validation/               Windows 截图或渲染检查结果
说明：大型录音/资源库不提交仓库，记录本地路径约定、版本、hash 和测试命令即可。

最终必须回答以下问题（不可用「已开发」代替结果）：
1. 35条真实日志中的 Audio ID 全部查到元数据了吗？有几条经配方/别名归并后产生事实、无事实、被拒绝？具体原因是什么？
2. L63 方向到底在哪一层被丢弃？修复后真实生产 Status 里是否存在向西？20秒过期是否仅隐藏方向？
3. L111、L130 的全局失去目视为什么过去显示警情动态？真实回放中的新标题是什么？L110、L127 的车辆作用域有无误升级？
4. L35、L142 经过配方最终是什么事实？是否正确区别 heat 和 terminal？原 raw effects 为空的情况是否已验证？
5. L68、L70 的 tracker 文案是否去重，是否没有凭空显示新定位？
6. 旧水警/追踪器在建议 TTL 结束是否收口，基础外貌/最后已知车辆是否仍保留？有没有真正可靠的警情结束证据？
7. 已确认第二路 B 在主路换成 C 时能否保持？旧的、错视图的残差 outcome 是否全部阻止？
8. NPC 两种模式真实录音各自召回和 FP 怎么样？是否有可解释的 reference rescue 成功路径？预测数有没有单独记录？
9. 55次旧残差请求零提名到底是没第二路、票数不足、对齐/资源、还是任务过期？真实有双路的受控样本和真实单路负例结果如何？
10. 音乐/电台原有性能及位置验证有没有退化？全频道同时运行的延迟、CPU 和内存如何？
11. 代码、测试、实际构建与运行日志版本是否一致？Windows 真实卡片样式是否符合要求？

报告表：任务编号 | 当前基线现象 | 真实复现方法 | 实际修改 | 生产路径 | 测试名/命令 | 基线结果 | 修复结果 | PASS/FAIL/BLOCKED/DEFERRED | 证据路径 | 剩余风险。
每一条 P0 的 PASS 必须有实际执行的对应证据。静态代码检查只能说明实现和潜在风险；模拟逻辑通过只能证明给定事件序列；音频回放通过只能证明标注样本；真实游戏截图与实时性能必须单独验证。不要把某个层级的通过自动推广成全部完成。

================================================================
12 本方案审查范围与限制
================================================================
已核查：最新 ZIP 主要 Rust 源码、项目 V2 交付记录；完整新旧日志计数；实际 schema=3 的警频元数据库；35条日志 Audio ID 对应的元数据；上游 NPC 同步文档及广播中混音/共享索引说明。已生成实际 JSON 回放输入，而不是虚构 ID。对作用域、heat 语义、静默结束、方向年龄、真实声学召回的未知信息均已明确区分。新增动态历史 TTL、Ended 后新轮开启策略、自然语言细节为本轮建议产品决策，可独立配置/回退；不声称它们是上游算法原样移植。
本环境没有 cargo/rustc 工具链、Windows MOD 运行环境、带真值的实际 WAV/完整声学资源，因此未独立执行 Rust 测试、生产 Catalog→Status 回放或真实游戏渲染。夹具中的时间为人工模拟值，旧卡面摘要不是正确答案。必须由开发者按第05、09章实际运行并提交结果，不能宣称本方案本身已修复代码。

本轮成功的定义：警情卡真实序列显示正确，事实来源、方向、阶段与警情周期无污染；NPC 与双路警频的识别问题有可重复的真值证据；已改善的音乐、电台性能保持。不要再依赖增加模块、增加版本号和无效快照来判断完成度。
