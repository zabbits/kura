# Kura

Kura 是基于 [Afilmory](https://github.com/Afilmory/Afilmory) 的自托管摄影画廊。

## Docker 部署

在仓库根目录运行以下命令：

```sh
docker compose up -d --build
docker compose exec kura cat /data/setup-token
```

## 本地启动

构建需要 Rust 1.95+、C 编译器、Node.js 26（含 npm）和 tar。读取照片元数据需要 ExifTool。未安装系统版时，以下命令会使用画廊依赖中的版本，需要 Perl。

在仓库根目录构建画廊和管理后台，然后启动服务。

```sh
afilmory=$(node gallery/fetch.mjs)
npx --yes pnpm@12.3.2 --dir "$afilmory" install --ignore-scripts --frozen-lockfile \
  --filter '@afilmory/web...' --filter '@afilmory/monorepo...'
node gallery/build.mjs
npx --yes pnpm@12.3.2 --dir dashboard install --ignore-scripts --frozen-lockfile
npx --yes pnpm@12.3.2 --dir dashboard build

if [ -z "${EXIFTOOL_PATH:-}" ] && ! command -v exiftool >/dev/null; then
  export EXIFTOOL_PATH="$afilmory/node_modules/.pnpm/node_modules/exiftool-vendored.pl/bin/exiftool"
fi
cargo run --release --locked
```

首次启动后，另开终端运行 `cat data/setup-token` 获取初始化令牌。下次可直接运行 `./target/release/kura`。若使用画廊自带的 ExifTool，请在新终端中重新设置 `EXIFTOOL_PATH`。

## 首次使用

打开[管理后台](http://localhost:8080/platform/)，输入初始化令牌创建站主账号，上传照片后即可[查看画廊](http://localhost:8080/)。

## 运行配置

在本机访问时可直接使用默认配置。如需修改，按启动方式设置环境变量。

- 使用 **Docker Compose** 时，在仓库根目录将 [`.env.example`](.env.example) 复制为 `.env`，编辑后运行 `docker compose up -d`。
- **本地启动**时，先用 `export` 设置环境变量，再运行 `./target/release/kura`。Kura 不会自动读取 `.env`。

### 站点与登录

| 环境变量 | 默认值 | 说明 |
| --- | --- | --- |
| `KURA_ORIGIN` | `http://localhost:8080` | 浏览器访问地址，包含协议和非默认端口，不带路径。使用反向代理时填写对外地址。 |
| `KURA_UPLOAD_MB` | `128` | 上传和同步时的单文件上限，单位为 MiB，可设为 1–2048。 |
| `KURA_PASSWORD_LOGIN` | 跟随后台设置，初始为 `true` | `true` 允许密码登录，`false` 仅允许 OIDC 登录。关闭密码登录前须启用 OIDC。 |
| `KURA_OIDC_ISSUER` | 未设置 | 身份服务的签发者地址，不含 `/.well-known/openid-configuration`。 |
| `KURA_OIDC_CLIENT_ID` | 未设置 | OIDC 客户端 ID，与签发者地址一起设置。 |
| `KURA_OIDC_CLIENT_SECRET` | 未设置 | OIDC 客户端密钥，公共客户端可留空。 |
| `KURA_OIDC_NAME` | `OIDC` | 后台登录按钮显示的名称。 |
| `KURA_OIDC_SUBJECT` | 未设置 | 指定站主的 `sub`。若该签发者尚未绑定站主，留空时会绑定首个成功登录的账号。 |
| `KURA_GITHUB_ID` | 未设置 | GitHub OAuth 应用的客户端 ID，用于访客登录后发表评论。 |
| `KURA_GITHUB_SECRET` | 未设置 | GitHub OAuth 应用的客户端密钥，与 `KURA_GITHUB_ID` 一起设置。 |

站主可在「设置 → 账号」配置 OIDC。通过环境变量配置 OIDC 后，后台对应设置只读。

启用 OIDC 前，请在身份服务中将应用访问权限限定为站主账号。使用 OIDC 时，签发者地址和 `KURA_ORIGIN` 均须使用 HTTPS，本机回环地址除外。

注册回调地址时，将 `${KURA_ORIGIN}` 替换为实际站点地址。

- OIDC 站主登录使用 `${KURA_ORIGIN}/api/admin/oidc/callback`。
- GitHub 访客登录使用 `${KURA_ORIGIN}/api/auth/callback/github`。

### Docker Compose 专用配置

| 变量 | 默认值 | 说明 |
| --- | --- | --- |
| `KURA_LISTEN` | `127.0.0.1` | 宿主机监听地址，默认仅本机可访问。 |
| `KURA_PORT` | `8080` | 宿主机端口。若浏览器访问端口随之改变，请同步修改 `KURA_ORIGIN`。 |
| `KURA_LOCAL_VOLUME` | `library` | 挂载到 `/photos` 的照片卷。也可填写宿主机绝对路径，需允许容器用户 UID 10001 读写。 |
| `KURA_IMAGE` | `kura:local` | 镜像名称和标签。使用预构建镜像时运行 `docker compose up -d --no-build --pull always`。 |

### 服务进程

默认的 [Compose 配置](compose.yaml) 不会将本节变量从 `.env` 传入容器。如需覆盖，请在 `services.kura.environment` 中显式设置。

| 环境变量 | 本地默认值 | 容器内默认值 | 说明 |
| --- | --- | --- | --- |
| `KURA_BIND` | `127.0.0.1:8080` | `0.0.0.0:8080` | Kura 监听的 IP 地址和端口。 |
| `KURA_DATA` | `data` | `/data` | 存放 SQLite 数据库、缓存、暂存文件和初始化令牌。 |
| `KURA_PHOTOS` | `photos` | `/photos` | 本地照片根目录，与 `KURA_DATA` 不能相同或相互包含。 |
| `KURA_WEB` | `dist` | `/app/dist` | 画廊和管理后台的静态文件目录。 |
| `KURA_SETUP_TOKEN` | 自动生成 | 自动生成 | 自定义初始化令牌，至少 16 字节。自动生成的令牌保存在 `KURA_DATA` 下的 `setup-token` 文件中。 |
| `EXIFTOOL_PATH` | `exiftool` | `exiftool` | ExifTool 可执行文件路径，默认在 `PATH` 中查找。 |
| `RUST_LOG` | `kura=info` | `kura=info` | 日志过滤规则。 |

初始化令牌、密码登录开关、OIDC 和 GitHub 配置均支持从文件读取。在变量名后加上 `_FILE` 并指定路径，例如 `KURA_OIDC_CLIENT_SECRET_FILE=/run/secrets/oidc`。同时设置两种形式时，文件内容优先。使用容器时需挂载文件并传入容器内路径。

### 管理后台

- 在「设置 → 存储」选择本地目录（默认）或 S3 兼容存储。
- 在「设置 → 照片处理」调整缩略图长边（默认 960 像素）、JPEG 画质（默认 85）和自动同步间隔（默认关闭）。

## 致谢

- [Afilmory](https://github.com/Afilmory/Afilmory)

## 版权

© 2026 Kura contributors

Kura 采用 [MIT 许可证](LICENSE)。Afilmory 的版权和许可见[第三方声明](THIRD_PARTY_NOTICES)。
