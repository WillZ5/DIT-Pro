# 更新规划

[English](ROADMAP.md) | [中文](ROADMAP_CN.md)

本文档记录当前版本线的开发进度、待验证事项和后续规划。

## NAS 工作台与现场流程

| 阶段 | 优先安排 | 验收 |
| --- | --- | --- |
| v2.0.0-beta.3 | NAS 查看实际挂载、左右浏览源与目标目录、拖拽或键盘选路径、工作流预设、任务列表、逐目标校验和复核。 | 两个目标各自生成 MHL。浏览器关闭、服务重启或目标临时不可用时，已通过的目标保留原样，任务只报告实际完成结果。 |
| v2.0.0-beta.4 本地测试 | Mac、Windows 和 Docker 共用桌面界面。Docker 支持实际挂载路径、预设、多目标转储、MHL、拍摄日志和报告。 | 本地 ARM64 容器及模拟运行的 x86-64 容器均通过重启续传测试，已完成文件保留原样。见 [beta.4 里程碑](MILESTONES_CN.md#v200-beta4---三端共用桌面界面)。 |
| 目标平台实测 | 安装并启动 Mac、Windows 包，在铁威马运行 Compose 部署。 | 核对桌面端权限与存储卷识别，以及铁威马的目录权限、实际存储和容器重启行为。 |
| 下一轮校验与交接 | 拷贝前扫描总量、预估目标空间和计划路径。独立目标按卷显示，可区分同一盘上的多份副本。批量 MHL 校验、零字节媒体提示、缺失/哈希不符列表、安全复核或补拷、按任务或拍摄日导出报告。 | 仅当必需副本逐个验证完成才显示任务通过。旧文件冲突不会被静默覆盖。报告显示使用的校验算法及失败项。 |
| 下一轮预设与归档 | 项目、拍摄日、机位、卷号命名模板，启动前预览最终路径，预设导入导出，逐卷并发与级联，已验证档案索引和按摘要查副本。 | 重复插卡、重启、跨盘慢速或断线时均可继续，保留源树和摄影机旁车文件。 |
| 后期交付 | 从已校验目标生成代理、缩略图与拍摄日志。独立上传队列支持代理与报告交付，逐项显示远端验证等级。加入项目与素材检索、剪辑软件元数据导出。 | 本地校验和交付分别计时。云盘不可用时，本地拷贝和恢复仍可继续。 |
| 长期归档与协作 | 自动定期复核、磁带或离线介质目录索引、跨副本查缺、可恢复清单、团队只读状态和通知。 | 用历史库模拟归档离线和损坏，可定位可读副本，并验证恢复内容。 |

参考功能来自供应商和开源项目的公开资料。

- Hedge OffShoot 的磁盘选择和传输列表把源、目标、当前文件、移动平均速度与预估时间放在同一条任务记录。整理规则支持日期、计数器和项目等目录要素。校验有独立策略，并支持批量复核 MHL、零字节及缺失文件提示。[工作流](https://docs.hedge.video/offshoot/overview) · [命名要素](https://docs.hedge.video/offshoot/features/elements) · [校验](https://docs.hedge.video/offshoot/features/verification)
- KOCARD 有多路径备份、哈希、分场景转码、按任务筛选报告和通知。它的官方页面提供商业授权。开源工作流同时参考 OffloadMaster 和 ingest 的目录模板、设备识别与重复入库处理。[KOCARD](https://www.kocard.net/software/kocardDit/index.html) · [OffloadMaster](https://github.com/rehedon/offloadmaster) · [ingest](https://github.com/hktkzyx/ingest)
- ShotPut Pro 使用预设保存目标、目录规则和校验，PDF 报告带缩略图与元数据。Pomfort Silverstack 用素材库关联复制、元数据、QC 和交接报告。YoYotta 可索引 LTFS 磁带并输出目录校验报告。[ShotPut Pro](https://www.imagineproducts.com/storage/544/ShotPut-Pro-Spec-Sheet-2025.pdf) · [Silverstack XT](https://pomfort.com/silverstackxt/features/) · [YoYotta](https://yoyotta.com/help/indexLTFS.html)

## 当前结论

百度网盘同步、Google Drive 同步和通用 WebDAV/AList 同步不能直接按“拷卡流水线的最后一步”上线。云端是慢速、不稳定、可重试的网络存储，必须和本地拷卡解耦。

当前上线标准：

- 本地拷贝、校验、MHL 生成完成后，应尽快释放原素材盘。
- 云上传从已校验的目的盘读取，不能继续占用原素材盘。
- 云上传必须有独立队列、断点续传、暂停、取消、重试、限速和并发控制。
- 每个远端对象必须有明确的完整性状态：已哈希校验、仅大小校验、或需要回读复核。
- Proxy-only 上传要成为一等功能，用于快速发给剪辑、导演、DIT 或制片核对。

## P0：云上传队列重构

目标：把云同步从拷卡任务的附属步骤改成独立后台队列。

计划内容：

- 新增持久化上传任务：`cloud_upload_jobs`、`cloud_upload_items`、`cloud_upload_parts`、`cloud_upload_events`。
- 上传任务从本地已验证目标盘、Proxy 缓存或报告目录读取文件。
- 本地 offload 完成并通过校验后，即可卸载或释放源素材盘。
- 上传 worker 支持暂停、继续、取消、失败重试、指数退避、应用重启后恢复。
- 队列支持全局限速、单 provider 并发、单任务并发、磁盘读取并发限制。
- UI 提供上传队列视图，展示每个对象的上传、校验、失败与重试状态。

必须验证的行为：

- 一个云上传运行时，新建本地拷卡任务不应被阻塞。
- 一个云上传运行时，新建第二个云上传任务应进入队列或按并发策略执行。
- 上传过程中取消任务，应在当前分片边界内停止并保留可恢复状态。
- 应用退出或崩溃后重启，未完成上传任务可继续。

## P0：Proxy-only 快速审片交付

目标：把“只上传 Proxy”做成独立的交付模式，而不是完整云备份的附属选项。

上传模式：

- `只上传 Proxy`：只上传代理文件，优先用于快速审片与跨部门核对。
- `上传 Proxy + 报告`：上传代理文件、缩略图、Rushes Log、任务报告。
- `上传 MHL + 报告`：只上传校验资料，不上传素材或 Proxy。
- `完整云备份`：上传原素材、Proxy、MHL、报告和缩略图。

对象类型：

- `Original`：原素材。
- `Proxy`：代理文件。
- `MHL`：ASC MHL 清单与链文件。
- `RushesLog`：素材日志。
- `Thumbnail`：缩略图。
- `Report`：HTML/TXT/JSON 报告。

交互要求：

- Proxy-only 任务可以从已完成 offload 生成，也可以在 Proxy 生成完成后立即进入云上传队列。
- Proxy-only 不阻塞本地拷卡，不要求完整原素材云上传完成。
- 每个 Proxy 上传后仍要有完整性状态，不能只显示“已上传”。
- UI 需要清楚区分“审片交付”和“完整云备份”，避免用户误以为 Proxy-only 等同于素材归档。

## P0：云端完整性验证策略

目标：不同 provider 采用不同强度的校验，UI 必须诚实呈现校验等级。

通用策略：

- 本地为每个上传对象生成 manifest，至少包含路径、大小、mtime、SHA-256、MD5。
- 上传前记录源文件 hash；上传后记录远端 size、etag、provider hash、分片 hash 或回读 hash。
- 远端无法提供可信 hash 时，默认不能标记为“强校验通过”。

Google Drive：

- 使用 resumable upload。
- 上传完成后读取 file metadata。
- 可用时比对 `md5Checksum` 和 size；视频转码或 Google-native 文件不纳入强 hash 判断。

百度网盘：

- 使用官方分片上传流程：precreate、分片 upload、create。
- 本地记录 block md5 列表和整文件 md5。
- create 后比对远端 size、fs_id、md5 或 provider 可返回的等价字段。

WebDAV / AList：

- 只能假设基础能力为 write、read、list、stat。
- 上传后至少比对远端 size。
- 如果配置开启“回读复核”，下载远端对象流并重新计算 hash；否则标记为“仅大小校验”。

## P1：Provider 支持

- Google Drive：OAuth、resumable upload、metadata hash 校验、共享链接生成。
- 百度网盘：官方 API provider、分片上传、秒传能力检测、token 刷新。
- S3：multipart upload、etag 解释、可选 checksum header。
- WebDAV/AList：保持实验性支持，并在 UI 中标记校验能力限制。

## P1：队列与通知体验

- 上传队列支持按素材日、项目、目的地、对象类型筛选。
- 支持“上传完成后发送邮件/飞书/Slack 通知”。
- 支持生成只包含 Proxy 链接和报告链接的交付摘要。
- 支持凭据迁移到系统 Keychain，配置文件不保存明文 token。

## 验收测试清单

- 慢速 provider 模拟：限速、抖动、断连、超时、429/5xx 重试。
- 本地拷卡完成后释放源盘，云上传继续从目的盘读取。
- 云上传进行中添加新本地任务，本地任务可正常扫描、拷贝、校验、生成 MHL。
- 云上传进行中添加新云上传任务，队列状态和并发限制符合配置。
- Proxy-only 任务只上传 Proxy/报告类对象，不上传原素材。
- 校验失败触发重试；超过重试次数后状态为失败并保留诊断信息。
- 应用重启后恢复未完成上传，不重复上传已完成且校验通过的对象。
