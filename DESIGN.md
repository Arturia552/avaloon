---
name: Avaloon
description: 暖纸极简工程台 (Warm Paper Minimalist Atelier)，以全端单一暖米白/暖炭黑与低饱和黛青主题、7 档字阶与 4px 间距网格、光学极光减法、iOS 26 液态玻璃及全链路速度连续四档弹簧，为桌面端与移动端的本地与多机 Git 仓库协调员会话、任务跟踪与代码审查提供统一界面。
colors:
  primary: "#2f6b70"
  action-fill: "#2f6b70"
  action-hover: "#275b5f"
  action-pressed: "#1f4b4f"
  action-text: "#ffffff"
  action-soft: "#e3efef"
  action-soft-hover: "#d6e7e7"
  action-soft-active: "#c8dede"
  action-soft-text: "#24555a"
  selected: "#dfeae9"
  rail: "#f0efe9"
  canvas: "#f6f5f1"
  paper: "#ffffff"
  ink: "#1e201f"
  muted: "#5a605d"
  hover-surface: "#e4e3db"
  field-line: "#8c8e86"
  dialog-field: "#868880"
  success: "#23654d"
  waiting: "#88551f"
  failure: "#a83b32"
  source-link: "#275f78"
  source-panel: "#e9e8e1"
  source-row: "#e2eef1"
  focus: "#2f6b70"
  user-message: "#e5eeed"
  lead-avatar: "#e2eeee"
  lead-ink: "#24555a"
  task-avatar: "#e3efe8"
  task-ink: "#23654d"
typography:
  display: {fontSize: "20px", lineHeight: "28px", fontWeight: 600}
  title: {fontSize: "15px", lineHeight: "22px", fontWeight: 600}
  heading: {fontSize: "14px", lineHeight: "20px", fontWeight: 600}
  body: {fontSize: "14px", lineHeight: "22px"}
  label: {fontSize: "13px", lineHeight: "18px", fontWeight: 500}
  caption: {fontSize: "12px", lineHeight: "16px"}
  micro: {fontSize: "11px", lineHeight: "16px"}
  mobile-display: {fontSize: "22px", lineHeight: "30px", fontWeight: 600}
  mobile-title: {fontSize: "17px", lineHeight: "24px", fontWeight: 600}
  mobile-heading: {fontSize: "15px", lineHeight: "22px", fontWeight: 600}
  mobile-body: {fontSize: "16px", lineHeight: "24px"}
  mobile-label: {fontSize: "14px", lineHeight: "20px", fontWeight: 500}
  mobile-caption: {fontSize: "12px", lineHeight: "16px"}
  mobile-micro: {fontSize: "12px", lineHeight: "16px"}
  pairing-code: {fontSize: "36px", lineHeight: "48px", fontWeight: 600}
  action: {fontSize: "12px", fontWeight: 600}
  mobile-action-lg: {fontSize: "15px", fontWeight: 600}
  mobile-action-md: {fontSize: "13px", fontWeight: 600}
  mobile-action-sm: {fontSize: "12px", fontWeight: 500}
  code: {fontFamily: "Consolas", fontSize: "13px"}
rounded:
  small: "6px"
  control: "7px"
  nav: "8px"
  sheet: "10px"
  popup: "12px"
  inspector: "14px"
  bubble: "16px"
  composer: "18px"
  mobile-card: "20px"
  mobile-composer: "24px"
spacing:
  xs: "4px"
  sm: "8px"
  md: "12px"
  lg: "16px"
  xl: "20px"
  xxl: "24px"
  gutter: "32px"
components:
  primary-action:
    backgroundColor: "{colors.action-fill}"
    textColor: "{colors.action-text}"
    rounded: "{rounded.control}"
    typography: "{typography.action}"
    padding: "4px 12px"
  primary-action-hover:
    backgroundColor: "{colors.action-hover}"
  primary-action-active:
    backgroundColor: "{colors.action-pressed}"
  tonal-action:
    backgroundColor: "{colors.action-soft}"
    textColor: "{colors.action-soft-text}"
    rounded: "{rounded.nav}"
    typography: "{typography.mobile-action-md}"
  secondary-action:
    backgroundColor: "{colors.source-panel}"
    textColor: "{colors.ink}"
    rounded: "{rounded.control}"
    typography: "{typography.action}"
  ghost-action:
    textColor: "{colors.muted}"
    rounded: "{rounded.control}"
  field:
    backgroundColor: "{colors.paper}"
    textColor: "{colors.ink}"
    rounded: "{rounded.nav}"
    padding: "8px 12px"
  selected-nav:
    backgroundColor: "{colors.selected}"
    rounded: "{rounded.nav}"
  plan-card:
    backgroundColor: "{colors.paper}"
    rounded: "{rounded.sheet}"
  mobile-card:
    backgroundColor: "{colors.paper}"
    rounded: "{rounded.mobile-card}"
  skill-tag:
    backgroundColor: "{colors.lead-avatar}"
    textColor: "{colors.lead-ink}"
  code-ref-chip:
    textColor: "{colors.source-link}"
    rounded: "{rounded.popup}"
  user-bubble:
    backgroundColor: "{colors.user-message}"
    textColor: "{colors.ink}"
    typography: "{typography.body}"
    rounded: "{rounded.bubble}"
  composer:
    backgroundColor: "{colors.paper}"
    rounded: "{rounded.composer}"
  inspector:
    backgroundColor: "{colors.paper}"
    rounded: "{rounded.inspector}"
---

# Avaloon 设计规范

## Overview

Avaloon 是供长时间阅读和操作的暖纸极简工程台。让用户先看清当前位置、正在处理的内容和下一步操作。浅色用暖米白画布、浅灰侧栏和白卡，深色用暖炭黑明度分层。黛青用于主操作和当前进度。优先用对齐、留白和字重分组，把描边、阴影和状态色留给确有层级差的内容。

新增界面时，先从[参考实现索引](#参考实现索引)找同平台、同容器的页面，连同调用处一起读。用 [shared/ui](shared/ui/index.ts) 的公开组件和[共享令牌](shared/ui/tokens.ts)实现。本文负责视觉、布局和组件选型。操作流程、状态转换、焦点、反馈和动效见 [INTERACTION.md](INTERACTION.md)。

### 设计依据与适用范围

以 [Apple Human Interface Guidelines](https://developer.apple.com/design/human-interface-guidelines/) 为首要外部设计依据。下文的**设计目标**指导新增和调整的界面，**当前实现**以仓库组件、令牌和调用条件为准，**场景例外**只适用于所列页面。文中的尺寸是 Avaloon 的 NSH 逻辑单位。各端保留平台字体、输入方式和控件密度，不直接移植 Apple 平台的字号、热区或系统材质。

**设计目标** 先排内容，再放导航和操作。按 [HIG 布局](https://developer.apple.com/design/human-interface-guidelines/layout) 的阅读顺序与分组原则，检查页面能否回答三个问题。

1. **我在哪里？** 侧栏标明当前仓库与会话，顶栏标明当前对象。进入详情后保留对象名称，避免多个区域重复同一大标题。
2. **发生了什么？** 会话优先展示正文，候选卡先给结论。时间、计数和路径靠近所属对象，长日志与辅助信息放到次级区域。
3. **接下来能做什么？** 让最相关的动作靠近内容。局部命令留在行或卡内，跨整个视图的高频命令进入工具栏。去掉装饰后仍应看得出阅读顺序和主操作。

专业工作台仅补充参考 [Fluent 2 的间距与邻近关系](https://fluent2.microsoft.design/layout)、[Primer 的主区和辅助栏划分](https://primer.style/product/components/page-layout/) 及 [Carbon 的组件用途、组成与变体写法](https://www.carbondesignsystem.com/building-blocks/core/components/button/guidelines)。不引入它们的主题、控件外观或断点。

## Colors

桌面和手机共用 [shared/theme.json](shared/theme.json) 的 `cssVars.light` 和 `cssVars.dark`。页首 YAML 保留浅色基准和典型尺寸。写 `class` 时用主题键，写 `style` 或绘制图形时从 `color` 的响应式属性取值，避免把浅色值写死在页面或在模块加载时缓存。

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

侧栏按 `reqStatusTone` 显示会话状态。候选卡把主结论与局部提示分开。普通就绪保持松绿，AI 审查进行中可单独用黛青，建议数用次要文字。若已保留候选但交付出错，卡片的 `settledTone` 可用琥珀提示重试。不要只按一个状态枚举给整个页面套色。

## Typography

**设计目标** 按 [HIG 排版](https://developer.apple.com/design/human-interface-guidelines/typography) 先区分阅读任务。长文用 `body`，标题比正文更醒目，字段名和元信息逐级减弱。同组优先用字重区分主次，少用大号粗体。关键结论、风险说明和恢复操作不能只用 `micro` 或低对比度文字。字号放大时优先让说明换行、操作组换排，避免压缩正文或裁掉唯一能区分两项的文字。

中文界面沿用平台无衬线字体。从 `shared/ui/tokens.ts` 的 `typeScale`（对象样式）与 `typeClass`（Tailwind 工具类，不含颜色类以便组合 `text-foreground` / `text-muted-foreground`）读取 7 档字阶，并按 `platform.desktop` 自动区分桌面与移动端尺寸。以下数值均为 NSH 逻辑单位。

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

## 界面文案与信息精简 (UX Writing & Content Design)

**设计依据** Apple HIG 的 [Writing](https://developer.apple.com/design/human-interface-guidelines/writing) 建议用熟悉、简明的语言，把重要信息放在前面，并在空状态中指明下一步。[Feedback](https://developer.apple.com/design/human-interface-guidelines/feedback) 建议在相关对象附近说明状态和无法操作的原因。[Disclosure controls](https://developer.apple.com/design/human-interface-guidelines/disclosure-controls) 建议让常用操作可见，按需展开细节。

**Avaloon 约定** 先说清当前状态和下一步操作。提示的位置与更新时机见[反馈放在哪里](INTERACTION.md#反馈放在哪里)。

| 原则 | 写法 |
| --- | --- |
| 信息层级 (Information Hierarchy) | 标题先给出状态或结论，主操作靠近相关内容。影响决定的条件和风险放在操作前 |
| 简洁性 (Conciseness) | 一句只说一件事。删去不影响理解的开场白，如 "温馨提示" |
| 信息冗余 (Information Redundancy) | 避免在相邻区域重复标题或状态。正文没有新信息时省略 |
| 认知负荷 (Cognitive Load) | 用用户熟悉的对象和动作，避免暴露内部实现术语。不要穷举功能和文件格式，也不要把操作手册搬进界面 |
| 渐进披露 (Progressive Disclosure) | 摘要保留判断和行动所需的信息，长日志、错误原文和高级选项按需展开。开合行为见[渐进披露](INTERACTION.md#渐进披露) |
| 界面微文案 (Microcopy) | 按钮用动词写明动作，必要时带上对象，如 "投递补丁"。字段提示给出输入示例，错误提示说明如何修正 |
| 空状态 (Empty States) | 标题用一句短句。辅助说明通常一至两行，交代内容从哪里来或如何开始。有可执行的下一步时就近提供入口 |
| 文本对齐 (Text Alignment) | 独立短句可居中，多行长文本优先左对齐，方便换行后找到下一行的起点 |

一至两行是常规宽度和默认字号下的文案精简目标。窄屏或字体放大时允许自然换行，不得为控制行数截断必要信息。

**画布空状态示例**

> **暂无画布产物**
>
> 对话中生成的文档、代码和图表将在这里展示。

主空态和筛选无结果优先复用 [EmptyState](shared/ui/Primitives.tsx)，通过 `title`、`description` 和可选操作按钮保持结构一致。

## Spacing & Layout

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
| `layoutSpace.sheetPad` | `px-4 pb-4` | 16 / 16 | 手机底部抽屉与弹层内容区内边距 |
| `layoutSpace.inlineGap` | `gap-2` | 8 | 行内图标、标签与相邻按钮间距 |
| `layoutSpace.tightGap` | `gap-1` | 4 | 标题与说明文案、紧邻徽章的紧凑间距 |

### 区域布局规则

**设计目标** 先确定内容实际可用宽度，再选容器。缩窄时先收起低频工具、让操作换行，再把无法并排的辅助栏移入抽屉，给主内容保留阅读宽度。加宽时可恢复并排检查和分栏对照，避免把短表单拉满窗口。

**当前实现** `platform.desktop` 决定默认字阶和间距，页面的 `compact` 决定内容如何重排，`touch` 影响部分控件的尺寸。窄桌面仍有桌面字阶、鼠标和键盘。复盘按 `compact` 换卡片，候选卡按 `r.mobile` 换卡片，两者不能互换判断条件。

- **桌面壳层** 默认窗口 1180 x 780，最小 380 x 420，隐藏式标题栏高 36。常规布局从左到右为导航、会话和按需停靠的检查器。侧栏与会话顶栏对齐 `chatLayout.toolbar` (52)，会话顶栏用 `bg-background border-b border-border/60`。默认字号下侧栏初宽为窗口的 22%，约束在 224 到 304，折叠为 56。
- **分栏** 复用 `SplitGroup` 和 `ResizablePanel`。沿用 `WorkbenchApp` 的 `compact()` 与 `canDockInspector()`。扣除实际侧栏、检查器和分栏手柄后，中栏至少保留 `max(threadMin, round(420 * scale))`。不够时使用侧边抽屉。宽屏审查的文件列表初宽 248，可调节，优先保留文件名与增删数。
- **会话** 宽屏外边距用 `gutter()`，常规取 16 到 32。`chatLayout` 提供头像 28、正文缩进 40、发言组距 20 的基准。协调员正文、问题、计划和任务沿同一阅读线排列。用户气泡靠右，用 `userBubbleSurface()`、16 圆角和右下角 5，常规文本气泡最大宽 76%。协调员和任务头像分别配黛青和松绿，保留角色名。
- **手机** 导航和检查器复用 `MobileEdgeDrawer` 与 `MobileStageDepth`，给会话保留整屏宽度。顶栏和底部输入区浮在内容上时，滚动区预留实际遮挡高度及安全区。长列表、长对话和宽表格保留合适的滚动方向和提示。
- **长标题和窄行** 给文本列 `flex-1` 与 `minWidth:0`，需要单行时配 `numberOfLines:1`、`textOverflow:'ellipsis'`。状态、计数和关键按钮用 `shrink-0`。操作组允许 `flex-wrap`，长错误说明和正文允许换行。纵向滚动区给 `AppScroll` 可用高度及 `minHeight:0`，把固定标题和主操作放在滚动区外。

### NSH 布局、响应式状态与性能

- **按容器测量**。用 `class` 组织布局，动态尺寸写入对应的 `style`。窗口级浮层可读 `windowSize()`，分栏内看 `onLayout` 的 `e.bounds.size`。[CoordinatorPanel](desktop/CoordinatorPanel.tsx) 结合 `compact()`、面板实宽与 `textScale()` 判断任务行是否采用窄布局，忽略零宽和不超过 0.5 的微小变化。需要同样的高度过滤时可复用 [syncLayoutHeight](shared/ui/Primitives.tsx)。避免测量后反复改写同一尺寸。
- **区分原始值与派生值**。本地可写状态用 `signal`，如 `width()` 读取、`width.set(w)` 更新。像 [WorkbenchApp](desktop/WorkbenchApp.tsx) 的 `compact()` 一样按需计算，多个位置共用的派生结果可用 `computed`。不要用 `effect` 维护第二份宽窄状态。封装透传属性时像 `AppInput` 一样用 `split` 保留响应性，避免在初始化时把可变属性读成固定值。
- **按内容量选择滚动容器**。短表单沿用 `AppScroll`，它封装 `nsh` 的 `Scroll`，桌面默认显示滚动条。持续增长的消息流参考 `CoordinatorPanel` 的虚拟化 `List`，传 `each`、稳定的 `keyExtractor` 和合理的 `estimatedItemSize`。行会被回收复用，按条目 ID 在行外保存展开等状态，避免一次挂载全部历史记录。

## Elevation & Depth

| 层次 | 直接使用 | 边界 |
| --- | --- | --- |
| 桌面分组卡 | `rounded-[10px] border border-border bg-card` + `layoutSpace.cardPadDesktop` + `layoutSpace.cardGap` | 普通分组靠细边和留白。候选等重点卡片可加 `boxShadow:softShadow()` |
| 桌面卡内次级区 | `rounded-lg bg-sidebar/55 border border-border/70` + `layoutSpace.rowPad` | 命令、证据和辅助配置退后一层。并列行优先用间隔或分隔线 |
| 手机内容卡 | `style={mobileMinimalCardSurface()}` 配 `layoutSpace.cardPadMobile` | 默认 20 圆角和轻投影，浅色无描边，深色或 `shadow:false` 时补细边。内嵌块可传 `{tone:'muted',radius:14}` |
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

- [tokens.ts](shared/ui/tokens.ts) 的 `supportsLiquidGlass()` 仅在 iOS 判断原生能力，优先读取平台标志，再参考系统版本。版本未知且没有标志时也可能返回真。共享表面按判断结果附加 `glassEffect` 和 `glassTintColor`，其他平台沿用各自底色、渐变与边界。
- **高斯模糊层**：保留 [MobileEdgeDrawer](shared/ui/Dialog.tsx) 联动 [MobileStageDepth](shared/ui/Dialog.tsx) 的抽屉景深高斯模糊，以及顶部/底部 `mobileHeaderBackdropSurface()`、`mobileGlassEdgeMask()` 和 `floatingBottomBackdropSurface()` 的边缘渐隐。边缘渐隐在 Windows、Linux、Android 上回退到渐变，渐隐本身不代表原生玻璃。
- **悬浮导航与操作层玻璃**：手机悬浮顶栏用 `mobileHeaderIslandSurface()`，检查器顶部分段与返回/操作岛、侧栏浮岛（含底部设置与额度触发岛）及浮动操作按钮用 `mobileGlassIslandSurface()`，抽屉顶栏辅助按钮用 `mobileSheetActionSurface()`，底部悬浮输入栏用 `floatingComposerSurface({mobile:true})`。上述操作层统一使用 `regular` Liquid Glass，不将 `clear` 用作正文或弱化卡片。
- **正文与列表卡片实底**：所有正文、列表、Diff、Git/GitHub、公告板与提示卡片统一使用 `mobileMinimalCardSurface()` 实底（主卡默认 20 圆角或列表卡 16 圆角，次级内嵌块 `{tone:'muted',radius:14}`，错误卡 `{tone:'danger',radius:16}`）。[RepoInspector](desktop/components/RepoInspector.tsx) 在手机非停靠布局中传入的 `mobileGlass` 仅控制悬浮顶/底留白与边缘渐隐布局，内部 [公告板](desktop/components/RepoInspectorBoard.tsx)、任务、Diff、画布与 Git/GitHub 卡片全部采用 `mobileMinimalCardSurface()` 实底。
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

## Components

### 组件复用边界

按 [AGENTS.md 的选型顺序](AGENTS.md#nsh-组件选型) 查找满足需求的最高优先级组件。[shared/ui/index.ts](shared/ui/index.ts) 同时公开项目封装和框架控件。[Primitives.tsx](shared/ui/Primitives.tsx) 从 `nsh/base` 引入控件，其中 `Select`、`ResizablePanel`、`Collapsible` 等直接转出，`ResizablePanelGroup` 只在内部使用。判断默认值时看实际调用的那一层。

| 需求与来源 | 推荐 | 避免 |
| --- | --- | --- |
| 单选字段，P0 `AppSelect` 封装 `Select` | [RemotePanel](desktop/RemotePanel.tsx) 用 `compact` 选择本机仓库。只改入口内容可传 `trigger`，需要过滤可用 `searchable`。默认由框架在桌面锚定弹出，在手机显示底部面板 | 因入口样式不同就改用裸 `Select`，或再做一套搜索、键盘选项导航和手机弹层 |
| 边缘面板，P0 [AppSheet](shared/ui/Dialog.tsx) 封装 `Sheet` | [MobileShell](mobile/MobileShell.tsx) 的应用设置显式传 `side="bottom"` 和 `detents`。`AppSheet` 默认从左侧打开，底部分支默认允许下滑关闭 | 套用框架 `Sheet` 的默认值 (`side="bottom"`、`closeOnSwipe={false}`)，或在侧栏依赖仅底部分支转发的 `footer` |
| 可调分栏，P0 `SplitGroup` 封装 `ResizablePanelGroup`，直接子项用 P1 `ResizablePanel` | [WorkbenchApp](desktop/WorkbenchApp.tsx) 让侧栏按 `size`、`minSize`、`maxSize` 调整，主栏伸缩。面板 `onResize` 回写 `e.size`，组的必填 `onReset` 恢复默认宽度 | 在组和面板之间插入 `View`，把 `fixed` 当作禁止拖动，或另画手柄处理拖动和双击 |
| 原位展开，P1 `Collapsible` | `RemotePanel` 的高级网络设置将标题按钮的 `expanded` 和展开区的 `open` 绑定到同一值，详情放入 `content`。需要展开过渡时用 `reveal` 和 `revealSpring` | 假设控件自带触发器，或手动测量详情高度、逐帧裁切 |

**复用已有组合**。手机边缘抽屉需要跟随手势并联动主内容，所以 [MobileEdgeDrawer](shared/ui/Dialog.tsx) 在项目内组合了 `Overlay`、`PanResponder` 和 `Animated`。页面直接复用这个共享组件。普通底部设置面板仍用 `AppSheet`，不要复制抽屉的自定义手势。

### 组件选型表

从 [shared/ui/index.ts](shared/ui/index.ts) 的公开出口引入。`View`、`Text` 等布局元素来自 `nsh`。共享层也转出了 `Input`、`Select`、`Switch` 等基础控件，常规表单优先用带应用样式的 `App*` 封装。只有同类封装无法表达复合行或特殊输入时才沿用页面的自定义实现。

自定义行的内容仍按选型顺序组合。例如 `RemotePanel` 的高级设置入口需要同排展示标题、说明和箭头，直接用 `nsh/base` 的 `Button` 承接整行操作。`shared/ui` 没有转出这个控件，普通命令仍用 `Action`。

| 需求 | 选用 | 用法与边界 |
| --- | --- | --- |
| 提交、确认、卡片命令 | `Action` | 必填 `label`，用 `variant` 和 `onPress`。图文并排用 `leadingIcon` 或 `trailingIcon`，`icon` 会只显示图标 |
| 工具栏、关闭、复制 | `IconButton` | `icon` 配描述动作的 `label`，按需加 `hint`、`dot` 或 `badge`。消息行的紧凑工具可用 `CompactIconButton` |
| 正文中的应用内引用、展开 | `InlineAction` | `id` 稳定且唯一，`label` 显示文字。链接色用 `tone="link"`，低强调用 `tone="quiet"`。保留行内基线。外部链接用 `Link` |
| 非交互图标、提供方标识 | `Glyph`、`ProviderGlyph` | `Glyph name` 取 `SymbolName`，默认尺寸 18。提供方用 `provider`。沿用语义 `tone`，避免字符图标和另一套图标库 |
| 单行、多行、数字 | `AppInput`、`AppNumberInput` | `AppInput` 默认带边、`layoutSpace.rowPad` 和占位文字色。多行用 `multiline`。`variant="plain"` 留给已有外框或自带样式的输入区。数字步进用 `AppNumberInput` |
| 选一个值 | `AppSelect` 或 `RadioGroup` + `RadioOption` | 下拉传 `items` (每项含 `value` 和 `title`)、`value`、`onChange`。少量需要并排比较的选项可平铺单选 |
| 布尔设置、多项勾选 | `AppSwitch`、`AppCheckbox` | 开关用于独立设置，复选用于选中条目。传 `checked` 和 `onChange`，读 `e.checked`。文字用 `label` 或自定义子内容，后者补 `accessibilityLabel` |
| 同层视图切换 | `AppTabs` + `AppTab` | 默认 `underline`。设置、复盘和检查器显式用 `variant="segmented"`，子项传 `label`、`selected`、`onPress`。`compact` 收紧，`equal` 等分，`glass` 仅作用于分段模式 |
| 入口命令列表、行上下文操作 | `AppMenu`、`AppContextMenu` | 用 `trigger` 锚定入口，`AppMenuItem` 传 `label`、`onSelect`，分组用 `AppMenuSeparator` |
| 锚定配置、补充说明 | `AppPopover`、`StatusHint` | 含表单或多种控件的浮层用前者，简短状态解释用后者。已有定位锚点的自定义内容可用 `AppOverlay` |
| 独立表单、简短确认 | `AppDialog`、`confirmAlert` | 表单按[弹窗与抽屉布局](#弹窗与抽屉布局)分区。确认走已有宿主 `ConfirmDialogHost` 或平台对话框，沿用取消、危险和默认按钮层级 |
| 边缘面板、底部操作 | `AppSheet`、`AppSheetHeader` | 明确 `side`、`surface`、`open`、`onOpenChange` 和 `accessibilityLabel`。底部面板标题用 `AppSheetHeader` |
| 行状态、加载、进度 | `StatusDot`、`Spinner`、`AppProgress`、`TopProgressBar`、`SkeletonBlock`、`createDelayedReveal` | 点配状态文字，局部加载用旋转指示，确定/不定任务进度用条形，原位刷新用顶部窄条。结构化首次加载用 `createDelayedReveal` (默认 150ms) 搭配对齐的 `SkeletonBlock` 占位；按钮忙碌优先用自身 `busy` 和 `busyLabel` |
| 空状态与筛选无结果 | `EmptyState` | 渲染短句 `title` (`headingClass`)、一至两行 `description` (`captionClass`)、可选 `icon` 与就近操作按钮 (`actionLabel`、`onAction`、`actionVariant`，移动端自动触控尺寸)。紧凑或左对齐场景传 `compact`、`align="start"` |

### 按钮层级与尺寸

**设计目标** 按 [HIG 按钮](https://developer.apple.com/design/human-interface-guidelines/buttons) 让外观表达动作的重要性。同组按钮用相同尺寸，通过填充和字重区分主次。需要说明对象或后果时显示动词与对象，例如 `合并到分支`。避免用更大的按钮或含义不明的图标推动用户选择。

| 选择 | 合适的位置 | 不适用的场景 |
| --- | --- | --- |
| `Action` | 提交、重试等可独立理解的命令。手机跨机面板用全宽主提交，卡内动作保持次级 | 不给每个状态标签加按钮底，也不把危险操作做成默认实心主操作 |
| `IconButton` | 顶栏或行尾的熟悉操作，如[复盘](desktop/components/RetrospectiveDialog.tsx)的复制、关闭。保留可访问名称和完整命中区 | 当用户只能靠悬停提示才能区分两个动作时，改用可见文字。手机尤其不能依赖悬停 |
| `InlineAction` | 与正文同基线的短引用或展开入口，如[候选卡](desktop/components/CandidateCard.tsx)的错误详情 | 避免承载唯一的提交、删除入口。手机窄行放不下或与其他链接过近时，移至独立操作行 |

同一决策区最多一个实心 `variant="primary"`。次强调或列表内重复操作用 `tonal`。标准次操作用默认 `secondary`，卡内可加 `shape="card"` 取得低对比底和细边。取消、关闭或工具用 `ghost`。纯文字用 `text`，链接色文字用 `subtle`，行尾紧凑操作用 `chip`。危险操作按相同位置选 `danger`、`danger-text` 或 `danger-chip`，保留红褐文字和图标。`Action` 统一使用 `variant` 与 `onPress`，已移除历史布尔别名与 `run`。

下表为普通 `Action` 文本按钮的最小高度 / 字号 / 圆角，默认 `size="md"`。图标、文字变体、`ghost`、`compact`、`shape="composer"` 和桌面弹窗另有尺寸逻辑。

| `size` | `controlMetrics` | `touch` 对应 `mobileControlMetrics` | 常见位置 |
| --- | --- | --- | --- |
| `sm` | 26 / 11 / 6 | 28 / 12 / 7 | 局部工具、辅助操作 |
| `md` | 32 / 12 / 7 | 36 / 13 / 8 | 常规操作、卡内动作 |
| `lg` | 38 / 13 / 10 | iOS 44 或 Android 48 / 15 / 10 | 页面主操作、手机底部提交 |

- `IconButton` 默认 `lg`，常规桌面 `sm`、`md`、`lg` 的按钮框分别为 28、32、38，图形为 15、16、18。`iconSize` 只调图形。手机常规按钮显式传 `touch`，底部主操作常配 `size="lg" touch fullWidth`。
- 以 `mobileTouchSize()` 为触控目标 (iOS 44、Android 48)。`compact` 是独立属性，显式紧凑的普通文本按钮最小高度为 26。`hitSlop` 补偿有上限，不能假定所有小按钮都自动达到目标。优先给主要操作完整空间，检查相邻热区。
- 保留共享焦点样式。自定义按钮沿用 `focusRingClass` (2px 轮廓、偏移 1px)，行内 `InlineAction` 自带较细轮廓。

### 加载状态与视觉稳定性

**视觉稳定性 (Visual Stability)** 让用户在加载过程中保持阅读位置，准确点中目标。已有可见元素因布局变化而移动，称为布局偏移 (Layout Shift)。用户主动展开详情时，下方内容顺势下移符合预期。异步提示突然把指针下的按钮挤走，属于非预期布局偏移 (Unexpected Layout Shift)。指示器一闪即逝或内容反复显隐是闪烁 (Flicker)，即使位置不变也会发生。

累积布局偏移 [Cumulative Layout Shift (CLS)](https://web.dev/articles/cls) 是衡量网页视觉稳定性的 Web 核心指标。它将短时间内连续发生的非预期布局偏移分组，取页面生命周期内各组累计得分的最大值。NSH 桌面端和移动端按[可观察的结果](#视觉无障碍与验收)验收，不套用 Web 的 CLS 阈值。

- **按钮** [Action](shared/ui/Button.tsx) 进入 `busy` 时用 `Spinner` 替换 `icon` 或 `leadingIcon`，两者都没有时显示底部进度条。按 `label` 和 `busyLabel` 中较宽的一项预留文字空间，图标与旋转指示共用原位置。进出忙态时保持按钮宽高和相邻操作的位置稳定。
- **异步内容** 按图片比例、摘要预计行数等预留空间。结构化首次加载优先组合 [createDelayedReveal](shared/ui/Primitives.tsx)（默认延迟 150ms，仅在持续等待达阈值后显现，完成或清理时立即复位，绝不延迟展示结果）与 [SkeletonBlock](shared/ui/Primitives.tsx)（底色取 `bg-muted/65`、默认圆角 `radius.sm`，遵守 `reduceMotion()` 与活跃生命周期，开启减少动态效果时静态渲染），让占位块与真实内容的分区、对齐、内外间距和预计尺寸一致。确认结果为空后再展示 [EmptyState](shared/ui/Primitives.tsx)，允许正文按实际长度自然换行和增长。
- **弹窗与滚动区** 在正文区内替换占位内容，给进度和状态提示留位，避免弹窗反复移动或把底部操作挤出视口。加载与原位刷新的切换时机见[首次加载、刷新与重试](INTERACTION.md#首次加载刷新与重试)。

### 字段与分段控件

- 普通字段用卡片底、输入边和 8 圆角。字段上方显示标签，说明和错误就近排在字段下方。`AppSelect` 普通桌面最小高 32，紧凑时 28。手机常规取触控目标，紧凑时 34。`minWidth`、`maxWidth` 用于弹出面，触发区留给标题收缩。
- 标准 `AppSwitch` 选中轨用 `primary`，风险提示放在相邻文案或状态点上。多行复选项可设 `align="start"` 让指示器靠上，保留标签和说明的阅读顺序。
- 普通分段栏用 `control-track` 底和 3 内边距，选中项以 `control-thumb` 和加粗正文色突出。窄屏可用 `equal` 和短标签，保留完整 `accessibilityLabel`。

### 弹窗与抽屉布局

**设计目标** 由任务范围决定浮层。参考 [HIG 弹出层](https://developer.apple.com/design/human-interface-guidelines/popovers) 与[面板](https://developer.apple.com/design/human-interface-guidelines/sheets)，让用户能看出入口、操作对象和返回位置。单个高频命令直接显示按钮，一组低频命令用菜单，需持续对照主内容时优先并排面板，避免串联多个弹窗。

- **锚定少量选项** `AppPopover` 由 `trigger`、相对位置和内容组成。默认在入口下方居中，`offset` 为 `space.sm`，`margin` 为 `space.md`。桌面[执行选项](desktop/components/SessionSettingsPopover.tsx)在输入区上方展开，用 `placement="top" align="start"`。长篇说明和多步表单不要塞进小浮层。
- **集中完成一项任务** `AppDialog` 适合桌面独立表单或有明确边界的复盘。若仅补充一行说明，留在字段旁或使用 `StatusHint`。不为状态更新单独弹窗。
- **紧凑空间的附属任务** `AppSheet` 可在底部承载短设置，在侧面承载详情。需要长时间阅读或多段导航时优先全屏或独立视图，避免在短抽屉中叠加滚动区。

**场景例外** 手机执行选项改用底部面板，但[手机顶栏的更多操作](desktop/RepositoryWorkbench.tsx)只有少量就近命令，`MobileMoreMenu` 仍用 `AppPopover`，按安全区与可用宽度限宽。不要按平台统一替换所有浮层。

| 场景 | 从外到内 |
| --- | --- |
| 桌面短表单 | `AppDialog` 的 `padding` 控制视口留白 (默认 16)。`cardStyle` 展开 `dialogStyles.form` (内边距 20、组距 16)。标题、说明、标签分别用 `dialogStyles.title`、`description`、`label`，末尾用 `dialogStyles.actions` 右对齐并允许换行 |
| 桌面分区弹窗 | 容器限宽限高，纵向排列 `dialogStyles.header` (最小高 52)、可选分段栏、`AppScroll` 内的 `dialogStyles.body` (组距 12)、操作区。标题和正文已带水平 20 留白，外层不再叠 `form` |
| 手机与紧凑设置 | 显式传 `side="bottom" surface="canvas"`。抓手下放 `AppSheetHeader`，中间 `AppScroll` 配 `layoutSpace.sheetPad`，需要常驻提交时用 `footer`。安全区由一层容器负责，含输入时核对 `avoidKeyboard`，手机底部面板默认关闭该选项 |
| 长篇详情 | 复盘宽屏用居中弹窗，紧凑态用 `side="right" fullScreen surface="canvas"`，保留独立标题和分段栏。桌面临时检查器用 `side="right" surface="card"`，该处覆盖最大宽度为 480 |

**桌面弹窗上下文。** `AppDialog` 给后代提供 `DesktopDialogContext`。常规 `AppInput`、`AppSelect`、`AppNumberInput` 和 `RadioOption` 自动适配字段边框。普通中号 `Action` 用 `dialogStyles.control` (最小高 36、字号 13、圆角 8)。`AppSelect compact` 仍可收至 28，`AppInput` 随字阶和内边距排版。避免用固定高度批量覆盖。

**底部面板。** `AppSheet` 默认从左侧出现，底部面板省略 `surface` 时为卡片底。多张内容卡并列时显式选画布底。底部顶角桌面 18、手机 24。动态内容按需要选 `APP_SHEET_DETENTS.compact`、`medium`、`tall` (62%、72%、78%)，无档位时默认最大高度 86%。`AppSheetHeader` 在桌面左对齐并默认显示关闭按钮，手机居中，默认不附关闭按钮。手机无辅助按钮时最小高 44，有按钮时 52。按需通过 `leading`、`titleLeading`、`trailing` 布置辅助内容。

### 工作台专用布局

- **侧栏** 按 [HIG 侧栏](https://developer.apple.com/design/human-interface-guidelines/sidebars) 保持层级浅、分组名简短。桌面 `RepoSidebar` 用 `bg-sidebar`，按仓库和会话两级缩进，当前行用 `bg-accent`。标题可截断，保留状态点和关键计数。收窄时沿用折叠导航或抽屉，避免再加一级任务树。
- **工具栏** 按[操作范围和频率分组](https://developer.apple.com/design/human-interface-guidelines/toolbars)。导航入口靠前，标题占可收缩区，高频命令靠后，低频命令归入更多。桌面 `RepositoryWorkbench` 使用实色顶栏和 `Toolbar`。手机的检查器和更多入口可共用 `mobile-header-actions-island`。只影响一行的工具留在该行。
- **任务行** 优先展示阶段、耗时、结果和追问入口。长命令和日志留在详情，低频操作收进菜单。
- **候选卡** 会话区保留一个候选处理入口。先排状态与结论，再排分支、摘要、查看改动和主操作。审查建议、冲突列表、错误详情和次要操作放在卡内展开区。检查器的任务记录承载执行与合成记录，避免重复铺设交付卡。
- **输入区** 新需求输入区居中，最大宽 `chatLayout.column` (780)，已有会话靠下。复用 `RepoComposer` 内的 `SkillInput`。`PrismComposerShell` 统一承接焦点、拖拽描边与柔影。桌面用 18 圆角，附件、技能与发送工具在框内，`ComposerSettingsBar` 在框下。手机用 24 圆角，设置栏在框内底行的添加和发送之间，收起时隐藏，宽度不足时发送可另起一行。设置栏按条件显示 `SessionAgentFields` 和 `ExecutionOptionsTrigger`。模型摘要可收缩，避免重复铺设配置胶囊。
- **内容标记** 技能用 `skillBadgeSurface` 和 `lead-ink`，引用用 `hit` 底、`link` 色和等宽路径。附件、选项与任务标签保持紧凑。单色细边和轻投影足以区分输入区，欢迎页保留暖纸留白，不增加极光、霓虹描边或常驻扫光。

## Motion & Micro-Interactions

让位移表达层级关系，悬停保持命中框稳定。状态指示用单色，`EvidenceScanBeam` 只用于单次定位或里程碑提示。共用 `spring.tactile` (控件)、`spring.snappy` (分段与弹出层)、`spring.fluid` (面板与展开)、`spring.gentle` (图表与数值) 及 `motion` 时长令牌。颜色和透明度可用短过渡。减少动态效果时仍要看得见焦点、状态文字和进度。实现与反馈时机见 [INTERACTION.md](INTERACTION.md)。

## 视觉无障碍与验收

以下是按 [HIG 无障碍](https://developer.apple.com/design/human-interface-guidelines/accessibility) 制定的检查目标。共享组件提供部分基础样式，不能据此认定页面已经适配所有系统辅助设置。

| 检查条件 | 应能观察到的结果 |
| --- | --- |
| 浅色、深色与不同滚动背景 | 在实际合成底色上检查正文、说明、占位文字、图标和焦点。普通小字以至少 4.5:1 对比度为目标。也检查选中、悬停和错误状态，不能只测主题原色 |
| 弱化或去掉颜色 | 当前项仍有字重、形状或勾选标记。成功、等待与失败有可读文字或可辨图形，单靠红绿点无法区分的状态需要补充说明 |
| 空状态下收窄窗口或放大文字 | 标题用一句短句说明状态，辅助说明不复述标题。换行后仍能读全内容来源或下一步指引，操作入口不被遮挡 |
| 操作受阻时收起详情 | 无需展开、悬停或等待提示再次出现，就能看清当前状态、已知阻塞原因和关键风险，找到可用的恢复入口 |
| 放大文字、长名称、窄窗口、手机横竖屏 | 主结论和按钮标签完整可读，焦点轮廓不被圆角或滚动区裁切。首末项能移出悬浮栏遮挡，软键盘出现后仍能看清输入和提交区域 |
| 在同一窗口宽度下提交，分别观察成功和失败 | 忙态前后按钮外框大小一致，相邻按钮不移位、不换行。短请求没有一闪而过的加载提示 |
| 慢速首次加载，分批显示图片和正文 | 骨架与对应内容的边缘、行距对齐，图片出现时不推走下方操作 |
| 滚到列表或弹窗中段后刷新，当前条目仍存在 | 内容不先清空，原来在读的条目保持在视口内。弹窗不跳动，指针下的操作目标不变 |
| 平台支持提高对比度或减少透明度时 | 核对相应系统设置下的可读性。必要时改用更实的底面和清晰边界。不要假定 `supportsLiquidGlass()` 同时检测这些偏好 |

## 正反例

下面是桌面设置卡的最小结构。按照 [SystemPanel](desktop/SystemPanel.tsx) 分组，样式类控制间距，文字预设负责字号和颜色。把 `checked` 和 `onChange` 接到页面已有的设置状态。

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
| 桌面复盘的窄窗口布局 | 保留标题、分段栏和内容顺序，按 `compact` 改用右侧全屏面板 | 缩小全部字号，或让浮层挡住标题与关闭按钮 |
| 复盘增加一项指标 | 沿用 `MetricCard`，说明用 `captionClass`，数值用 `tabular`，明细放次级区 | 新增彩色大标题、独立阴影和多层同色卡片 |
| 运行环境切换目标机器 | 该页有 2 到 3 台时用分段，超过 3 台用 `AppSelect compact` | 把该数字当全局阈值，或靠缩小字号塞下任意数量的标签 |
| 搜索框与常规表单 | 侧栏搜索由图标、`AppInput variant="plain"`、清除按钮共用一个边框。独立表单字段沿用默认外框 | 在复合搜索框里再画输入边，或把配对页的自定义 `fieldClass` 套到所有字段 |
| 手机投递面板 | 主提交放 `footer`，卡内辅助动作用 `tonal`、`secondary` 或 `ghost` | 每行都用实心全宽主按钮，或让长列表把主提交挤出视口 |
| 手机配对 | 取景框用 24 圆角，六位核对码分两组显示，使用 `pairingCodeType` | 把核对码的 36 字号用于普通计数和页面标题 |

## 参考实现索引

| 要做的界面 | 先看实现及调用处 |
| --- | --- |
| 核实组件参数和视觉变体 | [按钮与行内操作](shared/ui/Button.tsx)、[图标](shared/ui/Icon.tsx)、[字段、页签与进度](shared/ui/Primitives.tsx)、[菜单与浮层](shared/ui/Menu.tsx)、[弹窗与抽屉](shared/ui/Dialog.tsx)、[确认宿主](shared/ui/ConfirmDialog.tsx)、[输入外框](shared/ui/Prism.tsx) |
| 桌面壳层、侧栏和视口变化 | [WorkbenchApp](desktop/WorkbenchApp.tsx) 的 `canDockInspector` 与 `settingsContent`、[RepositoryWorkbench](desktop/RepositoryWorkbench.tsx) 的顶栏和抽屉、[RepoSidebar](desktop/components/RepoSidebar.tsx) 的 `sidebarListRowClass` 与 `reqStatusTone` |
| 会话、工具行与候选交付 | [CoordinatorPanel](desktop/CoordinatorPanel.tsx) 的卡片位置、[WorkbenchUI](desktop/WorkbenchUI.tsx) 的消息气泡、[CandidateCard](desktop/components/CandidateCard.tsx) 的 `cardSurfaceStyle` 和 [CandidateReview](desktop/components/CandidateReview.tsx) 的内嵌建议 |
| 输入与配置 | [RepoComposer](desktop/components/RepoComposer.tsx) 的两端布局、[ComposerSettingsBar](desktop/components/ComposerSettingsBar.tsx) 的显示条件、[SessionAgentFields](desktop/components/SessionAgentFields.tsx) 与 [ExecutionOptionsTrigger](desktop/components/SessionSettingsPopover.tsx) 的浮层选择 |
| 桌面表单、设置与复盘 | [RepoDialogs](desktop/components/RepoDialogs.tsx) 的添加仓库表单、[SystemPanel](desktop/SystemPanel.tsx) 的机器选择与分组、[RemotePanel](desktop/RemotePanel.tsx) 的辅助配置、[RetrospectiveDialog](desktop/components/RetrospectiveDialog.tsx) 的 `cardClass`、`nestedItemClass` 和概览、命令热点两页签 |
| 手机整页与底部面板 | [MobileShell](mobile/MobileShell.tsx) 调用的 [PairingView](mobile/PairingView.tsx) 展示安全区、取景框和设备行。[Workspace](mobile/Workspace.tsx) 调用的 [PeerHandoffSheet](mobile/PeerHandoffSheet.tsx) 展示等宽分段、单选列表、开关与固定提交栏 |
