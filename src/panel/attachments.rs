use super::*;
use gpui_component::menu::{ContextMenuExt, PopupMenuItem};

#[derive(Clone, Copy)]
enum Action {
    Open,
    Reveal,
    CopyPaths,
}

impl Panel {
    pub(super) fn attachment_menu(row: Div, entry: &Entry, cx: &Context<Self>) -> AnyElement {
        let panel = cx.weak_entity();
        let key = entry.key.clone();
        let multiple = entry
            .remote
            .as_ref()
            .is_some_and(|p| p.kind == Kind::Group && p.text.contains('\n'));
        row.id(SharedString::from(key.clone()))
            .context_menu(move |mut menu, _, _| {
                let item = |label: &'static str, action| {
                    let panel = panel.clone();
                    let key = key.clone();
                    PopupMenuItem::new(label).on_click(move |_, _, cx| {
                        _ = panel.update(cx, |s, cx| s.use_attachment(&key, action, cx));
                    })
                };
                if !multiple {
                    menu = menu.item(item("打开", Action::Open));
                }
                menu.item(item("打开所在目录", Action::Reveal))
                    .item(item("复制文件路径", Action::CopyPaths))
            })
            .occlude(true)
            .into_any_element()
    }

    fn use_attachment(&mut self, key: &str, action: Action, cx: &mut Context<Self>) {
        let Some(profile) = self
            .rows
            .iter()
            .find(|r| r.key == key)
            .and_then(|r| r.remote.clone())
        else {
            self.manage.feedback = Some("这条记录已移除".into());
            cx.notify();
            return;
        };
        let Some(client) = self.client.clone().filter(|_| !self.demo) else {
            self.manage.feedback = Some("演示模式不打开文件或复制路径".into());
            cx.notify();
            return;
        };
        let before = platform::revision();
        let request = cx
            .background_executor()
            .spawn(async move { client.attachment_paths(profile).await });
        self.manage.feedback = Some("正在读取附件…".into());
        cx.notify();
        self.attachment_task = Some(cx.spawn(async move |weak, cx| {
            let result = request.await;
            _ = weak.update(cx, |s, cx| {
                s.manage.feedback = None;
                cx.notify();
                let Ok(paths) = result else {
                    s.manage.feedback = Some("无法读取附件，请检查网络和文件是否可用".into());
                    return;
                };
                match action {
                    Action::CopyPaths => {
                        let text = paths
                            .iter()
                            .map(|p| p.to_string_lossy())
                            .collect::<Vec<_>>()
                            .join("\n");
                        let message = if platform::revision() != before {
                            "剪贴板已变化，已取消复制路径"
                        } else if platform::write(&text) {
                            // Do not upload local paths as new clipboard history.
                            if let Some(client) = &s.client {
                                client.written(platform::revision());
                            }
                            "已复制文件路径"
                        } else {
                            "剪贴板正忙，请重试"
                        };
                        s.manage.feedback = Some(message.into());
                    }
                    _ if paths.len() > 1 => {
                        if let Some(parent) = paths[0].parent() {
                            cx.open_with_system(parent);
                        }
                    }
                    Action::Open => cx.open_with_system(&paths[0]),
                    Action::Reveal => cx.reveal_path(&paths[0]),
                }
            });
        }));
    }
}
