# Codex App Server 迁移验收

2026-12-12，Windows x64，迁移前基线 `0de00ca`，上游整合点 `f14e604`。本机 `codex --version` 和直接调用的原生程序均报告 `codex-cli 0.177.3`。已核对源码、该版本导出的协议定义并采集本地性能数据。原生模块 `cargo check` 通过。候选测试、构建和登录账号实跑仍待执行。

## 运行条件

- 工作台需要 Git 和本机可执行的 Codex CLI。可用 `WORKBENCH_CODEX` 指定可执行文件路径。Windows 也会查找 PATH 中的 npm 安装，此时需要 Node.js。模拟协议回归使用 Node.js。
- CLI 需要支持 stdio App Server、下表的请求与通知，以及 `multi_agent_v2`、`thread/fork.lastTurnId` 和 `turn/start.outputSchema`。0.177.3 是本次采样版本，尚未确定最低版本。旧版缺少能力时升级 CLI 并重启工作台。
- 本机完成登录后再使用。切换账号后确认运行环境和额度，模型变更后在代理设置中刷新。图片需要当前模型声明支持 `image`。工作台数据库目录由 `WORKBENCH_STATE` 控制，CLI 的配置和会话目录由 `CODEX_HOME` 控制。

## 七项整合核查

下表记录静态核查结果。Rust 路径相对 `ext/workbench-native/src/`。

| 项目和来源 | 现行链路 | 候选回归入口 |
| --- | --- | --- |
| 进程管理 `c03bc3b` | `state.rs` 持有共享 Manager。`process/codex.rs` 按命令、启动目录、环境和策略复用连接，并按 `LifecyclePolicy` 执行空闲回收与长驻老化平滑轮换。并发请求共享握手，按请求 ID 匹配响应。断线后已写入的请求结果未知，后续调用重建连接。 | `handshake_is_shared_and_responses_can_arrive_out_of_order`、`disconnect_fails_all_calls_without_replay_and_next_connect_rebuilds`、`lifecycle_policy_defaults_and_idle_ttl_recycles_and_rebuilds`、`active_rpc_and_subscription_prevent_idle_recycle`、`active_turn_holds_session_lease_until_unsubscribe`、`max_sessions_rotates_gracefully_and_exits_immediately_when_drained`、`max_age_rotates_gracefully_and_waits_for_session_and_subscription`、`cancel_thread_holds_lease_until_background_unsubscribe_completes` |
| 权限与子代理 `223f089` | `process/codex_policy.rs` 不再在线程或轮次请求中强制覆盖 `sandbox`、`sandboxPolicy` 或 `approvalPolicy`，所有角色统一沿用本机 Codex CLI 的沙箱与审批配置，并由提示词职责约束与 MCP 权限隔离保障边界。只有经 `repo/coordinator/provider.rs` 调用的协调员分析才使用 `CodexPolicy::Coordinator`，搜索、MCP、插件、子代理和工具输出沿用用户配置。候选验证失败归因、测试用例审查、冲突解决复核和只读任务使用 `CodexPolicy::ReadOnly`，禁用子代理；源码问答与输入预测禁用搜索、MCP 和本机工具；写任务仅匹配 simplify 技能时开启子代理。 | `process::codex_policy::tests`、`validation::tests` |
| 事件 `8c61191` | `process/codex_events.rs` 按线程、轮次、项目 ID 合并增量与快照。区分进度、阶段答复、最终答复、用量和终态。结构化答复须通过本地 Schema 校验，原始 JSON 不作为最终消息展示。 | `process::codex_events::tests`、`codex_image_schema_failure_and_broken_stream_recover_without_replay` |
| 模型 `4f3d669` | `process/models.rs` 从 `config/read` 和分页 `model/list` 获取模型、强度、输入类型，按目录缓存 5 分钟。`/agent-options` 区分提供方，桌面与手机共用选择逻辑。 | `paginated_catalog_resolves_cli_defaults_and_validates_overrides`、`mobile/App.test.tsx`、`mobile/cache.test.ts` |
| 账号与额度 `86c64c8` | `quota.rs` 使用 `account/read`、`account/rateLimits/read` 和账号通知。换号失效，缓存最长 60 秒，受重置时间约束。API Key 单独展示。过期、陈旧或专属模型窗口不触发全局额度冷却。 | `quota::tests`、`desktop/store/quotaStore.test.ts`、手机侧栏多窗口用例 |
| 执行与取消 `d19e898` | `process.rs` 把当前工作区、`localImage` 和 Schema 交给原生请求。不同目录可共享同策略进程。先订阅再发起轮次，取消指定 threadId 和 turnId，等待终态，结束后 `thread/unsubscribe`。技能目录走 `skills/list`。 | `codex_parallel_worktrees_share_a_process_and_interrupt_only_one_turn`、`concurrent_analysis_forwards_output_reaps_descendants_and_unregisters` |
| 返修 `f14e604` | `repo.rs` 校验目录、基线、依赖和工作区状态。原地续跑走 `thread/resume`，派生走 `thread/fork`，用最后一个已确认的轮次限定历史。用量按该起点的累计值计算差额。 | `codex_repairs_resume_and_fork_at_the_requested_turn_after_restart`、`codex_legacy_attempt_without_turn_cannot_inherit_later_repairs` |

### 旧路径与数据边界

对比基线并检索原生端、共享代码、桌面、手机和 Web 运行源码，未发现以下 Codex 旧入口仍在执行。

- 每轮启动 `exec`、`exec resume`，借临时文件传递输出 Schema，或按 `thread.started`、`item.completed`、`turn.completed` 解析旧 JSONL。
- 使用 `features.multi_agent` 旧开关，或从静态配置读取 Codex 固定模型和强度。旧记录中的 `default` 表示沿用 CLI 默认值。
- 读取认证文件、扫描会话日志、访问私有额度接口或解析登录命令文本判断 Codex 就绪状态。`--version` 只探测版本。官方响应中的 `rateLimits` 和 `rateLimitsByLimitId` 均在协议内。

本次没有变更 Schema 120、项目表或历史数据迁移。旧任务缺少轮次 ID 时，若线程已续跑，直接 Fork 会带入后续答复。本次修复在创建工作区前标记 `resume_failed` 并暂停，保留原任务，允许显式新开会话。未被续跑的旧线程仍可从末尾派生。

Antigravity 保留 ACP、独立模型目录和清理逻辑。性能采样未打开用户数据库或修改现有项目。跨代理与旧库行为仍须用候选中的混合代理、v116 和 v119 迁移用例确认。

## 迁移前后性能

每种方式各 5 组，每组两轮，按组交替先后顺序。表中为中位数。直接启动同版本原生 `codex.exe`，排除 Node 包装器、工作台和模型网络耗时。

| 调用方式 | 线程就绪 ms | 首个轮次事件 ms | 事件时工作集 MiB | 轮后工作集 MiB |
| --- | ---: | ---: | ---: | ---: |
| 旧进程冷启动 | 332.3 | 381.8 | 98.2 | 0 |
| 常驻进程冷启动 | 320.3 | 364.2 | 100.5 | 103.5 |
| 旧进程热启动 | 197.7 | 227.2 | 97.6 | 0 |
| 常驻进程热启动 | 27.9 | 32.8 | 104.8 | 104.8 |

热轮就绪时间减少 169.8 ms，首个轮次事件提前 194.4 ms。冷启动差距较小。热轮结束后单个常驻进程仍占用 104.8 MiB，多种权限策略同时使用时可能有多个进程。

采样步骤如下。

1. 每组每种方式使用新的临时 `CODEX_HOME` 和空工作目录，移除继承的 Codex 和 OpenAI 环境配置。模型提供方为回环地址的 Responses 服务，固定返回 `OK`，提示为 `Reply OK`。冷启动指该目录第一轮，未清空系统文件缓存。
2. 旧方式每轮按基线启动 `exec --ephemeral --json --skip-git-repo-check -c features.multi_agent=false -`。新方式启动 `app-server --disable multi_agent_v2` 并握手，每轮创建临时只读线程，启动轮次并在完成后取消订阅。第二轮沿用同一目录，新方式还沿用进程。
3. 从启动进程前计时，复用时从发送 `thread/start` 前计时。就绪点分别为 `thread.started` 和 `thread/start` 响应。首事件取 `turn.started` 和 `turn/started`，两列均从同一起点计算。该指标不代表首个模型文字片段。
4. 用 Windows `GetProcessMemoryInfo` 读取主进程 WorkingSetSize，分别在首事件和取消订阅后采样。旧进程退出后记 0。没有统计进程树峰值、长时间驻留或工作台端到端延迟。

## 常驻进程回收与老化

为控制常驻 `codex app-server` 进程的闲置内存占用与长驻老化风险，`ext/workbench-native/src/process/codex.rs` 为连接池实现了空闲回收与平滑排空轮换策略：

- 默认策略（`LifecyclePolicy::default()`）：`idle_ttl = 10 分钟`、`max_age = 4 小时`、`max_sessions = 100`。`Manager::default()` 自动采用默认值；测试可通过 `Manager::with_lifecycle` 注入毫秒级策略。
- 会话租约与活跃判定：连接状态在单一 `Registry` 锁内维护 `last_active_at`、`active_sessions`、`total_sessions`、`draining` 与 `pending`/`subscribers`，并仅在持锁时判定空闲。`Status::Starting`、存在未释放 `SessionLease`（`active_sessions > 0`）、`pending` 非空或存在未关闭 `Subscription` 均视为活跃，阻止误回收。
- 租约与订阅释放：`Manager::execute` 通过 `connect_session` 原子获取连接并持有 RAII `SessionLease` 直至 `thread/unsubscribe` 完成；若取消与 `thread/start` 写入竞态，租约会随 `InFlight::cancel_thread` 移入后台 `unsubscribe` 任务。`Subscription::drop` 立即清理对应与已关闭订阅、刷新 `last_active_at` 并唤醒回收协程。
- 平滑排空轮换：`connect` / `connect_with_policy` / `connect_session` 复用连接时在锁内刷新 `last_active_at`；若旧连接已达到 `max_age` 或 `max_sessions`，仅将其标记为 `draining`、从活跃连接池摘除并唤醒其回收协程，同时为新调用拉起新进程，绝不强杀在途会话或 RPC。
- 零轮询回收：`Client::run` 内的生命周期协程在检查条件前注册 `lifecycle_notify.notified()`，并在空闲时按 `sleep_until(min(last_active_at + idle_ttl, created_at + max_age))` 零轮询等待；一旦处于空闲且满足 `draining`、`max_age`、`max_sessions` 或 `idle_ttl` 任一条件，立即在持锁状态下关闭连接并终止进程树。

## 候选验证清单

以下命令留给候选阶段。在仓库根目录执行。默认测试使用临时数据，真实 CLI 用例单独启用。

```powershell
$manifest = 'ext/workbench-native/Cargo.toml'
cargo test --locked --manifest-path $manifest --lib -- codex process::models:: quota::tests validation::tests concurrent_analysis schema_migration antigravity
cargo test --locked --manifest-path ext/workbench-mobile-native/Cargo.toml --lib codex_catalog
nsh check
nsh test
nsh check mobile
nsh test mobile
nsh check web
nsh build --release
```

登录账号验收需使用支持图片和结构化输出的默认模型，订阅账号需能查询额度。两项合计发起四轮模型请求，会产生用量并在 CLI 的会话目录留下持久线程。建议使用独立登录的验收账号和目录。

```powershell
codex --version
cargo test --locked --manifest-path ext/workbench-native/Cargo.toml --lib tests::live_codex_ -- --ignored --test-threads=1
```

- `live_codex_coordinator_image` 检查账号与额度、图片能力、只读的绿色 PNG 识别和结构化结果。
- `live_codex_repair_usage` 每轮重开工作台状态。用两个随机标记区分首次执行和续跑，在新目录从首轮派生，核对返回的标记、线程身份与累计输出用量。Git 产物和增量入库由模拟调度回归覆盖。

本轮未执行上述命令。还未验证真实账号下的并行取消、网络中断恢复、跨 PC 调度、其他操作系统或实体手机。历史 [CLI 会话记录](antigravity-session.md) 只用于追溯迁移前行为。
