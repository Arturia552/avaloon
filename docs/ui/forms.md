# 表单、输入与焦点

本文规范 Avaloon 的表单字段、选择与分段控件、焦点流转、输入法快捷键及移动端软键盘行为。常规控件选型见 [组件选型表](components.md#组件选型表)，`onChange` 事件参数与受控状态归属见 [NSH 事件与受控状态](../../INTERACTION.md#nsh-事件与受控状态)，桌面弹窗内字段的自动适配见 [弹窗与抽屉布局](overlays.md#弹窗与抽屉布局)，跨输入方式等价入口与读屏播报见 [跨输入方式与读屏语义](accessibility.md#跨输入方式与读屏语义)。

## 字段与分段控件

- 普通字段用卡片底、输入边和 8 圆角。字段上方显示标签，说明和错误就近排在字段下方。`AppSelect` 普通桌面最小高 32，紧凑时 28。手机常规款当前取 `mobileTouchSize()`，紧凑款为 34。`minWidth`、`maxWidth` 用于弹出面，触发区留给标题收缩。
- 标准 `AppSwitch` 选中轨用 `primary`，风险提示放在相邻文案或状态点上。多行复选项可设 `align="start"` 让指示器靠上，保留标签和说明的阅读顺序。
- 工具栏选择器用 `AppSelect variant="toolbar"`，共享紧凑高度、浅底和内边距。改动来源、画布产物和版本只指定内容及宽度。编辑表单和筛选条件沿用字段外观。紧凑开关与标签共同响应点击，不按平台大号尺寸向相邻行延伸。
- 普通分段栏用 `control-track` 底和 3 内边距，选中项以 `control-thumb` 和加粗正文色突出。窄屏可用 `equal` 和短标签，保留完整 `accessibilityLabel`。
- 卡片内筛选用 `AppTabs variant="segmented" compact`，由共享控件确定轨道和选中底色的高度。不要给子项另设大号按钮的最小高度。顶部导航的玻璃分段栏按导航容器排版。

## 焦点与多输入方式

**同一任务应能通过不同输入方式完成。** 表单与输入交互按 Apple 的 [键盘](https://developer.apple.com/design/human-interface-guidelines/keyboards) 和 [无障碍](https://developer.apple.com/design/human-interface-guidelines/accessibility) 指南遵守以下焦点规则：

- 桌面端保留平台常用快捷键，焦点顺序跟随任务顺序。打开表单时聚焦有意义的首个控件，关闭后优先回到触发入口，入口已消失时选择仍有效的邻近控件。后台刷新和非阻塞提示不抢焦点。共享浮层没有承诺自动完成这些步骤。
- 键盘出现或文字放大后，仍应能滚动到字段、错误和提交按钮。
- 触屏对滑动、长按和悬停的可见等价入口，以及读屏名称、状态与播报要求见 [无障碍与通用验收](accessibility.md#跨输入方式与读屏语义)。

## 现有表单与输入栏

- **输入与校验**。[AppInput](../../shared/ui/Primitives.tsx) 透传输入行为。提供可访问名称，明确单行提交或多行编辑。添加仓库用 `autoFocus`、`submitBehavior="submit"`，回车与按钮共用 [submitAddRepo](../../desktop/store/repo/snapshotSync.ts)，内部再检查忙态和去空白后的路径。复盘规则用 `saveRetroRule` 校验标题和正文，失败保留输入并就地说明。
- **焦点去向**。多级选择返回后，让焦点回到刚才的入口。[SessionAgentFields.tsx](../../desktop/components/SessionAgentFields.tsx) 的 `changeOpen` 收到 `cancel` 时先退出搜索，再按当前层级返回，`goHome` 在视图更新且仍打开时聚焦原角色按钮。`Action.onPress` 提供可调用 `focus()` 的 `ActionOrigin`，可配合稳定的 `focusId` 定位重建后的按钮，调用方负责触发恢复。
- **输入法与快捷键**。[RepoComposer.tsx](../../desktop/components/RepoComposer.tsx) 的 `scheduleAutoFocus` 在聚焦前复核请求、输入节点和遮挡状态。输入法组合期间禁止发送和打断，技能选择器打开时回车不发送消息。`nativeLive()` 为真时普通提交排队。桌面端的 `mod+enter` 经 [insertComposerNewline](../../desktop/store/repo/drafts.ts) 先尝试 `triggerInterruptShortcut`，未处理才换行。不要全局截获 Enter。发送失败时按草稿键恢复内容，已有新文本时不覆盖。
- **软键盘**。[MobileShell.tsx](../../mobile/MobileShell.tsx) 在键盘出现时取键盘高度和底部安全区的较大值。避免子视图再次叠加。`AppSheet` 的移动端底部面板默认不额外避让键盘，需要时检查 `avoidKeyboard` 和 `safeAreaEdges`，只有应用垂直安全区时才计算该底部补偿。

输入区的桌面/移动容器排布见 [工作台专用布局](layout.md#工作台专用布局)。输入焦点外框、错误晃动的视觉参数见 [常见组件的视觉表现](motion.md#常见组件的视觉表现)，状态转换与触觉联动见 [组件微交互状态转换矩阵](micro-interactions.md#组件微交互状态转换矩阵) 的输入与数字字段、选择与开关以及 [触觉反馈与输入模态](micro-interactions.md#触觉反馈与输入模态)。

## 正反例

| 场景 | 推荐 | 避免 |
| --- | --- | --- |
| 运行环境切换目标机器 | 该页有 2 到 3 台时用分段，超过 3 台用 `AppSelect compact` | 把该数字当全局阈值，或靠缩小字号塞下任意数量的标签 |
| 搜索框与常规表单 | 侧栏搜索由图标、`AppInput variant="plain"`、清除按钮共用一个边框。独立表单字段沿用默认外框 | 在复合搜索框里再画输入边，或把配对页的自定义 `fieldClass` 套到所有字段 |
