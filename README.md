# LQPM

Linux QQ Package Manager 管理 Linux QQ 的 amd64 DEB，支持多版本安装、单文件导出和离线校验。

## 安装

在 Linux 上使用稳定版 Rust、C 编译器和 `pkg-config`，从仓库根目录运行：

```sh
cargo install --locked --path crates/lqpm-cli
```

## 使用

```sh
lqpm list --remote
lqpm plan 3.2.35 --remote --profile native
lqpm install 3.2.35 --remote --profile native
lqpm path 3.2.35 --profile native --app-dir
```

`--remote` 使用[公开索引](https://github.com/byaku22222/lqpm/tree/catalog)。首次获取文件需要下载完整 DEB。腾讯源不可用时，CLI 会尝试同一构建的 [GitHub Release 备份](https://github.com/byaku22222/lqpm/releases)。大小或 SHA-256 不符会中止安装。已有安装包可直接导入：

```sh
lqpm import ./linuxqq.deb --offline
lqpm files latest
lqpm get latest resources/app/package.json -o ./package.json
```

默认的 `full` 包含 `/opt/QQ` 下的常规文件。`native` 仅安装清单列出的原生组件，系统依赖由发行版提供。`LQPM_HOME` 指定本地存储目录。

## 锁定版本

在项目根目录创建 `lqpm.toml`：

```toml
[linuxqq]
version = "3.2.35"
arch = "amd64"
profile = "native"
```

`lqpm lock` 将构建号、原包摘要和文件清单写入 `lqpm.lock`。提交这两份文件后，使用 `lqpm sync --locked --remote` 还原，使用 `lqpm verify --locked` 校验。缓存完整时可将 `--remote` 换为 `--offline`。

## 开发

`make check` 运行 Rust 检查和离线集成测试。注册表构建与发布见 [registry](registry/README.md)。

LQPM 是非官方项目。源码采用 [MIT](LICENSE-MIT) 或 [Apache-2.0](LICENSE-APACHE) 许可，QQ 软件的权利归其权利人所有。
