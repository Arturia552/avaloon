# 布局与响应式 (Layout)

本文收纳 Avaloon 的布局原则、区域布局规则、窄桌面与移动端平台差异、NSH 容器测量与性能约束及工作台专用布局。4px 间距令牌与语义间距预设见 [foundations.md](./foundations.md#间距令牌)，弹窗与抽屉布局见 [overlays.md](./overlays.md#弹窗与抽屉布局)，导航返回与抽屉手势见 [navigation.md](./navigation.md)，成熟页面实现见 [references.md](./references.md)。

## 布局原则

**设计目标** 先排内容，再放导航和操作。按 [HIG 布局](https://developer.apple.com/design/human-interface-guidelines/layout) 的阅读顺序与分组原则，检查页面能否回答三个问题。

1. **我在哪里？** 侧栏标明当前仓库与会话，顶栏标明当前对象。进入详情后保留对象名称，避免多个区域重复同一大标题。
2. **发生了什么？** 会话优先展示正文，候选卡先给结论。时间、计数和路径靠近所属对象，长日志与辅助信息放到次级区域。
3. **接下来能做什么？** 让最相关的动作靠近内容。局部命令留在行或卡内，跨整个视图的高频命令进入工具栏。去掉装饰后仍应看得出阅读顺序和主操作。

专业工作台的间距分组与主辅栏划分可补充参考 [Fluent 2 的间距与邻近关系](https://fluent2.microsoft.design/layout) 与 [Primer 的主区和辅助栏划分](https://primer.style/product/components/page-layout/)，不引入它们的主题、控件外观或断点。

## 区域布局规则

**设计目标** 先确定内容实际可用宽度，再选容器。缩窄时先收起低频工具、让操作换行，再把无法并排的辅助栏移入抽屉，给主内容保留阅读宽度。加宽时可恢复并排检查和分栏对照，避免把短表单拉满窗口。

**当前实现** `platform.desktop` 决定默认字阶和间距，页面的 `compact` 决定内容如何重排，`touch` 影响部分控件的尺寸。窄桌面仍有桌面字阶、鼠标和键盘。复盘按 `compact` 换卡片，候选卡按 `r.mobile` 换卡片，两者不能互换判断条件。复盘窄窗口切右侧全屏面板及手机投递面板结构见[弹窗与抽屉布局](./overlays.md#弹窗与抽屉布局)与[浮层正反例](./overlays.md#正反例)。

- **桌面壳层** 默认窗口 1180 x 780，最小 380 x 420，隐藏式标题栏高 36。常规布局从左到右为导航、会话和按需停靠的检查器。侧栏与会话顶栏对齐 `chatLayout.toolbar` (52)，会话顶栏用 `bg-background border-b border-border/60`。默认字号下侧栏初宽为窗口的 22%，约束在 224 到 304，折叠为 56。
- **分栏** 复用 `SplitGroup` 和 `ResizablePanel`。沿用 `WorkbenchApp` 的 `compact()` 与 `canDockInspector()`。扣除实际侧栏、检查器和分栏手柄后，中栏至少保留 `max(threadMin, round(420 * scale))`。不够时使用侧边抽屉。宽屏审查的文件列表初宽 248，可调节，优先保留文件名与增删数。
- **会话** 宽屏外边距用 `gutter()`，常规取 16 到 32。`chatLayout` 提供头像 28、正文缩进 40、发言组距 20 的基准。协调员正文、问题、计划和任务沿同一阅读线排列。用户气泡靠右，用 `userBubbleSurface()`、16 圆角和右下角 5，常规文本气泡最大宽 76%。协调员和任务头像分别配黛青和松绿，保留角色名。
- **手机** 导航和检查器复用 `MobileEdgeDrawer` 与 `MobileStageDepth`，给会话保留整屏宽度。顶栏和底部输入区浮在内容上时，滚动区预留实际遮挡高度及安全区。长列表、长对话和宽表格保留合适的滚动方向和提示。
- **长标题和窄行** 给文本列 `flex-1` 与 `minWidth:0`，需要单行时配 `numberOfLines:1`、`textOverflow:'ellipsis'`。状态、计数和关键按钮用 `shrink-0`。操作组允许 `flex-wrap`，长错误说明和正文允许换行。纵向滚动区给 `AppScroll` 可用高度及 `minHeight:0`，把固定标题和主操作放在滚动区外。

## NSH 布局、响应式状态与性能

- **按容器测量**。用 `class` 组织布局，动态尺寸写入对应的 `style`。窗口级浮层可读 `windowSize()`，分栏内看 `onLayout` 的 `e.bounds.size`。[CoordinatorPanel](../../desktop/CoordinatorPanel.tsx) 结合 `compact()`、面板实宽与 `textScale()` 判断任务行是否采用窄布局，忽略零宽和不超过 0.5 的微小变化。需要同样的高度过滤时可复用 [syncLayoutHeight](../../shared/ui/Primitives.tsx)。避免测量后反复改写同一尺寸。
- **区分原始值与派生值**。本地可写状态用 `signal`，如 `width()` 读取、`width.set(w)` 更新。像 [WorkbenchApp](../../desktop/WorkbenchApp.tsx) 的 `compact()` 一样按需计算，多个位置共用的派生结果可用 `computed`。不要用 `effect` 维护第二份宽窄状态。封装透传属性时像 `AppInput` 一样用 `split` 保留响应性，避免在初始化时把可变属性读成固定值。
- **按内容量选择滚动容器**。短表单沿用 `AppScroll`，它封装 `nsh` 的 `Scroll`，桌面默认显示滚动条。持续增长的消息流参考 `CoordinatorPanel` 的虚拟化 `List`，传 `each`、稳定的 `keyExtractor` 和合理的 `estimatedItemSize`。行会被回收复用，按条目 ID 在行外保存展开等状态，避免一次挂载全部历史记录。

## 工作台专用布局

- **侧栏** 按 [HIG 侧栏](https://developer.apple.com/design/human-interface-guidelines/sidebars) 保持层级浅、分组名简短。桌面 `RepoSidebar` 用 `bg-sidebar`，按仓库和会话两级缩进，当前行用 `bg-accent`。标题可截断，保留状态点和关键计数。收窄时沿用折叠导航或抽屉，避免再加一级任务树。手机侧栏按仓库独立使用实底 `mobileMinimalCardSurface({radius:20})` 浮卡分组，卡片间留 `layoutSpace.cardGap`，活跃视图、搜索结果与空态沿用同规格实底浮卡；顶部与底部悬浮操作岛保留 `mobileGlassIslandSurface()`，顶部活跃页签在常规宽度显示单数字总数胶囊并通过无障碍名称播报明细，窄屏保留带文字标签的独立汇总条，底部 PC 浮岛以动态 `minHeight` 与 `radius.composerPill` 对齐右侧设置按钮。仓库头采用 24pt 无框圆角文件夹微底、`heading` 标题与后置展开箭头，右侧直接放置透明无框 `+` 按钮，标题下方按需展示分支与会话数，折叠且存在活跃或待处理会话时显示柔和徽标，展开区由内部顶部轻分隔线承接会话列表。仓库视图会话行按 40pt 左缩进与仓库名对齐，活跃视图覆盖为 12pt 均衡水平内边距；当前会话仅用 `bg-accent` 无框底色、强调文字与加粗区分。仅 `danger`、`warning`、`primary`、`success` 活跃或待处理项使用柔和语义胶囊并紧邻文字保留状态点，普通草稿与终态保持常规字重纯文字，不加胶囊也不预留圆点位置。
- **工具栏** 按[操作范围和频率分组](https://developer.apple.com/design/human-interface-guidelines/toolbars)。导航入口靠前，标题占可收缩区，高频命令靠后，低频命令归入更多。桌面 `RepositoryWorkbench` 使用实色顶栏和 `Toolbar`。手机的检查器和更多入口可共用 `mobile-header-actions-island`。只影响一行的工具留在该行。
- **任务行与检查器任务** 会话内任务行（`CoordinatorPanel`）优先展示阶段、耗时、追问和行内恢复入口。右侧检查器任务列表（`RepoInspectorTasks`）顶部保留告警条与 1 张「执行总览」主卡（含「已完成 X/Y」、单色 4px `AppProgress`、非零活跃/异常/待回应计数、批量直改转入候选入口，以及内嵌的「候选合成与验证」折叠块，失败或整合冲突时默认展开）；下方将当前任务收口在 1 张分组卡内（手机 20 圆角柔影卡、桌面 10 圆角描边白卡，行间用 `border-border/50` 细线分隔，不逐条独立浮卡），每行按「标题 + 状态与右箭头 / 1-2 行核心脉络 / 轻元信息」三层排版，去掉常驻追问图标与更多菜单，仅在失败/待恢复与休眠项下方保留紧凑 `tonal` 恢复动作及日志或公告板入口；已设为追问目标时仅强调标题并附加「追问中」轻标签，不整行套用 `bg-accent`；已替换任务默认折叠在底部，展开后同归 1 张低饱和分组卡。任务详情顶部为 1 张状态摘要卡（完整标题、状态、工作区/耗时/文件数、tabular 文本上下文用量与底部分隔线下的统一生命周期及追问操作区；桌面停靠子顶栏与手机/非停靠顶栏右侧直接承接「查看改动」入口，摘要卡内不重复放置），下方以 `AppTabs`（`variant="segmented" equal`，桌面 `compact`）切换「概览」与「过程与日志」并按入口记忆当前分段：「概览」将未解决阻塞、执行异常、休眠等待与直改安全卡置于上方，其余只读提示、当前进展或交付说明、改动文件清单与默认折叠的「任务目标与验收边界」合并为 1 张「结果与产物」主卡；「过程与日志」合并为 1 张日志主卡，顶部内嵌「执行阶段与活动」折叠条（含警告或无操作记录时默认展开），下方直接展开操作记录与分段筛选器（存在异常时自动默认聚焦需关注项）。
- **候选卡** 会话区保留一个候选处理入口。先排状态与结论，再排分支、摘要、查看改动和主操作。审查建议、冲突列表、错误详情和次要操作放在卡内展开区（开合与状态隔离见[渐进披露](./components.md#渐进披露)）。检查器的任务记录承载执行与合成记录，避免重复铺设交付卡。
- **输入区** 新需求输入区居中，最大宽 `chatLayout.column` (780)，已有会话靠下。复用 `RepoComposer` 内的 `SkillInput`。`PrismComposerShell` 统一承接焦点、拖拽描边与柔影。桌面用 18 圆角，附件、技能与发送工具在框内，`ComposerSettingsBar` 在框下。手机用 24 圆角，设置栏在框内底行的添加和发送之间，收起时隐藏，宽度不足时发送可另起一行。设置栏按条件显示 `SessionAgentFields` 和 `ExecutionOptionsTrigger`。模型摘要可收缩，避免重复铺设配置胶囊。输入法、快捷键与软键盘避让见[现有表单与输入栏](./forms.md#现有表单与输入栏)。
- **内容标记** 输入区的技能与追问目标共用 `ComposerContextTag`，沿用 `skillBadgeSurface` 和 `lead-ink`。用技能图标或任务树区分类型，单行标签按内容收宽，移除按钮紧跟名称。追问目标排在最前，键盘弹出时仍可见，正文独占下一行。回复指定任务的问题时不提供单独移除目标的入口。引用用 `hit` 底、`link` 色和等宽路径。附件、选项与任务标签保持紧凑。单色细边和轻投影足以区分输入区，欢迎页保留暖纸留白，不增加极光、霓虹描边或常驻扫光。
