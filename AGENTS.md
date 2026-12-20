# ClipNeo 开发约定

本文件适用于 ClipNeo 项目。如果项目根目录存在 `AGENTS.local.md`，开始工作前一并读取，遵守其中的本机环境和操作约定。没有该文件时直接按本文执行。

## 工作范围

- 用户只问原因或要求审查时，保持只读。改功能时只动相关代码、必要的兼容处理和测试，不顺手重构无关模块。
- 改动跨平台功能时同步维护 macOS 和 Windows 实现。先说明用户能看到的变化，再说明验证结果和还没验证的部分。
- 只改文档时不用升版本、打包或重启应用。修改服务端代码时先在本机隔离验证。
- 日志、截图、提交和发布包里不要包含真实剪贴板内容、个人或公司信息、内网地址、账号凭据、数据库或本机签名材料。

## 从哪里改

- `src/main.rs` 管理应用启动、托盘和剪贴板监听。`src/platform/macos.rs`、`src/platform/windows.rs` 处理系统剪贴板、焦点恢复和粘贴。`src/shortcut.rs` 负责全局快捷键。
- `src/panel.rs` 和 `src/panel/` 实现 GPUI 历史面板、筛选、分组、预览和设置。文件图标按扩展名分类，发布时保留 `src/panel/files/LICENSE`。
- `src/history.rs` 负责本机 SQLite、拼音检索和待上传队列。`src/organizer.rs` 处理分组和清理操作。`src/connection.rs` 负责账号选择和连接检查。
- `core/src/lib.rs` 定义两端共用的协议、数据结构和传输限制。`core/src/import.rs` 读取 Ditto 和 SyncClipboard 数据，客户端在 `src/sync/import.rs` 执行导入。
- `src/sync/` 负责客户端同步。`mod.rs` 管理队列和重连，`hub.rs` 处理实时连接和 v2 协商，`fast.rs` 处理 v2 提交和附件分块，`api.rs` 和 `content.rs` 处理 HTTP 接口和内容编解码。
- 从 0.7.0 起，项目提供独立 Rust 服务端。代码在 `server/native/src/`，其中 `main.rs` 处理接口和实时连接，`store.rs` 管理 SQLite，`migrate.rs` 负责导入和整库迁移。新服务仍使用 `server/thumbnail/` 生成缩略图。`server/ClipNeo.cs` 仅供维护旧版 SyncClipboard 3.3.3 扩展。

## 改动时要保留的行为

- 面板保持紧凑。文字直接显示正文，图片显示缩略图，文件显示对应图标。类型筛选能与分组、收藏和搜索一起使用。打开面板时按需加载可见缩略图，避免一次读入所有原图和富文本格式。
- 面板置顶和记录置顶是两个功能。普通模式下，回车要粘贴回原输入框。面板置顶后，用户可以连续单击不同记录粘贴到同一输入框。单击图片缩略图只打开预览。
- 单条删除无需二次确认。删除服务器当前剪贴板里的记录时，先从本机历史隐藏，让原图和文件仍可粘贴。等服务器剪贴板换成其他内容，再由发起删除的设备联网完成删除。批量删除即使只勾选一条也要确认，并跳过当前内容。
- 新部署默认关闭自动清理。启用后按用户保存的规则处理新旧历史，跳过收藏、置顶、已分组和当前剪贴板。升级时保留原设置，不沿用旧服务的全局条数和保留天数限制。
- 本机历史按服务器和账号隔离。保留离线队列，重连时补传历史，别让离线期间的旧内容覆盖另一台设备刚复制的内容。富文本保留纯文字供旧客户端使用，旧历史没有格式时按纯文本处理。
- v2 可通过 WebSocket 直接提交短文字。超过 512 KiB 的附件按 512 KiB 分块，只上传缺失的块，接收端校验完整内容后再交给系统。新客户端连接旧服务时回退到 HTTP 和 SignalR，Rust 服务端也要兼容 0.6.6 客户端。
- 用户从设置导入历史时，先只读预览，确认后再写入。保留原使用时间，跳过重复记录，不改变当前剪贴板。联网导入会写入当前账号，仅本机模式只导入文字和富文本。

## 验证

在项目根目录运行命令。Rust 版本以 `rust-toolchain.toml` 为准。按改动范围选择检查，代码和环境没变化时不用重复跑已通过的检查。下面的命令覆盖整个工作区，只查客户端时可把 `--workspace` 换成 `-p clipneo`。

```sh
cargo fmt --all --check
cargo clippy --workspace --release --locked --all-targets -- -D warnings
cargo test --workspace --release --locked
```

- 调界面优先用 `cargo run --release --locked -- --demo`，只展示内存样例。调试时可固定面板，避免抢走用户正在操作的窗口焦点。
- 面板回归用 `cargo run --release --locked --example check_panel`。追加 `-- --pin` 检查置顶与连续单击，`-- --scroll` 检查 979 条记录和搜索结果，Mac 上用 `-- --focus` 检查焦点。焦点检查不发送实际粘贴按键。需要验证真实粘贴时，只在临时输入框中操作。
- 服务端写入测试只能连接隔离实例。先运行 `cargo build --release --locked -p clipneo-server`，按 [服务端隔离测试说明](server/native/README.md#隔离测试) 用测试账号和空临时库启动服务。确认 `127.0.0.1:15873` 指向该实例后，在另一终端运行 `CLIPNEO_TEST_NATIVE=1 cargo test --release --locked --test server -- --ignored --test-threads=1`。禁止把测试端口转发到线上。
- 使用独立账号时，在“设置 → 同步服务器”检查连接和协议版本。`cargo run --release --locked --example check_server` 只读检查原版 SyncClipboard 配置指定的账号和历史，不读取系统钥匙串里的独立账号。
- 在 Mac 上按 `README.md` 和 `packaging/windows-cross.sh` 配好 LLVM-MinGW 和 GPUI 着色器，运行 `cargo check --release --locked --target x86_64-pc-windows-gnullvm -p clipneo`。涉及服务端时加 `-p clipneo-server`。只检查编译时不要运行打包脚本。汇报时区分交叉编译、Windows 启动检查、隔离同步测试和真实双机实测。

## 安装与发布

- 如果数据目录里只有旧版的 `ClipNeon/history.sqlite3`，客户端会沿用旧库。迁移前先备份实际使用的数据库和待同步内容。
- Mac 用 `./packaging/macos.sh` 构建。更新前核对应用标识、签名和待上传队列，退出旧进程。更新后检查版本、进程和同步状态。同一台电脑只运行一个剪贴板监听器。
- 公开发布时核对客户端、共享库和服务端的 Cargo 版本、`packaging/Info.plist`、Windows 打包脚本和发布说明。发布包包括 macOS arm64 客户端、Windows x64 客户端、Windows x64 独立服务端和 `SHA256SUMS.txt`。公开 Mac 包使用 ad hoc 签名（`CLIPNEO_SIGN_IDENTITY=- ./packaging/macos.sh`）。不要把 `packaging/.signing-identity` 放进源码包。

## 服务端更新与迁移

- 获准更新后，先在隔离实例验证，再停服并确认服务进程已退出。备份原程序、配置和整个 `data` 目录（含 SQLite 和 WAL），替换程序时保留现有账号、数据库和代理配置。
- 重启服务后核对认证、v2 实时连接、当前剪贴板和历史。失败时先停服并保留新增数据，再恢复原程序和对应备份。
- 日常升级 Rust 服务端无需重新迁移。只有从旧版 SyncClipboard 整库切换时才按 [Windows 部署说明](packaging/server/README.md) 执行 `migrate`。先停旧服务并完整备份，目标库必须尚不存在。迁移后核对历史、删除标记、收藏、分组、清理规则和当前剪贴板。
- 向已有库合并历史时，先停止目标服务并备份，使用 `import` 预览，确认后再加 `--apply`。合并不会替换当前剪贴板。
