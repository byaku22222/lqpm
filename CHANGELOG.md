# 更新日志

本文件记录 LQPM 的显著变更。格式参考 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/)，版本号遵循[语义化版本](https://semver.org/lang/zh-CN/)。

## [Unreleased]

### 修复

- 修复并发安装期间，后启动的进程可能因另一个进程清理缓存而误报 `OFFLINE_MISS` 的问题。

## [0.4.0] - 2026-12-31

### 新增

- CLI 支持用可重复的 `--file` 安装、校验、修复和卸载任意文件子集，作为按内容寻址的 `custom` profile 保存；`--file` 与 `--profile` 互斥，默认使用 `selected` 保留策略。
- 新增 HTTPS 镜像配置：全局 `--mirror` 或环境变量 `LQPM_MIRROR`。下载顺序为腾讯官方源、镜像、GitHub Release 备份；镜像地址不得包含凭据、查询参数或片段，文件仍须通过目录中的大小与 SHA-256 校验。
- 网页新增 native 运行集与清单 JSON 的固定 Release 链接（仅对有 `native` profile 的真实 amd64 构建显示）、版本文件差异面板、可恢复的分享链接、选中文件 JSON 清单导出，以及保存在浏览器本地存储中的自定义文件分组。
- 目录扩充到五个 amd64 构建：新增历史版本 3.2.32-52194、3.2.33-52892、3.2.34-53644，并为它们补发 DEB、`native.json` 与 `native.tar.xz`。
- 备份恢复支持按大小和 SHA-256 在公开镜像中查找资产，处理镜像 Release 标签与 DEB 内部版本不一致的情况。
- 文档补充 amd64 支持范围、ARM64 等上游架构的现状，以及未来支持多架构所需的条件。

### 修复

- 修正历史构建备份在腾讯直链失效且镜像标签与内部版本不同时无法恢复的问题。

## [0.3.0] - 2026-12-31

### 新增

- 存储管理：`lqpm store stats`、`lqpm cache list`、`lqpm cache clean`、`lqpm gc`（含 `--dry-run`），统计缓存、安装、临时文件、损坏隔离区与可回收空间。
- registry 本地快照：`registry refresh`、`registry status`、`registry import`、`registry export`；远端成功后保存快照，`auto` 策略在网络失败时回退到快照。
- 离线 Bundle：`bundle create`、`bundle verify`、`bundle import`，生成确定性 tar.xz；导入时必须与 `lqpm.lock` 或受信任目录比对，不能仅凭 Bundle 自带摘要信任来源。
- 全局 `--read-only`：以只读方式打开已有存储，允许读取命令并拒绝安装、修复、卸载、清理、Bundle 创建和索引刷新等写操作。
- 新增 `install_from_tree`、`source_path`、`Store::stats`、`cache_entries`、`clean_cache`、`gc` 与 registry 快照 API。

### 修复

- 修复并发安装时一个进程清理缓存、另一个进程尚未完成安装的竞争问题。

## [0.2.0] - 2026-12-31

### 新增

- 结构化错误：`ErrorCode`、`error_json` 与稳定的 `code`/`retryable` 输出。
- 下载控制：`DownloadPolicy`、`CancelToken`、`Progress`、有限重试、基于完整摘要的断点续传，以及腾讯源失败后的 GitHub Release 备份回退。
- 独立安装清单与构建级文件锁；损坏的缓存或安装目录会移入隔离区，可被 `repair` 或重装重建。
- 保留策略 `selected`、`archive`、`full`；`native` 默认只保留安装目录，常驻空间显著降低。
- `repair`、`doctor`、`diff`、`outdated`、`uninstall` 命令，以及数值版本比较和防降级/防同版本号重发的锁更新逻辑。
- 高层 `Manager` API（`Auto`、`Offline`、`Remote` 策略）、进度回调、取消令牌与安装结果信息。
- native 运行集客户端：优先从固定 GitHub Release 下载 `native.tar.xz` 与 `native.json`，不可用时回退到完整 DEB；自动同步会生成并补发 native 资产。
- 多文件 `plan` 与 CLI 重写。

## [0.1.0] - 2026-12-31

### 新增

- 初始公开版本：单一 Rust 包同时提供库与可选 CLI，支持导入并校验 Linux QQ DEB、按文件导出、`full`/`native` profile、本地存储与离线使用。
- 公开 `catalog` 分支与静态索引器 `lqpm-indexer`（`add`、`check`、`discover`），以及自动目录同步、来源探测和 GitHub Release DEB 备份。
- 网页版版本目录：展示官方源检测状态、多选文件、在浏览器本地解包 DEB、按文件或 ZIP 导出，并提供 `lqpm://` 桌面协议入口。
- 自动维护工作流：目录同步、Pages 站点部署、发布预检与 crates.io 发布。

[0.4.0]: https://github.com/byaku22222/lqpm/releases/tag/v0.4.0
[0.3.0]: https://github.com/byaku22222/lqpm/releases/tag/v0.3.0
[0.2.0]: https://github.com/byaku22222/lqpm/releases/tag/v0.2.0
[0.1.0]: https://github.com/byaku22222/lqpm/releases/tag/v0.1.0
