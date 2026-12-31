# Kura

Kura 是基于 [Afilmory](https://github.com/Afilmory/Afilmory) 的自托管摄影画廊。

## Docker

| 方式 | 启动命令 | 管理后台 |
| --- | --- | --- |
| [部署](compose.yaml) | `docker compose up -d` | [localhost:8080](http://localhost:8080/platform/) |
| [源码开发](compose.dev.yaml) | `docker compose -f compose.dev.yaml up -d` | [localhost:8081](http://localhost:8081/platform/) |

未设置 `KURA_SETUP_TOKEN` 时，首次启动后读取初始化令牌。开发时在 `compose` 后加 `-f compose.dev.yaml`。

```sh
docker compose exec kura sh -c 'cat "$KURA_DATA/setup-token"'
```

## 本地启动

需要 sh、Rust 1.95+、C 编译器、Node.js 26（含 npm）、tar 和 ExifTool（或 Perl）。

```sh
./build.sh && ./run.sh
```

首次启动后，另开终端运行 `cat data/setup-token` 获取[管理后台](http://localhost:8080/platform/)的初始化令牌。
再次启动只需运行 `./run.sh`。

## 首次使用

在管理后台输入初始化令牌创建站主账号，上传照片后即可在首页查看画廊。

## 照片存储与处理

后台的「任务」按批次显示「上传原图」和「处理照片」。点开「照片明细」可以查看文件名、当前状态、更新时间和失败原因。上传和处理使用独立队列，上一批仍在生成缩略图时可以继续上传。

- 右下角的进度和计数跟随浏览器发送的字节。原图写入正式路径后才算上传成功。实况照片和配对视频合计为一项。
- 原图保存成功后，后台读取原件、提取 EXIF 并生成缩略图和分享图。处理完成后照片才会在画廊中发布。
- 同批中成功保存的照片会继续处理。重试只操作失败的项目。处理失败时原图仍在图库存储中，重试直接读取原图。移除处理失败记录后，后续同步可以再次导入该原图。
- 已完成的任务及明细在超过 30 天后随任务清理。升级前已完成的上传只有批次记录。

本地图库和 S3 使用相同的目录结构，路径相对于图库根目录或配置的前缀。

| 路径 | 内容 |
| --- | --- |
| 用户选择的目录和文件名 | 原图和配对视频，已有路径保持不变 |
| `.kura/thumbnails/` | 缩略图 |
| `.kura/previews/` | 分享预览图 |
| `.kura/uploads/` | 正在接收或等待上传重试的文件，保存成功或丢弃上传任务后清理 |

请为 Kura 保留 `.kura/` 目录。同步会跳过该目录。存储需要列出、读取、写入和删除权限，包括对 `.kura/` 的访问。S3 还需支持分段上传和桶内条件复制。建议使用私有桶，通过 Kura 的媒体接口访问图片。

使用 S3 时，浏览器通过 Kura 流式上传到桶内，校验完成后在桶内复制到正式路径。解码时按需下载单张原图到 `KURA_DATA/staging`，用完即清理。旧版 `KURA_DATA/cache` 中的预览仍可读取，重新处理对应照片后迁移至当前存储。升级前请备份数据目录和图库，切勿直接删除旧缓存或待重试文件。

## 运行配置

- 使用 **Docker Compose** 时，可将 [`.env.example`](.env.example) 复制为 `.env`，编辑后重新运行启动命令。
- **本地启动**不会自动读取 `.env`，请先用 `export` 设置环境变量，再运行 `./run.sh`。

| 环境变量 | 本地默认值 | 容器内默认值 | 说明 |
| --- | --- | --- | --- |
| `KURA_ORIGIN` | `http://localhost:8080` | `http://localhost:8080`（开发用 `8081`） | 浏览器访问地址，含协议和非默认端口，不带路径。使用反向代理时填写对外地址。 |
| `KURA_BIND` | `127.0.0.1:8080` | `0.0.0.0:8080` | 服务监听地址。修改容器内端口时，需同步修改对应 Compose 文件中 `ports` 的目标端口。 |
| `KURA_UPLOAD_MB` | `128` | `128` | 上传和同步时的单文件大小上限，范围为 1–2048 MiB。 |
| `KURA_DATA` | `data` | `/data` | 存放 SQLite 数据库、处理临时文件、旧版缓存和初始化令牌。 |
| `KURA_PHOTOS` | `photos` | `/photos` | 本地照片根目录，与 `KURA_DATA` 不能相同或相互包含。 |
| `KURA_WEB` | `dist` | `/app/dist` | 画廊和管理后台的静态文件目录。 |
| `KURA_SETUP_TOKEN` | 自动生成 | 自动生成 | 自定义令牌至少 16 字节。自动生成的令牌保存在 `KURA_DATA` 下的 `setup-token` 文件中。 |
| `KURA_PASSWORD_LOGIN` | 跟随后台 | 跟随后台 | 初始为 `true`，允许密码登录。设为 `false` 前须启用 OIDC。 |
| `KURA_OIDC_ISSUER` | 未设置 | 未设置 | 身份服务的签发者地址，不含 `/.well-known/openid-configuration`。 |
| `KURA_OIDC_CLIENT_ID` | 未设置 | 未设置 | OIDC 客户端 ID，与签发者地址一起设置。 |
| `KURA_OIDC_CLIENT_SECRET` | 未设置 | 未设置 | OIDC 客户端密钥，公共客户端可留空。 |
| `KURA_OIDC_NAME` | `OIDC` | `OIDC` | 后台登录按钮显示的名称。 |
| `KURA_OIDC_SUBJECT` | 未设置 | 未设置 | 指定站主的 `sub`。若该签发者尚未绑定站主，留空时会绑定首个成功登录的账号。 |
| `KURA_GITHUB_ID` | 未设置 | 未设置 | GitHub OAuth 应用的客户端 ID，用于访客登录后发表评论。 |
| `KURA_GITHUB_SECRET` | 未设置 | 未设置 | GitHub OAuth 应用的客户端密钥，与 `KURA_GITHUB_ID` 一起设置。 |
| `EXIFTOOL_PATH` | `exiftool` | `exiftool` | ExifTool 可执行文件路径。`run.sh` 在系统中找不到 ExifTool 时使用画廊自带的版本。 |
| `RUST_LOG` | `kura=info` | `kura=info` | 日志过滤规则。 |

容器内使用绝对路径。数据和照片目录需允许 UID 10001 写入，前端文件需位于 `KURA_WEB` 下。

初始化令牌、密码登录开关、OIDC 和 GitHub 配置均支持从文件读取。
在变量名后加上 `_FILE` 并指定路径，例如 `KURA_OIDC_CLIENT_SECRET_FILE=/run/secrets/oidc`。
同时设置两种形式时，文件内容优先。
使用 Compose 时，需挂载文件并在 `services.kura.environment` 中显式设置对应的 `_FILE` 变量。

**登录回调地址**

- OIDC 站主登录使用 `${KURA_ORIGIN}/api/admin/oidc/callback`。
- GitHub 访客登录使用 `${KURA_ORIGIN}/api/auth/callback/github`。

## 致谢

- [Afilmory](https://github.com/Afilmory/Afilmory)

## 版权

© 2026 Kura contributors

Kura 采用 [MIT 许可证](LICENSE)。Afilmory 的版权和许可见[第三方声明](THIRD_PARTY_NOTICES)。
