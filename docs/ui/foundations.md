# 视觉基础 (Foundations)

本文收纳 Avaloon 桌面端与移动端共用的颜色、状态色、字阶、4px 间距令牌与语义间距预设、海拔层级、Liquid Glass 材质边界与圆角形状。设计依据与适用范围见 [DESIGN.md](../../DESIGN.md)（页首 YAML 保留浅色基准和典型尺寸），区域布局与工作台结构见 [layout.md](./layout.md)，对比度与减少透明度验收见 [accessibility.md](./accessibility.md#视觉无障碍与验收)。

## Colors

桌面和手机共用 [shared/theme.json](../../shared/theme.json) 的 `cssVars.light` 和 `cssVars.dark`。[DESIGN.md](../../DESIGN.md) 页首 YAML 保留浅色基准和典型尺寸。写 `class` 时用主题键，写 `style` 或绘制图形时从 `color` 的响应式属性取值，避免把浅色值写死在页面或在模块加载时缓存。

**设计目标** 按[语义色彩](https://developer.apple.com/design/human-interface-guidelines/color)和[深色外观](https://developer.apple.com/design/human-interface-guidelines/dark-mode)选前景与底色。两种外观保持相同的信息主次。浅色靠画布、卡片和细边分层，深色让浮层比卡片更亮，避免直接反转色值或只靠黑影分层。新增颜色先检查下表能否表达，确需新增语义时同步定义两套外观。

| 用途 | 主题工具类 | 对应的样式值 |
| --- | --- | --- |
| 画布、侧栏、卡片、弹出层 | `bg-background`、`bg-sidebar`、`bg-card`、`bg-popover` | `color.canvas`、`color.rail`、`color.paper`、`color.popover` |
| 正文、次要文字、分隔线 | `text-foreground`、`text-muted-foreground`、`border-border` | `color.ink`、`color.muted`、`color.line` |
| 次级底面、悬停底、导航选中底 | `bg-secondary`、`bg-muted`、`bg-accent` | `color.source`、`color.tint`、`color.selected` |
| 强调色、强调底上的文字 | `bg-primary`、`text-primary-foreground` | `color.accent`、`color.primaryInk` |
| 实心主操作、轻主操作 | `bg-action` + `text-action-foreground`、`bg-action-soft` + `text-action-soft-foreground` | `color.action` + `color.actionInk`、`color.actionSoft` + `color.actionSoftInk` |
| 普通输入边、焦点边、链接、命中底 | `border-input`、`focus:border-ring`、`text-link`、`bg-hit` | `color.inputLine`、`color.focus`、`color.link`、`color.hit` |
| 成功、警告、危险文字 | `text-success`、`text-warning`、`text-destructive` | `color.success`、`color.waiting`、`color.error` |

**容易混淆的映射**

- `color.accent` 取 `primary`，`color.selected` 才取 `accent`。深色主题的 `primary` 为浅黛青，实心按钮的 `action` 保持较深底色配白字。交给 `Action` 处理整组前景、悬停和按下色。
- 中性面上的状态文字用 `toneTextClass(tone)` 或 `statusToneColor(tone)`，色点用 `StatusDot` 或 `dotToneColor(tone)`。`toneColor('primary')` 取强调底的前景色，在浅色卡片上会得到白色。直接用 `Glyph` 时也要留意这一点。
- `dialog-field` 是主题键。共享字段在桌面弹窗中自动使用 `border-dialog-field`，无需引入内部的 `dialogFieldClass`。

### 状态色

状态点旁给出可读的阶段或结果。图标角标只提示有变化，具体含义放在入口名称或相邻文字里。按信息本身着色，避免整张卡、标题、按钮和徽章同时着色。

| `SemanticTone` | 适用信息 |
| --- | --- |
| `default` / `muted` | 常规内容 / 时间、分支、普通就绪和归档等次要信息 |
| `lead` / `primary` | 协调员、草稿讨论 / 后台运行、构建、交付和排队 |
| `warning` | 等待人工决定、暂停、跳过验证等风险提示 |
| `success` | 完成、候选就绪、明确的成功结果 |
| `danger` | 失败、冲突、交付中断或破坏性操作 |

侧栏按 `reqStatusTone` 显示会话状态。候选卡把主结论与局部提示分开。普通就绪保持松绿；AI 审查进行中顶栏仍维持静态松绿，仅中区进度条用黛青，建议数用次要文字；若已保留候选但存在交付出错、本地改动或分支不匹配，卡片的 `headerTone` 用琥珀提示处理，工作区冲突 `U`、整合冲突、验证/合成失败或交付中断用红褐，已交付终态改低饱和静默面配绿色 `Glyph name="check"`。不要只按一个状态枚举给整个页面套色。

## Typography

**设计目标** 按 [HIG 排版](https://developer.apple.com/design/human-interface-guidelines/typography) 先区分阅读任务。长文用 `body`，标题比正文更醒目，字段名和元信息逐级减弱。同组优先用字重区分主次，少用大号粗体。关键结论、风险说明和恢复操作不能只用 `micro` 或低对比度文字。字号放大或窄屏下按[文本控行三档边界](./writing.md#文本控行三档边界)与容器重排协同处理：短标题、按钮标签与紧凑摘要按 1 档单行截断并由 `accessibilityLabel` / 桌面 `tooltip` 保留完整信息，卡片副说明与错误摘要标题按 2 档限 2 行截断，正文与展开详情按 3 档自由换行，避免压缩正文或让短控件无上限折行撑塌卡片。

中文界面沿用平台无衬线字体。从 [shared/ui/tokens.ts](../../shared/ui/tokens.ts) 的 `typeScale`（对象样式）与 `typeClass`（Tailwind 工具类，不含颜色类以便组合 `text-foreground` / `text-muted-foreground`）读取 7 档字阶，并按 `platform.desktop` 自动区分桌面与移动端尺寸。以下数值均为 NSH 逻辑单位。

| 档位 | 桌面（字号 / 行高 / 字重） | 手机（字号 / 行高 / 字重） | `typeClass`（桌面 / 手机） | 派生预设与适用场景 |
| --- | --- | --- | --- | --- |
| `display` | 20 / 28，600 | 22 / 30，600 | `text-[20px] leading-[28px] font-semibold` / `text-[22px] leading-[30px] font-semibold` | 空态主标题、页面主标题 |
| `title` | 15 / 22，600 | 17 / 24，600 | `text-[15px] leading-[22px] font-semibold` / `text-[17px] leading-[24px] font-semibold` | 会话标题、弹窗与抽屉顶栏（`chatType.title`、`dialogStyles.title`） |
| `heading` | 14 / 20，600 | 15 / 22，600 | `text-sm leading-5 font-semibold` / `text-[15px] leading-[22px] font-semibold` | 分区标题、卡片标题（`headingClass`） |
| `body` | 14 / 22，400 | 16 / 24，400 | `text-sm leading-[22px]` / `text-base leading-6` | 对话正文、卡片正文（`chatType.body`） |
| `label` | 13 / 18，500 | 14 / 20，500 | `text-[13px] leading-[18px] font-medium` / `text-sm leading-5 font-medium` | 字段标签、列表主行（`dialogStyles.label`，发言人 `chatType.role` 在此基础上取 600 字重） |
| `caption` | 12 / 16，400 | 12 / 16，400 | `text-xs leading-4` | 时间、计数、辅助说明（`chatType.meta`、`dialogStyles.description`、`captionClass`） |
| `micro` | 11 / 16，400 | 12 / 16，400 | `text-[11px] leading-4` / `text-xs leading-4` | 桌面紧凑徽章、分支短签与角标。手机使用 12 / 16 |
| `pairingCodeType`（特例） | 36 / 48，600 | 36 / 48，600 | 内联样式 `pairingCodeType` | 手机配对 6 位核对码，搭配 `codeFont`、`tabular` 与字距 `2`，按两组三位显示 |

文件路径、命令、短 SHA 和配对码用 `codeFont`。`codeFontFamily` 在 Windows、iOS、Android 上分别取 Consolas、Menlo、monospace。耗时、行号、额度百分比与变更计数用 `tabular` 或 `tabular-nums` 对齐。NSH 已缩放字号和行高。非文字布局需要实际行高时用 `scaledLineHeight()`，需要给大字预留空间时用 `textScale()`。

## 间距令牌

容器留白、块间距与控件组距优先选 `space` 与 `layoutSpace`；具体区域与分栏排布见[区域布局规则](./layout.md#区域布局规则)。

### 4px 间距令牌（`space`）

容器留白、块间距与控件组距优先选 `space`。在 `class` 中用对应的 `layoutSpace`。共享控件内部的光学微调沿用组件默认值。

**设计目标** 组内紧，组间松。标题与说明用 `layoutSpace.tightGap`，同排工具用 `layoutSpace.inlineGap`，相邻内容块用 `layoutSpace.cardGap`。同级分区对齐首行和左右边缘。留白已经能分组时省去分隔线，连续列表需要辅助扫读时再加细线，避免每行独立成卡。

| 令牌 | 数值（pt） | Tailwind 步进 | 用途 |
| --- | --- | --- | --- |
| `space.xs` | 4 | `1` | 紧凑行内间隔、操作区顶部微距（`dialogStyles.actions.paddingTop`） |
| `space.sm` | 8 | `2` | 相关元素间隔、按钮组间距（`dialogStyles.actions.gap` / `header.gap`）、列表行垂直内边距 |
| `space.md` | 12 | `3` | 桌面卡片内边距、卡片内部块距、头像与正文间隔（`chatLayout.indent = 28 + 12`）、分区弹窗正文组距（`dialogStyles.body.gap`） |
| `space.lg` | 16 | `4` | 手机卡片与抽屉内边距、手机分区组距、短表单组距（`dialogStyles.form.gap`）、弹窗视口留白 |
| `space.xl` | 20 | `5` | 发言组间距（`chatLayout.groupGap`）、桌面弹窗表单与水平留白（`dialogStyles.form.padding` / `header` / `body`） |
| `space.xxl` | 24 | `6` | 页面底部缓冲与大区段分隔 |
| `space.gutter` | 32 | `8` | 宽屏会话最大水平留白（`chatLayout.gutter`） |

### 语义容器间距预设（`layoutSpace`）

| 令牌 | Tailwind 类名 | 对应步进（pt） | 适用场景 |
| --- | --- | --- | --- |
| `layoutSpace.cardPadDesktop` | `p-3` | 12 | 桌面卡片与设置分区内边距 |
| `layoutSpace.cardPadMobile` | `p-4` | 16 | 手机卡片与设置面板内边距 |
| `layoutSpace.cardPad` | 桌面 `p-3` / 手机 `p-4` | 12 / 16 | 按 `platform.desktop` 自动切换的卡片内边距 |
| `layoutSpace.cardGap` | `gap-3` | 12 | 卡片内部子块垂直间距 |
| `layoutSpace.sectionGapDesktop` | `gap-3` | 12 | 桌面分区间垂直间距 |
| `layoutSpace.sectionGapMobile` | `gap-4` | 16 | 手机分区间垂直间距 |
| `layoutSpace.sectionGap` | 桌面 `gap-3` / 手机 `gap-4` | 12 / 16 | 按 `platform.desktop` 自动切换的分区间距 |
| `layoutSpace.rowPad` | `px-3 py-2` | 12 / 8 | 列表行、设备行与设置项内边距 |
| `layoutSpace.compactRowPad` | `px-2 py-1` | 8 / 4 | 操作记录、文件行和折叠标题内边距。阅读正文和卡片外层保留各自的分区留白 |
| `layoutSpace.sheetPad` | `px-4 pb-4` | 16 / 16 | 手机底部抽屉与弹层内容区内边距 |
| `layoutSpace.inlineGap` | `gap-2` | 8 | 行内图标、标签与相邻按钮间距 |
| `layoutSpace.tightGap` | `gap-1` | 4 | 标题与说明文案、紧邻徽章的紧凑间距 |

## Elevation & Depth

| 层次 | 直接使用 | 边界 |
| --- | --- | --- |
| 桌面分组卡 | `rounded-[10px] border border-border bg-card` + `layoutSpace.cardPadDesktop` + `layoutSpace.cardGap` | 普通分组靠细边和留白。候选等重点卡片可加 `boxShadow:softShadow()` |
| 桌面卡内次级区 | `rounded-lg bg-sidebar/55 border border-border/70` + `layoutSpace.rowPad` | 命令、证据和辅助配置退后一层。并列行优先用间隔或分隔线 |
| 手机独立卡片 | `mobileMinimalCardSurface()` 配 `layoutSpace.cardPadMobile` | 默认 20 圆角和轻投影，适用于候选交付等独立内容 |
| 手机列表和内嵌内容 | `mobileMinimalCardSurface({level:'row'})` 或 `{level:'inset'}` | 重复行默认 16 圆角，内嵌块默认 14 圆角和次级底色。两者默认无投影。危险提示单独传 `tone:'danger'`，不改变所在层级 |
| 局部错误 | 桌面 `bg-destructive/10` 配 `borderWidth:1`、`borderColor:color.tintDangerBorder`，手机 `mobileMinimalCardSurface({tone:'danger'})` | 保留错误说明和恢复入口，限制着色范围 |
| 菜单与浮层 | `menuSurface(minWidth)`、`popupSurface()`、`elevatedShadow()` | 优先让共享组件提供。桌面弹出面为 `popover` 配细边，手机菜单用 `paper` 和顶部 24 圆角 |
| 模态层 | `AppDialog` 内置 `dialogSurface()` 和 `dialogShadow()` | 桌面 `surface-subtle`、细边、内高光与 `dialog-scrim`，手机 `paper` 与 `scrim` |

共享表面函数已处理主题和阴影，`diffusedShadow` 是内部实现。`sheetClass` 虽然有导出，实际是 10 圆角、16 内边距的无描边卡，不等同于桌面分组卡或手机浮卡。

### Liquid Glass 与内容可读性

**设计目标** 按 [HIG 材质](https://developer.apple.com/design/human-interface-guidelines/materials) 区分内容与操作。优先将 Liquid Glass 用于独立的导航和操作层，让用户透过控件辨认下方内容的位置。一个功能组共用一层表面，组内按钮保持轻量。不要给玻璃工具栏里的每个图标再套一层玻璃。

| 区域 | 选择条件与边界 |
| --- | --- |
| 会话正文、任务列表、候选结论、表格和表单 | 需要连续阅读、对齐比较或输入时用画布与实底卡。正文中的按钮不改变整块内容的材质 |
| 悬浮导航、工具组、分段栏 | 优先使用 `regular`，尤其是下方会滚过文字时。保持标签、图标、选中态和焦点清晰。若透出的内容干扰识别，增加底面遮挡或改用实底 |
| 照片或视频上方的少量控制 | 仅在确需看清下方媒体时考虑 `clear`，先检查最亮和最暗画面下的对比度。不要把 `clear` 当作次级文字或弱化卡片的通用样式 |

**当前实现与移动端材质边界**

- [tokens.ts](../../shared/ui/tokens.ts) 的 `supportsLiquidGlass()` 仅在 iOS 判断原生能力，优先读取平台标志，再参考系统版本。版本未知且没有标志时也可能返回真。共享表面按判断结果附加 `glassEffect` 和 `glassTintColor`，其他平台沿用各自底色、渐变与边界。
- **高斯模糊层**：保留 [MobileEdgeDrawer](../../shared/ui/Dialog.tsx) 联动 [MobileStageDepth](../../shared/ui/Dialog.tsx) 的抽屉景深高斯模糊，以及顶部/底部 `mobileHeaderBackdropSurface()`、`mobileGlassEdgeMask()` 和 `floatingBottomBackdropSurface()` 的边缘渐隐。边缘渐隐在 Windows、Linux、Android 上回退到渐变，渐隐本身不代表原生玻璃。
- **悬浮导航与操作层玻璃**：手机悬浮顶栏用 `mobileHeaderIslandSurface()`，检查器顶部分段与返回/操作岛、侧栏浮岛（含底部设置与额度触发岛）及浮动操作按钮用 `mobileGlassIslandSurface()`，抽屉顶栏辅助按钮用 `mobileSheetActionSurface()`，底部悬浮输入栏用 `floatingComposerSurface({mobile:true})`。上述操作层统一使用 `regular` Liquid Glass，不将 `clear` 用作正文或弱化卡片。
- **正文与列表卡片实底**：所有正文、列表、Diff、Git/GitHub、公告板与提示卡片统一使用 `mobileMinimalCardSurface()` 实底（主卡默认 20 圆角或列表卡 16 圆角，次级内嵌块 `{tone:'muted',radius:14}`，错误卡 `{tone:'danger',radius:16}`）。[RepoInspector](../../desktop/components/RepoInspector.tsx) 在手机非停靠布局中传入的 `mobileGlass` 仅控制悬浮顶/底留白与边缘渐隐布局，内部 [公告板](../../desktop/components/RepoInspectorBoard.tsx)、任务、Diff、画布与 Git/GitHub 卡片全部采用 `mobileMinimalCardSurface()` 实底。
- `AppPopover surface="glass"` 使用手机顶栏表面。`AppSheet` 的 `glass` 只在全屏侧边面板分支使用，调用 `mobileGlassPanelSurface()` 绘制半透明渐变。底部面板仍按 `surface` 选底。不能从属性名推断各端效果一致。

## Shapes

优先沿用控件自带的圆角。自定义容器按下表选取 `radius`，注意 `radius.sheet` 的值对应桌面卡片。

**设计目标** 参照 [HIG 工具栏](https://developer.apple.com/design/human-interface-guidelines/toolbars) 的形状关系。嵌套控件贴近外框时让内外弧线同心，转角处与直边保留相近的空隙。内层通常取较小圆角，例如手机 20 圆角卡内的 14 圆角次级块。同排同级控件保持高度、轮廓和图标中心一致。圆形适合单个图标，胶囊适合紧凑工具组，长正文和多行表单保留圆角矩形。

| 层次 | 圆角（pt） | 使用位置 |
| --- | --- | --- |
| `radius.sm` / `radius.control` | 6 / 7 | 紧凑按钮、行内徽章、标准桌面按钮与紧凑胶囊 |
| `radius.md` | 8 | 导航行、表单输入框、桌面弹窗按钮、触控中号按钮 |
| `radius.sheet` | 10 | 桌面内联主卡片、设置分区白卡、工作区与复盘白卡、触控大号按钮、文件选择项 |
| `radius.popup` / `radius.composerInner` | 12 | 弹出菜单、Popover、Toast、代码引用芯片、输入框内嵌控件 |
| `radius.dialog` | 14 | 桌面居中弹窗、宽屏审查容器、移动端内嵌子卡（错误/审查/任务节点/复盘列表子项） |
| `radius.bubble` | 16 | 用户气泡、移动端会话计划头、任务行与错误横幅 |
| `radius.composer` | 18 | 桌面输入栏、桌面底部抽屉顶角 |
| 手机浮卡默认 | 20 | `mobileMinimalCardSurface()`，可按嵌套层次传 `radius` |
| `radius.composerPill` | 24 | 手机输入栏。手机底部抽屉顶角、配对取景框也取 24 |

## 正反例

下面是桌面设置卡的最小结构。按照 [SystemPanel](../../desktop/SystemPanel.tsx) 分组，样式类控制间距，文字预设负责字号和颜色。把 `checked` 和 `onChange` 接到页面已有的设置状态。

```tsx
<View class={`rounded-[10px] border border-border bg-card ${layoutSpace.cardPadDesktop} ${layoutSpace.cardGap}`}>
  <Text role="header" accessibilityLevel={2} class={headingClass}>复盘规则</Text>
  <View class={`rounded-lg bg-sidebar/55 border border-border/70 ${layoutSpace.rowPad}`}>
    <AppSwitch accessibilityLabel="置顶复盘规则" checked={rulePinned()} onChange={e=>rulePinned.set(e.checked)}>
      <Text class={`flex-1 ${typeClass.label} text-foreground`} style={{minWidth:0}}>置顶规则</Text>
    </AppSwitch>
  </View>
</View>
```

| 场景 | 推荐 | 避免 |
| --- | --- | --- |
| 手机跨机面板的材质 | `PeerHandoffSheet` 在操作模式上用 `AppTabs variant="segmented" equal glass`，设备列表用 `mobileMinimalCardSurface()` | 抽屉、卡片、每个设备行都透出背景 |
| 复盘增加一项指标 | 沿用 `MetricCard`，说明用 `captionClass`，数值用 `tabular`，明细放次级区 | 新增彩色大标题、独立阴影和多层同色卡片 |
| 手机配对 | 取景框用 24 圆角，六位核对码分两组显示，使用 `pairingCodeType` | 把核对码的 36 字号用于普通计数和页面标题 |
