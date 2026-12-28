# ClipNeo Rust 服务端

这个程序独立运行，包含历史、实时剪贴板、分组、标记、清理、格式、缩略图和附件存储。一个实例使用一个账号和一个 SQLite 数据库。它实现 ClipNeo 客户端用到的兼容接口，不提供原版 SyncClipboard 的全部功能。已有设备仍使用原版 SyncClipboard 时请保留原服务。

## 本机启动

在项目根目录运行 `cargo build --release --locked -p clipneo-server`。Windows 在 `target\release` 下运行 `clipneo-server.exe`，macOS 使用 `target/release/clipneo-server`。无需安装 .NET。请通过进程环境设置以下变量，不要把口令写进仓库。

| 变量 | 用途 |
| --- | --- |
| `CLIPNEO_USER` | 启动服务必填，用户名不能包含冒号 |
| `CLIPNEO_PASSWORD` | 启动服务必填，使用独立的非空密码 |
| `CLIPNEO_DB` | 目标库，默认是工作目录下的 `clipneo.sqlite3`。建议用绝对路径，父目录需已存在并允许写入 |
| `CLIPNEO_PORT` | 监听端口，默认 5033。并行验证时要避开原服务 |

程序只监听 127.0.0.1。测试客户端可连接本机 HTTP 地址。跨设备使用时请通过 HTTPS 反向代理访问，转发 Authorization 和 WebSocket 升级请求，允许至少 22 MiB 请求体。数据库包含可读的历史正文、格式与附件，请限制目录访问权限。停服后备份数据库和同目录的 WAL 文件，或使用 SQLite 在线备份。

新版 ClipNeo 在实时连接握手时识别 v2。小段文字可直接经 WebSocket 提交。其他记录通过 HTTP 提交，超过 512 KiB 的附件先查询并上传缺失的分块。接收端复用同账号下最近缓存的 64 块，验证完整内容后再交给系统。服务端每 10 分钟按规则检查历史，并清理超过一小时仍未引用的分块。客户端接入旧服务时继续使用原来的 HTTP 和 SignalR 流程。

服务端通过 v2 握手中的 `maxFileMiB` 告知客户端文件上限。客户端默认上传上限为 200 MiB，最高可选 500 MiB。服务端逐块读取并校验，单块最多 512 KiB，无需把代理的单次请求上限调到 500 MiB。直接复制的图片仍限 20 MiB。

## 整库替换旧服务器

先停旧服务并完整备份。使用一个尚不存在的目标库，运行 `CLIPNEO_DB=/path/to/new.sqlite3 target/release/clipneo-server migrate /path/to/server`。旧目录需包含完整的 data、history 和原有的 JSON 配置。命令会检查有效记录，遇到缺失或损坏的记录时停止。迁移还会恢复当前剪贴板、删除标记和清理设置，以便离线设备重连。失败时请移走不完整的新库及其 WAL 文件，修复源数据后再重试。旧服务器的全局条数与过期时间限制不会迁移。Windows 发布包请参考[启动与升级说明](../../packaging/server/README.md)。

## 合并历史

先停止旧库写入并制作完整副本。原服务器目录应包含 `data/history.db` 和 `history/`，使用过 ClipNeo 扩展时一并保留 `clipneo.json` 和 `history/clipneo-rich/`。请指定独立的目标库，迁移期间停止目标服务。以下命令在项目根目录执行。

```sh
export CLIPNEO_DB="$PWD/clipneo-migrated.sqlite3"
target/release/clipneo-server import /path/to/server
# 核对预览数量和缺失情况后再写入
target/release/clipneo-server import /path/to/server --apply
```

Windows PowerShell 使用 `$env:CLIPNEO_DB` 设置目标路径，运行 `.\target\release\clipneo-server.exe import D:\backup\server`。也可直接传入 Ditto 数据库或 SyncClipboard 的 history.db。多用户源库需先按账号拆分。

只读扫描源库，跳过已删除、重复、缺附件和不支持的记录。保留使用时间、收藏、置顶和有效分组。空目标会继承原服务器的分组与清理规则。每条记录单独提交，中断后可重跑。不会发布历史到当前剪贴板。启动目标服务前请确认继承的清理规则适合这批旧数据。

## 隔离测试

仅使用空的临时库和测试账号。在一台 Mac 的两个终端中分别运行以下命令。不要把测试端口转发到线上。

```sh
CLIPNEO_USER=neon-test CLIPNEO_PASSWORD=isolated-test CLIPNEO_PORT=15873 \
CLIPNEO_DB="$(mktemp -d)/test.sqlite3" target/release/clipneo-server
```

```sh
CLIPNEO_TEST_NATIVE=1 cargo test --release --locked --test server -- --ignored --test-threads=1 --nocapture
```
