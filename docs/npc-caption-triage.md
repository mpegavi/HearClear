# 路人（NPC）不出字幕：实机排查清单

路人一句都不出字幕时，日志能直接告诉是哪一道门把它挡住的。这份清单按“先看哪一行、
看到什么就是什么病、怎么修”写成，照着走一遍就能定位，不用猜。

## 0. 先取到三样东西

1. **资源就绪行**（每个频道一条，频道打开时写一次）：

   ```
   npc resource ready (language=zh-Hans, version=..., references=<来源>)
   ```

   `references` 的取值与含义：

   | 取值 | 含义 | 正常吗 |
   | --- | --- | --- |
   | `sqlite` | 参考行直接查 NPC 指纹库（上游默认） | 正常 |
   | `track-postings` | 包里带了逐录音索引三件套 | 正常 |
   | `track-index` | 包里带了老的单文件逐轨索引 | 正常 |
   | `compact-transpose` | 紧凑索引，现场转置出参考行 | 正常 |
   | `none` | **这个包一条已知录音的参考行都给不出** | **病根** |

   `none` 时每个候选都会被判成「缺参考」丢掉，表现就是路人完全不出字幕，而日志里
   只会说“没有参考”。修法：换成带参考行的资源包（SQLite 指纹库，或带
   `*.track-postings.index.json` / `*.offsets.npy` / `*.packed.npy` 的包）。

2. **搜索侧准入行**（每 12 秒一条，在 `search_npc` 段里）：

   ```
   | search_npc gate nom 12 rej_fresh 0 rej_span 1 rej_hashes 2 rej_ends 3 rej_cov 1
     rej_age 0 rej_vol 4 rej_votes 0 rej_text 0 rescue elig 0 att 0 miss_ref 3 decoy 0
     align 0 age 0 view 0 ok 0 regular 0 ... rank top1 6 top2 2 margin 4 pos 1.234
     endpoints 3 scope 5 hits 12 ref_missing 3 ref_rows 41
   ```

3. **播放侧确认行**（`npc_gate` / `npc_rank` 段）：

   ```
   npc_gate nom 12 ... miss_ref 3 ... ok 0 regular 0 disp 0
   npc_rank top1 6 top2 2 margin 4 pos 1.234 endpoints 3 scope 5 hits 12
     ref_missing 3 ref_rows 41
   ```

## 1. 按顺序判

| 现象 | 结论 | 下一步 |
| --- | --- | --- |
| `references=none` | 资源库给不出参考行 | 换包；或确认紧凑索引的 `full_postings` 为真 |
| `ref_missing` 在涨、`ref_rows` 是 0 | 同上，而且确实卡在参考复核 | 同上 |
| `ref_missing` 在涨、`ref_rows` 也在涨 | 参考行取到了，但这一窗的录音没有对应参考 | 正常现象（错位候选被拒），看别的门 |
| `nom` = 0 | 整库查询根本没提名 | 看 `rej_vol` / `rej_hashes` / `rej_ends` / `rej_cov`：声音太脏或太短 |
| `nom` > 0、`ok` = 0、`rej_text` 在涨 | 提名有，但文字共识否决 | 检查 NPC 对话目录（`conversations`）与字幕文本是否装全 |
| `nom` > 0、`ok` = 0、`rej_votes` 在涨 | 票数不够 | 正常取舍；看 `top1`/`top2`/`margin` 判断是差一票还是差很多 |
| `scope` = 0 | 没有对话范围 | 对话目录缺失，投票被摊到整库，表现就是“差几票” |
| `hits` = 0 | 查询侧一个哈希都没落到库里 | 查询与索引不在同一个哈希空间（资源与引擎版本不匹配） |
| `ok` > 0、`disp` = 0 | 识别出来了但没显示 | 看 `display_suppressed`（媒体门抑制） |

## 2. 三个开关

- **模式**：Precision / Completion / Off。日志行 `npc mode` 会写当前模式。Off 时不识别。
- **补全模式额外首句探测**：设置界面「补全模式：额外首句探测（实验）」，对应
  `settings.json` 的 `npc_completion_startup`（默认关）。Precision 模式自带首句探测，
  不受这个开关影响。
- **警频快扫**（只影响警频）：环境变量 `HEARCLEAR_POLICE_FAST_SCAN=0` 退到
  250 ms/2 频谱起点，等同上游的 `GAMESUB_POLICE_FAST_SCAN=0`。

## 3. 离线对照

同一套资源可以在命令行里离线回放，用来区分“包的问题”和“现场声音的问题”：

```
cargo run --release --bin hearclear-check -- --score-multi <资源目录> <音频.wav> <labels.json>
cargo run --release --bin hearclear-check -- --manifest <manifest.json> --root <资源目录>
```

回放里加 `--npc-completion-startup true` 可以对照首句探测开关的差别；报告与 CSV
会记录开关值和回放策略（`--replay-policy deterministic|production`）。

## 4. 这份清单对应的代码位置

| 计数 | 位置 |
| --- | --- |
| `references=` | `library::Library::reference_source`，插件在频道就绪时打印 |
| `ref_rows` | `radio.rs` 的 `npc_reference_check` |
| `ref_missing` | 同上，取不到参考行时 |
| `nom` / `rej_*` / `ok` | `radio.rs` 的 `npc_gate` 准入统计 |
| `scope` / `hits` | 会话层（`stream_session`）与整库查询 |
