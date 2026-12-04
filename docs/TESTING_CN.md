# 无外接盘测试

从仓库根目录运行。需要项目固定的 Rust 工具链、Python 3.9+、Node.js 22 或兼容版本，以及对应平台的 Tauri 开发依赖。首次执行前运行 `npm ci` 和 `npx playwright install chromium`。Linux 所需的系统库见 [Tauri 官方说明](https://v2.tauri.app/start/prerequisites/)。

```sh
python3 scripts/qualify.py --stress-runs 2
```

脚本按顺序运行检查，失败时返回非零状态，将每个步骤的命令、退出码、耗时和日志写入本次独立的 `output/qualification/` 子目录。压力测试在系统临时目录生成和清理文件。该卷建议至少预留 12 GiB，Rust 构建缓存另占空间。使用普通用户运行，以便文件权限故障用例能够模拟只读文件。Windows 使用 `python`，NAS Web 服务的验证在 Linux 或 macOS 执行。

| 单独执行 | 检查内容 |
| --- | --- |
| `--suite desktop` | Rust 格式、Clippy、库和集成测试。合成卡使用真实文件拷贝、双目标级联、独立计算的 SHA-256、应用内 MHL 和重开后的 SQLite。 |
| `--suite ui` | ESLint、TypeScript、Vite 生产构建和 Chromium 界面流程。浏览器演示数据用于交互验证。 |
| `--suite nas` | 用关闭桌面依赖的 Rust worker 实际转储，启动 Web 服务，从 HTTP 登录到复核，修改副本确认检测失败，重启检查历史与中断状态。 |
| `--suite stress --stress-runs 2` | 优化构建下重复执行多目标、级联、大文件、并发、取消与恢复、哈希和拷贝吞吐基准。 |

只复跑一轮压力测试时，使用 `python3 scripts/qualify.py --suite stress --stress-runs 1`。

## NAS 半程硬重启与共用界面复验

在 Linux Docker 主机上加载待验架构的本地 tar 后执行。容器引擎和测试脚本需访问同一组临时目录，并至少预留 2 GiB。测试创建独立的 Compose 项目、临时源卡、状态库和归档，使用随机回环端口。中断用例为容器分配半颗 CPU，以便稳定观察拷贝中段。

```sh
python3 nas/test_console.py --image dit-pro-nas:2.0.0 --evidence output/nas-restart.json
python3 nas/test_workspace.py --image dit-pro-nas:2.0.0
npm run build
python3 nas/test_shared.py --image dit-pro-nas:2.0.0 --dist dist
```

复制进入中段后，测试以 `SIGKILL` 停止容器并检查退出码 137。它以磁盘上未写完的文件长度确定中断点，移开源卡并重新启动容器，再插回原卡，等待自动续传。通过条件包括原作业、任务及归档标识一致，已完成文件的 inode、纳秒修改时间和 SHA-256 一致，全部目标摘要正确且 MHL 复验通过。证据 JSON 保存断点、速度与 ETA 样本和恢复前后记录。如本机还有 beta.1 镜像，可加 `--legacy-image dit-pro-nas:beta` 验证升级恢复。两个镜像的源、目标和状态路径须沿用同一绑定配置。

模拟运行 x86-64 镜像时，可为中断用例指定 `--fixture-mib 512`。共用界面测试要求 `dist` 来自构建镜像时用的同一份前端源码。脚本逐字节核对容器提供的构建资源，并执行实际双目标转储、MHL 校验和报告导出。

## 验收依据

- 1,000 个文件写往两份目标，验证拷贝内容、任务数及 MHL 链；5 个 500 MiB 文件由两份目标逐一复核。级联覆盖最多四个目标，以及复制时中断后恢复。
- 模拟失败覆盖目标只读、源消失、文件被改动、空间预检、数据库写入中断和清单错误。空清单、无可校验文件和校验失败应保留可区分的结果。
- 性能比较需要相同输入、配置、构建模式和主机。记录缓存状况和是否有其他构建同时运行。SQLite 建队耗时、内存哈希吞吐和文件复制吞吐分别记录。
- 目标平台另验安装与运行。Mac、Windows 和 Linux 桌面需确认安装包、应用启动和存储卷列表。NAS 在对应处理器架构上运行真实 Compose 流程，参见 [NAS 部署说明](../nas/README.md)。

这些检查可作为日常回归入口。机型专属 USB 断连行为、TOS ACL、实际 SMB/NFS 链路和盘阵列吞吐，需要在相应环境中记录。

## Linux 原生 SMB 选测

在 Linux 测试机准备匹配 CPU 架构的 `dit-nas`、Samba 服务程序 `smbd`、`cifs-utils`、`iproute2` 和 `util-linux`。下面的选测需要管理员权限来创建独立网络、挂载和进程命名空间。它在临时内存盘生成 4 MiB 随机文件，启动仅监听隔离回环接口的 Samba 实例，再用内核 CIFS 客户端挂载 SMB 3.1.1。转储后会重验 MHL、逐字节比较 Samba 服务端收到的文件，并打印两端 SHA-256。

```bash
cargo build --locked --release -p dit-pro --no-default-features --features nas --bin dit-nas
sudo timeout 90s scripts/test-linux-smb.sh target/release/dit-nas
```

如已导入交付的 NAS 镜像，可以把上述二进制路径替换为该镜像里 `/usr/local/bin/dit-nas` 的本地副本。同机回环结果用于判断协议兼容性；实体设备和交换机的吞吐量需要在目标硬件上测量。

Linux 桌面在对应架构的 Debian / Ubuntu 环境安装 Tauri 开发依赖并运行 `npm ci` 后，可执行 `scripts/build-linux-deb.sh` 生成 2.0.0 安装包。产物保存在 `output/linux/`。内部候选构建可指定 `DIT_PRE_RELEASE=rc.1`，生成的 Debian 包以 `~rc.1` 后缀排在正式版之前。
