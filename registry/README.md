# 注册表

`main` 维护索引器和站点，`catalog` 的 `index.json` 存放版本、文件摘要和来源地址。CLI 通过 `--registry` 指定本地索引或 HTTPS 地址。

```sh
cargo build --locked -p lqpm-indexer
target/debug/lqpm-indexer add ./linuxqq.deb --output index.json
target/debug/lqpm-indexer check index.json
lqpm list --registry index.json
```

原包 SHA-256 是构建标识。同号重发时使用 `版本@摘要前缀` 选择目标，前缀至少 8 位。`add` 可通过 `--source-url` 记录来源。索引中的下载地址只允许指向 `qqdl.gtimg.cn` 的 HTTPS 直链。备份地址由客户端按构建标识生成。

## 本地预览

`make demo` 用合成 DEB 生成两条示例记录。站点使用 Node.js 22.14 或更新版本。

```sh
make demo
npm --prefix web ci --ignore-scripts
npm --prefix web run dev
```

## 自动维护

**Catalog sync** 每 6 小时检查腾讯发布配置。新构建通过校验后自动写入 `catalog`。每 28 天重新下载当前构建，复核结果写入 `audit.json`。手动运行时勾选 `refresh` 可提前复验。

直链返回 403 或 404 时，索引器从 Flathub `com.qq.QQ` 清单查找同一构建的腾讯地址，校验版本、架构、大小和 SHA-256。若地区配置滞后，还要求 `a1515333102/QQ-Releases` 发布记录与 Flathub 的大小和摘要一致。新构建只从腾讯采集。

同号异包、版本倒退或 `native` 文件缺失会中止发布。连续三次维护失败后，机器人创建一个 Issue，恢复后自动关闭。

**站点**：在 Settings → Pages → Source 选择 GitHub Actions。下一轮同步自动部署，或立即运行 **Registry site**。部署失败后，即使索引没有变化，下一轮也会重试。

每次构建站点都单独检测各版本的腾讯直链，结果写入 `api/v1/status.json`，不修改 `catalog`。本地检查：

```sh
python3 -m registry.probe --index index.json --output site/status.json
```

探测只请求前 72 字节，核对 DEB 文件头和总大小。连续两次返回相同的 403、404 或 410 才显示「不可用」。超时、限流、内容不符、检测记录超过 24 小时或来源地址变更时显示「未知」。检测只反映运行节点当时的连通性，不代替完整下载校验。

主仓库默认启用维护。将 `ENABLE_UPSTREAM_SYNC`、`PUBLISH_CATALOG`、`DEPLOY_REGISTRY` 或 `MAINTENANCE_ISSUES` 设为 `false`，可分别暂停自动采集、索引发布、站点部署或告警。Fork 需先创建包含 `index.json` 的 `catalog` 分支，再将 `ENABLE_UPSTREAM_SYNC` 设为 `true`。

## DEB 备份

主仓库每轮同步都对照 `catalog` 检查 [Releases](https://github.com/byaku22222/lqpm/releases)。标签格式为 `linuxqq-版本-amd64-摘要前12位`，附件为未修改的 `linuxqq_版本_amd64.deb`。原包不写入 Git 或 Pages。

新构建复用索引器留存的原包。补档先请求腾讯，失效时可从 `soloxiaoye2022/QQ-Linux` 恢复已入库的构建。上传前核对大小和完整 SHA-256，GitHub 返回的附件摘要一致后才公开草稿。已有备份不重复下载，冲突时不覆盖。

客户端仅在腾讯源连接失败或返回 403、404、408、410、429、5xx 时尝试备份。传输中断或校验失败不会再次下载。`--offline` 只使用本地数据。
