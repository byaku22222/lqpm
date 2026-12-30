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

## GitHub Actions

从 `main` 手动运行 **Catalog sync**，检查产物 `catalog-candidate`。工作流从 `catalog` 读取已有索引，只有新增记录通过校验后才进入发布步骤。首次部署需先准备含 `index.json` 的 `catalog` 分支。

以下仓库变量设为 `true` 时生效：

| 变量 | 行为 |
| --- | --- |
| `ENABLE_UPSTREAM_SYNC` | 每日 04:23 UTC 检查上游 |
| `PUBLISH_CATALOG` | 通过 `catalog` 环境的发布规则后提交变更 |
| `DEPLOY_REGISTRY` | 索引更新后部署站点 |

在 Settings → Pages 选择 GitHub Actions 作为来源。首次部署和前端更新可从 `main` 手动运行 **Registry site**。
