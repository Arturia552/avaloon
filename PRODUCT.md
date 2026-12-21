# Avalonz

<!-- impeccable:product-schema 1 -->

## Platform

web

界面是自有设计语言，由 NSH 控件绘制，不跟随 iOS / Android 原生规范。以 Windows 桌面应用发行，进程内 Rust 扩展执行本机任务并内置局域网直连网关与本地 Cloudflare Tunnel 入口（`127.0.0.1:8787` + 托管 `cloudflared`，无独立 `relay/` 中继服务）；同时提供基于 NSH 纯 TSX 构建的个人 Android / iOS 手机远程工作台。`nsh dev web --target web` 提供内存数据预览。

## Users

拥有 1 至 N 台个人 Windows PC 与个人 iOS / Android 手机、希望在本地 Git 仓库中通过多代理协作推进工程开发的个人开发者。产品采用纯个人多设备信任模型（仅限本人自有 PC `owner_pc` 与本人手机 `mobile`）：零外部协作者（`collaborator` / `reviewer`）角色、零仓库访问白名单或临时授权期限（ACL / TTL）、零多人在场状态（`activeViewers`）指示。

## Product Purpose

让仓库协调员对个人开发者的工程目标负责，从提问、澄清与计划拆分，一直跟进到独立 worktree 隔离执行、候选验证、非阻塞顾问式 AI 代码审查与可交付的代码变更，并让用户本人在个人多台 PC 与手机之间无缝接续决策和跨机接力。

## Positioning

面向个人开发者的多设备 Git 多代理研发工作台：统一联邦侧栏串联 1 至 N 台个人 Windows PC，支持跨 PC 直接远程操作、基于 `git bundle` 的单主所有权会话接力（Handoff）与三方补丁投递（不设跨机子任务算力/额度池卸载，不设 PR 式多人行内批次审查）。协调员在单页仓库会话中负责答疑、澄清、规划与增量派工，子任务在独立 Git worktree 中隔离开发并自动合成候选提交；内置 AI `candidateReview` 以非阻塞顾问模式运行；代码反馈统一使用行号范围 `"引用到对话"` 芯片（来自 Diff 或检查器 `"源码"` 页签）与桌面端源码直接微编辑（`Mod+S`）。任务、仓库与数据全部保留在个人 PC 本机，跨设备仅通过零域名局域网直连（Direct WS，不依赖 Tailscale）或桌面端内置 Cloudflare Tunnel 端到端加密互通。

## Operating Context

个人多 PC 仓库工作台：从统一联邦侧栏添加并操作本机或已配对自有 PC（`owner_pc`）上的 Git 仓库，或通过 `git bundle` 在个人 PC 间热迁移会话所有权与投递三方补丁。协调员在对话中自适应分流为直接答疑、选择题澄清、提交待确认计划或增量派工；用户可在输入框附带图片或文本附件、用 `$` 指定本机技能，在执行中追加或调整要求、停止分析或单项任务、重试，并在会话结束后发起复盘分析。候选处理卡片（`CandidateCard`）仅在会话区展示，默认收起为状态摘要与主交付操作，并按需在卡片内就地展开非阻塞顾问式 AI `candidateReview` 建议（可勾选派发返修，绝不锁定候选或阻塞合并/应用）、冲突与交付错误详情、刷新工作区、验证、简化改动及桌面端跨机操作。右侧统一三页签检查器（`任务记录 / 代码改动 / 源码`）在宽屏桌面与对话并排停靠，「任务记录」专注展示执行任务列表、任务详情与命令记录、已替换任务及候选合成记录，「代码改动」与「源码」提供多文件代码 Diff、桌面端源码直接微编辑（`Mod+S`）及 `"引用到对话"` 行级返修。

个人手机远程工作台：PC 在「设置 - 远程访问」开启零域名局域网加密直连，跨网场景按需启用内置本地 Tunnel 入口（`127.0.0.1:8787` + 托管 `cloudflared`）；6 位 SAS 配对校验自动识别 `自有 PC`（`owner_pc`）与 `本人手机`（`mobile`），无需填写角色或仓库权限范围表单。本人手机配对后可切换多台个人 PC，完整保留个人远程能力（对话推进、计划与选择题决策、在会话区候选处理卡片就地展开勾选顾问式 AI 审查建议派发返修及查看冲突/错误详情并完成验证/简化改动/合并分支或三方应用到工作区、在检查器查看任务记录与 Diff 及 `"引用到对话"`、相册与文件分片上传，以及次级菜单中的仓库终端 `RepoTerminal`、跨机会话接力与补丁投递 `PeerHandoffSheet`），并采用省电的前台按需拉取（Pull）重连、切后台 20 秒宽限本地通知与断网离线只读快照缓存。

## Capabilities and Constraints

仓库工作台支持本机已登录的 Codex CLI（App Server）与 Antigravity CLI（ACP），可分别为协调员与子任务执行代理选择提供方、模型和推理强度。附件支持常见图片与 UTF-8 / 带 BOM 的 UTF-16 文本，单文件上限 8 MiB、单次最多 16 个、合计 32 MiB。

仓库开发在独立 worktree 中写代码与验证，自动合成候选后即进入 `artifact_ready` 可交付态；可选的内置 AI `candidateReview` 作为非阻塞顾问通道运行（已移除 `awaiting_review_findings` 阻塞态与 `peer_reviews` 多人评审表），用户可在会话区候选处理卡片直接合并到分支、通过 `git apply --3way` 应用到工作区，或在卡片内就地展开勾选 AI 建议、结合 `"引用到对话"` 派发协调员返修，亦可在桌面端源码页签直接微调保存（`/source/read` 与 `/source/write`）。

SQLite（Schema 126）保存仓库会话、附件快照、子任务记录、顾问式候选审查记录、交付状态、远程配置及个人已授权设备（仅限 `owner_pc` 与 `mobile`）。独立无状态中继 `relay/` 与跨机算力池卸载 `offload` 已移除。存在在途任务或已开启远程访问时，关闭 PC 窗口会转入系统托盘继续运行，并支持 Windows 开机启动到托盘与远程期间防自动睡眠（允许息屏）。手机端采用单活跃连接省电架构（前台 Pull 重连 + 后台 20 秒宽限通知），每台 PC 最多缓存 10 个最近仓库会话详情（快照与代码改动共用 4 MiB）。

## Evidence on Hand

`desktop/App.tsx` 是桌面入口，`desktop/RepositoryWorkbench.tsx` 与 `desktop/CoordinatorPanel.tsx` 承载仓库会话与三页签检查器，`desktop/RemotePanel.tsx` 承载局域网直连、内置 Cloudflare Tunnel 配置与自动识别设备类型的 6 位 SAS 配对授权，`web/App.tsx` 是浏览器内存预览，`mobile/App.tsx`、`mobile/MobileShell.tsx`、`mobile/Workspace.tsx`、`mobile/PeerHandoffSheet.tsx` 与 `mobile/notifications.ts` 承载手机原生远程工作台、次级菜单工具与后台宽限本地通知。Rust 扩展中的 `ext/workbench-native/`（`repo/`、`retro.rs`、`handoff.rs`、`gateway/`）、`ext/workbench-protocol/` 与 `ext/workbench-mobile-native/` 负责仓库调度、候选验证交付、非阻塞 AI 审查、复盘、跨机接力与端到端加密网关（独立 `relay/` 与 `offload` 已移除）。`ext/workbench-native/` 测试、`desktop/` 测试与 `mobile/*.test.*` 覆盖核心状态与交互。

## Product Principles

- 改动必须可验证、可审查：子任务在独立 worktree 隔离执行，会话区候选处理卡片集中承载候选状态、交付操作及按需就地展开的非阻塞 AI 审查建议、冲突与交付错误详情；检查器完整保留执行任务与命令记录、已替换任务、候选合成记录、代码改动 Diff 与源码，代码反馈统一通过 `"引用到对话"` 或桌面源码直改闭环。
- 协调员对开发目标负责，按需规划与派工；中途调整要求、停止、重试和个人跨 PC 会话接力均保留可复用进度与已完成的任务产物。
- 个人多端状态可接续：重启、驻留托盘、长会话以及在多台个人 PC 与手机（Pull 重连 + 后台宽限通知 + 离线缓存）之间切换后，阅读位置、草稿、缓存快照和任务记录都能找回。
- 纯个人信任边界与本机优先：所有仓库、任务与数据均留在用户自有 PC 本机，仅信任本人配对的 `owner_pc` 与 `mobile`；局域网直连与内置公网隧道全程端到端加密，不依赖独立中继服务器。
