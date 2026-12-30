# LQPM

Linux QQ Package Manager 管理 Linux QQ 的 amd64 DEB，支持多版本安装、按文件导出和离线校验。

## 从网页提取文件

在[版本目录](https://byaku22222.github.io/lqpm/)选择构建，查看官方源的最近检测结果。可以从腾讯或 [GitHub 备份](https://github.com/byaku22222/lqpm/releases)下载完整 DEB。

勾选文件，或使用「全选筛选结果」「选择 native」。切换筛选条件会保留勾选，切换版本会清空。将对应的 DEB 拖入「导出文件」：单个文件按原名保存，多个文件打成 ZIP，保留 `/opt/QQ/` 下的相对路径。浏览器在本地核对原包和所选文件的 SHA-256，不上传安装包。

## 安装

在 Linux 上准备稳定版 Rust、C 编译器和 `pkg-config`，从仓库根目录安装 CLI：

```sh
cargo install --locked --path .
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
lqpm get latest resources/app/package.json resources/app/libbugly.so --output-dir ./export
```

`-o` 仅用于单个文件。`--output-dir` 指向一个尚不存在的目录，父目录需已存在。多文件省略该参数时创建 `linuxqq-<完整版本>`；全部文件校验成功后才写出结果，不覆盖已有文件或目录。

默认的 `full` 包含 `/opt/QQ` 下的常规文件。`native` 仅安装清单列出的原生组件，系统依赖由发行版提供。`LQPM_HOME` 指定本地存储目录。

## 在 Rust 中使用

库和 CLI 来自同一个包。只使用库时，禁用默认功能即可省去命令行解析依赖。以下示例假设两个仓库位于同一目录：

```toml
[dependencies]
lqpm = { path = "../lqpm", default-features = false }
```

```rust
use lqpm::{read_registry, Store, DEFAULT_INDEX};
use std::path::PathBuf;

fn native_dir() -> lqpm::Result<PathBuf> {
    let store = Store::for_user()?;
    let registry = read_registry(DEFAULT_INDEX, false)?;
    let build = registry.resolve("3.2.36-55723@68da7d61a079")?;
    store.ensure_native(build, false, Some(256 << 20))
}
```

返回值是已校验的 `resources/app` 路径。末两个参数分别控制离线模式和 DEB 下载上限（字节）。完全离线时改用 `store.registry()?`，并把 `ensure_native` 的第二个参数设为 `true`。库默认与 CLI 共享缓存；应用可用 `Store::open` 指定独立目录。所有操作均为同步调用，异步程序应在阻塞线程中执行。

## 从网页打开本机 CLI

在 Linux 桌面环境安装 `xdg-utils` 后，运行一次 `lqpm register-protocol`，将当前可执行文件注册为当前用户的 `lqpm://` 处理程序。移动程序后需重新注册。

在网页点击「用 LQPM 打开」，核对终端显示的构建、文件和保存位置，输入 `y` 确认。文件保存在 `~/Downloads/` 下的新目录中，不会自动执行。链接最多携带 128 个文件、总长最多 8192 字节。没有桌面环境、浏览器拦截链接或选择超限时，可复制网页生成的 `lqpm get` 命令。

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

`make check` 运行 Rust 检查和离线集成测试。网页测试使用 `npm --prefix web test`。构建与自动维护见[注册表说明](https://github.com/byaku22222/lqpm/tree/main/registry)。

LQPM 是非官方项目。源码采用 [MIT](https://github.com/byaku22222/lqpm/blob/main/LICENSE-MIT) 或 [Apache-2.0](https://github.com/byaku22222/lqpm/blob/main/LICENSE-APACHE) 许可，QQ 软件的权利归其权利人所有。
