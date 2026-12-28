<p align="center">
  <img src="packaging/ClipNeo-preview.png" width="88" alt="ClipNeo 图标">
</p>

# ClipNeo

在 Mac 上复制一段富文本、一张截图或整个文件夹，直接到 Windows 上粘贴，反过来也一样。ClipNeo 可以通过你自己的服务器同步剪贴板和历史记录。只在本机管理文字和富文本时，无需配置服务器。

![ClipNeo 历史面板，右键点击网址可在默认浏览器中打开或复制网址](docs/assets/panel.png)

## 核心功能

- **快速查找**　搜正文、全拼或拼音首字母，也可以组合使用类型、收藏和分组筛选。
- **连续粘贴**　置顶面板后，依次单击多条记录，粘贴到同一个输入框。
- **直接打开**　右键打开网址、文件、文件夹或原图，也可以定位文件、复制路径。单击缩略图即可预览。
- **大文件同步**　默认每次可上传 200 MiB，最高可调至 [500 MiB](docs/sync.md#文件上传上限)。面板显示上传进度，断网后可继续补传。
- **整理历史**　收藏、置顶和分组可跨设备同步。需要时可开启超长文字自动清理，或从 Ditto、SyncClipboard 导入旧记录。

## 下载安装

前往 [GitHub Releases 下载最新版](https://github.com/SakuraYuki/ClipNeo/releases/latest)。同一版本的 `SHA256SUMS.txt` 提供各个 ZIP 的校验值。

| 平台 | 安装方式 |
| --- | --- |
| Windows x64 | 解压客户端 ZIP，运行 `ClipNeo.exe` |
| Apple 芯片 Mac | 解压后将 `ClipNeo.app` 移入“应用程序”。自动粘贴需要[辅助功能权限](docs/usage.md#无法自动粘贴时) |
| Windows x64 自托管服务端 | 初次部署请阅读[服务端安装与迁移说明](packaging/server/README.md) |

客户端默认[自动检查并下载新版](docs/usage.md#客户端更新)。公开版可在“设置 → 更新”中开启“自动安装”，等面板关闭、待上传队列清空后在后台更新并重启。公开 Mac 包使用 ad hoc 签名，未经 Apple 公证。Windows 程序未签名。首次启动时系统可能提示无法验证开发者。

### 账号保存与迁移

> **独立账号的密码以明文保存在本机的 `clipneo-account.json` 中。** 如果文件还不存在，首次正常启动时会从 Mac 登录钥匙串或 Windows 凭据管理器迁移已有的独立账号。文件只授权当前用户访问，同一用户运行的其他程序也能读取。请勿分享或上传此文件。[查看文件位置与迁移细节](docs/sync.md#账号保存与迁移)

历史数据库和附件缓存也包含明文内容。ClipNeo 无法识别所有未标记的密码，复制文件夹时也会包含隐藏文件。详见[数据存储与隐私](docs/storage.md)。

## 快速上手

1. 复制一段文字，点一下准备粘贴的位置。
2. 在 Windows 按 **Ctrl + Shift + Alt + K**，在 Mac 按 **Control + Shift + Option + K**。
3. 输入关键词或拼音，按 ↑ 或 ↓ 选择记录。按 **回车** 粘贴。选中富文本时，按 **Shift + 回车** 只粘贴文字，其他类型按这个组合键只复制。

要在设备间同步，在两台电脑的“设置 → 同步服务器”中填写同一服务器的 HTTPS 地址和账号，点“保存并重启 ClipNeo”。面板显示“实时同步”后，就可以在另一台电脑上粘贴了。

## 详细文档

| 文档 | 内容 |
| --- | --- |
| [日常使用与快捷键](docs/usage.md) | 搜索、右键菜单、连续粘贴、分组、清理与权限排查 |
| [同步设置与账号管理](docs/sync.md) | 第一次连接、沿用 SyncClipboard 配置、更换账号、离线同步 |
| [升级与导入历史](docs/migration.md) | 客户端升级、导入 Ditto 和 SyncClipboard、整库迁移 |
| [数据存储、隐私与限制](docs/storage.md) | 本机文件位置、缓存、传输上限、富文本格式 |
| [构建与验证](docs/development.md) | Rust 和 GPUI 开发环境、两端打包、回归测试 |
| [独立服务端](server/native/README.md) | 运行配置、同步协议、数据迁移与隔离测试 |
