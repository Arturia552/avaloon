# Avaloon GitHub Releases 正式发布、迁移与恢复指南

Avaloon 的 Windows 与 Android 正式版本统一通过 GitHub Actions（`.github/workflows/release.yml`）与 `scripts/release/` 无第三方依赖 Node.js 脚本完成版本检测、预构建、人工审批、正式签名、Cosign 无密钥签名与发布。安装包、历史版本归档、签名凭据和客户端固定更新清单全部托管在公开仓库 `Arturia552/avaloon` 的 GitHub Releases 中。

## 核心文件与脚本职责

| 路径 | 职责 |
| --- | --- |
| `.github/workflows/release.yml` | 双平台自动检测、审批前无密钥预构建、独立 Environment 审批、正式签名、Cosign 验证、发布与固定清单重建工作流 |
| `scripts/release/config.json` | 统一定义仓库名（`Arturia552/avaloon`）、`androidBaselineBuild`、两端版本文件、更新说明目录、标签前缀、固定标签与产物文件名 |
| `scripts/release/release.mjs` | 版本变化检测（`detect`）、运行器临时副本 Android 构建号写入（`patch-android-build`）、发布前状态与构建号时效复核（`recheck`） |
| `scripts/release/publish.mjs` | 正式安装包校验、草稿上传与完整性复核、正式 Release 发布（`publish`）以及固定清单 `update.json` 更新与重建（`rebuild-manifest`） |
| `scripts/release/windows-signing.mjs` | Windows 更新 Ed25519 密钥生成（`keygen`）、公钥推导（`pubkey`）、安装包签名（`sign`）与验签（`verify`） |
| `scripts/release/release.test.mjs` | 发布脚本、版本规则、签名与清单发布/回滚逻辑的 Node.js 内置单元测试 |
| `release-notes/README.md` | 分平台版本更新说明目录与编写规范 |
| `.env.release.example` | GitHub Actions 凭据与本地签名辅助工具的环境变量模板 |

## 1. GitHub Releases 存储结构与更新清单

发布存储采用「不可变正式版本归档」与「固定更新清单渠道」分离的设计。所有正式 Release 和固定清单 Release 均设置 `make_latest: "false"`，客户端不依赖仓库全局的 Latest Release，也无需调用 GitHub Releases 列表接口或配置 GitHub Token。

### 1.1 正式版本归档 Release

每个平台的每个正式版本独立归档，标签由工作流指向本次构建提交自动创建，不允许重复覆盖：

```text
GitHub Releases
  windows-v0.2.41/
    Avaloon-setup.exe
    Avaloon-setup.exe.sigstore.json
    update.json

  android-v0.2.59+61/
    Avaloon.apk
    Avaloon.apk.sigstore.json
    update.json
```

- **Windows 正式标签**：`windows-v<major>.<minor>.<patch>`（对应 `nsh.json` 的 `version`）。
- **Android 正式标签**：`android-v<major>.<minor>.<patch>+<build>`（`version` 取自 `mobile/nsh.json`，`build` 对应 APK 的 `versionCode`，由工作流根据历史正式标签与 `androidBaselineBuild` 自动递增）。
- **Release 正文**：直接使用对应 `release-notes/<platform>/<version>.md` 的 UTF-8 Markdown 内容。
- **发布原子性**：先以 Draft 状态创建 Release，依次上传安装包、`.sigstore.json` 和 `update.json`，核对三个附件大小、上传状态以及回读的 `update.json` 内容无误后，才将正式 Release 公开；若此前任一步骤失败则清理本次草稿且不修改固定清单。

### 1.2 固定更新清单 Release

两个平台分别维护独立的固定标签，仅承载最新版本的 `update.json`，不参与正式版本号和 Android 构建号计算：

| 平台 | 固定标签 | 客户端固定更新清单 URL |
| --- | --- | --- |
| Windows | `windows-latest` | `https://github.com/Arturia552/avaloon/releases/download/windows-latest/update.json` |
| Android | `android-latest` | `https://github.com/Arturia552/avaloon/releases/download/android-latest/update.json` |

更新固定清单时，`scripts/release/publish.mjs` 会先下载并暂存旧版 `update.json`，拒绝版本号回退、Android 构建号回退或常规发布时的同版本覆盖；上传新版 `update.json` 后立即复核附件大小与回读内容。若上传或复核失败，脚本会尝试自动恢复旧版 `update.json` 并保留已公开的正式版本归档。

### 1.3 更新清单 `update.json` 字段与示例

Windows 清单示例（正式归档与 `windows-latest` 内容一致，不含 `build` 字段）：

```json
{
  "platform": "windows",
  "version": "0.2.41",
  "tag": "windows-v0.2.41",
  "commit": "0123456789abcdef0123456789abcdef01234567",
  "installer": "Avaloon-setup.exe",
  "url": "https://github.com/Arturia552/avaloon/releases/download/windows-v0.2.41/Avaloon-setup.exe",
  "notes": "修复已知问题，优化操作体验",
  "sha256": "<64位小写十六进制SHA-256>",
  "signature": "<128位小写十六进制Ed25519签名>"
}
```

Android 清单示例（`url` 中的正式标签经 URL 编码，`+` 编码为 `%2B`）：

```json
{
  "platform": "android",
  "version": "0.2.59",
  "build": 61,
  "tag": "android-v0.2.59+61",
  "commit": "0123456789abcdef0123456789abcdef01234567",
  "installer": "Avaloon.apk",
  "url": "https://github.com/Arturia552/avaloon/releases/download/android-v0.2.59%2B61/Avaloon.apk",
  "notes": "修复已知问题，优化操作体验"
}
```

- 公共字段：`platform`、`version`（三段正式版本号）、`tag`、`commit`（40 位小写十六进制提交 SHA）、`installer`、`url`（指向正式版本归档附件的 HTTPS 地址）、`notes`（与对应更新说明文件内容一致）。
- Windows 额外字段：`sha256`、`signature`（对 `avaloon/1\nwindows-update/v1\n<version>\n<sha256>\n<notes>` 的 SHA-256 摘要所做的 Ed25519 签名）。
- Android 额外字段：`build`（正整数，与正式标签 `+<build>` 和 APK 的 `versionCode` 严格一致）。

## 2. GitHub Environments、分支保护与凭据配置

### 2.1 受保护 Environments 与审批人

在仓库 **Settings -> Environments** 创建两个独立的受保护环境：

| Environment 名称 | 保护的工作流作业 | 并发控制组 | 所需权限 |
| --- | --- | --- | --- |
| `release-windows` | `publish-windows`、`rebuild-manifest-windows` | `release-windows`（`cancel-in-progress: false`） | 发布：`contents: write` + `id-token: write`；重建清单：`contents: write` |
| `release-android` | `publish-android`、`rebuild-manifest-android` | `release-android`（`cancel-in-progress: false`） | 发布：`contents: write` + `id-token: write`；重建清单：`contents: write` |

两个 Environment 均须配置：

1. **Required reviewers**：指定有权限批准正式发版的维护者，确保每次正式签名发布与固定清单重建均须人工批准。
2. **Deployment branches and tags**：选择 **Selected branches and tags**，仅允许 `main` 分支部署。

审批前的 `detect`、`build-windows` 和 `build-android` 作业均未绑定 Environment 且仅拥有 `contents: read` 权限，无法访问正式签名密钥。

Android 仅在 `build-android` 中编译一次。预构建的 arm64-v8a APK 使用调试签名，作为 Actions 构件保留 7 天。审批后，`publish-android` 复核版本和构建号，下载该构件并校验 SHA-256，再用 `apksigner` 替换为正式签名。通过证书指纹、ZIP 对齐和版本校验后，工作流对正式 APK 执行 Cosign 签名并发布。若构件已过期，请重新运行完整工作流。

### 2.2 分支与标签保护建议

1. **保护 `main` 分支**（Settings -> Branches 或 Rulesets）：
   - 禁止 force push 与删除 `main` 分支。
   - 限制直接推送权限（仅允许受信任维护者或经审查的 Pull Request 合入），避免外部贡献者或未受审改动进入正式发布触发路径。
2. **保护正式发布标签**（可选 Ruleset）：
   - 建议禁止更新或删除已存在的 `windows-v*`、`android-v*` 标签，避免历史归档被篡改；请保持 GitHub Actions 创建新标签的权限不受阻，且不要阻止 `windows-latest`、`android-latest` 固定 Release 更新附件。

### 2.3 Secrets 与 Variables 配置清单

| 名称 | 类型与存放位置 | 是否必填 | 用途说明 |
| --- | --- | --- | --- |
| `WINDOWS_UPDATE_PRIVATE_KEY` | `release-windows` Environment Secret | 必填 | Windows 更新 Ed25519 PKCS#8 PEM 私钥原文（支持多行 PEM 或转义 `\n`） |
| `WINDOWS_UPDATE_PUBLIC_KEY` | Repository Variable | 可选 | 64 位小写十六进制 Ed25519 公钥。审批前 `build-windows` 与审批后 `publish-windows` 均通过 `vars.WINDOWS_UPDATE_PUBLIC_KEY` 读取，因此必须配置为仓库级 Variable；未设置时打包使用源码 `ext/native/src/windows_update.rs` 内置公钥，签名阶段自动由私钥推导并验签；若配置，必须与私钥推导公钥完全一致 |
| `ANDROID_KEYSTORE_BASE64` | `release-android` Environment Secret | 必填 | Android 正式签名 JKS/PKCS12 keystore 文件的 Base64 编码内容（工作流解码前会自动剔除换行与空白） |
| `ANDROID_KEY_ALIAS` | `release-android` Environment Secret | 必填 | Android 正式签名密钥别名（例如 `avaloon`；若复用旧 Android keystore，Secret `ANDROID_KEY_ALIAS` 必须与原 keystore 中的别名保持一致） |
| `ANDROID_KEYSTORE_PASSWORD` | `release-android` Environment Secret | 必填 | Android keystore 与私钥使用同一密码，`apksigner` 从环境变量读取 |
| `GITHUB_TOKEN` | GitHub Actions 自动提供 | 自动 | 仅用于当前仓库 Release 读写与拉取标签，无需额外配置 PAT 或任何第三方存储凭据 |

生成 `ANDROID_KEYSTORE_BASE64` 内容示例：

```powershell
# PowerShell（输出单行 Base64，直接复制到 release-android 的 ANDROID_KEYSTORE_BASE64 Secret）
[Convert]::ToBase64String([IO.File]::ReadAllBytes("C:\path\to\avaloon-android-release.jks"))
```

```bash
# Linux / macOS / Git Bash
base64 /path/to/avaloon-android-release.jks | tr -d '\n'
```

### 2.4 工作流固定工具链版本

`.github/workflows/release.yml` 固定以下构建与签名工具链版本：

- NSH：`v0.11.0`
- Rust：`1.101.0`（Android 构建附带 `aarch64-linux-android` 目标）
- Node.js：`24`
- Inno Setup：`6.4.3`（Windows 托管运行器如缺失则自动安装）
- JDK：Temurin `17`
- Android SDK：Platform `36`、Build Tools `36.0.0`、NDK `27.2.12479018`
- Cosign：`v3.1.5`（经 `sigstore/cosign-installer@v4.1.4` 安装）

## 3. 公开仓库前安全核查与处理步骤

当前仓库在代码与配置层已完成以下防护：

- `.gitignore` 已屏蔽 `.impeccable/live/server.json`、`.env`、`.env.*`（保留 `.env.example` 与 `.env.release.example`）以及常见本地签名密钥文件（`*.pem`、`*.jks`、`*.keystore`、`*.p12`）。
- `.impeccable/live/server.json` 已停止 Git 跟踪，`.env.release.example` 已清理为无真实凭据的占位模板。

**将 `Arturia552/avaloon` 设为公开仓库前，必须人工完成以下全部步骤（以下操作尚未在远端自动执行）：**

1. **立即使历史泄露的令牌失效**
   - 安全检查确认 `.impeccable/live/server.json` 中的访问令牌自提交 `2b196af` 起已进入 Git 历史。
   - 立即停止并重启/重建对应本地服务或轮换令牌，确保提交 `2b196af` 中记录的旧令牌彻底失效。
2. **评估并清理 Git 历史中的敏感文件**
   - 在公开仓库前，先完整镜像备份原仓库，再清理历史中的 `.impeccable/live/server.json`（推荐使用 `git-filter-repo`）：

     ```bash
     git clone --mirror <仓库地址> avaloon-mirror.git
     cd avaloon-mirror.git
     git filter-repo --invert-paths --path .impeccable/live/server.json
     ```

   - 清理完成后核查历史中不再包含该文件路径：

     ```bash
     git log --all --full-history -- .impeccable/live/server.json
     ```

   - 确认输出为空后，再强推受影响分支与标签，并要求所有本地工作区重新克隆，避免旧历史被误推回远端。
3. **公开前全量敏感文件复查**
   - 核查当前跟踪文件与工作区，确认无私钥、keystore、密码或本地环境文件混入：

     ```bash
     git ls-files | grep -E '(\.env\.release|\.pem$|\.jks$|\.keystore$|\.p12$|server\.json$)' || true
     ```

   - 同时检查远端是否存在未清理的旧草稿 Release 或测试附件。
4. **建立正式签名密钥离线备份**
   - 将 Windows Ed25519 私钥 PEM 文件、Android 正式 keystore 文件、`ANDROID_KEY_ALIAS` 与 `ANDROID_KEYSTORE_PASSWORD` 分别保存在受信任的密码管理器及离线加密备份介质中，并演练一次可读性校验。
   - 丢失 Windows 私钥将导致现有桌面客户端无法信任后续自动更新；丢失 Android keystore 将导致已安装 Android 用户无法覆盖升级。
   - 确认所有密钥仅配置在受保护的 GitHub Environment Secrets 中；工作流运行时仅在 `RUNNER_TEMP` 以 `0600` 权限临时还原密钥文件，并在 `if: always()` 清理步骤中删除。
5. 完成上述核查并确认无误后，再在 GitHub 仓库设置中将 `Arturia552/avaloon` 改为 Public。

## 4. 首次迁移与旧 Cloudflare R2 下线核查

本次迁移直接停用旧 Cloudflare R2 发布渠道，不发布过渡版本。旧版用户手动下载并安装一次迁移后的新版安装包后，后续更新将直接经由 GitHub Releases 固定清单自动完成。

### 4.1 核实线上 Android 实际 `versionCode` 与 `androidBaselineBuild`

`scripts/release/config.json` 当前设置 `"androidBaselineBuild": 60`（与当前 `mobile/nsh.json` 的 `"build": 60` 一致）。首次在 GitHub 发布 Android 版本前，必须核实此前线上最后一次对外发布的正式 `Avaloon.apk` 的实际 `versionCode` 和签名证书：

```powershell
aapt2 dump badging <旧版线上Avaloon.apk>
apksigner verify --print-certs <旧版线上Avaloon.apk>
```

- 检查 `aapt2` 输出首行 `package:` 中的 `versionCode='<N>'`：
  - 若实际线上最大 `versionCode` 大于 `60`，必须先将 `scripts/release/config.json` 中的 `androidBaselineBuild` 更新为该实际值并提交到 `main`，确保首版自动计算出的 `build`（`max(历史正式标签最大 build, androidBaselineBuild) + 1`）严格大于用户设备已安装版本。
- 检查 `apksigner verify --print-certs` 输出的证书指纹，确认与写入 `release-android` 的 `ANDROID_KEYSTORE_BASE64` 属于同一正式签名证书，以保证老用户覆盖安装不报错；复用旧 Android keystore 时，请确保 Secret `ANDROID_KEY_ALIAS` 与原 keystore 中的密钥别名一致。

### 4.2 核对 Windows 更新公钥一致性

使用本地 Windows 私钥推导公钥，核对输出与 `ext/native/src/windows_update.rs` 中的默认内置公钥（或已设置的 Repository Variable `WINDOWS_UPDATE_PUBLIC_KEY`）一致：

```powershell
node scripts/release/windows-signing.mjs pubkey "$env:USERPROFILE/avaloon-windows-update.pem"
```

### 4.3 首次 GitHub 正式发布验收

1. 确认已完成第 2 节（Environments、Secrets、分支保护）与第 3 节（安全清理、仓库公开）。
2. 按第 5.1 节流程递增版本并提交更新说明到 `main`，观察 `Release` 工作流完成预构建后，分别在 `release-windows` 与 `release-android` 人工批准发布。
3. 逐项验收：
   - 正式归档 Release（`windows-v<version>`、`android-v<version>+<build>`）已公开，且均包含安装包、`.sigstore.json` 与 `update.json`。
   - 匿名访问 `windows-latest/update.json` 与 `android-latest/update.json` 返回 HTTP 200，字段完整，且 Android 安装包 `url` 中 `+` 正确编码为 `%2B`。
   - 按第 6.1 节执行 Cosign 公开验证均通过。
   - 在 Windows 桌面端和 Android 手机端手动安装首版后，确认应用内「检查更新」可正常读取固定清单，且在发布下一版本时可经 GitHub 重定向完成下载、签名校验与覆盖升级。

### 4.4 停用旧 Cloudflare R2 发布服务（不影响 Cloudflare Tunnel）

首次 GitHub 正式发布验收完成后，再执行旧 R2 下线清理：

1. 在 Cloudflare 控制台撤销并删除原用于发布上传的 R2 S3 API Token / Access Key。
2. 关闭旧 R2 发布存储桶的公开访问与自定义更新域名绑定，按需备份后清理旧发布对象。
3. 删除本地开发机 `.env.release` 中残留的旧对象存储环境变量。

**安全边界提醒（保留 Cloudflare Tunnel）**：上述操作仅针对 Cloudflare R2 发布存储桶及其 S3 凭据。**切勿删除或修改 Cloudflare Zero Trust -> Networks -> Tunnels 中用于手机远程连接 PC 的 Tunnel、Tunnel Token 或 Public Hostname（指向 `http://127.0.0.1:8787`）**。停用 R2 后，建议在手机端验证一次跨网隧道连接，确认远程工作台功能正常（配置说明见 `mobile/README.md`）。

## 5. 日常发布与异常恢复流程

### 5.1 日常发布

两端版本号独立维护，均采用三段正式版本号 `<major>.<minor>.<patch>`。普通代码提交不会触发发布；仅修改单端 `version` 时仅构建并发布该平台；同时修改两端时并行预构建并在各自 Environment 中独立审批发布。

以发布 Windows `0.2.41` 为例：

1. 修改 `nsh.json` 中的 `"version"` 为 `"0.2.41"`（无需手动修改 `build` 或打 Git 标签）。
2. 新增 `release-notes/windows/0.2.41.md`（UTF-8 Markdown，面向最终用户编写，不可为空，规范见 `release-notes/README.md`）。
3. 将改动提交并推送到 `main` 分支。
4. 等待 `build-windows` 预构建通过后，在 GitHub Actions 页面批准 `release-windows` 环境部署，后续复核、Ed25519 签名、Cosign 签名、创建 `windows-v0.2.41` Release 及更新 `windows-latest/update.json` 全部自动完成。

以发布 Android `0.2.59` 为例：

1. 修改 `mobile/nsh.json` 中的 `"version"` 为 `"0.2.59"`（**无需手动维护 `build`**，Actions 会根据历史正式标签与 `androidBaselineBuild` 自动计算并在运行器临时副本中写入，不会回写 Git 仓库）。
2. 新增 `release-notes/android/0.2.59.md`。
3. 提交并推送到 `main` 分支，待 `build-android` 预构建通过后批准 `release-android` 环境部署。

可在推送前用只读检测命令本地预览发布决策：

```powershell
node scripts/release/release.mjs detect --before <基线提交SHA> --after HEAD --platform auto
```

### 5.2 缺失或空白更新说明后的免升版本号恢复

若推送了新版本号但漏提交 `release-notes/<platform>/<version>.md`（或文件仅含空白），`detect` 作业只会将对应平台标记为 `paused` 并输出告警，不影响另一平台正常构建与发布，且绝不会回退使用 Git 提交消息作为更新说明。

**恢复方式（无需再次递增版本号）**：

- **方式一（推荐，自动恢复）**：直接新增或补全对应版本的 `release-notes/<platform>/<version>.md`，提交并推送到 `main`。工作流检测到本次推送修改了未发布版本的更新说明文件后，会以 `notes-recovery` 自动恢复该平台的预构建与审批流程（若该版本已正式发布则自动跳过）。
- **方式二（手动触发）**：将更新说明合入 `main` 后，在 GitHub Actions -> **Release** -> **Run workflow** 选择分支 `main`、`mode=release`、`platform=windows`（或 `android` / `auto` / `all`）手动运行。

### 5.3 Android 构建号并发冲突后的重跑流程

若某次 Android 构建（例如计算得到 `build=62`）在等待 `release-android` 人工审批期间，另一条 Android 发布流水线抢先发布了 `build=62`，当前任务获批后，`publish-android` 中的 `recheck` 步骤会报错 `Stale Android build 62: expected 63 ...; rebuild required` 并终止，防止生成 APK 内 `versionCode` 与标签或清单不一致的产物。

**恢复步骤**：

1. 确认 `main` 分支当前 `mobile/nsh.json` 的 `version` 仍严格高于最新已发布的 Android 正式版本：
   - 若该 `version` 尚未被发布（仅 `build` 过期）：**不要仅点击失败作业的 "Re-run failed jobs"**（会复用旧 `detect` 输出的过期 `android_build`）。请在 GitHub Actions -> **Release** -> **Run workflow** 中选择分支 `main`、`mode=release`、`platform=android` 发起一次全新运行（若 `main` 无新提交，也可选择整条运行的 "Re-run all jobs"），由 `detect` 重新计算最新 `build` 并重新执行 `build-android`，随后重新批准 `release-android`。
   - 若该 `version` 本身已被抢先发布：先在 `mobile/nsh.json` 中递增到新的 `version`，新增对应 `release-notes/android/<new-version>.md`，提交推送到 `main` 重新发布。

### 5.4 固定清单（`windows-latest` / `android-latest`）重建与恢复

若 `*-latest/update.json` 更新失败且回滚也失败，或固定清单附件意外损坏/丢失，可随时从已公开的正式版本归档独立重建固定清单，无需重新构建安装包。

**方式一：通过 GitHub Actions 重建（推荐，受 Environment 审批与并发组保护）**

1. 进入 GitHub Actions -> **Release** -> **Run workflow**（分支选择 `main`）：
   - `mode`：选择 `rebuild-manifest`。
   - `platform`：选择 `windows`、`android` 或 `all`（当填写了 `tag` 时也可保持 `auto`）。
   - `tag`：可选。留空默认使用目标平台最新的正式版本归档；指定时填写完整正式标签（例如 `windows-v0.2.41` 或 `android-v0.2.59+61`）。
2. 在对应 Environment（`release-windows` / `release-android`）批准执行。工作流会校验该正式归档为已公开正式版本、三个附件完整且清单元数据匹配，再重建并校验 `*-latest/update.json`。

**方式二：本地执行脚本重建**

需提供对 `Arturia552/avaloon` 具备 `contents: write` 权限的 `GITHUB_TOKEN`：

```powershell
$env:GITHUB_TOKEN = "<具备 contents:write 权限的 GitHub Token>"

# 从最新正式归档重建 Windows 固定清单
node scripts/release/publish.mjs rebuild-manifest --platform windows

# 从最新正式归档重建 Android 固定清单
node scripts/release/publish.mjs rebuild-manifest --platform android

# 从指定正式标签重建 Android 固定清单
node scripts/release/publish.mjs rebuild-manifest --platform android --tag android-v0.2.59+61
```

注意：`rebuild-manifest` 允许同版本重写和修复损坏的 JSON，但仍会拒绝将固定清单降级回退到更旧的版本或更低的 Android 构建号。

### 5.5 发布脚本 CLI 速查

```text
node scripts/release/release.mjs detect [--before <sha>] [--after <ref>] [--platform <auto|windows|android|all>]
node scripts/release/release.mjs patch-android-build <build> [--file <path>]
node scripts/release/release.mjs recheck --platform <windows|android> --version <ver> [--build <num>]
node scripts/release/publish.mjs publish --platform <windows|android> --version <ver> --tag <tag> --commit <sha> --notes-file <path> --dir <distDir> [--build <num>]
node scripts/release/publish.mjs rebuild-manifest --platform <windows|android> [--tag <formalTag>]
```

## 6. Cosign 公开验证、本地工具与脚本单测

### 6.1 正式产物的 Cosign 公开验证命令

从目标正式 Release（如 `windows-v0.2.41` 或 `android-v0.2.59+61`）下载安装包与同名 `.sigstore.json` 凭据文件后，安装 Cosign v3（工作流固定版本 `v3.1.5`）并执行以下命令，可公开验证安装包确实由 `Arturia552/avaloon` 仓库 `main` 分支的 `.github/workflows/release.yml` 构建并签发：

验证 Windows 安装包 `Avaloon-setup.exe`：

```bash
cosign verify-blob \
  --bundle Avaloon-setup.exe.sigstore.json \
  --certificate-oidc-issuer "https://token.actions.githubusercontent.com" \
  --certificate-identity "https://github.com/Arturia552/avaloon/.github/workflows/release.yml@refs/heads/main" \
  Avaloon-setup.exe
```

验证 Android 安装包 `Avaloon.apk`：

```bash
cosign verify-blob \
  --bundle Avaloon.apk.sigstore.json \
  --certificate-oidc-issuer "https://token.actions.githubusercontent.com" \
  --certificate-identity "https://github.com/Arturia552/avaloon/.github/workflows/release.yml@refs/heads/main" \
  Avaloon.apk
```

说明：

- 在 PowerShell 中执行时，可将上述命令合并为单行或把行尾 `\` 替换为反引号 `` ` ``。
- Windows 另保留客户端内置公钥的 Ed25519 + SHA-256 应用内更新验签（本次方案不含商业 Windows Authenticode 代码签名证书，安装时系统仍可能提示未知发布者）。
- Android 另保留原有正式 keystore 签名，可同时运行 `apksigner verify --verbose Avaloon.apk` 核对 APK 签名。

### 6.2 本地打包与安装包校验命令

本地打包仅用于开发验证，正式对外发布统一通过 GitHub Actions 执行。

**Windows 本地打包**（需要 NSH 0.11.0、Rust、Windows C++ 构建工具；生成 `Avaloon-setup.exe` 还需安装 Inno Setup 6 并将 `ISCC.exe` 加入 `PATH`）：

```powershell
# 可选：自定义内置更新公钥（留空则使用源码默认公钥）
# $env:WINDOWS_UPDATE_PUBLIC_KEY = "<64位小写十六进制公钥>"

npm run package:windows
# 等价于：
nsh package --target windows --out dist
```

**Android 本地打包**（需要 NSH 0.11.0、Rust 及 `aarch64-linux-android` 目标、JDK 17、Android SDK Platform 36 / Build Tools 36.0.0 / NDK）：

```powershell
# 无正式签名密钥的本地预检打包（仅生成 arm64-v8a APK）
nsh package --target android --abi arm64-v8a --format apk --out dist/mobile mobile

# 本地使用正式 keystore 签名验证（严禁提交 keystore 或密码）
$env:NSH_KEYSTORE_PASSWORD = "<keystore密码>"
nsh package --target android --abi arm64-v8a --format apk --keystore "C:\path\to\avaloon-android-release.jks" --key-alias "avaloon" --out dist/mobile mobile

# 校验 APK 签名与 versionName / versionCode
apksigner verify --verbose dist/mobile/Avaloon.apk
aapt2 dump badging dist/mobile/Avaloon.apk
```

### 6.3 Windows 更新密钥生成、公钥派生与本地签验命令

可参考仓库根目录的 `.env.release.example` 在本地准备环境变量（切勿提交 `.env.release` 或私钥文件）。

```powershell
# 生成新的 Ed25519 私钥并输出 64 位小写十六进制公钥（目标文件已存在时拒绝覆盖）
node scripts/release/windows-signing.mjs keygen "$env:USERPROFILE/avaloon-windows-update.pem"

# 从已有私钥文件推导公钥（不传路径时读取 WINDOWS_UPDATE_PRIVATE_KEY 或 WINDOWS_UPDATE_PRIVATE_KEY_FILE）
node scripts/release/windows-signing.mjs pubkey "$env:USERPROFILE/avaloon-windows-update.pem"

# 本地对安装包生成 .sig 签名（需配置 WINDOWS_UPDATE_PRIVATE_KEY 或 WINDOWS_UPDATE_PRIVATE_KEY_FILE）
$env:WINDOWS_UPDATE_PRIVATE_KEY_FILE = "$env:USERPROFILE/avaloon-windows-update.pem"
node scripts/release/windows-signing.mjs sign --installer dist/Avaloon-setup.exe --version 0.2.41 --notes-file release-notes/windows/0.2.41.md

# 本地校验安装包签名（不传 --public-key 时回退读取 WINDOWS_UPDATE_PUBLIC_KEY）
node scripts/release/windows-signing.mjs verify --installer dist/Avaloon-setup.exe --version 0.2.41 --notes-file release-notes/windows/0.2.41.md --public-key "<64位小写十六进制公钥>"
```

### 6.4 发布脚本单元测试

发布脚本不依赖任何第三方 npm 包，在仓库根目录直接运行 Node.js 内置测试运行器即可执行完整回归测试：

```powershell
node --test scripts/release/release.test.mjs
```
