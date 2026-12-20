# 更新说明维护规范

`release-notes/` 目录按平台和正式版本号维护面向最终用户的更新说明。

## 目录结构

```text
release-notes/
  windows/
    0.2.41.md
    0.2.42.md
  android/
    0.2.59.md
    0.2.60.md
```

## 编写与发布规则

1. 每次修改 `nsh.json`（Windows）或 `mobile/nsh.json`（Android）中的 `version` 时，必须同步新增对应的更新说明文件。
2. 文件路径必须严格匹配 `release-notes/<platform>/<version>.md`：
   - `<platform>` 仅支持 `windows` 或 `android`。
   - `<version>` 必须为三段正式版本号（`<major>.<minor>.<patch>`），不包含 `v` 前缀，也不包含 Android 的 `+<build>` 后缀。
3. 文件内容使用 UTF-8 Markdown 编写，面向最终用户说明本版本变更，不能为空白文件。
4. 同一份更新说明会统一用于：
   - 正式 GitHub Release 正文；
   - `update.json` 中的 `notes` 字段；
   - Windows Ed25519 更新签名原文。
5. 发布脚本严禁回退使用 Git 提交消息或标签说明作为正式更新说明。

## 缺失说明时的暂停与恢复

- 若某平台新版本对应的更新说明文件缺失或为空白，发布流程仅暂停该平台，不影响另一平台正常构建、审批与发布。
- 恢复时无需再次递增版本号：直接补齐对应版本的 `release-notes/<platform>/<version>.md` 并推送到 `main`，或补齐后通过 `workflow_dispatch` 手动触发对应平台发布即可。
