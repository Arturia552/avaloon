# 协调员用量与回归对比

适用于新建的版本 121 数据库和 `decision-v2` 协议。用 SQLite 3.38+ 且启用 JSON 支持的命令行，在仓库根目录读取 [coordinator-usage.sql](coordinator-usage.sql)。把路径换成设置中显示的数据目录，或实验使用的 `WORKBENCH_STATE`。查询只有一条 SELECT，不创建表或视图。

```powershell
$db = Join-Path $env:WORKBENCH_STATE 'workbench.sqlite'
sqlite3 -readonly -header -csv $db ".read docs/coordinator-usage.sql"
```

使用静态副本时应在工作台关闭后复制完整数据库，避免遗漏 WAL 中的记录。旧版数据库缺少的调用明细无法补算。请单独保留旧数据，使用空目录采集新版数据。

## 样本与口径

按 Provider、模型、协议、场景和同步模式分组。每个 `(requirement, attempt)` 取最后一条无任务归属的 `coordinator_analysis`。一次分析可以包含多次调用。恢复重试、ACP 格式纠错和下游返修都计入本次分析。只有调用记录、没有最终汇总的中断分析不进入结果。

| 列 | 意义 |
| --- | --- |
| analyses / calls | 分析数与已记录的 Provider 调用数。不要再叠加 coordinator_call、任务 usage 或线程累计量。 |
| input_tokens / avg_input | 已报告的总输入 token 合计和每次分析均值，包含缓存读取。对未带 `inputIncludesCache: true` 的历史 Antigravity 记录，若 `input` 与 `cached` 均非空，查询按 `input + cached` 规范化为总输入。 |
| uncached_tokens / avg_uncached | 先逐次计算非缓存输入，再求和与均值。Codex 与带 `inputIncludesCache: true` 的新版 Antigravity 记录按 `input - cached` 计算（仅纳入两者齐全且 0 <= cached <= input 的分析）；未带 `inputIncludesCache: true` 的历史 Antigravity 记录在两者均非负时直接取原 `input`。 |
| tools / avg_tools | 对每次调用中可见的 command、search、tool、subagent_call 按 op 去重，再汇总。开始和完成只计一次。 |
| duration_ms / avg_ms | 协调员分析从启动到返回的墙钟毫秒，含准备、重试和提交处理，不含此前排队或后续子任务时间。 |
| failed / cancelled / failure_rate | 失败数、取消数及 failed / (completed + failed)。分母为零时为空。传输、校验、业务提交等错误都可能导致失败。纠错后成功只计一次成功。 |

每个 `*_n` 是该指标有值的分析数。缺失值不补零，多次调用中任一项缺报会使该项汇总未知。消耗和耗时保留取消前已知的开销。比较时同时检查样本数、覆盖率和取消数。失败率无法判断回复语义是否正确，需另核对计划、任务和候选状态。

Codex 按线程累计值做差，重复 turn 不再入账。恢复缺基线或计数回退时，对应增量未知。ACP 采集层按每次响应的 `inputTokens`、`cachedReadTokens` 和 `outputTokens`（及可选 `totalTokens`、`thoughtTokens`、`cachedWriteTokens`）记录，数值相同的独立响应仍分别计量。`agy acp` 实测返回的 `inputTokens` 为非缓存输入（不含 `cachedReadTokens`）：当 `inputTokens` 与 `cachedReadTokens` 均存在时，若同时提供 `totalTokens` 与 `outputTokens`，且 `cachedReadTokens > 0`、`cachedReadTokens <= inputTokens` 且 `inputTokens + outputTokens + thoughtTokens.unwrap_or(0) + cachedWriteTokens.unwrap_or(0) == totalTokens`（且不等于再加 `cachedReadTokens` 后的和），则保留上游已含缓存的总输入；否则按 `inputTokens + cachedReadTokens` 规范化为含缓存总输入，并在规范化成功时写入 `"inputIncludesCache": true`。协调员 `Meter` 将 `inputIncludesCache` 透传到 `coordinator_call`（纠错重置或后续未提供时清除），且仅在单次分析非空并全部调用均为 `inputIncludesCache: true` 时写入 `coordinator_analysis`。`cachedReadTokens` 缺失时不虚构为 0，保持 `cached = null` 且不设置 `inputIncludesCache: true`，未报告缓存量时无法推断非缓存输入。不同 Provider 的缓存和计费定义可能不同。上下文窗口占用和提示字节都不能替代实际 token。模型可能来自会话回报或配置，无法确定时保留 unknown。

## 会话复盘接口

`/retrospective` 的 `metrics.tokens` 保留 `recorded`、`input`、`cached`、`output`、`cacheHitRate`。旧数值字段累加各自已知的值，缺报时可能只是部分用量。命中率只取输入和缓存均有效的记录，用缓存合计除以输入合计，无有效分母时旧字段返回 0。

前端可选读 `metrics.tokens.breakdown`。各视图使用同一批记录，不能跨视图相加。

| 字段 | 内容 |
| --- | --- |
| summary | 会话汇总 |
| byRole[] | 按 role 分组，取值为 lead、worker、build、review（候选审查，attempt 为 `review:<version>`）、predict（输入预测，attempt 为 `predict:<request_id>`） |
| byTask[] | 仅含有 taskId 的记录，附 taskTitle |
| byAttempt[] | 按 role、taskId、attempt 分组，附最近一次有效的 contextUsage |
| byModel[] | 按 provider、model 分组，历史记录缺失的标识为 null |
| timeline[] | 按 at 和事件 ID 排序，at 为 Unix 毫秒，offsetMs 相对复盘起点。每条包含 role、taskId、attempt、provider、model、source、tokenSource 和 contextUsage |

候选审查（`task = null, attempt = "review:<version>"`）与输入框预测（`task = null, attempt = "predict:<request_id>"`）产生的 `usage`、`context_usage`、`turn_status`、`thread` 事件计入会话总 Token、`byRole`、`byAttempt`、`byModel` 与 `timeline`，并在执行时间轴跨度生成中与协调员 `lead` 隔离，不归入协调员分析轮次或 `leadMs`。

汇总和各行均含 `records`（包含缺报占位的记录数）、`recorded`（至少一项计数已报告，含真实零值）及可空的 `input`、`cached`、`output`、`total`、`uncached`、`cacheHitRate`，并增量提供配对子集统计字段 `pairedCacheHitRate`、`knownCached`、`cachedRecords`。原 `cached`、`uncached`、`cacheHitRate` 保持严格完整性语义：任一记录缺报会使该列汇总及依赖它的计算值为 null。`pairedCacheHitRate` 仅对规范化后 `input` 与 `cached` 均非空的配对记录子集计算 `cached / input`（四舍五入保留 3 位小数，无配对样本或配对输入合计为零时为 null）；`cachedRecords` 为规范化后 `cached` 非空的记录数，`knownCached` 为对应已知缓存读取 token 合计（`cachedRecords` 为 0 时为 null）。total 为 input + output，uncached 为 input - cached，命中率是 0 到 1 的比值，输入为零时为 null。历史兼容规则：对未带 `inputIncludesCache: true` 的历史 Antigravity 记录（非 `missing`，且 `provider == "antigravity"` 或 `provider` 缺失但 `tokenSource == "response"`），当 `input` 与 `cached` 均存在时规范化为 `input = raw_input + raw_cached`、`cached = raw_cached`（溢出时 `input` 为 null），不再因 `raw_cached > raw_input` 丢弃缓存，且对 `raw_cached <= raw_input` 的历史记录同样补算；`cached` 缺失时保持 `(raw_input, null)`。对带 `inputIncludesCache: true` 的新版 Antigravity 与 Codex 记录，沿用含缓存输入校验（`cached <= input`，超出时缓存按缺报处理），避免重复累加。`summary`、`byRole`、`byTask`、`byAttempt`、`byModel`、`timeline` 以及顶层兼容字段全部使用规范化后的计数。

同轮次的 source 优先取每条 coordinator_call，其次取 usage，仅剩分析汇总时取最后一条 coordinator_analysis。缺少用量但有上下文或执行记录时标为 missing。tokenSource 中 thread_delta 是已做差的线程增量，response 是单次响应，未知为 null。线程累计值和派生基线不参与加总。contextUsage 为 null 或含 used、size、source 的窗口快照，source 为 estimated、reported 或 null。

## 场景与复现

- `full` 表示发送预算内的完整上下文，`incremental` 表示对已确认快照发送差异，`mixed` 表示一次分析的多次调用没有统一同步模式。后两种都可能涉及线程恢复。Provider 的 new/resume 可从调用明细的 sessionMode 核对。
- 数据库没有完整的 AnalysisKind 或场景标签。查询用 findings_submitted 和目标任务 ID 识别 review、target，用固定入口文本近似识别 plan-discussion、grill 和 discussion。其余可关联消息归入 normal。延续讨论、同名用户输入和带附件的请求可能被误分。交接导入的旧消息会重编号，最近一次迁入前的历史单列 imported。多机对比时同一段历史只取一份。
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

固定场景见 [双 Provider 回归](../ext/workbench-native/src/tests/coordinator.rs)。模拟端使用固定答复和计数。候选阶段将同一组业务断言分别用于 Codex app-server 与 Antigravity ACP。

1. 固定 api 和依赖它的 ui 两个任务。连续两次询问同一约束，中间重启。比较两轮发送文本的 UTF-8 长度和 promptBytes.contextAndHandoff。第二轮应省略未变任务，保留最新回复和具有新 ID 的重复问题。
2. 模拟目标任务输入处理中断，重启后重新打开仓库。首轮重建线程和依赖，后续相同要求只传目标 ID 和新消息。两个独立输入都应入队，同一请求 ID 重放不再派发。
3. 从普通询问切到 grill-me，再从确认摘要生成计划。核对共识、来源和待确认状态。提交审查发现并撤回前置任务时，只补齐冲突下游，保留候选和确认步骤。取消、过期恢复和无效答复分别核对线程是否可复用、重试次数和落库结果。

只有经 `repo/coordinator/provider.rs` 调用的协调员分析才使用 `CodexPolicy::Coordinator`。在此策略下，Codex 沿用本机 CLI 的沙箱、审批、搜索、MCP、插件、子代理和工具输出配置，由协调员只读职责提示与 MCP 权限隔离约束边界。候选验证失败归因、测试用例审查和冲突解决复核通过 `Agent::call` 调用，仍使用 `CodexPolicy::ReadOnly`，沿用本机沙箱与审批配置并禁用子代理。Antigravity 以 agy acp 启动，保留默认自定义配置。ACP 的 mcpServers 为空，表示工作台不额外添加服务。支持时只将固定前缀追加到新会话，场景指令和 Schema 逐轮发送。

真实对比应在相同提交、模型、推理强度、CLI 版本、技能、附件和任务状态下重复相同输入序列。分别记录新会话和续聊，在两组中固定轮次、交替顺序并分开统计。使用新版实际运行数据比较每轮均值及失败率。模拟断言只验证载荷收缩和业务结果，不设 token 或费用降幅目标。
