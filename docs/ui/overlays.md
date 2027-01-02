# 操作入口、弹窗与抽屉

本文规范 Avaloon 的操作入口选择、双端浮层形态、弹窗与抽屉布局、关闭与滞留卸载、以及危险操作确认。受控 `open` / `detent` 回调约定见 [NSH 事件与受控状态](../../INTERACTION.md#nsh-事件与受控状态)，组件封装边界与渐进披露见 [组件选型与复用](components.md#组件复用边界) 与 [渐进披露](components.md#渐进披露)，浮层动效参数见 [动效选型表](motion.md#动效选型表) 与 [常见组件的视觉表现](motion.md#常见组件的视觉表现)。

## 操作入口与浮层

**先判断用户是否需要离开当前工作。** 常用动作直接可见，相关次要命令放在同一组。需要反复参照主界面时用原位展开或并排面板。只有需要集中完成一个边界清楚的任务时才进入模态。取舍依据见 Apple 的 [菜单](https://developer.apple.com/design/human-interface-guidelines/menus)、[弹出视图](https://developer.apple.com/design/human-interface-guidelines/popovers) 和 [模态交互](https://developer.apple.com/design/human-interface-guidelines/modality) 指南。

| 用户要做什么 | 入口与操作结果 | 参考实现 |
| --- | --- | --- |
| 执行当前对象的主要操作 | 直接展示带动词的 `Action`。常用图标操作用 `IconButton` 并提供能独立理解的 `label`，例如 "复制仓库路径" | [Button.tsx](../../shared/ui/Button.tsx) |
| 从一组命令中选一个 | `AppMenu` 选中后执行命令，受控菜单先收起再打开下一层。对象的右键或长按操作用 `AppContextMenu`，保留行本身的打开行为 | [RepoComposer.tsx](../../desktop/components/RepoComposer.tsx) 的添加菜单、[RepoSidebar.tsx](../../desktop/components/RepoSidebar.tsx) 的会话行 |
| 在原位置连续调整选项 | 桌面端用锚定的 `AppPopover`，移动端可用底部 `AppSheet`。开关立即提交，保持面板打开，入口摘要反映当前设置 | [SessionSettingsPopover.tsx](../../desktop/components/SessionSettingsPopover.tsx) 的 `ExecutionOptionsTrigger` |
| 查阅长内容或填写多项表单 | 保留明确的标题、关闭入口和可滚动内容。复盘在常规布局用 `AppDialog`，紧凑布局用右侧全屏 `AppSheet`，共用内容和操作 | [RetrospectiveDialog.tsx](../../desktop/components/RetrospectiveDialog.tsx) 的 `RetrospectiveContent` |
| 确认一次有后果的操作 | 用 `confirmAlert` 写明对象、后果和具体动作。仅在返回预期动作 ID 后执行 | [RemotePanel.tsx](../../desktop/RemotePanel.tsx) 的 `removePeer` |
| 查阅补充说明或次要信息 | 短状态说明用 `StatusHint`，需要阅读、选择或处理的详情在原处展开 | [CandidateCard.tsx](../../desktop/components/CandidateCard.tsx) 的 `collapsedSummary`、`errorBlock` 和 `expanded` |

**同一处只保留一个活动面板。** 菜单中的 "添加文件" 先关闭菜单再选择文件。多项即时开关留在同一面板，不要每改一项就关闭再打开。需要填写、校验和显式保存的内容不要塞进点外部即消失的菜单，也不要在多个面板上逐层叠加确认框。

### 同一入口的双端行为

- 设置栏按 `editAgentOptions()` 决定是否提供代理设置，仓库已加载且尚未交付时提供执行选项，有会话才显示两项验证开关。移动端输入栏收起时隐藏设置栏。暂时不可用的选项保留并禁用。用 `selected` 表达选中，`expanded` 表达展开，弹出入口还要传达 `hasPopup`。
- [ComposerSettingsBar.tsx](../../desktop/components/ComposerSettingsBar.tsx) 用 `setAgentOpen` 和 `setOptionsOpen` 让两个面板互斥，打开前让输入框失焦。父级提供 `open` 时通过回调更新同一份状态。切换会话、新建草稿或入口失效时收起旧面板。
- 执行选项按 `r.mobile || !platform.desktop` 选择底部面板。两端共用 `createSessionSettingsControls`，仅桌面分支在满足条件时提供暂停和继续，点击后先收起再执行。移动端的 `createMobileOptionsTriggerPress` 在按下时记录草稿键，触发时核对仍是同一会话，并忽略 `clickCount === 0` 的事件。此保护针对该入口的延迟触发，别给普通按钮统一过滤点击。
- 复盘按 `compact()` 切换容器。移动端顶栏的 [MobileMoreMenu](../../desktop/RepositoryWorkbench.tsx) 是例外，仍用锚定的 `AppPopover` 承载少量就近命令。紧凑布局的新表单不要照搬这一例外。

## 弹窗与抽屉布局

**设计目标** 由任务范围决定浮层。参考 [HIG 弹出层](https://developer.apple.com/design/human-interface-guidelines/popovers) 与 [面板](https://developer.apple.com/design/human-interface-guidelines/sheets)，让用户能看出入口、操作对象和返回位置。单个高频命令直接显示按钮，一组低频命令用菜单，需持续对照主内容时优先并排面板，避免串联多个弹窗。

- **锚定少量选项** `AppPopover` 由 `trigger`、相对位置和内容组成。默认在入口下方居中，`offset` 为 `space.sm`，`margin` 为 `space.md`。桌面 [执行选项](../../desktop/components/SessionSettingsPopover.tsx) 在输入区上方展开，用 `placement="top" align="start"`。长篇说明和多步表单不要塞进小浮层。
- **集中完成一项任务** `AppDialog` 适合桌面独立表单或有明确边界的复盘。若仅补充一行说明，留在字段旁或使用 `StatusHint`。不为状态更新单独弹窗。
- **紧凑空间的附属任务** `AppSheet` 可在底部承载短设置，在侧面承载详情。需要长时间阅读或多段导航时优先全屏或独立视图，避免在短抽屉中叠加滚动区。

**场景例外** 手机执行选项改用底部面板，但 [手机顶栏的更多操作](../../desktop/RepositoryWorkbench.tsx) 只有少量就近命令，`MobileMoreMenu` 仍用 `AppPopover`，按安全区与可用宽度限宽。不要按平台统一替换所有浮层。

| 场景 | 从外到内 |
| --- | --- |
| 桌面短表单 | `AppDialog` 的 `padding` 控制视口留白 (默认 16)。`cardStyle` 展开 `dialogStyles.form` (内边距 20、组距 16)。标题、说明、标签分别用 `dialogStyles.title`、`description`、`label`，末尾用 `dialogStyles.actions` 右对齐并允许换行 |
| 桌面分区弹窗 | 容器限宽限高，纵向排列 `dialogStyles.header` (最小高 52)、可选分段栏、`AppScroll` 内的 `dialogStyles.body` (组距 12)、操作区。标题和正文已带水平 20 留白，外层不再叠 `form` |
| 手机与紧凑设置 | 显式传 `side="bottom" surface="canvas"`。抓手下放 `AppSheetHeader`，中间 `AppScroll` 配 `layoutSpace.sheetPad`，需要常驻提交时用 `footer`。安全区由一层容器负责，含输入时核对 `avoidKeyboard`，手机底部面板默认关闭该选项 |
| 长篇详情 | 复盘宽屏用居中弹窗，紧凑态用 `side="right" fullScreen surface="canvas"`，保留独立标题和分段栏。桌面临时检查器用 `side="right" surface="card"`，该处覆盖最大宽度为 480 |

**桌面弹窗上下文。** `AppDialog` 给后代提供 `DesktopDialogContext`。常规 `AppInput`、`AppSelect`、`AppNumberInput` 和 `RadioOption` 自动适配字段边框。普通中号 `Action` 用 `dialogStyles.control` (最小高 36、字号 13、圆角 8)。`AppSelect compact` 仍可收至 28，`AppInput` 随字阶和内边距排版。避免用固定高度批量覆盖。

**底部面板。** `AppSheet` 默认从左侧出现，底部面板省略 `surface` 时为卡片底。多张内容卡并列时显式选画布底。底部顶角桌面 18、手机 24。动态内容按需要选 `APP_SHEET_DETENTS.compact`、`medium`、`tall` (62%、72%、78%)，无档位时默认最大高度 86%。`AppSheetHeader` 在桌面左对齐并默认显示关闭按钮，手机居中，默认不附关闭按钮。手机无辅助按钮时最小高 44，有按钮时 52。按需通过 `leading`、`titleLeading`、`trailing` 布置辅助内容。底部面板标题按[文本控行三档边界](writing.md#文本控行三档边界) 1 档短标题目标精简文案并保持单行展示（避免短标题无上限折行撑高顶栏，超出时按容器显式单行截断并由完整 `accessibilityLabel` 保障可读；当前 `AppSheetHeader` 标题列已设 `minWidth: 0, flexShrink: 1`，有多项操作时先保留操作所需宽度，标题占剩余空间）。

## 返回、关闭、取消与恢复

根据 [Apple Sheets](https://developer.apple.com/design/human-interface-guidelines/sheets) 和 [撤销与重做](https://developer.apple.com/design/human-interface-guidelines/undo-and-redo) 区分用户意图。下表是命名与行为约定，只有底层确实支持时才能提供相应操作。

| 用户意图 | 操作后应发生什么 | Avaloon 示例与边界 |
| --- | --- | --- |
| 返回 | 在当前任务中退一级，保留上一步选择 | 模型设置中收到取消事件时，若正在搜索就只退出搜索。不要在返回时隐式保存 |
| 关闭 | 离开当前视图，保留已生效的设置 | 执行选项即时提交，关闭不会还原开关。跨机面板用 "关闭跨机面板"，不能标成 "取消迁移" |
| 取消编辑 | 放弃本次未提交的修改。若关闭会意外丢失重要输入，应保留草稿或提供继续编辑的选择 | 复盘规则表单的 "取消" 直接收起表单，未提示保留修改。重新打开时 `openRuleEditor` 从复盘数据生成草稿 |
| 取消进行中的操作 | 明确指出要停止的任务，发出中止请求，结束后恢复可操作状态 | [ComposerUploadStatus](../../desktop/components/ComposerAttachments.tsx) 的 "取消上传" 调用 [cancelPick](../../desktop/store/repo/attachments.ts) 中止当前草稿的请求。`pickFiles` 忽略主动中止产生的错误并清理本次选择状态 |
| 保存或完成 | 提交前校验，失败留在原处，成功后更新上层内容 | `saveRetroRule` 保存成功后收起表单，仍可查看复盘及已保存规则 |
| 撤销已完成的操作 | 需要真实的逆操作，写清撤销对象并展示恢复结果 | "迁回当前 PC" 会再次传输会话和改动。不能把迁回、重试或关闭提示称为撤销 |

## 关闭与卸载

锚点定位、外部点击、遮罩和返回处理优先交给 [Menu.tsx](../../shared/ui/Menu.tsx) 与 [Dialog.tsx](../../shared/ui/Dialog.tsx) 中对应的封装和底层控件。底部面板的抓手、档位拖动和下滑关闭交给 `Sheet`，页面不要再铺一层遮罩、监听全局按键或叠加纵向拖动手势来重复关闭。需要限制退出时使用下表的开关，并检查父级返回路径（见 [导航与返回](navigation.md#导航与返回)）。

| 容器 | 默认关闭途径 | 调用方责任 |
| --- | --- | --- |
| [AppPopover](../../shared/ui/Menu.tsx) | Escape、点外部，分别由 `closeOnEscape`、`closeOnPressOutside` 控制 | 受控时同步 `onOpenChange`，多级内容可根据 `reason` 先返回一级 |
| [AppDialog](../../shared/ui/Dialog.tsx) | Escape 或 Android 返回、点遮罩，分别由 `closeOnEscape`、`closeOnBackdropPress` 控制 | `onCancel` 表示取消尝试，即使禁止原生关闭也可能收到。用 `onOpenChange` 处理开关状态，`onClose` 处理退场完成 |
| [AppSheet](../../shared/ui/Dialog.tsx) | 与对话框相同，底部面板还默认允许下滑关闭 | 底部面板显式设 `side="bottom"`，需要阻止下滑时设 `closeOnSwipe={false}`。侧面板分支没有转发这个属性 |

带对象的浮层按以下顺序处理，参照 `RetrospectiveDialog`。

1. **打开**。父级设置 `target`，用 `Boolean(p.target())` 控制 `open`。组件初始化时创建 `const retained = createRetainedValue(p.target)`，内容读取 `retained.value()`。按目标请求数据，切换目标时重置页签和表单展开状态。
2. **请求关闭**。关闭按钮和允许的 `onOpenChange` 关闭事件都通知父级清空目标。此时 `open` 立即变为假，退场期间保留上一个非空对象。直接用 `target` 条件卸载整个浮层会提前清掉内容，用保留值驱动 `open` 又会让浮层无法开始关闭。
3. **退场结束**。把 `retained.clear` 交给容器的 `onClose`。它只在源仍为空时清理，快速重开不会被旧回调清空。只需保留内容挂载时参考执行选项的 `createRetainedOpen(open)`、`visible()` 和 `onClose`。开启减少动态效果时，两种保留逻辑都可立即释放。

**提交期间能否离开取决于任务。** 复盘规则和仓库记忆保存时，[RetrospectiveDialog.tsx](../../desktop/components/RetrospectiveDialog.tsx) 与 [RepoMemoryDialog.tsx](../../desktop/components/RepoMemoryDialog.tsx) 禁用关闭和取消按钮、关闭 Escape 与遮罩通道并在回调里复查保存状态，同时通过 `onSavingChange` 将保存态同步给 [WorkbenchApp.tsx](../../desktop/WorkbenchApp.tsx)。父级 `navigation.back()` 在 `memorySaving()` 或 `retroSaving()` 为真时拦截返回并保留当前弹层，不清空 `memoryDialog` 或 `retroTarget`。跨机面板允许收起，提交仍可在后台继续。新增必须留在原处的流程时，同样需要同步核对父级返回路径。浮层进退场、队列衔接和中断收尾见 [组件微交互状态转换矩阵](micro-interactions.md#组件微交互状态转换矩阵) 的菜单与提示、对话框及抽屉。

## 危险操作与确认结果

按 [Apple 提醒框](https://developer.apple.com/design/human-interface-guidelines/alerts) 指南，只在需要用户作出重要决定时打断操作，尤其是可能意外丢失数据且难以恢复时。常规刷新、展开详情和容易撤回的日常动作无需反复确认。

移除配对 PC 时，`removePeer` 先防止重复弹出，标题写出设备名，正文说明会移除配对记录及仓库路径映射，提供 "取消" 和 "移除"。明确标记 `cancel` 与 `destructive` 角色。避免使用 "确定吗" 搭配 "是 / 否"，也不要把破坏性动作设为回车默认项。

[confirmAlert](../../shared/ui/Dialog.tsx) 返回包含 `action` 和 `value` 的异步结果。桌面端已挂载 [ConfirmDialogHost](../../shared/ui/ConfirmDialog.tsx)、有动作且未指定 `presentation: 'actionSheet'` 时，请求排队，宿主只展示队首。其余情况转交 `AlertDialog.show`。`confirmAlertOpen()` 只反映这条队列。

- 宿主默认禁止 Escape 和遮罩关闭，调用方可显式放开。取消按钮返回自身 ID，允许的原生关闭返回 `action: null`。移除设备应检查 `answer?.action === 'remove'`，只排除 `'cancel'` 会误放行其他结果。
- 宿主的可选输入框自动聚焦。必填且值为空时，只允许取消。输入提交选择最后一个无角色或角色为 `default` 的动作，不能靠回车触发 `destructive`。空白处理、格式和业务限制仍由调用方校验。

## 正反例

| 场景 | 推荐 | 避免 |
| --- | --- | --- |
| 桌面复盘的窄窗口布局 | 保留标题、分段栏和内容顺序，按 `compact` 改用右侧全屏面板 | 缩小全部字号，或让浮层挡住标题与关闭按钮 |
| 手机投递面板 | 主提交放 `footer`，卡内辅助动作用 `tonal`、`secondary` 或 `ghost` | 每行都用实心全宽主按钮，或让长列表把主提交挤出视口 |
