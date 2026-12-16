HearClear v2.33.0
警情卡显示逻辑检查与全链路日志追踪专项整改方案
基线：HearClear-main(5).zip / Cargo.toml 2.33.0
适用：DelusionFix / LARP Windows 游戏内 HUD

一、目标、范围和原则

本轮不是重新设计警情卡，而是对已有警情卡做正确性、时效性、稳定性和可追溯性收尾。保留纯文字卡面，不增加图标；保留最后一轮有效情报、按组件独立老化、局部高亮、标题时间、优先级裁剪以及“还有 N 条”的单页设计。警频字幕与警情事实寿命分离，不因字幕消失、重复朗读、短暂静音而刷新或清除事实。不新增游戏内存读取、不把实际通缉状态联动作为本轮必做项；wanted.rs 当前返回 None，未知不是零星。没有明确警情结束证据时不能伪造结束。

需要达到的排查能力：看到一条错误、缺失、重复或提前消失的卡面内容，能够沿同一条关联链定位到音频是否命中、候选是否接受、Metadata 是否存在、别名是否冲突、事实是否落库、为何被替换/拒绝、组件为何过期、标题为何选中、模型是否生成该行、排版是否折叠、画面是否成功提交。能够离线按事件重放同一警情；同时区分声学识别回放与警情语义回放，后者不能用于评估真实识别率。

本方案静态复核了实际 v2.33.0 源码及本地旧日志、35条回放夹具。以下分为“代码可确认”“存在风险待复现”“验收补测”三种。行号以该 ZIP 为准，后续改动以函数名定位。没有独立执行 Rust 编译、Windows 绘制及新版游戏实测；不得将下面的预期输出写成实测结果。交付文档报告803项测试通过，不替代本轮验收。

二、现有链路与日志缺口

多视图 PCM / 捕获时间 / WindowKey
    │
Fast / Rescue / Residual / Sequence / Stream
    │
独立声学验证、主路与第二路确认
    │
Police::observe（radio.rs:2542）
    │
Catalog::resolve（police_status.rs:431）/ 别名共有事实
    │
Status::observe / apply（2045—2103）/ 有界乱序重放
    │
Intelligence::apply / apply_fact / clear_fact / subject binding
    │
FactView / 组件时钟 / 标题状态裁决
    │
composer::compose / DisplayCard
    │
match_audio 每100ms构建卡面，提交 Hud.police
    │
CaptionWindow::card / CardLayout / draw_card_dim
    │
Surface::present / 最后成功上屏快照

现状：plugin/mod.rs:约876—950 的卡面每100ms重建，周期诊断首轮约4秒、后续每12秒输出一次 card_summary；摘要只包含标题和正文，没有主体、事实ID、布局、裁剪、颜色、绘制成功等证据。caption matched 日志以主显示字幕 Audio ID 变化作为触发，并不等于每条警频输入或两路字幕发生实例。radio.rs 中 R01—R06 新诊断计数已接入正式输出，但 trace 是最近一次样本，不是完整轨迹。record()（plugin/mod.rs:550—588）在全局锁下直接打开/写入文件，超过256KiB时保留最近64KiB并重写，多频道会话头已可恢复，但旧历史不可回查。仅把日志大小提高不能解决事件丢失和语义不可追踪。

三、专项整改任务（实际代码定位）

C01 [P0] 采集断流、声学段重置和警情轮次边界
代码可确认：plugin/mod.rs:789—795 对 discontinuity 或时间差超过0.15秒调用 stream.reset()；811—816 对持续超过250ms无包反复调用 stream.reset()，没有断流锁存。radio.rs:15023附近 Stream::reset 会清声学段和 status.forget()；短静音 reset_segment(Quiet) 已保留已确认字幕，不能与真实断流等同。radio.rs:14335—14339 的 FormatChange 调用声学重置而不直接 forget 事实。现有真实断流清事实是原设计，不应擅自改为永远保留跨采集会话的事实。
整改：增加 CaptureState=Active/GapPending/Disconnected（命名可适配现有结构），每段持续断流只发生一次完整重置；恢复首包才重新武装。区分短静音、短迟到、队列丢包、格式/布局变化、真实重连、用户停用等原因，记录 last_packet_end、arrival_gap_ms、packet_sequence、queue_drop_delta、before/after capture_epoch、acoustic_epoch、incident_epoch、facts_cleared、caption_cleared。保留原有0.15s/250ms阈值作为初始基线，先实测后调整，不得把阈值变化当作改造完成。采集空闲和断开期间的模型时钟策略需明确：有连续静音包仍以音频时间推进；无包且未确认断开不虚构新的观察时间；确认断开按既有策略清空并显示一次退场。格式变化是否清卡以是否为同一采集会话判定并测试，不一律清卡或保留。
验收：模拟连续2秒无包，单次完整 reset 和一次退场，不反复增加 epoch/产生幽灵行。短静音保持已有事实时间；恢复包不重复提交旧声学任务。频道关闭/重启、采集重连、格式变更、音频设备更换分别可追踪。

C02 [P0] Metadata 查找、别名交集、去重及输入身份
代码可确认：Status::observe 2053—2075 将90秒历史和同ID起点差<0.65s用一个提前返回处理；catalog 缺失或 resolve 返回 None 后仍把该ID记入 recent（真正 Err 会提前返回），与“failed lookup eligible”注释的含义不完全一致。Catalog::resolve 431—452 任一别名无有效报告时返回 None，事实以共有内容交集，不应随意放宽为并集。
整改：明确 LookupOutcome=Found/Empty/NoCatalog/UnknownAlias/UnsupportedCategory/Conflict/ReadError 等；查找失败是否可重试依据错误类型和资源 generation 决定。对暂态失败不登记为成功去重；永久无语义资产可按资源版本负缓存，避免每拍查库。对于 Found 但全部规则拒绝，记录 consumed_no_effect，而非识别失败。occurrence_id 使用 session+capture_epoch+实际录音/公共ID+onset 归并的稳定发生实例；lane、view、匹配路径作为来源属性，不用它们将同一发生实例重复入事实。去重日志含 matched_id、aliases、原始与估计 onset、位置、确认时间、duplicate_of、匹配时间误差。不同录音变体同一发生实例不重复；同一录音真正再次播报要允许进入。不要改变严格声学验证门槛。
验收：重复续验只产生一次有效报告；同一录音后续真实再次播报可刷新事实；Metadata 缺失、合法空报告、别名冲突与资源错误可分辨；模拟资源恢复/暂态错误后能够重新处理。所有拒绝理由可查。

C03 [P0] 乱序事实重放与结束/新轮隔离
代码：Status::apply 2078—2103 按 onset 插入、最多128条/90秒历史，回放 checkpoint；end_pursuit 2020附近对 stinger 设置 pursuit_boundary；Intelligence::apply 2446—2525 对 terminal 清场并保留结束摘要，下一条可靠新事件才开新轮。Fact::is_terminal 1954—1965 对全局 clear 与 standdown 的限定不同，wantedPhase 排除 future/possible 但未显式排除 historical，属于需用真实 Metadata 复现的语义边界，不直接宣布是误判。
整改：记录 report_arrived/accepted/rejected（too_old、duplicate、before_boundary、before_checkpoint、no_effect等）、replay_from、checkpoint_at、replayed_count、最终 before/after 状态差异。保留原始音频发生顺序、识别完成顺序和处理顺序；同一 onset 明确稳定 tie-break（根据上游语义规则及确定性，不依赖worker返回偶然顺序）。结束信号来源（明确结束播报、stinger、reset）分别记录；历史/疑似/未来及局部撤离不得自动解释为全局结束，若 Metadata 语义确实标明全局结束才接受。区分 terminal event 与 incident_id：当前 incident_epoch 使用 incident_start 时间格式化，结束时会改写起点；追踪时另保留稳定逻辑轮次 ID、显示 epoch 和 end_event_id，不能把结束摘要误计为新一轮。回放历史事实不是新的输入事件；只对最终状态差异输出 fact_delta，内部重放明细在 Debug/离线使用，避免重复上屏动画。
验收：A先发生B后发生、B先识别A后识别，结果与按时序输入一致；结束前迟到报告不复活旧情报；结束摘要不会被无关外貌/支援/疑似信息冲掉；可靠新轮清除旧主体与组件。超过128条、接近90秒边界、相同 onset、局部 clear、历史撤回均有测试。

C04 [P0] 字段、组件时间与标题时间的统一
代码可确认：police_status.rs:3648—3719 使用 keys::component_clock 计算各组件可见性。composer.rs:1988—2004 计算组件 next_temporal_change 时却使用 view.observed_at；2086—2119 时间变化候选使用 heading.last_report_at，而实际标题时间用 headline_at。更新载具颜色、原车型时间不变或标题状态早于最近通报时，下一次时间变化预约可能偏离实际语义。现有100ms周期重建会掩盖部分问题，不能直接认定现有画面一定延迟。
整改：由生命周期层统一生成每个事实/组件的 freshness、reference_at、next_transition_at，FactView传递给 composer，不再由 composer 使用通用 observed_at 反推。标题时间桶使用真实 headline_at；状态标题自己的新鲜/历史边界也纳入 next_change。事实值、observed_at、last_reported_at、last_changed_at、组件时钟分别记录。生命周期 override 的来源及生效规则也记录。按当前配置计算实际阈值，禁止复制一套硬编码定时器。对已隐藏组件保留 Debug 原因，不在画面恢复过期值。
验收：车型t=100、方向t=105、颜色t=120，分别计算真实期限；颜色更新不得刷新车型和方向，方向到期只隐藏方向。标题t=100、外貌补充t=125，标题时间仍从100起算；历史措辞、时间桶跳动在无新警频时发生，语义上屏变化时间与规则一致。覆盖 threshold-1ms、threshold、threshold+1ms；测试 override 与默认规则。

C05 [P0] 标题状态、情报确定性及来源范围
代码：status_context 2241附近；composer::heading 2195—2345 已按可靠状态时间、作用域、新鲜度裁决，Heat/Visual/Pursuit/Loss 同时刻有优先级；保留这套规则。需要特别检查 stale search 分支2291—2293返回通用 heading（使用 last_report_at），可能将不相关的最近通报用作旧搜索标题时间。不要仅凭中文关键词生成状态。
整改：记录 title_candidates（fact_id、状态、source、scope、certainty、time_scope、freshness、observed_at）、eligible/reject_reason、winner、rule_id、headline_at、last_effective_report_at。确保状态相关的时间由实际获胜事实贡献；组合标题使用参与事实中定义好的参考时刻，不使用无关报告时间。区分目视/转述/疑似，失去目视全局与单单位/载具，命令/计划与执行，历史与当前，重大事件不能抢占不相关状态。
验收：旧追捕+新目视；失去目视+请求搜寻；执行搜寻；重新目视；旧搜索+新衣着补充；区域警戒有/无有效特征；局部跟丢、未来命令、疑似发现、历史通报；追捕结束及新一轮。逐步输出标题、时间、颜色及依据。

C06 [P1] 事实归属、字段冲突、颜色映射和无效内容
代码：Intelligence::apply_fact 2654附近对位置拆分、微地点、警力单位、第三嫌犯、未归属追踪器有过滤；bind_anonymous/bind_subject、clear_fact、scope.rs、keys.rs 管理作用域；composer.rs:1198/1739 已调用 resolve_color(label,key)，不要重复移植旧版颜色修复。
整改：建立事实决策日志及抑制原因：subject_unknown、scope_mismatch、conflicting_alias、unsupported_value、micro_location、non_support_unit、duplicate、historical_only、blocked_downgrade、unknown_enum、no_renderable_payload。记录主体由未归属绑定到具体人物的前后ID与依据；合并前后组件值、时间、修订号。保留来源确定性，不把转述持械写成确认持械，不把未知值强行翻译成已知值。对颜色、衣服、车辆类别/型号、地点、单位等实际资源做枚举覆盖扫描，未知颜色优先尝试合法 key，无法翻译则按当前保守策略显示/省略并记录，不输出混乱英文。多个主体不随意串行归并。
验收：单人、双人、未归属人物、第三嫌犯标志、载具更换、衣物部位、追踪器/部署单独撤回；只报告颜色不改车型；同一车颜色名称重复不拼两遍；缺 Metadata/未知字段不产生空标题或空块。旧值被替换而非追加重复行。

C07 [P1] 语义变化、老化、时间桶和局部高亮
代码可确认：display_model.rs:298—336 semantic_signature 从可见 spans 收集事实引用；一条事实最后一个可见组件过期后会从签名消失，即使原始事实未被新报告改写，也可能被判 content_changed。composer.rs:2092—2102 标题固定 id/revision、无 fact_refs；overlay.rs:2836—2867 fragment_key 退回 span ID 时，标题文字切换未必得到独立新高亮。overlay.rs:约570—690 的到货时间更新与内容/可见/时间签名绑定，重复模型快照仅 built_at 改变时，到货时间并不总更新；存在提前触发冗余重绘的风险。
整改：区分 effective_fact_revision（输入事实真实增删改）、projection_signature（可见内容与老化）、temporal_signature、layout_signature、animation_revision。保留稳定事实与组件身份，按真正的新增/改写决定高亮，不因旧事实自然隐藏重放其他片段。标题更新绑定获胜状态的稳定身份及真实语义变更；自然历史化不当新状态通报。用 model_seq/built_at 跟踪模型真正到达时间，next_change 仅用于请求重新取模型或调度，旧模型重复绘制不能假装时间已推进。按需重绘、失败重试、动画终态提交都保留。
验收：单次颜色改动只高亮该组件；重复报告同内容不高亮，时间刷新只刷新时间；事实过期隐藏不重播其它动画；换轮不保留旧 ghost；标题变化是否高亮按真实语义事件判定；静止卡片动画完成后不持续重绘。模拟100ms模型延迟、绘制失败和恢复，最终模型与实际提交快照一致。

C08 [P0] 卡面模型与实际绘制结果分离追踪，修复裁剪及残影
代码可确认：overlay.rs:3261—3285 先计算逻辑情报组选取行；draw_card_dim:3680—3695 在检查最终 end<=top 之前就记录 out_rows，且 y 使用加 block separator 之前的 top；3734—3768 实际绘制可能被 end=min(limit) 截断，3774—3789 幽灵行按旧 y 叠加绘制。存在将未实际绘制/不完整行记录为已上屏，以及残影坐标偏移的风险。CardLayout::groups 按相邻视觉行的逻辑身份分组；双列人像应确认每个主体逻辑情报计数，不把双列视觉行数量当成情报数。高度限制、标题字重和各块独立标签列宽已经修复，应回归而非重写。
整改：输出明确的 LayoutDecision，含逻辑行/视觉行映射、priority、每行实际边界、文字测量宽高、最终可绘制 rect、visible/hidden logical_ids、folded_count。按实际选中顺序重新计算分隔线及首行标签空间，保证整条逻辑情报在剩余高度内完整显示。只有实际绘制完成且 Surface::present 成功才提交 presented_rows；保存真实 top/end/rect。区分语义删除（允许220ms幽灵淡出）、由于容量被折叠（不应作为撤销情报重放幽灵）、因为字体/宽度变化重排（不能产生旧位重复），限制幽灵区域不得盖住新的有效文字和 footer。当前无分页策略保留，不引入自动翻页。若最高优先级单条也放不下，明确记录 layout_oversize 与降级/隐藏原因，不能显示半截并称成功。
验收：1080p/1440p/4K、不同字号/宽度/位置/DPI、超长中文地点和型号、1/2/3个显示主体、行内时间列、空块、长词换行、多个优先级、卡片靠屏幕边缘。1440p 默认高度限制沿用现代码（实际配置可改变）。检查无重复、无缺字、无越界、折叠数=真实未呈现逻辑情报数；高优先级信息不被低优先级挤掉；绘制失败不更新成功快照。提供实际 Surface/Windows 截图，不能用文本模拟代替截图。

C09 [P1] 设置及旧显示路径清理检查
代码：Status::card 为测试旧链；生产 police_display 使用 DisplayCard；wanted.rs 注释与新持久显示策略不完全一致；set_idle_seconds 仍被每拍下发，draw_card_dim 参数 _review_window 没有参与绘制（overlay.rs:3606）。
整改：明确区分警频字幕阅读时间、卡片事实 TTL 和布局设置。检查警情卡旧“停留/翻页时长”设置是否仍有有效生产行为；若已废弃，更新说明/界面或保留兼容字段但不宣称生效，不擅自恢复整卡30秒退场。记录实际生效配置、配置 hash、字体、缩放、透明度、卡片宽高上限、字幕 offset、生命周期覆盖来源。调整字幕 offset 不改变事实时间。星级读取不可用记录 unknown，不显示虚构星级。旧测试 Card 模型不能替代 DisplayCard 验收。

四、全链路事件日志设计（本轮核心交付）

建议保留现有 hearclear.log 人类可读日志及12秒 diagnostics，新增独立结构化 hearclear-trace.jsonl，不以替换既有字段为代价。Normal 为低开销事件模式；Debug 可选开启完整候选、事实及排版追踪；可按 channel / event category 过滤，默认关注 Police，同时其他三频道保留识别成功、失败统计、耗时与资源状态。Replay 模式可导出确定性的事件流，关闭非必要动画采样并用可控时间。不要每帧打印所有候选或卡片，也不要自动录制/输出 PCM。可选测试采集原始多声道 WAV 必须显式开启，记录与 trace 的映射及本地文件 hash。

4.1 公共事件信封（建议 schema_version=1）
每条 JSON 一行，UTF-8。事件至少包含：
  event_seq（全局记录顺序）；producer_seq（线程局部顺序）；event_type；level；session_id；build_sha；channel；monotonic_ms；utc_time（便于跨日志定位）；audio_time（没有则 null）；capture_epoch；acoustic_epoch；layout_id。
关联键按事件适用情况写入：window_key、task_id、candidate_id、occurrence_id、report_id、incident_id、display_epoch、fact_id、component_id、model_seq、present_seq。
说明：事件序号只能代表记录/入队顺序，不能替代音频发生时间。音频 onset、observed_at、confirmed_at、capture_end、report applied_at、model_built_at、present_monotonic 分开；使用同一采集时钟域算识别延迟；墙钟和音频秒不能直接混算。不能将 null 填0。后台任务保留自己的原始窗口/声道，不使用消费窗口覆盖；确认后的候选使用原始 source/evidence 贯通。重复报告、重放事实和模型定时重建不分配新的 occurrence_id。

4.2 事件表（N=Normal必记；D=Debug详细）
编号 事件名                     模式     字段与排查用途
L01 session.start/config        N        version、sha、PID(本地)、资源路径或匿名标识、实际采样率/物理ch/mask、有效视图名及数量、资源版本/hash/数据库 user_version、参考索引类型、频谱/波形可用性、各频道模式、预算、设置hash。首个真实音频包后更新；不能把默认值当实测。
L02 capture.gap/reset/resume    N        packet_seq、旧/新epoch、arrival_gap、audio_gap、丢包、实际视图布局、reason、是否清声学/字幕/事实，异常边沿一次。
L03 capture.health              N        周期各声道 RMS/peak、采样率、实际接收帧数、late/gap/drop、队列深度与高水位；不打印原始声音。
L04 search.task                 D        submit/start/finish/consume/cancel、kind、worker、stage、window、view、queue_ms/compute_ms/e2e_ms、deadline、结算原因、partial/not_run、candidate_count。旧epoch被拒绝原因必须记录。
L05 search.candidate            D        各来源独立候选物理ID、canonical_id、pos、votes、runner_votes、margin、unique_hashes、span、fresh_ends、age、stage、rank、原证据窗；保留 bounded top-K 及 omitted_count。不能把跨阶段票数当单候选证据。
L06 sequence.hypothesis         D        hypothesis_id、发生时间、来源ViewId、实际验证ViewId、时间块、正证/遮盖/反证、位置修正、hash_count、确认状态、联合验证结果；对照上游时定位声道错配。
L07 verify.result               D        verify_id、candidate_id、reference_kind（waveform/spectral/landmark/sequence等）、review_view、review_window、独立相关度、诱饵比较、overlap、threshold、result/reason、duration_us、budget_before/after。残差消除相关度与候选确认相关度分开。
L08 recognition.accept/reject   N/D      主/第二路，真实接受时刻、track/audio_id、pos、onset、source、view、verification、occurrence_id、拒绝原因。Normal记录接受及关键错误，Debug记录逐候选拒绝；首句、续验、备选切换可区分。
L09 lane.state                  N        start/confirmed/coast/recover/replaced/end/budget_skipped、lane_id、own_view、recording_end、last_verified_at、字幕有效期限、reason。没有新证据不刷新原时间；静音不能产生新字幕；两路分别记录。
L10 caption.present             N        cue_id、occurrence_id、lane、实际文本（游戏字幕）、start/update/end、offset、raw/visible时间、show_until、是否reading_hold、是否进HUD feed。相同ID不同发生实例不吞；字幕输出不等于警情事实输入。
L11 police.report               N        report_id、occurrence_id、audio_id、aliases、metadata_version、resolve_outcome、共有事实数、terminal、onset、confirm_at、dedup/too_old/no_effect等。Debug附原始 Metadata 字段及正规化 facts，不能从中文反推。
L12 police.fact_delta           N        report_id、fact_key、subject、slot、operation、reason、before/after values、三个时间、source/certainty/time_scope、revision；记录 ADD/UPDATE/RECONFIRM/IGNORE/CLEAR/BIND，重放只输出最终变化。
L13 police.lifecycle            N        fact_id/component_id、rule_id、reference_at、fresh_until/stale_at/hide_at（无期限=null）、from/to、observed_at、reason。只在实际状态改变时记录，不每100ms重复。
L14 police.heading              N        title、tone、headline_at、last_effective_report_at、winner、winner_fact_ids、rule_id、incident_id；Debug追加所有候选与未选原因。
L15 police.incident             N        open/end/reset、原新 incident_id/display_epoch、reason、boundary、trigger_report_id、是否保留结束摘要、已清事实数、阻止旧报次数。
L16 card.model                  N        model_seq、built_at、incident、标题、时间、blocks及逻辑行文本/ID、事实引用、语义与可见/时间/布局签名、next_change_at、触发原因。新语义、历史化、折叠前模型结构变化输出完整快照；单纯时间桶变化可轻量 delta 并按周期校验。
L17 card.projection             D        每个 fact/component 是否生成 span/line、过滤原因、tone、freshness、certainty、semantic/component_revision；关联模型行ID。区分事实不存在和有事实但不显示。
L18 card.layout                 D        model_seq、viewport/DPI/font/实际 bounds/max height、逻辑组数、测量耗时、selected_ids、folded_ids/count、rect、换行数、label column、oversize/裁剪理由。布局签名变化或异常时输出。
L19 card.render                 N/D      model_seq、attempt_id、present_seq、outcome=Presented/Skipped/Hidden/Failed、dirty_reasons、animation_pending、target/actual height、measure/draw/present耗时、Win32错误（存在时）、actual_visible_ids、folded_count、snapshot_hash。Normal 只记内容/可见性变化和失败，Debug记关键尝试及聚合；仅 Presented 表示上屏。
L20 card.animation              D        span_id/component、animation_reason、start/end、ghost_row_id、old/new rect、是否语义删除、终态提交结果；不逐帧记亮度。
L21 perf.window                 N/D      窗口总耗时、主路/续验/候选/联合拟合/Sequence实际耗时、budget_spent、overrun、skipped理由；线程及进程CPU（可采时）、RSS/工作集、游戏帧时间（仅真实接口可得，缺失null）；日志自身CPU/队列/字节/写入延迟。
L22 trace.health/rotate         N        seq_range、segments、bytes、dropped_by_type、queue_highwater、writer_errors、trace_complete、archive/start/end、资源配置快照版本。丢事件必须显式标记，不得宣称完整。

4.3 样例（全部为设计示意，不是新版实机记录）
为简洁省略部分公共字段。实现时按完整 schema 输出。
{"event_seq":101,"event_type":"recognition.accept","session_id":"demo-01","audio_time":102.2,"occurrence_id":"occ-01","lane":"partner","view":"FR","audio_id":"demo-A","onset":100.0,"position":2.2,"source":"rescue","verification":"waveform"}
{"event_seq":102,"event_type":"police.report","occurrence_id":"occ-01","report_id":"rep-01","lookup":"found","aliases":["demo-A"],"onset":100.0,"accepted":true}
{"event_seq":103,"event_type":"police.fact_delta","report_id":"rep-01","incident_id":"incident-01","fact_id":"mobility:vehicle:subject-a","op":"ADD","component":"color","after":"黑色","observed_at":100.0,"last_reported_at":100.0,"last_changed_at":100.0,"reason":"accepted_report"}
{"event_seq":104,"event_type":"card.model","incident_id":"incident-01","model_seq":7,"built_at":102.3,"heading":"警方发现目标","line_ids":["vehicle-01"],"lines":["黑色超级跑车"],"reason":"fact_delta"}
{"event_seq":105,"event_type":"card.layout","model_seq":7,"selected_ids":["vehicle-01"],"folded_ids":[],"folded_count":0}
{"event_seq":106,"event_type":"card.render","model_seq":7,"outcome":"Presented","present_seq":3,"actual_visible_ids":["vehicle-01"]}

同一条事实没有上屏时，日志可能停在 L08（未确认）、L11（无元数据）、L12（作用域拒绝）、L13（到期）、L17（未生成有效文本）、L18（被折叠）或 L19（绘制失败）。这是需要实现的完整定位能力，而不是要求每条事实一定显示。

五、日志输出架构与性能控制

不建议在现有 record() 同步全局锁基础上直接增加大量写盘。新增独立 TraceSink（建议 src/diagnostics/trace.rs 或项目适合位置），有限容量、非阻塞入队、后台单 writer 批量序列化/写盘。事件构造应尽量轻量；Debug 关闭时不做候选列表复制、JSON 格式化、资源哈希或卡面全量快照。不可持有 HUD mutex、声学资源锁或 scheduler 锁做磁盘 I/O。每个 worker 输出真实本地 task/window 上下文，writer 只记录不改变算法结果。保留已有文本日志格式；有条件可统一 writer，但先保证兼容。

初始建议配置（不是已测数据）：
  trace_mode: normal | debug | off（normal默认；off只关闭新增追踪）
  trace_channels: police（Debug可选择music/radio/npc/all）
  trace_max_segment_mib: 10（Debug高负载可配置20）
  trace_archive_count: 3（另有当前文件，即默认最多约40MiB）
  trace_queue_capacity: 4096 events（结合单事件最大字节限制，额外总字节上限8MiB）
  trace_batch_size: 64 或200ms批量刷新
  trace_max_event_bytes: 64KiB；完整快照超限分片，带 snapshot_id、part_index、parts；不能静默截断JSON。
  trace_candidate_top_k: 8（仅日志显示，不能更改实际算法候选上限）
  trace_summary_interval_sec: 12

Normal 关键事件与 Debug 高频事件使用不同队列/预留容量；队列满优先丢 Debug 可采样事件，关键事件丢失必须累计并在下一可写时输出 trace.loss。不要通过阻塞识别来保证“零丢失”。若 Debug 30分钟仍出现丢事件，应调整日志采样或容量并复测，不能从不完整流推导完整历史。轮转按文件大小 rename/archive，连续 event_seq 与 session_id；每段保留 schema、header、资源/配置及起始快照引用，明确可回放区间。磁盘满、目录无权限、logger线程异常不能导致游戏插件崩溃；记录错误计数并退化，退出时有界flush。正常运行不自动上传日志；路径、机器信息按需要最小化。

性能建议目标：同一段固定 PCM、同一资源与配置下，对 off / normal / debug 做至少3次重复测试；Normal 相对 off 的识别线程 p95耗时增量目标≤5%且≤2ms（小样本需报告实际值），Debug目标≤10%且≤5ms；日志入队 p95≤0.2ms，正常测试0关键事件丢失，内存和磁盘受限。目标未达标应报告原因和真实结果，不将其当作已经测出的性能。真实游戏另测帧时间 p50/p95/p99、音频 late/gaps、CPU/RSS；不能将合成测试当作实机。

六、回放与测试验收

6.1 基线材料（当前已有）
  HearClear_真实警频日志回放夹具_v1.json：35条来自旧 hearclear.log 的已匹配音频记录，模拟间隔不能当真实时序。
  hearclear-82b7e32f6bec.log：以下16条主显示字幕匹配记录（真实日志行号）；不是完整警频事件，更不包含全部第二路。
    L001 audio_6849d000_107dc9fe
    L002 audio_d969a000_09a3983c
    L003 audio_935f2000_09a112a8
    L020 audio_573f9d000_0dc3fbd9
    L021 audio_df9de000_00a4a372
    L034 audio_dcbb1000_1537722c
    L097 audio_3ffccc000_10896339
    L107 audio_58f408000_0dc3fbd9
    L110 audio_58f408000_0b82a64e
    L112 audio_3ffccc000_0cb24034
    L120 audio_669422000_0fa0515b
    L130 audio_66be6b000_124144e1
    L132 audio_93d1c000_192a22fd
    L135 audio_70d09000_0a6de72b
    L145 audio_71c48000_111a55b6
    L149 audio_d78d6000_0bbc43de
  police-metadata.sqlite.zst：原始 Metadata 资源本地存在，应由开发端实际解压并校验版本/hash。不得把旧夹具 reviewed_effects_raw 直接作为生产 Report。
  ZIP 内 artifacts/police_replay_before.jsonl、police_replay_after.jsonl、police_replay_readable.txt、v6/police_card_cases.txt：历史交付材料，只用于基线参考，不能直接当 v2.33.0 新回放结果。

回放要求：对35+16条记录分别调用真实 Catalog::resolve、Status::observe、Status::display_card；输出每条报告的接受与拒绝、事实差异、各组件生命周期、标题/时间及完整卡面。旧日志缺少准确 onset、别名、全量输入与初始状态，人工安排时间必须标注 synthetic_timing=true；旧日志显示内容不是金标准。对于新版 JSONL，提供基于同一生产逻辑的 replay CLI（例如现有 benchmark/测试入口扩展，不要求另造识别器），从明确初始状态或带版本的完整 checkpoint 恢复。直接使用采集时间驱动；如果初始快照、关键事件或资源版本缺失，结果标为 partial/blocked。重放过程中将模型快照与日志中的模型签名/文本逐步比较，Windows绘制以同一字体/布局实测。声学回放另用真实多声道 WAV，不能用 Audio ID 直接输入后声称识别率提升。

6.2 生产逻辑测试矩阵（至少以下28组；允许参数化）
T01 同一录音重复续验，发生实例只产生一次有效事实。
T02 同一录音真正再次播报，正确更新通报时间。
T03 Metadata 缺失/暂态错误/合法空报告/别名共有事实及冲突。
T04 晚到报告不回滚较新状态；正常顺序与乱序最终结果一致。
T05 结束前迟到报告、历史/未来/疑似撤回、局部撤回。
T06 结束摘要持续保留、无关播报不复活、新可靠事件开启新轮。
T07 单次2秒断流，只发生一次完整 reset；恢复首包正常。
T08 短静音、队列短迟到、格式变更分别处理，不混同真实结束。
T09 颜色独立更新，车型不变且不刷新旧车型时钟。
T10 方向/瞬时动作过期，载具及外貌仍保留。
T11 位置槽位区分事发地、已知、最后已知、疑似目的地、移动方向。
T12 标题独立时间：新衣物/支援不刷新旧追捕/搜索标题。
T13 标题状态顺序：目视、失去目视、请求搜寻、正在搜寻、重新目视。
T14 区域警戒目标特征已知/未知；局部跟丢不升级全局状态。
T15 威胁确认/疑似/转述/历史及颜色语气不互相替代。
T16 单人、双人、未归属、第三嫌犯标志；匿名归属不串人。
T17 追踪器、支援、单位已到场后收到新增请求、单位撤离、重大事件。
T18 未知枚举、混合颜色key/label、未知字段、空块，无重复空行。
T19 实际生命周期规则 threshold±1ms、独立组件时钟、JSON override。
T20 重复报告不高亮、自然老化不高亮、只高亮改变的片段、标题真实变更。
T21 100ms模型更新延迟、下一时间变化调度、静止卡片低重绘。
T22 渲染失败/Skipped/Hidden/Presented/终态帧，成功快照一致。
T23 长中文/字重/标签列/时间列/单人双人布局和多分辨率。
T24 超高卡片、优先级、整条裁剪、footer真实计数、动画高度过渡。
T25 语义删除、折叠、布局变更区别；ghost不覆盖新行；跨轮无残影。
T26 两路警频各自字幕生命周期、断证恢复与事实输入分离；同一发生实例不双写事实。
T27 trace轮转/队列满/磁盘错误/关闭Debug，日志不阻塞识别且丢失可知。
T28 完整 JSONL 关联链回放、含资源版本及checkpoint；重复运行模型输出一致。

所有测试必须进入实际生产函数或真实生产函数的可控适配入口。禁止只造 DisplayCard 文本期望后自行打印“测试成功”。测试分类：unit、production-path synthetic、metadata replay、real audio replay、Windows render/live；分别汇总。保留已有R01—R07、旧警情卡、音乐电台及NPC回归用例，不能为了新断言修改旧测试含义。Windows 渲染必须验证实际像素/测量边界、截图与呈现成功状态；macOS/Linux 编译或模型快照不替代 Windows。

6.3 卡面文本检查示意（非实测，具体时间以当前规则及输入为准）
阶段A：位置、车型、方向、人物刚收到
  标题：目视追捕 [当前状态的时间]
  现场：事发地点 / 黑色超级跑车 / 向北行驶
  人物：男性 / 已通报的外貌及衣着
阶段B：只收到颜色修正及失去目视
  标题：失去目视 [失去目视时间]
  现场：保留车型、替换颜色；旧方向按自身时钟到期
  人物：原外貌保持；无新增事实不重播高亮
阶段C：经过历史化阈值
  标题：上次通报：失去目视（示意措辞，以生产组合器规则为准）
  现场：最后已知载具及地点；过期的方向不显示
  人物：历史化衣物/威胁；不把旧转述升级为确认
阶段D：明确结束播报或已识别的结束信号
  标题：追捕已结束
  不残留上一轮活动情报；摘要保持到下一轮可靠事件。

验收实际输出每一步应同时提供：Report输入、FactView、DisplayCard、布局取舍、真正presented行、截图或Windows渲染证据。仅有“card存在、rows>0、无panic”不算显示正确性验收。

七、实施顺序和交付物

第一批（必须先完成）：L01/L02/L08—L16/L19/L22 的可关联事件链与异步日志 writer；C01—C05、C08 的最小修复和生产测试。先用现有代码跑一次基线，保存旧行为证据，再改，避免丢失比较基础。C08 优先确保真正上屏的行能追踪，不需要重做布局。
第二批：L04—L07、L17—L21 完整 Debug；C06/C07/C09，旧35+16条真实ID回放，补上28组测试。结合识别侧 S01/S02/S03 专项修复，不能让日志替代算法整改。
第三批：Windows实机（至少30分钟连续运行、1440p为主，并覆盖1080p与4K），三种日志模式性能对照，正常/断流/复杂混音/双路/长卡片截图。实际测试条件中没有真实素材或游戏环境的项目标 BLOCKED，不假造图、数据或日志。

交付文件建议（仓库相对路径，可适配已有目录）：
  docs/police-card-trace-requirements.md（本方案转存）
  docs/police-card-trace-delivery.md（每项状态、代码位置、测试证据、剩余阻塞）
  docs/trace-schema-v1.md（字段、单位、时钟、枚举、示例）
  artifacts/card-trace/baseline/（旧版输入、模型/日志）
  artifacts/card-trace/after/（新版本实际 JSONL、可读卡面及事实差异）
  artifacts/card-trace/replay_cases.jsonl（输入及期望依据）
  artifacts/card-trace/replay_result.jsonl（真实生产执行结果）
  artifacts/card-trace/coverage.csv（事件覆盖、关联键缺失及拒绝原因覆盖）
  artifacts/card-trace/performance.csv（off/normal/debug三组真实统计）
  artifacts/card-trace/screenshots/（真实 Windows 图，带对应 model_seq/present_seq）
  artifacts/card-trace/test_summary.json（通过/失败/未跑/阻塞、运行命令、版本、资源hash）

八、最终验收口径

A. 任何一次 Normal 下的有效警频输入，能追到对应 report_id，明确接受、重复、无语义或拒绝；接受事实能追到 card.model，再追到实际 present 或合法抑制/裁剪原因。Debug 可从候选查到原始声道、窗口、验证及预算原因。目标：受控测试完整关联率100%，0未知原因丢事实；实机有 dropped 必须标出可回放缺口。
B. 组件寿命、标题时钟及新轮隔离符合规则；时间边界单元测试精确到1ms输入，连续实时模型在正常负载下建议≤200ms完成应有的显示更新（动画完成单独计时）。短静音不清警情，真实断流只一次重置；旧报告不污染新轮。
C. 单/双人物、中文长行、超高布局、历史信息、无图标卡片无可见重复/半行/标题切字；folded_count 与真实未显示逻辑行一致；渲染失败不提交虚假成功快照。
D. 现有12秒周期统计继续可用，新增日志有明确时间戳及实际资源、声道信息；Normal低开销、有界日志，Debug可完整分析而不每帧刷屏；性能目标按第五章实测，不擅自扩大识别预算。
E. 提交前运行 cargo fmt --check、cargo check --all-targets --locked、cargo test --locked -- --test-threads=1，并进行Windows CI及实际运行测试（有条件时）。记录真实命令/结果；不能以报告测试数量代替本方案专项证据。

本轮完成标准：能准确说明“这条警频为什么被识别/没识别，这项事实为什么进入/没进入卡片，什么时候过期，以及玩家最终到底看到了什么”。不为增加测试数量而无限扩展改造，不改变现有卡片的产品定位与基础指纹算法。
