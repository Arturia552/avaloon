# 协调员用量与回归对比

适用于已迁移到当前工作台结构的数据库，旧会话可直接读取。用 SQLite 3.38+ 且启用 JSON 支持的命令行，在仓库根目录读取 [coordinator-usage.sql](coordinator-usage.sql)。把路径换成设置中显示的数据目录，或实验使用的 `WORKBENCH_STATE`。脚本依次输出用量分组、逐轮调用和会话内的任务动作三组只读结果。

```powershell
$db = Join-Path $env:WORKBENCH_STATE 'workbench.sqlite'
sqlite3 -readonly -header -csv $db ".read docs/coordinator-usage.sql"
```

使用静态副本时应在工作台关闭后复制完整数据库，避免遗漏 WAL 中的记录。旧版数据库缺少的调用明细无法补算。

## 按会话核查协作

第二组用 `requirement` 选会话，用 `attempt` 选分析轮次。升级从入队到结束原地更新同一条 `board_escalation`，`escalation_id` 是时间线行 ID。排队或跳过可能没有 attempt。会话列在各行重复显示，每个会话只取一次。

| 核查项 | 逐轮查询与 /retrospective 的 boardMetrics |
| --- | --- |
| 实际调用 | `calls` 优先数本轮无任务归属的 `coordinator_call`，没有明细才取最后一条 `coordinator_analysis.calls`，均无则未知。包含只有明细的中断轮次。已知合计为 `session_calls` / `coordinatorCallCount`，其中升级调用为 `escalation_calls` / `escalations.callCount`。SQL 无已知值时合计为空，接口累加器从 0 开始。 |
| 自动升级 | `escalations.byStatus` 包含全部状态。`started` 为 1 的行计入 `escalations_started` / `escalations.started`，包括 running、completed、failed、cancelled。queued、skipped 不计。`escalations.withCalls` 只计有调用的升级轮次，`unknownCallCountAttempts` 计调用次数未知的启动轮次。 |
| 升级原因 | 已启动轮次按 `trigger` 和 `post_kind` 分别进入 `escalations.byTrigger` 和 `byPostKind`。常规含 mention、circuit_breaker。Watchdog L2 的实际启动数看 `l2_started` / `byTrigger.watchdog_l2`，检测次数另见 `watchdogMetrics.byLevel.L2`。同一问题排队中提升为 L2 只算一次。 |
| 裁决结果 | 仅 completed 分类。`resolution` 对应 `escalations.noop`、`effective`、`unknownResult`。noop 是静默结束，仍可能消耗调用。有效裁决指实际发帖的 reply 或已提交的 intervene、supplement、execute、plan、clarify，不代表问题已解决。缺少结果证据记 unknown。 |

核查普通交接时，筛选 `started = 1` 且 `trigger = 'mention'`，按 `post_id` 和 `post_kind` 查原帖。当前规则只允许显式提及 lead 或 coordinator 的 question、blocker。handoff、status、notice、answer、request 均不应出现。新记录保存 `postKind` 快照。旧记录只关联本会话本次迁入后的帖号，迁入历史的帖号及消息号可能已重排。

核查确认消息时，用第三组的 `origin` 定位返工来源，再在第二组比对 `wake_source`、`woken_task` 和 `rework = 1`。自动返工必须关联同一 attempt 的 intervene 和对应 target。自动升级的 `sourceMessage` 只是消息水位，查询保留空值。用户定向指令可按 `source_message` 核对。普通回复、发帖和下游失效均不单独计为返工。没有动作明细的历史记录无法归因到某条确认消息。

第三组按会话和来源汇总。可用以下查询追踪具体动作，不读取正文。

```sql
SELECT requirement, id, at, task, attempt, event->>'$.kind' AS action,
       coalesce(event->>'$.source', event->>'$.reason', 'unknown') AS origin,
       event->>'$.postId' AS post_id, event->>'$.analysisAttempt' AS analysis_attempt,
       event->>'$.sourceMessage' AS source_message, event->>'$.rework' AS rework
FROM timeline WHERE event->>'$.kind' IN ('board_resume','board_wake')
ORDER BY requirement, id;
```

- `resumeCount` / `resumesByReason` 统计收尾时转入等待续跑的次数。pending_post 表示存在需处理的帖子，sleep_aborted 表示提交休眠时登记失效。有触发帖时记录 postId。续跑未必已启动下一次调用。
- `wakeCount` / `wakesBySource` 统计唤醒，`reworkWakeCount` / `reworksBySource` 是其中从 artifact_ready 重新打开的任务。board_post、watchdog_l1、escalation 分别表示帖子唤醒、L1 轻推、自动升级指令。manual 表示人工操作，user_instruction 表示用户定向指令。
- 自动唤醒和返工分别按任务取时间线与 `board_cursors` 计数的较大值，游标多出的部分归 unknown。人工操作和用户指令不增加游标，单独计入。旧阶段仅在能确定动作时归类，缺失原因记 unknown。没有任何记录的历史动作无法恢复。不能从静默次数、跳过次数或前后调用差值推算节省的 Token。

## 样本与口径

第一组按 Provider、模型、协议、场景和同步模式分组。每个 `(requirement, attempt)` 取最后一条无任务归属的 `coordinator_analysis`。一次分析可以包含多次调用。恢复重试、ACP 格式纠错和下游返修都计入本次分析。只有调用记录、没有最终汇总的中断分析不进入第一组。

| 列 | 意义 |
| --- | --- |
| analyses / calls | 分析数与已记录的 Provider 调用数。不要再叠加 coordinator_call、任务 usage 或线程累计量。 |
| total_tokens / avg_total | 权威单轮总量合计与每次分析均值。优先取 CLI 上报的 `total`，仅对历史无 `total` 且缓存/思考归属明确的记录回退为 `input + output`；`cacheInclusion = 'unknown'` 的模糊记录不补算。 |
| input_tokens / avg_input | 已报告的总输入 token 合计和每次分析均值，包含缓存读取。仅对未带 `cacheInclusion` 且未带 `inputIncludesCache: true` 的历史 Antigravity 记录按 `input + cached` 规范化；显式标为 `cacheInclusion = 'unknown'` 且存在 `cached` 时保持为空，防止重复累加。 |
| uncached_tokens / avg_uncached | 先逐次计算非缓存输入，再求和与均值。Codex 与缓存包含关系明确的新版 Antigravity 记录按 `input - cached` 计算（仅纳入两者齐全且 0 <= cached <= input 的分析）；历史未标 `cacheInclusion`/`inputIncludesCache: true` 的 Antigravity 记录在两者均非负时直接取原 `input`；`cacheInclusion = 'unknown'` 时为空。 |
| output_tokens / avg_output | 已报告的输出 token 合计与均值。 |
| thought_tokens / cached_write_tokens | 思考/推理（Codex `reasoningOutputTokens` / agy `thoughtTokens`）与缓存写入（agy `cachedWriteTokens`）分项合计，绝不重复叠加到 `total_tokens`。 |
| legacy_n | 缺少 CLI 原始 `total` 的历史兼容分析数，便于区分新版上报与历史推导样本。 |
| tools / avg_tools | 对每次调用中可见的 command、search、tool、subagent_call 按 op 去重，再汇总。开始和完成只计一次。 |
| duration_ms / avg_ms | 协调员分析从启动到返回的墙钟毫秒，含准备、重试和提交处理，不含此前排队或后续子任务时间。 |
| failed / cancelled / failure_rate | 失败数、取消数及 failed / (completed + failed)。分母为零时为空。传输、校验、业务提交等错误都可能导致失败。纠错后成功只计一次成功。 |

每个 `*_n` 是该指标有值的分析数。缺失值不补零，多次调用中任一项缺报会使该项汇总未知。消耗和耗时保留取消前已知的开销。比较时同时检查样本数、覆盖率和取消数。失败率无法判断回复语义是否正确，需另核对计划、任务和候选状态。

Codex 统一按 5 计数器（`input`/`cached`/`output`/`thought`/`total`）对线程累计值做差并按字段单调保留基线，重复 `(thread, turnId)` 不再入账，且固定 `cacheInclusion: "included"`、`inputIncludesCache: true`、`thoughtInOutput: true`。恢复或 Fork 缺基线、或计数回退时，仅对应计数器增量为未知，绝不默认按 0 扣减。ACP 采集层按每次响应的 `inputTokens`、`cachedReadTokens`、`cachedWriteTokens`、`outputTokens`、`thoughtTokens` 与 `totalTokens` 完整保留 `total`、`thought`、`cachedWrite` 与 `rawUsage` 快照，数值相同的独立响应仍分别计量。`agy acp` 缓存包含关系判定：`cached == 0` 记 `cacheInclusion: "included"`；`cached > raw_input` 记 `cacheInclusion: "excluded"` 并规范化为 `raw_input + cached`；`0 < cached <= raw_input` 仅当 `totalTokens` 与 `outputTokens` 均存在且在含缓存/不含缓存两组候选等式中唯一命中其一时，才判定 `cacheInclusion`、`thoughtInOutput` 与 `cachedWriteInInput` 并写入 `inputIncludesCache: true`；包含关系无法唯一证明时必须置 `cacheInclusion: "unknown"`、`input: null` 且省略 `inputIncludesCache`，严禁把 `cached` 叠加到 `input`，同时保留权威 `total` 与 `rawUsage`。`cachedReadTokens` 缺失时不虚构为 0，保持 `cached = null`、`cacheInclusion: "unknown"` 且不设置 `inputIncludesCache: true`。`/usage` 刷新产生的 `context_usage` 标注 `origin: "usage_command"`，与业务轮次 `usage_update` 严格区分。不同 Provider 的缓存和计费定义可能不同。上下文窗口占用和提示字节都不能替代实际 token。模型可能来自会话回报或配置，无法确定时保留 unknown。

## 会话复盘接口

`/retrospective` 的 `metrics.tokens` 保留兼容字段 `recorded`、`input`、`cached`、`output`、`cacheHitRate`，并增量提供 `total`（已知总量合计，0 条已知时为 `null`）。旧数值字段累加各自已知的值，缺报时可能只是部分用量；顶层 `cacheHitRate` 复用 `summary` 的配对缓存统计，无有效分母时旧字段返回 0。

前端读 `metrics.tokens.breakdown`。各视图使用同一批规范化记录，不能跨视图相加，且满足严格对账不变量：`sum(byRole) == sum(byAttempt) == sum(byModel) == sum(timeline) == summary`，以及 `sum(byTask) == sum(byWorkspace) == byRole["worker"]`。

| 字段 | 内容 |
| --- | --- |
| summary | 会话汇总，附 `cancelledNoUsageRecords` |
| byRole[] | 按 role 分组，取值为 `lead`、`worker`、`build`、`review`（候选审查，`review:<version>`）、`predict`（输入预测，`predict:<request_id>`）、`pet`（共生猫灵，`pet:<id>`）、`router`（意图路由，`router:<token>`） |
| byTask[] | 仅含有 `taskId` 的记录，附 `taskTitle` 与 `workspace` |
| byWorkspace[] | 按 `readonly`、`direct`、`worktree` 分组的任务汇总 |
| byAttempt[] | 按 `role`、`taskId`、`attempt` 分组，附最近一次有效的 `contextUsage` 与只读 `threadTotal` |
| byModel[] | 按 `provider`、`model` 分组，历史记录缺失的标识为 `null` |
| timeline[] | 按 `at` 和事件 ID 排序，`at` 为 Unix 毫秒，`offsetMs` 相对复盘起点。每条包含 `role`、`taskId`、`attempt`、`provider`、`model`、`source`、`tokenSource`、`totalSource`、`cacheInclusion`、`thoughtInOutput`、`cachedWriteInInput`、`legacyCompat`、`unrecoverableRaw`、`contextUsage` 与可选 `threadTotal` |

候选审查（`review:<version>`）、输入框预测（`predict:<request_id>`）、共生猫灵（`pet:<id>`）与意图路由（`router:<token>`）产生的计量事件计入会话总 Token、`byRole`、`byAttempt`、`byModel` 与 `timeline`，并在执行时间轴跨度生成中与协调员 `lead` 隔离，不归入协调员分析轮次或 `leadMs`。

汇总和各行均含严格完整性字段与已知子集字段：
- 覆盖与兼容计数：`records`、`recorded`、`recordedRecords`、`missingRecords`、`snapshotRecords`、`legacyRecords`、`unrecoverableRawRecords`、`ambiguousCacheRecords`、`inputRecords`、`cachedRecords`、`uncachedRecords`、`outputRecords`、`totalRecords`、`thoughtRecords`、`cachedWriteRecords` 与 `totalSource`（`"reported"` | `"legacy_derived"` | `"mixed"` | `null`）。
- 严格完整字段（存在缺报、中断快照、溢出或任一记录该项缺失时为 `null`）：`total`、`input`、`cached`、`uncached`、`output`、`thought`、`cachedWrite`、`unincludedThought`、`cacheHitRate`。
- 已知子集字段（0 条已知或溢出时为 `null`，不伪装为 0）：`knownTotal`、`knownInput`、`knownCached`、`knownUncached`、`knownOutput`、`knownThought`、`knownCachedWrite`、`knownUnincludedThought`、`pairedCacheHitRate`。

口径规则：
- **权威总量**：单轮 `total` 优先采用 CLI 上报 `total`（`totalSource: "reported"`），缓存、思考和缓存写入绝不重复叠加到 `total`。仅当历史记录缺少 `total` 且 `cacheInclusion != "unknown"`、无未归属的思考/缓存写入且 `input` 与 `output` 齐全时，兼容推导为 `input + output`（`totalSource: "legacy_derived"`，同时标记 `legacyCompat: true`、`unrecoverableRaw: true`）。
- **模糊缓存包含关系**：当 `cacheInclusion == "unknown"` 且同时存在原始输入与缓存读取时，不将 `cached` 累加到 `input`，`input`/`uncached`/`cacheHitRate` 保持 `null` 且不纳入 `pairedCacheHitRate`，同时记 `ambiguousCacheRecords += 1`、`unrecoverableRaw: true`，仍保留权威 `total`（若 CLI 已上报）、`cached`、`output`、`thought`、`cachedWrite`。
- **思考归属（`unincludedThought`）**：仅对已记录轮次判定（缺报记录保持 `null`）。Codex 的 `reasoningOutputTokens` 已包含在 `outputTokens` 内，`unincludedThought = 0`；Antigravity 当 `thoughtInOutput == false` 时 `unincludedThought = thought`，`thoughtInOutput == true` 或新版 `rawUsage` 明确无思考项时为 `0`，归属不明或历史 Antigravity 记录缺少原始 `rawUsage`/`thought` 时为 `null`，供费用估算准确计费且不重复计费。
- **历史兼容**：对未带 `cacheInclusion` 且未带 `inputIncludesCache: true` 的历史 Antigravity 记录（非 `missing` / `usage_snapshot`），当 `input` 与 `cached` 均存在时规范化为 `input = raw_input + raw_cached`、`uncached = raw_input`、`cached = raw_cached`；所有缺乏原始 `total` / `rawUsage` / `cacheInclusion` 的历史记录均标 `legacyCompat: true`、`unrecoverableRaw: true`，在各维度透出 `legacyRecords` 与 `unrecoverableRawRecords`。
- **`/usage` 刷新与去重**：`origin == "usage_command"`（及历史无 `origin` 但携带 `threadTotal.total` 的 Antigravity `context_usage`）仅更新 `byAttempt` / `timeline` 的 `contextUsage` 与只读 `threadTotal`，绝不判为 `missing`。同轮次 source 优先取每条 `coordinator_call`，其次取 `usage`，仅剩分析汇总时取最后一条 `coordinator_analysis`。Codex 同 `(thread, turnId)` 去重确保 `Final` 优先于 `usage_snapshot`，且仅在 attempt 分段内存在单条无 `turnId` 主 `usage` 时才借用同段 `turn_status` 标识；Antigravity/单次响应调用即使数值完全相同也逐条独立计入。线程累计 `threadTotal` 与窗口占用 `contextUsage` 严格独立，绝不参与消耗加总。

## 场景与复现

- `full` 表示发送预算内的完整上下文，`incremental` 表示对已确认快照发送差异，`mixed` 表示一次分析的多次调用没有统一同步模式。后两种都可能涉及线程恢复。Provider 的 new/resume 可从调用明细的 sessionMode 核对。
- 最近一次迁入前的历史单列 imported。自动升级按同一会话和 attempt 识别为 board_mention、board_circuit_breaker、board_watchdog_l2 或 board_unknown。其余分析用 findings_submitted 和目标任务 ID 识别 review、target，用固定入口文本近似识别 plan-discussion、grill 和 discussion。其余可关联消息归入 normal。延续讨论、同名用户输入和带附件的请求可能被误分。多机对比时同一段历史只取一份。
- 精确对比时在查询副本中把 labels 的空查询换成 `VALUES ('会话ID','分析ID','场景名')`，每个键仅填一次，可用逗号追加多行。按需启用 s.at 的左闭右开 Unix 毫秒区间。以下只读查询列出实验标识、调用用途、实际同步方式和提示分项，不输出用户正文。

```sql
SELECT requirement, attempt, at, event->>'$.kind' AS kind,
       event->>'$.sourceMessage' AS source, event->>'$.purpose' AS purpose,
       event->>'$.outcome' AS outcome, event->>'$.modelSource' AS model_source,
       event->>'$.syncMode' AS sync_mode, event->>'$.sessionMode' AS session_mode,
       event->'$.promptBytes' AS bytes
FROM timeline
WHERE task IS NULL AND event->>'$.kind' IN ('coordinator_call','coordinator_analysis')
ORDER BY id;
```

固定场景见 [双 Provider 回归](../ext/native/src/tests/coordinator.rs)。模拟端使用固定答复和计数。候选阶段将同一组业务断言分别用于 Codex app-server 与 Antigravity ACP。

1. 固定 api 和依赖它的 ui 两个任务。连续两次询问同一约束，中间重启。比较两轮发送文本的 UTF-8 长度和 promptBytes.contextAndHandoff。第二轮应省略未变任务，保留最新回复和具有新 ID 的重复问题。
2. 模拟目标任务输入处理中断，重启后重新打开仓库。首轮重建线程和依赖，后续相同要求只传目标 ID 和新消息。两个独立输入都应入队，同一请求 ID 重放不再派发。
3. 从普通询问切到 grill-me，再从确认摘要生成计划。核对共识、来源和待确认状态。提交审查发现并撤回前置任务时，只补齐冲突下游，保留候选和确认步骤。取消、过期恢复和无效答复分别核对线程是否可复用、重试次数和落库结果。

只有经 `repo/coordinator/provider.rs` 调用的协调员分析才使用 `CodexPolicy::Coordinator`。在此策略下，Codex 沿用本机 CLI 的沙箱、审批、搜索、MCP、插件、子代理和工具输出配置，由协调员只读职责提示与 MCP 权限隔离约束边界。候选验证失败归因、测试用例审查和冲突解决复核通过 `Agent::call` 调用，仍使用 `CodexPolicy::ReadOnly`，沿用本机沙箱与审批配置并禁用子代理。Antigravity 以 agy acp 启动，保留默认自定义配置。ACP 的 mcpServers 为空，表示工作台不额外添加服务。支持时只将固定前缀追加到新会话，场景指令和 Schema 逐轮发送。

真实对比应在相同提交、模型、推理强度、CLI 版本、技能、附件和任务状态下重复相同输入序列。分别记录新会话和续聊，在两组中固定轮次、交替顺序并分开统计。使用新版实际运行数据比较每轮均值及失败率。模拟断言只验证载荷收缩和业务结果，不设 token 或费用降幅目标。
