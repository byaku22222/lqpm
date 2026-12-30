# 注册表

`main` 维护索引器和站点，`catalog` 的 `index.json` 存放版本、文件摘要和来源地址。CLI 通过 `--registry` 指定本地索引或 HTTPS 地址。

```sh
cargo build --locked -p lqpm-indexer
target/debug/lqpm-indexer add ./linuxqq.deb --output index.json
target/debug/lqpm-indexer check index.json
lqpm list --registry index.json
```

原包 SHA-256 是构建标识。同号重发时使用 `版本@摘要前缀` 选择目标，前缀至少 8 位。`add` 可通过 `--source-url` 记录来源。CLI 自动下载仅接受 `qqdl.gtimg.cn` 的 HTTPS 直链。摘要用于核对内容，来源需单独确认。

## 本地预览

`make demo` 用合成 DEB 生成两条示例记录。站点使用 Node.js 22.14 或更新版本。

```sh
make demo
npm --prefix web ci --ignore-scripts
npm --prefix web run dev
```

## 自动维护

**Catalog sync** 每 6 小时检查腾讯发布配置。新构建通过校验后自动写入 `catalog`。每 28 天重新下载当前构建，复核结果写入 `audit.json`。手动运行时勾选 `refresh` 可提前复验。

直链返回 403 或 404 时，索引器从 Flathub `com.qq.QQ` 清单查找同一构建的腾讯地址，校验版本、架构、大小和 SHA-256。若地区配置滞后，还要求 `a1515333102/QQ-Releases` 发布记录与 Flathub 的大小和摘要一致。包体始终从腾讯下载。

同号异包、版本倒退或 `native` 文件缺失会中止发布。连续三次维护失败后，机器人创建一个 Issue，恢复后自动关闭。

**站点**：在 Settings → Pages → Source 选择 GitHub Actions。下一轮同步自动部署，或立即运行 **Registry site**。部署失败后，即使索引没有变化，下一轮也会重试。

主仓库默认启用维护。将 `ENABLE_UPSTREAM_SYNC`、`PUBLISH_CATALOG`、`DEPLOY_REGISTRY` 或 `MAINTENANCE_ISSUES` 设为 `false`，可分别暂停自动采集、索引发布、站点部署或告警。Fork 需先创建包含 `index.json` 的 `catalog` 分支，再将 `ENABLE_UPSTREAM_SYNC` 设为 `true`。
