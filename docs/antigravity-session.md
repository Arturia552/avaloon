# 工作台 CLI 会话验收

## 推荐最低版本底线（agy >= 1.6.5）

工作台将 Antigravity CLI 的推荐最低版本底线统一定义为 `MIN_CLI_VERSION = "1.6.5"`（见 `ext/native/src/process/antigravity/protocol.rs`，经 `antigravity.rs` 重导出），要求本机安装 `agy >= 1.6.5` 以涵盖以下关键能力与修复：

- ADC token 自动刷新与会话鉴权稳定性；
- ACP 流静默关闭挂死修复；
- `useG1Credits` 额度策略生效；
- 多工作区场景下的 `cwd` 切换修复；
- `PreToolUse` 工具参数改写通知，以及 `PreToolUse` 空原因归属 hook 名称；
- ACP 错误步骤不吐脏 chunk；
- 多进程原子写 MCP 缓存防懒加载退化；
- `call_mcp_tool` 去除未声明 `toolSummary`；
- 静默登录与无邮箱配额刷新；
- `agy conversations clean` 摘要库压缩；
- Gemini API Key 保留历史思考。

版本检测遵循软告警原则：`/system` 接口的 `antigravity` 对象返回 `minVersion: "1.6.5"`，并在解析出有效版本号时返回 `versionSupported: bool`（未安装或版本号无法解析时省略该字段，避免误判）。桌面端与移动端「运行环境」面板检测到已安装且 `versionSupported === false` 时展示柔和升级提示行，不阻断引擎就绪态与账号操作；若会话需挂载回环 MCP 而 `initialize` 缺少 `mcpCapabilities.http`，则直接报错并明确提示升级 Antigravity CLI 至 `>= 1.6.5`。

## Antigravity ACP 常驻进程池与多会话并发

工作台参考 Codex App Server 的常驻进程池机制，按调用负载区分重型多会话并发与单进程轻量探测两种模式：

- `State` 与 `Agent` 共享 `acp_servers`（`Arc<process::antigravity::Manager>`），`Agent` 持有 `SharedWorkerGuard`。工作台退出时在 `bridge::shutdown_state` 与 `State::drop` 调用 `acp_servers.close_all()` 统一回收常驻进程。
- **双模式进程池（`server.rs::Config.process_mode`）**：重型并发执行（`run_session_async` 承载的协调员、任务执行/续跑/派生、冲突解决、验证分析与复盘）保持 `ProcessMode::ProcessPerSession`（`agy acp --process-per-session`），避免重型任务互相干扰；轻量探测与预测路径（`agy_options`、`agy_lowest_effort_async`、`run_composer_predict_async`）采用单进程模式 `ProcessMode::SingleProcess`（仅启动 `agy acp`），配合默认选项短 TTL 缓存降低冷启动与多进程开销；独立 `/quota` 查询（`agy_usage_async`）直接运行无头 `agy usage --json`，不占用 ACP 进程池也不产生临时会话。子进程启动目录固定为 `server_dir`，各会话在 `session/new`、`session/resume`/`session/load`、`session/fork` 中各自传入工作区 `cwd`。
- **`workbench_board` 按角色精细化懒加载**：内置回环 MCP 服务（`board_mcp/tools.rs`）共提供 11 个工具（`board_read`、`board_post`、`board_sleep`、`memory_read`、`memory_propose`、`context_search`、`context_read`、`canvas_list`、`canvas_read`、`canvas_upsert`、`canvas_patch`），不再向 ACP 下发全服 `_meta.antigravity.eagerMcpServers`，仅在 `session/new`、`session/resume`/`session/load` 与 `session/fork` 注入 `mcpServers`（保留既有 `_meta.antigravity.systemPrompt` 与 `_meta.jetbrains.air.fork`）；同时在工具清单中按 `BoardPrincipal` 角色精细附带 `"_meta": {"antigravity/alwaysLoad": true}`（`Coordinator` 直载 `board_read`/`board_post`，`Orchestrator` 直载 `board_read`，`Worker` 直载 `board_read`/`board_post`/`board_sleep`，`NativeChat` 直载 `canvas_upsert`/`canvas_patch`，`Observer` 全部懒加载），其余工具按需懒加载以降低首轮上下文开销。
- **原生对话自动会话标题**：`antigravity.rs` 解析 `sessionUpdate == "session_info_update"` 后发出内部事件 `{"kind": "session_title", "title": "..."}`（`timeline::skip_agent_event` 跳过入库），仅在原生对话模式（`PreparedMode::NativeDirect`）消费并通过 `coordinator_usage` 的 `autoTitle` 追踪已自动应用的标题（无需数据库 Schema 迁移），绝不覆盖用户手动 `rename` 后的标题。
- Windows 下 Antigravity 在保留既有 `GIT_CONFIG_COUNT` 的前提下为常驻进程附加 `safe.directory=*`，以覆盖多工作区目录；Codex 保持原有按工作区设置的 `git_safe_directory(&cwd)` 不变。
- Worker 路径通过 `SharedWorkerGuard::acquire` 获取稳定守卫环境（`PATH`/`CARGO`/`RUSTC_WRAPPER`）与引用计数 `WorktreeGuardLease`，并持有租约直至会话完成 `session/close` 后释放，使并行多工作区 Worker 共享单个 ACP 进程 PID。
- 单会话取消仅发送 `session/cancel` 并在轮次结束后调用 `session/close` 释放该会话，不影响同进程内的并发同伴会话。`quota.rs::antigravity_quota` 兼容识别 `io::ErrorKind::NotFound` / `antigravity::Error::NotInstalled` 与 `tokio::time::error::Elapsed` / `Timeout`。

核心回归入口包括 `antigravity_parallel_worktrees_share_a_process_and_cancel_only_one_session`、`agent_cleans_agy_ephemeral_sessions_and_skips_when_only_mock_is_set`、`tests::coordinator::*`、`antigravity_branch_repair_second_reuse_and_fork_failure_fallback`、`quota::tests::agy_refresh_is_independent_and_respects_newer_acp_updates`、`process::antigravity::tests::*`（含 `version_baseline_tests`、`eager_usage_tool_tests`、`probe_pool_tests`、`auto_title_tests`）、`bridge::tests::*` 与 `validation::tests::*`。

## Antigravity 任务按轮次派生

工作台在收到 `end_turn` 后，将最终文本答复的 `agent_message_chunk.messageId` 和会话 ID 写入该次任务的 `turn_status` 事件。加载时重放的消息、思考片段、工具调用前的草稿和取消的轮次不能作为派生起点。

同一任务在原工作区续跑时沿用原会话。若 A 完成后续跑了 B，再从 A 派生 C，工作台读取 A 的提交和回复标识，向 `session/fork` 传入原 `sessionId`、新工作目录及 `_meta.jetbrains.air.fork` 对象。该对象的 `version` 为 `1`，`messageId` 为 A 的回复标识。C 保留截至 A 的会话历史和文件。缺少有效标识时任务进入 `resume_failed`，提示无法精确派生，可显式选择新开会话。

模拟回归用例 `antigravity_branch_repair_second_reuse_and_fork_failure_fallback` 核对续跑、分叉重试和缺失标识的处理。`acp_fork_point_uses_only_the_completed_final_reply` 核对回复标识的来源。

## 当前 ACP 用量查询

Antigravity CLI 自 1.5.31 起在 `available_commands_update` 中以 `usage` 声明命令（当前推荐最低版本底线为 `agy >= 1.6.5`）。工作台按调用场景区分两条用量查询路径：业务轮次收尾沿用会话内 ACP `/usage`（按会话 ID 保存最新命令列表，只向已声明该命令的会话发送单个文本块 `/usage`，由 ACP 服务直接处理、不调用模型），独立 `/quota` 查询改走无头 `agy usage --json`。

- 业务答复完成后，若需要上下文窗口快照或额度缓存需要刷新，复用本轮 ACP 会话执行 `/usage`。等待追加确认和结构化纠错完成后再查询，取消或中断时跳过。查询单独匹配请求 ID，不处理追加指令，也不转发消息片段、工具进度或分叉锚点。
- 桌面端和手机端通过同一个 `/quota` 接口自动或手动刷新。独立 `/quota`（`Agent::agy_usage_async`）直接运行无头 `agy usage --json`（超时取消后最多等待 500ms 回收进程树，错误链保留 `Elapsed` 与 `NotFound`），校验 `status == "SUCCESS"` 并提取 `command.data`，不再经 ACP 创建临时会话或触发会话清理。刷新失败或超时时标记仍有效的缓存为陈旧，或显示对应错误状态。
- `### Session` 的 `Context` 是当前窗口占用，`Total tokens` 包含续跑或分叉继承的历史，仅作为 `threadTotal.total` 快照。协调员和复盘只累计业务轮次返回的 `usage`。
- `parse_usage_report` 按 `### ` 标题边界严格切分 `### Session` 与 `### Quota` 段，自动忽略 `### Plan` / `### PLAN` 等后续小节。`### Quota` 中的百分比和本机重置时间写入账号额度缓存；对 `Quota info unavailable`、`<N> remaining` 与无计量说明分组，解析器输出合法 `groups` 与可选非空 `description`（绝不虚构 `remaining_fraction: 0.0`），`quota.rs::normalize_antigravity_usage` 在无百分比窗口时优先透出该说明作为 `ProviderQuota.message` 并保持 `QuotaStatus::Ready`。

协议回归见 `acp_usage_ephemeral_waits_for_its_command_and_tracks_cleanup`、`acp_usage_after_fork_keeps_reply_and_turn_tokens_separate` 和 `acp_controls_keep_append_and_stop_responses_separate`。统计回归见 `agy_correction_counts_equal_responses_and_keeps_missing_cache_unknown` 和 `acp_resume_and_fork_only_count_turn_responses`。

## 历史验收记录

下文保留 2026-12-01 的历史结果及当时的用例名。当前 Codex 运行方式、可执行的验收入口与未验证项见 [App Server 迁移验收](codex-integration.md)。

2026-12-01，在 Windows 隔离工作区的集成提交 `89e0317` 上，通过工作台原生的 `/open`、`/coordinator` 和仓库快照验收。每个用例使用独立临时仓库和数据库。版本分别取自 `agy --version` 和 `codex --version`。

## 真实 CLI 会话

| 适配器 | 验收入口 | 观察结果 |
| --- | --- | --- |
| agy `1.5.21` | `live_agy_coordinator_image` | `agy acp` 协调员返回有效的 `reply`。快照中有工具进度，答复同时包含从文件读取的随机标记和绿色 PNG 的主色，任务数为 0。 |
| Codex `0.172.0` | `live_codex_coordinator_image` | `codex exec --ephemeral --json` 协调员返回有效的 `reply`。快照中有工具进度，同样识别出文件标记和图片主色，任务数为 0。 |
| agy `1.5.21` | `live_agy_repair_usage` | 重开工作台数据库后，新 agy 进程通过 `session/load` 续跑，沿用原任务目录。返修提交中 `shared.txt` 为 `repair complete`。 |
| Codex `0.172.0` | `live_codex_repair_usage` | 重开数据库后，新的 `codex exec resume` 进程在原目录完成相同返修，提交中保留了预期内容。 |
| 停止 agy，保留 Codex | `live_cancel_agy_while_codex_streams` | 两个真实协调员并发运行，各自的时间线中已出现工具事件。Codex 工具持续输出时停止 agy，工作台在 5 秒内结束目标作业，agy 工具子进程的连接关闭。Codex 返回了取消后才交给它的随机标记，只有 Codex 会话写入最终答复。 |
| 停止 Codex，保留 agy | `live_cancel_codex_while_agy_streams` | agy 工具持续输出时停止 Codex，目标作业在 5 秒内结束，Codex 工具子进程的连接关闭。只有 agy 会话写入最终答复，包含取消后送入该进程的随机标记。 |

返修用例固定了协调员的派工决策，用真实 CLI 执行任务。再次选择已续跑过的旧起点时，两种适配器均进入 `resume_failed`，显式新开会话后在新目录完成。识图和并发取消用例使用真实模型决策，agy 使用默认模型，Codex 使用 `gpt-6.2-sol` 和 `low`。

## 模拟协议回归

以下用例用 Node 子进程替代 CLI，调用工作台实际的适配器、任务调度和数据库。

| 入口 | 观察结果 |
| --- | --- |
| `invalid_acp_decision_creates_zero_tasks` | ACP 返回包含一项任务的 `execute`，缺少协议必填字段 `reviewTests`。会话错误指出 JSON Schema 与该字段，新增任务 0 条，仅保留原用户消息。 |
| `concurrent_coordinators_stop_only_the_selected_process_tree` | 两个适配器收到各自 PNG 的原始字节，连续进度按会话逐条核对。交换取消目标后两轮均通过。停止请求与后台作业在 5 秒内结束，已连接的后代进程套接字关闭。取消 agy 时收到 `session/cancel`。另一会话在取消后仍有新进度，最终仅它写入协调员答复。 |
| `agy_repair_survives_restart_and_waits_for_new_session_choice`、`codex_repair_survives_restart_and_waits_for_new_session_choice` | 两种适配器重开数据库后恢复相同线程 ID，新会话取得不同 ID。agy 的模拟加载错误可见，重试后成功。 |

在仓库根目录按上表的单个测试名运行。真实 CLI 用例需本机已登录并具备相应模型权限。

```powershell
$manifest = 'ext/native/Cargo.toml'
cargo test --locked --manifest-path $manifest --lib invalid_acp_decision_creates_zero_tasks
cargo test --locked --manifest-path $manifest --lib live_agy_coordinator_image -- --ignored
cargo test --locked --manifest-path $manifest --lib live_cancel_ -- --ignored --test-threads=1
```

本轮原生入口验收无剩余受阻项。桌面界面和候选全量验证留给工作台的后续验证阶段。

## Antigravity ACP 会话

2026-12-01，Windows，本机 `agy --version` 和 ACP `initialize.agentInfo.version` 均为 `1.5.21`。

### 模型调用与 Schema

聊天主代理和子代理、仓库协调员、任务执行与续跑、冲突解决、测试审查、验证失败分析及复盘均通过 `Agent::call` 或 `Agent::call_session` 调用模型。Antigravity 分支只启动 `agy acp`，通过标准输入输出交换 JSON-RPC 消息。系统面板另用 `agy --version` 探测安装版本。

新会话使用 `session/new`。持久任务保存返回的 `sessionId`，下一进程在同一工作目录用 `session/load` 恢复。工作台忽略加载时重放的历史事件。图片通过 `session/prompt` 的 image 内容块发送。取消活动轮次时发送 `session/cancel`，超时后回收进程树。

本机握手未声明原生结构化输出能力。工作台将完整 JSON Schema 作为单独的文本块随提示发送，并在本地编译 Schema。收到 `end_turn` 后，适配器将当前最终答复解析为 JSON 对象，再用 `jsonschema` 校验。协调员只在校验成功后取得答复、反序列化 `Decision` 并处理调度。

### 真实会话实测

以下用例从工作台原生入口调用已登录的本机 agy，使用临时目录和临时仓库。

| 验收项 | 结果 | 观测 |
| --- | --- | --- |
| 图片 | 通过 | 提示仅要求用英文说出颜色。工作台发送 96 x 96 的纯红 PNG，回复为 red，比较时忽略大小写和句末句点。 |
| 跨进程续跑 | 通过 | 首轮同时提供随机 UUID。首个 agy 进程退出后，第二个进程加载原会话，第二轮提示不含 UUID，回复与首轮 UUID 完全相同。 |
| 取消 | 通过 | 工作台收到命令开始事件后触发取消，命令结束事件和调用结果均记录 `已停止`。 |
| 协调员结构化决策与实时进度 | 通过 | 经 `/coordinator` 请求只读讨论。协调员读取 base 文件并执行 `git --version`，回复包含本机 Git 版本。工作台接受决策并保存 lead 消息，任务列表为空。时间线中命令与工具各有开始事件和同一操作 ID 的成功结束事件。 |

### 模拟事件与调度拒绝

| 验收项 | 结果 | 断言 |
| --- | --- | --- |
| 并行命令和工具 | 通过 | 按 `toolCallId` 关联交错更新。读文件工具先收到错误文本，再收到仅含失败状态的更新，结束事件保留文件错误。命令报告 `completed` 但实际退出码为 128，进度记录保留 128、耗时和错误输出。 |
| Schema 拒绝调度 | 通过 | 模拟 ACP 服务返回带任务的 `execute` 决策，缺少严格 Schema 要求的 `reviewTests`。仓库会话记录字段校验错误，任务数为 0，调用记录只有协调员。 |
| 会话隔离和取消协议 | 通过 | 模拟服务发送历史重放、其他会话的片段、无效 JSON 及不符合 Schema 的对象。工作台只使用当前轮次的最终答复。取消测试核对服务收到的会话 ID，并覆盖服务不退出时的回收。 |
| 聊天模型路由与进度 | 通过 | 重开聊天后，模拟 agy 进程仍只收到 `acp` 子命令，模型与推理强度通过 ACP 会话请求传递。聊天进度接口返回同一操作的工具开始和结束记录，保留了工具名称与失败原因。 |

命令通过 `kind=execute` 识别，其他工具显示 ACP 标题。工作台保留 agy 的实际退出码。工具只报告失败状态或轮次提前结束时，进度使用 1 标记异常，并展示失败或中断原因。

在仓库根目录复现定向用例。最后一条命令需要已登录的本机 agy。

```powershell
cargo test --manifest-path ext/native/Cargo.toml --lib acp_
cargo test --manifest-path ext/native/Cargo.toml --lib reopened_chats_dispatch_with_their_own_cli_arguments
cargo test --manifest-path ext/native/Cargo.toml --lib live_acp_ -- --ignored
```

## 历史实测 - agy 1.5.20 的 stream-json 协议

Windows PowerShell，本机 `agy --version` 输出 `1.5.20`。以下三项均在同一临时工作目录实测。

| 验证项 | 判定 | 实测结果 |
| --- | --- | --- |
| 新建会话 | 通过 | 退出码 `0`，回复 `OK`。stdout 首行是 `event = init`，顶层 `conversation_id` 为 `0bda2ba9-6907-4d87-be5d-8dd2756f6493`。末行是 `event = result`，其中 `result.conversation_id` 与首行一致，`result.status = SUCCESS`。 |
| 按有效 ID 恢复 | 通过 | 第二个 CLI 进程退出码为 `0`，结果 ID 与首次一致。第二轮提示未包含标记，回复准确返回首轮的 `probe-b3e9c4a93f2c439a9e434a96147240a4`。 |
| 按不存在的 ID 恢复 | 通过 | 传入 `95adbfd3-1941-486e-acac-8b03179235d8`，恢复失败，退出码为 `1`。stdout 仅有 `result` 事件，`result.status = ERROR`、`result.num_turns = 0`。stderr 为 `error: conversation "95adbfd3-1941-486e-acac-8b03179235d8" not found`。 |

### PowerShell 复现

在一个空目录中依次执行。每轮 stdout 均为每行一个 JSON 对象，stderr 单独保留。

```powershell
agy --version
$token = 'probe-' + [guid]::NewGuid().ToString('N')
agy --output-format stream-json --print-timeout 60s --print "Remember $token for the next turn. Reply only with OK. Do not use tools." 1>start.ndjson 2>start.err
$LASTEXITCODE
$conversation = (Get-Content start.ndjson -TotalCount 1 | ConvertFrom-Json).conversation_id
$conversation

agy --conversation $conversation --output-format stream-json --print-timeout 60s --print "Return only the exact token I asked you to remember. Do not use tools." 1>resume.ndjson 2>resume.err
$LASTEXITCODE
$result = (Get-Content resume.ndjson -Tail 1 | ConvertFrom-Json).result
($result.status -ceq 'SUCCESS') -and ($result.conversation_id -ceq $conversation) -and ($result.response.Trim() -ceq $token)

$missing = [guid]::NewGuid().ToString()
agy --conversation $missing --output-format stream-json --print-timeout 60s --print "Reply only with OK. Do not use tools." 1>invalid.ndjson 2>invalid.err
$LASTEXITCODE
(Get-Content invalid.ndjson -Tail 1 | ConvertFrom-Json).result
Get-Content invalid.err
```

### stream-json 的会话绑定

新建会话时逐行解析 stdout。当 `event == "init"` 时，读取顶层 `conversation_id` 并保存到当前工作台会话。后续进程通过 `--conversation <ID>` 恢复。退出码为 `0` 且终态 `result.status == "SUCCESS"` 时，读取 `result.response`。错误结果也会回显传入的 ID，此时保留原绑定，并向调用方报告 `result.error`。
