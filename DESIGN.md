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

本文是视觉与界面设计总入口，页首 YAML 保留浅色基准和典型尺寸。新增或调整界面前，先读本文与 [INTERACTION.md](INTERACTION.md) 的核心正文，再按任务查阅 `docs/ui/` 专题，最后对照 [参考实现索引](docs/ui/references.md) 核对同平台、同容器页面及调用处，并使用 [shared/ui](shared/ui/index.ts) 与 [shared/ui/tokens.ts](shared/ui/tokens.ts) 实现。详细规则只维护在对应专题，不在入口重复展开。

## 设计依据与适用范围

- **Apple HIG 优先**：以 [Apple Human Interface Guidelines](https://developer.apple.com/design/human-interface-guidelines/) 为首要外部设计依据。布局、组件、反馈与动效专题仅在专业工作台场景按需补充参考 Fluent 2、Primer、Carbon、Atlassian 与 WWDC23 弹簧理念，不引入其主题、控件外观或断点。
- **区分四类表述**：规范明确区分**设计目标**（指导新增与调整）、**当前实现**（以仓库组件、令牌和调用条件为准）、**局部实例**（特定页面已落地参数，不直接推广）与**场景例外**（仅适用于所列页面，不推广为全局规则）。
- **逻辑单位与平台边界**：文中尺寸均为 Avaloon 的 NSH 逻辑单位。各端保留平台字体、输入方式和控件密度，不直接移植 Apple 专属字号、热区或系统材质。

## P0-P3 组件复用顺序

按 [AGENTS.md](AGENTS.md#nsh-组件选型) 核对 `.nsh` 声明、共享出口与实际调用，严格按以下顺序选型，上一层无法满足时才进入下一层：

1. **P0**：优先使用 [shared/ui](shared/ui/index.ts) 的项目封装及其现有变体（如 `Action`、`AppInput`、`AppSelect`、`AppDialog`、`AppSheet`）。
2. **P1**：再用 `nsh/base` 现成控件；已由 `shared/ui` 转出的仍从共享入口引入，未转出的才从 `nsh/base` 引入。
3. **P2**：用 `nsh` 的布局、响应式状态、手势和动画等基础能力组合，保留已有控件能承担的行为。
4. **P3**：仅前三层均无法满足时自定义实现，说明缺口并只补缺失部分。

复用边界与选型表见 [components.md](docs/ui/components.md#组件复用边界)，事件与受控状态见 [NSH 事件与受控状态](INTERACTION.md#nsh-事件与受控状态)。

## 主题与平台边界

- **双外观主题与令牌**：桌面和手机共用 [shared/theme.json](shared/theme.json) 的 `cssVars.light` 与 `cssVars.dark`。写 `class` 用主题键，写 `style` 或自绘从 `color` 响应式属性取值，避免硬编码浅色值或模块级缓存；确需新增颜色语义时同步定义双外观。
- **克制使用状态色**：按信息本身着色，状态点旁给出可读文字，避免整张卡、标题、按钮和徽章同时套色。
- **共享样式按场景选择**：先确定动作的重要性、容器和内容密度，再选择[操作尺寸与状态反馈](docs/ui/components.md#按钮层级与尺寸)。用语义属性表达状态，按下、选中、展开和聚焦各有独立反馈。同一控件出现在不同容器时应保留一致的行为，允许外观和占位随场景变化。
- **区分桌面、窄桌面与手机**：`platform.desktop` 决定默认字阶与间距，`compact` 决定内容重排，`touch` 影响部分控件尺寸。窄桌面仍保留桌面字阶、鼠标与键盘交互，不能与手机条件混用（如复盘按 `compact`，候选卡按 `r.mobile`）。
- **内容优先与 Liquid Glass 边界**：会话正文、列表、表格、Diff 与表单统一用画布与实底卡（移动端用 `mobileMinimalCardSurface()`）。Liquid Glass 仅限于独立的悬浮导航和操作层，由 `supportsLiquidGlass()` 仅在 iOS 判定原生能力；其他平台回退至底色、渐变与细边，不能从属性名推断各端效果一致。
- **文案、视觉稳定性与动效边界**：文案先给状态和下一步，风险与前置条件放在操作前；加载期维持外框与阅读位置稳定，短请求经 `createDelayedReveal` (150ms) 抑制闪烁；动效服务于空间层级与因果反馈，高频输入、上下文硬切换与实时读秒不做装饰动画。

## 无障碍底线

- **对比度与非纯色表达**：浅色、深色与不同滚动背景的合成底色上，普通小字以至少 4.5:1 对比度为目标，并检查选中、悬停与错误态；不单靠颜色、动效或触觉传达状态或失败，图标操作与状态点配可读文字或独立 `accessibilityLabel`。
- **字号缩放、显式控行与触控目标**：全站文本换行按容器显式分三档控制（1 档强制单行截断用于按钮标签、卡片状态标题、分支短签、工具栏/页签与紧凑摘要；2 档限 2 行截断用于卡片副说明、阻塞原因与错误标题；3 档自由换行用于会话正文、展开区日志与多行输入），详见 [writing.md](docs/ui/writing.md#文本控行三档边界)。`fontScale > 1`、窄窗口与手机横竖屏下优先通过容器重排和显式控行省略维持操作区与主结论稳定，不让按钮或短标题无上限折行撑塌卡片，同时以短文案、完整 `accessibilityLabel`、桌面端 `tooltip` 与可展开详情保障信息完整可读，确保焦点轮廓（`focusRingClass`）不被裁切。移动端按操作层级和所在区域的密度选择[控件尺寸与触控范围](docs/ui/components.md#按钮层级与尺寸)，相邻操作应能准确点按。为滑动、长按和悬停提供可见等价入口。
- **减动效与系统偏好**：响应 `reduceMotion()` 取消非必要位移、缩放、过冲、晃动与循环动画并切至静态替代；不可见或后台由 `MotionScope` 与生命周期暂停循环动效（真实耗时读秒除外）。平台支持提高对比度或减少透明度时需单独核对，不假定 `supportsLiquidGlass()` 覆盖这些偏好。完整验收见 [accessibility.md](docs/ui/accessibility.md)。

## 按任务选择专题

详细视觉、组件、交互与验收规则分别维护在以下 12 份专题中，按当前任务按需直达：

| 专题 | 适用任务与核心内容 |
| --- | --- |
| [视觉基础](docs/ui/foundations.md) | 颜色映射与状态色、7 档字阶、`space`/`layoutSpace` 间距令牌、海拔层级、Liquid Glass 边界、圆角与基础正反例 |
| [布局与响应式](docs/ui/layout.md) | HIG 布局三问、桌面壳层/分栏/会话/手机区域规则、NSH 容器测量与虚拟滚动、侧栏/工具栏/输入区等工作台布局 |
| [界面文案与信息精简](docs/ui/writing.md) | 8 项 UX Writing 原则、微文案写法、空状态结构与 `EmptyState` 复用 |
| [组件与控件选型](docs/ui/components.md) | P0-P3 组件复用边界、共享组件选型表、按钮层级与尺寸、候选卡与折叠区的渐进披露 |
| [表单、输入与焦点](docs/ui/forms.md) | 字段与分段控件、表单焦点流转、输入校验/输入法/快捷键、移动端软键盘避让与表单正反例 |
| [操作入口、弹窗与抽屉](docs/ui/overlays.md) | 操作入口选型、双端浮层形态、弹窗与抽屉布局、返回/关闭/取消语义、滞留卸载与保存保护、危险确认与浮层正反例 |
| [导航、返回与平台能力](docs/ui/navigation.md) | 桌面 Escape 与 `stepBackInspector`、移动端 `BackHandler` 返回链、边缘抽屉手势与原生能力检测 |
| [异步操作、加载与反馈](docs/ui/feedback.md) | 从可提交到完成、后台提交恢复、加载视觉稳定性与骨架、首次加载/刷新/重试、反馈落位 |
| [动效视觉与编排](docs/ui/motion.md) | 动效设计依据、令牌与 NSH 能力核实、动效选型表、7 类组件视觉表现、多元素编排错峰、无需动画场景与动效正反例 |
| [微交互、触觉与降级](docs/ui/micro-interactions.md) | 状态机模型、15 类组件微交互矩阵、5 条中断收尾规则、触觉反馈、运行时减动效与生命周期降级、场景验收清单 |
| [无障碍与通用验收](docs/ui/accessibility.md) | 跨输入方式等价入口与读屏语义、12 项视觉无障碍与稳定性可观察验收标准 |
| [参考实现索引](docs/ui/references.md) | 按界面类型与平台直达成熟页面源码、共享封装及调用处 |

### 常见任务阅读组合

- **新增设置卡或表单页**：读 [foundations.md](docs/ui/foundations.md)、[components.md](docs/ui/components.md) 与 [forms.md](docs/ui/forms.md)，再对照 [references.md](docs/ui/references.md) 中的设置与表单调用处。
- **新增弹窗、抽屉或确认流**：读 [overlays.md](docs/ui/overlays.md)、[navigation.md](docs/ui/navigation.md) 与 [feedback.md](docs/ui/feedback.md#从可提交到完成)，核对关闭保留与父级返回拦截。
- **调整消息流、侧栏或加载态**：读 [layout.md](docs/ui/layout.md)、[feedback.md](docs/ui/feedback.md) 与 [writing.md](docs/ui/writing.md)，涉及流式与复用动画时续读 [motion.md](docs/ui/motion.md) 与 [micro-interactions.md](docs/ui/micro-interactions.md)。
- **新增微交互、手势或触觉反馈**：先读 [motion.md](docs/ui/motion.md) 确定令牌与视觉曲线，再读 [micro-interactions.md](docs/ui/micro-interactions.md) 与 [navigation.md](docs/ui/navigation.md) 核对状态机、中断收尾与触觉归属。
- **开发后验收与降级核对**：按 [accessibility.md](docs/ui/accessibility.md) 与 [micro-interactions.md](docs/ui/micro-interactions.md#微交互场景验收清单) 核对对比度、焦点、视觉稳定性与 `reduceMotion()` 表现。
