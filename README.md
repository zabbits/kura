# Kura

Kura 是基于 [Afilmory](https://github.com/Afilmory/Afilmory) 的自托管摄影画廊。

## Docker 部署

```sh
docker compose up -d --build
```

未设置 `KURA_SETUP_TOKEN` 时，首次启动后读取自动生成的初始化令牌。

```sh
docker compose exec kura sh -c 'cat "$KURA_DATA/setup-token"'
```

端口映射、卷挂载和镜像名在 [`compose.yaml`](compose.yaml) 中设置。
默认仅监听宿主机的 `127.0.0.1:8080`。
挂载宿主机照片目录时，需允许 UID 10001 读写。
使用预构建镜像时，将 `image` 改为镜像地址，运行 `docker compose up -d --no-build --pull always`。

**从旧版升级**时，请先把 `.env` 中自定义的端口映射、镜像名和宿主机照片目录迁移到 `compose.yaml`。

## 本地启动

需要 sh、Rust 1.95+、C 编译器、Node.js 26（含 npm）、tar 和 ExifTool（或 Perl）。

```sh
./build.sh && ./run.sh
```

使用默认配置时，首次启动后另开终端运行 `cat data/setup-token` 获取初始化令牌。
再次启动只需运行 `./run.sh`。

## 首次使用

打开[管理后台](http://localhost:8080/platform/)，输入初始化令牌创建站主账号，上传照片后即可[查看画廊](http://localhost:8080/)。

## 运行配置

- 使用 **Docker Compose** 时，将 [`.env.example`](.env.example) 复制为 `.env`，编辑后运行 `docker compose up -d`。
- **本地启动**不会自动读取 `.env`，请先用 `export` 设置环境变量，再运行 `./run.sh`。

| 环境变量 | 本地默认值 | 容器内默认值 | 说明 |
| --- | --- | --- | --- |
| `KURA_ORIGIN` | `http://localhost:8080` | `http://localhost:8080` | 浏览器访问地址，含协议和非默认端口，不带路径。使用反向代理时填写对外地址。 |
| `KURA_BIND` | `127.0.0.1:8080` | `0.0.0.0:8080` | 服务监听地址。修改容器内端口时，需同步修改 `compose.yaml` 中 `ports` 的目标端口。 |
| `KURA_UPLOAD_MB` | `128` | `128` | 上传和同步时的单文件大小上限，范围为 1–2048 MiB。 |
| `KURA_DATA` | `data` | `/data` | 存放 SQLite 数据库、缓存、暂存文件和初始化令牌。 |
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

在容器中，`KURA_DATA`、`KURA_PHOTOS` 和 `KURA_WEB` 需填写绝对路径。
修改这些路径后，运行 `docker compose up -d --build` 重建镜像。
使用预构建镜像时，数据和照片目录需允许 UID 10001 写入，前端文件需位于 `KURA_WEB` 下。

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
