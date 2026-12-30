# Afilmory 画廊集成

Kura 在构建时获取 Afilmory，在运行时由 Rust 提供 HTML 和媒体。
管理后台独立构建。
这里的命令都从 Kura 仓库根目录执行。

## 构建

```sh
afilmory=$(node gallery/fetch.mjs)
npx --yes pnpm@12.3.2 --dir "$afilmory" install --ignore-scripts --frozen-lockfile \
  --filter '@afilmory/web...' --filter '@afilmory/monorepo...'
node gallery/build.mjs
```

1. [下载脚本](fetch.mjs) 按[版本文件](upstream.json) 中的完整提交号下载 GitHub 归档。
   它先检查 SHA-256，再提取构建所需文件，并检查上游 Manifest 版本。
   工作区缓存在 `.cache/afilmory/<revision>/`，脚本将其绝对路径写入标准输出。
   本机和 Docker 使用同一个版本文件。
2. pnpm 按上游锁文件安装 Web 工作区依赖。
   Dashboard 使用自己的锁文件。
   两者均不需要父目录的 Node 依赖。
3. [构建脚本](build.mjs) 在临时副本中使用上游服务端构建模式。
   它关闭静态清单内嵌，准备 HTML 占位符并输出 `dist/gallery/`。
   画廊目录包含 Vite 资源、图标和分享脚本。
4. [Rust 服务](../src/gallery.rs) 渲染页面时注入站点配置和[公开照片清单](../src/snapshot.rs)。
   照片变更无需重新构建。
   部署时请将两套前端产物和对应版本的 Kura 一同发布。

## 更新上游版本

选择已审查的 Afilmory 提交，将其完整的 40 位提交号赋给 `REV`，再执行以下命令。

```sh
node gallery/fetch.mjs --update "$REV"
git diff -- gallery/upstream.json
```

`--update` 下载指定版本，计算新归档的校验值并写入版本文件。
普通构建不会自行跟踪上游分支。
请确认提交号与校验值，检查 [Afilmory 许可声明](../THIRD_PARTY_NOTICES) 是否需要同步更新。

若上游改变了 Manifest 版本，更新会在写入版本文件前停止。
先核对照片结构、媒体 URL、HTML 模板和 Rust 输出，再调整版本约定。
浏览器测试会验证实际注入的版本、站点配置、照片展示和下架行为。

## 验证

按[本地启动说明](../README.md#本地启动)重新构建两套前端并准备 ExifTool，测试时无需手动启动服务。

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
afilmory=$(node gallery/fetch.mjs)
"$afilmory/node_modules/.bin/eslint" --config "$afilmory/eslint.config.mjs" \
  --max-warnings=0 dashboard/src dashboard/tests dashboard/vite.config.ts gallery
cargo build --locked
dashboard/node_modules/.bin/playwright install chromium
node --test dashboard/tests/*.test.mjs
```

可选的 S3 测试需要一次性本地模拟器和 `kura-test` 存储桶。
设置 `KURA_TEST_S3_ENDPOINT` 后运行 `cargo test --locked --test server s3_library -- --ignored`。
