# ClipNeo Server 0.7.13 · Windows x64

服务端由 Rust 编写，可独立运行。每个实例使用一个账号，多台设备共享剪贴板、历史和分组。连接原版 SyncClipboard 客户端的设备请先换用 ClipNeo。旧版 ClipNeo 0.6.6 仍可使用兼容接口。

同步超过 20 MiB 的文件时，请将发送端、接收端和服务端都升级到 0.7.13 或更高版本。客户端默认上限为 200 MiB，可在“设置 → 常规 → 文件同步”调至 500 MiB。大文件按 512 KiB 分块传输，无需为此提高代理的请求体上限。

## 首次部署

1. 将 ZIP 解压到仅管理员和运行账号能访问的目录。不要放在网站的静态目录中。
2. 双击 **Start-ClipNeo-Server.cmd**。启动器会在 data\appsettings.json 生成账号和随机密码。端口默认为 5033。修改配置后需要重启服务。按 Ctrl+C 可停止前台服务。
3. 在服务器上运行 curl.exe -i http://127.0.0.1:5033/api/clipneo/formats，未登录时应返回 401。加上 -u clipneo 并在提示时输入密码，空实例应返回 200 和空数组。
4. 程序只监听本机。跨设备访问时使用 HTTPS 反向代理，转发 Authorization 和 WebSocket 升级请求，并允许至少 25 MiB 的请求体。请妥善保护含明文密码的配置以及含历史和附件的 data\clipneo.sqlite3。
5. 两端打开“设置 → 同步服务器”，填写同一 HTTPS 地址和账号。测试并保存后，连接成功时应显示“同步协议 v2”。

## 从旧版整库切换

先停旧服务，备份整个原目录，保留 data\server 及其所有子目录、分组文件和当前剪贴板文件。解压新版到新目录，先不要启动。打开 PowerShell，进入新目录，按实际位置调整旧路径并执行以下命令。

~~~powershell
$old = 'D:\backup\old\data'
$env:CLIPNEO_DB = "$PWD\data\clipneo.sqlite3"
New-Item -ItemType Directory -Path .\data -ErrorAction Stop
.\ClipNeo-Server.exe import "$old\server"
# 确认预览没有缺失、损坏或重复，再整库迁移
.\ClipNeo-Server.exe migrate "$old\server"
if ($LASTEXITCODE -ne 0) { throw 'Migration failed' }
$account = (Get-Content -Raw -Encoding UTF8 "$old\appsettings.json" | ConvertFrom-Json).AppSettings
@{Port=5033;AppSettings=@{UserName=$account.UserName;Password=$account.Password}} | ConvertTo-Json | Out-File -Encoding utf8 -NoClobber .\data\appsettings.json
.\Start-ClipNeo-Server.cmd
~~~

整库迁移要求全新的目标库。它会恢复有效历史、删除标记、分组、清理规则和当前剪贴板。迁移中断时请保留旧库，移走不完整的新目标库及相关 WAL 文件再重试。需要合并到已有库时请用 import 路径 --apply，这不会替换当前剪贴板。

旧服务的总条数和全局保留天数不会沿用。新版按 ClipNeo 的超长文字规则清理。核对历史、收藏、图片和实时连接后再清理旧程序。回滚前先停新服务，保留切换后的新增数据，再恢复原程序和对应的备份。
