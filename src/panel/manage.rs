use super::*;
use crate::organizer::{Change, Organizer, Selection};
use gpui_component::menu::{ContextMenuExt, PopupMenuItem};
use std::collections::BTreeMap;

#[derive(Clone, PartialEq, Default)]
pub(super) enum Filter {
    #[default]
    All,
    Starred,
    Ungrouped,
    Long,
    Group(String),
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum ContentType {
    Plain,
    Rich,
    Url,
    Image,
    File,
}

impl ContentType {
    fn of(e: &Entry) -> Self {
        match e.remote.as_ref().map_or(Kind::Text, |p| p.kind) {
            Kind::Image => Self::Image,
            Kind::File | Kind::Group => Self::File,
            Kind::Text if e.rich => Self::Rich,
            Kind::Text if web_url(e).is_some() => Self::Url,
            Kind::Text => Self::Plain,
        }
    }
}

// Only complete, plain-text URLs are eligible for both the filter and the menu.
fn web_url(entry: &Entry) -> Option<reqwest::Url> {
    if entry.rich
        || entry
            .remote
            .as_ref()
            .is_some_and(|p| p.kind != Kind::Text || p.has_data)
    {
        return None;
    }
    let text = entry.text().trim();
    let www = text
        .get(..4)
        .is_some_and(|s| s.eq_ignore_ascii_case("www."));
    if !(www
        || text
            .get(..7)
            .is_some_and(|s| s.eq_ignore_ascii_case("http://"))
        || text
            .get(..8)
            .is_some_and(|s| s.eq_ignore_ascii_case("https://")))
        || text.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    let full;
    let url = if www {
        full = format!("https://{text}");
        &full
    } else {
        text
    };
    let url = reqwest::Url::parse(url).ok()?;
    let host = url.host_str()?;
    if www && host.len() <= 4 {
        return None;
    }
    Some(url)
}

#[derive(PartialEq, Default)]
pub(super) enum Mode {
    #[default]
    Browse,
    Batch,
    Move,
    Confirm,
    Name(Option<String>),
    Dissolve(String),
    Settings,
}
#[derive(Default)]
pub(super) struct Manage {
    pub data: Organizer,
    pub draft: Organizer,
    pub filter: Filter,
    pub content: Option<ContentType>,
    pub mode: Mode,
    pub selected: BTreeMap<String, i64>,
    pub saving: bool,
    pub feedback: Option<String>,
}

impl Manage {
    pub fn accepts(&self, e: &Entry) -> bool {
        if self.content.is_some_and(|kind| kind != ContentType::of(e)) {
            return false;
        }
        match &self.filter {
            Filter::All => true,
            Filter::Starred => e.starred,
            Filter::Ungrouped => !self.data.members.contains_key(&e.key),
            Filter::Long => e.text_len().is_some_and(|n| n > self.data.limit),
            Filter::Group(g) => self.data.members.get(&e.key) == Some(g),
        }
    }
    pub fn toggle(&mut self, e: &Entry) {
        if self.mode != Mode::Batch || self.saving {
            return;
        }
        if let Some(modified) = e.modified
            && self.selected.remove(&e.key).is_none()
        {
            self.selected.insert(e.key.clone(), modified);
        }
    }
    pub fn reset(&mut self) {
        self.mode = Mode::Browse;
        self.selected.clear();
        self.feedback = None;
    }
}

impl Panel {
    pub(super) fn url_menu(&self, row: Div, entry: &Entry, cx: &Context<Self>) -> AnyElement {
        let Some(url) = web_url(entry) else {
            return row.into_any_element();
        };
        let panel = cx.weak_entity();
        let key = entry.key.clone();
        let demo = self.demo;
        row.id(SharedString::from(key.clone()))
            .context_menu(move |menu, _, _| {
                let url = url.clone();
                let key = key.clone();
                let panel = panel.clone();
                menu.item(
                    PopupMenuItem::new("在默认浏览器中打开")
                        .disabled(demo)
                        .on_click(move |_, _, cx| cx.open_url(url.as_str())),
                )
                .item(PopupMenuItem::new("复制网址").on_click(move |_, w, cx| {
                    // A sync refresh may have reordered the rows while the menu was open.
                    _ = panel.update(cx, |s, cx| {
                        if s.manage.mode == Mode::Browse
                            && !s.viewing_image()
                            && let Some(i) =
                                s.visible.iter().position(|&idx| s.rows[idx].key == key)
                        {
                            s.selected = i;
                            s.choose(false, w, cx);
                        }
                    });
                }))
            })
            .occlude(true)
            .into_any_element()
    }

    pub(super) fn mark_row(&mut self, i: usize, mark: Mark, cx: &mut Context<Self>) {
        if self.manage.saving || self.manage.mode != Mode::Browse {
            return;
        }
        let Some(&index) = self.visible.get(i) else {
            return;
        };
        let entry = &self.rows[index];
        if entry.modified.is_none() {
            return;
        }
        self.selected = i;
        self.apply(
            Change::Mark {
                key: entry.key.clone(),
                mark,
            },
            cx,
        );
    }

    pub(super) fn delete_row(&mut self, i: usize, w: &mut Window, cx: &mut Context<Self>) {
        if self.manage.saving || self.manage.mode != Mode::Browse {
            return;
        }
        let Some(&index) = self.visible.get(i) else {
            return;
        };
        let entry = &self.rows[index];
        self.selected = i;
        let reason = if entry.pinned {
            "请先取消置顶，再删除这条记录"
        } else if entry.starred {
            "请先点击星标取消收藏，再删除这条记录"
        } else if let Some(stamp) = entry.modified {
            let selection = Selection {
                revision: self.manage.data.revision,
                items: BTreeMap::from([(entry.key.clone(), stamp)]),
            };
            if self.viewing_image() {
                self.back(w, cx);
            }
            self.apply(Change::DeleteOne(selection), cx);
            return;
        } else {
            "请等待上传完成再删除"
        };
        self.manage.feedback = Some(reason.into());
        cx.notify();
    }

    pub(super) fn filter_rows(&mut self, cx: &mut Context<Self>) {
        let query = self.query.read(cx).value().to_lowercase();
        self.visible = self
            .rows
            .iter()
            .enumerate()
            .filter_map(|(i, e)| (self.manage.accepts(e) && e.matches(&query)).then_some(i))
            .collect();
        self.selected = 0;
        self.scroll
            .reset_with_uniform_height(self.visible.len(), self.row_height());
        cx.notify();
    }

    pub(super) fn refresh(&mut self, mut view: Snapshot, cx: &mut Context<Self>) {
        let mut top = self.scroll.logical_scroll_top();
        let anchor = self
            .visible
            .get(top.item_ix)
            .map(|&idx| self.rows[idx].key.clone());
        let old_index = self.selected;
        let old = self
            .visible
            .get(self.selected)
            .map(|i| self.rows[*i].key.clone());
        if self.manage.data.revision != view.organizer.revision
            && !self.manage.saving
            && matches!(
                self.manage.mode,
                Mode::Dissolve(_) | Mode::Confirm | Mode::Name(_) | Mode::Move
            )
        {
            self.manage.reset();
            self.manage.feedback = Some("分组已在其他设备更新，请重新选择".into());
        }
        if self.manage.mode == Mode::Settings
            && self.manage.data.revision != view.organizer.revision
            && !self.manage.saving
        {
            self.manage.draft = view.organizer.clone();
            self.manage.feedback = Some("其他设备已更新设置，请检查最新规则".into());
        }
        self.manage.data = view.organizer;
        if let Filter::Group(g) = &self.manage.filter
            && !self.manage.data.groups.contains(g)
        {
            self.manage.filter = Filter::All;
        }
        if self.keep_open {
            // Reusing a record updates its timestamp. Keep existing click targets
            // in place during a pinned session, still admitting new records at the top.
            let positions: std::collections::HashMap<_, _> = self
                .rows
                .iter()
                .enumerate()
                .map(|(i, row)| (row.key.as_str(), i))
                .collect();
            view.rows
                .sort_by_key(|row| (!row.pinned, positions.get(row.key.as_str()).copied()));
        }
        self.rows = view.rows;
        self.filter_rows(cx);
        self.manage.selected.retain(|key, stamp| {
            self.visible
                .iter()
                .any(|i| self.rows[*i].key == *key && self.rows[*i].modified == Some(*stamp))
        });
        if self.manage.selected.is_empty() && matches!(self.manage.mode, Mode::Confirm | Mode::Move)
        {
            self.manage.mode = Mode::Batch;
        }
        if let Some(k) = old
            && !self.visible.is_empty()
        {
            self.selected = self
                .visible
                .iter()
                .position(|i| self.rows[*i].key == k)
                .unwrap_or_else(|| old_index.min(self.visible.len() - 1));
            // Sync notifications should not drag the viewport back to an offscreen selection.
            if top.item_ix > 0 || top.offset_in_item > px(0.) {
                if let Some(row) =
                    anchor.and_then(|k| self.visible.iter().position(|&i| self.rows[i].key == k))
                {
                    top.item_ix = row;
                } else {
                    top.item_ix = top.item_ix.min(self.visible.len() - 1);
                    top.offset_in_item = px(0.);
                }
                self.scroll.scroll_to(top);
            }
        }
    }

    fn done(
        &mut self,
        single: bool,
        result: anyhow::Result<Option<usize>>,
        cx: &mut Context<Self>,
    ) {
        self.manage.saving = false;
        if self.manage.mode != Mode::Settings {
            self.manage.reset();
        }
        let saved_settings = self.manage.mode == Mode::Settings && result.is_ok();
        self.manage.feedback = if matches!(result, Ok(None)) && !saved_settings {
            None
        } else {
            Some(match result {
                Ok(Some(0)) if single && self.client.is_some() => {
                    "已从本机移除，剪贴板更新后会同步删除".into()
                }
                Ok(Some(1)) if single => "已删除这条历史".into(),
                Ok(Some(0)) => {
                    "没有删除。请检查记录是否刚更新、已受保护或仍是服务器当前剪贴板".into()
                }
                Ok(Some(n)) => format!("已删除 {n} 条，受保护或刚更新的记录会保留"),
                Ok(None) => "已保存".into(),
                Err(error)
                    if error
                        .downcast_ref::<reqwest::Error>()
                        .and_then(reqwest::Error::status)
                        == Some(reqwest::StatusCode::CONFLICT) =>
                {
                    "服务器拒绝了这次操作，请核对分组和清理设置后重试".into()
                }
                Err(_) => "未能确认操作结果，请检查连接并刷新历史后重试".into(),
            })
        };
        let view = self.history.lock().unwrap().snapshot();
        if let Ok(view) = view {
            if saved_settings {
                self.manage.draft = view.organizer.clone();
                self.manage.data = view.organizer.clone();
            }
            self.refresh(view, cx);
        }
        cx.notify();
    }

    pub(super) fn apply(&mut self, change: Change, cx: &mut Context<Self>) {
        if self.manage.saving {
            return;
        }
        let single = matches!(change, Change::DeleteOne(_));
        self.manage.saving = true;
        self.manage.feedback = Some("正在保存…".into());
        if let Some(client) = &self.client {
            let result = client.change(change);
            cx.spawn(async move |weak, cx| {
                let result = result
                    .await
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("同步服务已停止")));
                _ = weak.update(cx, |this, cx| this.done(single, result, cx));
            })
            .detach();
        } else {
            let result = self.history.lock().unwrap().change_local(change);
            self.done(single, result.map_err(Into::into), cx);
        }
        cx.notify();
    }

    pub(super) fn save_name(&mut self, cx: &mut Context<Self>) {
        let Mode::Name(old) = &self.manage.mode else {
            return;
        };
        let mut data = self.manage.data.clone();
        let name = self.name.read(cx).value();
        if !data.rename(old.as_deref(), &name) {
            self.manage.feedback = Some("请输入不重复的组名，最长 40 个字符".into());
            cx.notify();
            return;
        }
        for key in self.manage.selected.keys() {
            data.members.insert(key.clone(), name.trim().into());
        }
        self.apply(Change::Save(data), cx);
    }

    fn edit_name(&mut self, old: Option<String>, w: &mut Window, cx: &mut Context<Self>) {
        self.name.update(cx, |input, cx| {
            input.set_value(old.clone().unwrap_or_default(), w, cx);
            input.focus(w, cx);
        });
        self.manage.mode = Mode::Name(old);
    }

    pub(super) fn action(
        id: impl Into<ElementId>,
        text: impl Into<SharedString>,
        active: bool,
        cx: &mut Context<Self>,
        f: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        div()
            .id(id)
            .flex_none()
            .h(px(25.))
            .flex()
            .items_center()
            .px(px(5.))
            .rounded_md()
            .bg(rgb(if active { 0x117968 } else { 0xf1f5f6 }))
            .text_color(rgb(if active { 0xffffff } else { 0x385361 }))
            .text_size(px(13.))
            .hover(|s| s.bg(rgb(if active { 0x0e695c } else { 0xe0eeec })))
            .cursor_pointer()
            .child(text.into())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, w, cx| {
                if !this.manage.saving {
                    this.manage.feedback = None;
                    this.message = None;
                    f(this, w, cx);
                    cx.notify();
                }
            }))
    }

    fn pick(&mut self, filter: Filter, cx: &mut Context<Self>) {
        self.manage.reset();
        if filter == Filter::All {
            self.manage.content = None;
        }
        self.manage.filter = if self.manage.filter == filter {
            Filter::All
        } else {
            filter
        };
        self.filter_rows(cx);
    }

    pub(super) fn bar(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let m = &self.manage;
        let mut bar = div()
            .id("tools")
            .mx_2()
            .mb(px(1.))
            .flex_none()
            .flex()
            .items_center()
            .gap_1()
            .h(px(30.))
            .text_size(px(13.))
            .overflow_x_scroll();
        if m.mode != Mode::Browse {
            bar = bar.child(Self::action("cancel", "返回", false, cx, |s, w, cx| {
                s.manage.reset();
                s.query.update(cx, |i, cx| i.focus(w, cx));
            }));
        }
        match &m.mode {
            Mode::Browse => {
                bar = bar.child(Self::action(
                    "all",
                    "全部",
                    m.filter == Filter::All && m.content.is_none(),
                    cx,
                    |s, _, cx| s.pick(Filter::All, cx),
                ));
                for (kind, label) in [
                    (ContentType::Plain, "纯文本"),
                    (ContentType::Rich, "富文本"),
                    (ContentType::Url, "网址"),
                    (ContentType::Image, "图片"),
                    (ContentType::File, "文件"),
                ] {
                    bar = bar.child(Self::action(
                        label,
                        label,
                        m.content == Some(kind),
                        cx,
                        move |s, _, cx| {
                            s.manage.content = (s.manage.content != Some(kind)).then_some(kind);
                            s.filter_rows(cx);
                        },
                    ));
                }
                bar = bar
                    .child(
                        div()
                            .flex_none()
                            .w(px(1.))
                            .h(px(14.))
                            .mx(px(2.))
                            .bg(rgb(0xdce4e5)),
                    )
                    .child(Self::action(
                        "favorites",
                        "收藏",
                        m.filter == Filter::Starred,
                        cx,
                        |s, _, cx| s.pick(Filter::Starred, cx),
                    ))
                    .child(Self::action(
                        "none",
                        "未分组",
                        m.filter == Filter::Ungrouped,
                        cx,
                        |s, _, cx| s.pick(Filter::Ungrouped, cx),
                    ))
                    .child(Self::action(
                        "long",
                        "超长文字",
                        m.filter == Filter::Long,
                        cx,
                        |s, _, cx| s.pick(Filter::Long, cx),
                    ));
                if let Filter::Group(g) = &m.filter {
                    let old = g.clone();
                    let del = g.clone();
                    bar = bar
                        .child(Self::action(
                            "rename",
                            "改名",
                            false,
                            cx,
                            move |s, w, cx| s.edit_name(Some(old.clone()), w, cx),
                        ))
                        .child(Self::action(
                            "dissolve",
                            "解散组",
                            false,
                            cx,
                            move |s, _, _| s.manage.mode = Mode::Dissolve(del.clone()),
                        ));
                }
                for (i, g) in m.data.groups.iter().enumerate() {
                    let group = g.clone();
                    bar = bar.child(Self::action(
                        ("group", i),
                        group.clone(),
                        m.filter == Filter::Group(group.clone()),
                        cx,
                        move |s, _, cx| s.pick(Filter::Group(group.clone()), cx),
                    ));
                }
            }
            Mode::Batch => {
                let n = m.selected.len();
                let all = self.visible.iter().all(|i| {
                    self.rows[*i].modified.is_none() || m.selected.contains_key(&self.rows[*i].key)
                });
                bar = bar
                    .child(Self::action(
                        "all-select",
                        if all { "取消全选" } else { "全选结果" },
                        false,
                        cx,
                        move |s, _, _| {
                            s.manage.selected.clear();
                            if !all {
                                for i in &s.visible {
                                    s.manage.toggle(&s.rows[*i]);
                                }
                            }
                        },
                    ))
                    .child(format!("  已选 {n} 条  "));
                if n > 0 {
                    bar = bar
                        .child(Self::action("move", "移至分组", true, cx, |s, _, _| {
                            s.manage.mode = Mode::Move
                        }))
                        .child(
                            Self::action("delete", "批量删除", false, cx, |s, _, _| {
                                s.manage.mode = Mode::Confirm
                            })
                            .text_color(rgb(0xb13a34)),
                        );
                }
            }
            Mode::Confirm => {
                bar = bar
                    .child(if m.selected.len() == 1 {
                        if self.client.is_some() {
                            "从所有设备删除这条历史？当前剪贴板会保留。".into()
                        } else {
                            "删除这条本机历史？系统剪贴板保持不变。".into()
                        }
                    } else if self.client.is_some() {
                        format!(
                            "将从所有设备删除选中的 {} 条，保留收藏、置顶和服务器当前内容。",
                            m.selected.len()
                        )
                    } else {
                        format!(
                            "将从本机删除选中的 {} 条历史，系统剪贴板保持不变。",
                            m.selected.len()
                        )
                    })
                    .child(
                        Self::action("confirm", "确认删除", true, cx, |s, _, cx| {
                            s.apply(
                                Change::Delete(Selection {
                                    revision: s.manage.data.revision,
                                    items: s.manage.selected.clone(),
                                }),
                                cx,
                            );
                        })
                        .bg(rgb(0xb13a34))
                        .hover(|el| el.bg(rgb(0x952c27))),
                    );
            }
            Mode::Move => {
                bar = bar.child(Self::action(
                    "add-move",
                    "＋ 新建组",
                    true,
                    cx,
                    |s, w, cx| s.edit_name(None, w, cx),
                ));
                for (i, group) in std::iter::once(None)
                    .chain(m.data.groups.iter().cloned().map(Some))
                    .enumerate()
                {
                    bar = bar.child(Self::action(
                        ("dest", i),
                        group.clone().unwrap_or("移出分组".into()),
                        false,
                        cx,
                        move |s, _, cx| {
                            let mut data = s.manage.data.clone();
                            for key in s.manage.selected.keys() {
                                if let Some(g) = &group {
                                    data.members.insert(key.clone(), g.clone());
                                } else {
                                    data.members.remove(key);
                                }
                            }
                            s.apply(Change::Save(data), cx);
                        },
                    ));
                }
            }
            Mode::Dissolve(group) => {
                let name = group.clone();
                bar = bar
                    .child("解散后，记录会回到未分组，符合自动清理条件的文字可能被清理。")
                    .child(Self::action(
                        "yes",
                        "确认解散",
                        true,
                        cx,
                        move |s, _, cx| {
                            let mut data = s.manage.data.clone();
                            data.dissolve(&name);
                            s.apply(Change::Save(data), cx);
                        },
                    ));
            }
            Mode::Name(_) => {
                bar = bar
                    .child(div().w(px(330.)).child(Input::new(&self.name)))
                    .child(Self::action("save-name", "保存", true, cx, |s, w, cx| {
                        s.save_name(cx);
                        s.query.update(cx, |i, cx| i.focus(w, cx));
                    }));
            }
            Mode::Settings => unreachable!(),
        }
        bar
    }
    pub(super) fn tools(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .items_center()
            .gap_1()
            .child(Self::action(
                "create",
                "＋ 新建组",
                false,
                cx,
                |s, w, cx| s.edit_name(None, w, cx),
            ))
            .child(Self::action("batch", "多选", false, cx, |s, _, _| {
                s.manage.mode = Mode::Batch
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::{ContentType, Filter, Kind, Manage, RichText};
    use crate::{
        history::History,
        sync::{api::Profile, content::Upload},
    };

    #[test]
    fn browser_menu_and_url_filter_accept_the_same_complete_links() {
        let mut db = History::memory().unwrap();
        for (text, expected) in [
            (
                " WWW.example.com/a?x=1#part ",
                Some("https://www.example.com/a?x=1#part"),
            ),
            ("HTTP://example.com/", Some("http://example.com/")),
            (
                "https://example.com/中",
                Some("https://example.com/%E4%B8%AD"),
            ),
            ("请看 https://example.com", None),
            ("https://example.com/a b", None),
            ("file:///tmp/example", None),
            ("javascript:alert(1)", None),
            ("https://", None),
            ("www.", None),
        ] {
            db.record(text).unwrap();
            let row = &db.snapshot().unwrap().rows[0];
            assert_eq!(super::web_url(row).as_ref().map(|u| u.as_str()), expected);
            assert_eq!(ContentType::of(row) == ContentType::Url, expected.is_some());
        }
        let link = "https://example.com/";
        let rich = RichText::new("<b>link</b>", &[]).unwrap();
        db.record_formatted(link, true, Some(rich.bytes())).unwrap();
        let mut row = db.snapshot().unwrap().rows.remove(0);
        assert!(super::web_url(&row).is_none());
        row.rich = false;
        let mut profile = Profile::text(link);
        profile.has_data = true;
        row.remote = Some(profile);
        assert!(super::web_url(&row).is_none());
    }

    #[test]
    fn content_filters_combine_with_group_and_search() {
        let mut db = History::memory().unwrap();
        for text in [
            "请看 https://example.com",
            "<b>纯文本</b>",
            "https://example.com 中文",
            "https://",
            "www.",
            "HTTPS://example.com/中文",
            " www.example.com ",
        ] {
            db.record(text).unwrap();
        }
        let rich = RichText::new("<b>采购</b>", &[]).unwrap();
        db.record_formatted("采购", true, Some(rich.bytes()))
            .unwrap();
        let rows = db.snapshot().unwrap().rows;
        let mut m = Manage {
            content: Some(ContentType::Url),
            ..Default::default()
        };
        assert_eq!(rows.iter().filter(|e| m.accepts(e)).count(), 2);
        m.content = Some(ContentType::Plain);
        assert_eq!(rows.iter().filter(|e| m.accepts(e)).count(), 5);
        m.content = Some(ContentType::Rich);
        assert_eq!(rows.iter().filter(|e| m.accepts(e)).count(), 1);
        let row = &rows[0];
        assert_eq!(db.local_format(row.id).unwrap().unwrap(), rich.bytes());
        m.filter = Filter::Group("业务".into());
        assert!(!m.accepts(row));
        m.data.members.insert(row.key.clone(), "业务".into());
        assert!(m.accepts(row) && row.matches("cg"));
        db.record_local("采购", true).unwrap();
        assert!(!db.snapshot().unwrap().rows[0].rich);
        db.bind("test").unwrap();
        assert!(
            db.snapshot()
                .unwrap()
                .rows
                .iter()
                .all(|e| e.text() != "采购")
        );
        for kind in [Kind::File, Kind::Image, Kind::Group] {
            let mut profile = Profile::text("相片.png");
            profile.kind = kind;
            db.enqueue(
                &Upload {
                    profile,
                    rich: None,
                    bytes: None,
                },
                chrono::Utc::now(),
            )
            .unwrap();
        }
        let rows = db.snapshot().unwrap().rows;
        assert_eq!(
            rows.iter()
                .filter(|e| ContentType::of(e) == ContentType::File)
                .count(),
            2
        );
        assert_eq!(
            rows.iter()
                .filter(|e| ContentType::of(e) == ContentType::Image)
                .count(),
            1
        );
    }
}
