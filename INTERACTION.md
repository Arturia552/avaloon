# Avaloon 交互规范

新增或修改交互时，以 [Apple Human Interface Guidelines](https://developer.apple.com/design/human-interface-guidelines/) 为首要外部依据。下文的设计目标用于取舍，具体组件、状态和调用处描述 Avaloon 的现行实现。平台能力以实际宿主为准。视觉层级、材质、布局、组件样式和动效参数见 [DESIGN.md](DESIGN.md)。

## 先明确操作结果

按 [Apple 按钮](https://developer.apple.com/design/human-interface-guidelines/buttons)、[分栏导航](https://developer.apple.com/design/human-interface-guidelines/split-views) 和 [反馈](https://developer.apple.com/design/human-interface-guidelines/feedback) 指南设计一次完整操作。以跨机操作为例，用户在按下按钮前就应能判断会话将留在哪台 PC 上。

| 设计目标 | 应当做到 | 避免 |
| --- | --- | --- |
| 结果可预测 | 写清动作和对象，区分 "迁移会话" 与 "投递补丁"。迁移前说明当前 PC 将变为只读 | 两种模式都只写 "确定"，提交后才解释影响 |
| 用户掌握去向 | 手机已配对时让用户决定迁移后是否切换。目标离线时要求重选 | 刷新列表后把用户选中的目标替换成另一台在线设备 |
| 上下文连续 | 桌面分栏保留当前选中项，紧凑布局进入详情后提供回到原对象的路径。切换布局时尽量保留草稿、选择和阅读位置 | 把窗口变窄当成一次新建会话，或让晚到的结果覆盖当前对象 |
| 反馈及时 | 按下时给出响应，请求期间显示当前动作，结果确认后才报告成功 | 仅凭按下、收起面板或动画结束就显示 "已迁移" |

## NSH 事件与受控状态

按 [AGENTS.md](AGENTS.md#nsh-组件选型) 和 [组件复用边界](DESIGN.md#组件复用边界) 选定控件后，以该层公开的回调类型为准。一次操作只提交一次，避免同时在外层容器和内部控件上处理同一动作。

| 入口 | 事件与状态归属 |
| --- | --- |
| 按钮与命令 | `nsh/base` 的 `Button` 用 `onPress` 执行动作。`onPressDown` 可做按下反馈，移出或取消也会触发 `onPressUp`，不能据此提交。`Action.onPress` 接收 `ActionOrigin`，`AppMenuItem` 用 `onSelect` 执行命令 |
| 输入与选择 | [RemotePanel](desktop/RemotePanel.tsx) 的 `AppInput` 和 `AppSelect` 都在 `onChange` 中读 `e.value`。前者为字符串，后者清空时为 `null`。`AppSwitch` 和 `AppCheckbox` 读 `e.checked`。不要读取 DOM 的 `e.target.value` 或改接 `onChangeText` |
| 受控浮层 | 父级传 `open` 时，在 `onOpenChange` 中按 `e.open` 更新同一份状态，避免直接取反。`AppPopover` 和 `AppSheet` 还提供 `e.reason`，`AppMenu` 和 `AppDialog` 的封装只声明 `e.open` |

一个值只由一处维护。`AppPopover` 自行管理开合时可用 `defaultOpen` 指定初始状态。底部 `AppSheet` 的开合与停靠高度分开管理，受控档位用 `detent` 和 `onDetentChange` 的 `e.detent`，只需初始档位时用 `defaultDetent`。多个关联状态需要一起更新时用 `batch`，例如 [WorkbenchApp](desktop/WorkbenchApp.tsx) 在切换设置页签时同时收起导航。

## 操作入口与浮层

**先判断用户是否需要离开当前工作。** 常用动作直接可见，相关次要命令放在同一组。需要反复参照主界面时用原位展开或并排面板。只有需要集中完成一个边界清楚的任务时才进入模态。取舍依据见 Apple 的 [菜单](https://developer.apple.com/design/human-interface-guidelines/menus)、[弹出视图](https://developer.apple.com/design/human-interface-guidelines/popovers) 和 [模态交互](https://developer.apple.com/design/human-interface-guidelines/modality) 指南。

| 用户要做什么 | 入口与操作结果 | 参考实现 |
| --- | --- | --- |
| 执行当前对象的主要操作 | 直接展示带动词的 `Action`。常用图标操作用 `IconButton` 并提供能独立理解的 `label`，例如 "复制仓库路径" | [Button.tsx](shared/ui/Button.tsx) |
| 从一组命令中选一个 | `AppMenu` 选中后执行命令，受控菜单先收起再打开下一层。对象的右键或长按操作用 `AppContextMenu`，保留行本身的打开行为 | [RepoComposer.tsx](desktop/components/RepoComposer.tsx) 的添加菜单、[RepoSidebar.tsx](desktop/components/RepoSidebar.tsx) 的会话行 |
| 在原位置连续调整选项 | 桌面端用锚定的 `AppPopover`，移动端可用底部 `AppSheet`。开关立即提交，保持面板打开，入口摘要反映当前设置 | [SessionSettingsPopover.tsx](desktop/components/SessionSettingsPopover.tsx) 的 `ExecutionOptionsTrigger` |
| 查阅长内容或填写多项表单 | 保留明确的标题、关闭入口和可滚动内容。复盘在常规布局用 `AppDialog`，紧凑布局用右侧全屏 `AppSheet`，共用内容和操作 | [RetrospectiveDialog.tsx](desktop/components/RetrospectiveDialog.tsx) 的 `RetrospectiveContent` |
| 确认一次有后果的操作 | 用 `confirmAlert` 写明对象、后果和具体动作。仅在返回预期动作 ID 后执行 | [RemotePanel.tsx](desktop/RemotePanel.tsx) 的 `removePeer` |
| 查阅补充说明或次要信息 | 短状态说明用 `StatusHint`，需要阅读、选择或处理的详情在原处展开 | [CandidateCard.tsx](desktop/components/CandidateCard.tsx) 的 `collapsedNotice` 和 `expanded` |

**同一处只保留一个活动面板。** 菜单中的 "添加文件" 先关闭菜单再选择文件。多项即时开关留在同一面板，不要每改一项就关闭再打开。需要填写、校验和显式保存的内容不要塞进点外部即消失的菜单，也不要在多个面板上逐层叠加确认框。

### 同一入口的双端行为

- 设置栏按 `editAgentOptions()` 决定是否提供代理设置，仓库已加载且尚未交付时提供执行选项，有会话才显示两项验证开关。移动端输入栏收起时隐藏设置栏。暂时不可用的选项保留并禁用。用 `selected` 表达选中，`expanded` 表达展开，弹出入口还要传达 `hasPopup`。
- [ComposerSettingsBar.tsx](desktop/components/ComposerSettingsBar.tsx) 用 `setAgentOpen` 和 `setOptionsOpen` 让两个面板互斥，打开前让输入框失焦。父级提供 `open` 时通过回调更新同一份状态。切换会话、新建草稿或入口失效时收起旧面板。
- 执行选项按 `r.mobile || !platform.desktop` 选择底部面板。两端共用 `createSessionSettingsControls`，仅桌面分支在满足条件时提供暂停和继续，点击后先收起再执行。移动端的 `createMobileOptionsTriggerPress` 在按下时记录草稿键，触发时核对仍是同一会话，并忽略 `clickCount === 0` 的事件。此保护针对该入口的延迟触发，别给普通按钮统一过滤点击。
- 复盘按 `compact()` 切换容器。移动端顶栏的 [MobileMoreMenu](desktop/RepositoryWorkbench.tsx) 是例外，仍用锚定的 `AppPopover` 承载少量就近命令。紧凑布局的新表单不要照搬这一例外。

### 返回、关闭、取消与恢复

根据 [Apple Sheets](https://developer.apple.com/design/human-interface-guidelines/sheets) 和 [撤销与重做](https://developer.apple.com/design/human-interface-guidelines/undo-and-redo) 区分用户意图。下表是命名与行为约定，只有底层确实支持时才能提供相应操作。

| 用户意图 | 操作后应发生什么 | Avaloon 示例与边界 |
| --- | --- | --- |
| 返回 | 在当前任务中退一级，保留上一步选择 | 模型设置中收到取消事件时，若正在搜索就只退出搜索。不要在返回时隐式保存 |
| 关闭 | 离开当前视图，保留已生效的设置 | 执行选项即时提交，关闭不会还原开关。跨机面板用 "关闭跨机面板"，不能标成 "取消迁移" |
| 取消编辑 | 放弃本次未提交的修改。若关闭会意外丢失重要输入，应保留草稿或提供继续编辑的选择 | 复盘规则表单的 "取消" 直接收起表单，未提示保留修改。重新打开时 `openRuleEditor` 从复盘数据生成草稿 |
| 取消进行中的操作 | 明确指出要停止的任务，发出中止请求，结束后恢复可操作状态 | [ComposerUploadStatus](desktop/components/ComposerAttachments.tsx) 的 "取消上传" 调用 [cancelPick](desktop/store/repo/attachments.ts) 中止当前草稿的请求。`pickFiles` 忽略主动中止产生的错误并清理本次选择状态 |
| 保存或完成 | 提交前校验，失败留在原处，成功后更新上层内容 | `saveRetroRule` 保存成功后收起表单，仍可查看复盘及已保存规则 |
| 撤销已完成的操作 | 需要真实的逆操作，写清撤销对象并展示恢复结果 | "迁回当前 PC" 会再次传输会话和改动。不能把迁回、重试或关闭提示称为撤销 |

### 关闭与卸载

锚点定位、外部点击、遮罩和返回处理优先交给 [Menu.tsx](shared/ui/Menu.tsx) 与 [Dialog.tsx](shared/ui/Dialog.tsx) 中对应的封装和底层控件。底部面板的抓手、档位拖动和下滑关闭交给 `Sheet`，页面不要再铺一层遮罩、监听全局按键或叠加纵向拖动手势来重复关闭。需要限制退出时使用下表的开关，并检查父级返回路径。

| 容器 | 默认关闭途径 | 调用方责任 |
| --- | --- | --- |
| [AppPopover](shared/ui/Menu.tsx) | Escape、点外部，分别由 `closeOnEscape`、`closeOnPressOutside` 控制 | 受控时同步 `onOpenChange`，多级内容可根据 `reason` 先返回一级 |
| [AppDialog](shared/ui/Dialog.tsx) | Escape 或 Android 返回、点遮罩，分别由 `closeOnEscape`、`closeOnBackdropPress` 控制 | `onCancel` 表示取消尝试，即使禁止原生关闭也可能收到。用 `onOpenChange` 处理开关状态，`onClose` 处理退场完成 |
| [AppSheet](shared/ui/Dialog.tsx) | 与对话框相同，底部面板还默认允许下滑关闭 | 底部面板显式设 `side="bottom"`，需要阻止下滑时设 `closeOnSwipe={false}`。侧面板分支没有转发这个属性 |

带对象的浮层按以下顺序处理，参照 `RetrospectiveDialog`。

1. **打开**。父级设置 `target`，用 `Boolean(p.target())` 控制 `open`。组件初始化时创建 `const retained = createRetainedValue(p.target)`，内容读取 `retained.value()`。按目标请求数据，切换目标时重置页签和表单展开状态。
2. **请求关闭**。关闭按钮和允许的 `onOpenChange` 关闭事件都通知父级清空目标。此时 `open` 立即变为假，退场期间保留上一个非空对象。直接用 `target` 条件卸载整个浮层会提前清掉内容，用保留值驱动 `open` 又会让浮层无法开始关闭。
3. **退场结束**。把 `retained.clear` 交给容器的 `onClose`。它只在源仍为空时清理，快速重开不会被旧回调清空。只需保留内容挂载时参考执行选项的 `createRetainedOpen(open)`、`visible()` 和 `onClose`。开启减少动态效果时，两种保留逻辑都可立即释放。

**提交期间能否离开取决于任务。** 复盘规则和仓库记忆保存时，[RetrospectiveDialog.tsx](desktop/components/RetrospectiveDialog.tsx) 与 [RepoMemoryDialog.tsx](desktop/components/RepoMemoryDialog.tsx) 禁用关闭和取消按钮、关闭 Escape 与遮罩通道并在回调里复查保存状态，同时通过 `onSavingChange` 将保存态同步给 [WorkbenchApp.tsx](desktop/WorkbenchApp.tsx)。父级 `navigation.back()` 在 `memorySaving()` 或 `retroSaving()` 为真时拦截返回并保留当前弹层，不清空 `memoryDialog` 或 `retroTarget`。跨机面板允许收起，提交仍可在后台继续。新增必须留在原处的流程时，同样需要同步核对父级返回路径。

### 危险操作与确认结果

按 [Apple 提醒框](https://developer.apple.com/design/human-interface-guidelines/alerts) 指南，只在需要用户作出重要决定时打断操作，尤其是可能意外丢失数据且难以恢复时。常规刷新、展开详情和容易撤回的日常动作无需反复确认。

移除配对 PC 时，`removePeer` 先防止重复弹出，标题写出设备名，正文说明会移除配对记录及仓库路径映射，提供 "取消" 和 "移除"。明确标记 `cancel` 与 `destructive` 角色。避免使用 "确定吗" 搭配 "是 / 否"，也不要把破坏性动作设为回车默认项。

[confirmAlert](shared/ui/Dialog.tsx) 返回包含 `action` 和 `value` 的异步结果。桌面端已挂载 [ConfirmDialogHost](shared/ui/ConfirmDialog.tsx)、有动作且未指定 `presentation: 'actionSheet'` 时，请求排队，宿主只展示队首。其余情况转交 `AlertDialog.show`。`confirmAlertOpen()` 只反映这条队列。

- 宿主默认禁止 Escape 和遮罩关闭，调用方可显式放开。取消按钮返回自身 ID，允许的原生关闭返回 `action: null`。移除设备应检查 `answer?.action === 'remove'`，只排除 `'cancel'` 会误放行其他结果。
- 宿主的可选输入框自动聚焦。必填且值为空时，只允许取消。输入提交选择最后一个无角色或角色为 `default` 的动作，不能靠回车触发 `destructive`。空白处理、格式和业务限制仍由调用方校验。

## 异步操作与反馈

### 从可提交到完成

**在操作发生处持续反馈。** 根据 [Apple 进度指示](https://developer.apple.com/design/human-interface-guidelines/progress-indicators) 指南，进度可测时显示真实进展。短请求可直接更新按钮，长任务应能看出当前阶段、影响范围和可用操作。只锁定互斥动作，允许继续查看无关内容。局部刷新的反馈位置可补充参考 [Carbon Inline loading](https://www.carbondesignsystem.com/building-blocks/core/components/inline-loading/guidelines)。

| 阶段 | 操作规则 | [PeerHandoffSheet.tsx](mobile/PeerHandoffSheet.tsx) 示例 |
| --- | --- | --- |
| 条件不足 | 说明缺少什么和恢复方法，未发起请求时不用忙态 | 无可用设备时给刷新入口。已选目标离线后清空选择，提示 "目标 PC 不可用，请重新选择。" |
| 可提交 | 按钮和处理函数共用条件，执行前再次读取目标 | `canSubmit` 检查连接、仓库、会话、在线目标和提交状态，投递补丁还需要候选 |
| 提交中 | 在第一个 `await` 前标记正在提交，清除旧错误，固定操作对象与模式。锁定会改变请求含义的控件 | `submit` 设置 `submitting` 和 `submittingMode`，限制模式、目标和开关，显示 "正在迁移会话" 或 "正在投递补丁" |
| 成功 | 根据实际结果更新原界面，说明去向 | 仅在仍停留在原会话时收起面板。迁移到手机已配对的 PC 且启用自动切换时，先提示 "会话已迁至 `<目标名>`，正在切换" 再调用 `onSwitchPc`，其余情况刷新仓库并提示结果 |
| 失败或退出 | 可恢复错误留在原处，允许改选或重试。忽略主动中止，仍挂载时在 `finally` 释放忙态 | 请求失败按 `(root, requirement)` 写入会话级 `handoffError` 并同步给 [Workspace.tsx](mobile/Workspace.tsx)。仅收起面板不会触发 `lifetime.abort()`，组件卸载才中止请求并阻止后续回写 |

`Action` 在 `disabled` 或 `busy` 为真时阻止触发。`disabled` 表示当前不能执行，`busy` 表示该动作正在执行，并显示进度指示，有 `busyLabel` 时替换标签。控件不会替调用方等待 Promise 或拦住其他入口。[RepoDialogs.tsx](desktop/components/RepoDialogs.tsx) 的 `CommitWorkspaceDialog` 让 "提交改动" 和 "提交并合并候选" 互斥，只有实际执行的一项显示忙态。不要让所有按钮同时显示 "提交中"。

**写入结果不明时先核对，再重试。** 读取失败可对同一对象重试。迁移、投递等写入超时时，对端可能已经执行。新流程应先核对结果或确认操作可安全重复，再提供重试。不要自动重发，也不要把刷新失败写成迁移失败。

**后台继续与失败恢复。** `PeerHandoffSheet` 在提交前固定模式、目标和自动切换选项，收起面板后迁移或投递继续在后台执行，重开面板时保留进行中的提交态与目标选中态。迁移确认并启用自动切换时，先提示 "会话已迁至 `<目标名>`，正在切换" 再触发 `onSwitchPc`。若后台提交失败，[Workspace.tsx](mobile/Workspace.tsx) 按 `(root, requirement)` 保存当前会话的失败信息并在面板收起时弹出失败 Toast、在原会话悬浮顶栏下方展示持久错误恢复条（`mobileMinimalCardSurface({tone:'danger',radius:16})`），提供 "重新打开跨机面板" 入口和关闭按钮。重开面板保留失败提示与原目标选中态，仅在重新提交、切换会话或用户主动关闭提示时清除。

### 首次加载、刷新与重试

按 [Apple 加载指南](https://developer.apple.com/design/human-interface-guidelines/loading) 尽早显示可用内容。占位和按钮尺寸见[加载状态与视觉稳定性](DESIGN.md#加载状态与视觉稳定性)。

- **首次加载** 只在缺少数据的区域显示占位或进度。请求成功后原位替换，确认结果为空才显示空状态。失败时撤下加载提示，说明原因并提供恢复入口。
- **原位刷新** 同一对象已有可用内容时保留显示，只更新变化的部分。保持当前滚动位置，不因刷新关闭再打开弹窗。刷新失败时保留仍有效的内容，就近提示重试。
- **短请求** 立即给出按下反馈并防止重复提交。按钮已有忙态反馈时，不再叠加加载提示。为避免闪烁，结构化首次加载和独立加载指示优先通过 [createDelayedReveal](shared/ui/Primitives.tsx)（默认 150ms）延后显示骨架（`SkeletonBlock`）或加载卡，但不延迟显示结果。显示指示器前确认仍在等待同一请求，已完成、已取消或已切换对象就跳过。

[RepositoryWorkbench.tsx](desktop/RepositoryWorkbench.tsx) 无选中仓库时显示欢迎页，已选但没有仓库数据时进入 [RepositoryLoadState.tsx](desktop/components/RepositoryLoadState.tsx)。已有数据时保留内容，用 `TopProgressBar` 提示刷新。

`resolveRepositoryLoadPhase` 按下表从上到下匹配，状态可能跳过中间项。

| 阶段 | 用户看到什么 | 下一步 |
| --- | --- | --- |
| `remote_connecting` | 远程正在连接或重连，优先于读取状态 | 等待自动读取，有回调时可进入远程设置 |
| `loading` | 正在读取仓库，用不定进度 | 通过 `createDelayedReveal` 对尚未显示的仓库延迟 150 ms 显示加载卡，状态或仓库变化时立即复位。只延迟这张卡 |
| `remote_offline` | 远程离线且当前无可展示的数据 | 优先提供远程设置，缺少该入口时给 "重试打开" |
| `error` | 操作对象、错误摘要，长错误可展开原文 | `retryOpen` 按当前仓库和会话重试。仅本地桌面提供添加本地仓库和从列表移除 |

离线或失败时，侧栏隐藏才补 "切换仓库"。保留可复制的路径，仓库或错误变化时收起旧详情。不要用无限加载覆盖失败，或把仓库卡的延迟套到所有请求。

### 反馈放在哪里

按用户是否还需要行动决定消息的去留。状态变化时就地更新提示，解除阻塞后移除过期说明，避免在按钮、卡片和 Toast 中重复报告同一结果。

写出发生了什么、影响哪个对象，以及用户现在能做什么。能确定的原因直接说明，未知原因不要猜测。措辞和排版见[界面文案与信息精简](DESIGN.md#界面文案与信息精简-ux-writing--content-design)。多阶段任务的错误文案可补充参考 [Atlassian Designing messages](https://atlassian.design/foundations/content/designing-messages)。

- **需要处理**。把错误、限制和恢复入口留在相关字段、卡片或面板内。动态错误可用 `accessibilityLiveRegion="polite"`。例如投递缺少候选时直接说明条件，避免只弹一条会消失的提示。
- **需要持续查看**。保留可读状态。已知进度用 `AppProgress` 的 `value`，未知用 `indeterminate`。[StatusHint](shared/ui/StatusHint.tsx) 用 `HoverCard` 补充说明，支持悬停与键盘聚焦，键盘焦点仍在时移出鼠标不会收起。仅有限且在 0 到 100 之间的 `progress` 才显示百分比。关键限制应直接可见，例如 `HandoffStatus` 保留 "当前 PC 只读"。
- **只需知道结果**。例如 `copyPath` 在复制成功且仓库未切换时短暂将按钮标签更新为 "已复制仓库路径"，失败时调用 [pushToast](shared/ui/Toast.tsx) 说明原因。已有 `AppToaster` 负责展示，多个宿主中只有一个生效。Toast 可关闭，宿主在应用活跃时推进队列，展开时暂停自动消失。避免每次后台刷新都提示成功。

## 渐进披露

按 [Apple 披露控件](https://developer.apple.com/design/human-interface-guidelines/disclosure-controls) 让展开入口紧邻所控内容，标签交代展开后能看到什么。开发者工具中的长记录可补充参考 [Primer Progressive disclosure](https://primer.style/product/ui-patterns/progressive-disclosure/)。

摘要按[界面文案与信息精简](DESIGN.md#界面文案与信息精简-ux-writing--content-design) 组织。详情收起时，摘要仍随状态变化更新，让用户看清下一步操作。关键风险、阻塞原因和恢复入口始终可见。展开后只补充明细，保持原卡片可定位。

`Collapsible` 由页面控制 `open`，没有 `onOpenChange`。例如 [RemotePanel](desktop/RemotePanel.tsx) 的 `showAdvanced()` 同时考虑手动展开和待处理连接。启用 `reveal` 后，框架保留内容直到收起动画结束，减少动态效果时直接切换。避免再用相同条件提前移除 `content`。

[CandidateCard](desktop/components/CandidateCard.tsx) 把用户的展开意愿和当前能否展开分开判断。[repoStore.ts](desktop/store/repoStore.ts) 的 `EMPTY_CANDIDATE_CARD_UI` 默认收起，`cardKey` 组合会话 ID 和候选标识，缺少候选时依次回退到运行标识、审查版本或空串。不要用全局布尔值让新候选继承旧详情。

- **构建或交付中**。保留进度和可用的停止操作。`canExpandProcessing` 只在有可见审查记录时允许展开 "审查"。
- **其他未交付状态**。`canExpandSettled` 判断是否有错误、审查、处理说明或次要动作等内容，有内容才提供 "详情"。`collapsedNotice` 优先展示交付错误等摘要，冲突时直接显示 "重试解决冲突"。展开后可查看审查清单、工作区操作和错误原文。折叠时仍可按处理建议直接 "提交改动"。交付错误的二次展开还要匹配当前错误对象。
- **已交付**。改为结果摘要，有候选时保留 "查看改动"。即使先前展开，也不再渲染处理表单。不要为非阻塞审查建议自动弹窗或要求用户先处理才能继续。

## 表单、焦点与无障碍

**同一任务应能通过不同输入方式完成。** 新交互按 Apple 的 [键盘](https://developer.apple.com/design/human-interface-guidelines/keyboards) 和 [无障碍](https://developer.apple.com/design/human-interface-guidelines/accessibility) 指南检查以下情形。

- 桌面端保留平台常用快捷键，焦点顺序跟随任务顺序。打开表单时聚焦有意义的首个控件，关闭后优先回到触发入口，入口已消失时选择仍有效的邻近控件。后台刷新和非阻塞提示不抢焦点。共享浮层没有承诺自动完成这些步骤。
- 触屏上为滑动、长按和悬停提供可见的等价入口，例如底部面板除下滑外还可点关闭。键盘出现或文字放大后，仍应能滚动到字段、错误和提交按钮。
- 读屏用户应能辨认对象、动作、选中或展开状态和结果。例如 `StatusHint` 的触发器提供名称、说明、有效进度和展开状态。不要只用颜色、动效或触觉传达失败，避免每次读秒都触发播报。

### 现有表单与输入栏

- **输入与校验**。[AppInput](shared/ui/Primitives.tsx) 透传输入行为。提供可访问名称，明确单行提交或多行编辑。添加仓库用 `autoFocus`、`submitBehavior="submit"`，回车与按钮共用 [submitAddRepo](desktop/store/repo/snapshotSync.ts)，内部再检查忙态和去空白后的路径。复盘规则用 `saveRetroRule` 校验标题和正文，失败保留输入并就地说明。
- **焦点去向**。多级选择返回后，让焦点回到刚才的入口。[SessionAgentFields.tsx](desktop/components/SessionAgentFields.tsx) 的 `changeOpen` 收到 `cancel` 时先退出搜索，再按当前层级返回，`goHome` 在视图更新且仍打开时聚焦原角色按钮。`Action.onPress` 提供可调用 `focus()` 的 `ActionOrigin`，可配合稳定的 `focusId` 定位重建后的按钮，调用方负责触发恢复。
- **输入法与快捷键**。[RepoComposer.tsx](desktop/components/RepoComposer.tsx) 的 `scheduleAutoFocus` 在聚焦前复核请求、输入节点和遮挡状态。输入法组合期间禁止发送和打断，技能选择器打开时回车不发送消息。`nativeLive()` 为真时普通提交排队。桌面端的 `mod+enter` 经 [insertComposerNewline](desktop/store/repo/drafts.ts) 先尝试 `triggerInterruptShortcut`，未处理才换行。不要全局截获 Enter。发送失败时按草稿键恢复内容，已有新文本时不覆盖。
- **软键盘**。[MobileShell.tsx](mobile/MobileShell.tsx) 在键盘出现时取键盘高度和底部安全区的较大值。避免子视图再次叠加。`AppSheet` 的移动端底部面板默认不额外避让键盘，需要时检查 `avoidKeyboard` 和 `safeAreaEdges`，只有应用垂直安全区时才计算该底部补偿。

## 导航与返回

**一次返回只处理一层。** 依据 [Apple 工具栏](https://developer.apple.com/design/human-interface-guidelines/toolbars) 区分退回上一级和关闭整个任务。桌面端 `WorkbenchApp` 在模态层或终端打开、消息输入框编辑或组合输入时让出页面级 Escape。可处理时优先让检查器退一级，其次清除消息搜索。[stepBackInspector](desktop/store/repo/navigation.ts) 在有上级记录时恢复前一项，到根层才关闭检查器。

移动端收到系统返回事件时，按以下调用链核对。浮层自身的原生关闭事件另按前文的关闭规则处理，避免一次手势同时关闭面板和底层页面。

1. [MobileShell](mobile/MobileShell.tsx) 的 `BackHandler.on('press')` 依次检查 APK 更新提示、应用设置、扫码、配对，再委托工作区。配对首页没有进行中的步骤也没有选中 PC 时返回 `false`。`progress` 只处理手势预览和回弹。
2. [Workspace.tsx](mobile/Workspace.tsx) 注册的 `p.back` 先收起跨机面板并返回 `true`，否则调用 `nav.back()`。
3. [WorkbenchApp.tsx](desktop/WorkbenchApp.tsx) 的 `navigation.back()` 按优先级处理授权、输入栏面板、更多菜单、搜索及其他对话框，再处理抽屉、终端、检查器等。已处理返回 `true`，没有可退内容返回 `false`。增加入口时同时检查 `anyModalOpen`、自动聚焦和返回分支。

### 手势与平台能力

- **边缘抽屉**。[WorkbenchApp](desktop/WorkbenchApp.tsx) 和 [RepositoryWorkbench](desktop/RepositoryWorkbench.tsx) 分别复用 `createMobileEdgeOpenResponder` 处理左右边缘，把返回的 `panHandlers` 绑定到对应容器。共享实现用 `PanResponder.create`，按下时不抢占事件，移动后才检查入口是否可用、起点是否在边缘、是否单指且横向移动方向正确。普通滚动和点击留给原控件。`onPanResponderRelease` 判定是否完成，`onPanResponderTerminate` 取消预览。
- **系统返回**。`nsh/mobile` 的 `BackHandler` 处理 Android 返回。预测性返回的 `progress` 仅用于预览，`end` 后由 `press` 执行返回，`cancel` 只复位。复用 `MobileShell` 的分发与监听清理，避免子页面再注册一套返回逻辑。保留可见返回入口，不假设其他平台提供相同事件。
- **平台能力**。按目标模块核对可用性。例如 `WorkbenchApp` 用 `nsh/desktop` 的 `isAvailable` 判断能否设置应用菜单，触觉由共享函数检查 `nsh/mobile` 的可用性和系统类型。不要用窗口宽度推断原生能力，缺少能力时仍要能通过页面控件完成操作并看到结果。

## 动效连续性、触觉与减少动态效果

按 [Apple 动效](https://developer.apple.com/design/human-interface-guidelines/motion) 和 [触觉反馈](https://developer.apple.com/design/human-interface-guidelines/playing-haptics) 指南，动效用于说明界面从哪里来、状态如何变化。手势预览应跟随输入，取消时回到原状态，反向操作时从当前位置接续。触觉与明确的选择、操作或结果同步，设备不支持或用户关闭触觉时也能完成任务。

例如 [MobileEdgeDrawer](shared/ui/Dialog.tsx) 在右侧检查器有上一级时进入 `stepBack` 分支，松手且达到触发条件才调用 `onStepBack`，手势中断时复位。[RepositoryWorkbench.tsx](desktop/RepositoryWorkbench.tsx) 将它接到 `stepBackInspector`。不要在拖动刚开始时就切换页面。该手势由应用实现，不能由此推断各平台都提供相同的系统返回预览。

- 用 [tokens.ts](shared/ui/tokens.ts) 的 `hapticSelection` 表示选择，`hapticImpact` 表示明确操作，例如发送消息，`hapticNotify` 表示成功、警告或失败。仅移动能力可用的 iOS 和 Android 会触发。`AppMenuItem`、`AppSwitch`、`AppCheckbox`、`RadioOption` 已有选择反馈，回调不要重复触发。滚动、打字和轮询不加触觉，结果仍须可读。
- 开启 `reduceMotion()` 时取消额外的位移、缩放、回弹与循环，保留焦点、按压状态、文本和真实进度。`StatusDot` 和不定进度条使用静态反馈，[EvidenceScanBeam](shared/ui/Prism.tsx) 改为短暂静态高亮。操作完成与清理不能依赖动画播放。
- 持续动画参考 [Primitives.tsx](shared/ui/Primitives.tsx) 的 `createAuroraPhase`，仅在有需要、未减少动态效果、`isMotionLifecycleActive()` 和 `isMotionActive()` 同时成立时运行。移动端要求前台活跃，桌面可见且未最小化时允许失焦继续播放。[App.tsx](desktop/App.tsx) 用 `MotionScope` 处理托盘和最小化，[CoordinatorPanel.tsx](desktop/CoordinatorPanel.tsx) 的 `liveTimerActive` 也检查生命周期和作用域，耗时读秒不因减少动态效果而暂停。
- 用原生动画驱动连续变化。依赖变化或卸载时停止旧动画，清除定时器和监听，延迟回调检查组件和目标仍有效。不要用高频定时器更新布局，也不要让上一轮动画回调覆盖重新打开的界面。

已有控件负责的进退场直接复用。需要自行驱动时，参考 [MobileEdgeDrawer](shared/ui/Dialog.tsx) 的 `runDrawerSpring`。用 `createAnimatedValue` 保存连续值，`Animated.spring` 或 `Animated.timing` 返回的 `CompositeAnimation` 由 `start()` 启动。`stop()` 后完成回调也会收到结果，只有 `finished` 为真、动画仍是当前一轮且目标未变时才执行收尾。用 `effect` 返回的清理函数在依赖变化或卸载时停止动画，组件级订阅用 `cleanup` 解绑。响应式读取 `reduceMotion()`，切换到减少动态效果时停止在途动画并直接设置目标值。
