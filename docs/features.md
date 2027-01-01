# Avaloon 功能文档

Avaloon 是一款面向个人开发者的多设备 Git 仓库多代理工程工作台，覆盖用户本人的 1 至 N 台 Windows PC（内置局域网直连网关、本地 Tunnel 入口与托管 `cloudflared`）以及个人原生手机远程工作台（Android / iOS）。产品采用纯个人多设备信任边界（仅限本人自有 PC `owner_pc` 与本人手机 `mobile`；无外部协作者或审查员角色、无仓库白名单/有效期授权、无多人在场状态指示，独立无状态中继 `relay/` 已移除）。所有任务执行、代码仓库修改与数据持久化均在用户自有 PC 本机完成，支持「原生对话」空闲双向切换、三档任务工作区模式（`readonly` / `direct` / `worktree`）、四页签检查器（`任务记录 / 公告板 / 代码改动 / 源码`，移动端提供前三项）、会话公告板与回环 MCP 协作（含休眠唤醒与确定性 Watchdog）、公告板附件与 `CandidateCard` 非阻塞视觉验收闭环、仓库级跨会话持久记忆、跨 PC 统一联邦侧栏、单主所有权会话热接力（Handoff）、三方补丁直投、非阻塞顾问式 AI 代码审查、统一 `"引用到对话"` 代码反馈与桌面源码直接微编辑（`Mod+S`），以及手机端全功能个人远程接续。

---

## 1. 产品形态与运行架构

| 组件 | 入口与形态 | 职责 |
| :--- | :--- | :--- |
| Windows 桌面端 | `desktop/` + `ext/native` | 主工作台界面（TSX 纯 UI 层）与进程内 Rust 原生扩展，负责本机与个人多 PC 联邦侧栏、代理 CLI 调度、SQLite（Schema 136）持久化、三档工作区与 Git worktree 管理、会话公告板与回环 MCP 服务（`board_mcp/`）、会话画布（`repo/canvas.rs`）、共生猫灵全栈引擎与 Win32 桌面传感器（`repo/pet.rs` / `pet_engine.rs` / `pet_desktop_sensor.rs`）、确定性团队 Watchdog（`repo/watchdog.rs`）、仓库级持久记忆（`repo/memory.rs` / `repo/memory_routes.rs`）、稳定默认端口（`41821`）局域网与可选 `100.64.0.0/10` 虚拟内网直连（Direct WS）、内置本地 Tunnel 入口（`127.0.0.1:8787`）与托管 `cloudflared`、每设备独立入站票据鉴权、单连接双向复用（`CAP_BIDIR`）连接池 `PeerPool`、两阶段幂等防裂脑 Handoff（`/handoff/dispatch`），以及全部口令解析/参数校验/远端附件路径改写等 Rust 核心下沉能力 |
| 手机原生工作台 | `mobile/` + `ext/mobile-native`（NSH 纯 TSX 原生应用） | Android / iOS 独立安装包，复用仓库工作台核心交互，支持基于 Rust `MobileNative.parsePairToken` 的单口令/扫码/局域网快速配对（自动识别设备类型）、每设备独立 `client_ticket` 自动升级持久化、多台个人 PC 切换、「原生对话」空闲切换、移动端检查器（`任务记录 / 公告板 / 代码改动 / 画布`）、非阻塞视觉证据与「仓库记忆」治理、共生猫灵原生 60fps 物理伴随与 `/pet/state` 离线缓存翻阅、全套个人远程操作（含次级菜单终端与 300 秒超时跨机接力）、前台按需拉取（Pull）省电重连与 20 秒后台宽限本地通知、相册与文件分片上传、离线只读缓存 |

> 说明：旧版独立无状态中继服务目录 `relay/` 已移除；远程连接统一由桌面端零域名局域网直连（Direct WS）与桌面端内置本地 Tunnel 入口（`127.0.0.1:8787` + 托管 `cloudflared`）承载。Rust 原生核心按薄门面拆分职责子模块：`repo/board.rs`（`board/{types,posts,attachments,sleep,tests}.rs`）、`repo/memory.rs` + `repo/memory_routes.rs`、`repo/pet.rs`（`pet/{types,store,forage,brain}.rs`）、`repo/coordinator.rs`（`coordinator/{escalation,native,tests}.rs`）与 `board_mcp.rs`（`board_mcp/{http,tools,tests}.rs`），前端公告板附件、视觉证据、仓库记忆与共生猫灵均由独立组件与 Store 模块承载。

### 支持的本机代理 CLI

- 工作台沿用本机登录态。Codex 通过常驻 App Server 执行，Antigravity 通过 ACP 执行。若 Antigravity 的模型列表中包含 Claude，可在该提供方下选用。
- Codex 协调和审查采用只读策略，写任务继承本机权限。模型、推理强度和输入类型来自当前 CLI。订阅额度由账号协议提供，API Key 账号没有订阅窗口。详见 [Codex 架构与验收](codex-integration.md)。
- 可分别为**协调员**与**子任务执行代理**选择不同的提供方、模型及推理强度（`effort`）。
- 在侧栏「设置」的「运行环境」可查看当前版本、SQLite Schema 版本、Git 版本、Codex 和 Antigravity 的 CLI 就绪状态、数据目录路径与运行中任务数。

---

## 2. Git 仓库会话与代码交付

从侧栏添加并选择本机（或已配对个人 PC）Git 仓库即可进入单页仓库工作台，结合桌面端右侧统一四页签检查器（`任务记录 / 公告板 / 代码改动 / 源码`；移动端检查器提供 `任务记录 / 公告板 / 代码改动`）完成从原生直聊、提问、规划、三档工作区并行开发、公告板协作到候选视觉验收、审查、仓库记忆沉淀与合并的完整研发闭环。

### 2.1 协调员自适应调度、原生对话空闲互切与需求控制

- **自适应分流**：协调员根据消息意图自动分流为直接答疑（不打断在途任务）、发起选择题澄清、给出待确认结构化计划或直接增量派工。
- **「原生对话」空闲双向热切换**：会话设置菜单提供「原生对话」开关（对应 `/coordinator` 的 `set-read-only` 操作），开启后直连原生 Agent（Codex / Antigravity）对话而不触发任务编排；首次启动或回退/紧凑恢复时自动注入当前仓库的生效记忆及近期对话/已完成任务摘要（续跑线程时跳过重复注入）。当会话处于空闲态（无进行中或排队分析、无待确认计划、无 `running` / `waiting` / `sleeping` 活跃任务、无构建/交付/迁移操作）时，可在「原生对话」与编排模式间随时双向切换；若存在尚未交付的候选提交，需先将候选合并到目标分支，再切回「原生对话」。切入编排模式且无候选时自动刷新仓库分支与 `HEAD` 基线；切回原生对话后历史「任务记录」与「公告板」保持只读可查。
- **执行中调整要求**：需求中途追加或调整要求时，保留仍适用的已完成或进行中任务进度，被替换任务归档折叠进历史记录；分析阶段支持一键「停止分析」。
- **结构化选择题卡片**：当协调员需要用户决策时，在消息下方展示单选或多选卡片（含推荐项与理由说明）。点选后即时写入当前会话草稿，保留手写文字、附件与代码引用；支持改选、清空或「暂时搁置」，按发送才提交为关联答复。等待作答期间，不依赖该决定的独立任务照常继续运行。
- **会话管理与草稿持久化**：需求按状态在侧栏自动归类为「待你决定」「进行中」「排队」「最近」，支持会话重命名与安全删除（自动中止子进程并清理对应 worktree）。按仓库会话自动保存未发送草稿、待发附件与代码引用，关窗重开或发送失败时自动保留。

### 2.2 附件与消息内指定技能 (`$skill`)

- **附件上传与预览**：支持点击附件按钮、拖放或直接粘贴截图，随消息附加常见图片（PNG / JPEG / GIF / BMP / WebP）以及 UTF-8 / 带 BOM 的 UTF-16 文本文档。单文件上限 **8 MiB**，单次发送最多 **16 个文件**，合计不超过 **32 MiB**。图片附件可在会话、公告板与视觉证据条中直接点击灯箱放大预览。
- **消息内指定技能 (`$skill`)**：在输入框键入 `$` 后继续输入名称，可筛选本机已启用的文件型技能（支持方向键选择、Enter 插入、Esc 收起或点击候选，单条消息可指定多个技能）。发送后点击消息中的技能标签可展开用途说明；代码块、行内代码与转义 `$` 按原文发送。
- **技能来源**：工作台依次扫描仓库的 `.agents/skills` 和 `.codex/skills`，仓库技能可覆盖同名内置技能。个人技能来自工作台数据目录下的 `user-skills`、`$CODEX_HOME/skills`（默认 `~/.codex/skills`）及 `~/.agents/skills`。工作台还会合并 Codex `skills/list` 返回的已启用文件型技能。

### 2.3 三档任务工作区模式与四页签检查器

- **三档任务工作区模式（`readonly` / `direct` / `worktree`）**：协调员协议（版本 6）为每个子任务指定工作区模式，前端在混合或非默认场景展示对应模式徽标：
  - **`readonly`（只读）**：在当前仓库目录以只读模式（`CodexPolicy::ReadOnly`，沿用本机 CLI 沙箱与审批配置，由职责约束不修改仓库文件）执行，不创建独立 worktree，阶段为「只读分析中 -> 整理摘要」，不产生 Diff 或候选提交。
  - **`direct`（主工作区）**：直接在当前工作区原地编辑，复用本地未提交改动与构建缓存；执行前后分别捕获 Git 工作区树快照（`refs/avaloon/direct/...` 与 `direct_snapshot` 时间线事件，阶段为「捕获主工作区快照 -> 整理变更快照」），支持在「代码改动」页签查阅 Diff；路径存在冲突的并发 `direct` 任务自动串行调度；改动已直接落盘，不走候选合并流程。
  - **`worktree`（隔离工作区，默认）**：在独立 Git worktree 中隔离开发并整理提交，依次展示「等待依赖」「准备工作区」「准备环境」「编写中」「整理提交」等实时阶段，完成后参与候选合成、验证与分支合并。
- **混合会话收敛规则**：所有启用任务完成后，若包含 `worktree` 产物（或保留的简化检查点），后台自动合成总候选提交进入 `artifact_ready`；若会话全部任务均为 `readonly` 或 `direct`（无 `worktree` 产物），则直接收敛为 `completed`，无需人工合并。
- **统一四页签检查器（`任务记录 / 公告板 / 代码改动 / 源码`）**：
  - 「任务记录」专注展示执行任务列表（含模式徽标、休眠状态摘要与人工「唤醒 / 唤醒任务」按钮）、任务详情（交付说明、环境准备、每条命令的耗时/退出码/输出与增删改文件清单）、已替换任务折叠区以及候选合成记录（合成步骤、验证耗时与失败信息），支持单项停止与重试，不再重复展示候选处理卡片。
  - 「公告板」承载会话级多代理协作流的人类只读视图（详见 2.4 节）。
  - 「代码改动」提供多文件 Diff、字词级高亮、宽屏对比与 `"引用到对话"`；「源码」（仅桌面端）支持并排浏览与 `Mod+S` 轻量直改。
- **冲突自动解决与 NSH / Rust 构建约束**：遇到多任务合成、返修重合成或保留简化检查点续合冲突时，工作台自动调用子代理尝试解决冲突并由协调员复核，成功后在会话区候选卡片给出非阻塞提示并支持就地展开涉及文件直达 Diff，失败时保留冲突现场与失败原因并支持「重试解决冲突」。对 NSH 项目的 TS/TSX 改动，子任务提交时使用匹配工具链的 `tsc` 检查源码，缺少声明时标记「类型检查待候选验证」并在候选阶段统一补验（每仓库最多保留 16 份声明缓存）；子任务中会拦截 `nsh check`、`nsh test`、构建及其已知 npm 脚本，修改 Rust 后可执行 `cargo check --manifest-path <受影响的 Cargo.toml>`。

### 2.4 公告板、Loopback MCP 协作、休眠唤醒与确定性 Watchdog

- **进程内 Loopback Streamable HTTP MCP 服务（`avaloon_board`）**：
  - 监听本机回环 `http://127.0.0.1:<port>/mcp`（JSON-RPC 2.0 over Streamable HTTP），动态注入 Codex（App Server）与 Antigravity（ACP，配工具白名单）会话；每次执行颁发作用域受限的 Bearer 令牌，按主体区分权限：`Coordinator`（读写/置顶任意帖、发 `decision` 帖、读写/提议仓库记忆、不可休眠）、`Worker`（绑定任务 ID / key / attempt 与三档工作区，可读写/发帖/休眠/读记忆，不可置顶、不可发 `decision`、不可提议记忆）与 `Observer`（如候选审查员，仅可调用不推进游标的 `board_read` 与 `memory_read`）。
  - 暴露 5 个工具（`BOARD_MCP_TOOL_NAMES`）：
    1. **`board_read`**：按读游标增量分页或条件筛选（`afterId`、`advanceCursor`、`kinds`、`authorKey`、`mention`、`replyTo`、`pinnedOnly`、`includeSuperseded`、`limit`）读取当前会话公告板。默认仅返回附件元信息；显式传入 `includeImages: true` 时按需附带受限 MCP `image` 块（单次最多 **4 张**、单张上限 **2 MiB**、累计上限 **4 MiB**，超限通过缩略图降采样回退并在 `structuredContent` 返回 `includedImages` 与 `omittedImages`）。
    2. **`board_post`**：发布公告板帖子，支持 9 种语义类型（`contract` / `decision` / `question` / `answer` / `request` / `handoff` / `blocker` / `status` / `notice`）、`mentions`、`replyTo`、`supersedes`、`pinned`（仅协调员）及 `attachments`（仅允许调用者工作区或仓库根目录内文件，严格拦截路径越界、符号链接逃逸、`.git` 目录与句柄注入，验证后与帖子原子落库为不可变 `board-file:<id>` 快照，上限 16 文件 / 单文件 8 MiB / 合计 32 MiB）。作者身份强制绑定令牌，不可伪造。
    3. **`board_sleep`**（仅 Worker）：传入 `afterPostId` 水位线、`reason` 与可选 `waitFor` 声明休眠等待意图并释放执行槽位；提交 `sleeping` 前原子校验水位线后是否已有相关新帖（含 `@提及`、回复、`contract`/`decision`/置顶帖、目标作者或上游 `handoff`），若已到达则中止休眠并返回新帖（`AbortedNewPosts`），保证零丢唤醒。
    4. **`memory_read`**：全员可读当前仓库的持久记忆（按 `root` 隔离，默认仅返回 `active`，支持 `statuses`、`kinds`、`tag`、`search`、`pinnedOnly`、`includeProposed`、`limit` 过滤并返回 `pendingProposalCount`）。
    5. **`memory_propose`**（仅协调员）：提议待审核仓库记忆（自动绑定 `author_kind = coordinator`、`status = proposed`、`pinned = false` 与当前 `source_session_id`，幂等去重，单仓库待审上限 **64 条**）。
- **公告板人类只读视图、人工唤醒、熔断与受控升级**：
  - 公告板面向人类保持只读（不提供底部发帖框、附件草稿上传、帖子「回复」与「置顶 / 取消置顶」；用户侧 `/coordinator` 仅保留 `wake-task` 动作）。用户可在检查器「公告板」查看「置顶活跃契约」、按 `全部 / 附件/视觉 / 契约 / 阻塞与告警 / 交接` 筛选并灯箱预览图片附件，对帖子或 `@你` 提醒横幅执行「引用到对话」（自动带入正文与截图到主对话输入栏）、「沉淀为记忆」，或直接点击「唤醒」拉起休眠中的作者任务。
  - `@all` 通知全部运行中任务但不唤醒休眠任务；`@lead` / `@coordinator` 触发受控只读协调员升级（同一会话 `rev` 内默认 **15 秒**冷却、最多 **3 次**升级）。
  - 硬熔断阈值（`BoardCircuitLimits`）：单任务发帖上限 **24 条**、单会话发帖上限 **200 条**、单任务总唤醒上限 **6 次**、已完成任务返工唤醒上限 **3 次**、A-B 往返乒乓唤醒上限 **3 轮**。
- **确定性团队 Watchdog（零常驻 LLM）**：
  - 在任务调度、休眠与终态转换时 **0 延迟**检测结构性停滞：`WaitCycle`（互等环路）、`OrphanSleep`（等待目标已结束或不可达的孤儿休眠）与 `AllSleepingDeadlock`（全员休眠死锁）。
  - 后台轻量周期扫描（默认 **30 秒**）检测 `SleepTimeout`（休眠超过 **5 分钟**）与 `UnresolvedBlocker`（Worker `blocker` 帖滞留超过 **3 分钟**未获裁决或回复）。
  - 按 **L1**（发公告板轻推帖并唤醒/通知相关任务）-> **L2**（受控 `@lead` 协调员升级，时间递进步长默认 1 分钟）-> **L3**（自动暂停会话并触发 `attention` 通知与移动端推送）三级渐进介入。

### 2.5 候选验证、按需测试与会话复盘

- 合成候选后即可查看 Diff，工作台按改动范围选择模块检查。明确要求提前全量测试时，在候选上执行完整验证。
- 合并时验证最终要交付的提交。仓库可用 `git config --local workbench.verify` 配置验证命令，并用 `git config --local workbench.verifyEnvironment` 标记外部依赖环境以跨会话复用通过记录。缺少可用命令时，可在补测卡片中填写命令，或显式选择跳过本次测试。自由文本消息用于继续讨论。
- **会话复盘分析与复盘规则沉淀**：对已结束的仓库会话发起复盘，按每次执行分别统计活跃阶段耗时、关键路径与命令执行统计。交付队列等待单列，时间线无法解释的空档标为无执行或等待记录。每轮候选可查看验证复用或重跑的原因、各步骤耗时，以及失败输出中记录的首个失败用例和最后观测状态，并可将改进建议一键回填为新需求，或点击「保存为复盘规则」基于复盘数据预填表单并关联 `sourceSessionId` 直接沉淀为当前仓库的持久记忆（写入 `/memory/create`）。

### 2.6 视觉证据验收闭环、非阻塞 AI 审查、源码直改与候选合并

- **公告板附件与 `CandidateCard` 非阻塞视觉验收闭环**：
  - 公告板附件持久化为 `board_post_files` 快照（句柄 `board-file:<id>`），`/attachments/preview` 原生支持预览与缩放。公告板图片在帖子卡片内以自适应媒体网格展示并支持灯箱浏览。
  - 当当前会话版本的公告板存在图片附件（例如子任务执行 UI 验证后通过 `board_post` `attachments` 附带的页面截图）时，会话区候选处理卡片（`CandidateCard`）自动渲染紧凑、非阻塞的「视觉证据」条（`CandidateVisualEvidence`）：展示缩略图画廊、张数与帖子计数及最新帖摘要，支持灯箱看大图、一键「查看 `#<id>` / 查看原帖」跳转公告板定位，以及一键「带图返修」将原帖说明与截图快照自动带入主输入栏派发协调员返修。整个视觉验收通道绝不阻塞验证或合并。
- **Diff 检查器**：支持多文件统一补丁折叠视图与单文件对比切换，支持中日韩字词级行内高亮，桌面端支持宽屏并排审查改动（不设 PR 式行内批次同行评审或通过/退回审批流）。
- **会话区候选处理卡片与非阻塞顾问式 AI 代码审查（`candidateReview`）**：候选处理卡片（`CandidateCard`）仅在会话区展示，桌面端与移动端共用一致的折叠与就地展开交互。默认收起为精简摘要与主交付操作，点击「查看改动」仍打开检查器「代码改动」或宽屏差异界面；在卡片内按需展开可就地查看非阻塞顾问式 AI 审查建议（`CandidateReview`）、冲突文件清单、交付错误日志详情、工作区状态与「刷新工作区」、验证、简化改动及桌面端跨机操作。开启 AI 代码审查开关后，候选合成时后台自动执行内置 AI `candidateReview`；该审查为纯非阻塞顾问通道，候选验证通过后直接进入 `artifact_ready` 可交付态，绝不锁定会话、也不阻塞合并操作，用户可在会话区候选卡片内就地展开按需勾选任意建议并点击「提交所选问题」派发协调员返修，或直接执行交付。
- **统一 `"引用到对话"` 代码与帖子反馈**：在 Diff 检查器或检查器 `"源码"` 标签页中划选代码行范围（或点击修改块引用按钮），生成携带文件路径、行号范围与代码片段的 `"引用到对话"` 芯片（`codeRefs`）挂入主会话输入框；在「公告板」点击「引用到对话」也可将帖子正文与截图带入主输入框，附带修改意见或追问统一交由协调员处理。
- **源码浏览与桌面端轻量直改（`Mod+S`）**：桌面端右侧检查器提供 `"源码"` 标签页，保持左侧对话常驻可见的同时并排查阅当前候选工作区或本地工作区文件；在非规划、运行、构建、交付或迁移态下可直接编辑并按 `Mod+S` 保存源码（存在候选 worktree 时自动生成修订提交并更新候选 SHA、失效旧验证记录并保持 `artifact_ready` 态供重新验证或合并；否则直接写入本地工作区）。
- **合并到分支**：工作台在隔离 worktree 中生成候选提交。选择「合并到分支」后，同一仓库的同一目标分支按顺序验证和合并。轮到该候选时，工作台读取目标分支最新的 HEAD。
  - 目标分支已包含候选时，直接确认交付，无需写入工作区。
  - 仍需合并且目标工作区有未提交改动时，工作台保留候选。处理本地改动后，点击「刷新工作区」再合并。
  - 工作区干净且能快进时，复用适用的验证结果。
  - 发生分叉时，在隔离工作区整合。无冲突时直通验证与快进合并；发生冲突时自动尝试解决并由协调员复核，自动解决成功后保留在待审查就绪状态并在会话区候选卡片提示（可就地展开涉及文件并直达 Diff），供审查改动后再次合并；若自动解决失败则进入整合冲突态，保留现场与失败原因并支持「重试解决冲突」。基于目标分支重建候选（rebase）遇冲突时同样自动解决并继续验证。验证期间若目标再次分叉，本次交付暂停并保留候选。

### 2.7 仓库级跨会话持久记忆

- **数据模型与生命周期（`repo_memories`）**：按仓库根目录（`root`）隔离持久存储，跨会话共享；支持 6 类语义分类（`architecture` 架构、`contract` 契约、`decision` 裁决、`convention` 约定、`pitfall` 踩坑、`workflow` 流程，界面按「架构与裁决 / 契约与约定 / 避坑经验 / 流程与复盘」4 组筛选）与 5 种状态（`proposed` 待审核、`active` 生效中、`superseded` 已替代、`archived` 已归档、`rejected` 已忽略/拒绝）。
- **上下文本地注入策略**：
  - **协调员（编排模式与「原生对话」启动/回退/紧凑恢复）**：自动按预算注入当前仓库的 `active` 记忆（默认最多 **32 条 / 6,000 字符**，置顶条目优先；原生对话续跑线程时跳过重复注入）。
  - **子任务 Worker**：仅自动注入已「置顶」的高优先级 `active` 记忆（默认最多 **12 条 / 2,400 字符**），避免上下文噪声；需要更多历史约定时可通过 `memory_read` 按需检索。
- **人工审核治理与 8 个后端路由**：
  - 提供 `/memory/list`、`/memory/create`、`/memory/update`、`/memory/set-status`、`/memory/pin`、`/memory/supersede`、`/memory/promote-board-post` 与 `/memory/export-markdown` 八个路由；增量快照同步 `pendingMemoryCount` 与 `activeMemoryCount`。
  - 仓库记忆弹窗/抽屉（`RepoMemoryDialog`）包含「生效中 / 待审核提议 / 已归档」3 个状态页签，支持新建记忆、对协调员提议执行「一键采纳 / 忽略 / 编辑并采纳」、对生效记忆执行「置顶 / 编辑 / 替代（保留被替代与新版本双向追溯链）/ 归档 / 恢复生效」、按关键字或 `#标签` 及「仅置顶」筛选、点击来源标签直达关联会话或公告板原帖，以及「复制 Markdown」导出。
- **多端统一入口**：桌面宽屏/窄屏顶栏「仓库记忆」按钮（附待审计数徽标）、命令面板「仓库记忆」、检查器「公告板」顶栏入口与单帖「沉淀为记忆」、会话复盘「保存为复盘规则」，以及移动端右上角「更多」菜单「仓库记忆」入口（存在待审提议时显示警示点与待审条数，离线与只读态自动保护写操作）。

---

## 3. 个人多 PC 联邦联动与会话接力

桌面端内置全双工加密连接池 `PeerPool` 与本机直连/隧道宿主，专用于同一开发者在 1 至 N 台个人 Windows PC 之间统一操作、热接力会话与投递补丁（不设跨机子任务算力/额度池卸载，亦无外部协作者接入）。全部协议解析、参数校验、远端附件路径改写与 Handoff 路由编排均下沉至 Rust（`ext/protocol`、`ext/native`、`ext/mobile-native`），桌面端与移动端 TSX 仅作纯 UI 展示与路由触发。

### 3.1 稳定端口直连、可选虚拟内网直连、单连接双向复用与持久化多机互信

- **稳定默认直连端口与可选 `100.64.0.0/10` 虚拟内网直连**：桌面端开启远程访问后默认监听稳定直连端口 `41821`（可在「设置 -> 远程访问 -> 高级网络与后台运行」配置 `0..=65535`，填 `0` 表示自动分配，端口占用时自动回退随机端口），并通过局域网 UDP 信标发现附近在线设备。直连地址按 `RFC1918 私有局域网 > 100.64.0.0/10 虚拟内网（如 Tailscale / ZeroTier，受「允许虚拟内网直连」开关 allowCgnatDirect 控制，默认开启）> 其他公网 IPv4` 分级探测，继续禁用 `169.254.0.0/16` 链路本地地址；已配对设备优先在 800 ms 内探测切入端到端加密直连（`Direct WS`），跨网无直连条件时回退至内置公网隧道（`WSS`）。
- **单连接双向复用（`CAP_BIDIR`，单机配 Tunnel 跨网互通）**：自有 PC（`owner_pc`）间经 `CAP_BIDIR` 能力协商，在单条端到端加密 WebSocket 上全双工双向复用 RPC 请求/响应与 `event` / `terminal` / `stream` / `peer_sync`（含 `activeJobs`）推送；同时建连冲突按较小 `pc_id` 确定性去重并优先保留 `Direct` 链路（次选 `Relay`）。跨网场景仅需其中一台 PC 配置 Cloudflare Tunnel，另一台无 Tunnel 的 PC 主动连入后，双方即可经该条反向复用连接双向远程操作与会话迁移，免除每台 PC 各自部署 Tunnel。
- **三级帧优先级调度与服务端幂等保护**：单连接出站队列按 `P0Control`（心跳、停止/取消、流中断、路径切换）> `P1Interactive`（交互 RPC 与事件）> `P2Bulk`（`git bundle` 与大附件分片，单块 256 KiB 后主动让出调度权）严格调度；网关层提供 `RpcIdempotencyCache`（按 `(device_id, rpc_id)` 合并并发重复请求并缓存幂等结果，TTL 300 秒 / 上限 512 条），切链时仅白名单只读路由自动重放，写操作绝不静默重放。
- **Rust 统一口令解析、6 位 SAS 自动识别与持久化 3+ PC 离线引荐**：
  - 桌面端 `/peers/connect-pair` 与移动端 `MobileNative.parsePairToken` 统一复用 Rust `avaloon_protocol::parse_pair_token` 解析 `avaloon1:<host>#<6位短码>`、`avaloon://pair?...` 与 `avaloon1-lan://...` 口令；端口、域名与表单参数统一由 Rust `/remote/configure` 校验并返回中文错误。
  - **自动识别个人设备类型（无角色/范围表单）**：配对仅面向本人自有电脑（`owner_pc`）与本人手机（`mobile`）。6 位 SAS 校验握手时，PC 审批卡片自动识别对端为「自有 PC」或「本人手机」，核对 6 位数字一致即可一键授权，无协作者角色选择、仓库白名单或授权期限表单。
  - **持久化 3+ PC 离线引荐**：自有 PC（`owner_pc`）授权后一次完成双向 `owner` 互信绑定；拥有 3 台及以上个人 PC 时，Ed25519 签名的节点引荐持久化于 `pending_outbound_intros` 与 `pending_peer_intros`，即便目标 PC 当前离线，重连上线后也会自动补发并弹出引荐卡片完成多机互信网格建立。
- **已配对 PC 纯 UI 管理闭环**：在「设置 -> 远程访问」的「已配对 PC」列表直接消费 Rust `/remote/status` 规范化视图，展示线路与方向标签（`直连` / `隧道` / `反向直连` / `反向隧道` / `授权已吊销` / `离线只读`）及活跃任务数（`activeJobs > 0`），支持二次确认「移除」节点（`/peers/configure { peerId, remove: true }`），并可展开「管理」面板修改显示名称（`/peers/configure { peerId, name }`）及基于 Rust 返回的 `localRepos` 增删本机到远端仓库路径映射（`/handoff/map-repo`）。

### 3.2 统一联邦侧栏、两阶段幂等防裂脑会话接力（Handoff）与三方补丁直投

- **统一联邦侧栏**：顶部常驻「跨机待办」收件箱聚合本机与所有已配对个人 PC 上待确认计划、待作答选择题、待审查合并的会话；按机器分组展示连接徽章（`直连` / `隧道` / `反向直连` / `反向隧道` / `授权已吊销` / `离线只读`）与实时同步的活跃任务数（`activeJobs`），支持直接远程操作任意在线个人 PC 的仓库会话、跨机全局搜索、跨机粘贴截图/拖拽附件上传（本地附件路径上传与 `mobile-upload/` 句柄规范化均在 Rust `/peers/rpc` 完成）、每台远端 PC 本地 SQLite 离线快照缓存，以及共生猫灵按当前活跃主机动态跟随 RPC 与 `pet` 主题订阅。
- **两阶段幂等防裂脑会话热接力（Handoff）与统一 `/handoff/dispatch`**：
  - 桌面端统一调用单个异步入口 `/handoff/dispatch`，由 Rust 编排本机迁移、跨机遥控迁移、迁回本机与补丁投递并返回权威 `targetPcId` / `targetRoot`（移动端 `/handoff/*` RPC 超时为 300 秒）。
  - 为规避二进制帧 `meta_len` 的 `u16`（64 KiB）线协议硬上限，会话接力拆分为两阶段二进制上传：先通过 `/handoff/receive-bundle` 上传增量 `git bundle` 原始字节，再通过 `/handoff/receive-session` 以轻量元数据头（`< 512` 字节）携带 raw-deflate 压缩后的 `package` JSON 负载，完整同步对话历史、聊天附件、公告板帖子与附件快照（`board_posts` / `board_post_files`，自动重映射帖子引用关系）、会话画布（`canvases`）、验证记录与可选共生猫灵快照（`petSnapshot`），并幂等合并目标仓库的生效持久记忆（`merge_handoff_memories`）与无损合并猫灵状态（`merge_pet_snapshot`）。
  - 引入全局唯一 `transferId` 与持久化 `handoff_transfers` 状态账本（`prepared` / `committed` / `rolled_back`），配合 `/handoff/status` 回执查证与 `/handoff/reconcile` 断线重连自动对账，彻底消除弱网丢回执引发的双主裂脑；源会话提交后锁定为只读 `handed_off`，支持一键「迁回本机」。
  - **严格 `listed_projects` 边界**：`/handoff/*` 与跨机仓库自动匹配（按标准化 `remote.origin.url`、根提交或手动映射 `peer_repo_overrides`）严格限制在目标 PC 已于侧栏登记的 `listed_projects` 范围内，禁止通过 `preferredRoot` / `targetRoot` 读写未登记目录或静默插入受管仓库列表。
- **轻量三方补丁直投**：经 `/handoff/dispatch`（`mode: "patch"`）或 `/handoff/send-patch` 将候选改动生成二进制补丁直接投递至另一台个人 PC，经临时索引 `git apply --cached --3way` 预检通过后安全应用到目标工作区。

---

## 4. 手机远程工作台

手机端作为独立原生 App（Android / iOS）通过零域名局域网直连或桌面端内置 Cloudflare Tunnel 端到端加密通道连接个人 PC，随时随地推进已添加的 Git 仓库开发与交付。完整配对与操作步骤亦见 [mobile/README.md](../mobile/README.md)。

### 4.1 首次配对与多台个人 PC 管理

1. **可选的 Cloudflare Zero Trust 跨网准备**（仅在同一局域网直连使用时无需域名或 Tunnel Token，可直接跳过此步）：登录 Cloudflare Zero Trust 控制台，在「Networks -> Tunnels」创建一条 Cloudflared Tunnel 并复制 **Tunnel Token**；在「Public Hostname」页签添加公网域名（例如 `pc.example.com`），Service Type 选择 `HTTP`，URL 填写 `127.0.0.1:8787`（即指向 `http://127.0.0.1:8787`）。
2. **PC 端配置**：打开侧栏「设置 -> 远程访问」，填写 PC 名称即可开启零域名局域网加密直连；若需跨网访问，再按需填写公网域名与 **Tunnel Token**（桌面端会自动启动内置本地 Tunnel 入口 `127.0.0.1:8787` 并托管运行 `cloudflared`）。就绪后点「生成配对邀请」（有效期 5 分钟）。
3. **手机端配对入口**：
   - 同一局域网下，可在配对页「附近的 PC」直接点「申请配对」；
   - 跨网时，使用手机扫码（通过自定义 `avaloon://` 协议直接拉起 Avaloon）或在应用内点击「从相册识别二维码」解析已保存的二维码截图；
   - 或展开「使用短码连接」，输入**远端域名**与 PC 显示的六位短码，或直接粘贴 `avaloon1:<域名>#<短码>` / `avaloon://pair?...` 单字符串配对口令一键发起配对（手机端无需填写 Tunnel Token）。
4. **双屏六位校验码自动识别确认**：配对握手时 PC 与手机同时展示六位数字校验码，PC 审批卡自动识别对端为「本人手机」，人工核对六位码一致后在 PC 点击「校验码一致，授权」（若不一致点「拒绝」并重新邀请）。授权后下次打开按需自动重连。
5. **多 PC 切换与清理**：在手机「设置 -> 远程访问」可查看当前线路状态（`直连 - <host>` 或 `隧道 - <host>`）、切换已配对的不同个人电脑或「配对其他 PC」；在列表点「移除」将清除该手机上对应 PC 的连接记录、草稿与离线缓存；在 PC 端「已授权设备」点「吊销」可即时收回指定手机权限。

### 4.2 移动端全功能个人远程能力、省电重连与后台通知

- **仓库工作台全流程**：支持操作 PC 侧栏已添加的 Git 仓库，包括新建或继续仓库会话、在空闲时与「原生对话」双向切换、追问与调整要求、使用 `$skill`、回答选择题、确认计划；在会话区候选处理卡片查看状态摘要、非阻塞「视觉证据」缩略图条（支持灯箱预览、「查看原帖」与「带图返修」）及主操作，并按需就地展开勾选非阻塞顾问式 AI `candidateReview` 建议提交返修、查看冲突与交付错误详情、刷新工作区、验证、简化改动以及合并到分支；在移动端检查器查看「任务记录」（含三档工作区徽标、执行任务列表、休眠任务人工「唤醒」、任务详情、已替换任务与候选合成记录）、「公告板」（人类只读视图：置顶活跃契约、筛选、媒体预览、休眠任务「唤醒」、「引用到对话」与「沉淀为记忆」）与「代码改动」Diff 并通过 `"引用到对话"` 芯片引用代码行返修，或发起复盘并「保存为复盘规则」。
- **移动端仓库记忆入口**：随时可从右上角「更多」菜单（当前仓库存在协调员提交的待审记忆提议时在菜单触发按钮与条目上展示待审警示提醒，点击直达「待审核提议」页签）或「公告板」顶栏打开「仓库记忆」抽屉浏览、新建、置顶、替代、归档或复制 Markdown（离线只读时自动保护写操作）。
- **次级菜单高阶个人工具（终端与跨机接力遥控）**：会话顶栏更多菜单完整保留个人高阶远程工具 - 交互式仓库终端（`RepoTerminal`）以及零蜂窝流量的跨机接力面板（`PeerHandoffSheet`，支持「迁移会话」或「仅发补丁」，大体积 `git bundle` 直接在两台个人 PC 之间点对点传输并同步公告板记录与生效仓库记忆，迁移完成后可自动切换手机当前连接主机至目标 PC 并支持一键迁回）。
- **省电 Pull 重连与 20 秒后台宽限本地通知**：移动端采用单活跃加密连接的省电拉取（Pull）重连架构，回到前台时快速恢复连接与增量快照（含公告板帖子、游标与仓库记忆待审计数）；切入系统后台时维持 20 秒宽限窗口，若期间出现计划待批、问题待答、候选就绪、Watchdog L3 暂停或执行异常，立即通过系统本地通知提醒（支持点击深链直达对应 PC 与会话现场），宽限期结束后主动挂起后台连接以降低待机电耗。
- **手机相册与文件上传**：仓库对话输入框的附件按钮支持调用系统「从相册选择」或「选择文件」（无需额外存储权限），经分片加密上传至 PC 暂存目录并复核限额（单文件 8 MiB、单次最多 16 个、合计 32 MiB）后随消息发送；从「公告板」或「视觉证据」点击「引用到对话 / 带图返修」时也会自动转存关联图片到主对话输入栏。
- **触控与系统适配**：自动适配顶部刘海与底部安全区（`safeArea`）、软键盘弹起高度补偿（`keyboardFrame`）、Android 返回手势逐级关闭弹窗/面板/抽屉（`BackHandler`）、放大触控热区及关键操作触觉反馈（`Haptics`）。
- **多端隔离与离线只读缓存**：手机与 PC 各自独立保存草稿与阅读视角，互不干扰。手机按 PC 分别缓存最近访问的最多 **10 个** 仓库会话详情（快照含公告板帖子、代码改动与 `/pet/state` 共生猫灵状态共用 **4 MiB** 上限，其中原生缓存 `ext/mobile-native/src/cache.rs` 通过 `EntryKind::Pet` 按 `root` 隔离并同步维护全局回退键），在断网或 PC 离线显示「离线只读」时仍可查阅历史对话、任务记录、公告板帖子、已打开过的代码改动，以及猫灵档案、领地印象、纸条与手账，写操作与猫灵 AI/写入路由（`/pet/configure`、`/pet/interact`、`/pet/think`、`/pet/forage`、`/pet/whisper`、`/pet/feed`、`/pet/cancel`）自动保护并返回 `ERR_OFFLINE_UNCACHED`；恢复「已加密连接」后无感刷新。

---

## 5. 跨网隧道接入、安全机制与权限边界

### 5.1 桌面端内置 Tunnel 入口与 Cloudflare Zero Trust 配置

跨网远程访问采用**桌面端内置本地 Tunnel 入口 + 托管 `cloudflared`** 方案（独立外部无状态中继 `relay/` 已移除，无需自行部署任何中继服务器）：

1. **Cloudflare Zero Trust 配置**：
   - 登录 Cloudflare Zero Trust 控制台，在「Networks -> Tunnels」创建一条 Cloudflared Tunnel 并复制 **Tunnel Token**；
   - 在该 Tunnel 的「Public Hostname」页签添加公网域名（例如 `pc.example.com`），将 Service Type 设为 `HTTP`，URL 设为 `127.0.0.1:8787`（即指向 `http://127.0.0.1:8787`）。
2. **桌面端配置与运行**：
   - 在 PC 桌面端打开侧栏「设置 -> 远程访问」，填写公网域名与 **Tunnel Token** 后开启远程访问；
   - 桌面端在本地回环地址 `127.0.0.1:8787` 提供内置 Tunnel 入口（承载 `/ws` 加密通道与 `GET /pair?code=...` 短码兑换），并托管启动 `cloudflared` 接入 Cloudflare 边缘网络。

### 5.2 端到端加密与纯个人信任边界

- **纯个人设备准入隔离与每设备独立入站票据**：仅允许经 6 位 SAS 人工核对绑定的本人设备（`owner_pc` 与 `mobile`）接入，陌生流量在握手阶段直接拒绝；不设外部 `collaborator` / `reviewer` 角色或临时共享口令，手机端亦无需接触桌面端 Tunnel Token 或本地管理凭据。每台新授权设备均在 `remote_devices.client_ticket` 颁发独立的 32 字节随机 hex 票据（老设备在下次 `auth` 时懒生成并经 `auth_ok.client_ticket` 自动升级持久化）；`DirectWsHost` 与 `TunnelIngressHost` 在 HTTP 握手层按活跃设备票据集合与当前一次性邀请票据即时校验，`/remote/revoke` 同步清理对应 `remote_peers` 记录并在握手层立即阻断。
- **端到端加密（E2EE）**：使用 `Ed25519` 长期身份公钥绑定（客户端固定校验已配对的 PC 公钥）+ 每次重连独立 `X25519` 临时密钥协商 + `HKDF-SHA256` 双向密钥派生 + `ChaCha20-Poly1305` 认证加密。局域网、虚拟内网与公网隧道仅透传端到端密文，通道外节点无法读取对话或代码、也无法伪造指令。
- **严格 `listed_projects` 边界与本机弹窗隔离**：
  - PC 端维护受管仓库列表（`listed_projects`），远程 RPC 与跨机 `/handoff/*` 均严格限制在已添加于目标 PC 侧栏的仓库内，拒绝访问未注册磁盘路径、路径穿越请求以及通过 `preferredRoot` / `targetRoot` 读写未登记目录或静默插入受管列表（源码读写限制单文件 2 MiB UTF-8 边界）；
  - 远程通道禁用调用本机 GUI 弹窗的操作（如打开目录选择器、文件选择器与系统资源管理器定位）。

---

## 6. 桌面后台常驻与防自动睡眠

- **关窗驻留系统托盘**：关闭 PC 主窗口时，Avaloon 始终转入系统托盘，无需等待远程状态查询。正在执行的任务和终端继续运行，已开启的远程访问和隧道保持在线。点击托盘图标或再次启动应用可恢复窗口。在托盘菜单或应用菜单中选择「退出」可彻底退出应用。
- **开机自启与防自动睡眠（Windows）**：在「远程访问」面板的「后台运行」区，可分别开启「登录时启动到托盘」与「防自动睡眠」。后者在远程访问期间阻止主机进入睡眠，同时允许显示器正常息屏。

---

## 7. 本地数据、校验与发行打包

### 数据与环境变量

- 全部仓库会话、聊天与公告板附件快照（`board_post_files`）、子任务记录、会话公告板帖子与读/休眠游标（`board_posts` / `board_cursors`）、会话画布（`session_canvases` / `session_canvas_versions` / `session_canvas_render_cache` / `session_canvases_fts`）、共生猫灵表（`pet_config` / `pet_profile` / `pet_repo_impressions` / `pet_gifts` / `pet_diary`）、仓库级跨会话持久记忆（`repo_memories`）、顾问式 AI 候选审查记录、交付状态、远程配置（含 `direct_port` / `allow_cgnat_direct`）、个人已授权设备（含独立 `client_ticket`）、持久化 3+ PC 离线引荐（`pending_outbound_intros` / `pending_peer_intros`）与 Handoff 状态账本（`handoff_transfers`）均持久化于本机 SQLite（Schema 136，默认位于 NSH 应用数据目录，可在启动前设置 `WORKBENCH_STATE` 指定独立目录）。首次启动时自动将版本 `120..=135` 的数据库幂等升级至 `136` 并执行 `PRAGMA foreign_key_check` 外键完整性校验，保留已有仓库、会话、消息、公告板记录与个人设备配对；不兼容版本的数据库将被拒绝打开。
- Windows 使用 Job Object 管理进程树。停止 Codex 任务时只向指定线程和轮次发送 `turn/interrupt`，其他轮次继续执行。轮次结束后取消线程订阅，进程保留供相同策略复用，工作台退出时回收进程树。

### 开发、验证与打包命令

```powershell
# 桌面端开发
nsh dev

# 全量检查与测试
nsh check
nsh test
npm ci --prefix mobile
nsh check mobile
nsh test mobile

# 发行打包
nsh build --release
nsh package --target windows --out dist
nsh package --target android --out dist/mobile mobile
nsh package --target ios --out dist/mobile mobile
```

---

## 8. Avaloon 共生猫灵（Phase 1 - Phase 3 完整能力）

共生猫灵是面向 Windows 桌面端与移动端的本地优先只读研发伴灵，以 60fps 原生 Rust 物理、零 Token 逗猫物理玩具与程序化矢量渲染承载多代理状态可视化，并由严格限流降级的轻量受控 AI 意识层提供多轮会话脉搏耳语、领地画像自动演化、全类型只读仓库寻宝与投喂灵感。

### 8.1 双层引擎、逗猫物理玩具、分身雷达与视觉表现

- **60fps 跨端物理仿真与零 Token 逗猫玩具（`PetSimulationEngine`）**：核心状态机实现于 `ext/protocol/src/{pet,pet_nsh}.rs`，通过 `avaloon-native`（桌面端）与 `avaloon-mobile-native`（移动端）以原生类注册，并附 `shared/petEngine.ts` TS 回退。支持 13 种姿态（`idle`/`walk`/`run`/`hop`/`fall`/`perch`/`nap`/`stretch`/`bristle`/`celebrate`/`dragged`/`peek`/`orb`）、9 种情绪（`calm`/`curious`/`playful`/`focused`/`sleepy`/`proud`/`alert`/`grumpy`/`affectionate`）、6 节 Verlet 尾巴、18 枚渐隐墨迹猫爪印、12 枚公告板脉冲光点、最多 24 枚 Swarm Wisps 多代理分身，以及复用 `apply_signal`（`toy_start` / `toy_move` / `toy_toss` / `toy_stop`）并在 `FrameSnapshot` 暴露可选 `toy` 快照的零 Token 物理玩具：
  - **极光激光点（`laser`）**：跟随鼠标或触控移动触发猫灵疾跑追扑、急停与微跃；Windows 悬浮态 60fps 主循环以 32ms 间隔采样 Win32 传感器并在相对光标位移 `> 1.5px`（`LASER_MOVE_THRESHOLD_PX`）时才经 `setPointer` 更新激光点与续期，光标静止后绝不重置 `ttl_ms`，超时期满自动收敛为 `None` 并自然停止高频轮询。
  - **星核毛线球（`orb`）**：具备 2D 重力（`760 px/s^2`）、壁面与控件顶缘弹跳（反弹系数 `0.72`）及地面摩擦阻尼，支持点击拍飞与拖拽抛掷；拖拽触发 `toy_move` 时清零 `vx`/`vy`、延长追拍冷却（`380ms`）并在 `220ms` 拖拽保持窗口内暂停重力积分以消除拖拽下坠抖动，松手 `toy_toss` 时立即恢复正常弹跳。
  - **防无限续期与避让区收敛**：仅用户主动 `toy_start`/`toy_move`/`toy_toss` 续期，猫灵自主拍球不续期 `ttl_ms`，无操作到达默认 18 秒（上限 45 秒）TTL 后自动收敛；玩具进入打字/检查器/弹窗等避让区、开启 `reduceMotion()` 或切换非 `active` 姿态时同步收敛。从互动抽屉启动玩具时会先 `closeInteraction()` 并由 `WorkbenchApp.tsx` 立即同步注销 `pet-sheet` 避让区（且异步测量回调二次校验抽屉开闭态）后再调用 `startToy(...)`，避免移动端 78% 抽屉或桌面端 420px 抽屉拦截落点。
- **Swarm Wisps 可点击任务雷达（`PetStageOverlay.tsx` / `PetFloatingWindow.tsx` / `petStore.ts`）**：引擎 `WispFrame` 保持轻量仅传 `id`/`workspace`/`state`/`sleeping`（按 `readonly` / `direct` / `worktree` / `error` 分色绕轨，休眠态贴地打盹，交付时归核变形为极光星核），前端 `petStore.wispMetaById` 映射任务标题、实时阶段、休眠原因与异常状态；窗内与悬浮舞台均为每枚分身挂载 24x24pt 点击热区与悬停提示（窗内附实时悬浮状态卡），点击通过 `inspectWispTask(taskId)` 直达检查器「任务记录」定位对应子任务（悬浮态同步唤回主窗口）。
- **四足骨骼、配饰衣橱、仓库主语言微光徽记与局部光晕（`shared/ui/petCatRig.ts` / `PetCanvas.tsx` / `PetAuroraShader.tsx`）**：`petCatRig.ts` 以位移锁步四足 2-bone IK 消除滑步，仅渲染 `equippedAccessories` 并按 `code-glasses` -> `night-cap` -> `star-pin` -> `constellation-halo` 固定层次绘制（与守夜绒帽混搭时星核耳饰自动移至帽檐外沿、星轨光环自动抬升并保持 3 颗星珠绕轨微动；颈部极光项圈带呼吸微光与轻摆铃铛）；在非 `nap`/`dragged`/`peek` 姿态下于猫灵头部旁绘制克制的仓库主语言极光微光徽记（覆盖 Rust / TypeScript / JavaScript / Python / Go / SQL 与通用 `<>`，左右转身自动保正不镜像，随 `catAlpha` 平滑淡出）。底层 `PetAuroraShader` 以 `renderScale: 0.75` 的局部 WGSL 光晕渲染六类氛围（含 23:00-05:00 深夜月色呼吸光晕），在不支持着色器或开启 `reduceMotion()` 时自动退回 2D Canvas 环晕。
- **180ms 控件阻尼微晃闭环**：当任务验证失败、交付庆祝或 Watchdog 告警触发 `petStore.nudgeTarget()` 时，`CandidateCard`（`candidate-card`）与 `RepositoryWorkbench` 的停靠及非停靠检查器（`inspector`）执行统一的 180ms 阻尼 `Animated.spring` 微晃（50ms `easeOut` 脉冲 + `{ stiffness: 620, damping: 34, mass: 0.75 }` 回弹），`reduceMotion()` 下自动跳过。

### 8.2 路由、零迁移存储、会话脉搏、领地演化与全类型只读寻宝

- **8 个 `/pet/*` 路由与 `pet` 主题广播（`ext/native/src/repo/pet.rs`）**：提供 `/pet/state`、`/pet/configure`、`/pet/interact`、`/pet/think`、`/pet/forage`、`/pet/whisper`、`/pet/feed` 与 `/pet/cancel` 八个 RPC，全部状态变更零迁移持久化至 Schema 133 的 `pet_config` / `pet_profile` / `pet_repo_impressions` / `pet_gifts` / `pet_diary` 五张表（Phase 2 与 Phase 3 均保持 Schema 133 零 SQLite 迁移）并广播 `pet` 变更主题。
- **11 种零 Token 互动、内容管理与复盘里程碑（`/pet/interact`）**：在 `pet`、`poke`、`drag`、`mode`、`gift_ack`、`rename`（trim 后 1-24 字符且拒绝控制字符）、`equip`（校验已解锁并去重，支持空数组全部摘下，JSON 序列化写入既有 `pet_profile.active_accessory` 并向后兼容旧单字符串，响应同时返回 `equippedAccessories` 与首个元素回填的 `activeAccessory`）、`gift_delete`、`gifts_clear_acked`（按当前仓库或全局清理 `acked=1` 纸条）与 `diary_delete` 基础上，新增幂等动作 `diary_milestone`：接收 `milestoneKey`（如 `retro:<sessionId>`）、`text`、可选 `mood`（默认 `proud`）及 `root`/`requirement`，按 `milestoneKey` 生成确定性主键 `milestone:<16位hex>` 并以 `INSERT OR IGNORE` 写入 `pet_diary`（`source = 'system'`），仅首次写入时羁绊 `+2`、`diligence +0.01` 并广播 `pet` 主题，重复调用幂等返回 `created: false`；在 `RetrospectiveDialog` 完成复盘加载时自动静默写入复盘里程碑手账。改名、换装、切姿态与删除清理仍不误增羁绊或熟悉度。
- **多轮耳语与受控只读会话脉搏（`POST /pet/whisper` & `repo/pet/brain.rs`）**：按 `profile.name` 动态构造系统提示词并在 `think`/`forage`/`whisper`/`feed` 中统一注入 `SceneContext`（仓库主语言 `languageHint`、当前活跃画布数 `canvasCount`、交付连胜 `winStreak`、连续失败/告警 `failStreak`、深夜时段 `isLateNight` 及已穿戴配饰）。`/pet/whisper` 扩展可选 `history`（最多保留最近 6 轮 / 12 条，单条截断，前端按 `${machineKey}::${root}::${requirement}` 内存隔离并支持一键清空），携带 `root` 与 `requirement` 时通过 `st.read_snapshot` 严格只读加载受控 `SessionPulse`（总长上限 **1,200 字符**：当前 `sessions` 目标/状态/错误、最多 8 条活跃/休眠/失败任务及 `board_cursors.sleep_reason`、最多 3 条最新置顶 `contract`/`decision` 或未决 `blocker`、最新 `session_capsules` 摘要），使猫灵能准确回答当前任务进展与卡点；`pet_slots` 独立并发槽位支持按 lane 或全局 `/pet/cancel` 取消；`pet:*` 用量独立记录并从会话复盘主耗时中隔离。
- **领地印象自动演化（`POST /pet/forage` & `store.rs`）**：`PetForageAiOutput` 新增可选 `repoSummary`，首次寻宝（原 `summary` 为空）或仓库熟悉度跨过 `[5, 15, 30, 60]` 阈值时在既有单次寻宝推理中顺手凝练领地画像（零额外 LLM 调用）；降级、超时或返回空时基于仓库名、`languageHint` 与线索生成确定性摘要，经 `persist_forage_gift` -> `touch_impression_in` 写入既有 `pet_repo_impressions.summary`。
- **7 类严格只读寻宝、全类型纸条直达与人工沉淀记忆（`repo/pet/forage.rs` / `store.rs` / `RepoMemoryDialog.tsx`）**：校验规范化仓库根目录并拒绝符号链接与忽略目录，按指纹去重与游标轮换扫描 TODO/FIXME 标记、大文件热点（`>= 500` 行）、近期 Git 提交与往年今日周年彩蛋、置顶公告板契约/裁决、生效仓库记忆、`session_canvases` 活跃画布（排除猫灵自导出的 `pet-repo-digest` / `pet-activity-chart`）以及近 7 天 Git 高频改动源码文件（`git log -n 80 --since="7 days ago" --name-only`，改动 `>= 2` 次）。非源码纸条生成可读确定性 `fingerprint`（`canvas:<canvas_id>:v<ver>`、`contract:<post_id>:<req_id>`、`memory:<memory_id>`，去重同时兼容旧 16 位 SHA-256 截断哈希），`PetGift` 响应解析输出 `targetKind`（`source` / `canvas` / `board` / `memory`）、`targetId`、`targetRequirement`，前端纸条卡片据此提供一键直达（「跳转源码」「打开画布」「查看原帖」「查看记忆」高亮定位）；非记忆类纸条额外提供「沉淀为记忆」，仅以 `prefill` 打开 `RepoMemoryDialog` 创建态（附来源提示横幅）等待用户人工确认保存。

### 8.3 程序化声效、互动工作流、护眼轻提醒与 Canvas 体检导出

- **NSH 原生程序化声效（`shared/petAudio.ts`）**：`nsh.json`（保留 `windows.overlay: true`）与 `mobile/nsh.json` 启用 `"audio": true`。零外部音频文件，纯内存合成 22050Hz 16-bit 单声道 PCM WAV `Uint8Array`（`purr` / `chirp` / `gift` / `celebrate` / `alert`，170ms-520ms），经 `Sound.available()` + `Sound.load(Uint8Array)` 懒加载播放，按 cue 节流并微调音高。默认关闭，严格受 `enabled`、`soundEnabled`、`focusMode !== 'hidden'` 与 `lifecycle() === 'active'` 门控；`PetSettings` 提供本地「试听」按钮（`previewSound()`），不支持音频时静默降级不抛错。
- **互动面板、快捷键协同与显式剪贴板投喂（`PetInteractionSheet.tsx` / `PetStageOverlay.tsx` / `WorkbenchApp.tsx` / `desktop/App.tsx`）**：支持头部内联改名、可点选配饰衣橱、多轮耳语气泡流与「清空对话」、快捷召唤「极光激光点 / 星核毛线球」、全类型纸条直达与「沉淀为记忆」、纸条单删与清理已读、手账单删、拖拽或显式点击读取 `Clipboard.readText()` 投喂（自动识别 `diff`/`error`/`code`/`text`），以及桌面快捷工作流：`Alt+Shift+P`（全局一键隐匿/恢复）、`Alt+Shift+W`（猫灵处于 Windows 破壁悬浮态时由 `App.tsx` 动态全局绑定原地开关 `pet-mini-whisper` 且不唤回主窗，未悬浮时由 `WorkbenchApp.tsx` 窗内 `keymap` 切换右侧耳语面板，避免双触发）、`Alt+Shift+F`（显式读取剪贴板投喂），并同步注册于命令面板与猫灵右键菜单。
- **纯本地 50 分钟专注护眼轻提醒（`petStore.ts` / `PetSettings.tsx`）**：本机设备偏好 `eyeCareEnabled` 持久化于 `Storage` 键 `pet/eye-care-enabled`（默认 `true`，可在 `PetSettings` 的「专注护眼轻提醒」随时开关）。纯本地零 Token 30 秒周期计时（封顶休眠唤醒时间跳变），结合 Win32 桌面传感器或本地交互活跃度，在「活跃自由」姿态且非全屏避让时，连续专注满 **50 分钟** 触发猫灵 `stretch` 伸懒腰动作与单条温和护眼气泡提醒（不弹窗、不抢焦点），真实空闲满 **5 分钟** 自动重置计时。
- **Canvas 体检画布导出（`petStore.exportDigestToCanvas`）**：复用当前会话 `repo.canvas.save(...)`，按固定幂等 slug 导出只读「体检周报 (Markdown)」（`pet-repo-digest`）或符合 `shared/canvas.ts` `prepareChartSpec` 柱状图规范的「活跃脉冲 (Chart)」（`pet-activity-chart`），保存后自动调用 `repo.openCanvasInspector(detail.id)` 定位展示。

### 8.4 多 PC 联邦跟随、Windows 悬浮原地耳语窗、跨 PC 接力与安卓离线翻阅

- **多 PC 联邦动态跟随与跨机状态隔离（`desktop/store/petStore.ts` / `desktop/WorkbenchApp.tsx`）**：`createPetStore` 动态解析当前活跃机器的 `activeStore().request` 与 `activeMachineKey`（`peerId || 'local'`）；切换本机或已配对远端自有 PC 仓库时，自动取消旧主机 `pet` 主题订阅并重订阅目标主机、中止在途 `load`/`ai` 请求、停止逗猫玩具与气泡、清空跨机临时态（`impression`/`gifts`/`diary`/`error`/连胜连败）并刷新目标主机数据，远端寻宝、耳语与配置直达目标主机。所有乐观写操作回滚（`renamePet`/`equipAccessories`/`deleteGift`/`clearAckedGifts`/`deleteDiaryEntry`）与异步返回/异常分支（`submitInteract`/`think`/`exportDigestToCanvas` 等）均校验 `reqMachineKey`，彻底杜绝旧机响应覆盖或污染新主机状态。
- **Windows 透明叠加窗、永不抢焦点架构与原地迷你耳语窗（`PetFloatingWindow.tsx` / `desktop/App.tsx` / `pet_desktop_sensor.rs`）**：
  - 主悬浮叠加窗正式使用 NSH `<Window id="pet-overlay" kind="overlay" focusable={false} activate={false} capture={!hideInCapture} ...>`，严守永不抢焦点约束，承载悬浮猫灵、Swarm Wisps 点击定位（同步唤回主窗）、星核毛线球拖拽拍飞、激光点 `> 1.5px` 光标位移门槛跟随与悬浮提醒气泡；本机设备偏好 `hideInCapture`（持久化于 `Storage` 键 `pet/hide-in-capture`，默认 `true`）控制录屏与会议共享自动隐身，可在 `PetSettings` 或悬浮右键菜单随时切换。
  - 新增按需弹出的独立聚焦轻窗 `<Window id="pet-mini-whisper" kind="overlay" focusable activate closeOnEscape capture={!hideInCapture} ...>`（340x268pt，跟随猫灵与当前显示器 `visibleBounds` 自动定位并同步继承 `hideInCapture` 录屏隐身偏好），支持在悬浮猫灵旁原地开展多轮耳语、清空对话、一键投喂剪贴板、点击「回窗填草稿」或打开完整猫灵面板、按 `Esc` 收起，全程不强制唤回主窗口；通过悬浮右键菜单「原地耳语」或悬浮态动态全局绑定的 `Alt+Shift+W` 随时开关。
  - Win32 `PetDesktopSensor` 采用 `GetDpiForMonitor` 双轴 `(scale_x, scale_y)` 混 DPI 校准、过滤 DWM 隐藏窗（`DWMWA_CLOAKED`）并裁剪最大化溢出边框，同时在内存提供截断 64 字符的前景窗短标题（绝不落盘或外发），用于识别外部活跃窗与 Avaloon 独立画布窗（`isOwnProcess && title` 含 `"Avaloon 画布"`）。
  - 坐标转换职责完全收敛在 `PetFloatingWindow.tsx`：主屏与副屏统一按当前活跃显示器 `visibleBounds` 换算全局光标与前景窗局部坐标，支持 Win32 光标锁定拖拽跨屏（240ms 冷却）、边缘步行自动跨屏（320ms 驻留 + 2200ms 冷却）、光标与活跃外部/画布窗同屏持续 1600ms 后的防抖跨屏跟随、外部/独立画布窗顶缘停靠、托盘自动破壁守望与全屏应用自动隐身避让。
- **跨 PC 会话接力无损合并（`handoff/transfer.rs` & `repo/pet.rs`）**：会话接力包附带可选 `petSnapshot`（兼容旧版无快照接力包），目标 PC 导入时按确定性无损规则合并：`bond`/`stage` 取较大值并补齐对应阶段配饰、`traits` 双端活跃取平滑均值、`accessories`/`quirks` 取去重并集、`name`/`mood`/`equippedAccessories` 按较新 `updated_at` 裁决且保留本机配额计数窗口、`impression` 绑定目标路径取较大熟悉度与较新摘要、`gifts` 按 `fingerprint`/`id` 去重并单调保留 `acked=1`（兼容新可读指纹与旧哈希）、`diary` 按 `id` 去重并重映射目标仓库路径。
- **安卓端 `/pet/state` 离线只读翻阅（`ext/mobile-native/src/cache.rs` / `mobile/offlineCache.ts` / `mobile/Workspace.tsx`）**：原生离线缓存新增 `EntryKind::Pet`（落盘 `pet/` 子目录，放行 `is_cacheable_op` 自动缓存），按 `["pet", root]` 隔离并同步写全局 `"pet"` 回退键（跨仓未命中时回退读全局并将不匹配仓库的 `impression` 置 `null`、按 `root` 过滤 `gifts`）；移动端离线时可静默加载并完整翻阅猫灵档案、领地印象、纸条与手账，其余 `/pet/*` 写与 AI 路由离线继续返回 `ERR_OFFLINE_UNCACHED`。

### 8.5 只读安全与配额隐私红线

- **严格只读与显式确认**：猫灵绝不修改业务代码、绝不自动发送会话消息、绝不自动写入仓库记忆；`SessionPulse` 严格只读且限长 1,200 字符；耳语与投喂生成的草稿仅经用户点击「填入输入框草稿 / 回窗填草稿」回填，纸条「沉淀为记忆」仅打开 `RepoMemoryDialog` 预填创建态待人工保存，剪贴板读取与 Canvas 导出均仅响应用户显式点击或快捷键触发。
- **零抢焦点、零打扰与额度降级**：Windows 主悬浮窗 `pet-overlay` 永不抢焦点，仅按需弹出的 `pet-mini-whisper` 接收键盘输入；50 分钟专注护眼轻提醒纯本地零 Token、不弹窗不抢焦点。AI 意识层支持配置后台冷却秒数（10-3600s）、每小时上限（0-120）与每日上限（0-600），并感知底层代理 `<10%` 低配额状态；任意护栏触发、断网或超时均静默降级为纯本地 60fps 物理与内置兜底模板，零额外 Token 消耗。
