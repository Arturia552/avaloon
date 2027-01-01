# Avaloon UI 开发

新增或修改桌面端、移动端 UI 前，按以下顺序阅读与核对：

1. **先读核心正文**：读 [DESIGN.md](DESIGN.md) 与 [INTERACTION.md](INTERACTION.md) 的核心正文，掌握设计原则、操作结果、事件归属、主题与平台边界及无障碍底线。
2. **再按任务读专题**：从 [DESIGN.md 专题导航](DESIGN.md#按任务选择专题) 与 [INTERACTION.md 专题导航](INTERACTION.md#按任务选择专题) 按需读取 `docs/ui/` 对应专题，详细规则只维护在专题内。
3. **最后核对实现与声明**：从 [参考实现索引](docs/ui/references.md) 找到同平台、同容器的成熟页面，连同调用处和当前 NSH 声明一起核对。沿用所在页面的结构与密度，区分窄桌面和手机；单页特例不推广为全局规则。

- 优先复用 [shared/ui](shared/ui/index.ts) 的公开组件与 [tokens.ts](shared/ui/tokens.ts)，主题以 [shared/theme.json](shared/theme.json) 为准。先核对实际属性和默认值，避免另造控件、配色或动效。
- 规范未覆盖的设计问题优先查 [Apple Human Interface Guidelines](https://developer.apple.com/design/human-interface-guidelines/)。内容优先，Liquid Glass 限于适合的导航和操作层。按目标平台能力实现，避免照搬 Apple 专属尺寸或混搭其他设计语言。
- [docs/style-proposals.md](docs/style-proposals.md) 是历史提案，不作为现行设计依据。

## NSH 组件选型

Apple HIG 指导设计取舍，Avaloon 规范确定产品样式与行为，当前 NSH 声明、项目封装和目标平台决定可用的实现。开发前按 [tsconfig.json](tsconfig.json) 继承的 `.nsh/tsconfig.json` 找到 `.nsh/types/nsh/index.d.ts` 和 `.nsh/types/nsh/base.d.ts`，按需追到引用的类型和平台声明。对照共享出口、封装实现与实际调用，核实属性、默认值、事件参数和平台限制。禁止虚构 API 或照搬 Web、React Native 的写法。

必须按以下顺序选型，上一层无法满足具体需求时才进入下一层。

1. **P0** 先用 [shared/ui](shared/ui/index.ts) 的项目封装及其现有变体。
2. **P1** 再用 `nsh/base` 现成控件。已由 `shared/ui` 转出的仍从共享入口引入，未转出的才从 `nsh/base` 引入。
3. **P2** 用 `nsh` 的布局、响应式状态、手势和动画等基础能力组合，保留已有控件能承担的行为。
4. **P3** 仅当前三层都无法满足时自定义实现，说明缺口并只补缺失部分。

选型实例见 [组件复用边界](docs/ui/components.md#组件复用边界)，状态与事件接法见 [NSH 事件与受控状态](INTERACTION.md#nsh-事件与受控状态)。
