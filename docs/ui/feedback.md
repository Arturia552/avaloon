# 异步操作、加载与反馈

本文规范 Avaloon 从可提交到完成的状态流转、加载期视觉稳定性、首次加载与原位刷新重试、以及各类反馈信息的落位与生命周期。文案措辞与空状态写法见 [界面文案与信息精简](writing.md)，详情展开与摘要见 [渐进披露](components.md#渐进披露)，加载与结果反馈的动效参数见 [动效选型表](motion.md#动效选型表)，可观察验收项见 [视觉无障碍与验收](accessibility.md#视觉无障碍与验收)。

## 从可提交到完成

**在操作发生处持续反馈。** 根据 [Apple 进度指示](https://developer.apple.com/design/human-interface-guidelines/progress-indicators) 指南，进度可测时显示真实进展。短请求可直接更新按钮，长任务应能看出当前阶段、影响范围和可用操作。只锁定互斥动作，允许继续查看无关内容。局部刷新的反馈位置可补充参考 [Carbon Inline loading](https://www.carbondesignsystem.com/building-blocks/core/components/inline-loading/guidelines)。

| 阶段 | 操作规则 | [PeerHandoffSheet.tsx](../../mobile/PeerHandoffSheet.tsx) 示例 |
| --- | --- | --- |
| 条件不足 | 说明缺少什么和恢复方法，未发起请求时不用忙态 | 无可用设备时给刷新入口。已选目标离线后清空选择，提示 "目标 PC 不可用，请重新选择。" |
| 可提交 | 按钮和处理函数共用条件，执行前再次读取目标 | `canSubmit` 检查连接、仓库、会话、在线目标和提交状态，投递补丁还需要候选 |
| 提交中 | 在第一个 `await` 前标记正在提交，清除旧错误，固定操作对象与模式。锁定会改变请求含义的控件 | `submit` 设置 `submitting` 和 `submittingMode`，限制模式、目标和开关，显示 "正在迁移会话" 或 "正在投递补丁" |
| 成功 | 根据实际结果更新原界面，说明去向 | 仅在仍停留在原会话时收起面板。迁移到手机已配对的 PC 且启用自动切换时，先提示 "会话已迁至 `<目标名>`，正在切换" 再调用 `onSwitchPc`，其余情况刷新仓库并提示结果 |
| 失败或退出 | 可恢复错误留在原处，允许改选或重试。忽略主动中止，仍挂载时在 `finally` 释放忙态 | 请求失败按 `(root, requirement)` 写入会话级 `handoffError` 并同步给 [Workspace.tsx](../../mobile/Workspace.tsx)。仅收起面板不会触发 `lifetime.abort()`，组件卸载才中止请求并阻止后续回写 |

`Action` 在 `disabled` 或 `busy` 为真时阻止触发。`disabled` 表示当前不能执行，`busy` 表示该动作正在执行，并显示进度指示，有 `busyLabel` 时替换标签。控件不会替调用方等待 Promise 或拦住其他入口。[RepoDialogs.tsx](../../desktop/components/RepoDialogs.tsx) 的 `CommitWorkspaceDialog` 让 "提交改动" 和 "提交并合并候选" 互斥，只有实际执行的一项显示忙态。不要让所有按钮同时显示 "提交中"。

**写入结果不明时先核对，再重试。** 读取失败可对同一对象重试。迁移、投递等写入超时时，对端可能已经执行。新流程应先核对结果或确认操作可安全重复，再提供重试。不要自动重发，也不要把刷新失败写成迁移失败。

**后台继续与失败恢复。** `PeerHandoffSheet` 在提交前固定模式、目标和自动切换选项，收起面板后迁移或投递继续在后台执行，重开面板时保留进行中的提交态与目标选中态。迁移确认并启用自动切换时，先提示 "会话已迁至 `<目标名>`，正在切换" 再触发 `onSwitchPc`。若后台提交失败，[Workspace.tsx](../../mobile/Workspace.tsx) 按 `(root, requirement)` 保存当前会话的失败信息并在面板收起时弹出失败 Toast、在原会话悬浮顶栏下方展示持久错误恢复条（`mobileMinimalCardSurface({tone:'danger',radius:16})`），提供 "重新打开跨机面板" 入口和关闭按钮。重开面板保留失败提示与原目标选中态，仅在重新提交、切换会话或用户主动关闭提示时清除。

## 加载状态与视觉稳定性

**视觉稳定性 (Visual Stability)** 让用户在加载过程中保持阅读位置，准确点中目标。已有可见元素因布局变化而移动，称为布局偏移 (Layout Shift)。用户主动展开详情时，下方内容顺势下移符合预期。异步提示突然把指针下的按钮挤走，属于非预期布局偏移 (Unexpected Layout Shift)。指示器一闪即逝或内容反复显隐是闪烁 (Flicker)，即使位置不变也会发生。

累积布局偏移 [Cumulative Layout Shift (CLS)](https://web.dev/articles/cls) 是衡量网页视觉稳定性的 Web 核心指标。它将短时间内连续发生的非预期布局偏移分组，取页面生命周期内各组累计得分的最大值。NSH 桌面端和移动端按 [可观察的结果](accessibility.md#视觉无障碍与验收) 验收，不套用 Web 的 CLS 阈值。

- **按钮** [Action](../../shared/ui/Button.tsx) 进入 `busy` 时用 `Spinner` 替换 `icon` 或 `leadingIcon`，两者都没有时显示底部进度条。按 `label` 和 `busyLabel` 中较宽的一项预留文字空间，图标与旋转指示共用原位置。进出忙态时保持按钮宽高和相邻操作的位置稳定。
- **异步内容** 按图片比例、摘要预计行数等预留空间。结构化首次加载优先组合 [createDelayedReveal](../../shared/ui/Primitives.tsx)（默认延迟 150ms，仅在持续等待达阈值后显现，完成或清理时立即复位，绝不延迟展示结果）与 [SkeletonBlock](../../shared/ui/Primitives.tsx)（底色取 `bg-muted/65`、默认圆角 `radius.sm`，遵守 `reduceMotion()` 与活跃生命周期，开启减少动态效果时静态渲染），让占位块与真实内容的分区、对齐、内外间距和预计尺寸一致。确认结果为空后再展示 [EmptyState](../../shared/ui/Primitives.tsx)，允许正文按实际长度自然换行和增长。
- **弹窗与滚动区** 在正文区内替换占位内容，给进度和状态提示留位，避免弹窗反复移动或把底部操作挤出视口。加载与原位刷新的切换时机见 [首次加载、刷新与重试](#首次加载刷新与重试)。

## 首次加载、刷新与重试

按 [Apple 加载指南](https://developer.apple.com/design/human-interface-guidelines/loading) 尽早显示可用内容。占位和按钮尺寸见 [加载状态与视觉稳定性](#加载状态与视觉稳定性)。

- **首次加载** 只在缺少数据的区域显示占位或进度。请求成功后原位替换，确认结果为空才显示空状态。失败时撤下加载提示，说明原因并提供恢复入口。
- **原位刷新** 同一对象已有可用内容时保留显示，只更新变化的部分。保持当前滚动位置，不因刷新关闭再打开弹窗。刷新失败时保留仍有效的内容，就近提示重试。
- **短请求** 立即给出按下反馈并防止重复提交。按钮已有忙态反馈时，不再叠加加载提示。为避免闪烁，结构化首次加载和独立加载指示优先通过 [createDelayedReveal](../../shared/ui/Primitives.tsx)（默认 150ms）延后显示骨架（`SkeletonBlock`）或加载卡，但不延迟显示结果。显示指示器前确认仍在等待同一请求，已完成、已取消或已切换对象就跳过。

[RepositoryWorkbench.tsx](../../desktop/RepositoryWorkbench.tsx) 无选中仓库时显示欢迎页，已选但没有仓库数据时进入 [RepositoryLoadState.tsx](../../desktop/components/RepositoryLoadState.tsx)。已有数据时保留内容，用 `TopProgressBar` 提示刷新。

`resolveRepositoryLoadPhase` 按下表从上到下匹配，状态可能跳过中间项。

| 阶段 | 用户看到什么 | 下一步 |
| --- | --- | --- |
| `remote_connecting` | 远程正在连接或重连，优先于读取状态 | 等待自动读取，有回调时可进入远程设置 |
| `loading` | 正在读取仓库，用不定进度 | 通过 `createDelayedReveal` 对尚未显示的仓库延迟 150 ms 显示加载卡，状态或仓库变化时立即复位。只延迟这张卡 |
| `remote_offline` | 远程离线且当前无可展示的数据 | 优先提供远程设置，缺少该入口时给 "重试打开" |
| `error` | 操作对象、错误摘要，长错误可展开原文 | `retryOpen` 按当前仓库和会话重试。仅本地桌面提供添加本地仓库和从列表移除 |

离线或失败时，侧栏隐藏才补 "切换仓库"。保留可复制的路径，仓库或错误变化时收起旧详情。不要用无限加载覆盖失败，或把仓库卡的延迟套到所有请求。

## 反馈放在哪里

按用户是否还需要行动决定消息的去留。状态变化时就地更新提示，解除阻塞后移除过期说明，避免在按钮、卡片和 Toast 中重复报告同一结果。

写出发生了什么、影响哪个对象，以及用户现在能做什么。能确定的原因直接说明，未知原因不要猜测。措辞和排版见 [界面文案与信息精简](writing.md)。多阶段任务的错误文案可补充参考 [Atlassian Designing messages](https://atlassian.design/foundations/content/designing-messages)。

- **需要处理**。把错误、限制和恢复入口留在相关字段、卡片或面板内。动态错误可用 `accessibilityLiveRegion="polite"`。例如投递缺少候选时直接说明条件，避免只弹一条会消失的提示。
- **需要持续查看**。保留可读状态。已知进度用 `AppProgress` 的 `value`，未知用 `indeterminate`。[StatusHint](../../shared/ui/StatusHint.tsx) 用 `HoverCard` 补充说明，支持悬停与键盘聚焦，键盘焦点仍在时移出鼠标不会收起。仅有限且在 0 到 100 之间的 `progress` 才显示百分比。关键限制应直接可见，例如 `HandoffStatus` 保留 "当前 PC 只读"。
- **只需知道结果**。例如 `copyPath` 在复制成功且仓库未切换时短暂将按钮标签更新为 "已复制仓库路径"，失败时调用 [pushToast](../../shared/ui/Toast.tsx) 说明原因。已有 `AppToaster` 负责展示，多个宿主中只有一个生效。Toast 可关闭，宿主在应用活跃时推进队列，展开时暂停自动消失。避免每次后台刷新都提示成功。

按钮忙态、延迟骨架、状态点与结果反馈的动效和触觉见 [组件微交互状态转换矩阵](micro-interactions.md#组件微交互状态转换矩阵) 的加载进度、状态提示及结果反馈和 [中断、重复触发与收尾规则](micro-interactions.md#中断重复触发与收尾规则)。
