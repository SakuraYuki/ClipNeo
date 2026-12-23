use super::*;
use clipneo_core::{MAX_TEXT, Profile, TextAction, TextEdit};
use gpui_component::{
    input::{Textarea, TextareaState},
    menu::{ContextMenuExt, PopupMenuItem},
};

pub(super) struct Editor {
    key: String,
    modified: i64,
    input: Entity<TextareaState>,
}

impl Panel {
    pub(super) fn text_menu(&self, row: Div, entry: &Entry, cx: &Context<Self>) -> AnyElement {
        let panel = cx.weak_entity();
        let key = entry.key.clone();
        let rich = entry.rich;
        let modified = entry.modified;
        let url = manage::web_url(entry);
        let demo = self.demo;
        row.id(SharedString::from(key.clone()))
            .context_menu(move |mut menu, _, _| {
                let action = |label: &'static str, copy: bool| {
                    let key = key.clone();
                    let panel = panel.clone();
                    PopupMenuItem::new(label)
                        .disabled(!copy && modified.is_none())
                        .on_click(move |_, w, cx| {
                            _ = panel.update(cx, |s, cx| {
                                s.text_action(&key, modified, rich, copy, w, cx);
                            });
                        })
                };
                if let Some(url) = url.clone() {
                    menu = menu
                        .item(
                            PopupMenuItem::new("在默认浏览器中打开")
                                .disabled(demo)
                                .on_click(move |_, _, cx| cx.open_url(url.as_str())),
                        )
                        .item(action("复制网址", true));
                }
                if rich {
                    menu.item(action("转换为纯文本", false))
                        .item(action("复制富文本", true))
                } else {
                    menu.item(action("编辑文本", false))
                }
            })
            .occlude(true)
            .into_any_element()
    }

    fn text_action(
        &mut self,
        key: &str,
        modified: Option<i64>,
        rich: bool,
        copy: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.manage.mode != Mode::Browse
            || self.viewing_image()
            || self.manage.saving
            || self.editor.is_some()
        {
            return;
        }
        // A sync event can reorder or replace rows while the menu is open.
        let Some(i) = self.visible.iter().position(|&idx| {
            let row = &self.rows[idx];
            row.key == key && row.rich == rich && row.modified == modified
        }) else {
            self.manage.feedback = Some("记录已变化，请重新选择".into());
            cx.notify();
            return;
        };
        self.selected = i;
        if copy {
            self.choose(Choice::Copy, w, cx);
        } else if let Some(modified) = modified {
            self.attachment_task = None;
            self.message = None;
            self.manage.feedback = None;
            if rich {
                self.save_text(
                    TextEdit {
                        key: key.to_owned(),
                        modified,
                        action: TextAction::ConvertToPlain,
                    },
                    w,
                    cx,
                );
            } else {
                self.edit_text(self.visible[i], modified, w, cx);
            }
        }
    }

    fn edit_text(&mut self, index: usize, modified: i64, w: &mut Window, cx: &mut Context<Self>) {
        let row = &self.rows[index];
        let key = row.key.clone();
        if let Some(p) = row.remote.as_ref().filter(|p| p.has_data) {
            let Some(client) = &self.client else { return };
            let request = client.resolve_with_format(p.clone(), false);
            self.manage.feedback = Some("正在读取完整文字…".into());
            self.attachment_task = Some(cx.spawn_in(w, async move |weak, cx| {
                let result = request.await;
                _ = weak.update_in(cx, |s, w, cx| {
                    s.manage.feedback = None;
                    cx.notify();
                    if s.manage.mode != Mode::Browse
                        || s.viewing_image()
                        || s.manage.saving
                        || !s.visible.get(s.selected).is_some_and(|&i| {
                            s.rows[i].key == key
                                && s.rows[i].modified == Some(modified)
                                && !s.rows[i].rich
                        })
                    {
                        return;
                    }
                    if let Ok(Ok(Content::Text(text))) = result {
                        s.open_editor(key, modified, text, w, cx);
                    } else {
                        s.manage.feedback = Some("无法读取完整文字，请检查连接后重试".into());
                        cx.notify();
                    }
                });
            }));
            cx.notify();
        } else {
            self.open_editor(key, modified, row.text().to_owned(), w, cx);
        }
    }

    fn open_editor(
        &mut self,
        key: String,
        modified: i64,
        text: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| TextareaState::new(w, cx).default_value(text));
        // The popup menu restores the old focus after its click handler returns.
        let focus = input.focus_handle(cx);
        w.on_next_frame(move |w, cx| w.focus(&focus, cx));
        self.editor = Some(Editor {
            key,
            modified,
            input,
        });
        self.manage.feedback = None;
        cx.notify();
    }

    fn close_editor(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.editor = None;
        self.manage.feedback = None;
        self.query.update(cx, |i, cx| i.focus(w, cx));
        cx.notify();
    }

    fn save_editor(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = &self.editor else { return };
        if self.manage.saving || edit.input.read(cx).is_composing() {
            return;
        }
        let text = edit.input.read(cx).value();
        let error = if text.trim().is_empty() {
            Some("请输入文字，不能只保存空格或换行")
        } else if text.len() > MAX_TEXT {
            Some("文字超过 8 MiB，请缩短后再保存")
        } else if let Some(row) = self
            .rows
            .iter()
            .find(|r| r.key == edit.key && r.modified == Some(edit.modified) && !r.rich)
        {
            let next = self.client.is_some().then(|| Profile::text(&text).id());
            let matches = |r: &Entry| {
                next.as_ref()
                    .map_or_else(|| r.text() == text.as_ref(), |k| r.key == *k)
            };
            if matches(row) {
                self.close_editor(w, cx);
                return;
            }
            self.rows
                .iter()
                .any(matches)
                .then_some("已有相同文字，请修改后再保存")
        } else {
            Some("原记录已被更新或删除，请先复制草稿再返回")
        };
        if let Some(error) = error {
            self.manage.feedback = Some(error.into());
            cx.notify();
            return;
        }
        self.save_text(
            TextEdit {
                key: edit.key.clone(),
                modified: edit.modified,
                action: TextAction::Replace(text.to_string()),
            },
            w,
            cx,
        );
    }

    fn save_text(&mut self, edit: TextEdit, w: &mut Window, cx: &mut Context<Self>) {
        self.manage.saving = true;
        self.manage.feedback = Some("正在保存…".into());
        cx.notify();
        if let Some(client) = &self.client {
            let request = client.edit_text(edit);
            cx.spawn_in(w, async move |weak, cx| {
                let result = request
                    .await
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("同步已停止")));
                _ = weak.update_in(cx, |s, w, cx| s.text_saved(result, w, cx));
            })
            .detach();
        } else {
            let result = self.history.lock().unwrap().edit_local_text(edit);
            self.text_saved(result, w, cx);
        }
    }

    fn text_saved(&mut self, result: anyhow::Result<()>, w: &mut Window, cx: &mut Context<Self>) {
        self.manage.saving = false;
        let editing = self.editor.is_some();
        let message = match result {
            Ok(()) => {
                if editing {
                    self.close_editor(w, cx);
                }
                let view = self.history.lock().unwrap().snapshot();
                if let Ok(view) = view {
                    self.refresh(view, cx);
                } else {
                    self.manage.feedback = Some("已保存，请重新打开面板刷新历史".into());
                    cx.notify();
                    return;
                }
                if editing {
                    "已保存文字"
                } else {
                    "已转换为纯文本"
                }
            }
            Err(_) if self.client.is_none() => "本机保存失败，请检查记录是否已变化或重复",
            Err(e) => match e
                .downcast_ref::<reqwest::Error>()
                .and_then(reqwest::Error::status)
            {
                Some(reqwest::StatusCode::CONFLICT) => "原记录已变化或文字重复，未保存",
                Some(reqwest::StatusCode::NOT_FOUND | reqwest::StatusCode::METHOD_NOT_ALLOWED) => {
                    "请先升级独立服务端以支持修改文字"
                }
                _ => "未能确认保存结果，请检查连接并刷新历史",
            },
        };
        self.manage.feedback = Some(message.into());
        cx.notify();
    }

    pub(super) fn text_page(&self, editor: &Editor, cx: &mut Context<Self>) -> Div {
        let shortcut = if cfg!(target_os = "macos") {
            "⌘ S 保存"
        } else {
            "Ctrl + S 保存"
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .bg(rgb(0xffffff))
            .text_color(rgb(0x1e303b))
            .capture_key_down(cx.listener(|s, e: &KeyDownEvent, w, cx| {
                let save = if cfg!(target_os = "macos") {
                    Modifiers::command()
                } else {
                    Modifiers::control()
                };
                if e.keystroke.key == "s" && e.keystroke.modifiers == save {
                    w.prevent_default();
                    cx.stop_propagation();
                    if !e.is_held {
                        s.save_editor(w, cx);
                    }
                }
            }))
            .capture_action(cx.listener(|s, _: &Escape, w, cx| {
                if !s.manage.saving
                    && s.editor
                        .as_ref()
                        .is_some_and(|e| !e.input.read(cx).is_composing())
                {
                    cx.stop_propagation();
                    s.close_editor(w, cx);
                }
            }))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(15.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .on_mouse_down(MouseButton::Left, |_, w, _| w.start_window_move())
                            .child("编辑文本"),
                    )
                    .child(Self::action(
                        "cancel-text",
                        "取消",
                        false,
                        cx,
                        Self::close_editor,
                    ))
                    .child(Self::action(
                        "save-text",
                        "保存",
                        true,
                        cx,
                        Self::save_editor,
                    )),
            )
            .child(
                div().flex_1().min_h_0().child(
                    Textarea::new(&editor.input)
                        .h(relative(1.))
                        .readonly(self.manage.saving),
                ),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(px(12.))
                    .text_color(rgb(0x60717b))
                    .child(
                        self.manage
                            .feedback
                            .clone()
                            .unwrap_or_else(|| format!("回车换行    {shortcut}    Esc 取消")),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::Choice;
    #[test]
    fn shift_enter_only_pastes_plain_for_formatted_rows() {
        assert_eq!(Choice::enter(true, true), Choice::PastePlain);
        assert_eq!(Choice::enter(true, false), Choice::Copy);
        assert_eq!(Choice::enter(false, true), Choice::Paste);
        assert_eq!(Choice::enter(false, false), Choice::Paste);
    }
}
