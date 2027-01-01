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
| 界面微文案 (Microcopy) | 按钮用动词写明动作，必要时带上对象，如 "投递补丁"。字段提示给出输入示例，错误提示说明如何修正 |
| 空状态 (Empty States) | 标题用一句短句。辅助说明通常一至两行，交代内容从哪里来或如何开始。有可执行的下一步时就近提供入口 |
| 文本对齐 (Text Alignment) | 独立短句可居中，多行长文本优先左对齐，方便换行后找到下一行的起点 |

一至两行是常规宽度和默认字号下的文案精简目标。窄屏或字体放大时允许自然换行，不得为控制行数截断必要信息。

**画布空状态示例**

> **暂无画布产物**
>
> 对话中生成的文档、代码和图表将在这里展示。

主空态和筛选无结果优先复用 [EmptyState](../../shared/ui/Primitives.tsx)，通过 `title`、`description` 和可选操作按钮保持结构一致。
