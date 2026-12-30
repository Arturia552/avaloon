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

**Creative North Star: "暖纸极简工程台 (Warm Paper Minimalist Atelier)"**

桌面端与 iOS / Android 移动端完全统一为一套「暖纸极简工程台」视觉体系：浅色采用暖米白画布、暖浅灰侧栏与纯白卡片，深色采用低眩光暖炭黑底面，辅以低饱和黛青作为唯一品牌强调与主操作色；全端共享 7 档 `typeScale` 字阶、4px 步进 `space` / `layoutSpace` 间距网格、光学极光减法、iOS 26 原生液态玻璃以及四档速度连续弹簧动力学。

用户从左侧选定机器、仓库和需求，在中间与协调员对话并推进计划，在右侧检查器或全屏 Diff 中核对任务记录、代码改动、仓库源码与引用返修。界面以安静的暖纸留白、清晰的图文层次、渐进式信息披露与克制的单色微动效承载长时间高密度研发：后台自动推进状态使用沉稳低饱和黛青（`primary`），而将高注意力的琥珀色（`warning`）与红褐色（`danger`）严格收敛在人工阻塞待决策、警告与错误冲突态。

- 侧栏保留多机与仓库位置，会话保留问题、思考、计划与紧凑里程碑交付的时间顺序。
- 协调员发言沿正文边线排版，用户发言采用靠右的淡青暖白渐变气泡。
- 桌面保持三栏紧凑白卡与 1px 暖灰细描边，右侧统一三页签检查器（`任务记录 / 代码改动 / 源码`）在不遮挡对话的前提下承载任务记录、代码改动审查与源码微编辑；移动端在暖纸画布与 `surface="canvas"` 底部 Sheet 上托起 20px 圆角无边框纯白浮卡与 iOS 26 液态玻璃浮岛。
- 任务行先给出状态、阶段、耗时与显式追问入口，任务详情、命令输出、已替换任务、候选合成记录与代码差异在检查器内展开；候选处理卡片仅在会话区展示，默认收起状态摘要与主操作，非阻塞 AI 审查勾选项、冲突清单、交付错误详情与次要操作在卡片内按需就地展开。

## Colors

全端仅维护单一主题源文件 `shared/theme.json`（浅色与深色双主题），由 `nsh.json`（`shared/theme.json`）与 `mobile/nsh.json`（`../shared/theme.json`）共同引用，不再拆分平台独立主题文件。页首色值为浅色基准，运行时由 NSH 按系统外观自动切换。

| 角色 | 浅色基准 | 深色基准 | 在界面上的用法 |
| --- | --- | --- | --- |
| 黛青主色与操作 | `action` `#2f6b70` / `hover` `#275b5f` / `active` `#1f4b4f`（配 `#ffffff`）；`primary` `#2f6b70`；`action-soft` `#e3efef`（配 `#24555a`） | `action` `#33767b` / `hover` `#387e83` / `active` `#2a6368`（配 `#ffffff`）；`primary` `#72b7bb`（配 `#111616`）；`action-soft` `#1d3133`（配 `#7fc2c6`） | 实心主按钮使用 `action` 三档黛青与白字；轻主按钮（`tonal`）使用 `action-soft` 三档浅青底与黛青字。`primary` 用于开关选中轨、复选/单选指示器、下划线页签、聚焦边框，以及无需人工介入的后台执行/排队进度与 `StatusDot` 黛青呼吸点。 |
| 暖纸与暖炭黑中性面 | `background` `#f6f5f1`、`sidebar` `#f0efe9`、`surface-subtle` `#f1f0eb`、`card` / `popover` `#ffffff`、`secondary` `#e9e8e1`、`muted` `#e4e3db`、`accent` `#dfeae9` | `background` `#141514`、`sidebar` / `surface-subtle` `#191b1a`、`card` `#1f2221`、`popover` `#252927`、`secondary` / `surface-elevated` `#262a28`、`muted` `#2a2e2c`、`accent` `#223132` | `background`（`canvas`）承载主会话与移动端 `surface="canvas"` 底部 Sheet，`sidebar`（`rail`）标出导航区，`card`（`paper`）托起纯白卡片与输入面，`accent`（`selected`）标记当前选中项。 |
| 墨色文字与边界线 | `foreground` `#1e201f`、`muted-foreground` `#5a605d`、`border` `#e3e2db`、`input` `#8c8e86`、`dialog-field` `#868880` | `foreground` `#ecebe6`、`muted-foreground` `#9a9e9a`、`border` `#2c302e`、`input` `#676d69`、`dialog-field` `#676d69` | `foreground` 与 `muted-foreground` 负责正文与次要信息；`border` 用于桌面卡片 1px 细描边与列表分隔线；`input`（浅 `#8c8e86` / 深 `#676d69`）与桌面弹窗专用 `dialog-field`（浅 `#868880` / 深 `#676d69`）均经过调优，保证浅深双主题下的输入框与表单控件描边达到 WCAG 3:1 以上非文本对比度。 |
| 角色、技能与气泡 | `user-bubble` `#e5eeed`（渐变 `#e9f0ef -> #e1eae9`）；`lead-avatar` `#e2eeee` / `lead-ink` `#24555a`；`task-avatar` `#e3efe8` / `task-ink` `#23654d` | `user-bubble` `#1e2c2d`（渐变 `#223233 -> #1c292a`）；`lead-avatar` `#1d3133` / `lead-ink` `#7fc2c6`；`task-avatar` `#1b2f27` / `task-ink` `#73be9c` | 浅黛青底与黛青字用于协调员头像及已选技能胶囊（`tint-accent` / `lead-ink`），浅松绿底与松绿字用于子任务头像；用户气泡采用极轻斜向渐变。角色旁保留名称。 |
| 海蓝引用与焦点 | `link` `#275f78` / `link-hover` `#1d495d`、`hit` `#e2eef1`、`ring` `#2f6b70` | `link` `#79b8cf` / `link-hover` `#9bcce0`、`hit` `#1d3038`、`ring` `#6eb5ba` | 可跳转代码引用与行内链接使用 `link`，命中行与代码引用芯片使用 `hit`；键盘焦点轮廓与输入框聚焦边统一使用 `ring` 黛青。 |
| 松绿、琥珀与红褐 | 文字：`success` `#23654d`、`warning` `#88551f`、`destructive` `#a83b32`；色点：`dot-success` `#2e8564`、`dot-warning` `#bf7a26`、`dot-danger` `#c24c40` | 文字：`success` `#63bd96`、`warning` `#d9a459`、`destructive` `#e28479`；色点：`dot-success` `#57b38c`、`dot-warning` `#d49a4c`、`dot-danger` `#d46e63` | 状态文字与色点分色以兼顾文本对比度与圆点辨识度：后台自动运行与排队用黛青 `primary`（草稿讨论用 `lead`），人工阻塞待决策与跳过验证警告用琥珀 `warning`，完成与待合并用松绿 `success`，失败与冲突用红褐 `danger`；常规就绪、已同步或归档状态用静默中性灰。 |

**状态色语义解耦与克制着色规则。** 状态点旁始终配可读阶段或结果文字，严格区分「AI 后台推进」与「等待用户决策」，杜绝用琥珀警告色渲染正常后台运行态：
- **后台活动与排队（`primary` 低饱和黛青呼吸/涟漪/静态点，无需用户操作）**：`running`（执行中）、`planning`（规划中）、`building`（处理/验证候选中）、`reports_ready`（汇总报告中）、`delivering`（交付中）、`deleting`（清理中）、`handing_off`（跨机迁移中）以及 `queued` / `waiting`（后台排队等待执行）；草稿讨论进行中（`draft`）使用 `lead` 黛青静态点。
- **人工阻塞待决策（`warning` 琥珀涟漪/静态点，需用户确认或拍板）**：计划就绪待批准（`ready`）、澄清问题待回答或讨论摘要待确认（`awaitingAnswer` / `awaitingConfirmation`）、人工暂停（`paused`）以及开启跳过验证的风险标记。
- **完成与待合并（`success` 松绿静态点）**：候选验证通过待合并（`artifact_ready`，「候选已就绪」；内置顾问式 AI `candidateReview` 运行中或给出未提交建议时仍保持松绿就绪态与主交付操作可用，绝不切为琥珀阻塞警告）、已完成（`completed`）及操作成功反馈。
- **失败与冲突（`danger` 红褐静态点）**：执行失败（`failed` / `inspect`）、整合冲突（`integration_conflict`）、交付中断（`delivery_interrupted`）及网络连接中断。
- **常规健康与归档（`muted` 静默中性灰或无色点）**：已合并/已应用（仅历史 `applied` 会话）/已停止/已迁移归档态、代理引擎与引擎额度的「已就绪」、桌面顶栏在线正常态的「已同步」（去除绿色色点）、分支短签、个人配对设备标识（`自有 PC` / `本人手机`）、线路徽标（`直连` / `隧道`）与待办计数一律收敛为静默中性文字或浅灰底。

## Typography

中文界面沿用平台无衬线字体。全端统一从 `shared/ui/tokens.ts` 的 `typeScale`（对象样式）与 `typeClass`（Tailwind 工具类，不含颜色类以便组合 `text-foreground` / `text-muted-foreground`）读取 7 档字阶，并按 `platform.desktop` 自动区分桌面与移动端尺寸。以下数值均为 NSH 逻辑单位。

| 档位 | 桌面（字号 / 行高 / 字重） | 手机（字号 / 行高 / 字重） | `typeClass`（桌面 / 手机） | 派生预设与适用场景 |
| --- | --- | --- | --- | --- |
| `display` | 20 / 28，600 | 22 / 30，600 | `text-[20px] leading-[28px] font-semibold` / `text-[22px] leading-[30px] font-semibold` | 空态主标题、页面主标题 |
| `title` | 15 / 22，600 | 17 / 24，600 | `text-[15px] leading-[22px] font-semibold` / `text-[17px] leading-[24px] font-semibold` | 会话标题、弹窗与抽屉顶栏（`chatType.title`、`dialogStyles.title`） |
| `heading` | 14 / 20，600 | 15 / 22，600 | `text-sm leading-5 font-semibold` / `text-[15px] leading-[22px] font-semibold` | 分区标题、卡片标题（`headingClass`） |
| `body` | 14 / 22，400 | 16 / 24，400 | `text-sm leading-[22px]` / `text-base leading-6` | 对话正文、卡片正文（`chatType.body`） |
| `label` | 13 / 18，500 | 14 / 20，500 | `text-[13px] leading-[18px] font-medium` / `text-sm leading-5 font-medium` | 字段标签、列表主行（`dialogStyles.label`；发言人 `chatType.role` 在此基础上取 600 字重） |
| `caption` | 12 / 16，400 | 12 / 16，400 | `text-xs leading-4` | 时间、计数、辅助说明（`chatType.meta`、`dialogStyles.description`、`captionClass`） |
| `micro` | 11 / 16，400 | 12 / 16，400 | `text-[11px] leading-4` / `text-xs leading-4` | 桌面紧凑徽章、分支短签与角标；移动端抬升至 12 / 16 消除 11px 小字 |
| `pairingCodeType`（特例） | 36 / 48，600 | 36 / 48，600 | 内联样式 `pairingCodeType` | 手机配对 6 位核对码，搭配 `codeFont`、`tabular` 与字距 `2`，按两组三位显示 |

按钮文字按控件尺寸分级（`controlMetrics` / `mobileControlMetrics`）：

| 按钮分级 | 桌面字号 / 字重 | 手机字号 / 字重 |
| --- | --- | --- |
| 按钮 L1（`lg`） | 13，600 | 15，600 |
| 按钮 L2（`md`） | 12，600 | 13，600 |
| 按钮 L3（`sm` / `compact`） | 11，500-600 | 12，500-600 |

移动端按钮字号按 L1 15、L2 13、L3 12 分级；行内紧凑胶囊（`compact`）、`micro` 字阶与移动端终端快捷键栏（`TerminalKeyBar`）长标签同步升至 12，全端移动端消除 11px 小字。既有 `chatType`、`dialogStyles`、`headingClass`、`captionClass` 均由 `typeScale` / `typeClass` 派生，不再单独维护散落数值。

**代码字规则。** 文件路径、命令、分支短 SHA 和配对码使用平台等宽字体（`codeFontFamily`）：Windows 使用 Consolas，iOS 使用 Menlo，Android 使用 monospace。耗时、行号、额度百分比与变更计数统一使用 `tabular-nums` 等宽数字。

## Spacing & Layout

### 4px 间距令牌（`space`）

容器留白、块间距与控件组距统一基于 `shared/ui/tokens.ts` 导出的 4px 步进常量 `space`；`chatLayout` 与 `dialogStyles` 的间距数值均由此派生，避免引入 `gap-2.5`、`gap-3.5`、`px-3.5`、`py-2.5` 等半格散值。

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

面板、卡片、列表行与底部抽屉直接复用 `shared/ui/tokens.ts` 的 `layoutSpace` 工具类常量，按桌面紧凑 / 手机舒展区分容器密度：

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

- **桌面壳层。** 窗口最小尺寸 380 x 420、默认 1180 x 780；隐藏式原生标题栏高 36（`bg-sidebar`），侧栏和会话顶栏最小高度均为 52（`chatLayout.toolbar`）。默认字号下，侧栏初始宽度取窗口的 22%，限制在 224 到 304，可拖宽至 360，折叠后为 56 的图标轨。分栏手柄在悬停或拖动时显现。
- **会话。** 已有消息的正文和输入区随可用宽度伸缩；居中的新需求输入区最大宽 780。宽屏水平留白在 16 到 32（`space.lg` 至 `space.gutter`）间调整。28 的头像与 12（`space.md`）的间隔给出 40 的正文缩进，问题、计划与任务卡沿这条线排列。发言组间距通常为 20（`space.xl`），紧凑态为 18。
- **紧凑布局。** 窗口窄于 `max(760, railMin + threadMin + 40)` 时切换为导航抽屉；系统字号放大时随 `textScale()` 自动提高阈值。紧凑态正文边距为 14，内联卡片缩进归零，输入区边距为 12。
- **检查器停靠条件。** 由 `desktop/WorkbenchApp.tsx` 的 `canDockInspector()` 按实际剩余宽度判定：仅在非移动端、非紧凑态，且扣除当前侧栏宽度、检查器宽度（默认 `440 * scale`，范围 `320` 至 `620 * scale`）与 16pt 分栏手柄宽度后，中栏剩余宽度不小于 `max(threadMin, 420 * scale)` 时允许右侧停靠；空间不足自动转为抽屉，杜绝挤压中栏。停靠侧栏检查器顶栏高 52（`bg-sidebar`），宽屏展开审查顶栏高 44（`chatLayout.inspectorHeader`，`bg-card`），窄桌面右侧抽屉（`AppSheet side="right" surface="card"`）最大宽度放宽至 480、顶栏高 52，移动端检查器占满屏幕并采用顶部悬浮玻璃岛。
- **代码审查。** 展开宽屏审查后，248 宽的文件清单（`bg-sidebar/50 border-r border-border`）与统一格式 Diff 并排，输入区留在下方。停靠或手机形态通过文件选择器定位（移动端打开 `surface="canvas"` 底部 Sheet）；文件名优先，目录可截断，增删计数保留。
- **手机工作台。** 侧栏、会话和检查器通过 `MobileEdgeDrawer`（配 `MobileStageDepth` 景深缩放）按需切换。根容器严格避开系统安全区与软键盘高度（`env(keyboard-inset-height)`）。桌面宽屏设置用居中 `AppDialog`；紧凑态/窄桌面与移动端设置、应用设置、引擎额度、发布与队列、跨机迁移/投递、模型与代理设置、执行选项、移动端 Diff 文件清单以及紧凑态讨论详情/摘要等全部底部 Sheet 统一使用 `AppSheet side="bottom" surface="canvas"`；紧凑态复盘使用 `AppSheet side="right" fullScreen surface="canvas"`。触控控件按平台取 iOS 44 / Android 48 目标尺寸，紧凑操作通过 `hitSlop` 补足热区。

## Elevation & Depth

界面层次依托暖纸与暖炭黑的明度阶梯、1px 暖灰细描边（桌面）与低透明度暖灰弥散投影建立，而非厚重黑影或高饱和光效。以下是 `shared/ui/tokens.ts` 的阴影与材质规格，颜色取自当前主题的 `shadow-*` 与 `surface-*` 令牌：

| 层次 | 桌面几何与叠加 | 手机几何 | 使用位置 |
| --- | --- | --- | --- |
| 极轻弥散（`diffusedShadow('subtle')`） | - | `0 1px 4px`（浅 `0.04` / 深 `0.18`） | 移动端次级卡片（`tone="muted"`）、错误提示卡、分段玻璃选中块、iOS 26 Sheet 玻璃顶栏按钮 |
| 轻投影（`softShadow` / `diffusedShadow('card')`） | `0 2px 12px`（浅 `0.055` / 深 `0.22`）+ `0 0 1px` 细轮廓（`surface-hairline`） | `0 2px 10px`（浅 `0.045` / 深 `0.20`） | 桌面内联问题卡/交付卡/胶囊控件、移动端 20px 默认白卡与非 Liquid Glass Sheet 按钮 |
| 浮岛投影（`diffusedShadow('island')`） | - | `0 2px 12px`（浅 `0.055` / 深 `0.22`） | 移动端悬浮顶栏岛、玻璃分段器与悬浮操作胶囊 |
| 浮层（`elevatedShadow`） | `0 8px 24px`（浅 `0.08` / 深 `0.34`）+ `0 1px 4px`（浅 `0.04` / 深 `0.18`） | `0 4px 14px`（`shadow-elevated`） | 弹出菜单、选择浮层、Popover、Toast（桌面补 `1px surfaceHairline` 细边；移动端无边框并动态避让安全区与悬浮顶栏）、底部/侧边 Sheet |
| 模态层（`dialogShadow`） | `0 12px 32px`（浅 `0.11` / 深 `0.42`）+ `0 2px 8px`（浅 `0.045` / 深 `0.20`），外加顶部 1px 内高光与 `surface-hairline-strong` 描边 | `0 8px 20px`（`shadow-dialog`） | 居中弹窗（`AppDialog`），底层叠加 `dialog-scrim`（桌面浅 34% / 深 64%）或 `scrim`（移动浅 26% / 深 56%） |

### 光学极光减法与停靠面收敛

- **画布/输入区零背景着色器与局部猫灵光晕隔离**：`shared/ui/Prism.tsx` 彻底移除 `emptyAuraWgsl` / `composerPrismWgsl` 着色器及全部历史极光兼容导出（`PrismaticAuraBackdrop`、`createAuraPointer`、`PRISM_SHADER_RENDER_SCALE`、`createShaderFallback`、`auraFallbackStyle`、`composerFallbackBorderStyle`），仅保留 `PrismComposerShell` 与 `EvidenceScanBeam`；`shared/theme.json` 与 `shared/ui/tokens.ts` 同步清理零引用光晕与光学玻璃表面导出。新需求与空仓欢迎页保持干净暖纸画布。唯一保留的 WGSL 着色器严格限定在共生猫灵 `128x128` 精灵底层的局部光晕组件 `shared/ui/PetAuroraShader.tsx`（`renderScale: 0.75`，同时受 `shadersAvailable()`、`!reduceMotion()`、`isMotionLifecycleActive()`（或桌面悬浮窗 `allowBackground`）与 `isMotionActive()` 门控，不可用或减少动态时自动降级为克制 2D Canvas 环晕）。
- **输入栏克制承托（`PrismComposerShell`）**：无论居中的新需求输入栏还是底部悬浮输入栏（`floatingComposerSurface`），空闲态均保留 1px `input`（浅 `#8c8e86` / 深 `#676d69`）细边与外层 `softShadow()`（悬浮态为 `0 3px 14px` 轻投影）；聚焦激活时（移动端仅软键盘弹起时）内层切为透明边，由外层 `PrismComposerShell` 切为 1px 低饱和黛青描边（`primary` 浅 28% / 深 34%）与 `0 4px 16px` 柔影；拖拽附件时切为 1px `ring` 聚焦描边（浅 48% / 深 58%），过渡时长 180ms `easeOutCurve`（受 `reduceMotion()` 门控）。
- **停靠检查器、实色桌面顶栏与跨平台渐隐回退**：停靠检查器使用干净 `bg-background border-l border-border`，宽屏审查为 `bg-card border border-border rounded-[14px]`，窄桌面抽屉为 `bg-card`（`maxWidth: 480`）。桌面会话顶栏采用实色 `bg-background border-b border-border/60`（高 `52pt`，`chatLayout.toolbar`）与侧栏顶栏齐平，不使用悬浮顶栏模糊遮罩。底部悬浮输入栏渐隐底衬（`floatingBottomBackdropSurface`）以及移动端悬浮顶栏/抽屉边缘遮罩（`mobileHeaderBackdropSurface` / `mobileGlassEdgeMask`）按 `supportsBackdropMask()` 分流：仅在原生支持干净遮罩模糊的 iOS 与 macOS 上启用 `backdropFilter: blur(8px | 10px)` 配 Alpha `maskImage` 羽化；在 **Windows 桌面、Linux 与 Android** 上不启用 `backdropFilter` 或 `maskImage`，统一采用多段 `canvas` / `rail` 纯画布透明度渐变无缝融入背景。

### iOS 26 液态玻璃（Liquid Glass）与跨平台回退

- 通过 `supportsLiquidGlass()` 自动识别 `platform.os === 'ios'` 且系统主版本 `>= 26`（或平台显式支持标记）的设备。
- 支持设备上，`mobileHeaderIslandSurface`、`mobileGlassIslandSurface`、`mobileGlassCardSurface`、`mobileSheetActionSurface` 与移动端 `floatingComposerSurface` 原生注入 `glassEffect: 'regular' | 'clear'` 与语义 `glassTintColor`（`glass-tint` / `glass-tint-selected`），叠加极轻高光描边（`glass-border`）与弥散阴影。
- 在 Android 与非 Liquid Glass 的 iOS 设备上，自动回退为高透光暖白/暖炭黑纵向微渐变表面 + `1px` 细描边 + `diffusedShadow`，保证视觉层级与可读性一致。

## Shapes

圆角按 `shared/ui/tokens.ts` 的 `radius` 与移动端浮卡规范分层使用：

| 层次 | 圆角（pt） | 使用位置 |
| --- | --- | --- |
| `radius.sm` / `control` | 6 / 7 | 紧凑按钮、行内徽章、标准桌面按钮与紧凑胶囊 |
| `radius.md` | 8 | 导航行、表单输入框、桌面弹窗按钮、移动端 L2 按钮 |
| `radius.sheet` | 10 | 桌面内联主卡片、设置分区白卡、工作区与复盘白卡、移动端 L1 按钮、文件选择项 |
| `radius.popup` / `composerInner` | 12 | 弹出菜单、Popover、Toast、代码引用芯片、输入框内嵌控件 |
| `radius.dialog` | 14 | 桌面居中弹窗、宽屏审查容器、移动端内嵌子卡（错误/审查/任务节点/复盘列表子项） |
| `radius.bubble` | 16 | 用户气泡（右下角收为 5，最大宽度 76%）、移动端会话计划头/任务行/错误横幅 |
| `radius.composer` | 18 | 桌面输入栏、桌面侧边/底部 Sheet 顶圆角 |
| 移动端浮卡默认 | 20 | `mobileMinimalCardSurface()` 默认无边框纯白浮卡（设置卡、额度卡、候选交付卡、问题卡、侧栏仓库分组卡、复盘外层卡、底部 Sheet 浮卡、空态卡） |
| `radius.composerPill` / 移动 Sheet | 24 | 移动端胶囊输入栏、移动端 `AppSheet` 底部抽屉顶圆角（`rounded-t-[24px]`）、移动端菜单（`menuSurface`）顶圆角、手机配对取景/核对框 |

桌面端卡片在暖纸画布上保持 `1px border-border` 细描边，使三栏与高密度面板边界清晰可辨；移动端 `mobileMinimalCardSurface()` 在浅色暖米白画布上为**无边框纯白浮卡**（仅靠纯白与 `#f6f5f1` 的明度差与 `diffusedShadow('card')` 分层），深色模式下补充 9% 透明度的 `1px surface-hairline` 极细轮廓以维持深炭面层次。所有交互控件键盘焦点统一为 `focusRingClass`（2px 黛青轮廓，向外偏移 1px）。

## Components

### 认知负荷与信息密度预算（Cognitive-Load & Density Budgets）

为避免长时间多代理协作中「主对话流默认堆叠多层详情、浏览源码遮挡对话、首屏暴露低频配置」引发的认知超载，全端严格执行以下分层密度预算：

- **会话区唯一候选处理入口（`CandidateCard` 默认收起 + 就地展开）与检查器「任务记录」职责分工**：
  - **会话区 `CandidateCard`（唯一候选处理入口）**：候选处理卡片仅在会话区时间线展示，桌面端与移动端复用一致的共享组件逻辑并适配各自布局，不再在检查器重复渲染或维护检查器版分支及参数。默认收起为单层精简卡片，展示语义状态点与结论/阶段标题（`artifact_ready` 保持松绿「候选已就绪」）、分支短 SHA（`BranchShaPill`）与跳过验证徽标、单行状态摘要或提示（如非阻塞 AI 审查运行态/建议计数、自动解决冲突、工作区状态引导或交付错误摘要）、「查看改动」入口（继续打开检查器「代码改动」或宽屏差异界面）以及按现有条件保持可用的主操作（合并到分支、重试验证、核对并恢复、继续处理候选、重试解决冲突或停止整合）。目标工作区有未提交改动时，禁用「合并到分支」，提示用户处理本地改动后刷新工作区。
  - **卡片内按需就地展开详情与次要操作**：卡片内提供就地展开/收起入口，按需展开完整详情与次要操作，无需跳转检查器；展开后承载非阻塞顾问式 AI 审查面板（`CandidateReview`，支持逐条勾选建议并点击「提交所选问题」派发协调员返修，始终不锁定候选或阻塞交付）、自动解决冲突与交付冲突文件清单（点击文件直达对应 Diff）、可展开的交付错误日志详情、工作区状态引导与「刷新工作区」、次要候选操作（验证、简化改动、手动发起 AI 审查等）以及桌面端跨机操作（「迁移会话到其他 PC」与「仅投递补丁到其他 PC」）。
  - **检查器「任务记录」（`RepoInspectorTasks`）**：不渲染候选处理卡片及其专属展示逻辑，专注承载执行任务列表、二级任务详情（交付说明、改动文件与可折叠命令输出）、已替换任务折叠区以及候选合成记录（展示合成步骤、验证耗时与失败信息，保持现有折叠行为），并按执行任务与合成记录判定空状态以避免空白区域。
- **统一三页签检查器、对话可见性与统一 `"引用到对话"` 代码反馈（`RepoInspector`：`任务记录 / 代码改动 / 源码`）**：
  - 检查器统一提供 `任务记录 / 代码改动 / 源码` 三页签分段导航。通过桌面顶栏「更多操作」中的「浏览源码」、命令面板或检查器内切至 `源码` 页签，宽屏桌面下与左侧协调员对话并排停靠，始终保持对话上下文可见，不再以整屏视图遮挡聊天流。
  - 全端代码反馈统一收敛为 `"引用到对话"` 行号范围芯片与桌面源码直接微编辑（不设 PR 式行内批次批注或通过/需修改审批面板）：在 `代码改动`（Diff）中划选代码行或点击修改块引用按钮（浮现「引用所选行」工具条），或在 `源码`（`SourceReader`，已废除孤立单轮源码问答面板）中划选代码行点击「引用到对话 Lx-Ly」，均统一生成海蓝代码引用芯片（`codeRefs`）挂入主输入栏（`RepoComposer`）交由主协调员处理；桌面端在非活跃执行态下可在 `源码` 页签切换轻量「编辑 / 保存」（`Mod+S`），对存在候选 worktree 的需求自动生成修订提交并刷新待验证状态，或直接写入工作区。
- **侧栏、顶栏、任务行与输入栏的渐进式披露**：
  - **侧栏顶部 PC 切换与两层会话树（`RepoSidebar`）**：多 PC 联邦模式使用顶部紧凑 PC 切换条（展示线路徽标与运行数）配合下方两层「仓库 -> 会话」树，消除三层嵌套缩进挤压标题；各仓库下按状态分组顺序（`待你决定`、`进行中`、`排队`、`最近`）直接展示全部会话。
  - **桌面端与 App 端顶栏降噪及任务行显式追问**：桌面宽屏顶栏保留 `仓库记忆`（含待审角标）、`终端`、`RemoteStatusPill`、`更多操作`（收纳低频的 `浏览源码` 与满足条件时的 `复盘`，仍可通过检查器 `源码` 页签与命令面板 `CommandPaletteDialog` 直达）与 `检查器`（含关注点）；窄桌面保持一致结构（`RemoteStatusPill`、`仓库记忆`、`更多操作` 含浏览源码/终端/复盘、`检查器`）。App 端顶栏移除 `MobileMoreMenu` 中的 `模型与代理`、`检查器` 及底部独立隐藏触发 `SessionAgentFields`，将 `检查器`（携带 `inspectorAttentionDot()` 关注点）直出至顶栏右侧，与 `更多` 组成双按钮液态玻璃胶囊岛（`mobile-header-actions-island`）；`MobileMoreMenu` 仅保留 `仓库记忆`、`终端`、`跨机迁移 / 投递`，且 `mobileMoreDot` 不再重复计入检查器关注点。任务行提供显式可发现的「追问此任务」按钮填充草稿目标，不再仅隐藏于长按手势。
  - **纯输入卡片、框外极简 3 项无边框轻底栏与移动端芯片收纳（`RepoComposer` / `ComposerSettingsBar`）**：桌面与移动端输入区收敛为纯输入卡片（桌面框内仅留附件、技能与发送/停止控件；App 端加号菜单仅留添加文件、插入技能、选择子任务），移除旧版框内 `SessionSettingsPopover` 齿轮弹窗、代理胶囊以及重复的原生对话横条（`session-read-only`）与跳过验证警告芯片（`composer-skip-verification-tag` / `composer-verification-status`）。会话级控制统一外移至 `PrismComposerShell` 框外正下方暖纸底面的无边框轻底栏（`ComposerSettingsBar`），新旧会话视觉一致，固定最多 3 项（`模型与代理`、`原生对话` 一键直切、`执行选项` 状态透出与弹层/抽屉），App 端 3 项单行容纳零裁切且软键盘弹出时保持贴合框下显示。移动端软键盘弹起且存在已选选项、代码引用、附件、定向任务或前置技能芯片时，框内芯片区自动折叠为单行摘要条（点击按需展开且受限高滚动容器约束），避免挤占中部对话阅读区。
- **远程访问首屏聚焦、局域网直连默认与自动识别个人设备 SAS 配对卡（`RemotePanel`）**：
  - 网络层默认采用**零域名局域网直连**（仅枚举标准非回环局域网 IPv4 自动发现「局域网内的 PC」/「附近的 PC」，不依赖第三方虚拟组网），跨网场景按需启用桌面端内置本地 Tunnel 入口（`127.0.0.1:8787` + 托管 `cloudflared`）。
  - **自动识别个人设备 SAS 配对审批卡**：入站 6 位 SAS 核对审批卡（`pairing-approval-card`）自动根据握手设备类型识别并在卡片头部展示简洁中性徽标（`自有 PC` 或 `本人手机`），人工核对 6 位码一致即可一键授权，无设备类型三选一 Tab，亦无角色单选、仓库白名单复选框或授权有效期限表单。
  - `RemotePanel` 首屏聚焦远程访问状态与启停卡、配对与自动识别 SAS 授权卡、局域网 PC 快捷配对及已授权个人设备/已配对自有 PC 概览；低频配置（无待确认出站请求时的手动口令粘贴、开机自启与防自动睡眠后台开关、可选 Cloudflare Tunnel 域名/Token 与自定义 `cloudflared` 路径/端口）统一折叠入高级网络与后台运行子面板（有待核对出站连接时自动展开）。

### 桌面三栏紧凑白卡与面板层级

- **仓库与个人多 PC 侧栏（`RepoSidebar`）**：使用 `bg-sidebar`（`#f0efe9` / `#191b1a`）铺底。仓库行从左至右排布展开标记、图标、仓库名、分支与新建需求入口；需求行以语义状态点起头（人工待决策琥珀 `warning`、后台运行/排队黛青 `primary`、待合并松绿 `success`、草稿 `lead`、异常红褐 `danger`），标题单行省略，状态居右，选中行使用低饱和浅青 `bg-accent`（`#dfeae9` / `#223132`）。跨机待办收纳入 `rounded-[10px] bg-card border border-border` 紧凑白卡；待办计数与 `直连` / `隧道` / `离线只读` 线路徽标均收敛为 `bg-muted/80` 或 `bg-card border border-border/70` 中性胶囊。底部整合引擎额度入口（`SidebarQuotaSection`）与设置入口，不插入尚未发送的伪需求占位行。
- **会话工作区与内联白卡（`CoordinatorPanel`、`CandidateCard`、`CandidateReview`）**：桌面端问题卡、计划项、候选处理卡、计划卡头、子任务看板头部与执行任务行统一采用 `rounded-[10px]`（`radius.sheet`）圆角；主卡片采用纯白紧凑卡片（`bg-card border border-border`，`p-3` / `layoutSpace.cardPadDesktop`，关键决策卡辅以 `softShadow()`）；计划卡头、子任务看板头部、会话区候选卡片展开区内的顾问式 AI 审查建议（`CandidateReview`）以及检查器内嵌命令日志/候选合成记录等辅助区块使用 `bg-sidebar/55 border border-border/70` 轻度退后。执行任务行常态贴底并配显式追问入口，运行行切白卡描边，失败行使用极轻 `bg-destructive/[0.06]`。错误卡片采用 `bg-destructive/10` 叠加 `1px tintDangerBorder`。
- **引擎额度、运行环境与远程访问（`QuotaPanel`、`SystemPanel`、`RemotePanel`）**：桌面端在 `surface-subtle` 容器上以 `rounded-[10px] border border-border bg-card` 紧凑白卡分组；白卡内的次级子区块（如 `RemotePanel` 入站配对设备信息区与高级网络/后台运行折叠子面板）使用 `rounded-lg bg-sidebar/55 border border-border/70` 退后底面以消除白卡嵌套。代理引擎与额度提供方在正常就绪态去除绿色胶囊，改为静默 `text-muted-foreground` 的「已就绪」文字；额度窗口采用单行右对齐布局（窗口标签 + 右对齐重置倒计时 + 52-56pt 细进度条 + `tabular-nums`「剩余 XX%」）；仅「需登录」「缓存」「获取失败」等异常态使用柔和 `bg-warning/10` 或 `bg-destructive/10` 语义标签。远程配对 6 位 SAS 核对审批卡在桌面端采用干净 `bg-card border border-border` 白底卡配自动识别的 `自有 PC` / `本人手机` 中性徽标，去掉角色范围表单与大面积强调色横幅。

### 移动端 20px 无边框浮卡与 `surface="canvas"` 底部 Sheet 规范

- **20px 无边框纯白浮卡（`mobileMinimalCardSurface`）**：移动端卡片默认取 `radius: 20`、`backgroundColor: color.paper`，浅色模式无边框并叠加 `diffusedShadow('card')`，深色模式附加 `1px` 9% `surface-hairline` 极细边框。`tone="muted"` 使用 `surface-subtle` + `diffusedShadow('subtle')` 用于次级内嵌块与已交付归档态；`tone="danger"` 使用 `tintDanger` + `1px tintDangerBorder` 用于错误卡与异常提示。内嵌子卡（AI 审查建议条目、命令详情、跨机接力目标项、复盘紧凑子项）收至 `14px` 或 `16px`，配对取景框取 `24px`。
- **`surface="canvas"` 底部 Sheet 覆盖范围（`AppSheet`）**：全端所有底部抽屉统一采用暖纸画布底 `bg-background`（`#f6f5f1` / `#141514`）、顶部 `24px` 圆角（`rounded-t-[24px]`，与移动端菜单 `menuSurface` 顶圆角一致）与居中顶部抓手条（`w-9 h-1 rounded-full bg-muted-foreground/35`），完整覆盖设置（窄桌面与移动端）、应用设置、引擎额度、发布与队列、跨机迁移/投递、模型与代理设置、执行选项（`ExecutionOptionsTrigger`，`APP_SHEET_DETENTS.compact`）、移动端 Diff 改动文件清单及紧凑态讨论详情/摘要，使内部的 20px 纯白浮卡自然浮起于暖纸画布之上。
- **底部 Sheet 三档稳定高度与退场连续性**：随分页、异步加载或折叠子项动态变化内容的底部 Sheet 采用三档稳定视口高度占比（紧凑 `62%`、常规 `72%`、高面板 `78%`；纯静态短内容自适应且最大不超过 `86%`），杜绝交互中面板高度跳动；关闭抽屉或弹窗时在退场动画完成前保持末帧内容完整渲染，避免关闭瞬间白屏闪烁。
- **固定底栏与安全区避让**：底部 Sheet 的常驻主提交栏始终贴合可见面板底边，并由容器统一承担单层底部系统安全区与软键盘抬升间距，底栏内部仅保留自身视觉内边距，禁止重复叠加底部安全区留白；移动端长对话与宽代码 Diff 保留原生轻量滚动条指示，不全局隐藏滚动条。
- **底部 Sheet 顶栏与液态玻璃胶囊（`AppSheetHeader`、`mobileSheetActionSurface`）**：全端所有 `surface="canvas"` 底部 Sheet 统一使用 `shared/ui` 导出的 `AppSheetHeader`（支持 `title`、可选 `titleLeading`、`leading`、`trailing`、`closeLabel`、`onClose`、`showClose`，`showClose` 默认取 `platform.desktop`），彻底移除旧版「完成」文字胶囊。
  - 移动端（`!platform.desktop`）：不渲染关闭按钮（统一通过顶部抓手条下滑、点击遮罩或系统返回关闭）；标题（`chatType.title`，讨论详情通过 `titleLeading` 附语义 `StatusDot`）居中排布在顶部抓手条下方。无辅助按钮时去除左右占位让标题自由伸展，顶栏收紧至 `44pt`（`chatLayout.inspectorHeader`）；存在 `trailing`（或 `leading`）辅助按钮时维持 `52pt`（`chatLayout.toolbar`）并以对称 `flex-1` 占位保持标题居中。移动端辅助按钮（引擎额度刷新、讨论详情复制）置于 `trailing`，保留 36pt 圆形 `mobileSheetActionSurface()`（全圆角，iOS 26+ 原生 `glassEffect: 'regular'`，Android 降级为柔光暖白/深炭浮层胶囊），并通过 `hitSlop` 对称外扩至 iOS 44 / Android 48 触控热区。
  - 窄桌面（`platform.desktop`）：顶栏最小高 `44pt`（`chatLayout.inspectorHeader`），标题左对齐（可选 `leading` / `titleLeading` 前置），右侧按需展示轻量 `trailing` 辅助按钮（如讨论详情的紧凑复制按钮）与无边框轻量 `<IconButton size="sm" touch={false} icon="close" label={closeLabel ?? '关闭'} onPress={onClose}/>`。宽屏居中 `AppDialog`、全屏右侧复盘抽屉及侧边检查器/导航抽屉维持各自原有顶栏。
- **边缘抽屉与悬浮玻璃岛（`MobileEdgeDrawer`、`MobileStageDepth`）**：移动端侧栏与检查器以全屏边缘抽屉呼出，伴随背景主舞台平滑缩放至 `0.97` 与渐进模糊幕布；顶栏控制按钮（含右侧 `检查器` 与 `更多` 双按钮液态玻璃胶囊岛 `mobile-header-actions-island`）、搜索框与检查器分段标签（`AppTabs glass`）以 `mobileHeaderIslandSurface` / `mobileGlassIslandSurface` 悬浮于渐隐画布遮罩之上；移动端 Diff 正文区域使用 `mobileDiffFrostedSurface`（85%-90% 纸白微渐变磨砂底 + 细描边）。

### 按钮、字段与选项卡

标准桌面中号主按钮（`variant="primary"`）高至少 32，字号 12，水平内边距 12，使用黛青 `action` 与白字；标准次按钮使用暖石 `secondary`（`#e9e8e1` / `#262a28`）；卡内次按钮（`shape="card"`）使用柔和中性底 `muted/65` 与 `1px border-border`，自然融入白卡或错误卡。导航切换、展开和关闭使用 `ghost` 轻量按钮。忙碌时禁用重复触发，图标槽切为单色 `Spinner` 或底部 `2pt` `TopProgressBar`。

**移动端按钮分级（`mobileControlMetrics`）。** 移动端普通文本按钮（非 `icon`、非 `shape="composer"`）按三级视觉密度与层级分工，避免所有卡片动作都撑满 44 / 48 视觉高度：

| 分级 | 尺寸 | 视觉最小高度 | 字号 | 圆角 | 内边距（px / py） | 适用场景 |
| --- | --- | --- | --- | --- | --- | --- |
| L1 | `lg` | iOS 44 / Android 48 | 15 | 10 | 16 / 10 | 页面主推进、关键确认与主提交动作 |
| L2 | `md` | 36 | 13 | 8 | 12 / 6 | 卡片内主次操作、`tonal` 轻主操作、悬浮 `PillButton` |
| L3 | `sm` | 28 | 12 | 7 | 10 / 4 | 次级辅助操作、卡片局部查看、轻量切换 |
| 行内胶囊 | `compact` | 26 | 12 | 7 | 8 / 2-3 | 任务行右侧高频单操作等极紧凑位置 |

**触控热区与 `hitSlop` 边界。** 所有移动端可点击按钮均须满足 iOS 44 / Android 48 原生触控目标。L1 按钮、纯图标按钮（`icon`）与输入栏圆形按钮（`shape="composer"`）直接保持 44 / 48 触控框尺寸；视觉高度低于平台目标的 L2（36）、L3（28）、行内紧凑胶囊（26）、悬浮 `PillButton`（36）、输入栏草稿芯片移除/定位按钮以及框外极简轻底栏（`ComposerSettingsBar`）按钮均通过 `hitSlop` 补足热区（垂直向上取整对称外扩，普通按钮水平外扩 4 避开 `gap-2` 相邻按钮误触，全宽按钮水平不外扩，`PillButton` 水平外扩 6）。

**单决策区单主按钮与 `tonal` 变体。** 同一卡片或决策区域内最多保留一个实心 `primary` 主按钮；当卡片内存在多行轻主操作（如多条任务恢复重试、迁回当前 PC）或需要次于实心主按钮的强调层级时，使用 `variant="tonal"`（`action-soft` 浅黛青底 + `action-soft-foreground` 深黛青字，悬停与按压逐级加深），避免高饱和实心色块堆叠。

**按压反馈规则。** 桌面端实心主按钮保留顶部内高光与下沿短投影（`primaryShadow`），按下时收起下沿投影仅保留内高光（`primaryPressedShadow`）。移动端实心主按钮移除底部硬投影，仅保留极轻顶部内高光（`primaryTouchShadow`），按压时启用原生缩放（`pressScale()`：常规 0.97、图标 0.94）并切至 `action-active` 变色；当 `reduceMotion()` 开启时省略缩放，保留颜色态反馈。

标准输入框（`AppInput`）与下拉/数字控件留出水平 12、垂直 8 的内边距与高对比 `border-input`（浅 `#8c8e86` / 深 `#676d69`）细边，聚焦时边框转为黛青 `ring`；复选框（`AppCheckbox`）未勾选态使用 `bg-transparent border border-muted-foreground`（勾选态切 `primary`），执行选项弹层/抽屉（`ExecutionOptionsTrigger`）内的开关项保持高对比切换反馈（常规项用 `primary` / `accent`，跳过验证项用柔和 `warning` 态）。输入栏内的文本框由外层统一承托。技能选择器（`SkillPicker`）与命令面板列表项统一采用 `hover:bg-muted` 与 `focus:bg-accent` 反馈。检查器、复盘及设置使用紧凑分段选项卡（`AppTabs variant="segmented"`），选中块在 3pt 内边距上沿 `control-track` 滑移，全端选中文字统一采用沉稳深墨 `font-semibold text-foreground`，不再使用高饱和彩色文字。

### 桌面弹窗与确认弹窗

居中弹窗用 `AppDialog`。底色取 `surface-subtle`（`#f1f0eb` / `#191b1a`），圆角 14，外沿用 1px `surface-hairline-strong` 描边，顶部加 1px 内高光。遮罩 `dialog-scrim` 浅色不透明度 34%、深色 64%。保留淡入与 `spring.fluid` 落位，`reduceMotion()` 开启时直接显示。

从 `shared/ui` 引入 `dialogStyles` 保持弹窗一致密度。容器 `padding` 控制视口留白，默认 16（`space.lg`）。`cardStyle` 可覆盖 `dialogSurface()` 的表面和布局。

| 部位 | 样式与用法 |
| --- | --- |
| 标题与说明 | 标题用 `dialogStyles.title` 和 `text-foreground`，15 / 22，600。说明用 `description` 和 `captionClass`，12 / 16。字段标签用 `label`，13 / 18，500。 |
| 短表单 | 将 `...dialogStyles.form` 展开到 `cardStyle`，内边距 20（`space.xl`），组距 16（`space.lg`）。标签与字段间隔 6。 |
| 分区弹窗 | 标题行用 `dialogStyles.header`，最小高度 52。滚动内容用 `dialogStyles.body`，组距 12（`space.md`）。两区水平留白均为 20，外层不重复加内边距。 |
| 分组白卡 | 弹窗内嵌分组（如 `RepoDialogs` 工作区管理卡与迁移验证开关卡）在暖灰 `surface-subtle` 底上统一使用 `rounded-[10px] border border-border bg-card`（`p-3` 或 `rowPad`），不再使用旧无边框 `sheetClass`。 |
| 表单控件 | `AppInput`、`AppSelect`（含下拉搜索框）、`AppNumberInput` 与 `RadioOption` 在桌面弹窗内自动应用 `dialogFieldClass`：`card` 底、`dialog-field` 描边（浅 `#868880` / 深 `#676d69`）、8 圆角，聚焦用 `ring`。常规单行控件高 36，字号 13。单选（选中边切 `primary`）与复选保留清晰选中指示器。 |
| 操作区 | `dialogStyles.actions` 让按钮靠右排列，间隔 8（`space.sm`），顶部留 4（`space.xs`），空间不足时换行。若左侧有辅助操作，保留分组，仅对右侧按钮组使用靠右布局。 |
| 主次与确认操作 | 常规中号 `Action` 高至少 36，字号 13，圆角 8。主操作用 `primary` 黛青和白字，危险确认用 `danger`，次操作用 `secondary` 卡片底和 `border-input` 细描边，取消用 `ghost`。 |

桌面 `AppDialog` 通过 `DesktopDialogContext` 自动应用控件样式；`AppInput variant="plain"`、图标和紧凑按钮保留原样。桌面确认弹窗（`ConfirmDialogHost` 承载桌面端 `confirmAlert`）采用 `AppDialog role="alertdialog"`、`dialogStyles.form`（宽 400）与 `dialogStyles.actions`，其操作按钮移除 `compact`，与其余桌面弹窗统一套用 `dialogStyles.control`（高至少 36、字号 13、圆角 8；取消用 `ghost`、危险操作用 `danger`、默认确认用 `primary`）。移动端与 `presentation="actionSheet"` 仍沿用系统原生 `AlertDialog`；手机、抽屉与弹窗外控件沿用各自规范。

### 输入栏与引用

- **纯输入卡片（`RepoComposer` + `PrismComposerShell`）**：新需求的输入卡片居中（最大宽 780），已有会话的输入卡片贴近底部并配渐隐遮罩（`floatingBottomBackdropSurface`）；两种形态在空闲态均保留 1px `border-input` 描边，聚焦或拖拽附件时内层切为透明边交由 `PrismComposerShell` 承托。桌面输入卡片内仅放置输入框、前置/草稿芯片与纯输入底行（`添加文件`、`插入技能`、粘贴状态/输入预测提示与 `发送 / 停止`），彻底移除旧版框内 `SessionSettingsPopover` 齿轮弹窗与代理胶囊；App 端采用 24px 胶囊输入卡片，同一行放置 `[+]` 添加菜单（仅保留 `添加文件`、`插入技能`、`选择子任务`，移除旧版 `SessionSettingsMenuItems`）、输入框与 `发送 / 停止` 控件。同时去除框内重复的 `session-read-only` 原生对话横条与 `composer-skip-verification-tag` / `composer-verification-status` 跳过验证警告芯片，所有会话状态与配置统一收口至框外轻底栏。
- **框外正下方极简 3 项无边框轻底栏（`ComposerSettingsBar`）**：紧贴 `PrismComposerShell` 输入框卡片外侧正下方暖纸底面，去掉重描边胶囊形态，采用安静的纯文字 + 小图标无边框底条（默认无框，仅悬停/按下微灰底，激活态以克制状态点与淡色微高亮呈现），新旧会话视觉一致，固定最多 3 项：
  1. **`模型与代理`（`SessionAgentFields` 无边框轻底栏形态 `quietBar`）**：排布 `[ProviderGlyph] 模型简称 / 推理强度 [chevronDown]`，占弹性宽度（`flexShrink: 1`）并单行省略以防超窄屏裁切；桌面向上弹出 `AppPopover`，移动端弹出 `AppSheet side="bottom" surface="canvas"`（与返回键、模态互斥及通知跳转联动关闭）。
  2. **`原生对话`**：一键直切编排模式与原生对话；关闭态为静默次要灰字，开启态切为淡黛青微高亮并附 `StatusDot tone="lead"`；受限不可切时禁用并附 `sessionModeError` 提示。
  3. **`执行选项`（`ExecutionOptionsTrigger`，取代旧版 `SessionSettingsPopover` 齿轮弹窗）**：在原生对话（`sessionReadOnly`）与已交付态（`isDelivered`）自动隐藏；默认静默显示图标 + `选项`，开启跳过验证时呈柔和琥珀态直显 `跳过模块` / `跳过全量` / `已免验证`，仅开启 AI 代码审查时呈柔和黛青直显 `AI 审查`。点击展开弹层/抽屉（桌面向上弹出 `AppPopover`，移动端弹出 `AppSheet side="bottom" surface="canvas"`、`APP_SHEET_DETENTS.compact` + `AppSheetHeader`），收纳桌面运行/暂停态按需的 `暂停执行` / `继续执行`、`启用 AI 代码审查` 以及已有会话（`hasRequirement`）下的 `跳过模块检查` / `跳过全量测试`；跳过模块与跳过全量双端统一一键直切，移除旧版 App 端恢复验证确认框与 `createMobileSkipTagPress`。
- **响应式、软键盘与触控热区**：桌面宽屏代码审查空闲态（`review && reviewIdle()`）下，框内工具行与框外轻底栏同步收起，聚焦或有草稿后展开；App 端 3 项在常规手机单行内完整排开零裁切，软键盘弹出时轻底栏保持显示在输入框正下方并对齐 `space.md` 水平边距无宽度跳动，按钮通过 `hitSlop` 补足 iOS 44 / Android 48pt 触控热区。
- **技能、代码引用与草稿芯片**：识别出的前置技能显示为浅黛青可移除胶囊（`skillBadgeSurface` -> `tint-accent` / `lead-ink`）；代码引用（来自 Diff 或检查器 `源码` 页签「引用到对话」）使用浅海蓝底（`hit`）、海蓝等宽路径与行号（`link`）。已选选项、草稿任务（`composer-task-tag`）与代码引用芯片统一收口紧凑高度（桌面 24 / 26pt、紧凑与移动端 28pt），移除按钮（18 / 22pt 圆形）与代码引用定位入口均配置 `hitSlop` 补足 44 / 48pt 触控热区。附件缩略图、已选答案和引用均在发送前就地核对。

### 检查器与复盘

检查器（`RepoInspector`）统一采用 `任务记录 / 代码改动 / 源码` 三页签分段切换，宽屏桌面右侧停靠时始终保留左侧协调员对话可见：「任务记录」（`RepoInspectorTasks`）专注承载执行任务列表、从轻量任务行进入的二级任务详情（详情头部操作组间距收敛为 `gap-3`，包含交付说明、改动文件和可折叠执行命令）、已替换任务折叠区与候选合成记录（展示合成步骤、验证耗时与失败信息），不再渲染候选处理卡片；候选状态摘要、非阻塞顾问式 AI 审查建议勾选面板（`CandidateReview`）、冲突与交付错误详情、刷新工作区、验证、简化改动、交付及桌面端跨机操作统一收敛在会话区 `CandidateCard` 内默认收起并按需就地展开。「代码改动」按文件显示纯净统一 Diff，选择行或修改块可直接生成 `"引用到对话"` 代码引用芯片带回输入栏，移动端通过 `surface="canvas"` 底部 Sheet 文件清单（20px 浮卡）切换文件；「源码」提供仓库/候选文件树阅读、划选行「引用到对话 Lx-Ly」以及桌面端轻量直接编辑保存（`Mod+S`）。手机在详情顶栏通过悬浮玻璃岛（标题使用 `typeClass.heading`）提供返回上一步与关闭入口。

复盘视图（`RetrospectiveDialog` 与 `TokenAnalysis`）的概览先给出总耗时、并行提速、Token 用量与任务计数，再用时间轴说明等待与执行区间；命令热点与 AI 诊断另设选项卡，并全端统一采用分段选项卡 `AppTabs variant="segmented"` 切换。

- **桌面端复盘（`AppDialog`）**：沿用居中弹窗 `surface-subtle` 暖灰底，滚动内容区不再覆盖整片 `bg-card`；顶栏主标题下方附「会话复盘 · 总耗时 XX」元信息行（`tabular-nums`）。所有指标卡、耗时占比卡、执行时间轴表卡、最慢命令表卡、`TokenAnalysis` 折叠卡与 AI 诊断卡（核心结论、瓶颈手风琴、改进建议、新需求草稿预览）统一采用 `rounded-[10px] border border-border bg-card`（`p-3`）纯白紧凑卡；表头用 `bg-sidebar/55 border-y border-border/70`，隔行用 `bg-sidebar/35`；卡内嵌套项（证据块、新需求草稿框与 Token 任务/运行/调用增量项）统一退后为 `rounded-lg bg-sidebar/55 border border-border/70`；错误提示与失败命令卡使用 `bg-destructive/10` / `bg-destructive/[0.06]` 叠加 `1px tintDangerBorder`。
- **移动端 / 紧凑态复盘（`AppSheet side="right" fullScreen surface="canvas"`）**：全屏铺设暖纸画布 `bg-background`，顶栏直接落于画布（去除旧 `bg-sidebar` 底条），主标题下方保留总耗时摘要、右上角采用 `IconButton size="md" touch` 关闭按钮，分段选项卡撑满全宽（`equal` + `align="stretch"`）。全部外层区块卡使用 20px 无边框纯白浮卡（`mobileMinimalCardSurface()`），内部嵌套列表项（紧凑时间轴行、慢命令项、证据块、草稿预览与 Token 列表项）使用 14px 次级浮卡（`mobileMinimalCardSurface({tone: 'muted', radius: 14})`），错误与失败命令卡使用 `mobileMinimalCardSurface({tone: 'danger'})`。
- **Token 分析（`TokenAnalysis`）**：折叠卡展开区以 `border-t border-border/60` 与头部自然分隔，仅展示实际统计指标（总计、输入、输出、缓存读取）与可切换的任务/运行/调用增量视图（移除固定「费用估算 / 暂无数据」占位块），上下文占比柱条底槽使用 `bg-secondary/70`。

### 手机配对

配对页（`mobile/PairingView.tsx`）居中单列，最大宽 `400pt`，铺设于暖纸画布之上。标题为 `22 / 30`（`typeClass.display`）半粗，核心取景/核对框为 `24px` 圆角无边框纯白浮卡（`mobileMinimalCardSurface({radius: 24})`），内含四角取景框线（空闲 `border-muted-foreground`，等待授权时切为琥珀 `border-warning`）。空闲态默认居中展示「扫码连接」（`22 / 30`，`typeClass.display`），下方依次为「从相册识别二维码」次操作、按需以 `springLayout('fluid')` 展开的 20px 白卡短码/口令表单，以及 20px 白卡「附近的 PC」局域网发现列表。核对阶段以 `36 / 48`（`pairingCodeType`、`codeFont`、`tabular`、字距 2）突出 6 位码并按两组三位展示，屏幕阅读器逐位朗读；下方说明在 PC 上授权并展示等待状态与取消入口。远程工作台的连接状态仅在异常或重连时通过 `RemoteStatusPill` 或顶部错误浮卡提示，离线时支持查阅缓存记录。

### 共生猫灵（Symbiotic Pet Stage、叠加窗与交互面板）

Avaloon 共生猫灵延续「暖纸墨韵 + 极光星核（Warm-Paper Ink-Aurora）」美学，覆盖 Windows 桌面端与移动端，所有渲染与物理层遵循低眩光、防遮挡与隐私优先原则：

- **程序化四足骨骼、配饰分层、主语言徽记与逗猫物理玩具（`PetCanvas.tsx` / `petCatRig.ts` / `PetAuroraShader.tsx`）**：
  - 猫灵由 `PetSimulationEngine`（60fps Rust 物理仿真 + TS 回退）驱动 13 种姿态、9 种情绪、四足 2-bone IK 步态（位移锁步防滑步）、6 节 Verlet 尾巴、光标注视瞳孔、0..1 极光星核变形与零 Token 逗猫物理玩具（`laser` 极光激光点追扑急停与 `orb` 星核毛线球 2D 重力弹跳、拖拽 220ms 保持窗口防抖与仅用户交互续期，无操作按期超时或进入避让区自动收敛）。
  - 仅渲染用户实际穿戴的 `equippedAccessories`，按固定层次绘制避免叠加穿插：`aurora-collar`（颈部极光项圈带呼吸微光与轻摆铃铛）、`code-glasses`（半透明极光镜片与细框）、`night-cap`（守夜绒帽与微摆绒球）、`star-pin`（星核耳饰，与绒帽同戴时自动偏移至帽檐外沿）、`constellation-halo`（星轨光环配 3 颗绕轨星珠，与绒帽同戴时自动抬升防碰撞）；在非 `nap`/`dragged`/`peek` 姿态下于猫灵头部旁绘制克制的仓库主语言极光微光徽记（Rust / TypeScript / JavaScript / Python / Go / SQL 与通用 `<>`，左右转身自动保正不镜像，随透明度平滑淡出）。
  - 全舞台非交互层 `PetTrailCanvas` 绘制渐隐墨迹猫爪印、按工作区模式着色的 Swarm Wisps 分身群（`readonly` 海蓝、`direct` 琥珀、`worktree` 极光薄荷、`error` 红褐）、公告板光点脉冲与极光激光点/星核毛线球轨迹；其上由 `PetStageOverlay` 与 `PetFloatingWindow` 为每枚分身挂载 24x24pt 轻量点击命中热区与悬停提示（窗内附实时悬浮信息卡），点击直达检查器定位对应子任务（悬浮态同步唤回主窗）；底层 `PetAuroraShader` 为 `none` / `focus` / `celebrate` / `storm` / `night` / `alert` 六类情绪提供局部微光，并在深夜时段（23:00-05:00）空闲时自动呈现柔和月色呼吸光晕。
- **零遮挡避让、Windows 多屏破壁不抢焦点架构与原地迷你耳语窗（`PetStageOverlay.tsx` / `PetFloatingWindow.tsx` / `App.tsx`）**：
  - 三档专注姿态（`活跃自由`、`边缘守望`、`一键隐匿`）可从桌面标题栏胶囊、全局快捷键 `Alt+Shift+P` 或设置页即时切换；活跃态自动登记输入框打字区、检查器阅读区、互动抽屉（`pet-sheet`）、模态弹窗与底部终端为避让区（`avoidZones`），全屏应用激活时自动退让隐藏（`fullscreenDuck`）。关闭互动抽屉或从抽屉启动逗猫玩具时立即同步注销 `pet-sheet` 避让区（先关闭再启动玩具），确保移动端底部抽屉与桌面端右侧抽屉不拦截玩具落点；活跃姿态连续专注满 50 分钟时仅由猫灵伸懒腰弹出单条温和护眼气泡（不弹窗、不抢焦点，真实空闲 5 分钟自动重置）。
  - Windows 破壁主叠加窗正式采用 NSH `<Window id="pet-overlay" kind="overlay" focusable={false} activate={false} capture={!hideInCapture} transparent pointerEvents="box-none" ...>`，严守永不抢焦点约束，本机偏好 `hideInCapture` 默认开启（`Storage` 键 `pet/hide-in-capture`）使录屏与会议共享自动隐身；主副屏统一按当前活跃显示器 `visibleBounds` 换算局部坐标，支持拖拽/步行平滑跨屏穿越、同屏防抖跟随、激光点 `> 1.5px` 光标位移门槛超时收敛、星核毛线球拍飞/拖拽抛掷，以及外部活跃窗与 Avaloon 独立画布窗（标题含 `Avaloon 画布`）顶缘停靠；移动端舞台自动适配 `safeArea` 与 `keyboardFrame`。
  - 悬浮态原地迷你耳语窗采用按需弹出的独立聚焦轻窗 `<Window id="pet-mini-whisper" kind="overlay" focusable activate closeOnEscape capture={!hideInCapture} ...>`（340x268pt，跟随猫灵与当前显示器可见区定位并继承录屏隐身偏好），支持在悬浮猫灵旁直接进行多轮耳语、一键投喂剪贴板、「回窗填草稿」与 `Esc` 收起，无需唤回主窗；`Alt+Shift+W` 仅在悬浮可见态由 `App.tsx` 动态全局注册控制 `pet-mini-whisper`，未悬浮时由主窗 `WorkbenchApp.tsx` 响应打开右侧互动抽屉，杜绝双触发。
- **互动面板、设置页与克制程序化声效（`PetInteractionSheet.tsx` / `PetSettings.tsx` / `shared/petAudio.ts`）**：
  - `PetInteractionSheet` 在桌面端为 416pt 右侧 `AppSheet`、移动端为 `surface="canvas"` 高底部抽屉，含顶部 1-24 字符内联改名与三档姿态切换，以及「耳语与投喂」（含「极光激光点」/「星核毛线球」快捷按钮、按会话内存隔离的最多 6 轮 / 12 条多轮耳语气泡流与「清空对话」、逐条「填入输入框草稿」及显式「投喂剪贴板」按钮）、「叼回纸条」（单删、清理已读、全类型直达「跳转源码 / 打开画布 / 查看原帖 / 查看记忆」、非记忆纸条「沉淀为记忆」预填打开 `RepoMemoryDialog` 创建态待人工确认保存、引用到对话）、「猫灵手账」（性格四维、可点选配饰衣橱、含主语言标签与自动演化摘要的领地印象、显式导出 Markdown / Chart 体检画布、含复盘里程碑在内的手账单删）三页签。
  - `PetSettings` 沿用运行环境卡片规范，提供总开关、专注姿态、托盘自动破壁、本机录屏自动隐身开关、本机「专注护眼轻提醒」开关（`Storage` 键 `pet/eye-care-enabled`，默认开启）、轻柔音效开关配本地「试听」按钮、专属 AI 模型选择、冷却与小时/日额度护栏以及桌面快捷键参考卡（`Alt+Shift+P` / `Alt+Shift+W` / `Alt+Shift+F`）。
  - `shared/petAudio.ts` 零外部素材，纯内存生成 5 种 170ms-520ms 暖木极光 16-bit PCM WAV 短音效（`purr` / `chirp` / `gift` / `celebrate` / `alert`），经 NSH `Sound.load(Uint8Array)` 懒加载与节流播放，默认关闭且在不支持音频的平台静默降级。

## Motion & Micro-Interactions（流体物理与克制单色动效规范）

### 1. 动效哲学（Tactile Fluid Physics & Optical Restraint）

- **全链路速度连续，零硬切**：所有空间位移、形变、显隐和状态切换均基于物理弹簧模型（`createMotion` / `Animated.spring` / `LayoutAnimation` 物理弹簧），在高频连点、快速取消或手势打断时继承当前速度平滑折返，绝不重置归零或生硬跳变。
- **每个交互都跟手**：桌面端与移动端统一采用 60 / 120fps UI 线程驱动（`AnimatedValue`、`AnimatedNode`、`PanResponder`、`scrollValue`），避免 JS 逐帧修改布局属性。
- **全端统一光学减法**：主界面背景与输入栏全面弃用高耗能 WGSL 流光着色器，桌面端与 iOS / Android 共享克制单色循环指示器与物理弹簧手感；光学扫光仅保留单次语义定位与里程碑确认（`EvidenceScanBeam`），唯一局部 WGSL 着色器隔离在共生猫灵 `128x128` 精灵底层（`PetAuroraShader`，`renderScale: 0.75` 且受 `isMotionLifecycleActive()` / `allowBackground`、`MotionScope` 与减少动态门控），绝不干扰连续阅读。

### 2. 四档弹簧动力学矩阵

摒弃无差别的固定时长 `timing` 过渡，所有交互按空间尺度与交互语义归入四档弹簧预设（对应 `shared/ui/tokens.ts` 中的 `spring` 配置）：

| 预设名 | 参数（`stiffness` / `damping` / `mass`） | 阻尼比 | 物理手感 | 适用场景 |
| --- | --- | --- | --- | --- |
| `spring.tactile` | `520 / 32 / 0.85` | ~0.76 | 清脆紧致、零拖尾 | 按钮按压回弹、复选框/开关、胶囊与芯片增删、图标状态切换、工具栏微反馈、复制成功轻弹 |
| `spring.snappy` | `420 / 30 / 1.0` | ~0.73 | 利落跟手、极微呼吸感 | 分段 Tab 选中块滑移、检查器页签内容切换、Menu / Popover / Overlay 进出、浮动引用条、手机配对 6 位码落定、Android 预测返回回弹 |
| `spring.fluid` | `300 / 28 / 1.0` | ~0.81 | 顺滑饱满、具空间体量 | 弹窗/抽屉/停靠检查器展开收起、移动端边缘抽屉与舞台景深联动、可折叠面板与侧栏分组展开、新问题卡与卡片入场 |
| `spring.gentle` | `180 / 24 / 1.1` | ~0.85 | 舒缓柔和、无过冲 | 任务执行标志落定、复盘图表柱条展开、数字插值与大跨度视觉定位 |

**仅保留以下非弹簧时序**：
- **纯透明度/颜色微过渡**（不涉及位移与缩放）：进入 `160ms` `cubic-bezier(0.22, 1, 0.36, 1)`（`easeOutCurve`），退出 `110ms-120ms` `cubic-bezier(0.4, 0, 1, 1)`（`exitCurve`，退出始终快于进入）。
- **单次光学扫描定位**（`EvidenceScanBeam`）：代码定位 `tone="locate"` 为 `600ms` 减速扫过，里程碑交付 `tone="success"` 为 `420ms` 扫过，单次触发后自然消散。
- **循环状态动效**：采用下表的克制单色节奏，全端统一表现。

#### 克制单色循环状态动效

`shared/ui/auroraMotion.ts` 已移除历史极光调色板导出 `auroraPalette` 与 `auroraBand`，仅保留纯时序周期 `auroraMotion`（`running: 1800`、`waiting: 3000`、`spin: 1200`、`sweep: 1200`）与强度档位 `auroraIntensity`（`subtle` / `strong`）；各动效组件直接派生当前主题语义色（`dotToneColor`、`statusToneColor`、`toneColor`、`color.accent`、`color.waiting`、`color.success` 等），不再硬编码青紫霓虹色。

| 动效组件 | 调用与周期 | 视觉实现（全端统一） |
| --- | --- | --- |
| 运行呼吸点 | `StatusDot activity="running"`，1800ms | 7pt 语义色心叠加单色同源柔晕（`dotToneColor(tone)`，后台 AI 运行/构建/交付取黛青 `primary` `#2f6b70` / `#72b7bb`），在周期 42% 处微幅呼吸扩亮并轻微缩放色心（`0.96 -> 1.04`）。 |
| 等待涟漪点 | `StatusDot activity="waiting"`，3000ms | 7pt 色心静止，单色 0.8pt 细环向外温和扩散（后台排队取黛青 `primary`，人工阻塞待决策取琥珀 `warning`），前 22% 淡入、86% 散尽并留白停顿。 |
| 单色弧线加载 | `Spinner`，1200ms | 默认 14pt；单色圆轨（透明度 0.16 / 0.22）+ 270 度圆头单弧（`lineWidth: 2.2`，透明度 0.78 / 0.92）匀速旋转，取 `toneColor(tone)` 或中性面状态色 `statusToneColor(tone)`。 |
| 纯色进度条 | `AppProgress` / `TopProgressBar`，1200ms（细条 1150ms） | 纯语义色圆角实条（`primary` / `lead` / `dot-success` / `dot-warning` / `dot-danger`）在淡灰轨道上平滑推进或单色扫过，无多色光棱渐变。 |
| 协调员编织与步骤标记 | `AgentStatus`（2600ms）/ `CoordinatorThinking` `ThinkingMark` | `AgentStatus` 在 `thinking` / `dispatch` / `parallel` / `merge` 态以黛青 `primary` 绘制椭圆编织与分支节点（`waiting` 待回答问题为琥珀、`complete` 为松绿、`error` 为红褐）；步骤行 `ThinkingMark` 在实时运行步使用 `lead` 黛青，历史完成步为静默中性灰，异常步为红褐。 |
| 任务状态丝带与对勾 | `inspectorShared` `TaskStatusMark` / `ExecutionTaskMark`，1800ms（等待 4400ms，30fps） | 运行/等待采用双层柔化丝带或圆角线框形变；完成态直接绘制单色松绿圆底描边与实心对勾，移除青紫渐变描边与星芒闪光。 |

`StatusDot` 固定占位 7pt；显式 `activity` 优先，未指定时 `pulse` 为真等价于 `running`，否则为静止实心点。默认使用 `intensity="subtle"` 以保持列表安静，当前焦点可用 `intensity="strong"` 通过 `spring.fluid` 平滑增强呼吸幅度。所有循环仅在 `isMotionLifecycleActive()`（移动端仅前台 `lifecycle() === 'active'`；桌面端在窗口可见且未最小化时允许失焦 `lifecycle() === 'inactive'` 持续运行，最小化、不可见或切入 `background` 时停帧）、所在 `MotionScope` 活跃（桌面主窗由 `trayCtrl.visible() && !mainMinimized()` 门控且与同级悬浮桌宠隔离）且系统未开启 `reduceMotion()` 时运行，其余情况立即停帧于四分之一周期或静态图形，且光晕仅作视觉外扩，绝不改变行高与命中区域。

### 3. 核心场景微互动规格

#### 3.1 按压、悬停与反馈
- **外框静止原则**：悬停绝不移动外层命中区域，避免鼠标在边缘抖动或推挤相邻元素；悬停仅驱动背景色、描边、阴影或内部指示元素微变。
- **按压弹性**：桌面与移动端统一通过 `pressTransition()`（`springSnappy`）响应；移动端在按下瞬间以 `pressScale()`（常规 `0.97`、图标与胶囊 `0.94`）弹性压下，桌面实心主按钮同步收起 `primaryShadow` 下沿投影，松手携带回弹动量复位。
- **发送按钮激活**：输入框从空到有内容（或附带附件/引用）时，发送按钮以 `spring.tactile` 切换至实心黛青（`action`）。

#### 3.2 选中态滑移与共享游标（Sliding Indicator）
- **分段选项卡（`AppTabs`）**：选中块测量目标 Tab 位置后沿 `control-track` 平滑滑移并自适应宽度，文字保持沉稳深墨加粗。
- **侧栏导航与折叠分组（`RepoSidebar`）**：切换需求时选中浅青底平滑过渡；展开/收起跨机待办或仓库分组配合 `spring.fluid` 顺滑推进。
- **问题卡单选/多选（`QuestionOptions`）**：选中瞬间指示圆点以 `spring.tactile` 从 `scale(0.6)` 弹入，选项底色平滑切至浅青 `bg-accent`。

#### 3.3 共享形变、原位展开与手势接续
- **锚点定向展开（Menu / Popover / AppOverlay）**：始终从触发锚点方向展开（`scale: 0.95 -> 1` + 锚点侧 `8pt -> 0` + `opacity: 0 -> 1`，`spring.snappy` / `springCurve`）；关闭时反向收拢，任意时刻再次触发直接接续。
- **弹窗原位聚焦（`AppDialog`）**：遮罩淡入与卡片 `scale(0.96 -> 1) + translateY(10pt -> 0)` 并行以 `spring.fluid` 落位；cleanup 中强制 `.stop()` 防止闪烁。
- **移动端边缘抽屉与舞台景深（`MobileEdgeDrawer` / `MobileStageDepth`）**：边缘手势 1:1 跟手滑动，同步将底层主舞台平滑缩放至 `0.97` 并驱动三层渐进模糊幕布；松手依据释放速度与位移阈值以 `spring.fluid` 落位或弹回。
- **底部抽屉与软键盘（`AppSheet`）**：支持原生下滑关闭（`closeOnSwipe`），底距随 `keyboardFrame()` 与安全区取较大值联动。
- **Android 预测返回**：`MobileShell` 监听 `BackHandler.on('progress')`，随系统返回手势进度 `0..1` 实时驱动轻度水平位移（最多 `16pt`）与缩放（`1 -> 0.945`），取消手势时以 `spring.snappy` 弹回。

#### 3.4 滚动与悬浮控件
- **桌面实色顶栏与底部渐隐遮罩**：桌面会话顶栏采用实色 `bg-background border-b border-border/60` 稳定承载会话标题与高频工具；移动端悬浮顶栏与抽屉边缘通过 `mobileHeaderBackdropSurface` / `mobileGlassEdgeMask` 渐隐承托，全端已有会话底部悬浮输入栏通过 `floatingBottomBackdropSurface` 与内容流平滑过渡（iOS / macOS 启用 `backdropFilter: blur` + `maskImage`，Windows / Linux / Android 使用多段纯画布渐变回退）。
- **「回到底部 / 新回复」悬浮胶囊**：距底偏移驱动 `opacity` 与位移（`spring.snappy`），新未读计数增加时触发一次轻脉冲（`scale: 1 -> 1.06 -> 1`，`spring.tactile`）。
- **检查器三页签切换**：切换「任务记录 / 代码改动 / 源码」或进入任务详情时，内容区以 `10pt` 轻移与 `spring.snappy` 过渡，同时保持主对话流不中断。

#### 3.5 输入栏、芯片与附件流体排布
- **物理弹簧布局重排**：增删技能胶囊（`$skill`）、代码引用芯片、已选答案标签、草稿任务标签或附件缩略图时，采用 `springLayout('fluid')` 顺滑让位不跳闪。
- **输入栏焦点与拖拽状态**：由 `PrismComposerShell` 驱动 1px 单色边框（`primary` / `focus`）与柔影在 `180ms easeOutCurve` 内过渡，空闲立即退静。

#### 3.6 对话流、思考态与数字细节
- **消息与卡片入场**：新消息轻量上浮淡入（`translateY: 6pt/4pt -> 0`，`160-180ms`）；新问题卡以 `translateY(10pt -> 0) + scale(0.98 -> 1)` 配 `spring.fluid` 出现；历史回看滚动不重复播入场动画。
- **思考态阶段切换**：`CoordinatorThinking` 的 `LiveSummary` 文本变更时执行 `160ms` 轻量交叉淡移（旧文上移 `4pt` 淡出，新文下移 `4pt` 淡入）。
- **进度与数值对齐**：任务完成数、额度进度条与复盘时间轴统一搭配 `tabular-nums` 等宽数字杜绝水平抖动。

#### 3.7 跨区代码定位与里程碑确认
- **单次光学扫描（`EvidenceScanBeam`）**：代码引用跳转到 Diff 目标块时触发单次 `600ms` 海蓝微光扫过（`prismSecondary` -> `prismHighlight`）；交付卡首次进入就绪或完成合并时触发单次 `420ms` 松绿微光扫过（`success` -> `prismHighlightSuccess`），不阻塞操作。
- **行选区浮动引用条**：在 Diff 中划选代码行后，底部「引用所选行」工具条悬浮显现（移动端采用 `mobileGlassIslandSurface({elevated: true})`）。
- **手机配对 6 位校验码落定**：`PairingView` 收到 6 位码时以 `scale(0.92 -> 1)` + `spring.snappy` 清晰落定并触发 `hapticImpact('rigid')`，四角取景框切为琥珀等待态；PC 授权通过后触发 `hapticNotify('success')` 与成功提示并自动切入工作区。

#### 3.8 错误与阻断反馈、猫灵控件阻尼微晃闭环
- **轻量物理拒止**：配对异常或校验错误时，错误提示卡通过 `createMotion` 播放克制水平微震（`motions.headShake`，`280ms`）并配合 `hapticNotify('error')`，同时明确展示可恢复说明。
- **猫灵 180ms 控件阻尼微晃**：当猫灵触发验证失败、交付欢庆或 Watchdog 告警时，通过 `petStore.nudgeTarget()` 驱动对应目标（`CandidateCard` 候选卡片 `candidate-card` 与 `RepositoryWorkbench` 停靠/非停靠检查器 `inspector`）执行统一 180ms 阻尼微晃（50ms `easeOut` 微幅位移 + `Animated.spring({ stiffness: 620, damping: 34, mass: 0.75 })` 回弹），并在 `reduceMotion()` 开启时完全跳过。

### 4. 移动端精密触觉规范（Mobile Haptics）

仅在 `ios` / `android` 平台生效，与视觉弹簧峰值时刻对齐，禁止在滚动、输入打字、后台轮询中触发：

| 级别 | NSH API | 物理语义 | 适用交互 |
| --- | --- | --- | --- |
| 轻刻度 | `Haptics.selection()` | 机械拨盘微步 | 切换 PC、切换 Tab / 单选 / 复选 / 开关、勾选审查问题、打开抽屉/菜单 |
| 轻触落定 | `Haptics.impact('light')` | 轻盈碰撞 | 新增/移除代码引用芯片与选项标签、展开/收起思考步骤或技能胶囊、点击回到底部胶囊 |
| 实体触发 | `Haptics.impact('medium')` | 明确按压 | 长按消息气泡呼出操作菜单 |
| 刚性确认 | `Haptics.impact('rigid')` | 机械锁止 | 手机配对 6 位校验码出现 |
| 成功结果 | `Haptics.notification('success')` | 任务达成 | 配对授权成功、协调员/交付提交成功、迁回会话成功、复制内容成功 |
| 警告/阻断 | `Haptics.notification('warning')` | 需注意 | 候选整合冲突、受限操作提示 |
| 失败/错误 | `Haptics.notification('error')` | 操作失败 | 配对失败、深链异常、迁移/操作失败 |

### 5. 工程与无障碍硬约束

1. **全链路 UI 线程执行**：所有高频动画必须运行在 NSH 原生动画图（`AnimatedValue` / `AnimatedNode` / `createMotion` / `LayoutAnimation`），禁止用 `setInterval` 或信号高频驱动 `width` / `height` / `top` / `left`。
2. **强制中断与清理**：任何在 `effect` 中启动的动画必须返回清理函数调用 `.stop()`，确保快速切换会话、开关抽屉或卸载组件时不残留动画、不回跳。
3. **后台、最小化与作用域强制停帧**：所有持续循环动画（`StatusDot` 呼吸/涟漪、`AppProgress` / `TopProgressBar` 扫光、`Spinner`、流式光标 `StreamingCaret`、`AgentStatus` / `AgentWelcome` 编织与欢迎动效、`TaskStatusMark` / `ExecutionTaskMark` 丝带、`RepositoryWelcomeFolder` 欢迎动效、窗内猫灵物理/精灵/极光光晕）与运行中 1 秒耗时读秒必须同时监听 `isMotionLifecycleActive()`、`isMotionActive()`（`MotionScope`）与 `reduceMotion()`（读秒不受 `reduceMotion()` 暂停）：桌面端未最小化且仍在桌面可见的失焦窗口（`lifecycle() === 'inactive'`）继续流畅播放与读秒；一旦最小化、驻留托盘、切入后台（`background`）或被抽屉覆盖，立即零帧消耗并暂停读秒（桌面主窗通过顶层 `MotionScope` 停帧且不影响同级 `PetFloatingWindow`；Toast 自动消失倒计时与后台额度/预测轮询维持失焦暂停）。
4. **减少动态效果（`reduceMotion()`）降级矩阵**：
   - 关闭所有弹簧位移、过冲、缩放（`pressScale`、`MobileStageDepth` 缩放、`translate`、`scale`）、水平微震及列表/工具提示的 `transition` 过渡类（`SkillPicker`、`CommandPaletteDialog`、`windowsUpdate`、`Toast`、`SplitGroup`、`RepoComposer`），改为即时落位或极短纯透明度切换。
   - 暂停所有循环呼吸/旋转/丝带流动：`StatusDot` 直接退回 7pt 静态实心点（不挂载光晕/涟漪层）；不定进度 `AppProgress` 退回 35% 静态实条、`TopProgressBar` 退回 100% 宽 80% 透明度静态细条；`EvidenceScanBeam` 降级为目标区域 `800ms` 静态高亮（`bg-hit` 或 `bg-success/15`）；共生猫灵 `PetAuroraShader` 自动切至静态 2D Canvas 环晕、`PetSprite` 关闭步态摆动、粒子脚印与主语言微光徽记浮晃并自动收起/隐藏逗猫物理玩具，同时跳过 `CandidateCard` 与检查器的 180ms 阻尼微晃。
   - 完整保留颜色状态切换、黛青焦点轮廓（`focusRingClass`）、确定进度条数值与语义文字提示，绝不因降级丢失状态可读性。

## Do's and Don'ts

### Do

- 坚持全端单一 `shared/theme.json` 暖纸/暖炭黑与黛青令牌，以及全端 7 档 `typeScale` 和 4px `space` / `layoutSpace` 网格。
- 为状态点配可读文字，严格解耦状态色：后台运行/构建/交付/排队使用低饱和黛青 `primary`，人工阻塞待决策（计划待批、问题待答、暂停）使用琥珀 `warning`，候选就绪（含运行中或带建议的非阻塞顾问式 AI 审查）使用松绿 `success`，失败与冲突使用红褐 `danger`，正常就绪与在线「已同步」态使用静默次要文字。
- 坚守分层信息密度与渐进式披露：候选处理卡片（`CandidateCard`）仅在会话区展示，默认收起精简摘要与主操作，按需在卡片内就地展开可勾选的非阻塞 AI 审查建议（`CandidateReview`）、冲突与交付错误详情、刷新工作区、验证、简化改动及桌面端跨机操作；右侧检查器（保持对话可见）专注 `任务记录`（执行任务列表、任务详情、已替换任务与候选合成记录）、`代码改动` 与 `源码`，代码反馈统一采用 `"引用到对话"` 行级芯片与桌面源码直接微编辑（`Mod+S`），并将 `RemotePanel` 低频网络与后台项折叠在零域名局域网直连与自动识别个人设备（`自有 PC` / `本人手机`）SAS 配对默认路径之下。
- 保持纯输入卡片与框外正下方极简 3 项无边框轻底栏（`ComposerSettingsBar`：`模型与代理`、`原生对话` 一键直切、`执行选项` 状态透出与弹层/抽屉），App 端单行容纳且软键盘弹出时保持显示在框下并补足 `hitSlop`；桌面端顶栏将 `浏览源码` 与 `复盘` 收纳至 `更多操作`，App 端顶栏右侧以双按钮液态玻璃胶囊岛（`mobile-header-actions-island`）直出 `检查器` 与 `更多`（`MobileMoreMenu` 仅留仓库记忆、终端、跨机迁移/投递）。
- 桌面端在三栏、工具弹窗与复盘视图中使用带 1px `border-border` 细描边的 10px 紧凑白卡（卡内子区块退后为 `bg-sidebar/55`）；移动端与紧凑态在暖纸画布、`surface="canvas"` 全部底部 Sheet 与全屏复盘抽屉上使用 20px 无边框纯白浮卡（`mobileMinimalCardSurface`）与液态玻璃浮岛。
- 把任务阶段、耗时与结果放在同一行，将长命令、日志和错误详情留给展开视图。
- 让代码引用携带文件路径和行号，使用户能从审查位置直接返修。
- 所有空间位移、形变与高频微交互使用四档速度连续弹簧，并同时受 `reduceMotion()`、`MotionScope` 与 `isMotionLifecycleActive()` 门控。

### Don't

- 避免拆分独立移动端主题文件，或硬编码紫晶、霓虹青紫等脱离 `shared/theme.json` 的散落色值。
- 避免重新引入 WGSL 背景/输入流光着色器、已清理的历史极光/光学玻璃导出（`PrismaticAuraBackdrop`、`auroraPalette`、`auroraBand`、`opticalGlassSurface`、`inspectorGlassSurface`），避免用琥珀 `warning` 渲染无需人工介入的后台运行态，或为常规「已就绪」「已同步」状态叠加绿色胶囊/色点。
- 避免在侧栏插入尚未发送的新需求占位行、在白卡内再嵌套纯白卡片、将候选卡片详情（AI 审查建议、冲突清单与交付错误日志）在主对话流默认直接展开或在检查器「任务记录」中重复渲染候选处理卡片、将非阻塞顾问式 AI 审查渲染为锁定交付的琥珀警告、用孤立源码问答遮挡主会话，或在 `RemotePanel` 中引入第三方虚拟组网及角色权限范围表单。
- 避免在输入框卡片内恢复旧版 `SessionSettingsPopover` 齿轮弹窗、重复渲染 `session-read-only` 原生对话横条或 `composer-skip-verification-tag` / `composer-verification-status` 跳过验证芯片、在框下平铺重描边多枚胶囊导致视觉碎重或移动端裁切，或在 `MobileMoreMenu` 中重复收纳 `检查器` 与 `模型与代理` 及在 `mobileMoreDot` 中重复计入检查器关注点。
- 避免将桌面字号、11px 极小字或停靠检查器布局直接套用到手机，避免全局隐藏移动端对话与宽 Diff 滚动条，或遗漏移动端 44 / 48pt 触控热区 `hitSlop` 补偿。
- 避免在长列表滚动时逐项播放瀑布入场动画、用 JS 帧循环修改布局宽高，或在 `reduceMotion()` 开启后隐藏状态反馈。
