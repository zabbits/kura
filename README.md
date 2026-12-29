# Kura

Kura（蔵）是个人自托管摄影画廊。一个 Rust 服务提供 [Afilmory 画廊](https://github.com/Afilmory/Afilmory)、独立的中英文管理后台和 API。照片可保存在本地目录或 S3 兼容存储，索引和站点设置保存在 SQLite。

站主可以直接上传、编辑和发布照片，画廊刷新后即可看到变更。Kura 面向一位站主、一个公开站点，运行时无需 Node.js 或独立的数据库服务。

## 用 Docker Compose 启动

在 Kura 仓库根目录执行以下命令。需要 Docker Compose 和 BuildKit。首次构建会联网下载并校验[锁定版本的 Afilmory 源码](gallery/upstream.json)，安装依赖并构建镜像。无需另外克隆 Afilmory。

```sh
docker compose up -d --build
docker compose exec kura cat /data/setup-token
```

1. 打开 [管理后台](http://localhost:8080/platform/)，输入刚才读取的一次性令牌，创建站主邮箱、密码和画廊名称。站主密码至少 10 个字符。初始化成功后令牌失效，令牌文件会被删除。
2. 在「全部照片」选择「上传照片」，也可以直接拖入多张图片。填写可选目录和标签，在「任务」查看进度。
3. 打开 [画廊](http://localhost:8080/) 查看结果。已经打开的画廊页面刷新后会读取新照片。

**请先确认哪些原件可以公开。** 处理成功的照片、原件及拍摄位置均可由访客查看和下载。文件名、目录名、EXIF 和 XMP 区域信息也可能公开。要隐藏 GPS 等信息，请在上传或放入同步目录前清除它们。

默认只监听宿主机的 `127.0.0.1:8080`。若使用反向代理、其他端口或局域网地址，在仓库根目录复制 `.env.example` 为 `.env` 并修改相应字段，然后运行 `docker compose up -d`。浏览器地址必须与 `KURA_ORIGIN` 一致，包括协议和非默认端口。使用默认配置时请通过 `localhost` 访问。

## 存储和发布

### 本地目录

默认使用 Compose 命名卷 `library`，挂载到 `/photos`。要管理已有的目录，在 `.env` 中指定 `KURA_LOCAL_VOLUME=/srv/gallery`，并让容器内 UID 和 GID 10001 对该目录有读写权限。容器以普通用户运行，根文件系统只读。数据库和照片请使用互不包含的目录。

在「设置 → 存储」选择本地目录和可选前缀。例如前缀 `travel/2026` 对应 `/photos/travel/2026`。保存后点击「同步存储」导入现有照片。扫描递归处理子目录，跳过隐藏路径和符号链接。目录名和 XMP 关键词会成为标签。本地写入使用隐藏的 `.kura-tmp` 目录。

### S3 兼容存储

在「设置 → 存储」选择 S3，填写已存在的桶、区域、Access Key ID 和密钥。AWS S3 可以留空服务地址。自建服务填写容器内可访问的 HTTP(S) 地址，例如 `http://rustfs:9000`。地址只填服务端点，桶名和目录前缀分别填写。按服务要求选择路径式或虚拟主机式访问。

- 使用 OpenDAL 从服务端访问私有桶。浏览器通过 Kura 读取媒体，站点无需公开桶或下发签名密钥。
- 测试连接会尝试列举对象。上传和管理还需要对指定前缀的读取、写入、分段上传与删除权限。建议使用独立前缀，并确保服务支持条件写入和 Range 读取。
- 已保存的密钥不会返回给浏览器。更换端点、桶、区域、访问方式或 Access Key ID 时请重新填写密钥。
- 同一时间启用一个存储源。切换源或前缀会切换索引，原件不会自动搬迁。切回原来的源时可继续使用已有的索引和编辑记录。更换本地卷后请重新同步。

### 日常操作

| 操作 | 效果 |
| --- | --- |
| 上传 | 原件经校验、生成预览并写入存储。遇到同路径不同内容的文件会报告冲突。批量上传可在「任务」重试失败项或丢弃未完成的暂存文件。 |
| 同步存储 | 增量处理新增和变化的原件。完整列举成功后，将找不到的文件标为「原件缺失」。原路径恢复后再次同步即可找回。 |
| 编辑 | 单击照片修改标题、说明和标签。使用勾选框和 Shift 连选批量调整标签。手动编辑独立保存在 SQLite 中，重新处理时保留，不改写原件。 |
| 重新处理 | 重读元数据，重新生成缩略图、ThumbHash 和分享图。可在「设置 → 照片处理」调整尺寸与质量后重建全库。 |
| 下架 | 从公开清单撤下，原件留在存储中。常规同步会跳过已下架项。重新上架时如果原件已变更或丢失，请检查文件并同步。 |
| 删除原件 | 从「已下架」或「原件缺失」发起永久删除。删除原件、未共享的配对视频以及编辑和互动记录。此操作无法在后台撤销。 |

自动同步默认关闭。在「设置 → 照片处理」设置非零分钟数后，启动和定时扫描会自动公开新照片。手动同步和自动同步使用同一处理流程。

支持 JPEG、PNG、WebP、GIF、AVIF、HEIC、HEIF、HIF、TIFF 和 BMP。可同时上传同名的 MOV 或 MP4 实况视频，或使用内嵌 Motion Photo 视频的照片。每张照片只支持一种视频来源。原件保留原始编码，预览为 JPEG，原图与视频播放能力取决于客户端解码支持。默认单文件上限 128 MiB，单批最多 200 个文件、总大小最多为单文件上限的 8 倍。单张照片上限为 3 亿像素，单边不超过 100000 像素。

## 站点与访客

「设置 → 画廊」可以调整站点名称、作者、头像、社交链接、强调色、地图投影与样式、区域标记及备案信息。站点使用 Afilmory 的 MapLibre 地图，默认样式会请求第三方地图资源，可改为自己的样式地址。

浏览量和表情由服务端记录。站主可用后台会话进入画廊发表评论。若要开放访客评论，请启用照片评论，设置 `KURA_GITHUB_ID` 和 `KURA_GITHUB_SECRET` 后重启服务。GitHub OAuth 应用的回调地址为 `https://你的域名/api/auth/callback/github`。访客只能参与评论，无法访问管理接口。站主可在「评论」删除内容。

## 配置

Compose 读取仓库根目录的 `.env`。原生进程直接读取环境变量。服务提供 `/healthz` 供健康检查。

| 配置 | 默认值 | 用途 |
| --- | --- | --- |
| `KURA_ORIGIN` | `http://localhost:8080` | 站点外部地址，不带路径。用于同源校验、会话 Cookie、分享链接、RSS 和登录回调。 |
| `KURA_LISTEN`、`KURA_PORT` | `127.0.0.1`、`8080` | Compose 发布到宿主机的地址与端口。 |
| `KURA_LOCAL_VOLUME` | `library` | Compose 照片卷，可换为宿主机绝对路径。 |
| `KURA_UPLOAD_MB` | `128` | 单文件大小上限，单位 MiB，范围 1 至 2048。同步读取的照片也受此限制。 |
| `KURA_GITHUB_ID`、`KURA_GITHUB_SECRET` | 空 | 可选访客登录配置，需同时设置。 |
| `KURA_BIND` | `127.0.0.1:8080` | 原生监听地址。镜像内固定使用 `0.0.0.0:8080`。 |
| `KURA_DATA` | `data` | SQLite、缓存、任务暂存和初始化令牌。容器内为 `/data`。 |
| `KURA_PHOTOS` | `photos` | 本地图库根目录。容器内为 `/photos`。 |
| `KURA_WEB` | `dist` | 画廊和后台的构建输出。容器内为 `/app/dist`。 |
| `EXIFTOOL_PATH` | `exiftool` | 原生运行时的 ExifTool 路径。 |
| `KURA_SETUP_TOKEN` | 自动生成 | 可选的首次初始化令牌，至少 16 个字符。 |

原生服务支持为初始化令牌和 GitHub 配置设置同名的 `_FILE` 变量，文件优先。使用容器秘密文件时请在自己的 Compose 覆盖文件中挂载并传入对应路径。

反向代理需转发整个域名的根路径，外网部署建议启用 HTTPS。上传入口为 `/api/admin/uploads`，代理请求体上限需覆盖整批文件和表单开销。`/api/admin/events` 是 SSE 长连接，请关闭响应缓冲。请保留 `Range` 头，尊重服务返回的缓存指令，避免缓存带会话的页面和接口。

## 备份和升级

单实例运行，使用 SQLite WAL 和进程锁。数据库位于 `KURA_DATA` 下的 `kura.db`。`data` 卷包含站主密码哈希、会话、**可用于访问 S3 的密钥明文**、评论和编辑信息，请限制访问并加密备份。

1. 等待运行中的任务完成，用 `docker compose stop kura` 停止服务。
2. 备份完整的 `data` 卷和本地照片卷或绑定目录。S3 原件需在对象存储侧单独备份。保留部署配置和 OAuth 凭据。
3. 恢复时使用相同的目录结构、挂载位置和权限。运行 `docker compose up -d --build`，服务会在启动时执行数据库迁移。升级前保留可回退的备份。

请勿使用 `docker compose down -v` 清理部署，它会删除命名卷。切换存储源和下架操作都不能撤回访客此前已下载的原件。

## 原生开发和验证

在仓库根目录运行以下命令。构建需要 Rust 1.95 及以上、Node.js 26、pnpm 12.3.2、Make、tar、C/C++ 工具链、CMake、pkg-config。未安装 pnpm 时，Makefile 会通过 npx 调用指定版本。

运行时需要 libvips 命令行工具和 ExifTool。需要 HEIF / AVIF 时还要安装对应的解码插件。Makefile 优先使用系统 ExifTool，也会从画廊依赖中寻找捆绑的 Perl 版本。

```sh
make install
make run
```

`make run` 构建两套界面和 Rust 发布版，并在当前目录启动服务。首次令牌位于 `data/setup-token`。后续使用 `make serve` 直接运行已有产物，沿用 Makefile 的 ExifTool 路径检测。若直接运行 `./target/release/kura`，请确保 `vips` 和 `exiftool` 可用，或传入 `EXIFTOOL_PATH`。

如需分别构建，可运行 `make server`、`make gallery`、`make dashboard`。画廊与后台产物分别位于 `dist/gallery/` 和 `dist/dashboard/`。[画廊构建说明](gallery/README.md)包含上游版本更新和验证步骤。

```sh
make check
dashboard/node_modules/.bin/playwright install chromium
make browser
```

`make check` 构建画廊和后台，执行 Rust 测试、格式检查、Clippy 和 ESLint。`make browser` 用临时数据目录和独立端口启动真实服务，验证首次建站、站点配置、上传、编辑、访客查看、下架、手机端恢复和切换目录。验证 S3 时可单独使用本机一次性 RustFS 或 S3 模拟服务和名为 `kura-test` 的测试桶。测试使用专用凭据 `local` 和 `local-test-secret`，只接受本机地址，在随机前缀下写入和删除测试对象。请勿使用生产桶。

```sh
KURA_TEST_S3_ENDPOINT=http://127.0.0.1:5500 make test-s3
```

## 实现边界

- [构建脚本](gallery/build.mjs) 从缓存的 Afilmory `apps/web` 创建临时副本，使用上游服务端构建模式。只调整副本中的构建路径、样式扫描范围与 HTML 占位符。原站点的 `config.json`、静态照片清单、照片目录和遥测配置不会打入画廊。
- [Rust 服务](src/lib.rs) 通过 Axum 提供页面、媒体、互动和后台接口。`/`、`/photos/{id}`、`/map`、`/manifest` 使用相同的画廊应用，运行时注入 `__MANIFEST__`、`__CONFIG__` 和 `__SITE_CONFIG__`。还提供 RSS、站点地图、分享卡片与嵌入脚本。
- [任务处理](src/jobs.rs) 由同一进程串行执行。SQLite 保存任务状态，服务重启后继续处理未完成的工作。成功发布时替换内存中的 v10 照片清单快照。画廊按 Afilmory 的约定一次接收公开清单，超大图库需留意内存和首屏传输量。
- [管理后台](dashboard/src) 是独立的 React 应用，使用 `/platform/` 和 `/api/admin/`。服务无需租户、计费、PostgreSQL、Redis 或常驻 Node 进程。

## 许可

Kura 采用 [MIT 许可证](LICENSE)。Afilmory 画廊的版权和许可信息见 [THIRD_PARTY_NOTICES](THIRD_PARTY_NOTICES)。
