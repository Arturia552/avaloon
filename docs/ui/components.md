# 组件与控件选型 (Components)

本文收纳 Avaloon 的组件复用边界、共享组件选型表、按钮层级与尺寸及渐进披露规则。NSH 四层选型顺序 (P0-P3) 见 [AGENTS.md](../../AGENTS.md#nsh-组件选型)，NSH 事件与受控状态见 [INTERACTION.md](../../INTERACTION.md#nsh-事件与受控状态)。组件用途、组成与变体写法可补充参考 [Carbon 按钮指南](https://www.carbondesignsystem.com/building-blocks/core/components/button/guidelines)，不引入其外观或断点。

其他专项规则见：

- 字段、输入、开关与分段控件细节：[forms.md](./forms.md#字段与分段控件)
- 浮层入口、弹窗与抽屉布局：[overlays.md](./overlays.md#弹窗与抽屉布局)
- 加载占位、按钮忙态与视觉稳定性：[feedback.md](./feedback.md#加载状态与视觉稳定性)
- 跨组件焦点与无障碍验收：[accessibility.md](./accessibility.md)
- 动效视觉表现与微交互状态转换：[motion.md](./motion.md) 与 [micro-interactions.md](./micro-interactions.md#组件微交互状态转换矩阵)

## 组件复用边界

按 [AGENTS.md 的选型顺序](../../AGENTS.md#nsh-组件选型) 查找满足需求的最高优先级组件。[shared/ui/index.ts](../../shared/ui/index.ts) 同时公开项目封装和框架控件。[Primitives.tsx](../../shared/ui/Primitives.tsx) 从 `nsh/base` 引入控件，其中 `Select`、`ResizablePanel`、`Collapsible` 等直接转出，`ResizablePanelGroup` 只在内部使用。判断默认值时看实际调用的那一层。

| 需求与来源 | 推荐 | 避免 |
| --- | --- | --- |
| 单选字段，P0 `AppSelect` 封装 `Select` | [RemotePanel](../../desktop/RemotePanel.tsx) 用 `compact` 选择本机仓库。只改入口内容可传 `trigger`，需要过滤可用 `searchable`。默认由框架在桌面锚定弹出，在手机显示底部面板 | 因入口样式不同就改用裸 `Select`，或再做一套搜索、键盘选项导航和手机弹层 |
| 边缘面板，P0 [AppSheet](../../shared/ui/Dialog.tsx) 封装 `Sheet` | [MobileShell](../../mobile/MobileShell.tsx) 的应用设置显式传 `side="bottom"` 和 `detents`。`AppSheet` 默认从左侧打开，底部分支默认允许下滑关闭 | 套用框架 `Sheet` 的默认值 (`side="bottom"`、`closeOnSwipe={false}`)，或在侧栏依赖仅底部分支转发的 `footer` |
| 可调分栏，P0 `SplitGroup` 封装 `ResizablePanelGroup`，直接子项用 P1 `ResizablePanel` | [WorkbenchApp](../../desktop/WorkbenchApp.tsx) 让侧栏按 `size`、`minSize`、`maxSize` 调整，主栏伸缩。面板 `onResize` 回写 `e.size`，组的必填 `onReset` 恢复默认宽度 | 在组和面板之间插入 `View`，把 `fixed` 当作禁止拖动，或另画手柄处理拖动和双击 |
| 原位展开，P1 `Collapsible` | `RemotePanel` 的高级网络设置将标题按钮的 `expanded` 和展开区的 `open` 绑定到同一值，详情放入 `content`。需要展开过渡时用 `reveal` 和 `revealSpring` | 假设控件自带触发器，或手动测量详情高度、逐帧裁切 |

**复用已有组合**。手机边缘抽屉需要跟随手势并联动主内容，所以 [MobileEdgeDrawer](../../shared/ui/Dialog.tsx) 在项目内组合了 `Overlay`、`PanResponder` 和 `Animated`。页面直接复用这个共享组件。普通底部设置面板仍用 `AppSheet`，不要复制抽屉的自定义手势。

## 组件选型表

从 [shared/ui/index.ts](../../shared/ui/index.ts) 的公开出口引入。`View`、`Text` 等布局元素来自 `nsh`。共享层也转出了 `Input`、`Select`、`Switch` 等基础控件，常规表单优先用带应用样式的 `App*` 封装。只有同类封装无法表达复合行或特殊输入时才沿用页面的自定义实现。

自定义行的内容仍按选型顺序组合。例如 `RemotePanel` 的高级设置入口需要同排展示标题、说明和箭头，直接用 `nsh/base` 的 `Button` 承接整行操作。`shared/ui` 没有转出这个控件，普通命令仍用 `Action`。

| 需求 | 选用 | 用法与边界 |
| --- | --- | --- |
| 提交、确认、卡片命令 | `Action` | 必填 `label`，用 `variant` 和 `onPress`。图文并排用 `leadingIcon` 或 `trailingIcon`，`icon` 会只显示图标 |
| 工具栏、关闭、复制 | `IconButton` | `icon` 配描述动作的 `label`，按需加 `hint`、`dot` 或 `badge`。消息行的紧凑工具可用 `CompactIconButton` |
| 正文中的应用内引用、展开 | `InlineAction` | `id` 稳定且唯一，`label` 显示文字。链接色用 `tone="link"`，低强调用 `tone="quiet"`。保留行内基线。外部链接用 `Link` |
| 非交互图标、提供方标识 | `Glyph`、`ProviderGlyph` | `Glyph name` 取 `SymbolName`，默认尺寸 18。提供方用 `provider`。沿用语义 `tone`，避免字符图标和另一套图标库 |
| 单行、多行、数字 | `AppInput`、`AppNumberInput` | `AppInput` 默认带边、`layoutSpace.rowPad` 和占位文字色。多行用 `multiline`。`variant="plain"` 留给已有外框或自带样式的输入区。数字步进用 `AppNumberInput`。表单细节见[字段与分段控件](./forms.md#字段与分段控件) |
| 选一个值 | `AppSelect` 或 `RadioGroup` + `RadioOption` | 下拉传 `items` (每项含 `value` 和 `title`)、`value`、`onChange`。少量需要并排比较的选项可平铺单选 |
| 布尔设置、多项勾选 | `AppSwitch`、`AppCheckbox` | 开关用于独立设置，复选用于选中条目。传 `checked` 和 `onChange`，读 `e.checked`。文字用 `label` 或自定义子内容，后者补 `accessibilityLabel` |
| 同层视图切换 | `AppTabs` + `AppTab` | 默认 `underline`。设置、复盘和检查器显式用 `variant="segmented"`，子项传 `label`、`selected`、`onPress`。`compact` 收紧，`equal` 等分，`glass` 仅作用于分段模式 |
| 入口命令列表、行上下文操作 | `AppMenu`、`AppContextMenu` | 用 `trigger` 锚定入口，`AppMenuItem` 传 `label`、`onSelect`，分组用 `AppMenuSeparator` |
| 锚定配置、补充说明 | `AppPopover`、`StatusHint` | 含表单或多种控件的浮层用前者，简短状态解释用后者。已有定位锚点的自定义内容可用 `AppOverlay` |
| 独立表单、简短确认 | `AppDialog`、`confirmAlert` | 表单按[弹窗与抽屉布局](./overlays.md#弹窗与抽屉布局)分区。确认走已有宿主 `ConfirmDialogHost` 或平台对话框，沿用取消、危险和默认按钮层级 |
| 边缘面板、底部操作 | `AppSheet`、`AppSheetHeader` | 明确 `side`、`surface`、`open`、`onOpenChange` 和 `accessibilityLabel`。底部面板标题用 `AppSheetHeader` |
| 行状态、加载、进度 | `StatusDot`、`Spinner`、`AppProgress`、`TopProgressBar`、`SkeletonBlock`、`createDelayedReveal` | 点配状态文字，局部加载用旋转指示，确定/不定任务进度用条形，原位刷新用顶部窄条。结构化首次加载用 `createDelayedReveal` (默认 150ms) 搭配对齐的 `SkeletonBlock` 占位；按钮忙碌优先用自身 `busy` 和 `busyLabel`。视觉稳定性见[加载状态与视觉稳定性](./feedback.md#加载状态与视觉稳定性) |
| 空状态与筛选无结果 | `EmptyState` | 渲染短句 `title` (`headingClass`)、一至两行 `description` (`captionClass`)、可选 `icon` 与就近操作按钮 (`actionLabel`、`onAction`、`actionVariant`，移动端自动触控尺寸)。紧凑或左对齐场景传 `compact`、`align="start"`。文案见[界面文案与信息精简](./writing.md) |

## 按钮层级与尺寸

**设计目标** 按 [HIG 按钮](https://developer.apple.com/design/human-interface-guidelines/buttons) 让外观表达动作的重要性。页面主操作、卡内命令和行内工具按各自层级选择尺寸，同组同级按钮保持一致，通过填充和字重区分主次。需要说明对象或后果时显示动词与对象，例如 `合并到分支`。避免用更大的按钮或含义不明的图标推动用户选择。

| 选择 | 合适的位置 | 不适用的场景 |
| --- | --- | --- |
| `Action` | 提交、重试等可独立理解的命令。手机跨机面板用全宽主提交，卡内动作保持次级 | 不给每个状态标签加按钮底，也不把危险操作做成默认实心主操作 |
| `IconButton` | 顶栏或行尾的熟悉操作，如[复盘](../../desktop/components/RetrospectiveDialog.tsx)的复制、关闭。保留可访问名称和完整命中区 | 当用户只能靠悬停提示才能区分两个动作时，改用可见文字。手机尤其不能依赖悬停 |
| `InlineAction` | 与正文同基线的短引用或展开入口，如[候选卡](../../desktop/components/CandidateCard.tsx)的错误详情 | 避免承载唯一的提交、删除入口。手机窄行放不下或与其他链接过近时，移至独立操作行 |

同一决策区最多一个实心 `variant="primary"`。次强调或列表内重复操作用 `tonal`。标准次操作用默认 `secondary`，卡内可加 `shape="card"` 取得低对比底和细边。取消、关闭或工具用 `ghost`。纯文字用 `text`，链接色文字用 `subtle`，行尾紧凑操作用 `chip`。危险操作按相同位置选 `danger`、`danger-text` 或 `danger-chip`，保留红褐文字和图标。`Action` 统一使用 `variant` 与 `onPress`，已移除历史布尔别名与 `run`。

同组同级按钮显式传相同的 `size`、`touch` 和 `compact`。`Action` 默认 `md`，`IconButton` 默认 `lg`。下表依次为单行外框高度、字号、行高和水平内边距。所有视觉变体 (含 `ghost`、`text`、`chip` 和危险操作) 共用同一档尺寸。图文按钮的前后图标同大，纯图标按钮用等高方框，`iconSize` 属性只调整图形。

| `size` | `controlMetrics` | `touch` 对应 `mobileControlMetrics` | 常见位置 |
| --- | --- | --- | --- |
| `sm` | 26 / 11 / 16 / 8 | 28 / 12 / 16 / 10 | 局部工具、辅助操作 |
| `md` | 32 / 12 / 16 / 12 | 36 / 13 / 18 / 12 | 常规操作、卡内动作 |
| `lg` | 38 / 13 / 18 / 14 | iOS 44 或 Android 48 / 15 / 22 / 16 | 页面主操作、手机底部提交 |

- 桌面弹窗 `md` 用 `dialogStyles.control` (36 / 13 / 18 / 12)。`shape="composer"` 只决定圆角。输入栏的发送、排队、打断和停止在手机用 `lg`，清空选项、移除附件用 `sm`。桌面 `compact` 保留 26 高度和 4 间距。
- `PillButton` 按 `md` 排版。`CompactIconButton` 默认用 `sm`，消息时间和复制跟随正文密度，宽工具栏可显式用 `md`。`InlineAction` 保留正文基线。紧凑空状态的清空、刷新用 `sm`，整页空状态用 `md`。
- `shape="card"` 只用于卡内决策按钮。标题旁的重审、日志等辅助工具沿用文字或幽灵按钮，卡片容器不替子按钮统一加边框和背景。
- `selected` 表示当前选择，文字用字重，图标可加强描边，导航和分段控件保留各自的选中指示。`expanded` 表示关联内容可见，以文案、箭头或展开内容提示。普通展开按钮松手后恢复原底色，菜单入口可在菜单打开时保留局部反馈。焦点环独立于这些状态。
- 手机显式传 `touch`。底部主提交通常用 `lg`，卡内常规操作用 `md`，筛选胶囊、行内标签和辅助工具优先用 `sm` 或已有紧凑变体。静态标签不设点击范围。
- 候选卡片中，合并、提交和重试属于卡内命令。标题旁的查看改动、查看日志、定位文件和查看原帖属于行内工具。检查卡片时同时核对标题行、展开内容、错误提示和操作区，避免单个辅助按钮撑高整张卡片。
- `mobileTouchSize()`（iOS 44 / Android 48）只作为大号控件的尺寸参考。不要将其作为所有可点击元素的最小宽高，也不要通过外边距、空占位或行距补齐尺寸。
- **底色跟随内容和控件内边距。** 常态、按下、选中和展开时保持相同的外框。行内命令只在自身范围内反馈，整行执行同一动作时才允许整行反馈。额外点击范围不参与绘制。去掉底色时一并检查残留的最小高度和空白。
- **密集列表按内容排版。** 折叠标题、操作记录和辅助工具沿用所在行的字阶与内边距。展开时只增加详情所需空间。任务详情里的筛选分段、记录行和“展开输出”各自按内容定高，不能套用页面主按钮的高度。
- 先核对共享组件自带的点击范围。紧凑控件默认沿用自身范围，真机验证确实难以点中且周围有空白时，才按需使用 `hitSlop`。扩展范围不得覆盖相邻操作或超出父容器。空间不足时优先重排或收起低频命令。
- 文字按钮以表中高度为下限。字号放大时先收紧垂直内边距，长文案允许换行增长。固定工具栏空间不足时先重排操作组，避免裁切文字或焦点轮廓。
- 保留共享焦点样式。自定义按钮沿用 `focusRingClass` (2px 轮廓、偏移 1px)，行内 `InlineAction` 自带较细轮廓。

按钮忙态的占位稳定性见[加载状态与视觉稳定性](./feedback.md#加载状态与视觉稳定性)，手机投递面板按钮位置与层级正反例见[浮层正反例](./overlays.md#正反例)，分段与单选控件的阈值选型正反例见[表单正反例](./forms.md#正反例)。

## 渐进披露

按 [Apple 披露控件](https://developer.apple.com/design/human-interface-guidelines/disclosure-controls) 让展开入口紧邻所控内容，标签交代展开后能看到什么。开发者工具中的长记录可补充参考 [Primer Progressive disclosure](https://primer.style/product/ui-patterns/progressive-disclosure/)。

摘要按[界面文案与信息精简](./writing.md)组织。详情收起时，摘要仍随状态变化更新，让用户看清下一步操作。关键风险、阻塞原因和恢复入口始终可见。展开后只补充明细，保持原卡片可定位。

`Collapsible` 由页面控制 `open`，没有 `onOpenChange`。例如 [RemotePanel](../../desktop/RemotePanel.tsx) 的 `showAdvanced()` 同时考虑手动展开和待处理连接。启用 `reveal` 后，框架保留内容直到收起动画结束，减少动态效果时直接切换。避免再用相同条件提前移除 `content`。

[CandidateCard](../../desktop/components/CandidateCard.tsx) 把用户的展开意愿和当前能否展开分开判断。[repoStore.ts](../../desktop/store/repoStore.ts) 的 `EMPTY_CANDIDATE_CARD_UI` 默认收起，`cardKey` 组合会话 ID 和候选标识，缺少候选时依次回退到运行标识、审查版本或空串。不要用全局布尔值让新候选继承旧详情。

- **构建或交付中**。保留进度和可用的停止操作。`canExpandProcessing` 只在有可见审查记录时允许展开 "审查"。
- **其他未交付状态**。`canExpandSettled` 判断是否有错误、审查、处理说明或次要动作等内容，有内容才提供 "详情"。`collapsedNotice` 优先展示交付错误等摘要，冲突时直接显示 "重试解决冲突"。展开后可查看审查清单、工作区操作和错误原文。折叠时仍可按处理建议直接 "提交改动"。交付错误的二次展开还要匹配当前错误对象。
- **已交付**。改为结果摘要，有候选时保留 "查看改动"。即使先前展开，也不再渲染处理表单。不要为非阻塞审查建议自动弹窗或要求用户先处理才能继续。展开/收起的过渡、搜索降级和状态记忆见[组件微交互状态转换矩阵](./micro-interactions.md#组件微交互状态转换矩阵)的展开收起。
