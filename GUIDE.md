# Avalonz

Avalonz 是一款本地优先的 Git 仓库多代理开发工作台。在 Windows 桌面端添加本机 Git 仓库即可开始仓库会话：协调员可根据你的意图直接答疑、给出选择题、提交待确认计划或直接派工，子任务在独立 Git worktree 中执行并自动合成候选提交，经检查器审查与验证后交付到分支或工作区。

## 开始使用

1. 在本机安装 Git 和所选代理的 CLI（Codex 或 Antigravity）。使用 Codex 时，运行 `codex --version` 核对版本是否满足 [App Server 协议要求](docs/codex-integration.md)。按需运行 `codex login` 或 `agy login` 登录，启动工作台后在「设置」的「运行环境」确认账号就绪。
2. 运行 `Avalonz-setup.exe` 安装到当前用户目录，或解压便携包后运行 `Avalonz.exe`。升级前先退出旧后台并备份数据目录。首次启动时，工作台会将版本 120 至 125 的数据库自动升级到 126，保留已有仓库、会话、消息与本人设备配对记录。其他不兼容的数据库会被拒绝打开。
3. 在侧栏添加并选择本机 Git 仓库，在同一页提问、讨论方案或描述开发需求。协调员可直接回复、给出选择题、提交待确认的计划，或立即派工。
4. 在输入框添加文件、拖放文件或粘贴截图，可随消息发送图片及 UTF-8 / 带 BOM 的 UTF-16 文本文档。单个文件上限 8 MiB，单次最多 16 个文件、合计 32 MiB。桌面端按仓库会话自动保存草稿、待发附件与代码引用，关窗后重开可继续编辑，发送失败时也会保留草稿。
5. 执行中仍可继续追问或修改要求。计划调整时，仍适用的已完成或进行中任务会保留原进度，被替换的任务收进历史记录。关窗后，存在在途任务时本机后台通过系统托盘继续运行，重新打开窗口即可接续查看。

手机也可以连接这台 PC，远程处理 PC 侧栏已添加的仓库会话。首次连接请按[手机远程工作台使用指南](mobile/README.md)完成配对，完整产品能力说明见[功能文档](docs/features.md)。

桌面端和手机端查看的是 PC 上的账号额度。工作台使用 Antigravity CLI 1.5.31 的 [ACP `/usage`](docs/antigravity-session.md#当前-acp-用量查询) 查询各模型组的剩余额度和重置时间。账号已就绪但未返回额度数值时，界面显示说明，不计为 0%。Codex 和 Antigravity 独立缓存，最长 60 秒，可手动刷新。

## 仓库会话与交付

### 在消息中指定技能

在仓库输入框键入 `$`，继续输入名称可筛选本机已启用的文件型技能。用方向键选择、Enter 插入、Esc 收起，也可以点击候选项。一条消息可以包含多个技能，例如 `$frontend-design $grill-me 一起梳理发送框的交互`。发出后点击消息内的技能标签可展开用途说明。代码块、行内代码和转义的美元符号会按原文发送。

### 独立 worktree、检查器与候选合成

在检查器的「任务记录」查看各任务的环境准备、命令耗时、退出码和文件变动，也可停止分析或停止、重试单项任务。每个子任务使用独立的 Git worktree。所有启用任务完成后会自动合成候选提交。如有合并冲突，可派发冲突解决任务。

NSH 项目的子任务提交 TS/TSX 改动时，工作台用匹配 NSH 工具链的 `tsc` 检查任务工作区的源码。缺少匹配的声明或编译器时，任务记录显示「类型检查待候选验证」。候选执行验证时会统一补验同一应用；选择跳过验证时保留待验记录。全量验证以实际测试套件的结果为准。每个仓库最多保留 16 份声明缓存。

子任务中的 `nsh check`、`nsh test`、构建及其已知 npm 脚本会被拦截，命令帮助仍可使用。修改 Rust 后可以执行 `cargo check --manifest-path <受影响的 Cargo.toml>`。多个子任务和仅运行 `cargo check` 的模块检查可同时执行。Rust 编译并发数由 Cargo 的默认值或用户配置决定。

Codex 通过常驻 App Server 运行。协调员和审查员使用只读沙箱，写任务沿用本机沙箱与审批配置。停止任务只中断对应轮次。模型和推理强度从 CLI 动态读取，发送图片前会校验模型能力。已下线的选项需在模型与代理设置中重新选择。

### 候选验证、返修与交付

候选提交生成后即可查看 Diff。工作台按改动范围选择模块检查，明确要求提前全量测试时会在候选上运行。可用 `git config --local workbench.verify "命令"` 指定本机的完整验证命令。需要手动指定命令时，在补测卡片中填写并提交。输入框仍可继续追问和修改要求。

如果验证依赖仓库之外的环境，可以用 `git config --local workbench.verifyEnvironment "ci-image-v3"` 标记当前环境。显式设置环境标识后，同一仓库的会话可以复用提交、命令、代理配置和环境都匹配的通过记录。未设置时仅在当前会话复用。工具链或外部依赖变化时更新标识。复盘会记录复用或重跑的原因。

「代码改动」支持引用修改块或选中行返修；检查器同时提供「源码」页签，桌面端可在源码视图中直接引用行到对话或按 `Mod+S` 微调保存候选 worktree / 工作区文件。选择「合并到分支」后，同一目标分支上的交付按顺序处理。轮到该候选时，工作台读取最新 HEAD，复用适用的验证结果，必要时先整合，再验证并合并。发生冲突时可在保留的工作区解决后重新审查。如果验证期间目标再次分叉，工作台保留候选和验证记录，等待你再次提交交付。也可以选择「应用到工作区」，将改动应用到有本地修改的工作区。

### 会话复盘

对已结束的仓库会话可发起复盘分析，查看各阶段活跃耗时、关键路径、命令执行统计、验证复用或重跑原因以及失败用例摘要，并可将改进建议一键回填为新的仓库需求。

## 本地运行与数据

桌面界面直接调用进程内 Rust 扩展。SQLite 保存仓库会话、附件快照、任务和交付记录。数据默认位于 NSH 应用数据目录，可在「设置」的「运行环境」查看路径，或在启动前用环境变量 `WORKBENCH_STATE` 指定独立目录。正常关窗时，在途任务或远程访问通过系统托盘继续运行。从托盘或开始菜单可以重新打开窗口。进程意外退出后可查看中断记录并重试。

开发环境需要 NSH 0.10.0、Rust 和 Windows C++ 构建工具。在仓库根目录运行以下命令。浏览器预览使用内存仓库和模拟的 agy 选项。

~~~powershell
nsh dev
nsh dev web --target web
~~~

## 验证与发行

工作台在候选阶段运行回归与构建。真实 CLI 的图片、返修和用量用例默认跳过，会消耗账号额度。运行条件、命令和性能数据见 [Codex 迁移验收](docs/codex-integration.md)。

~~~powershell
nsh check
nsh test
nsh check web
nsh build --release
nsh package --target windows --out dist
~~~

安装 Inno Setup 6 并将 ISCC.exe 加入 PATH，可在 dist 目录同时生成当前用户安装程序、便携 ZIP 和安装脚本。便携运行时需保留解压目录中的配套资源。

Windows 与 Android 的正式版本由 GitHub Actions 工作流 [`.github/workflows/release.yml`](.github/workflows/release.yml) 统一构建、人工审批、签名并发布到 `Arturia552/avaloon` 的 GitHub Releases。发版时只需修改 `nsh.json`（Windows）或 `mobile/nsh.json`（Android）中的 `version`，同步新增对应更新说明 `release-notes/<platform>/<version>.md`（规范见 [release-notes/README.md](release-notes/README.md)）并推送到 `main`，经受保护环境 `release-windows` 或 `release-android` 人工批准后即自动发布不可变正式归档（`windows-v<version>` / `android-v<version>+<build>`，附带 Cosign Sigstore Bundle）并更新客户端固定清单（`windows-latest` / `android-latest` 的 `update.json`）。完整环境配置、公开仓库前安全核查、R2 下线与故障恢复步骤见[正式发布与迁移指南](scripts/release/README.md)。
