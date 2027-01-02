# 界面文案与信息精简 (UX Writing & Content Design)

**设计依据** Apple HIG 的 [Writing](https://developer.apple.com/design/human-interface-guidelines/writing) 建议用熟悉、简明的语言，把重要信息放在前面，并在空状态中指明下一步。[Feedback](https://developer.apple.com/design/human-interface-guidelines/feedback) 建议在相关对象附近说明状态和无法操作的原因。[Disclosure controls](https://developer.apple.com/design/human-interface-guidelines/disclosure-controls) 建议让常用操作可见，按需展开细节。

**Avaloon 约定** 先说清当前状态和下一步操作。提示的位置与更新时机见[反馈放在哪里](./feedback.md#反馈放在哪里)，有后果操作的确认措辞见[危险操作与确认结果](./overlays.md#危险操作与确认结果)，窄屏与大字号下的空态验收见[视觉无障碍与验收](./accessibility.md#视觉无障碍与验收)。

| 原则 | 写法 |
| --- | --- |
| 信息层级 (Information Hierarchy) | 标题先给出状态或结论，主操作靠近相关内容。影响决定的条件和风险放在操作前 |
| 简洁性 (Conciseness) | 一句只说一件事。删去不影响理解的开场白，如 "温馨提示" |
| 信息冗余 (Information Redundancy) | 避免在相邻区域重复标题或状态。正文没有新信息时省略 |
| 认知负荷 (Cognitive Load) | 用用户熟悉的对象和动作，避免暴露内部实现术语。不要穷举功能和文件格式，也不要把操作手册搬进界面 |
| 渐进披露 (Progressive Disclosure) | 摘要保留判断和行动所需的信息，长日志、错误原文和高级选项按需展开。开合行为见[渐进披露](./components.md#渐进披露) |
| 界面微文案 (Microcopy) | 按钮优先短文案（动词+对象尽量 2-7 字），如 "投递补丁"、"合并到分支"。字段提示给出输入示例，错误提示说明如何修正 |
| 空状态 (Empty States) | 标题用一句短句。辅助说明精简为一至两行（紧凑容器按 2 档控行），交代内容从哪里来或如何开始。有可执行的下一步时就近提供入口 |
| 文本对齐 (Text Alignment) | 独立短句可居中，多行长文本优先左对齐，方便换行后找到下一行的起点 |

## 文本控行三档边界

全站按容器语义显式划分三档控行规则，取代旧版对短控件无上限自然换行的做法：

| 档位 | 样式规则 | 适用容器与元素 | 完整信息与无障碍保障 |
| --- | --- | --- | --- |
| **1 档 - 强制单行截断** | `numberOfLines: 1, textOverflow: 'ellipsis'` | `Action` 按钮标签（[Button.tsx](../../shared/ui/Button.tsx) 默认启用，仅显式传 `multiline: true` 时放开）、卡片状态标题、分支/SHA 短签、工具栏与底部面板短标题、页签与分段标签、导航行 (`NavItem`)、紧凑徽章、收起态摘要行、处理中阶段与单计时器、文件路径芯片与单行视觉证据摘要 | 短文案优先（动词+对象 2-7 字）；通过完整 `accessibilityLabel` 供读屏播报，图标按钮与自定义截断芯片/摘要行补充桌面端 `tooltip` |
| **2 档 - 有限行截断** | 默认 `numberOfLines: 2, textOverflow: 'ellipsis'` | 卡片副说明、分支前进提示、阻塞原因、锁定与迁移说明、错误摘要标题、审查建议标题、列表项折叠预览与紧凑空态辅助描述 | 摘要先行给出核心原因或下一步；完整日志、冲突文件或正文通过原位展开抽屉、详情视图或工具提示提供 |
| **3 档 - 自由换行** | 不限制行数 | 会话消息正文、展开区审查建议正文、展开区错误日志原文（配合限高可滚动 `AppScroll`）、多行表单输入与展开后的计划交付说明 | 长内容放在可滚动或可展开容器内，不撑爆外层卡片或挤走主操作 |

**大字号与窄屏边界**：`fontScale > 1` 与窄窗口下，优先通过容器重排（例如桌面窄栏纵向堆叠）和上述显式控行省略维持操作区与主结论稳定，不得放任按钮或短标题无上限折行撑塌卡片，同时保证焦点轮廓（`focusRingClass`）与可展开详情不被裁切。

**画布空状态示例**

> **暂无画布产物**
>
> 对话中生成的文档、代码和图表将在这里展示。

主空态和筛选无结果优先复用 [EmptyState](../../shared/ui/Primitives.tsx)，通过 `title`、`description` 和可选操作按钮保持结构一致。
