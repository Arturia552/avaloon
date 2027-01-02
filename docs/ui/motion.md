# Motion & Micro-Interactions

本文收纳 Avaloon 动效与微交互的外部设计依据、共享动效令牌与 NSH 能力核实、动效选型表、常见组件的视觉表现、多元素编排与错峰约束及无需动画的场景。组件状态转换、触发与中断收尾、触觉反馈与运行时降级见 [micro-interactions.md](./micro-interactions.md)，减少动态效果下的视觉验收见 [accessibility.md](./accessibility.md#视觉无障碍与验收)。

## 设计依据与边界

**外部设计原则** 以 Apple 官方动效与反馈体系为首要依据，专业工程工作台的短节奏与多元素编排补充参考 Microsoft Fluent 2：

- [Apple HIG Motion](https://developer.apple.com/design/human-interface-guidelines/motion)：动效必须服务于空间层级、因果反馈与视线引导，不拖慢高频操作；手势操作保持物理连续性；开启 "减少动态效果" 时收紧弹簧过冲、避免大幅缩放或纵深位移，优先使用轻量淡变或直接切换。
- [Apple HIG Feedback](https://developer.apple.com/design/human-interface-guidelines/feedback)：在操作发生的位置给出即时、清晰、不过度的视觉状态确认，不单靠动效传达结果。
- [Apple HIG SF Symbols](https://developer.apple.com/design/human-interface-guidelines/sf-symbols)：按离散反馈 (`bounce` / `rotate`)、持续活动 (`pulse` / `breathe`) 与状态替换 (`replace`) 区分图标微动效语义。Avaloon 将这套语义映射到自绘 NSH `Canvas` 图标 [Glyph](../../shared/ui/Icon.tsx)，不直接依赖 Apple 系统符号框架。
- [WWDC23 Animate with springs](https://developer.apple.com/videos/play/wwdc2023/10158/)：以弹簧物理实现可打断、继承初速度的连续运动，按无弹跳 (`smooth`，Apple SwiftUI 默认 `0.5s` / `bounce 0`)、轻响应 (`snappy`，小幅弹跳) 与活泼弹跳 (`bouncy`，较大弹跳) 分级。Avaloon 借鉴弹簧分档与速度连续原则，但工作台高频操作需要更紧凑的结算节奏，以下所有毫秒值、位移幅度与弹簧刚度/阻尼均为 **Avaloon 自行制定的设计目标或当前实现参数**，并非 Apple 官方默认数值。
- [Microsoft Fluent 2 Motion](https://fluent2.microsoft.design/motion)：时长随元素面积与移动距离分级；用有序编排引导视线；列表或卡片组入场保持短错峰，超大集合或高频刷新改用并行或静态渲染，避免拖长等待。

**文档分工与互链** 本文定义动效参数、NSH 能力边界、视觉选型、典型组件视觉表现与多元素编排；组件的触发时机、状态转换、手势中断与恢复、触觉联动和运行时降级以 [micro-interactions.md](./micro-interactions.md) 为准，具体参见[组件微交互状态转换矩阵](./micro-interactions.md#组件微交互状态转换矩阵)、[中断、重复触发与收尾规则](./micro-interactions.md#中断重复触发与收尾规则)、[触觉反馈与输入模态](./micro-interactions.md#触觉反馈与输入模态)（参考 [Apple HIG Playing Haptics](https://developer.apple.com/design/human-interface-guidelines/playing-haptics)）及[减少动态效果与生命周期降级](./micro-interactions.md#减少动态效果与生命周期降级)。

## 动效令牌与 NSH 能力核实

**当前实现** 所有公开动效令牌与辅助函数定义在 [shared/ui/tokens.ts](../../shared/ui/tokens.ts) 并由 [shared/ui/index.ts](../../shared/ui/index.ts) 转出。新增界面直接引用现有名称，不虚构未定义的令牌；标记为**设计目标**的建议参数在未落地为令牌前不得伪装成现成常量。

### 现有时长、曲线与物理预设（`shared/ui/tokens.ts`）

| 令牌 / 函数 | 实际定义值 | 当前用途与状态 |
| --- | --- | --- |
| `motion` | `{ instant: 120, fast: 180, base: 240, slow: 360, dismiss: 120, reveal: 180, move: 220, locate: 600 }` (ms) | 时长标尺：`instant` / `dismiss` (120) 用于悬停显隐、收起箭头与快速淡入；`fast` / `reveal` (180) 用于边框、展开箭头、浮层/视图透明度与附件入场；`move` (220) 用于抽屉箭头旋转与布局默认时长；`base` (240) 用于常规图标微动效、错误晃动与图表更新；`slow` (360) 用于描边类图标 (`trace`)；`locate` (600) 用于旋转图标 (`spin`) 与定位扫光 |
| `easeOutCurve` | `'cubic-bezier(0.22, 1, 0.36, 1)'` | 颜色、透明度、描边、阴影与展开箭头旋转的标准减速曲线（用于 [PrismComposerShell](../../shared/ui/Prism.tsx)、消息操作栏、展开箭头等） |
| `exitCurve` | `'cubic-bezier(0.4, 0, 1, 1)'` | 快加速退场曲线。**当前已导出但尚无活跃调用点**；作为**设计目标**推荐用于非弹簧退场过渡 |
| `spring.tactile` | `{ stiffness: 520, damping: 32, mass: 0.85 }`（阻尼比约 0.76） | 最紧凑的微确认弹性：复制成功回弹、发送按钮激活、未读计数弹跳、单选圆点选中、交付完成打勾 |
| `spring.snappy` | `{ stiffness: 420, damping: 30, mass: 1 }`（阻尼比约 0.73） | 干脆的轻浮层与视图切换：[AppOverlay](../../shared/ui/Menu.tsx)、[FloatingStatusPill](../../shared/ui/Primitives.tsx)、[RemoteStatusPill](../../shared/ui/Primitives.tsx)、检查器页签与详情切入、附件芯片、图片灯箱缩放回弹、Android 返回预览回弹、复盘图表指针 |
| `spring.fluid` | `{ stiffness: 300, damping: 28, mass: 1 }`（阻尼比约 0.81） | 平滑低过冲的容器运动：[AppDialog](../../shared/ui/Dialog.tsx)、[MobileEdgeDrawer](../../shared/ui/Dialog.tsx)、[MobileStageDepth](../../shared/ui/Dialog.tsx)、`Collapsible` / `AccordionPanel` 的 `revealSpring`、桌面检查器停靠、问题卡、加载卡与布局重排 |
| `spring.gentle` | `{ stiffness: 180, damping: 24, mass: 1.1 }`（阻尼比约 0.85） | 柔和沉稳的数据与状态定格：画布图表指针 ([ChartCanvasView](../../desktop/components/canvas/ChartCanvasView.tsx)) 与任务图标完成定格 ([inspectorShared](../../desktop/components/inspectorShared.tsx))；无同名 CSS 弹簧字符串 |
| `springCurve` | `'spring(420, 30)'` | **注意命名对应**：刚度与阻尼 `(420, 30)` 对应物理预设 **`spring.snappy`**（省略 `mass` 按 NSH 默认 `1`）。用于 `popupSurface()`（菜单、Popover、Select、StatusHint）、`tooltip()`、`AppToaster` 的 `Toast` 及 `AgentModelPicker` 分段滑块 |
| `springSnappy` | `'spring(520, 32)'` | **注意命名错位**：虽然命名为 `springSnappy`，其刚度与阻尼 `(520, 32)` 实际对应 **`spring.tactile`**（且省略 `mass` 默认为 `1`，与 `spring.tactile.mass: 0.85` 略有差异），**并不对应 `spring.snappy` (`420, 30`)**。当前仅用于 `pressTransition()` |
| `springFluid` | `'spring(300, 28)'` | 对应物理预设 **`spring.fluid`**（默认 `mass = 1`）。**当前已导出但尚无页面调用**（底部面板由框架原生驱动，边缘抽屉使用 UI 线程 `Animated.spring` + `spring.fluid`） |
| `pressTransition(icon?)` | `reduceMotion()` 时返回 `{}`；否则 `transitionProperty` 桌面为 `'transform, background-color, border-color, box-shadow'`、移动端为 `'transform, background-color'`，`transitionDuration` 为 `icon ? 120 : 180`，`transitionTimingFunction` 为 `springSnappy` | 交互控件的按压与悬停过渡。按 NSH `ViewStyle` 声明，使用 `spring(...)` 时弹簧按物理参数自行结算，不依赖 `transitionDuration` 截断时长 |
| `pressScale(icon?)` | 桌面 (`platform.desktop`) 或 `reduceMotion()` 时返回 `{}`；移动端 `icon` 为 `scale(0.94)`，普通控件为 `scale(0.97)` | 移动端按下缩放反馈。桌面端故意保持几何尺寸与命中框不变，改由底色、描边和 `primaryPressedShadow` 表达按下 |
| `springLayout(preset?)` | 默认 `preset = 'fluid'`；`reduceMotion()` 时直接返回；调用 `LayoutAnimation.configureNext({ duration: motion.move, update: { type: 'spring', ...spring[preset] } })` | 全局下一帧布局更新重排（仅配置 `update` 阶段，不含 `create`/`delete`）。按 NSH `LayoutAnimationAnimation` 声明，传入物理 `stiffness`/`damping`/`mass` 时按物理结算，忽略 `duration`。用于输入框芯片区、待发送队列、思考步骤展开与桌面检查器停靠 |
| `transitionLayout(wide, duration?)` | 仅在 `wide && !reduceMotion()` 生效；`duration >= motion.move` 选 `spring.fluid`，否则选 `spring.snappy`；同样仅配置 `update` 阶段 | **当前已导出但无活跃调用点**。宽屏局部重排可评估是否改用 `springLayout` 或 `ViewRef.animateLayout` 避免波及无关节点 |

补充说明两个非公开/衍生辅助项：`popupEdgeStyle(from)` 也在 [tokens.ts](../../shared/ui/tokens.ts) 导出，`reduceMotion()` 时返回 `undefined`，否则提供 `opacity: 0` + `scale(0.95)` + 沿锚定方向 `8pt` 位移；持续循环周期 `auroraMotion` (`running: 1800`、`waiting: 3000`、`spin: 1200`、`sweep: 1200` ms) 定义在内部模块 [shared/ui/auroraMotion.ts](../../shared/ui/auroraMotion.ts)，未从 [shared/ui/index.ts](../../shared/ui/index.ts) 对外转出，供 `StatusDot`、`Spinner`、`SkeletonBlock` 等内部消费。

### NSH 动效能力与约束核实

对照 `.nsh/types/nsh/index.d.ts`、`.nsh/types/nsh/types.d.ts` 与 `.nsh/types/nsh/base.d.ts`，选型时优先匹配以下原生机制，避免在 JS 线程手写逐帧循环：

- **CSS 属性过渡 (`ViewStyle`)**：支持 `transitionProperty`、`transitionDuration`、`transitionDelay` 和 `transitionTimingFunction`（含 `cubic-bezier(...)` 与 NSH 扩展的 `spring(stiffness, damping[, mass])`）。`spring(...)` 自行按物理阻尼结算，此时 `transitionDuration` 不生效。
- **UI 线程组合动画 (`Animated` / `createMotion`)**：提供 `Animated.timing`、`Animated.spring`、`Animated.decay`、`Animated.keyframes` 及编排原语 `Animated.parallel`、`Animated.sequence`、`Animated.stagger(ms, list, { from })`、`Animated.delay`、`Animated.loop`；`createMotion` 封装多通道 `AnimatedValue` 及 `motions` 预设，在 `reduceMotion()` 下自动直达终态（除非显式 `ignoreReduceMotion`）。
- **布局动画边界 (`LayoutAnimation` vs `ViewRef.animateLayout`)**：`LayoutAnimation.configureNext` 覆盖同一提交帧内整个视图树，支持 `create`/`update`/`delete`（但 `springLayout` 仅配了 `update`）；`ViewRef.animateLayout(transition?)` 仅动画化目标视图、其子树及被它推移的兄弟帧，不动画化增删节点，也不会干扰同帧刷新的实时列表（见 [CoordinatorPanel](../../desktop/CoordinatorPanel.tsx) 任务抽屉收尾）。
- **框架内置控件动效 (`nsh/base`)**：`Tabs` 内置原生弹簧指示条；`Collapsible` 与 `AccordionPanel` 通过 `reveal` + `revealSpring` 原生裁剪高度并推动后续兄弟；`Menu`、`Popover`、`Select`、`HoverCard` 支持 `popupStartingStyle` / `popupEndingStyle`；`Tooltip`、`Toast` 支持 `startingClass` / `endingClass`（`Toast` 另含 `swipingClass`）；`Sheet` 原生处理边缘进退场、下滑与档位吸附；`Dialog` 通过 `animation` (`"fade"` / `"slide"` / `"none"`) 控制宿主进退场；虚拟化 `List` 通过 `maintainVisibleContentPosition` 保持流式跟底和视口稳定，**不提供虚拟化行的内置插删或重排动画**。

## 动效选型表

下表按动效语义归纳 Avaloon 的视觉选型。未特别注明者为**当前实现**，标明 **设计目标** 的为补充目标规范，行为触发与中断规则见[组件微交互状态转换矩阵](./micro-interactions.md#组件微交互状态转换矩阵)。

| 动效语义 | 作用对象 | 方向与幅度 | 时长及曲线 | 平台差异 | 静态替代 (`reduceMotion()`) |
| --- | --- | --- | --- | --- | --- |
| 按压与悬停反馈 | `Action`、`IconButton`、`NavItem`、`InlineAction`、列表操作行 | 移动端独立按钮按压 `scale(0.97)`（图标 `0.94`），文字链接、整行和卡片保持几何尺寸，以局部底色或透明度反馈；桌面仅变底色、描边与 `primaryPressedShadow`，无缩放 | `pressTransition(icon)`：`springSnappy` (`spring(520, 32)`)，样式属性声明 `120ms`/`180ms` | 桌面保留悬停态与阴影变化、`pressScale` 返回 `{}`；移动端按目标面积选择反馈 | 跳过过渡与缩放，即时切换按压/悬停/选中底色与清晰焦点环 |
| 状态微确认 / 轻弹 | 复制成功图标、发送按钮激活、未读计数增长、单选圆点、交付完成图标 | 轻微缩放回弹：图标 `0.7-0.72 -> 1`，发送按钮 `0.9 -> 1`，单选圆点 `0.6 -> 1`，未读药丸 `1 -> 1.06 -> 1` | `spring.tactile`（未读药丸先 `90ms` `easeOut` 抬升再弹簧回落） | 双端一致；移动端由交互层同步轻触觉 | 直接展示目标图标/计数与语义色文字（如 "已复制"、成功色点） |
| 控件状态切换 | `AppSwitch` 滑块、`AppCheckbox`、`RadioOption`、`AppTabs` 指示条 | 滑块水平位移动程 `14-20pt`；`AppTabs` 指示条沿主轴滑动至选中项 | `AppSwitch` 用 `transition-transform` + `pressTransition()`；`AppTabs` 指示条由 NSH `Tabs` 原生弹簧驱动 | 移动端滑块轨道更大 (`36x20` / `44x24`)，玻璃分段栏使用 `mobileGlassTabIndicatorSurface()` | 滑块与页签指示条即时跳至目标位置，保留选中底色、勾选图标与加粗字重 |
| 原位展开与收起 | `Collapsible`、`AccordionPanel`、展开箭头 (`chevronRight` / `chevronUp` / `chevronDown`) | 内容区高度从 `0` 弹簧展开并推动下方内容；箭头旋转 `0deg <-> 90deg` 或 `180deg` | 容器 `reveal` + `revealSpring={spring.fluid}`；箭头 `motion.reveal` (180ms) 展开 / `motion.dismiss` (120ms) 或 `motion.move` (220ms) 收起 + `easeOutCurve` | 双端一致；挂载时即启用 `reveal` 建立裁剪容器，首次渲染由 `follow_open` 以初始 `open` 静默建立基准，不在首次交互时才开启（仅搜索批量展开或 `reduceMotion()` 时关闭） | 展开区直接显隐、箭头即时切换角度，`expanded` 语义保持同步 |
| 锚定轻浮层 | `Tooltip`、`StatusHint`、`AppMenu`、`AppContextMenu`、`AppPopover`、`AppSelect`、`AppOverlay` | 沿锚定方向偏移 `8pt` + `scale(0.95) -> 1` + `opacity 0 -> 1`（`Tooltip` 为 `opacity-0 scale-95`） | `popupSurface()` 用 `springCurve` (`spring(420, 30)`)；`Tooltip` 为 `motion.instant` + `springCurve`；`AppOverlay` 为 `motion.instant` 淡入 + `spring.snappy`；**设计目标**：非弹簧退场优先 `motion.dismiss` (120ms) + `exitCurve` | `Tooltip` 仅桌面端；`AppMenu`/`AppContextMenu`/`AppSelect` 在桌面锚定弹出，在手机由框架转为底部面板 | 取消缩放与位移，仅即时切换或极短透明显隐，保持边界与阴影清晰 |
| 模态弹窗与抽屉 | `AppDialog`、`AppSheet`、`MobileEdgeDrawer`、`MobileStageDepth` | `AppDialog` 卡片上移 `10pt -> 0` + `scale 0.96 -> 1`；`MobileEdgeDrawer` 沿边缘 `100%` 宽滑入并联动主舞台 `scale 1 -> 0.97` 与景深模糊 | `AppDialog` 淡入 `motion.fast` + `spring.fluid`（遮罩 `fade`）；`AppSheet` 用原生抽屉弹簧；`MobileEdgeDrawer` / `MobileStageDepth` 用 UI 线程 `spring.fluid`（继承手势初速度） | `AppDialog` 多用于桌面居中表单；手机边缘抽屉由 `MobileEdgeDrawer` + `MobileStageDepth` 驱动 | 弹窗 `animation="none"` 直接显隐；抽屉直接切至开合终态，主舞台不缩放、不加动态景深 |
| 非模态通知与状态药丸 | `AppToaster` (`Toast`)、`FloatingStatusPill`、`RemoteStatusPill`、回底 `PillButton` | `Toast` 顶部下移 `8pt` 入场、右移 `16pt` 退场；状态药丸 `fadeInDown`；回底药丸上移 `12pt` + `scale 0.92 -> 1` | `Toast` 用 `springCurve`（滑动时 `transition-none`）；状态药丸用 `spring.snappy`；回底药丸 `150ms` 淡入 + `spring.snappy` | `Toast` 桌面顶部居中、手机右上避开悬浮顶栏；均支持手势滑走与手动关闭 | `Toast` 仅保留 `opacity-0` 显隐，状态药丸与回底按钮直接出现 |
| 同层视图与层级切换 | 检查器页签内容、任务详情切入、侧栏折叠/视图切换、桌面停靠检查器、Android 预测性返回 | 同层页签按顺序水平移 `+/-10pt`；详情切入右移 `14pt -> 0`；桌面侧栏折叠 `-8pt` / 展开 `-14pt`；停靠检查器 `20pt`；Android 返回预览缩放至 `0.945` + 偏移 `+/-16pt` | 同层与详情淡入 `motion.fast` + `spring.snappy`；桌面侧栏展开与停靠检查器用 `spring.fluid`（停靠另配 `springLayout('fluid')`）；Android 返回取消用 `spring.snappy` 回弹 | 停靠检查器与侧栏折叠仅宽屏桌面；手机采用边缘抽屉与预测性返回预览 | 取消横向位移与缩放，视图即时切换，保留顶栏标题与返回路径 |
| 列表增删重排 | 输入框芯片托盘、待发送队列、附件芯片；**设计目标**：非虚拟化短列表行 | 托盘与队列高度重排；附件芯片 `scale 0.88 -> 1` + `opacity 0 -> 1`；**设计目标**：短列表新增行 `4-6pt` 轻移淡入、移除行淡出并收拢 | 周边重排用 `springLayout('fluid')` 或局部 `ViewRef.animateLayout`；附件芯片 `motion.reveal` + `spring.snappy` | 双端一致；虚拟化 `List` 不做行级插删动画 | 直接增删并更新布局，保持滚动位置不跳动 |
| 消息与卡片入场 | `Message`（新到达非流式消息）、问题卡、任务行状态文字 | 用户气泡上移 `6pt -> 0`，助手消息上移 `4pt -> 0`；问题卡上移 `10pt -> 0` + `scale 0.98 -> 1`；状态文字上移 `4pt -> 0` | 消息 `160ms` 淡入 + `180ms` `easeOut` 位移；问题卡 `160ms` 淡入 + `spring.fluid`；状态文字 `160ms` `easeOut` | 双端一致；仅在底部实时到达时播放，历史加载与切会话不播 | 新消息、问题卡和状态更新直接原位显现，无位移 |
| 焦点、拖拽与校验 | `PrismComposerShell`、表单字段边框、代码引用高亮、校验错误提示 | 输入栏聚焦/拖拽过渡描边与柔影；校验失败轻微水平晃动 (`motions.headShake`) | 边框与阴影 `motion.fast` + `easeOutCurve`（**设计目标**：常规单行字段边框可用 `motion.instant` + `easeOutCurve`）；错误晃动 `motion.base` (240ms，`RepoComposer` 特例 280ms) | 桌面强调 `focus-visible` 键盘轮廓与文件拖拽态；移动端输入栏聚焦与键盘态联动 | 保留即时焦点环、错误边框与就地红色错误说明，不播放水平晃动 |
| 加载、活动与单次定位 | `createDelayedReveal`、`SkeletonBlock`、`Spinner`、`StatusDot`、`AppProgress` / `TopProgressBar`、`EvidenceScanBeam` | 延迟 `150ms` 显现占位/加载卡；骨架透明度 `1 <-> 0.5`；`StatusDot` 单色呼吸或等待涟漪；定位/里程碑单次横扫光带 | 延迟阈值 `150ms`；循环周期取内部 `auroraMotion` (`spin 1200` / `running 1800` / `waiting 3000` ms，30fps)；加载卡 `motion.fast` + `spring.fluid`；扫光 `motion.locate` (600ms) 或成功态 `420ms` | 不可见、后台或窗口最小化时由 `MotionScope` / 生命周期暂停循环 | 骨架静态浅底、状态点静态实心、不定进度条静态占比、`EvidenceScanBeam` 改为 `800ms` 静态高亮 (`bg-hit` / `bg-success/15`) |

## 常见组件的视觉表现

以下逐类说明视觉运动形态、现有实现与目标边界。状态机与触发条件见[组件微交互状态转换矩阵](./micro-interactions.md#组件微交互状态转换矩阵)。

- **列表增删重排**
  - **当前实现**：短集合容器（[RepoComposer](../../desktop/components/RepoComposer.tsx) 的选项/附件/代码引用托盘、[NativeQueueTray](../../desktop/components/NativeQueueTray.tsx) 的待发送队列、[CoordinatorThinking](../../desktop/components/CoordinatorThinking.tsx) 的分组展开）使用 `springLayout('fluid')` 平滑重排周边高度；[ComposerAttachments](../../desktop/components/ComposerAttachments.tsx) 新增附件芯片叠加 `opacity 0 -> 1` (`motion.reveal`) 与 `scale 0.88 -> 1` (`spring.snappy`)。虚拟化消息流和文件列表采用 NSH `List`，通过 `maintainVisibleContentPosition` 保持阅读锚点稳定，不做行级动画。
  - **设计目标**：非虚拟化短列表（如设置项增删、少量队列项调整）增删时，优先用局部 `ViewRef.animateLayout({ type: 'spring', ...spring.fluid })` 避免牵动页面中其他实时刷新区域；新增行可附加 `4-6pt` 轻量淡入（`motion.fast`），删除行先快速淡出（`motion.dismiss` + `exitCurve`）再收拢高度。严禁在虚拟化 `List` 滚动复用或全量刷新时附加行动画。
- **导航层级**
  - **当前实现**：同层 `AppTabs` 指示条由框架原生弹簧滑动；[RepoInspector](../../desktop/components/RepoInspector.tsx) 页签内容与 [RepoSidebar](../../desktop/components/RepoSidebar.tsx) 移动端视图切换按顺序做 `+/-10pt` 水平轻移（`spring.snappy`）与淡入（`motion.fast`）；[RepoInspectorTasks](../../desktop/components/RepoInspectorTasks.tsx) 进入任务详情做右向 `14pt -> 0` 切入（`spring.snappy` + `motion.fast`）。桌面侧栏折叠/展开分别用 `-8pt` (`spring.snappy`) 与 `-14pt` (`spring.fluid`)，停靠检查器用 `springLayout('fluid')` + `20pt` 位移 (`spring.fluid`)。手机左右边缘抽屉由 [MobileEdgeDrawer](../../shared/ui/Dialog.tsx) 1:1 跟手并在松手时继承速度以 `spring.fluid` 结算，同步驱动 [MobileStageDepth](../../shared/ui/Dialog.tsx) 主舞台缩至 `0.97` 及渐进景深模糊；右侧抽屉存在上级页面时右拉进入 `stepBack` 阻尼预览（阻尼系数 `0.22`，上限 `44pt`）；[MobileShell](../../mobile/MobileShell.tsx) 响应 Android 预测性返回将主容器缩放至 `1 - p * 0.055` 并横向偏移 `+/-p * 16pt`，取消时以 `spring.snappy` 回弹。
  - **设计目标**：同层切换位移不超过 `12pt`，且方向始终与标签顺序一致；下钻从末尾侧切入、返回朝起始侧退回；跨仓库或跨会话切换属于上下文重置，直接切换不做方向滑动（参考现有 `sessionSwitched` 分支）。
  - **页面特例**：[AgentModelPicker](../../desktop/components/AgentModelPicker.tsx) 的推理强度分段滑块支持横向拖拽跟手、松手后以 `springCurve` 吸附至目标档位，该实现仅用于连续档位滑块，普通分段控件直接复用 `AppTabs`。
- **消息入场**
  - **当前实现**：[WorkbenchUI](../../desktop/WorkbenchUI.tsx) 的 `Message` 仅对用户停留在底部时新到达的非流式消息播放入场：用户气泡 `translateY 6pt -> 0`、助手消息 `4pt -> 0`（`180ms` `easeOut`），并行 `opacity 0 -> 1`（`160ms` `easeOut`）。流式输出期间用 `StreamingCaret` 呼吸闪烁（透明度 `0.92 <-> 0.28`，半周期 `480ms`，30fps），流式完成后转为正式消息不再重复入场。发送中菊花经 `createDelayedReveal` (150ms) 延迟出现，发送完成后以 `motions.fadeOut` (`motion.fast`) 淡出。关联的新问题卡（[CoordinatorPanel](../../desktop/CoordinatorPanel.tsx)）以 `160ms` 淡入 + `10pt` 上移 + `scale 0.98 -> 1` (`spring.fluid`) 出现；任务行阶段文字切换做 `4pt` 上移 + `opacity 0.5 -> 1` (`160ms`)；回底药丸以 `150ms` 淡入 + `12pt` 上移 + `scale 0.92 -> 1` (`spring.snappy`) 浮现，未读数增加时轻弹至 `1.06` (`90ms`) 再以 `spring.tactile` 回落。
  - **设计目标**：对话消息入场克制在 `8pt` 以内且不带大幅过冲，保持长文阅读重心平稳；流式 Markdown 逐段追加不做逐字或逐行入场位移。
- **图标变化**
  - **当前实现**：[Glyph](../../shared/ui/Icon.tsx) 在 NSH `Canvas` 上按 [icons.generated.ts](../../shared/ui/icons.generated.ts) 的 `motion` 语义为单个图标提供分部件微动效：方向轻推 `+/-1.7pt`（`send`、`back`、`forward`、`down`、`lift`、`launch`、`separate`）、旋转（`rotate` `45deg`、`turn` `90deg`、`reverse` `-42deg`、`lid` `-9deg`、`spin` `360deg`）、缩放（`pop` `+22%`、`grow` 纵向 `+24%`、`shrink` `-18%`）与路径描边（`trace`，如 `check`、`attach`、`resolveCheck`）。时长取 `spin` `motion.locate` (600ms)、`trace` `motion.slow` (360ms)、其余 `motion.base` (240ms)，曲线 `easeOut`。桌面悬停时播放，移动端默认关闭悬停动画，仅在 `check` + `tone="success"` 等确认态触发；静态标签图标（如 `AppTab`、`EmptyState`）传 `animate={false}`。折叠指示箭头通过 CSS `transform` 旋转 `90deg` / `180deg`（`easeOutCurve`）。复制与交付成功图标在切换为 `check` 时叠加 `scale 0.7-0.72 -> 1` (`spring.tactile`)。
  - **设计目标**：参照 Apple SF Symbols 的离散确认、状态替换与持续提示分类，同一组工具栏内只对当前被交互或发生状态变化的单个图标播放动画；避免为装饰性静态图标加持续循环或集体晃动。
  - **页面特例**：欢迎页的 [AgentWelcome](../../shared/ui/AgentMark.tsx)（`5200ms` 待机、`540ms` 唤醒、`420ms` 悬停形变）和 [RepositoryWelcomeFolder](../../desktop/components/RepositoryWelcomeFolder.tsx)（`4800ms` 待机）属于空态品牌主视觉特例，不推广至常规内容区。
- **表单焦点、输入与校验**
  - **当前实现**：所有交互控件通过 `focusRingClass`（2px 主题轮廓、偏移 1px）在键盘聚焦时即时显示，不延迟描边。常规输入字段（`AppInput`、`AppNumberInput`）聚焦切换 `border-ring`。输入栏容器 [PrismComposerShell](../../shared/ui/Prism.tsx) 在聚焦或拖入文件/代码引用时以 `motion.fast` + `easeOutCurve` 平滑过渡 `box-shadow, border-color`；[RepoComposer](../../desktop/components/RepoComposer.tsx) 在草稿从空变为可发送时对发送按钮做 `scale 0.9 -> 1` (`spring.tactile`)，移动端输入预测胶囊以 `motion.reveal` 淡入 + `6pt` 上移 (`spring.fluid`) 入场。校验或提交错误在 [AuthLoginModal](../../desktop/components/AuthLoginModal.tsx) 与 [PairingView](../../mobile/PairingView.tsx) 使用 `motions.headShake` (`motion.base` 240ms)，在 [RepoComposer](../../desktop/components/RepoComposer.tsx) 使用 `280ms`（页面特例）。
  - **设计目标**：独立表单字段的边框色变化如需过渡，建议限制在 `motion.instant` (120ms) + `easeOutCurve`，键盘焦点外轮廓始终即时可见；错误晃动仅针对当前阻断提交的错误行，不抖动整张弹窗或后台异步错误。
- **浮层**
  - **当前实现**：`tooltip()` 仅桌面端，用 `opacity-0 scale-95` + `motion.instant` + `springCurve`。`AppMenu`、`AppContextMenu`、`AppPopover`、`AppSelect` 与 `StatusHint` 复用 `popupSurface()` (`springCurve`) 与 `popupEdgeStyle()`（`opacity: 0`、`scale(0.95)`、沿锚定方向 `8pt` 位移）。[AppOverlay](../../shared/ui/Menu.tsx) 入场用 `Animated.parallel`（`motion.instant` 淡入 + `scale 0.95 -> 1` + `+/-8pt` `spring.snappy`）。[AppDialog](../../shared/ui/Dialog.tsx) 以 `fade` 呈现遮罩、并行让卡片以 `motion.fast` 淡入 + `10pt` 上移 + `scale 0.96 -> 1` (`spring.fluid`) 落地。[AppSheet](../../shared/ui/Dialog.tsx) 由框架驱动边缘滑入、档位停靠与下滑关闭。[AppToaster](../../shared/ui/Toast.tsx) 的单条 `Toast` 采用 `-8pt` 下落入场、`+16pt` 右移退场与 `springCurve`，拖动时切 `transition-none` 保持 1:1 跟手。
  - **设计目标**：浮层退场应短于或等于入场（非弹簧退场优先取 `motion.dismiss` 120ms + `exitCurve`），避免关闭拖尾阻碍连续点击；遮罩与浮层主体并行过渡，不拆成先遮罩后弹卡的两段等待。
- **加载反馈**
  - **当前实现**：[createDelayedReveal](../../shared/ui/Primitives.tsx) 默认延迟 `150ms` 才展示加载占位，避免短请求闪烁（已用于 `RepositoryLoadState`、`MarkdownInlineImage`、`SendingSpinner` 与 `MobileShell` 首屏初始化）；[SkeletonBlock](../../shared/ui/Primitives.tsx) 在活跃生命周期且未减少动态效果时以 `1800ms` 周期、30fps 做 `opacity 1 <-> 0.5` 缓动呼吸；[RepositoryLoadState](../../desktop/components/RepositoryLoadState.tsx) 加载卡以 `motion.fast` 淡入 + `8pt` 上移 (`spring.fluid`) 出现；`Spinner`（`1200ms` 匀速旋转）、`AppProgress` / `TopProgressBar`（`1200ms` / `1150ms` 光带横扫，30fps）和 `StatusDot`（运行 `1800ms` 呼吸 / 等待 `3000ms` 涟漪，30fps，`intensity` 切换用 `spring.fluid`）统一受 `MotionScope` 与应用生命周期控制。[EvidenceScanBeam](../../shared/ui/Prism.tsx) 仅作单次里程碑/定位扫光（定位 `motion.locate` 600ms，候选就绪或交付成功 `420ms` 为页面特例）。
  - **设计目标**：占位替换为真实内容时优先维持原外框与基线，仅做轻量淡入（不超过 `motion.fast`），避免先塌陷再撑开；同一面板不同时展示多个竞争注意力的循环动画。

## 多元素编排与错峰约束

参考 [Microsoft Fluent 2 Motion](https://fluent2.microsoft.design/motion) 的编排原则与 [Apple HIG Motion](https://developer.apple.com/design/human-interface-guidelines/motion) 的克制要求，多元素协同按以下规则选型。NSH 原生提供 `Animated.parallel`、`Animated.sequence`、`Animated.stagger` 与 `transitionDelay`；**当前实现**广泛使用并行与少量顺序动画，**尚未在业务列表中使用错峰 (`Animated.stagger`)**，下方错峰参数均为 **Avaloon 设计目标建议值**（非 Apple 官方数值，也不是已有令牌）。

| 编排方式 | 适用场景 | 参数与边界 | 示例 |
| --- | --- | --- | --- |
| **并行 (Parallel)** | 同一对象的多属性变化（透明度 + 位移 + 缩放）；强因果关联的主从容器（遮罩与弹窗、抽屉与主舞台景深） | 透明度时长不长于位移/弹簧定格时长（常用 `motion.instant` 120ms 或 `motion.fast` 180ms 淡入配合 `spring.snappy` / `spring.fluid`），让内容在到位前即可读 | **当前实现**：`AppDialog` 卡片入场、`AppOverlay`、`MobileEdgeDrawer` 与 `MobileStageDepth` 同步弹簧 |
| **顺序 (Sequence)** | 单元素的两段强调反馈；严格先后依赖的队列切换或单次扫光收尾 | 仅用于 2 个短阶段；禁止把 "遮罩 -> 容器 -> 内部表单项" 拆成长串行链拖慢交互 | **当前实现**：未读药丸 `90ms` 抬升后 `spring.tactile` 回弹、`EvidenceScanBeam` 停留后淡出、`ConfirmDialogHost` 等前一条关闭后再开下一条 |
| **错峰 (Stagger)**（**设计目标**） | 低频、首次呈现、具有明确阅读顺序的短卡片组（如复盘概览卡、少量指标卡、向导选项组，通常 2 到 6 项） | **Avaloon 设计目标建议值**：单项间隔 `20-35ms`（紧凑行/芯片 `20-25ms`，大卡片 `30-35ms`）；**错峰数量上限 5-6 项**（超出部分不再递增延迟，与末项同时显现或静态呈现）；**总启动延迟上限**：桌面工作台不超过 `120ms`（对齐 `motion.instant`），移动端全屏卡片组不超过 `150ms`。NSH 可用 `Animated.stagger(ms, list, { from: 'first' })` 或递增 `transitionDelay` 实现 | **设计目标**：首次展开的 3-5 张复盘概览卡按阅读顺序做 `25-30ms` 轻错峰淡入，总启动延迟不超过 `120ms` |

**禁止错峰的高频与实时场景**

- 虚拟化长列表（`List` 滚动加载、消息历史翻页、代码 Diff 行、任务日志流）：行节点会被回收复用，错峰会引发延迟空白和错位闪烁。
- 实时流式输出与高频刷新（协调员流式正文、思考步骤递增、终端输出、任务耗时读秒、后台轮询更新）。
- 搜索、筛选与排序结果（侧栏搜索、技能选择器过滤、模型检索）：每次键入都会重算列表，错峰会明显制造滞后感。
- 跨仓库/跨会话整页切换：属于上下文重置，应整体即时就绪。
- 工具栏按钮组、菜单项列表与表单字段组：用户打开浮层或面板后预期可立即点击任意目标，菜单项和表单控件须随容器并行显现。
- 开启 `reduceMotion()` 时一律取消错峰与延迟。

## 无需动画的场景

**设计目标** 与 **当前实现** 共同遵守以下零动效边界，避免为了 "有动效" 而增加视觉噪声或延迟：

- **高频输入与键盘导航**：字符键入、光标移动、代码编辑、终端刷屏、搜索即时过滤、Tab 焦点切换（`focusRingClass` 即时显现，不做焦点拖尾）。
- **上下文硬切换**：切换仓库、切换会话、切换远程 PC 或重置主视图时直接切换内容，不用方向滑动制造虚假的同级位置关系。
- **桌面端按钮几何尺寸**：桌面鼠标点击要求命中框绝对稳定，`pressScale` 在桌面返回 `{}`，不缩放普通按钮或列表行。
- **瞬时完成的请求**：耗时低于 `150ms` 的加载由 `createDelayedReveal` 直接跳过骨架、加载卡与发送中指示器，不闪现过渡占位。
- **实时读秒与流式文本增长**：耗时计时、百分比数字和流式 Markdown 文本直接原位更新（配合 `tabular` 防止数字宽度抖动），不给每次数值变化加弹跳或位移。
- **高优先级阻塞与安全提示**：危险确认文案、只读限制、离线与权限错误直接可读，不用慢速展开或循环闪烁分散判断。
- **非活跃与降级环境**：开启 `reduceMotion()`、窗口最小化、应用进入后台或处于未激活的 `MotionScope` 时停止所有装饰性和循环动画，保留状态文字与真实进度。

## 正反例

| 场景 | 推荐 | 避免 |
| --- | --- | --- |
| CSS 弹簧曲线与按压缩放 | 浮层用 `springCurve` (`spring(420, 30)`，对应 `spring.snappy`)，按压直接复用 `pressTransition()` / `pressScale()` | 把 `springSnappy` (`spring(520, 32)`) 当作 `spring.snappy`，或在桌面端手写按钮按下缩放 |
| 列表与多元素入场 | 虚拟化 `List`、搜索结果和菜单项随容器即时/并行呈现；仅首次短卡片组按上限轻错峰 | 给消息历史、Diff 行、搜索过滤或工具栏按钮逐项加错峰延迟 |
