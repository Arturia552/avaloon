# Avalonz

<!-- impeccable:product-schema 1 -->

## Platform

web

界面是自有设计语言，由 NSH 控件绘制，不跟随 iOS / Android 原生规范。以 Windows 桌面应用发行，进程内 Rust 扩展执行本机任务并内置局域网直连网关与本地 Cloudflare Tunnel 入口（`127.0.0.1:8787` + 托管 `cloudflared`，无独立 `relay/` 中继服务）；同时提供基于 NSH 纯 TSX 构建的个人 Android / iOS 手机远程工作台。`nsh dev web --target web` 提供内存数据预览。

## Users

拥有 1 至 N 台个人 Windows PC 与个人 iOS / Android 手机、希望在本地 Git 仓库中通过多代理协作推进工程开发的个人开发者。产品采用纯个人多设备信任模型（仅限本人自有 PC `owner_pc` 与本人手机 `mobile`）：零外部协作者（`collaborator` / `reviewer`）角色、零仓库访问白名单或临时授权期限（ACL / TTL）、零多人在场状态（`activeViewers`）指示。

## Product Purpose

让仓库协调员对个人开发者的工程目标负责，支持在空闲时与「原生对话」双向热切换，并从提问、澄清与计划拆分一直跟进到三档任务工作区执行（`readonly` 只读、`direct` 主工作区原地修改、`worktree` 隔离工作区）、公告板与 Loopback MCP 实时协作、非阻塞视觉验收与顾问式 AI 代码审查、仓库级跨会话持久记忆沉淀以及可交付的代码变更，同时让用户本人在个人多台 PC 与手机之间无缝接续决策和跨机接力。

## Positioning

面向个人开发者的多设备 Git 多代理研发工作台：统一联邦侧栏串联 1 至 N 台个人 Windows PC，支持跨 PC 直接远程操作、基于 `git bundle` 的单主所有权会话接力（Handoff，同步公告板帖子与附件快照并幂等合并生效中的仓库记忆）与三方补丁投递（不设跨机子任务算力/额度池卸载，不设 PR 式多人行内批次审查）。协调员在单页仓库会话中负责答疑、澄清、规划与增量派工，空闲时可在编排模式与「原生对话」间双向切换；子任务按需以 `readonly`、`direct` 或默认 `worktree` 三档工作区模式执行，并通过进程内回环 MCP 服务（`workbench_board`）共享会话公告板与仓库级持久记忆；内置 AI `candidateReview` 与 `CandidateCard` 视觉证据验收闭环均以非阻塞模式运行；代码反馈统一使用行号范围 `"引用到对话"` 芯片（来自 Diff 或检查器 `"源码"` 页签）、公告板帖子 `"引用到对话"` / `"带图返修"` 与桌面端源码直接微编辑（`Mod+S`）。任务、仓库与数据全部保留在个人 PC 本机，跨设备仅通过零域名局域网直连（Direct WS，不依赖 Tailscale）或桌面端内置 Cloudflare Tunnel 端到端加密互通。

## Operating Context

个人多 PC 仓库工作台：从统一联邦侧栏添加并操作本机或已配对自有 PC（`owner_pc`）上的 Git 仓库，或通过 `git bundle` 在个人 PC 间热迁移会话所有权与投递三方补丁。协调员在对话中自适应分流为直接答疑、选择题澄清、提交待确认计划或增量派工，并在会话空闲且无未交付候选时支持与「原生对话」双向切换；用户可在输入框附带图片或文本附件、用 `$` 指定本机技能，在执行中追加或调整要求、停止分析或单项任务、重试，并在会话结束后发起复盘分析或点击「保存为复盘规则」沉淀为仓库记忆。子任务按 `readonly`（只读）、`direct`（主工作区原地修改，记录前后工作区树快照）或 `worktree`（隔离工作区）执行：全为非 `worktree` 任务时直接收敛为 `completed`，含 `worktree` 产物时自动合成候选进入 `artifact_ready`。候选处理卡片（`CandidateCard`）仅在会话区展示，默认收起为状态摘要与主交付操作，当前版本公告板含图片附件时非阻塞展示「视觉证据」缩略图条（支持灯箱预览、「查看原帖」直达公告板与「带图返修」带图回填输入框），并按需在卡片内就地展开非阻塞顾问式 AI `candidateReview` 建议（可勾选派发返修，绝不锁定候选或阻塞合并/应用）、冲突与交付错误详情、刷新工作区、验证、简化改动及桌面端跨机操作。桌面端右侧统一四页签检查器（`任务记录 / 公告板 / 代码改动 / 源码`）与对话并排停靠：「任务记录」专注展示执行任务列表（含工作区模式徽标与休眠态人工「唤醒」）、任务详情与命令记录、已替换任务及候选合成记录；「公告板」展示置顶活跃契约、多维度筛选（`全部 / 附件/视觉 / 契约 / 阻塞与告警 / 交接`）、图片/文本附件预览与发帖附图、`@任务`/`@lead`/`@all` 协作唤醒、Watchdog 告警、「引用到对话」及「沉淀为记忆」；「代码改动」与「源码」提供多文件代码 Diff、桌面端源码直接微编辑（`Mod+S`）及 `"引用到对话"` 行级返修。桌面顶栏、命令面板与公告板均提供「仓库记忆」入口与待审提议计数徽标，统一管理跨会话持久记忆（`生效中 / 待审核提议 / 已归档`、置顶、替代、归档、来源追溯与导出 Markdown）。

个人手机远程工作台：PC 在「设置 - 远程访问」开启零域名局域网加密直连，跨网场景按需启用内置本地 Tunnel 入口（`127.0.0.1:8787` + 托管 `cloudflared`）；6 位 SAS 配对校验自动识别 `自有 PC`（`owner_pc`）与 `本人手机`（`mobile`），无需填写角色或仓库权限范围表单。本人手机配对后可切换多台个人 PC，完整保留个人远程能力（对话推进、「原生对话」空闲双向切换、计划与选择题决策、在会话区候选处理卡片查看非阻塞「视觉证据」与「带图返修」并就地展开勾选顾问式 AI 审查建议派发返修及查看冲突/错误详情并完成验证/简化改动/合并分支或三方应用到工作区、在移动端检查器 `任务记录 / 公告板 / 代码改动` 查看任务与唤醒休眠任务、发帖附图与「沉淀为记忆」、查看 Diff 及 `"引用到对话"`、通过顶栏待审浮岛或「更多」菜单与公告板入口管理「仓库记忆」及在复盘中「保存为复盘规则」、相册与文件分片上传，以及次级菜单中的仓库终端 `RepoTerminal`、跨机会话接力与补丁投递 `PeerHandoffSheet`），并采用省电的前台按需拉取（Pull）重连、切后台 20 秒宽限本地通知（含 Watchdog L3 暂停提醒）与断网离线只读快照缓存。

## Capabilities and Constraints

仓库工作台支持本机已登录的 Codex CLI（App Server）与 Antigravity CLI（ACP），可分别为协调员与子任务执行代理选择提供方、模型和推理强度。聊天与公告板附件均支持常见图片（PNG / JPEG / GIF / BMP / WebP）与 UTF-8 / 带 BOM 的 UTF-16 文本，单文件上限 8 MiB、单次最多 16 个、合计 32 MiB。

任务支持三档工作区模式：`readonly`（只读沙箱，不改文件、无候选）、`direct`（主工作区原地修改并保留 `direct_snapshot` 树快照，路径冲突的并发直改任务自动串行，不走候选合并）与 `worktree`（默认，独立 Git worktree 写代码与验证，自动合成候选进入 `artifact_ready` 可交付态；仅含非 `worktree` 任务的会话完成后直接收敛至 `completed`）。进程内回环 Streamable HTTP MCP 服务（`workbench_board`，`http://127.0.0.1:<port>/mcp`，按次颁发 RAII Bearer 令牌并按 `Coordinator` / `Worker` / `Observer` 鉴权，同步接入协调员、子任务与原生对话只读观察者）向 Codex 与 Antigravity 双引擎暴露 7 个工具：`board_read`（默认仅返附件元信息，按需 `includeImages: true` 附带最多 4 张、单张 2 MiB、总计 4 MiB 的受限 MCP `image` 块，超限自动缩略降采样）、`board_post`（支持工作区/仓库沙箱内文件快照为 `board-file:<id>` 附件，拦截越界/符号链接/`.git`/句柄注入）、`board_sleep`（水位线原子防丢唤醒休眠）、`memory_read`（全员可读当前仓库生效记忆）、`memory_propose`（仅协调员可提交待审提议，幂等去重且单仓库上限 64 条待审）、`context_search`（全员只读 FTS5 trigram + 短词回退检索历史消息/公告板/验证与时间线/仓库记忆，严格隔离当前仓库与会话）与 `context_read`（全员只读按 UTF-8 字符偏移分页读取无损原文与当前会话交接胶囊）。会话交接胶囊（`session_capsules`）与零 LLM 成本增量观察日志（`session_observations`，超软阈值确定性 Reflector 压缩）支持协调员与原生对话 75% 主动上下文滚动重建（热线程 `< 92%` 时发无 MCP 结构化胶囊提取轮次，失败/超限自动降级为确定性合成，新线程注入胶囊 + 水印后尾部记录并提示无损回查）。公告板具备发帖与唤醒硬熔断（单任务 24 帖、单会话 200 帖、单任务 6 次唤醒、3 次返工唤醒、3 轮 A-B 乒乓）、`@lead` 受控升级（同 rev 15 秒冷却、上限 3 次）以及零常驻 LLM 的确定性团队 Watchdog（0 延迟检测互等环路 / 孤儿休眠 / 全员休眠死锁，30 秒周期扫描 5 分钟休眠超时与 3 分钟未决 blocker，按 L1 轻推 -> L2 `@lead` 升级 -> L3 暂停并通知用户递进）。

可选的内置 AI `candidateReview` 与公告板视觉证据条（`CandidateVisualEvidence`）均作为非阻塞通道运行（已移除 `awaiting_review_findings` 阻塞态与 `peer_reviews` 多人评审表），用户可在会话区候选处理卡片直接合并到分支、通过 `git apply --3way` 应用到工作区，或在卡片内就地展开勾选 AI 建议、结合视觉证据「带图返修」与 `"引用到对话"` 派发协调员返修，亦可在桌面端源码页签直接微调保存（`/source/read` 与 `/source/write`）。仓库级跨会话持久记忆（`repo_memories`）支持 6 类语义分类（`architecture` / `contract` / `decision` / `convention` / `pitfall` / `workflow`）与 5 种状态（`proposed` / `active` / `superseded` / `archived` / `rejected`），提供 8 个 `/memory/*` 路由；协调员（含编排模式与「原生对话」启动/回退恢复）按预算注入生效记忆（默认最多 32 条 / 6,000 字符），子任务仅注入已置顶的核心生效记忆（默认最多 12 条 / 2,400 字符），人工审核采纳后生效。

SQLite（Schema 131，首次启动自动将版本 120 至 130 升级到 131、幂等回填 FTS5 索引并校验外键完整性，不兼容库拒绝打开）保存仓库会话、聊天与公告板附件快照（`board_post_files`）、子任务记录、会话公告板帖子与游标（`board_posts` / `board_cursors`）、仓库级持久记忆（`repo_memories`）、会话交接胶囊与增量观察日志（`session_capsules` / `session_observations`）、4 张独立 FTS5 trigram 无损回查虚表（`messages_fts` / `board_posts_fts` / `timeline_fts` / `repo_memories_fts`）、顾问式候选审查记录、交付状态、远程配置及个人已授权设备（仅限 `owner_pc` 与 `mobile`）。独立无状态中继 `relay/` 与跨机算力池卸载 `offload` 已移除。存在在途任务或已开启远程访问时，关闭 PC 窗口会转入系统托盘继续运行，并支持 Windows 开机启动到托盘与远程期间防自动睡眠（允许息屏）。手机端采用单活跃连接省电架构（前台 Pull 重连 + 后台 20 秒宽限通知），每台 PC 最多缓存 10 个最近仓库会话详情（快照含公告板帖子与代码改动共用 4 MiB）。

## Evidence on Hand

`desktop/App.tsx` 与 `desktop/WorkbenchApp.tsx` 是桌面入口，`desktop/RepositoryWorkbench.tsx`、`desktop/CoordinatorPanel.tsx`、`desktop/components/RepoInspector.tsx`、`desktop/components/RepoInspectorTasks.tsx`、`desktop/components/RepoInspectorBoard.tsx`、`desktop/components/CandidateCard.tsx`、`desktop/components/CandidateVisualEvidence.tsx`、`desktop/components/RepoMemoryDialog.tsx`、`desktop/components/RetrospectiveDialog.tsx` 及独立 Store 模块（`desktop/store/repoMemoryStore.ts`、`desktop/store/boardAttachments.ts`）承载仓库会话、四页签检查器、公告板视觉验收与仓库记忆治理；`desktop/RemotePanel.tsx` 承载局域网直连、内置 Cloudflare Tunnel 配置与自动识别设备类型的 6 位 SAS 配对授权；`web/App.tsx` 是浏览器内存预览；`mobile/App.tsx`、`mobile/MobileShell.tsx`、`mobile/Workspace.tsx`、`mobile/PeerHandoffSheet.tsx` 与 `mobile/notifications.ts` 承载手机原生远程工作台、移动端检查器（`任务记录 / 公告板 / 代码改动`）、次级菜单工具与后台宽限本地通知。Rust 扩展中的 `ext/workbench-native/` 采用薄门面按职责拆分子模块：`repo/board.rs`（`board/{types,posts,attachments,sleep,tests}.rs`）、`repo/memory.rs`、`repo/memory_routes.rs`、`repo/context_recall.rs`、`repo/capsule.rs`、`repo/coordinator.rs`（`coordinator/{escalation,native,context,provider,usage,tests}.rs`）、`repo/watchdog.rs`、`board_mcp.rs`（`board_mcp/{http,tools,tests}.rs`）、`retro.rs`、`handoff.rs` 与 `gateway/`，连同 `ext/workbench-protocol/` 与 `ext/workbench-mobile-native/` 负责仓库调度、三档工作区执行、公告板与回环 MCP 无损回查、会话交接胶囊重建、候选验证交付、非阻塞视觉验收与 AI 审查、仓库持久记忆、复盘、跨机接力与端到端加密网关（独立 `relay/` 与 `offload` 已移除）。`ext/workbench-native/` 测试、`desktop/` 测试与 `mobile/*.test.*` 覆盖核心状态与交互。

## Product Principles

- 改动必须可验证、可审查：任务按 `readonly` / `direct` / `worktree` 三档工作区明晰边界，会话区候选处理卡片集中承载候选状态、交付操作、非阻塞「视觉证据」条及按需就地展开的非阻塞 AI 审查建议、冲突与交付错误详情；四页签检查器（`任务记录 / 公告板 / 代码改动 / 源码`，移动端提供前三项）完整保留执行任务与命令记录、会话公告板协作与附件、已替换任务、候选合成记录、代码改动 Diff 与源码，代码与视觉反馈统一通过 `"引用到对话"`、「带图返修」或桌面源码直改闭环。
- 协调员对开发目标负责，按需规划、空闲与「原生对话」双向切换并派工；公告板、休眠唤醒、硬熔断与确定性 Watchdog 保障多代理协同可控不空转；中途调整要求、停止、重试和个人跨 PC 会话接力均保留可复用进度、公告板证据、已生效仓库记忆与已完成的任务产物。
- 知识沉淀人工把关、跨会话自动复用：协调员提议记忆默认进入待审队列，经用户一键采纳、或从公告板「沉淀为记忆」与复盘「保存为复盘规则」确认后生效，协调员自动注入生效记忆、子任务仅注入置顶核心记忆。
- 个人多端状态可接续：重启、驻留托盘、长会话以及在多台个人 PC 与手机（Pull 重连 + 后台宽限通知 + 离线缓存）之间切换后，阅读位置、草稿、缓存快照（含公告板帖子）、仓库记忆状态和任务记录都能找回。
- 纯个人信任边界与本机优先：所有仓库、任务与数据均留在用户自有 PC 本机，仅信任本人配对的 `owner_pc` 与 `mobile`；局域网直连、内置公网隧道全程端到端加密，回环 MCP 仅绑定 `127.0.0.1` 并实行按次令牌鉴权与路径沙箱隔离，不依赖独立中继服务器。
