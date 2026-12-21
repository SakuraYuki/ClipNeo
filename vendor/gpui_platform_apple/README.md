# ClipNeo 使用的 GPUI Apple 后端

源码来自 crates.io 的 `gpui_platform_apple 0.3.0`，保留上游的 Apache 2.0 许可证。根目录的 Cargo.toml 通过 `[patch.crates-io]` 引用这里的源码，不需要修改本机 Cargo 缓存。

- `panel_bitmap.rs` 用 Core Graphics 合成普通列表，复用 GPUI 已经排版好的文字、图标和图片。直接将画面写入带 sRGB 配置的 IOSurface，只有当系统不再使用上一张缓冲区时才复用它。只在 Apple GPU、不透明窗口、最多 200 万物理像素时启用。遇到阴影、旋转或其他不支持的图元时，整帧交还 Metal。位图完成后才提交，避免显示半帧。
- `metal_renderer.rs` 将初始绘制缓冲区从 2 MiB 缩到 128 KiB，仍按实际需要扩容。仅在需要时创建 Metal 队列。每个 Metal 帧从提交到 GPU 完成后 160 毫秒都持有队列引用。最后一个回调确认只剩自己和渲染器持有引用时，才释放队列。下一帧会按需重建。
- `metal_atlas.rs` 将纹理图集的默认边长从 1024 缩到 512 像素，保留大图原有的分配路径。
- `build.rs` 使用 ClipNeo 的 Cargo.lock 定位 GPUI。这个副本不单独发布。

升级 GPUI 时，请先检查上游是否已经支持空闲释放。验证时要在面板静置后再次滚动、搜索和缩放，检查重绘是否正常。比较内存时分别记录绘制峰值、静置 3 秒和关窗 10 秒后的进程物理占用。
