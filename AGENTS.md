# AGENTS.md

本文件面向在此仓库中工作的编码代理与维护者。开始修改前请阅读 [README.md](README.md)、[registry/README.md](registry/README.md) 和本文件。

## 项目概览

LQPM（Linux QQ Package Manager）是一个公开的 Rust 项目，用来解析、校验、安装和导出 Linux QQ 的 amd64 DEB 与 native 运行集。仓库同时包含：

- Rust 库 `lqpm` 与可选 CLI（默认开启 `cli` feature）。
- 索引器 `crates/lqpm-indexer`。
- `catalog` 分支上的静态目录，以及 `registry/` 下的维护脚本。
- `web/` 下的 React + Vite 静态站点。
- GitHub Actions 工作流，用于目录同步、备份、Pages 部署和 crates.io 发布。

当前只支持 **amd64**。不要写入 arm64、loongarch64 或 mips64el 的目录记录或 native 资产；相关支持范围和扩展条件见 README。

## 仓库结构

| 路径 | 职责 |
| --- | --- |
| `src/model.rs` | `Build`、`Registry`、`FileRecord`、路径校验、版本比较和 diff |
| `src/store.rs` | 本地存储、导入/安装/修复/卸载、锁、缓存、下载、registry 快照、保留策略 |
| `src/manager.rs` | 高层 `Manager`、`SourcePolicy`、`EnsureRequest`、`Installation` |
| `src/download.rs` | `DownloadPolicy`、取消、进度、重试和续传 |
| `src/archive.rs` / `src/bundle.rs` | 受限 DEB 解包、native 运行集解析与校验 |
| `src/portable.rs` | 离线 Bundle 的创建、校验和导入 |
| `src/project.rs` | `lqpm.toml` 与 `lqpm.lock` |
| `src/protocol.rs` | `lqpm://` 桌面协议注册与打开 |
| `src/error.rs` | 错误码分类与 `error_json` |
| `src/main.rs` | CLI 参数与子命令 |
| `crates/lqpm-indexer/` | `add`、`check`、`discover` 与上游发现 |
| `registry/` | 目录同步、备份、native 生成、来源探测和告警 |
| `fixtures/make_deb.py` | 合成 DEB fixture，测试不得依赖真实网络 |
| `tests/` | Python 端到端与维护脚本测试 |
| `web/src/` | React 站点与纯函数模块（`share.js`、`diff.js`、`groups.js`） |
| `web/tests/` | `node:test` 网页测试 |

存储布局：`packages/<sha>/{build.json,tree,package.deb}`、`installs/<sha>/<profile-id>/` 与同名清单、`locks/<sha>.lock`、`corrupt/`、`partial/`、`registry/`。

## 常用命令

```sh
cargo fmt --all
cargo check --offline --all-targets
CARGO_NET_OFFLINE=true make check
cargo test --locked --offline -p lqpm --no-default-features
RUSTDOCFLAGS='-D warnings' cargo doc --no-deps --locked --offline -p lqpm
cargo package --locked --offline -p lqpm --allow-dirty
npm --prefix web test
npm --prefix web run build
```

说明：

- Python 测试直接调用 `target/debug/lqpm` 或 `target/debug/lqpm-indexer`，先运行 `cargo build --locked --offline`（或 `cargo build --locked --offline -p lqpm-indexer`）。
- `CARGO_NET_OFFLINE=true make check` 依次执行格式检查、clippy（`-D warnings`）、workspace 测试、构建、`tests/smoke.py` 和 `tests/test_*.py`。
- 如果本地有 `target/integration/actionlint`，修改 `.github/workflows/*.yml` 后运行 `target/integration/actionlint .github/workflows/*.yml`。
- 不要提交 `target/`、`web/node_modules/`、`web/dist/`、`web/public/api/` 或生成的缓存文件。

## 测试约定

- 测试使用 `fixtures/make_deb.py` 生成的合成 DEB，不访问网络、不依赖真实 QQ 包。
- 涉及存储的测试通过 `LQPM_HOME` 指向临时目录，并设置 `LQPM_OFFLINE=1`；需要网络行为的测试应使用无效地址或 mock，确保确定性。
- 修改安装、校验、锁或存储布局时，至少覆盖成功路径、损坏/篡改路径、离线路径和只读路径。
- 修改网页纯函数时，在 `web/tests/` 增加 `node:test` 用例；网页不应新增依赖，除非确有必要且离线环境可用。
- 修改维护脚本时运行 `python3 -m unittest discover -s tests -p 'test_*.py'`。

## 安全与数据完整性

- 目录中的文件清单（路径、大小、SHA-256、可执行位）是信任根；不要仅凭 DEB、Bundle 或 `native.json` 自带摘要信任内容。
- 解包和路径处理必须拒绝路径穿越、绝对路径、重复项、异常链接和不支持的条目；安装不执行包内脚本或可执行文件。
- 下载只接受 HTTPS；GitHub Release 重定向必须落在允许的 `release-assets.githubusercontent.com` 路径上。镜像地址不能带凭据、查询参数或片段。
- 校验失败或取消必须立即停止，不得继续尝试其他来源。
- `catalog` 条目只允许 `qqdl.gtimg.cn` 的 HTTPS `/qqfile/*.deb` 来源地址。历史构建只有在存在可核验的官方来源记录与摘要时才可加入；不得伪造来源、摘要或 arm64 数据。
- 历史镜像恢复只能使用目录中已经锁定的摘要；`registry/backup.py` 会按大小和 SHA-256 查找资产，不能借此引入新构建。

## 公开仓库约束

- 仓库是公开的。不要写入私有项目（包括 Overjoy）的信息、本机绝对路径、令牌、凭据或未公开的内部链接。
- 不要修改或暂存仓库之外的项目；所有变更限定在当前仓库内。
- 提交信息使用英文祈使句；文档、界面和用户可见说明使用中文，代码标识符和错误信息使用英文。
- 不要移动或重写已发布的 Git 标签，也不要对 `main` 强制推送。

## 发布流程

1. 更新 `Cargo.toml` 的 workspace 版本、README 中的依赖版本示例和 `CHANGELOG.md`。
2. 运行 `cargo check --offline --all-targets`（不带 `--locked`）更新 `Cargo.lock`。
3. 运行完整检查：`CARGO_NET_OFFLINE=true make check`、纯库测试、`cargo doc`、`cargo package`、actionlint、网页测试与构建。
4. 提交并推送 `main`，等待 **CI** 工作流成功。
5. 确认本地 `HEAD` 与远端 `main` 一致后创建附注标签并推送：
   ```sh
   git tag -a vX.Y.Z -m "lqpm X.Y.Z" <HEAD>
   git push origin vX.Y.Z
   ```
6. 等待 **Publish lqpm** 工作流成功；从 crates.io 回读该版本 checksum 和大小，并重新执行 `cargo package --locked --offline -p lqpm --allow-dirty`，确认下载的 `.crate` 与本地包逐字节一致。
7. 网页变更推送到 `main` 会触发 **Registry site** 部署；确认公开站点已包含新脚本或资源。

发布工作流由标签触发，要求标签指向的提交版本与 `Cargo.toml` 一致。发布后不要修改该版本对应提交的内容；需要修复时发布新版本。

## 目录与 Release 维护

- `catalog` 分支保存 `index.json` 与 `audit.json`，与 `main` 分开。新上游构建由 **Catalog sync** 的 `discover` 自动加入；手工补录使用 `lqpm-indexer add <deb> --output index.json --source-url <url>`。
- 手工修改 `catalog` 后需同步更新 `audit.json` 的 `index` 摘要，并推送 `catalog` 分支；随后触发 **Catalog sync**（`workflow_dispatch`，或修改同步工作流监听路径/等待定时任务）运行备份任务。
- 每个构建的 Release 标签为 `linuxqq-<version>-amd64-<sha12>`，资产为 `linuxqq_<version>_amd64.deb`、`linuxqq_<version>_amd64_native.tar.xz`、`linuxqq_<version>_amd64_native.json`。native 包根目录直接对应 `resources/app/`。
- 备份流程只发布经过大小、SHA-256 与 GitHub 返回摘要核对的内容；已有资产冲突时拒绝覆盖。**Catalog sync** 会在已发布或草稿 Release 缺少资产时自动补发。
- 站点构建会从 `catalog` 生成 `web/public/api/v1/index.json` 与 `status.json`；不要手工编辑这些生成文件。

## 代码与文档风格

- 保持现有模块边界：高层流程放在 `Manager`，底层存储与校验放在 `Store`，CLI 只做参数解析和输出。
- 公开 API 变更需更新 `src/lib.rs` 文档与 README 示例，并通过 `RUSTDOCFLAGS='-D warnings' cargo doc`。
- 网页新增交互优先写成无 React/DOM 依赖的纯函数，便于 `node:test` 覆盖；保持现有终端风格和响应式布局。
- 用户可见变更需记录在 `CHANGELOG.md`。未发布改动可先写入 `## [Unreleased]`，发布时改为对应版本与日期。
