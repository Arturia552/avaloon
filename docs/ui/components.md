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
| 提交、确认、卡片命令 | `Action` | 必填 `label`，用 `variant` 和 `onPress`。图文并排用 `leadingIcon` 或 `trailingIcon`，`icon` 会只显示图标；`label` 默认 1 档单行截断，仅显式 `multiline: true` 时允许换行 |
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
| `InlineAction` | 与正文同基线的短引用或展开入口，如[会话面板](../../desktop/CoordinatorPanel.tsx)的非候选错误详情 | 避免承载唯一的提交、删除入口。手机窄行放不下或与其他链接过近时，移至独立操作行 |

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
- `Action` 文字按钮以表中高度为下限，按[文本控行三档边界](./writing.md#文本控行三档边界)默认执行 1 档强制单行截断：[Button.tsx](../../shared/ui/Button.tsx) 在 `labelStyle` 默认应用 `numberOfLines: 1, textOverflow: 'ellipsis'`，仅当业务确实无法精简文案且容器允许增高时显式传 `multiline: true` 放开。按钮文案优先 2-7 字动词+对象短句，经完整 `accessibilityLabel` 供读屏播报（仅图标按钮与自定义路径芯片同步附桌面 `tooltip`）。`fontScale > 1` 或空间不足时先收紧垂直内边距、重排操作组并以单行省略保住卡片结构稳定，避免裁切焦点轮廓（`focusRingClass`）。
- 保留共享焦点样式。自定义按钮沿用 `focusRingClass` (2px 轮廓、偏移 1px)，行内 `InlineAction` 自带较细轮廓。

按钮忙态的占位稳定性见[加载状态与视觉稳定性](./feedback.md#加载状态与视觉稳定性)，手机投递面板按钮位置与层级正反例见[浮层正反例](./overlays.md#正反例)，分段与单选控件的阈值选型正反例见[表单正反例](./forms.md#正反例)。

## 渐进披露

按 [Apple 披露控件](https://developer.apple.com/design/human-interface-guidelines/disclosure-controls) 让展开入口紧邻所控内容，标签交代展开后能看到什么。开发者工具中的长记录可补充参考 [Primer Progressive disclosure](https://primer.style/product/ui-patterns/progressive-disclosure/)。

摘要按[界面文案与信息精简](./writing.md)组织。详情收起时，摘要仍随状态变化更新，让用户看清下一步操作。关键风险、阻塞原因和恢复入口始终可见。展开后只补充明细，保持原卡片可定位。

`Collapsible` 由页面控制 `open`，没有 `onOpenChange`。例如 [RemotePanel](../../desktop/RemotePanel.tsx) 的 `showAdvanced()` 同时考虑手动展开和待处理连接。启用 `reveal` 后，框架保留内容直到收起动画结束，减少动态效果时直接切换。避免再用相同条件提前移除 `content`。

[CandidateCard](../../desktop/components/CandidateCard.tsx) 把用户的展开意愿和当前可读内容分开判断。[repoStore.ts](../../desktop/store/repoStore.ts) 的 `EMPTY_CANDIDATE_CARD_UI` 默认收起，`cardKey` 组合会话 ID 和候选标识（缺省依次回退运行标识、审查版本或空串），外层通过 `<Each of={[cardKey()]}>` + `<Collapsible open={expanded()} reveal={!reduceMotion()} revealSpring={spring.fluid}>` 隔离动画且不提前卸载 `content`，避免新候选继承旧详情或截断收起动画。

- **仅可读内容进入折叠抽屉**：`hasReadable()` 仅涵盖冲突文件（`ConflictFiles`）、限高 `136` 的 `AppScroll` 错误日志、自动解冲突文件、`CandidateReview` 审查建议/记录与 `CandidateVisualEvidence` 视觉证据，不把操作按钮或内联补测塞进抽屉。`disclosureLabel()` 按优先级显示 `收起`、`冲突文件 (N)`、`查看记录`、`审查建议 (N)`、`视觉证据 (N)`、`自动解冲突 (N)`、`查看日志`、`审查记录` 或 `查看详情`。
- **处理中（`building` / `delivering`）**：不渲染折叠抽屉与底部维护条，展示全宽 4px 不定 `AppProgress` 与单排底部行（左单行阶段 + 唯一读秒计时器，无 `aria-live`；`building` 右侧提供 `停止整合`，`delivering` 明确提示不可中断且无停止按钮）。
- **内联补测收口（`isAwaitingMergeCommand`）**：[CoordinatorPanel.tsx](../../desktop/CoordinatorPanel.tsx) 通过 `choiceQuestion` 过滤 `question.mergeCandidate` 后收口到 `CandidateCard` 内联渲染。工作区存在本地未提交改动时顶部紧凑警告条直接提供 `提交本地改动`（存在 `U` 冲突时为 `去处理冲突`）与 `刷新工作区` 并禁用两项合并，同时自动隐藏底部重复 `刷新工作区`；开启 `skipFullVerification` 时仅展示免验证合并按钮（不再在卡内重复渲染跳检胶囊），否则展示显式可见标签 `候选验证命令` + 等宽 `AppInput` + 按候选 SHA 隔离的 `SkipVerificationAndMerge`（`跳过验证并合并` / Android `免验证并合并`）与 `验证通过后合并`。
- **会话错误单源收口**：[CoordinatorPanel.tsx](../../desktop/CoordinatorPanel.tsx) 在 `candidateOwnsSessionError(req, work)` 为真时不再渲染重复的 `kind: 'error'` 行，由 `CandidateCard` 以单块紧凑危险条（`bg-destructive/10` + `tintDangerBorder`）统一承载。
- **终态只读回看（`merged` / `applied`）**：切低饱和无阴影表面与绿色 `Glyph name="check"`，保留 7 位短 SHA 与 `查看改动`，单行摘要与 `查看记录` 收在同一行。抽屉进入只读模式：`CandidateReview` 隐藏复选框、`重审` 与 `提交所选问题`，`CandidateVisualEvidence` 隐藏 `带图返修`，仅保留 Diff 跳转、灯箱大图与跳原帖。不要为非阻塞审查建议自动弹窗或要求用户先处理才能继续。

### 候选卡片 18 态状态矩阵

状态判定与操作前置条件统一收敛在 [repoSelectors.ts](../../desktop/store/repoSelectors.ts)（经 [repoStore.ts](../../desktop/store/repoStore.ts) 转出），主决策与阻塞恢复由 [CoordinatorAction.tsx](../../desktop/components/CoordinatorAction.tsx) 的 `CandidateActions` 与 `SkipVerificationAndMerge` 承载，双端零死白布局见 [layout.md](./layout.md#工作台专用布局)，展开过渡与验收见 [micro-interactions.md](./micro-interactions.md#微交互场景验收清单) 与 [accessibility.md](./accessibility.md#候选卡片双端视觉与无障碍验收清单)。

| # | 业务状态与判定条件 | 顶栏色点与单行标题 | 中区说明与主决策 | 折叠抽屉与底部工具条 (`visibleTools`) |
| --- | --- | --- | --- | --- |
| 1 | 纯净就绪 (`artifact_ready`，无阻塞/分叉/可读内容/错误) | `success` 静态点 + `候选已就绪` | 宽屏桌面 `合并到分支` 并入顶栏右侧（全卡 2 行）；移动 `fullWidth` 铺满 | 无抽屉；工具 `simplify` / `review` / `refresh`（桌面右附跨机） |
| 2 | 就绪 + 分支已更新 (`artifact_ready`，`diverged` 为真；含 `skipFullVerification`) | `success` + `候选已就绪` | 左 2 行 `warning` 提示 `目标分支已更新，合并时自动整合。`，右 `合并到分支`（免全量开启时为 `跳过全量测试并合并`） | 有可读内容可展开；工具 `rebase` / `simplify` / `review` / `refresh`（桌面右附跨机） |
| 3 | 就绪 + 审查/视觉证据/自动解冲突 (`artifact_ready`，`hasReadable()`) | `success` + `候选已就绪`（移动同行保留 7 位短 SHA） | 桌面左列展开开关 + 单行 `collapsedSummary`，右列 `合并到分支`（展开且勾选建议时经 `shouldDemoteCandidateDelivery` 降级 `secondary`）；移动左展开 + 右主按钮双栏铺满 | 抽屉平铺 `ConflictFiles (resolved)`、`ReviewDetails`、`CandidateVisualEvidence`；工具 `simplify` / `refresh`（可重建加 `rebase`，已有可见审查隐藏 `review`） |
| 4 | AI 审查运行中 / 提交中 / 提交失败 (`blocker` 为 `review_running` / `review_submitting` 或 `reviewSubmissionFailed`) | 保持静态 `success` 松绿 `候选已就绪` | 蓝色条单 `Spinner` + `AI 审查中 · N s`（无 `aria-live`）+ `停止审查`，或 `正在处理 N 个审查问题`，或红色条 `审查问题提交失败` + `重新提交`；并列降级禁用 `合并到分支` | 有可读内容可展开；工具仅 `refresh`（桌面右附跨机） |
| 5 | 处理中：构建与整合 (`execution === 'building'`) | `primary` 脉冲点（跳过检查切 `warning` 静态）+ 实时阶段标题 | 全宽 4px 不定 `AppProgress` + 单排底部行（左单行阶段 + 唯一读秒，右 `停止整合`） | 无抽屉；无维护工具条 |
| 6 | 处理中：正在合并到分支 (`execution === 'delivering'`) | `primary` 脉冲点 + `正在合并到分支` | 全宽 4px 不定 `AppProgress` + 单行 `正在写入 <branch>，合并期间不可中断` + 唯一读秒，无停止按钮 | 无抽屉；无维护工具条 |
| 7 | 待确认合并验证 (`isAwaitingMergeCommand`) | `warning` + `待确认合并验证` | 脏工作区顶部警告条提供 `提交本地改动`（或 `去处理冲突`）+ `刷新工作区` 并禁合并；显式标签 `候选验证命令` + `AppInput` + `跳过验证并合并`（Android `免验证并合并`）+ `验证通过后合并`（`skipFullVerification` 仅显免验证合并） | 有可读内容可展开；干净工作区工具仅 `refresh`，脏工作区自动去重为空 |
| 8 | 阻塞：工作区有未提交改动 (`blocker === 'workspace_dirty'`) | `warning` + `有 N 项未提交改动` | 2 行 `warning` 提示 `请先提交本地改动，或处理后刷新工作区。` + 并列上提 `刷新工作区` 与 `提交本地改动` | 有可读内容可展开；工具 `simplify` / `review`（可重建加 `rebase`，自动去重 `refresh`） |
| 9 | 阻塞：目标分支不匹配 (`blocker === 'branch_mismatch'`) | `warning` + `目标分支不匹配` | 2 行 `warning` 提示分支差异 + 并列上提 `刷新工作区` 与 `去切换分支` (`onOpenGitSection('branches')`) | 有可读内容可展开；工具 `simplify` / `review`（自动去重 `refresh`） |
| 10 | 阻塞：工作区存在冲突 U (`blocker === 'workspace_conflict'`) | `danger` + `工作区存在冲突` | 2 行 `danger` 提示 `请先解决 N 个未合并冲突文件，再刷新工作区。` + 并列上提 `刷新工作区` 与 `去处理冲突` (`onOpenGitSection('changes')`) | 有可读内容可展开；工具 `simplify` / `review`（可重建加 `rebase`，自动去重 `refresh`） |
| 11 | 候选整合冲突 (`hasCandidateConflict`) | `danger` + `候选整合冲突` | 紧凑危险块（2 行标题 + 单行提示），宽屏右列同行放 `冲突文件 (N)` / `查看日志` + `重试解决冲突` (`resolve`)；移动下方双按钮铺满 | 抽屉含 `ConflictFiles` 与限高 `136` 日志；无维护工具条 |
| 12 | 候选验证失败 - 有候选 (`failed` + 有 `candidate`) | `danger` + `候选验证失败` | 紧凑危险块，宽屏右列同行放 `查看日志` + `重试验证` (`verify`)；移动下方双按钮铺满 | 抽屉含错误日志与可读记录；可重建时工具仅 `rebase`（不重复 `verify`） |
| 13 | 候选合成失败 - 无候选 (`hasCandidateSynthesisFailure`) | `danger` + `候选合成失败`（隐藏 `查看改动`） | 紧凑危险块，宽屏右列同行放 `查看日志` + `重新合成候选` (`resolve`)；移动下方双按钮铺满 | 抽屉含错误日志；无维护工具条 |
| 14 | 交付已中断 (`delivery_interrupted`) | `danger` + `交付已中断` | 紧凑危险块（默认 `合并未能确认完成，需核对主分支状态`），宽屏右列同行放 `查看日志` + `核对并恢复` (`resume`)；移动下方双按钮铺满 | 抽屉含错误日志与可读记录；可验证时工具含 `verify` |
| 15 | 已暂停 / 已停止 + 候选待继续 (`canResumeCandidate`) | `warning` / `muted` + `候选处理已暂停` / `候选生成已暂停` / `候选处理已停止` / `候选生成已停止` | 宽屏无说明/错误/抽屉时 `继续处理候选` / `继续生成候选` 并入顶栏右侧；移动满足 `mobilePromotedVerify` 时双按钮铺满（左 `重试验证` + 右 `继续处理候选`） | 有可读内容可展开；有候选且未触发 `mobilePromotedVerify` 时工具含 `verify` |
| 16 | 状态分叉锁定保留 (`planning` / `ready` + 有 `candidate`) | `muted` + `候选已保留` | 2 行 `muted` 说明（`会话更新中，当前候选暂锁定。` / `待确认新执行计划，当前候选暂锁定。`），禁用写操作 | 抽屉仅只读回看（`allowRework={false}`）；无维护工具条 |
| 17 | 会话迁移中 / 已迁移只读 (`isRequirementHandedOff`) | `muted` + `会话迁移中` / `会话已迁移` | 2 行 `muted` 说明（`正在迁移至 <设备>` / `已迁至 <设备>，当前设备仅只读。`），保留 `查看改动`，禁用写操作 | 有可读记录可只读展开；无维护工具条 |
| 18 | 已合并 / 已应用终态只读回看 (`merged` / `applied`) | 低饱和无阴影 + 绿色 `Glyph name="check"` + `已合并到分支` / `已应用到工作区` + 7 位短 SHA | 双端将单行摘要与 `查看记录` 收在同一行，保留 `查看改动`，无主操作 | 抽屉全量只读，隐藏复选框、`重审`、`提交所选问题` 与 `带图返修`；无维护工具条 |

边界补充：桌面端在非终态、非迁移、非锁定、非处理中且无整合冲突/合成失败且 `r.canHandoff() && !r.sessionHandedOff()` 时，底栏右侧按条件附加 `迁移会话` 与 `投递补丁`（`投递补丁` 需已有候选）；`artifact_ready` 遇 `blocker === 'no_branch'` 时顶栏示 `warning` `候选暂不可合并` 并提示 `未关联目标分支，无法合并`（无主合并按钮）；就绪态附带可关闭交付错误（`activeDeliveryErr` / `settledReqError`）时顶栏切 `warning` `候选已保留` 并由紧凑危险块承载；`deleting` 态由 `shouldShowCandidate` 隐藏卡片。
