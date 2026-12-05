# DIT Pro NAS 2.0.0

Docker 打开的是 Mac 和 Windows 使用的同一套 DIT Pro 界面。首次需要输入 NAS 的访问令牌，随后进入桌面版任务、存储卷、预设、报告、拍摄日志、MHL 校验和设置。路径选择器浏览容器内已经挂载的目录。

## 准备镜像

在铁威马上确认 Docker Engine 和 Docker Manager 已安装。TOS 7 的对应应用名为 Container Manager。[TOS 7 官方说明](https://help.terra-master.com/docs/TOS7/application/container-manager/)

### 从 GHCR 拉取 / Pull from GHCR

在 NAS 或 Linux 部署主机上运行以下命令。Docker 会自动选择 AMD64 或 ARM64 镜像。

Run the command on the NAS or Linux host. Docker selects the AMD64 or ARM64 image for the host automatically.

```sh
docker pull ghcr.io/willz5/dit-pro-nas:2.0.0
```

配置项目目录中的 `.env` 时，使用下面的镜像地址。

Set this image in the deployment directory's `.env`.

```dotenv
DIT_NAS_IMAGE=ghcr.io/willz5/dit-pro-nas:2.0.0
```

### 导入 .tar 镜像 / Import a .tar archive

NAS 无法访问 GHCR 时，下载与处理器匹配的 `dit-pro-nas_2.0.0_linux-amd64.tar`（x86_64）或 `dit-pro-nas_2.0.0_linux-arm64.tar`（aarch64）。在 Docker Manager 的「镜像 → 本地镜像 → 导入」选择 tar 文件，或用 `docker image load -i <文件名>` 导入。`.env` 使用 `DIT_NAS_IMAGE=dit-pro-nas:2.0.0`。[下载和校验](https://ditpro.negdims.com/docker/?lang=zh)

If the NAS cannot reach GHCR, select the matching AMD64 or ARM64 archive. Load it under **Images → Local Images** in Docker Manager or run `docker image load -i <filename>`. Set `DIT_NAS_IMAGE=dit-pro-nas:2.0.0` in `.env`. [Downloads and checksums](https://ditpro.negdims.com/docker/?lang=en)

自行从源码构建时，在有 Docker Buildx 的电脑上从仓库根目录执行。下面以 x86 型号为例，ARM64 型号请替换 `--platform` 的值。

```sh
docker buildx build --platform linux/amd64 -f nas/Dockerfile -t dit-pro-nas:2.0.0 --load .
docker save -o dit-pro-nas_2.0.0_linux-amd64.tar dit-pro-nas:2.0.0
```

在 Docker Manager 的「镜像 → 本地镜像 → 导入」选择这个 tar 文件。若直接在与 NAS 架构一致的 Docker 主机部署，可运行 `docker build -f nas/Dockerfile -t dit-pro-nas:2.0.0 .`。[铁威马 TOS 6 Docker Manager 文档](https://help.terra-master.com/docs/TOS6/application/docker-manager/)

## 挂载目录和权限

准备三个独立的实际目录。请在 TOS 文件管理器或终端确认绝对路径。归档和状态目录应位于源卡目录树之外。

| 容器路径 | 宿主机内容 | 服务账户权限 |
| --- | --- | --- |
| `/cards` | 源卡的父目录，一级子目录名（例如 `A001`）会出现在菜单中 | 读取并遍历，Compose 以只读挂载 |
| `/archive` | 存放各次转储和 MHL 的独立目录 | 读写 |
| `/state` | 控制台历史、转储数据库和实例锁，使用 NAS 本地卷 | 读写 |
| `/run/secrets/dit_token` | 单独的令牌文件 | 只读 |

源目录要能从容器中直接读取。对后来插入的读卡器，可先挂载到 NAS 再启动项目。如果卡目录没有更新，重新启动项目并刷新列表。服务只列出真实的一级目录，跳过隐藏目录和符号链接。

请使用普通素材文件和目录。预检遇到源卡中的符号链接、FIFO 等特殊节点会报告失败。拷贝过程中已创建的部分归档会保留，便于排查。

容器默认以 UID/GID `10001:10001` 运行。可将 `DIT_UID` 和 `DIT_GID` 改成有上述权限的普通 NAS 账户。授权时请使用宿主机目录的 ACL 或所有权。

在仅管理员可写的项目目录生成一个 64 位十六进制令牌，例如运行下面的命令。使用 NAS 的权限管理让容器账户可读取该文件。登录时将文件内容填入浏览器的「访问令牌」。

```sh
(umask 077 && openssl rand -hex 32 > dit_token)
```

## 创建铁威马项目

将 `nas/compose.yaml` 复制至 NAS 的项目目录，并在同一目录创建 `.env`。将下列示例值替换为实际路径。为方便 Docker Manager 导入，可先在安装了 Docker Compose V2 的环境里用 `docker compose --env-file .env -f compose.yaml config > docker-compose.yml` 展开配置，再上传生成的 YAML。展开文件仅包含令牌文件路径。

以下示例使用导入的 .tar 镜像。从 GHCR 拉取时，把 `DIT_NAS_IMAGE` 改为 `ghcr.io/willz5/dit-pro-nas:2.0.0`。

```dotenv
DIT_CARD_DIR=/Volume1/Footage/Cards
DIT_ARCHIVE_DIR=/Volume1/Footage/Archive
DIT_STATE_DIR=/Volume1/Apps/dit-pro/state
DIT_SECRET_FILE=/Volume1/Apps/dit-pro/dit_token
DIT_UID=10001
DIT_GID=10001
DIT_NAS_IMAGE=dit-pro-nas:2.0.0
DIT_BIND_IP=127.0.0.1
DIT_WEB_PORT=8787
```

在 Docker Manager 进入「项目 → 添加」，填写项目名称与路径，选择展开后的 `docker-compose.yml`，验证 YAML 并应用。在支持 Compose V2 的终端也可以直接执行 `docker compose --env-file .env -f compose.yaml up -d`。[铁威马项目创建步骤](https://help.terra-master.com/docs/TOS6/application/docker-manager/#projects)

默认只在 NAS 回环地址提供 HTTP。通过 SSH 本地转发访问，替换 `nas-user@nas-host` 为实际账户和地址。浏览器打开 [本机工作台](http://127.0.0.1:8787)。

```sh
ssh -N -L 8787:127.0.0.1:8787 nas-user@nas-host
```

也可以把 HTTPS 反向代理指向 NAS 的回环端口，并保留浏览器访问时的原始 Host（含端口）。访问令牌仅保存在当前网页内存中。若轮换令牌文件，请重启项目。

## 操作和中断处理

1. 打开「存储卷」确认容器已识别挂载空间。NAS 选择器显示 `/cards` 下的源文件夹和 `/archive` 下的归档位置。独立盘可在 Compose 中绑定到 `/archive` 的不同子目录。
2. 打开「任务」并新建拷卡。用浏览按钮选源、添加目标，或者加载桌面应用中的工作流预设。NAS 始终对每个目标使用 XXH64、SHA-256、回读校验和 ASC MHL。
3. 在任务卡查看当前文件的进度、复制速度和剩余时间。展开任务可查看各目标和失败原因。Docker 服务负责执行任务，浏览器关闭后继续运行。容器重启后沿用原任务和归档目录，从已完成的文件往后继续。中断时尚未拷完的单个文件会重新写入。
4. 在「报告」和「拍摄日志」查看同一任务的真实记录。导出文件通过浏览器下载。MHL 校验可浏览归档目录或已有清单文件。

## 从现有 NAS 镜像升级

拉取或导入 2.0.0 镜像，把项目中的 `DIT_NAS_IMAGE` 改为对应地址，保留原来的四个宿主机挂载路径、账户权限和令牌。停止旧实例后用相同项目配置启动新版。保留状态目录以继续读取旧任务和预设。若使用已展开的 YAML，需在其中更新 `image`。历史记录与检查点保存在原状态目录。

## 冒烟验证

从仓库根目录任选下面一组命令。原生测试需要 Python 3.9+ 和 Unix 环境，容器测试需要 Docker Engine、Compose V2 和本地镜像。

```sh
cargo build --locked -p dit-pro --no-default-features --features nas --bin dit-nas
python3 nas/test_console.py --worker target/debug/dit-nas
```

```sh
docker build -f nas/Dockerfile -t dit-pro-nas:2.0.0 .
python3 nas/test_console.py --image dit-pro-nas:2.0.0 --evidence nas-restart.json
python3 nas/test_workspace.py --image dit-pro-nas:2.0.0
npm ci && npm run build
python3 nas/test_shared.py --image dit-pro-nas:2.0.0 --dist dist
```

两种模式均通过 HTTP 检查认证、同源提交、可选源目录、真实转储、MHL 复核、归档内容变更后的失败状态，以及复制途中重启后从原归档继续。检查已完成文件的 inode、纳秒修改时间和独立 SHA-256，最后复核整卡与 MHL。`test_shared.py` 额外逐字节比较桌面构建资源，并测试真实双目标及报告导出。容器模式使用随附 Compose 文件。测试只在临时目录创建、改动和清理测试素材。
