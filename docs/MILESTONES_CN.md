# Milestone 开发流程

[English](MILESTONES.md) | [中文](MILESTONES_CN.md)

本文档定义 DIT Pro 的 milestone 规划方式。Roadmap 描述方向；milestone 用来约束当前开发周期的范围、验收和发布门禁。

## Milestone 命名

统一格式：

```text
vX.Y.Z[-prerelease] - 主题
```

示例：

```text
v1.5.0-beta - Cloud Upload Queue and Proxy Delivery
```

规则：

- 使用 ASCII hyphen-minus：` - `。
- 不使用 em dash（U+2014）或 en dash（U+2013）。
- 不使用 emoji。
- 标题要描述交付主题，不写内部代号。

## Milestone 状态

- `Proposed`：提出但未确认。
- `Planned`：范围、优先级、验收条件已确认。
- `In Progress`：正在实现。
- `Code Complete`：功能完成，进入验证。
- `Release Candidate`：已冻结范围，只接受阻塞级修复。
- `Shipped`：已发布并同步文档。
- `Deferred`：延期或拆分到后续 milestone。

## 每个 Milestone 必须包含

- `Goal`：一句话说明这个周期要解决什么问题。
- `Scope`：本周期明确要做的功能和修复。
- `Out of scope`：本周期不做的内容，避免范围漂移。
- `Priority`：至少分出 P0/P1/P2。
- `Acceptance tests`：可验证的用户行为和工程测试。
- `Version impact`：预计版本号类型：patch、minor、major、beta、RC。
- `Distribution impact`：是否需要 DMG/EXE、GitHub Release、Vercel fallback installer。
- `Docs impact`：是否需要更新 README、Roadmap、Changelog、Release notes、飞书。

## 开发门禁

### 1. Planning Gate

开始实现前必须确认：

- 当前工作属于哪个 milestone。
- 是否是用户可见变更。
- 是否需要版本号变更。
- 是否会影响安装包、网站下载、自动更新或发布说明。

### 2. Implementation Gate

实现期间必须保持：

- 不引入与 milestone 无关的大规模重构。
- 不把独立工具拆出为新产品，除非 milestone 明确要求。
- 不删除 `website/software/` 中的安装包兜底文件。

### 3. Validation Gate

合并或发布前至少确认：

- P0 验收项全部通过。
- 版本号三处一致：`package.json`、`src-tauri/Cargo.toml`、`src-tauri/tauri.conf.json`。
- 如产生对外包，安装包、manifest、release notes 一致。
- GitHub Release 文案符合 `docs/RELEASE_GUIDE_CN.md`。

### 4. Release Gate

发布前必须完成：

- Git tag：`vX.Y.Z[-prerelease]`。
- GitHub Release title：`vX.Y.Z[-prerelease] - Short title`。
- 无 emoji，无 em dash。
- 发布说明包含 Summary、Changes、Downloads、Verification、Known Issues。
- 中国大陆下载兜底已验证：`website/software/` 文件和 `latest*.json` 对齐。

## v2.0.0-beta.1 - NAS 转储与桌面工作区

进行中。P0 包括 Compose 主机上的转储与 MHL 复核、Linux 挂载卷识别，以及使用合成卡执行转储、故障和恢复验收。P1 包括桌面导航与任务队列改版。基础版本 2.0.0，测试后缀 beta.1。本轮交付本机验证与测试包，功能范围敲定后另行决定稳定发布。云交付属于独立里程碑。

## v2.0.0-beta.2 - NAS 复制进度与断点续传

本轮 P0 是逐文件与总体复制进度、实测速率、复制剩余时间，以及容器重启后继续同一归档和作业。验收要求在复制途中重启真实容器，独立复核文件内容和已完成文件的保留情况，再连续跑两轮优化构建压力测试。仅交付本机 NAS 测试镜像，基础版本 2.0.0，预发行后缀 beta.2。

本地 Docker 衍生包 `2.0.0-beta.2-glass` 采用已确认的电脑版组件样式，沿用 beta.2 的转储引擎与数据格式。两种架构分别验证实际容器、共享静态资源和续传。

## v2.0.0-beta.3 - NAS 多目标工作台

用户可见功能与本地 Docker 测试版。基础版本仍为 2.0.0，镜像标签为 `2.0.0-beta.3`。包含任务、存储卷、预设三页、左右目录选取、拖拽与键盘操作、独立的目标状态和实际 MHL 复核。支持保留已完成目标的续传。验收使用模拟卡与多个目标目录，覆盖升级、服务重启、跨目标摘要、失联目录和前端操作。后续专业功能分批记录在 [NAS 路线图](ROADMAP_CN.md#nas-工作台与现场流程)。

## v2.0.0-beta.4 - 三端共用桌面界面

本地测试版。Mac、Windows 和 Docker 共用 React 应用和 Vite 资源。Docker 通过访问令牌连接 NAS API，可选择实际挂载目录、执行多目标转储并查看预设、MHL、拍摄日志和报告。

- 共用前端资源已逐字节校验。Chromium 回归通过 68 项，NAS worker 测试通过 10 项。
- ARM64 和 x86-64 Docker 容器均在模拟卡拷至 49% 时强制停止，重启后继续原任务和归档。已完成文件的 inode、修改时间和 SHA-256 保持一致，整卡通过 SHA-256 和 MHL 校验。x86-64 容器在模拟环境运行。
- 2026 年 12 月 4 日在 macOS ARM64 上复跑优化构建的压力测试，17 项全部通过，覆盖多目标、级联、并发、大文件、中断恢复和吞吐基准。
- macOS 通用 DMG 与 Windows x64 NSIS 包均完成归档和内嵌资源检查。桌面端原生安装与启动、铁威马实机部署待验证。

基础版本为 2.0.0，预发行标识为 beta.4。复测命令见 [无外接盘测试](TESTING_CN.md)。

## v2.0.0 - 正式版分发

基础版本 2.0.0，构建移除预发行后缀。官网和桌面应用统一指向最新正式版。验收包括 macOS 与 Windows 安装包、官网和 GitHub 安装包摘要一致、站内备用下载、旧版更新清单兼容及两种架构的 NAS 容器。

## 当前开发方向

当前 milestone 应围绕以下 P0 工作组织：

- 应用内 MHL 验证继续稳定化。
- 云上传队列与慢速网络存储流程。
- Proxy-only 快速审片交付。
- 百度网盘、Google Drive、WebDAV/AList 的完整性验证策略。

具体范围以 `docs/ROADMAP_CN.md` 和当期 GitHub milestone 为准。
