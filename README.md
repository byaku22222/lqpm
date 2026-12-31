# LQPM

Linux QQ Package Manager 管理 Linux QQ 的 amd64 安装包与原生运行集，支持多版本安装、按文件导出、离线校验和可复现部署。

## 原生运行集

每个构建的 GitHub Release 除完整 DEB 外，还托管独立的 native 运行集，适合只需要签名组件和依赖库的应用：

```text
https://github.com/byaku22222/lqpm/releases/download/linuxqq-<版本>-amd64-<摘要前12位>/
  linuxqq_<版本>_amd64.deb
  linuxqq_<版本>_amd64_native.tar.xz
  linuxqq_<版本>_amd64_native.json
```

`native.tar.xz` 的根目录直接是 `resources/app` 的内容，包含 `wrapper.node`、`libbugly.so`、`libcrbase.so` 和 `sharp-lib/libvips-cpp.so.42`，不含其他文件。归档使用固定时间戳、属主、路径顺序和权限，可用 `native.json` 核对大小、SHA-256 与可执行位；客户端最终以公开目录的文件清单为准。

安装 `native` profile 且本地没有可用包时，LQPM 优先下载这个运行集；资产尚未发布或不可用时回退到完整 DEB。两者都会校验每个文件的大小、SHA-256 和权限，不会执行包内脚本。

## 从网页提取文件

在[版本目录](https://byaku22222.github.io/lqpm/)选择构建，查看官方源的最近检测结果。可以从腾讯或 [GitHub 备份](https://github.com/byaku22222/lqpm/releases)下载完整 DEB 或 native 运行集；有 `native` profile 的构建还提供固定地址的 native 运行集与清单直接下载。

勾选文件，或使用「全选筛选结果」「选择 native」。切换筛选条件会保留勾选，切换版本会清空。将对应的 DEB 拖入「导出文件」：单个文件按原名保存，多个文件打成 ZIP，保留 `/opt/QQ/` 下的相对路径。浏览器在本地核对原包和所选文件的 SHA-256，不上传安装包。

网页还提供版本对比面板（基于目录中的文件清单显示新增、删除、修改和未变文件，不下载安装包）、把当前版本与勾选文件写入地址栏的分享链接、选中文件清单的 JSON 导出，以及用浏览器本地存储保存的命名文件分组。分享链接和分组只引用目录中实际存在的构建与文件；本地存储不可用或数据损坏时忽略对应记录。

## 安装

在 Linux 上准备稳定版 Rust、C 编译器和 `pkg-config`，从 crates.io 或仓库根目录安装 CLI：

```sh
cargo install lqpm --locked
```

## 使用

```sh
lqpm install 3.2.35 --profile native
lqpm path 3.2.35 --profile native --app-dir
lqpm verify 3.2.35 --profile native
```

默认的 `auto` 策略先查已安装和已缓存的数据，缺失时再查询[公开索引](https://github.com/byaku22222/lqpm/tree/catalog)。`--remote` 强制查询远端索引，`--offline` 禁止所有网络访问。`path` 和 `verify` 只解析已安装的 profile，因此导入一个更新的构建不会遮蔽已有安装。

已有安装包可直接导入：

```sh
lqpm import ./linuxqq.deb --offline
lqpm files latest
lqpm get latest resources/app/package.json -o ./package.json
lqpm get latest resources/app/package.json resources/app/libbugly.so --output-dir ./export
```

`-o` 仅用于单个文件。`--output-dir` 指向一个尚不存在的目录，父目录需已存在。多文件省略该参数时创建 `linuxqq-<完整版本>`；全部文件校验成功后才写出结果，不覆盖已有文件或目录。`get` 优先使用缓存或已安装目录中的文件，缺失时才下载完整 DEB。

默认的 `full` 包含 `/opt/QQ` 下的常规文件。`native` 仅安装清单列出的原生组件，系统依赖由发行版提供。`LQPM_HOME` 指定本地存储目录。

### 自定义组件

可以只安装构建中的任意文件子集，而不使用预置 profile：

```sh
lqpm install 3.2.35 --file qq --file resources/app/package.json
lqpm path 3.2.35 --file qq --file resources/app/package.json --app-dir
lqpm verify 3.2.35 --file qq --file resources/app/package.json
lqpm repair 3.2.35 --file qq --file resources/app/package.json
lqpm uninstall 3.2.35 --file qq --file resources/app/package.json
```

`--file` 可重复，路径相对于 `/opt/QQ`，并与 `--profile` 互斥。选择结果按文件清单的内容寻址，作为 `custom` profile 记录在安装清单中；相同选择共享安装目录。`--file` 安装默认使用 `selected` 保留策略，未知路径、重复路径或空选择会被拒绝。`path`、`verify`、`repair`、`uninstall` 都接受同一组 `--file` 参数，`--locked` 仍可与它们组合使用。

### 缓存与磁盘

安装 profile 后可以指定保留策略：

```sh
lqpm install 3.2.35 --profile native --retain selected   # 只保留安装目录
lqpm install 3.2.35 --profile native --retain archive    # 保留原始 DEB，可离线恢复
lqpm install 3.2.35 --profile full                       # 默认保留完整缓存
```

`native` 默认使用 `selected`，常驻文件从约 783 MiB 降到约 166 MiB；`full` 默认保留完整解包目录。原始 DEB 和完整目录仍然只在需要时下载。

```sh
lqpm store stats
lqpm cache list
lqpm cache clean --dry-run
lqpm cache clean
lqpm gc --dry-run
lqpm gc
```

`store stats` 统计缓存、安装、临时文件、损坏隔离区及可回收空间。`cache clean` 删除解包目录和保留的 DEB；没有安装 profile 的缓存包会整体移除，已安装的 profile 只保留元数据并继续可用。`gc` 清理 `corrupt/`、`partial/` 和没有有效清单的孤立缓存；正在被下载锁占用的 partial 文件不会被删除。

### 离线 Bundle

```sh
lqpm bundle create 3.2.35 --profile native -o linuxqq-native.lqpm
lqpm bundle verify linuxqq-native.lqpm
lqpm bundle import linuxqq-native.lqpm --locked
```

Bundle 是确定性 tar.xz，包含清单和所选 profile 的每个文件。`create` 从已安装目录或缓存读取并再次校验摘要；`verify` 核对包内清单与全部文件；`import` 必须把清单与 `lqpm.lock`（`--locked`）或受信任的索引构建比对，然后重新校验并安装，不能仅凭 Bundle 自带的摘要信任来源。`import` 不需要网络。

### 只读挂载

```sh
lqpm --read-only path 3.2.35 --profile native --app-dir
lqpm --read-only verify 3.2.35 --profile native
lqpm --read-only get 3.2.35 resources/app/libbugly.so -o ./libbugly.so
```

`--read-only` 打开已有存储目录而不创建或修改它；`path`、`verify`、`get`、`list`、`plan`、`doctor`、`store stats` 等读取命令可用，安装、修复、卸载、清理、Bundle 创建和索引刷新会返回 `READ_ONLY` 错误。适合把准备好的存储目录只读挂载进容器。

### 索引本地快照

```sh
lqpm registry refresh
lqpm registry status
lqpm registry export catalog.json
lqpm registry import catalog.json
```

成功查询远端索引后会保存本地快照；`--offline` 或网络不可用时，`auto` 策略会使用快照解析版本。`registry refresh` 需要联网，`status` 显示来源和快照年龄，`import`/`export` 用于在机器之间迁移已校验的索引。

### 修复与诊断

```sh
lqpm repair 3.2.35 --profile native
lqpm doctor --json
lqpm uninstall 3.2.35 --profile native
```

损坏的缓存目录或安装目录会被移入 `$LQPM_HOME/corrupt`，修复或重装时再重建。`doctor` 报告无法读取的构建清单和每个已安装 profile 的校验结果。单个损坏条目不会阻断其他健康版本。

### 版本比较与更新

```sh
lqpm diff 3.2.35-54395 3.2.36-55723
lqpm plan 3.2.35 --file qq --file resources/app/package.json
lqpm outdated
lqpm update --dry-run
lqpm update --allow-downgrade
```

`diff` 和 `plan` 只读取目录中的文件清单，不下载安装包。`update` 默认拒绝降级，也拒绝把同版本号替换为不同摘要；只有显式传入 `--allow-downgrade` 才接受。

### 历史版本与架构支持

公开目录目前收录 3.2.32-52194、3.2.33-52892、3.2.34-53644、3.2.35-54395 和 3.2.36-55723 五个 amd64 构建。前三个构建的腾讯直链已经失效，但其官方地址、大小和摘要可从公开镜像交叉核对，因此保留了原始来源记录，并由本仓库 Releases 提供校验后的 DEB 与 native 运行集备份。更早的版本没有可核验的官方下载地址，没有写入目录。

腾讯官方同时为 Linux 提供 arm64、loongarch64 与 mips64el 安装包，但 LQPM 目前只支持 amd64：目录、索引器、native 运行集命名和客户端校验都以 amd64 为前提。arm64 支持需要先为多架构扩展目录和索引器、定义各架构的 native 文件清单与资产命名、让解析与下载按架构选择构建，并补齐发布和网页测试；在此之前不会生成或伪造 arm64 目录数据。

### 下载控制

```sh
lqpm install 3.2.35 --profile native --retry 3 --timeout 300 --max-download 256MiB
```

下载失败会在同一来源上有限重试，支持基于完整摘要的断点续传；官方源不可用时再尝试对应 Release 备份。校验失败或取消不会继续尝试其他内容。`--no-resume` 禁用续传。`--json` 的错误对象包含 `error`、`code` 和 `retryable` 字段。

### 自定义镜像

```sh
lqpm install 3.2.35 --profile native --mirror https://mirror.example/linuxqq
LQPM_MIRROR=https://mirror.example/linuxqq lqpm install 3.2.35 --profile full
```

`--mirror`（或环境变量 `LQPM_MIRROR`）指定一个 HTTPS 基址，其下按 Release 中的相同文件名提供 `linuxqq_<版本>_<架构>.deb`、`linuxqq_<版本>_<架构>_native.tar.xz` 和 `linuxqq_<版本>_<架构>_native.json`。地址不能带凭据、查询参数或片段。下载顺序为腾讯官方源、镜像、GitHub 备份；镜像只改变传输路径，文件仍需通过目录清单中的大小与 SHA-256 校验，校验失败或取消会立即停止，不会回退到其他来源。离线或只读场景不会访问镜像。

## 在 Rust 中使用

库和 CLI 来自同一个包。只使用库时，禁用默认功能即可省去命令行解析依赖：

```toml
[dependencies]
lqpm = { version = "0.4", default-features = false }
```

推荐使用高层 `Manager`：

```rust
use lqpm::{Manager, Retention, SourcePolicy};

fn native_dir() -> lqpm::Result<std::path::PathBuf> {
    let manager = Manager::for_user()?.with_source_policy(SourcePolicy::Auto);
    let installation = manager
        .ensure("3.2.35")
        .profile("native")
        .retention(Retention::Selected)
        .run()?;
    Ok(installation.app_dir().to_path_buf())
}
```

`Installation` 提供版本、摘要、profile、安装根目录、`app_dir`、来源、下载字节数和是否复用。`Manager` 还提供 `resolve`、`resolve_installed`、`verify`、`repair` 和 `remove`；`with_progress` 接收 `Progress` 事件，`cancel_token()` 可在另一线程请求取消。`Manager::open` 指定独立存储目录，`Manager::open_existing` 用于只读挂载。

底层 `Store` API 仍然可用。例如完全离线时：

```rust
use lqpm::{read_registry, Store, DEFAULT_INDEX};

fn native_dir() -> lqpm::Result<std::path::PathBuf> {
    let store = Store::for_user()?;
    let registry = read_registry(DEFAULT_INDEX, false)?;
    let build = registry.resolve("3.2.36-55723@68da7d61a079")?;
    store.ensure_native(build, false, Some(256 << 20))
}
```

所有操作均为同步调用，异步程序应在阻塞线程中执行。`lqpm::error_json(&error)` 可把任意错误转换成带 `code` 和 `retryable` 的 JSON。

`Store` 还提供 `stats`、`cache_entries`、`clean_cache`、`gc`、`save_registry`、`cached_registry`、`registry_status` 和 `install_from_tree`；`lqpm::create_bundle`、`verify_bundle`、`read_bundle_manifest`、`extract_bundle` 与 `PortableManifest` 暴露离线 Bundle 能力。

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

`lqpm lock` 将构建号、原包摘要和文件清单写入 `lqpm.lock`。提交这两份文件后，使用 `lqpm sync --locked` 还原，使用 `lqpm verify --locked` 校验。同步只安装锁文件中的精确构建；缺少缓存时才会按来源策略联网补齐。多个进程可以同时使用同一个存储目录，构建级文件锁保证同一构建只写入一次。

## 开发

`make check` 运行 Rust 检查和离线集成测试。网页测试使用 `npm --prefix web test`。构建与自动维护见[注册表说明](https://github.com/byaku22222/lqpm/tree/main/registry)。

LQPM 是非官方项目。源码采用 [MIT](https://github.com/byaku22222/lqpm/blob/main/LICENSE-MIT) 或 [Apache-2.0](https://github.com/byaku22222/lqpm/blob/main/LICENSE-APACHE) 许可，QQ 软件的权利归其权利人所有。
