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

历史构建只以已经公开的官方下载地址和可复核摘要入库。当前目录包含 3.2.32-52194、3.2.33-52892、3.2.34-53644、3.2.35-54395 与 3.2.36-55723；前三个构建的腾讯直链已返回 403 或 404，客户端会自动使用本仓库 Releases 中校验过的备份。部分第三方镜像的 Release 标签与 DEB 内部版本不同（例如镜像标签 `3.2.32-260812` 对应 DEB 版本 `3.2.32-52194`），备份脚本在固定标签恢复失败后会按 `sha256` 和大小在镜像 Releases 中查找同一资产，仍以目录中锁定的摘要为准，不引入新构建。更早的版本缺少可核验的官方下载地址，因此没有写入目录，也没有伪造来源。

客户端对同一来源做有限重试，并在服务器正确响应 Range 时续传。腾讯源连接失败或返回 403、404、408、410、429、5xx 时尝试备份；SHA-256 不符或取消不会继续尝试其他来源。`--offline` 只使用本地数据。

## native 运行集

同一固定标签下还会发布两个 native 资产，资产名由 `registry/native.py` 的 `names(build)` 给出，固定下载地址由 `urls(build)` 给出：

`https://github.com/byaku22222/lqpm/releases/download/linuxqq-版本-amd64-摘要前12位/linuxqq_版本_amd64_native.tar.xz`（`.json` 同路径）。

native 资产和 DEB 一样只放在 Releases，不写入 Git 或 Pages。

- `linuxqq_版本_amd64_native.tar.xz`：根目录直接是 `resources/app` 的内容，包含 `wrapper.node`、`libbugly.so`、`libcrbase.so`、`sharp-lib/libvips-cpp.so.42`，不带 `resources/app/` 前缀。使用确定性 USTAR（`mtime=0`、`uid/gid=0`、`uname/gname` 为空、按路径排序、只写常规文件，不含目录项和链接），模式按清单为 `0755` 或 `0644`，xz 固定 preset 6 与 CRC64 校验。
- `linuxqq_版本_amd64_native.json`：schema 1，记录 `version`、`arch`、`deb_sha256`、`bundle{name,size,sha256}` 与按路径排序的 `files[{path,size,sha256,executable}]`，不含时间戳。

清单只从 `catalog` 的 `Build.files` 读取；若存在 `native` profile 还会核对它与四个路径一致，不从 DEB 内元数据推导。生成入口是 `native.create(build, deb, output)`，校验已有 JSON 可用 `native.verify_manifest(build, data)`。生成时用标准库解析 ar 与 `tar.xz`、`tar.gz`、`tar.bz2` 或未压缩数据（Python 3.14+ 可用时支持 `tar.zst`，否则明确报错），严格核对四个文件的大小、SHA-256 和可执行位，拒绝路径穿越、重复项和链接。测试用 `fixtures/make_deb.py` 合成 DEB，不访问网络。

备份流程在已发布或草稿 Release 缺少 native 资产时自动补发：候选 `verified.deb` 可用且摘要匹配时直接复用，否则从已发布 DEB 附件或腾讯/镜像恢复路径取得并校验。已有 DEB 和 native 资产且一致时只核对 Release 元数据，不下载 DEB 或 tar.xz，也不上传。上传前检查同名资产的大小和摘要，冲突拒绝覆盖；上传后以 GitHub API 返回的 `size`/`digest` 复核，草稿在 DEB 与 native 全部校验成功后才公开。

客户端按固定 URL 使用 native 资产时，先核对 `native.json` 的 `deb_sha256` 与当前 DEB 摘要，再按 `bundle.sha256` 校验 `native.tar.xz`，最后按 `files` 校验解包后的四个文件。

## 架构范围

腾讯官方配置同时提供 Linux amd64、arm64、loongarch64 与 mips64el 的安装包，但本仓库目前只索引和发布 amd64：目录校验、DEB 解析、native 文件清单与备份命名都以 amd64 为前提，`lqpm` 的 `Build` 校验也要求 `arch == "amd64"`。因此不会把 arm64 包写入 amd64 目录，也不会生成 arm64 native 资产。未来要支持 arm64，需要先扩展目录与索引器接受多架构、为每种架构定义独立的 native 文件清单与资产命名、让解析和下载按架构选择构建，并补充对应的发布与网页测试；在完成这些之前，arm64 用户只能直接使用上游官方安装包。
