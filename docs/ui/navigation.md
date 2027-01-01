# 导航、返回与平台能力

本文规范 Avaloon 的桌面与移动端返回层级、边缘抽屉与系统返回手势、以及原生平台能力的运行时检测。分栏停靠与手机抽屉布局见 [区域布局规则](layout.md#区域布局规则)，浮层原生关闭与保存期拦截见 [关闭与卸载](overlays.md#关闭与卸载)，返回与关闭的语义区分见 [返回、关闭、取消与恢复](overlays.md#返回关闭取消与恢复)，抽屉弹簧与导航切换的视觉和中断细则见 [常见组件的视觉表现](motion.md#常见组件的视觉表现) 与 [微交互、触觉与减少动态效果](micro-interactions.md#组件微交互状态转换矩阵)。

## 导航与返回

**一次返回只处理一层。** 依据 [Apple 工具栏](https://developer.apple.com/design/human-interface-guidelines/toolbars) 区分退回上一级和关闭整个任务。桌面端 `WorkbenchApp` 在模态层或终端打开、消息输入框编辑或组合输入时让出页面级 Escape。可处理时优先让检查器退一级，其次清除消息搜索。[stepBackInspector](../../desktop/store/repo/navigation.ts) 在有上级记录时恢复前一项，到根层才关闭检查器。

移动端收到系统返回事件时，按以下调用链核对。浮层自身的原生关闭事件另按 [关闭与卸载](overlays.md#关闭与卸载) 的规则处理，避免一次手势同时关闭面板和底层页面。

1. [MobileShell](../../mobile/MobileShell.tsx) 的 `BackHandler.on('press')` 依次检查 APK 更新提示、应用设置、扫码、配对，再委托工作区。配对首页没有进行中的步骤也没有选中 PC 时返回 `false`。`progress` 只处理手势预览和回弹。
2. [Workspace.tsx](../../mobile/Workspace.tsx) 注册的 `p.back` 先收起跨机面板并返回 `true`，否则调用 `nav.back()`。
3. [WorkbenchApp.tsx](../../desktop/WorkbenchApp.tsx) 的 `navigation.back()` 按优先级处理授权、输入栏面板、更多菜单、搜索及其他对话框，再处理抽屉、终端、检查器等。已处理返回 `true`，没有可退内容返回 `false`。增加入口时同时检查 `anyModalOpen`、自动聚焦和返回分支。

## 手势与平台能力

- **边缘抽屉**。[WorkbenchApp](../../desktop/WorkbenchApp.tsx) 和 [RepositoryWorkbench](../../desktop/RepositoryWorkbench.tsx) 分别复用 `createMobileEdgeOpenResponder` 处理左右边缘，把返回的 `panHandlers` 绑定到对应容器。共享实现用 `PanResponder.create`，按下时不抢占事件，移动后才检查入口是否可用、起点是否在边缘、是否单指且横向移动方向正确。普通滚动和点击留给原控件。`onPanResponderRelease` 判定是否完成，`onPanResponderTerminate` 取消预览。
- **系统返回**。`nsh/mobile` 的 `BackHandler` 处理 Android 返回。预测性返回的 `progress` 仅用于预览，`end` 后由 `press` 执行返回，`cancel` 只复位。复用 `MobileShell` 的分发与监听清理，避免子页面再注册一套返回逻辑。保留可见返回入口，不假设其他平台提供相同事件。
- **平台能力**。按目标模块核对可用性。例如 `WorkbenchApp` 用 `nsh/desktop` 的 `isAvailable` 判断能否设置应用菜单，触觉由共享函数检查 `nsh/mobile` 的可用性和系统类型（见 [触觉反馈与输入模态](micro-interactions.md#触觉反馈与输入模态)）。不要用窗口宽度推断原生能力，缺少能力时仍要能通过页面控件完成操作并看到结果。

边缘抽屉弹簧衔接、`BackHandler` 预测性返回和检查器切换的状态机与中断收尾见 [组件微交互状态转换矩阵](micro-interactions.md#组件微交互状态转换矩阵) 的页面导航和检查器与 [中断、重复触发与收尾规则](micro-interactions.md#中断重复触发与收尾规则)。
