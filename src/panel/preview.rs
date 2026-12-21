use super::*;
use crate::sync::{api::Profile, content};
use std::{
    collections::{HashSet, VecDeque},
    io::Cursor,
    sync::Arc,
};

type Bitmap = Arc<RenderImage>;

#[derive(Clone)]
pub(super) struct Preview {
    pub image: Bitmap,
    pub resolution: Option<String>,
}

#[derive(Default)]
pub(super) struct Images {
    recent: VecDeque<(String, Option<Preview>)>,
    loading: HashSet<String>,
    large: Option<Large>,
}

struct Large {
    key: String,
    name: String,
    image: Option<Bitmap>,
    task: Option<Task<()>>,
}

fn bitmap(mut pixels: image::RgbaImage) -> Bitmap {
    for px in pixels.pixels_mut() {
        px.0.swap(0, 2);
    }
    Arc::new(RenderImage::new([image::Frame::new(pixels)]))
}

fn decode_thumbnail(bytes: &[u8]) -> anyhow::Result<Bitmap> {
    let mut reader = image::ImageReader::with_format(Cursor::new(bytes), image::ImageFormat::Png);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(288);
    limits.max_image_height = Some(160);
    limits.max_alloc = Some(1024 * 1024);
    reader.limits(limits);
    Ok(bitmap(reader.decode()?.into_rgba8()))
}

// Runs entirely off the UI and sync threads, including SQLite access and decoding.
async fn load(
    store: Store,
    client: Option<Client>,
    p: Profile,
    small: bool,
) -> anyhow::Result<Preview> {
    if small {
        let cached = store.lock().unwrap().thumbnail(&p)?;
        if let Some((data, resolution)) = cached
            && let Ok(image) = decode_thumbnail(&data)
        {
            return Ok(Preview { image, resolution });
        }
    }
    let pending = store.lock().unwrap().pending_data(&p)?;
    let data = if let Some(data) = pending {
        data
    } else {
        let client = client.ok_or_else(|| anyhow::anyhow!("未连接"))?;
        let data = client.preview_bytes(p.clone(), small).await??;
        if small {
            let image = decode_thumbnail(&data)?;
            if let Err(err) = store.lock().unwrap().cache_thumbnail(&p, &data) {
                eprintln!("缩略图缓存写入失败: {err}");
            }
            return Ok(Preview {
                image,
                resolution: None,
            });
        }
        data
    };
    let original = content::decode_image(&p, data)?;
    let resolution = Some(format!("{} × {}", original.width(), original.height()));
    let (w, h) = if small { (288, 160) } else { (1440, 960) };
    let pixels = if original.width() > w || original.height() > h {
        original.thumbnail(w, h)
    } else {
        original
    };
    Ok(Preview {
        image: bitmap(pixels.into_rgba8()),
        resolution,
    })
}

impl Panel {
    pub(super) fn thumbnail(&mut self, i: usize, cx: &mut Context<Self>) -> Option<Preview> {
        let entry = &self.rows[self.visible[i]];
        let p = entry.remote.as_ref()?;
        if !self.thumbnails || p.kind != Kind::Image {
            return None;
        }
        let images = &mut self.images;
        if let Some(index) = images.recent.iter().position(|(k, _)| k == &entry.key) {
            let hit = images.recent.remove(index).unwrap();
            let image = hit.1.clone();
            images.recent.push_front(hit);
            return image;
        }
        if images.loading.len() >= 3 || !images.loading.insert(entry.key.clone()) {
            return None;
        }
        let key = entry.key.clone();
        let profile = p.clone();
        let task = cx.background_executor().spawn(load(
            self.history.clone(),
            self.client.clone(),
            p.clone(),
            true,
        ));
        cx.spawn(async move |weak, cx| {
            let result = task.await.ok();
            let request = weak.update(cx, |s, cx| {
                let images = &mut s.images;
                if !s.thumbnails {
                    images.loading.remove(&key);
                    return None;
                }
                let request = result
                    .as_ref()
                    .filter(|v| v.resolution.is_none())
                    .and(s.client.as_ref())
                    .map(|client| client.image_resolution(profile));
                if request.is_none() {
                    images.loading.remove(&key);
                }
                images.recent.push_front((key.clone(), result));
                if images.recent.len() > 32
                    && let Some((_, Some(old))) = images.recent.pop_back()
                {
                    cx.drop_image(old.image, None);
                }
                cx.notify();
                request
            });
            if let Ok(Some(request)) = request {
                let resolution = request.await.ok().and_then(Result::ok);
                _ = weak.update(cx, |s, cx| {
                    s.images.loading.remove(&key);
                    if let Some((_, Some(preview))) =
                        s.images.recent.iter_mut().find(|(k, _)| *k == key)
                    {
                        preview.resolution = resolution;
                    }
                    cx.notify();
                });
            }
        })
        .detach();
        None
    }

    pub(super) fn open_image(&mut self, i: usize, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.rows[self.visible[i]]
            .remote
            .clone()
            .filter(|p| p.kind == Kind::Image)
        else {
            return;
        };
        self.selected = i;
        self.page_focus.focus(w, cx);
        let name = p.text.clone();
        let key = p.id();
        let fetch = cx.background_executor().spawn(load(
            self.history.clone(),
            self.client.clone(),
            p,
            false,
        ));
        let task = cx.spawn(async move |weak, cx| {
            let image = fetch.await.ok().map(|preview| preview.image);
            _ = weak.update(cx, |s, cx| {
                if let Some(large) = &mut s.images.large {
                    large.image = image;
                    large.task = None;
                    cx.notify();
                }
            });
        });
        self.images.large = Some(Large {
            key,
            name,
            image: None,
            task: Some(task),
        });
        cx.notify();
    }

    pub(super) fn back(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(large) = self.images.large.take()
            && let Some(image) = large.image
        {
            cx.drop_image(image, Some(w));
        }
        self.manage.reset();
        self.query.update(cx, |i, cx| i.focus(w, cx));
        cx.notify();
    }

    pub(super) fn image_page(&self, cx: &mut Context<Self>) -> Option<Div> {
        let large = self.images.large.as_ref()?;
        let index = self
            .visible
            .iter()
            .position(|&idx| self.rows[idx].key == large.key);
        let content = match &large.image {
            Some(image) => img(image.clone())
                .size_full()
                .object_fit(ObjectFit::Contain)
                .into_any_element(),
            None => div()
                .child(if large.task.is_some() {
                    "正在读取原图…"
                } else {
                    "无法预览这张图片，请检查网络或图片格式"
                })
                .into_any_element(),
        };
        let body = div()
            .flex_1()
            .min_h_0()
            .flex()
            .justify_center()
            .items_center()
            .p_2()
            .child(content);
        let body = match index {
            Some(i) => Self::attachment_menu(body, &self.rows[self.visible[i]], cx),
            None => body.into_any_element(),
        };
        Some(
            div()
                .size_full()
                .flex()
                .flex_col()
                .bg(rgb(0x18232b))
                .text_color(rgb(0xf5f9fa))
                .track_focus(&self.page_focus)
                .on_key_down(cx.listener(|s, ev: &KeyDownEvent, w, cx| {
                    if matches!(ev.keystroke.key.as_str(), "space" | "escape") && !ev.is_held {
                        s.back(w, cx);
                    }
                    cx.stop_propagation();
                }))
                .child(
                    div()
                        .h(px(38.))
                        .px_3()
                        .flex()
                        .gap_3()
                        .items_center()
                        .text_size(px(13.))
                        .child(
                            div().flex_1().min_w_0().truncate().child(
                                self.manage
                                    .feedback
                                    .clone()
                                    .unwrap_or_else(|| large.name.clone()),
                            ),
                        )
                        .when_some(index, |el, i| el.child(self.row_actions(i, true, cx)))
                        .child(
                            icon_button(
                                ("close-image", 0),
                                "关闭预览",
                                include_bytes!("icons/close.svg"),
                                0xf5f9fa,
                                true,
                            )
                            .on_click(cx.listener(|s, _, w, cx| s.back(w, cx))),
                        ),
                )
                .child(body),
        )
    }

    pub(super) fn release_images(&mut self, cx: &mut App) {
        for (_, image) in self.images.recent.drain(..) {
            if let Some(image) = image {
                cx.drop_image(image.image, None);
            }
        }
        if let Some(large) = self.images.large.take()
            && let Some(image) = large.image
        {
            cx.drop_image(image, None);
        }
    }
    pub(super) fn viewing_image(&self) -> bool {
        self.images.large.is_some()
    }
}
