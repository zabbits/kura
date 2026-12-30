# Kura

Kura 是基于 [Afilmory](https://github.com/Afilmory/Afilmory) 的自托管摄影画廊。

## Docker 部署

在仓库根目录运行以下命令：

```sh
docker compose up -d --build
docker compose exec kura cat /data/setup-token
```

## 本地启动

构建需要 [just](https://just.systems/)、Rust 1.95+、C 编译器（用于 SQLite 和 TLS）、Node.js 26 和 tar。图片由 Rust 处理。读取元数据需要系统 ExifTool，或用 Perl 运行画廊自带的 ExifTool。

```sh
just install
just run
```

首次启动后，另开终端运行 `cat data/setup-token` 获取初始化令牌。下次可用 `just serve` 直接启动。

## 首次使用

打开[管理后台](http://localhost:8080/platform/)，输入初始化令牌创建站主账号，上传照片后即可[查看画廊](http://localhost:8080/)。

## 致谢与版权

感谢 Afilmory 团队和贡献者提供画廊前端。Kura 采用 [MIT 许可证](LICENSE)，Afilmory 的版权和许可见[第三方声明](THIRD_PARTY_NOTICES)。
