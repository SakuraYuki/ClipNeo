mod attachments;
mod files;
mod manage;
mod preview;
mod search;
mod settings;
mod text;
#[cfg(target_os = "macos")]
mod wheel;
use crate::organizer::Mark;
use crate::sync::{
    Client,
    api::Kind,
    content::{Content, RichText, Upload},
};
use gpui_component::{
    scroll::{Scrollbar, ScrollbarMode},
    tooltip::Tooltip,
};
use manage::{Filter, Manage, Mode};
use std::time::Duration;

use gpui::{prelude::*, *};
use gpui_component::input::{Escape, Input, InputEvent, InputState, MoveDown, MoveUp};

use crate::{
    Store,
    history::{Entry, MAX_LINES, Snapshot},
    platform::{self, Target},
    shortcut::{self, Shortcut},
};

const MIN_WIDTH: f32 = 520.;
const MIN_HEIGHT: f32 = 320.;

// A temporary plain paste must not be recorded as a new, unformatted copy.
pub struct PlainPasteRevision(pub u64);
impl Global for PlainPasteRevision {}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Choice {
    Paste,
    Copy,
    PastePlain,
}

impl Choice {
    fn enter(shift: bool, rich: bool) -> Self {
        match (shift, rich) {
            (false, _) => Self::Paste,
            (true, true) => Self::PastePlain,
            (true, false) => Self::Copy,
        }
    }
}

pub fn application() -> Application {
    #[cfg(target_os = "macos")]
    platform::init_appkit();
    gpui_platform::application()
}

pub fn init(cx: &mut App) {
    gpui_component::init(cx);
    // Keep the caret visible without waking Metal every half second.
    #[cfg(target_os = "macos")]
    gpui_component::Theme::update(cx, |theme| {
        theme.cursor_blink = gpui_component::input::CursorBlink::steady();
    });
    #[cfg(target_os = "macos")]
    cx.on_window_closed(|cx, _| {
        cx.spawn(async |cx| {
            // GPUI closes the native panel asynchronously, with a fade-out.
            cx.background_executor()
                .timer(Duration::from_millis(350))
                .await;
            cx.update(|cx| {
                if cx.windows().is_empty() {
                    platform::finish_panel_close();
                }
            });
        })
        .detach();
    })
    .detach();
    // Let the panel see raw key-down events (including repeats) when search is empty.
    cx.bind_keys([
        KeyBinding::new("delete", NoAction {}, Some("HistoryBrowse > Input")),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-backspace", NoAction {}, Some("HistoryBrowse > Input")),
    ]);
}

pub fn window_options(cx: &App, saved: Option<(u32, u32)>) -> WindowOptions {
    let (width, height) = saved.unwrap_or((760, 536));
    let mut dimensions = size(
        px((width as f32).max(MIN_WIDTH)),
        px((height as f32).max(MIN_HEIGHT)),
    );
    if let Some(display) = cx.primary_display() {
        let available = display.visible_bounds().size;
        dimensions.width = dimensions.width.min(available.width);
        dimensions.height = dimensions.height.min(available.height);
    }
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None, dimensions, cx,
        ))),
        // macOS only adds the native resizable style if a titlebar is supplied.
        titlebar: Some(TitlebarOptions {
            appears_transparent: true,
            ..Default::default()
        }),
        is_resizable: true,
        window_min_size: Some(size(px(MIN_WIDTH), px(MIN_HEIGHT))),
        is_minimizable: false,
        kind: WindowKind::PopUp,
        // A pinned panel still needs responsive scrolling when another app has focus.
        #[cfg(target_os = "macos")]
        inactive_frame_interval: None,
        ..Default::default()
    }
}

fn icon_button(
    id: (&'static str, usize),
    label: &'static str,
    path: &'static [u8],
    color: u32,
    dark: bool,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .w(px(26.))
        .h(px(22.))
        .rounded_md()
        .cursor_pointer()
        .aria_label(label)
        .tooltip(move |w, cx| Tooltip::new(label).build(w, cx))
        .hover(move |style| style.bg(rgb(if dark { 0x3a505d } else { 0xd4e7e6 })))
        .child(svg().data(path).size(px(16.)).text_color(rgb(color)))
}

struct ResizeGrip;
fn resize_grip() -> impl IntoElement {
    div()
        .id("resize-panel")
        .absolute()
        .bottom_0()
        .right_0()
        .size(px(18.))
        .cursor(CursorStyle::ResizeUpLeftDownRight)
        .on_drag(ResizeGrip, |_, _, _, cx| cx.new(|_| Empty))
        .on_drag_move::<ResizeGrip>(|e, w, cx| {
            let p = e.event.position;
            let mut next = size(
                (p.x + px(9.)).max(px(MIN_WIDTH)),
                (p.y + px(9.)).max(px(MIN_HEIGHT)),
            );
            if let Some(display) = w.display(cx) {
                let available = display.visible_bounds().size;
                next.width = next.width.min(available.width);
                next.height = next.height.min(available.height);
            }
            w.resize(next);
        })
}

pub struct Panel {
    keep_open: bool,
    resized: Option<(u32, u32)>,
    images: preview::Images,
    attachment_task: Option<Task<()>>,
    editor: Option<text::Editor>,
    page_focus: FocusHandle,
    manage: Manage,
    name: Entity<InputState>,
    client: Option<Client>,
    history: Store,
    rows: Vec<Entry>,
    lines: usize,
    thumbnails: bool,
    compact: bool,
    warning: Option<&'static str>,
    visible: Vec<usize>,
    selected: usize,
    scroll: ListState,
    #[cfg(target_os = "macos")]
    wheel: wheel::Wheel,
    query: Entity<InputState>,
    search_mode: search::SearchMode,
    search_error: Option<&'static str>,
    target: Option<Target>,
    prefs: settings::Preferences,
    demo: bool,
    message: Option<&'static str>,
}

impl Panel {
    pub fn new(
        history: Store,
        snapshot: Snapshot,
        target: Option<Target>,
        demo: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        #[cfg(target_os = "macos")]
        {
            window.set_native_titlebar_visibility(false);
            // GPUI popups default to the menu level, above macOS input candidates.
            if let Some(panel) = platform::native_panel(window) {
                panel.setLevel(objc2_app_kit::NSFloatingWindowLevel);
            }
        }
        cx.observe_global::<crate::updates::Updater>(|_, cx| cx.notify())
            .detach();
        let Snapshot {
            organizer,
            client,
            rows,
            lines,
            thumbnails,
            compact,
            warning,
        } = snapshot;
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("分组名称"));
        cx.subscribe_in(&name, window, |this, state, event: &InputEvent, w, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) && !state.read(cx).is_composing() {
                this.save_name(cx);
                this.query.update(cx, |i, cx| i.focus(w, cx));
            }
        })
        .detach();
        let search_mode = search::SearchMode::Plain;
        let query = cx.new(|cx| InputState::new(window, cx).placeholder(search_mode.placeholder()));
        cx.subscribe_in(
            &query,
            window,
            |this, state, event: &InputEvent, window, cx| match event {
                InputEvent::Change if this.viewing_image() => {}
                // Some macOS input methods deliver Space as inserted text before key dispatch.
                InputEvent::Change
                    if this.image_selected()
                        && !state.read(cx).is_composing()
                        && state.read(cx).value().as_ref() == " " =>
                {
                    state.update(cx, |input, cx| input.set_value("", window, cx));
                    this.open_image(this.selected, window, cx);
                }
                InputEvent::Change => {
                    this.manage.reset();
                    this.message = None;
                    this.filter_rows(cx);
                }
                InputEvent::PressEnter { shift, .. } if !state.read(cx).is_composing() => {
                    this.choose(Choice::enter(*shift, this.rich_selected()), window, cx)
                }
                _ => {}
            },
        )
        .detach();
        cx.observe_window_activation(window, |this, window, cx| {
            if this.prefs.choosing || this.editor.is_some() {
                return;
            }
            if this.keep_open {
                #[cfg(target_os = "macos")]
                {
                    this.target = Target::capture();
                }
                #[cfg(target_os = "windows")]
                if !window.is_window_active() {
                    this.target = Target::capture();
                }
                cx.notify();
            } else if !window.is_window_active() {
                window.remove_window();
            }
        })
        .detach();
        query.update(cx, |input, cx| input.focus(window, cx));
        if let Some((sync, mut seen)) = client.clone() {
            let mut transfer = sync.transfer_status();
            let database = history.clone();
            cx.spawn(async move |weak, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(650))
                        .await;
                    if weak.upgrade().is_none() {
                        break;
                    }
                    let status = sync.transfer_status();
                    if status != transfer {
                        transfer = status;
                        if weak.update(cx, |_, cx| cx.notify()).is_err() {
                            break;
                        }
                    }
                    let current = sync.changed();
                    if seen == current {
                        continue;
                    }
                    let reader = database.clone();
                    let Ok(view) = cx
                        .background_executor()
                        .spawn(async move { reader.lock().unwrap().snapshot() })
                        .await
                    else {
                        continue;
                    };
                    seen = current;
                    if weak
                        .update(cx, |this, cx| {
                            this.refresh(view, cx);
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
        }
        let mut previous = window.viewport_size();
        cx.observe_window_bounds(window, move |s, w, cx| {
            let size = w.viewport_size();
            if previous != size && !w.is_maximized() && !w.is_fullscreen() {
                previous = size;
                s.resized = Some((
                    f32::from(size.width).round() as u32,
                    f32::from(size.height).round() as u32,
                ));
                s.scroll.remeasure();
                cx.notify();
            }
        })
        .detach();
        cx.on_release(|s, cx| {
            if let Some((width, height)) = s.resized
                && let Err(e) = s.history.lock().unwrap().set_panel_size(width, height)
            {
                eprintln!("无法保存面板尺寸: {e}");
            }
            s.release_images(cx);
            if let Ok(history) = s.history.try_lock()
                && let Err(e) = history.release_cache()
            {
                eprintln!("无法释放历史缓存: {e}");
            }
            if cx.try_global::<Shortcut>().is_some() {
                cx.global_mut::<Shortcut>().recording = false;
            }
        })
        .detach();
        Self {
            keep_open: false,
            resized: None,
            page_focus: cx.focus_handle(),
            images: Default::default(),
            attachment_task: None,
            editor: None,
            name,
            manage: Manage {
                data: organizer,
                ..Default::default()
            },
            client: client.map(|(client, _)| client),
            history,
            visible: (0..rows.len()).collect(),
            #[cfg(target_os = "macos")]
            wheel: wheel::Wheel::default(),
            scroll: ListState::new(rows.len(), ListAlignment::Top, px(240.)),
            rows,
            lines,
            thumbnails,
            compact,
            warning,
            selected: 0,
            query,
            search_mode,
            search_error: None,
            target,
            prefs: Default::default(),
            demo,
            message: None,
        }
    }

    /// Read the search box and result count for the panel regression test.
    #[doc(hidden)]
    pub fn search_state(&self, cx: &App) -> (SharedString, usize) {
        (self.query.read(cx).value(), self.visible.len())
    }

    fn image_selected(&self) -> bool {
        self.manage.mode == Mode::Browse
            && self.visible.get(self.selected).is_some_and(|&i| {
                self.rows[i]
                    .remote
                    .as_ref()
                    .is_some_and(|p| p.kind == Kind::Image)
            })
    }

    fn toggle_pin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // GPUI popups already float above ordinary windows on both platforms.
        #[cfg(target_os = "macos")]
        {
            if let Some(panel) = platform::native_panel(window) {
                panel.setHidesOnDeactivate(self.keep_open);
            }
            self.target = Target::capture();
        }
        self.keep_open = !self.keep_open;
        if !self.keep_open {
            let view = self.history.lock().unwrap().snapshot();
            if let Ok(view) = view {
                self.refresh(view, cx);
            }
        }
        self.manage.feedback = None;
        self.message = None;
        self.query.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    fn can_paste(&self) -> bool {
        self.target.as_ref().is_some_and(Target::allowed)
    }

    fn rich_selected(&self) -> bool {
        self.visible
            .get(self.selected)
            .is_some_and(|&i| self.rows[i].rich)
    }

    fn choose(&mut self, choice: Choice, window: &mut Window, cx: &mut Context<Self>) {
        let Some(&i) = self.visible.get(self.selected) else {
            return;
        };
        if self.viewing_image() || self.editor.is_some() || self.manage.saving {
            return;
        }
        if self.manage.mode != Mode::Browse {
            self.manage.toggle(&self.rows[i]);
            cx.notify();
            return;
        }
        self.attachment_task = None;
        self.manage.feedback = None;
        self.message = None;
        #[cfg(target_os = "macos")]
        if self.keep_open {
            self.target = Target::capture();
        }
        let target = self.target.clone().filter(|_| !self.demo);
        let formatted = self.rows[i].rich && choice != Choice::PastePlain;
        if let (Some(p), Some(client)) = (&self.rows[i].remote, &self.client) {
            if p.has_data || formatted {
                let id = p.id();
                let before = platform::revision();
                let download = client.resolve_with_format(p.clone(), choice != Choice::PastePlain);
                self.message = Some("正在读取完整内容…");
                cx.notify();
                self.attachment_task = Some(cx.spawn_in(window, async move |weak, cx| {
                    let result = download.await;
                    _ = weak.update_in(cx, |this, w, cx| {
                        this.message = None;
                        cx.notify();
                        let Some(&index) = this.visible.get(this.selected) else {
                            return;
                        };
                        if this.viewing_image() || this.manage.mode != Mode::Browse {
                            return;
                        }
                        if this.rows[index].remote.as_ref().map(|p| p.id()) != Some(id)
                            || platform::revision() != before
                        {
                            this.message = Some("选择或剪贴板已变化，已取消粘贴");
                            return;
                        }
                        match result {
                            Ok(Ok(content)) => this.finish(index, content, choice, target, w, cx),
                            _ => this.message = Some("无法读取完整内容，请检查网络或文件大小"),
                        }
                    });
                }));
                return;
            }
            if p.validate().is_err() {
                self.message = Some("内容校验失败");
                cx.notify();
                return;
            }
        }
        let text = self.rows[i].text().to_owned();
        let content = if formatted {
            let data = self.history.lock().unwrap().local_format(self.rows[i].id);
            let Ok(Some(value)) = data.map(|v| v.and_then(|b| RichText::decode(b).ok())) else {
                self.message = Some("无法读取富文本格式");
                cx.notify();
                return;
            };
            Content::Rich(text, value)
        } else {
            Content::Text(text)
        };
        self.finish(i, content, choice, target, window, cx);
    }

    fn finish(
        &mut self,
        i: usize,
        content: Content,
        choice: Choice,
        target: Option<Target>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let paste = choice != Choice::Copy;
        let rich = match &content {
            Content::Rich(_, value) if self.client.is_some() => Some(value.bytes().to_vec()),
            _ => None,
        };
        if !self.demo && !content.write() {
            self.message = Some("剪贴板正忙，写入失败，请重试");
            cx.notify();
            return;
        }
        let written = (!self.demo).then(platform::revision);
        let result = if choice == Choice::PastePlain {
            if let Some(revision) = written {
                if let Some(client) = &self.client {
                    client.written(revision);
                } else {
                    cx.set_global(PlainPasteRevision(revision));
                }
            }
            Ok(())
        } else if let (Some(profile), Some(client), Some(revision)) =
            (&self.rows[i].remote, &self.client, written)
        {
            let time = client.observe(revision);
            client.submit(
                Upload {
                    profile: profile.clone(),
                    bytes: None,
                    rich,
                },
                time,
            )
        } else {
            self.history
                .lock()
                .unwrap()
                .reuse(&self.rows[i])
                .map_err(Into::into)
        };
        if result.is_err() {
            self.message = Some("已复制，但更新顺序失败，请重试");
            cx.notify();
            return;
        }
        let retained = self.keep_open.then(|| window.window_handle());
        if self.keep_open {
            #[cfg(target_os = "macos")]
            if paste
                && let Some(panel) = platform::native_panel(window)
                && panel.isKeyWindow()
            {
                // Give keyboard focus back without activating ClipNeo again.
                panel.orderOut(None);
                panel.orderFrontRegardless();
            }
            if !self.demo && (!paste || !self.can_paste()) {
                self.message = Some("已复制");
            }
            cx.notify();
        } else {
            window.remove_window();
        }
        // Windows requires the foreground process to hand back the original HWND.
        // On macOS the editor stays active underneath the nonactivating panel.
        #[cfg(target_os = "windows")]
        if let Some(target) = &target {
            target.restore();
        }
        if paste && let (Some(target), Some(written)) = (target.filter(Target::allowed), written) {
            cx.spawn(async move |_, cx| {
                // Wait for key release. Only this same pinned panel may remain open.
                for _ in 0..30 {
                    cx.background_executor()
                        .timer(Duration::from_millis(20))
                        .await;
                    if platform::revision() != written
                        || cx.update(|cx| cx.windows().first().copied() != retained)
                    {
                        return;
                    }
                    if target.ready() {
                        if !target.paste() {
                            eprintln!("发送粘贴快捷键失败，请手动粘贴");
                        }
                        return;
                    }
                }
                eprintln!("原输入焦点未恢复或快捷键未松开，已取消自动粘贴");
            })
            .detach();
        }
    }

    fn move_selection(&mut self, step: isize, cx: &mut Context<Self>) {
        if matches!(self.manage.mode, Mode::Name(_))
            || self.query.read(cx).is_composing()
            || self.visible.is_empty()
        {
            return;
        }
        self.selected = self
            .selected
            .saturating_add_signed(step)
            .min(self.visible.len() - 1);
        self.scroll.scroll_to_reveal_item(self.selected);
        cx.stop_propagation();
        cx.notify();
    }

    fn resize_button(&self, step: isize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let next = self.lines.saturating_add_signed(step);
        let enabled = (1..=MAX_LINES).contains(&next);
        div()
            .id(if step < 0 { "less" } else { "more" })
            .flex()
            .items_center()
            .justify_center()
            .w(px(24.))
            .h(px(24.))
            .rounded_md()
            .bg(rgb(0xf1f4f6))
            .text_size(px(16.))
            .child(if step < 0 { "−" } else { "+" })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .when(!enabled, |el| el.text_color(rgb(0xb9c2cc)))
            .when(enabled, |el| {
                el.cursor_pointer()
                    .hover(|s| s.bg(rgb(0xe0f3ee)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        match this.history.lock().unwrap().set_lines(next) {
                            Ok(()) => {
                                this.lines = next;
                                this.message = None;
                                this.scroll.remeasure();
                                if !this.visible.is_empty() {
                                    this.scroll.scroll_to_reveal_item(this.selected);
                                }
                            }
                            Err(e) => {
                                eprintln!("保存行高失败: {e}");
                                this.message = Some("行高保存失败，请重试");
                            }
                        }
                        cx.notify();
                    }))
            })
    }

    fn row_actions(&self, i: usize, dark: bool, cx: &mut Context<Self>) -> Div {
        let entry = &self.rows[self.visible[i]];
        let show = dark || self.selected == i;
        let buttons = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_end()
            .w(px(78.))
            .text_size(px(12.));
        let neutral = if dark { 0xe1eef2 } else { 0x526672 };
        if entry.modified.is_none() {
            return buttons
                .when(!show, |el| {
                    el.invisible().group_hover("record", |el| el.visible())
                })
                .child("正在上传…");
        }
        let mut buttons = buttons.child(
            icon_button(
                ("delete-row", i),
                "删除",
                include_bytes!("panel/icons/trash.svg"),
                if dark { 0xffaaa4 } else { 0xb54943 },
                dark,
            )
            .when(!show, |el| {
                el.invisible().group_hover("record", |el| el.visible())
            })
            .on_click(cx.listener(move |s, _, w, cx| {
                cx.stop_propagation();
                s.delete_row(i, w, cx);
            })),
        );
        let mut marks = [
            (
                Mark::Pin(!entry.pinned),
                if entry.pinned {
                    "取消置顶"
                } else {
                    "置顶"
                },
                if entry.pinned {
                    include_bytes!("panel/icons/pin-filled.svg").as_slice()
                } else {
                    include_bytes!("panel/icons/pin.svg").as_slice()
                },
                if dark { 0x79e3cf } else { 0x087a69 },
                entry.pinned,
            ),
            (
                Mark::Star(!entry.starred),
                if entry.starred {
                    "取消收藏"
                } else {
                    "收藏"
                },
                if entry.starred {
                    include_bytes!("panel/icons/star-filled.svg").as_slice()
                } else {
                    include_bytes!("panel/icons/star.svg").as_slice()
                },
                if dark { 0xffcf58 } else { 0xd38505 },
                entry.starred,
            ),
        ];
        // Keep visible indicators against the size column, with delete always on the left.
        if entry.pinned && !entry.starred {
            marks.swap(0, 1);
        }
        for (mark, name, path, color, enabled) in marks {
            buttons = buttons.child(
                icon_button(
                    (name, i),
                    name,
                    path,
                    if enabled { color } else { neutral },
                    dark,
                )
                .when(!show && !enabled, |el| {
                    el.invisible().group_hover("record", |el| el.visible())
                })
                .on_click(cx.listener(move |s, _, w, cx| {
                    cx.stop_propagation();
                    if dark
                        && s.manage.filter == Filter::Starred
                        && matches!(mark, Mark::Star(false))
                        && !s.manage.saving
                    {
                        s.back(w, cx);
                    }
                    s.mark_row(i, mark, cx);
                })),
            );
        }
        buttons
    }

    fn row(&mut self, i: usize, cx: &mut Context<Self>) -> AnyElement {
        let thumb = self.thumbnail(i, cx);
        let entry = &self.rows[self.visible[i]];
        let batch = matches!(self.manage.mode, Mode::Batch | Mode::Move | Mode::Confirm);
        let checked = self.manage.selected.contains_key(&entry.key);
        let active = if batch { checked } else { self.selected == i };
        let group = self.manage.data.members.get(&entry.key);
        let kind = entry.remote.as_ref().map_or(Kind::Text, |p| p.kind);
        let detail = match &entry.remote {
            Some(p) if kind != Kind::Text => {
                format!("{} KB", p.size.unwrap_or_default().div_ceil(1024))
            }
            Some(p) if p.has_data => format!("约 {} 字", p.size.unwrap_or_default()),
            _ => format!("{} 字", entry.count),
        };
        let actions = self.manage.mode == Mode::Browse;
        let line = if self.compact { 18. } else { 20. };
        let height = line * self.lines as f32;
        let show = kind == Kind::Image && self.thumbnails;
        let resolution = thumb.as_ref().and_then(|v| v.resolution.clone());
        let preview = if show {
            let mut box_el = div()
                .id(("thumbnail", i))
                .h(px(if self.compact {
                    height.min(44.)
                } else {
                    height.min(64.)
                }))
                .w(px(if self.compact { 110. } else { 140. }))
                .flex_none()
                .bg(rgb(0xf2f5f5))
                .rounded_sm()
                .overflow_hidden()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(12.))
                .text_color(rgb(0x54706e));
            box_el = if let Some(image) = thumb {
                box_el.child(img(image.image).size_full().object_fit(ObjectFit::Contain))
            } else {
                box_el.child("图片")
            };
            if self.manage.mode == Mode::Browse {
                box_el = box_el.on_click(cx.listener(move |s, _, w, cx| {
                    cx.stop_propagation();
                    s.open_image(i, w, cx);
                }));
            }
            Some(box_el)
        } else {
            None
        };
        let row = div().w_full().px(px(5.)).child(
            div()
                .id(i)
                .group("record")
                .w_full()
                .py(px(if self.compact { 4. } else { 8. }))
                .min_h(self.row_height())
                .flex()
                .items_center()
                .gap_1()
                .px_2()
                .rounded_md()
                .bg(rgb(if active { 0xe0f3ee } else { 0xffffff }))
                .when(!active, |el| el.hover(|s| s.bg(rgb(0xf4f6f8))))
                .cursor_pointer()
                .on_click(cx.listener(move |this, ev: &ClickEvent, win, cx| {
                    this.selected = i;
                    cx.notify();
                    if this.manage.mode == Mode::Batch {
                        if ev.click_count() == 1 {
                            this.manage.toggle(&this.rows[this.visible[i]]);
                        }
                    } else if (this.keep_open && ev.click_count() == 1)
                        || (!this.keep_open && ev.click_count() == 2)
                    {
                        this.choose(Choice::Paste, win, cx);
                    }
                }))
                .when(batch, |el| {
                    el.child(
                        div()
                            .w(px(20.))
                            .flex_none()
                            .h(px(20.))
                            .rounded_md()
                            .flex()
                            .items_center()
                            .justify_center()
                            .bg(rgb(if active { 0x117968 } else { 0xf0f3f6 }))
                            .text_color(rgb(if active { 0xffffff } else { 0x647485 }))
                            .text_size(px(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(if entry.modified.is_none() {
                                "…"
                            } else if checked {
                                "✓"
                            } else {
                                "□"
                            }),
                    )
                })
                .when(matches!(kind, Kind::File | Kind::Group), |el| {
                    el.child(
                        img(files::file_icon(entry.text(), kind == Kind::Group))
                            .size(px(22.))
                            .flex_none()
                            .object_fit(ObjectFit::Contain),
                    )
                })
                .children(preview)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .whitespace_normal()
                        .line_height(px(line))
                        .text_ellipsis()
                        .line_clamp(self.lines)
                        .max_h(px(height))
                        .text_size(px(14.))
                        .when(show, |el| el.text_size(px(13.)).text_color(rgb(0x526672)))
                        .child(if show {
                            let time = chrono::DateTime::from_timestamp_micros(entry.used)
                                .map(|v| {
                                    v.with_timezone(&chrono::Local)
                                        .format("%m-%d %H:%M")
                                        .to_string()
                                })
                                .unwrap_or_default();
                            resolution
                                .map_or_else(|| time.clone(), |size| format!("{size}   ·   {time}"))
                        } else {
                            entry.preview()
                        }),
                )
                .when_some(group, |el, g| {
                    el.child(
                        div()
                            .max_w(px(115.))
                            .truncate()
                            .text_size(px(12.))
                            .text_color(rgb(0x117968))
                            .child(g.clone()),
                    )
                })
                .when(actions, |el| el.child(self.row_actions(i, false, cx)))
                .when(!actions && entry.pinned, |el| {
                    el.child(
                        svg()
                            .data(include_bytes!("panel/icons/pin-filled.svg"))
                            .size(px(15.))
                            .text_color(rgb(0x087a69)),
                    )
                })
                .when(!actions && entry.starred, |el| {
                    el.child(
                        svg()
                            .data(include_bytes!("panel/icons/star-filled.svg"))
                            .size(px(15.))
                            .text_color(rgb(0xd38505)),
                    )
                })
                .child(
                    div()
                        .flex_none()
                        .min_w(px(62.))
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap_1()
                        .text_size(px(12.))
                        .text_color(rgb(0x697781))
                        .when(entry.rich, |el| {
                            el.child(
                                div()
                                    .id(("rich-text", i))
                                    .flex_none()
                                    .w(px(20.))
                                    .h(px(18.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_sm()
                                    .bg(rgb(0xe4efff))
                                    .text_color(rgb(0x245a9e))
                                    .font_weight(FontWeight::MEDIUM)
                                    .aria_label("富文本")
                                    .tooltip(|w, cx| {
                                        Tooltip::new("富文本 · Shift + Enter 粘贴为纯文本")
                                            .build(w, cx)
                                    })
                                    .child("富"),
                            )
                        })
                        .child(detail),
                ),
        );
        if !actions {
            return row.into_any_element();
        }
        if kind != Kind::Text {
            return Self::attachment_menu(row, entry, cx);
        }
        self.text_menu(row, entry, cx)
    }
}

impl Render for Panel {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = if let Some(editor) = &self.editor {
            self.text_page(editor, cx)
        } else if self.manage.mode == Mode::Settings {
            self.settings(cx)
        } else if let Some(page) = self.image_page(cx) {
            page
        } else {
            // GPUI invalidates off-screen heights on first layout and on width changes.
            // Seed them after layout so the wheel and scrollbar can reach unseen rows.
            if !self.visible.is_empty()
                && self.scroll.viewport_bounds().size.width != w.viewport_size().width
            {
                let list = self.scroll.clone();
                let height = self.row_height();
                w.on_next_frame(move |w, _| {
                    list.with_uniform_item_height(height);
                    w.refresh();
                });
            }
            self.browser(cx)
        };
        page.relative().child(resize_grip())
    }
}

impl Panel {
    fn row_height(&self) -> Pixels {
        px(if self.compact { 30. } else { 42. })
    }

    fn browser(&self, cx: &mut Context<Self>) -> Div {
        let paste = self.can_paste();
        let binding = cx.try_global::<Shortcut>();
        let registered = binding.is_some_and(|b| b.active);
        let key_label = binding
            .filter(|b| b.active)
            .map(|b| shortcut::label(b.key))
            .unwrap_or_else(|| "未注册快捷键".into());
        let space = self.image_selected() && self.query.read(cx).value().is_empty();
        let needs_permission = self.target.is_some() && !paste;
        let hint = self
            .message
            .or(self.warning)
            .unwrap_or(if self.rich_selected() && paste {
                "回车 保留格式    ⇧ Enter 粘贴纯文本    右键 更多操作"
            } else if self.rich_selected() && !self.demo {
                "回车 复制富文本    ⇧ Enter 复制纯文本"
            } else if needs_permission {
                "回车仅复制，开启辅助功能后可自动粘贴"
            } else if self.keep_open && self.demo {
                "面板已置顶 · 仅使用示例数据"
            } else if self.keep_open && paste {
                "单击连续粘贴    ⇧ Enter 仅复制    Esc 关闭"
            } else if self.keep_open {
                "面板已置顶 · 单击复制，切到输入框后可连续粘贴"
            } else if space {
                "空格  预览图片      ↑ ↓  选择      Esc  收起"
            } else if !registered {
                "快捷键注册失败，请用托盘菜单打开"
            } else if self.demo {
                "演示模式 · 仅使用示例数据"
            } else if paste {
                "↑ ↓ 选择       ⇧ Enter 仅复制       Esc 收起"
            } else {
                "从目标应用按快捷键打开即可粘贴"
            });
        let panel = div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0xffffff))
            .text_color(rgb(0x1e303b));
        #[cfg(target_os = "windows")]
        let panel = panel.when(self.keep_open, |el| {
            el.on_mouse_move(cx.listener(|s, _, w, _| {
                // On Windows clicking the popup activates it. Remember the destination before the click.
                if !w.is_window_active() {
                    s.target = Target::capture();
                }
            }))
        });
        panel
            .when(
                self.manage.mode == Mode::Browse && self.query.read(cx).value().is_empty(),
                |el| el.key_context("HistoryBrowse"),
            )
            .capture_key_down(cx.listener(move |s, e: &KeyDownEvent, w, cx| {
                if s.manage.mode == Mode::Browse
                    && !s.query.read(cx).is_composing()
                    && s.query.read(cx).value().is_empty()
                    && ((e.keystroke.key == "delete" && !e.keystroke.modifiers.modified())
                        || (cfg!(target_os = "macos")
                            && e.keystroke.key == "backspace"
                            && e.keystroke.modifiers == Modifiers::command()))
                {
                    w.prevent_default();
                    cx.stop_propagation();
                    if !e.is_held {
                        s.delete_row(s.selected, w, cx);
                    }
                    return;
                }
                if space
                    && e.keystroke.key == "space"
                    && !e.keystroke.modifiers.modified()
                    && !s.query.read(cx).is_composing()
                {
                    cx.stop_propagation();
                    w.prevent_default();
                    if !e.is_held {
                        s.open_image(s.selected, w, cx);
                    }
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| this.move_selection(-1, cx)))
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| this.move_selection(1, cx)))
            .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                if !this.query.read(cx).is_composing() && !this.name.read(cx).is_composing() {
                    if this.manage.mode != Mode::Browse {
                        this.manage.reset();
                        this.query.update(cx, |i, cx| i.focus(window, cx));
                        cx.notify();
                    } else {
                        window.remove_window();
                    }
                    cx.stop_propagation();
                }
            }))
            .child(
                div()
                    .flex()
                    .h(px(37.))
                    .flex_none()
                    .px_2()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .flex_none()
                            .items_center()
                            .on_mouse_down(MouseButton::Left, |_, w, _| w.start_window_move())
                            .child(
                                div()
                                    .font_weight(FontWeight::BOLD)
                                    .text_size(px(16.))
                                    .text_color(rgb(0x117968))
                                    .child("ClipNeo"),
                            )
                            .child(div().text_size(px(13.)).text_color(rgb(0x61717c)).child(
                                format!(
                                    "{}  ·  {}",
                                    self.client.as_ref().map_or("剪贴板历史", Client::status),
                                    self.visible.len()
                                ),
                            )),
                    )
                    .child(self.search_box(cx))
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap_1()
                            .text_size(px(12.))
                            .text_color(rgb(0x61717c))
                            .when(self.manage.mode == Mode::Browse, |el| {
                                el.child(Self::settings_button(cx))
                            })
                            .child(
                                icon_button(
                                    ("keep-open", 0),
                                    if self.keep_open {
                                        "取消面板置顶"
                                    } else {
                                        "置顶面板，单击连续粘贴"
                                    },
                                    if self.keep_open {
                                        include_bytes!("panel/icons/pin-filled.svg")
                                    } else {
                                        include_bytes!("panel/icons/pin.svg")
                                    },
                                    if self.keep_open { 0x087a69 } else { 0x526672 },
                                    false,
                                )
                                .when(self.keep_open, |el| el.bg(rgb(0xd4e7e6)))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(|s, _, w, cx| s.toggle_pin(w, cx))),
                            )
                            .child(
                                div()
                                    .id("close")
                                    .cursor_pointer()
                                    .px_2()
                                    .text_size(px(20.))
                                    .child("×")
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation()
                                    })
                                    .on_click(|_, w, _| w.remove_window()),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_none()
                    .pr_2()
                    .child(self.bar(cx).flex_1().min_w_0())
                    .when(self.manage.mode == Mode::Browse, |el| {
                        el.child(self.tools(cx).flex_none())
                    }),
            )
            .child(if self.visible.is_empty() {
                let (title, caption) = if let Some(error) = self.search_error {
                    ("无法搜索", error)
                } else if self.rows.is_empty() {
                    ("还没有剪贴板记录", "复制内容后，用快捷键打开这里。")
                } else if self.manage.content.is_some() {
                    (
                        "没有匹配的记录",
                        "再点一次当前类型可取消筛选，或点「全部」重置。",
                    )
                } else if self.manage.filter == Filter::Starred
                    && self.query.read(cx).value().is_empty()
                {
                    ("还没有收藏", "点击记录旁的星标，收藏常用内容。")
                } else {
                    ("没有匹配的记录", "试试更短的关键词。")
                };
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .items_center()
                    .justify_center()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(rgb(0x697781))
                            .child(caption),
                    )
                    .into_any_element()
            } else {
                let history = div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(
                        list(
                            self.scroll.clone(),
                            cx.processor(|this, i, _, cx| this.row(i, cx)),
                        )
                        .size_full(),
                    )
                    .child(
                        Scrollbar::vertical(&self.scroll)
                            .mode(ScrollbarMode::Always)
                            .styles(|s| s.thumb(|t| t.bg(rgb(0x98aaa9)).width(px(4.)))),
                    );
                #[cfg(target_os = "macos")]
                let history =
                    history.child(self.wheel.handler(self.scroll.clone(), cx.entity_id()));
                history.into_any_element()
            })
            .child(
                div()
                    .h(px(29.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .pl_3()
                    .pr(px(18.))
                    .justify_between()
                    .border_t_1()
                    .border_color(rgb(0xe6ebed))
                    .text_size(px(12.))
                    .text_color(rgb(0x60717b))
                    .child(div().flex_1().min_w_0().truncate().child(
                        self.manage.feedback.clone().unwrap_or_else(|| {
                            match self.manage.mode {
                                Mode::Batch => {
                                    "点击选择多条记录，可先搜索再全选。省略号表示正在上传。".into()
                                }
                                Mode::Move => "选择目标组，每条记录只属于一个组。".into(),
                                Mode::Name(_) => "输入名称后按回车保存。".into(),
                                Mode::Dissolve(_) | Mode::Confirm => "按 Esc 取消".into(),
                                _ => self
                                    .client
                                    .as_ref()
                                    .and_then(Client::transfer_status)
                                    .unwrap_or_else(|| hint.into()),
                            }
                        }),
                    ))
                    .when(
                        self.manage.mode == Mode::Browse && !needs_permission && registered,
                        |el| {
                            el.child(
                                div()
                                    .flex_none()
                                    .px_2()
                                    .text_color(rgb(0x697781))
                                    .child(key_label),
                            )
                        },
                    )
                    .when(needs_permission && self.manage.mode == Mode::Browse, |el| {
                        #[cfg(target_os = "macos")]
                        let el = el.child(Self::action(
                            "allow-paste",
                            "开启自动粘贴",
                            false,
                            cx,
                            |_, _, cx| platform::request_paste(cx),
                        ));
                        el
                    })
                    .when(
                        self.manage.mode == Mode::Browse && !self.visible.is_empty(),
                        |el| {
                            el.child(
                                div()
                                    .id("choose")
                                    .px_3()
                                    .py(px(2.))
                                    .rounded_md()
                                    .cursor_pointer()
                                    .bg(rgb(0x117968))
                                    .hover(|s| s.bg(rgb(0x0b6657)))
                                    .text_color(rgb(0xffffff))
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        this.choose(Choice::Paste, w, cx)
                                    }))
                                    .child(if self.demo {
                                        "模拟选择  ↵"
                                    } else if paste {
                                        "粘贴  ↵"
                                    } else {
                                        "复制  ↵"
                                    }),
                            )
                        },
                    ),
            )
    }
}
