[← 返回 ClipNeo](../README.md) · [服务端开发](../server/native/README.md) · [Windows 服务端部署](../packaging/server/README.md)

# 构建与验证

项目使用 Rust 和 GPUI。请先安装 rustup，工具链版本由 [rust-toolchain.toml](../rust-toolchain.toml) 指定，目前为 Rust 1.100.1。以下命令都在仓库根目录运行。

## 运行与验证

先用内存样例试用面板。演示模式不读写系统剪贴板，也不连接同步服务。

```sh
cargo run --release --locked -- --demo
```

正常启动时可以加 `--background` 隐藏初始面板，或用 `--local` 只记录本机文字和富文本。请避免在同一台电脑同时运行两个剪贴板监听器。

### 工作区检查

```sh
cargo fmt --all --check
cargo clippy --workspace --release --locked --all-targets -- -D warnings
cargo test --workspace --release --locked
```

### 面板回归

在图形会话中运行 `cargo run --release --locked --example check_panel`。测试只在测试窗口内模拟按键。可以在命令末尾追加以下参数，每次选择一组。

| 追加参数 | 检查内容 |
| --- | --- |
| `-- --pin` | 面板置顶、连续单击和关闭 |
| `-- --text` | 用内存样例验证 Shift + 回车保留原格式，再右键转换富文本，检查取消编辑、多行输入和保存快捷键 |
| `-- --scroll` | 不抢键盘焦点，验证 979 条样例和搜索结果都能滚到底部 |
| `-- --focus` | 先把光标放在另一个应用的输入框里。Windows 上检查面板能否接收键盘输入，以及回车后焦点是否回到原输入框。Mac 上检查原应用是否一直保持激活。测试不会发送粘贴快捷键 |
| `-- --pinyin` | 仅限 Mac。先在另一个应用中选好系统简体拼音并关闭大写锁定。测试只向自己的首个面板发送 `zhong` 和空格，检查能否选出汉字，并确认原应用仍处于激活状态 |

在 Mac 上验证中英文切换时，分别从拼音和 ABC 输入法打开面板，检查搜索框和分组名称框的候选词。若系统已启用大写锁定键切换输入法，用实体键盘轻按 Caps Lock 来回切换，再长按检查大写锁定。

### 同步检查

`cargo run --release --locked --example check_server` 只读检查原版 SyncClipboard 配置指定的账号和历史，使用内存数据库，不输出剪贴板内容。检查独立账号请用“设置 → 同步服务器 → 测试连接”。

双客户端写入测试默认跳过。请按[隔离测试说明](../server/native/README.md#隔离测试)启动本机临时服务，确认端口指向该实例后再测试，不要连接生产服务。

## 打包 macOS 客户端

安装 Xcode 命令行工具后运行 `./packaging/macos.sh`。脚本在 `target/macos.noindex` 内临时打包，签名并压缩后自动清理临时目录。Apple 芯片版本的产物形如 `dist/ClipNeo-0.7.12/ClipNeo-0.7.12-macOS-arm64.zip`。

签名优先使用环境变量 `CLIPNEO_SIGN_IDENTITY`，其次读取本机 `packaging/.signing-identity` 中的证书指纹。两者都未配置时使用临时签名。公开发布包用 `CLIPNEO_SIGN_IDENTITY=- ./packaging/macos.sh` 构建，不要把本机签名配置或私钥加入源码包。

本机更新时保留钥匙串中的证书和私钥，沿用同一证书和应用标识。先退出旧进程，再把解压出的应用移到“应用程序”替换旧版。建议保留 ZIP 作为备份，避免聚焦搜索到多个解压后的副本。

自动安装仅适用于名为 `ClipNeo.app`、应用标识为 `local.clipneo.desktop` 的 ad hoc 签名包。安装前会校验包内版本和签名。发布时如增减应用资源文件，请同步修改 `src/updates/install.rs` 中的解压清单。

## 打包 Windows x64 客户端

两个 Windows 打包脚本都会在构建时设置 `CLIPNEO_PUBLIC_BUILD=1`，让发布的 `ClipNeo.exe` 提供“自动安装”选项。手动构建公开包时也要设置此环境变量。普通 Cargo 开发构建保留手动安装方式。

### 在 Windows 上构建

安装 Rust MSVC 工具链、Visual Studio 的“使用 C++ 的桌面开发”和包含 `fxc.exe` 的 Windows SDK，运行 `packaging\windows.cmd`。产物形如 `dist\ClipNeo-0.7.12\ClipNeo.exe`。若 GPUI 找不到着色器编译器，将 `GPUI_FXC_PATH` 指向 SDK 中的 `fxc.exe`。

### 在 Mac 上交叉构建

1. 运行 `rustup target add x86_64-pc-windows-gnullvm`，将 LLVM-MinGW 的 `bin` 目录加入 `PATH`。
2. 将 `GPUI_SHADERS_DIR` 设为同版 GPUI 在 Windows 构建生成的 16 个 `.cso` 文件所在目录的绝对路径。
3. 只检查编译时运行 `cargo check --release --locked --target x86_64-pc-windows-gnullvm -p clipneo`。打包时运行 `./packaging/windows-cross.sh`。脚本会将预编译的 Direct3D 着色器、图标和版本信息嵌入可执行文件。

交叉编译不能验证 Windows 上的窗口焦点、默认浏览器或实际粘贴行为。这些操作需要在 Windows 上测试。

## 构建独立服务端

运行 `cargo build --release --locked -p clipneo-server`。独立服务端使用 Rust、Axum 和 SQLite，不依赖 .NET。参见[服务端文档](../server/native/README.md)。旧版扩展只用于维护仍在运行的 SyncClipboard 3.3.3 实例，当前发布包不包含该扩展。
