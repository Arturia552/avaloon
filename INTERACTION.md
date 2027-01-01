# Avaloon 交互规范

新增或修改交互时，以 [Apple Human Interface Guidelines](https://developer.apple.com/design/human-interface-guidelines/) 为首要外部依据。规范严格区分**设计目标**（新增与改造契约）、**当前实现**（共享封装与令牌统一行为）、**局部实例**（单页落地参数，不直接推广）与**场景例外**（仅适用于所列页面）。平台能力以实际宿主为准；视觉层级、材质、布局与动效视觉参数见 [DESIGN.md](DESIGN.md)。

本文是操作、状态、事件归属与反馈的总入口。开发前先读本文与 [DESIGN.md](DESIGN.md) 的核心正文，再按任务查阅 `docs/ui/` 专题，最后对照 [参考实现索引](docs/ui/references.md) 核对同平台调用处与 `.nsh` 声明。组件选型严格遵循 [AGENTS.md](AGENTS.md#nsh-组件选型) 的 P0-P3 顺序，详细规则只维护在对应专题。

## 先明确操作结果

按 [Apple 按钮](https://developer.apple.com/design/human-interface-guidelines/buttons)、[分栏导航](https://developer.apple.com/design/human-interface-guidelines/split-views) 和 [反馈](https://developer.apple.com/design/human-interface-guidelines/feedback) 指南设计一次完整操作。以跨机操作为例，用户在按下按钮前就应能判断会话将留在哪台 PC 上。

| 设计目标 | 应当做到 | 避免 |
| --- | --- | --- |
| 结果可预测 | 写清动作和对象，区分 "迁移会话" 与 "投递补丁"。迁移前说明当前 PC 将变为只读 | 两种模式都只写 "确定"，提交后才解释影响 |
| 用户掌握去向 | 手机已配对时让用户决定迁移后是否切换。目标离线时要求重选 | 刷新列表后把用户选中的目标替换成另一台在线设备 |
| 上下文连续 | 桌面分栏保留当前选中项，紧凑布局进入详情后提供回到原对象的路径。切换布局时尽量保留草稿、选择和阅读位置 | 把窗口变窄当成一次新建会话，或让晚到的结果覆盖当前对象 |
| 反馈及时 | 按下时给出响应，请求期间显示当前动作，结果确认后才报告成功 | 仅凭按下、收起面板或动画结束就显示 "已迁移" |

## NSH 事件与受控状态

按 [AGENTS.md](AGENTS.md#nsh-组件选型) 和 [组件复用边界](docs/ui/components.md#组件复用边界) 选定控件后，以该层公开的回调类型为准。一次操作只提交一次，避免同时在外层容器和内部控件上处理同一动作。

| 入口 | 事件与状态归属 |
| --- | --- |
| 按钮与命令 | `nsh/base` 的 `Button` 用 `onPress` 执行动作。`onPressDown` 可做按下反馈，移出或取消也会触发 `onPressUp`，不能据此提交。`Action.onPress` 接收 `ActionOrigin`，`AppMenuItem` 用 `onSelect` 执行命令 |
| 输入与选择 | [RemotePanel](desktop/RemotePanel.tsx) 的 `AppInput` 和 `AppSelect` 都在 `onChange` 中读 `e.value`。前者为字符串，后者清空时为 `null`。`AppSwitch` 和 `AppCheckbox` 读 `e.checked`。不要读取 DOM 的 `e.target.value` 或改接 `onChangeText` |
| 受控浮层 | 父级传 `open` 时，在 `onOpenChange` 中按 `e.open` 更新同一份状态，避免直接取反。`AppPopover` 和 `AppSheet` 还提供 `e.reason`，`AppMenu` 和 `AppDialog` 的封装只声明 `e.open` |

一个值只由一处维护。`AppPopover` 自行管理开合时可用 `defaultOpen` 指定初始状态。底部 `AppSheet` 的开合与停靠高度分开管理，受控档位用 `detent` 和 `onDetentChange` 的 `e.detent`，只需初始档位时用 `defaultDetent`。多个关联状态需要一起更新时用 `batch`，例如 [WorkbenchApp](desktop/WorkbenchApp.tsx) 在切换设置页签时同时收起导航。

## 核心交互与平台边界

- **复用与容器责任**：按 [AGENTS.md](AGENTS.md#nsh-组件选型) 的 P0-P3 顺序先复用共享封装与 `nsh/base` 控件，把定位、遮罩、下滑和原生关闭交给容器，页面不叠加重复遮罩或全局按键监听。
- **平台能力边界**：按 `platform.desktop`、`compact`、`touch` 与目标模块 `isAvailable` 判断能力，区分窄桌面与手机，不用窗口宽度推断原生菜单或触觉；缺少原生能力时仍能通过页面控件完成操作并看到结果。
- **操作边界与真实结果**：同一处只保留一个活动面板，一次返回只处理一层，提交中仅锁定互斥操作并核对父级返回路径；写入结果不明时先核对再重试，不以按下、收起或动画结束冒充成功。
- **复用稳定与不堆积**：历史水合、虚拟列表复用和流式输出不重播入场动画；命令式动画用序号防重并在清理时停止，批量状态变更用 `batch()` 合并。

## 无障碍与降级底线

- **多输入方式与焦点管理**：同一任务必须支持键鼠、触屏与读屏完成。桌面保留焦点顺序、初始聚焦与关闭回焦，后台刷新和非阻塞提示不抢焦点；键盘弹起或字号放大后仍可滚动至字段、错误与提交按钮。
- **触屏等价入口与读屏语义**：触屏为滑动、长按和悬停提供可见等价入口；读屏能辨认对象、动作、选中或展开状态及结果，不单靠颜色、动效或触觉传达失败，避免高频读秒触发播报。
- **减少动态效果与生命周期降级**：运行时开启 `reduceMotion()` 必须立即停止在途动画、收敛到终态并释放滞留浮层，严禁把卸载、解锁或状态提交挂在动画完成回调上；循环动效受 `MotionScope` 与前台生命周期约束，真实耗时读秒不受 `reduceMotion()` 暂停。详细验收见 [accessibility.md](docs/ui/accessibility.md) 与 [micro-interactions.md](docs/ui/micro-interactions.md#减少动态效果与生命周期降级)。

## 按任务选择专题

交互行为、状态转换、无障碍验收与对应视觉细则维护在以下 12 份专题中，按当前任务直达：

| 专题 | 适用任务与核心内容 |
| --- | --- |
| [表单、输入与焦点](docs/ui/forms.md) | 字段与分段控件、焦点顺序与回焦、校验/输入法/快捷键、软键盘避让与表单正反例 |
| [操作入口、弹窗与抽屉](docs/ui/overlays.md) | 入口选型、双端浮层行为、弹窗与抽屉布局、返回/关闭/取消、滞留卸载与保存拦截、危险确认 |
| [导航、返回与平台能力](docs/ui/navigation.md) | 桌面 Escape 与 `stepBackInspector`、手机 `BackHandler` 分发链、边缘抽屉手势与原生能力检查 |
| [异步操作、加载与反馈](docs/ui/feedback.md) | 提交到完成全周期、后台迁移恢复、加载视觉稳定性与骨架、首次加载/刷新/重试、反馈落位 |
| [微交互、触觉与降级](docs/ui/micro-interactions.md) | 6 阶段状态机、15 类组件微交互矩阵、5 条中断收尾规则、触觉反馈、运行时降级与场景验收清单 |
| [无障碍与通用验收](docs/ui/accessibility.md) | 跨输入方式等价入口与读屏语义、12 项视觉无障碍与稳定性验收标准 |
| [组件与控件选型](docs/ui/components.md) | P0-P3 组件复用边界、组件选型表、按钮层级与尺寸、候选卡与折叠区的渐进披露 |
| [动效视觉与编排](docs/ui/motion.md) | 动效令牌与 NSH 能力核实、动效选型表、组件视觉表现、多元素编排错峰与无需动画场景 |
| [界面文案与信息精简](docs/ui/writing.md) | 文案精简原则、按钮与错误微文案、空状态与 `EmptyState` |
| [布局与响应式](docs/ui/layout.md) | 布局三问、桌面与手机区域布局、NSH 测量与滚动性能、工作台专用布局 |
| [视觉基础](docs/ui/foundations.md) | 主题颜色与状态色、字阶、间距令牌、海拔层级、Liquid Glass 材质边界与圆角 |
| [参考实现索引](docs/ui/references.md) | 按界面与交互场景直达成熟页面源码、共享封装及调用处 |

### 常见任务阅读组合

- **表单提交、输入栏与快捷键**：读 [forms.md](docs/ui/forms.md)、[feedback.md](docs/ui/feedback.md#从可提交到完成) 与 [writing.md](docs/ui/writing.md)，核对受控 `onChange` 与校验错误落位。
- **弹窗、抽屉、确认框与返回链**：读 [overlays.md](docs/ui/overlays.md) 与 [navigation.md](docs/ui/navigation.md)，确认 `createRetainedValue` 退场清理、保存态拦截与 `BackHandler` 优先级。
- **异步加载、刷新与状态提示**：读 [feedback.md](docs/ui/feedback.md) 与 [components.md](docs/ui/components.md#渐进披露)，兼顾延迟骨架、原位刷新和摘要展开隔离。
- **微交互状态机、手势与触觉**：对照 [motion.md](docs/ui/motion.md) 与 [micro-interactions.md](docs/ui/micro-interactions.md)，上线前按 [accessibility.md](docs/ui/accessibility.md) 与 [微交互场景验收清单](docs/ui/micro-interactions.md#微交互场景验收清单) 验证。
