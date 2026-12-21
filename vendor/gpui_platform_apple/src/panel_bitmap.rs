// ClipNeo: render the ordinary opaque list without submitting a Metal command buffer.
use crate::metal_atlas::MetalAtlas;
use core_graphics::{
    base::{kCGImageAlphaFirst, kCGImageAlphaPremultipliedFirst},
    color_space::{CGColorSpace, kCGColorSpaceSRGB},
    context::CGContext,
    data_provider::CGDataProvider,
    geometry::{CGPoint, CGRect, CGSize},
    image::{CGImage, CGImageByteOrderInfo},
};
use gpui::{
    AtlasTile, BorderStyle, Bounds, Corners, Hsla, MonochromeSprite, PrimitiveBatch, Quad,
    ScaledPixels, Scene, TransformationMatrix,
};
use objc2::{rc::Retained, runtime::AnyObject};
use objc2_core_foundation::{CFDictionary, CFNumber, CFRetained};
use objc2_io_surface::{
    IOSurfaceLockOptions, IOSurfaceRef, kIOSurfaceBytesPerElement, kIOSurfaceColorSpace,
    kIOSurfaceHeight, kIOSurfacePixelFormat, kIOSurfaceWidth,
};
use objc2_metal::{MTLOrigin, MTLPixelFormat, MTLRegion, MTLSize, MTLTexture};
use objc2_quartz_core::{CALayer, CAMetalLayer, CATransaction};
use std::{collections::HashMap, ptr::NonNull, sync::Arc};

// Covers a 760 × 536 panel at both 1x and 2x. For larger windows, prefer
// Metal to allocating and compositing more than 8 MiB on the UI thread per frame.
const MAX_PIXELS: usize = 2_000_000;
type Rect = Bounds<ScaledPixels>;

fn rect(bounds: Rect, height: usize) -> CGRect {
    CGRect::new(
        &CGPoint::new(
            bounds.origin.x.into(),
            height as f64 - f64::from(bounds.bottom()),
        ),
        &CGSize::new(bounds.size.width.into(), bounds.size.height.into()),
    )
}

fn color(c: &CGContext, h: Hsla) {
    let v = h.to_rgb();
    c.set_rgb_fill_color(v.r.into(), v.g.into(), v.b.into(), v.a.into());
}

fn shape(c: &CGContext, r: CGRect, corners: Corners<ScaledPixels>) {
    let x = r.origin.x;
    let y = r.origin.y;
    let right = x + r.size.width;
    let top = y + r.size.height;
    let limit = r.size.width.min(r.size.height) * 0.5;
    let [tl, tr, br, bl] = [
        corners.top_left,
        corners.top_right,
        corners.bottom_right,
        corners.bottom_left,
    ]
    .map(|v| f64::from(v).min(limit));
    c.begin_path();
    c.move_to_point(x + bl, y);
    c.add_line_to_point(right - br, y);
    c.add_quad_curve_to_point(right, y, right, y + br);
    c.add_line_to_point(right, top - tr);
    c.add_quad_curve_to_point(right, top, right - tr, top);
    c.add_line_to_point(x + tl, top);
    c.add_quad_curve_to_point(x, top, x, top - tl);
    c.add_line_to_point(x, y + bl);
    c.add_quad_curve_to_point(x, y, x + bl, y);
    c.close_path();
}

fn quad(c: &CGContext, q: &Quad, h: usize) -> Option<()> {
    let bg = q.background.as_solid()?;
    let e = q.border_widths;
    let border = e != Default::default() && q.border_color.a > 0.;
    if border && (q.border_style != BorderStyle::Solid || q.corner_radii != Default::default()) {
        return None;
    }
    if !border && bg.a == 0. {
        return Some(());
    }
    let r = rect(q.bounds, h);
    c.save();
    c.clip_to_rect(rect(q.content_mask.bounds, h));
    if bg.a > 0. {
        color(c, bg);
        if q.corner_radii == Default::default() {
            c.fill_rect(r);
        } else {
            shape(c, r, q.corner_radii);
            c.fill_path();
        }
    }
    if border {
        color(c, q.border_color);
        let w = r.size.width;
        let height = r.size.height;
        for (x, y, width, height) in [
            (0., 0., w, f64::from(e.bottom)),
            (0., height - f64::from(e.top), w, e.top.into()),
            (0., 0., e.left.into(), height),
            (w - f64::from(e.right), 0., e.right.into(), height),
        ] {
            if width > 0. && height > 0. {
                c.fill_rect(CGRect::new(
                    &CGPoint::new(r.origin.x + x, r.origin.y + y),
                    &CGSize::new(width, height),
                ));
            }
        }
    }
    c.restore();
    Some(())
}

fn read(
    texture: &objc2::runtime::ProtocolObject<dyn MTLTexture>,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
) -> Option<Vec<u8>> {
    if x.checked_add(w)? > texture.width()
        || y.checked_add(h)? > texture.height()
        || w == 0
        || h == 0
    {
        return None;
    }
    let bytes = match texture.pixelFormat() {
        MTLPixelFormat::A8Unorm => 1,
        MTLPixelFormat::BGRA8Unorm => 4,
        _ => return None,
    };
    if w.checked_mul(h)? > MAX_PIXELS {
        return None;
    }
    let mut data = vec![0u8; w * h * bytes];
    let region = MTLRegion {
        origin: MTLOrigin { x, y, z: 0 },
        size: MTLSize {
            width: w,
            height: h,
            depth: 1,
        },
    };
    // SAFETY: Shared A8 or BGRA8 atlas, checked bounds, tightly packed rows.
    unsafe {
        texture.getBytes_bytesPerRow_fromRegion_mipmapLevel(
            NonNull::from(data.as_mut_slice()).cast(),
            w * bytes,
            region,
            0,
        );
    }
    Some(data)
}

fn glyph(
    pixels: &mut [u8],
    stride: usize,
    s: &MonochromeSprite,
    mask: &[u8],
    pitch: usize,
) -> Option<()> {
    if s.transformation != TransformationMatrix::unit() {
        return None;
    }
    let t = s.tile.bounds;
    let b = s.bounds;
    let clip = b.intersect(&s.content_mask.bounds);
    // GPUI snaps glyphs to the device grid. It rasterizes SVGs at twice
    // the final size, so sample the four texels around the pixel center.
    let w = b.size.width.0 as usize;
    let h = b.size.height.0 as usize;
    let x0 = b.origin.x.0 as i32;
    let y0 = b.origin.y.0 as i32;
    let color = s.color.to_rgb();
    let rgb = [color.b, color.g, color.r].map(|channel| (channel * 255.).round() as u32);
    let tw = t.size.width.0 as usize;
    let th = t.size.height.0 as usize;
    let sx = t.origin.x.0 as usize;
    let sy = t.origin.y.0 as usize;
    let left = clip.origin.x.0.max(0.) as i32;
    let right = (clip.right().0 as i32).min((stride / 4) as i32);
    let top = clip.origin.y.0.max(0.) as i32;
    let bottom = (clip.bottom().0 as i32).min((pixels.len() / stride) as i32);
    if left >= right || top >= bottom || w == 0 || h == 0 {
        return Some(());
    }
    let scale = if (tw, th) == (w, h) {
        1
    } else if (tw, th) == (2 * w, 2 * h) {
        2
    } else {
        return None;
    };
    if sx + tw > pitch || sy + th > mask.len() / pitch {
        return None;
    }
    for y in top..bottom {
        let line = y as usize * stride;
        let row = (y - y0) as usize;
        let src = (sy + row * scale) * pitch + sx;
        for x in left..right {
            let col = (x - x0) as usize;
            let offset = src + col * scale;
            let a = if scale == 1 {
                mask[offset] as u32
            } else {
                (mask[offset] as u32
                    + mask[offset + 1] as u32
                    + mask[offset + pitch] as u32
                    + mask[offset + pitch + 1] as u32)
                    / 4
            };
            if a == 0 {
                continue;
            }
            let alpha = (a as f32 * color.a).round() as u32;
            let idx = line + x as usize * 4;
            for i in 0..3 {
                pixels[idx + i] =
                    ((rgb[i] * alpha + pixels[idx + i] as u32 * (255 - alpha) + 127) / 255) as u8;
            }
        }
    }
    Some(())
}

fn image(atlas: &MetalAtlas, tile: AtlasTile, space: &CGColorSpace) -> Option<CGImage> {
    let texture = atlas.metal_texture(tile.texture_id)?;
    if texture.pixelFormat() != MTLPixelFormat::BGRA8Unorm {
        return None;
    }
    let t = tile.bounds;
    let w = t.size.width.0 as usize;
    let h = t.size.height.0 as usize;
    let bytes = read(&texture, t.origin.x.0 as usize, t.origin.y.0 as usize, w, h)?;
    let provider = CGDataProvider::from_buffer(Arc::new(bytes));
    Some(CGImage::new(
        w,
        h,
        8,
        32,
        w * 4,
        space,
        kCGImageAlphaFirst | CGImageByteOrderInfo::CGImageByteOrder32Little as u32,
        &provider,
        true,
        0,
    ))
}

pub(super) struct PanelBitmap {
    pub(super) layer: Retained<CALayer>,
    current: Option<CFRetained<IOSurfaceRef>>,
    spare: Option<CFRetained<IOSurfaceRef>>,
}

fn surface(w: usize, h: usize) -> Option<CFRetained<IOSurfaceRef>> {
    // SAFETY: IOSurface accepts CFNumbers for all four properties.
    unsafe {
        let properties = CFDictionary::from_slices(
            &[
                kIOSurfaceWidth,
                kIOSurfaceHeight,
                kIOSurfaceBytesPerElement,
                kIOSurfacePixelFormat,
            ],
            &[
                &*CFNumber::new_isize(w as isize),
                &*CFNumber::new_isize(h as isize),
                &*CFNumber::new_i32(4),
                &*CFNumber::new_i32(i32::from_be_bytes(*b"BGRA")),
            ],
        );
        let buffer = IOSurfaceRef::new(properties.as_opaque())?;
        // The compositor needs the same sRGB profile as the bitmap context.
        let space = objc2_core_graphics::CGColorSpace::with_name(Some(
            objc2_core_graphics::kCGColorSpaceSRGB,
        ))?;
        buffer.set_value(kIOSurfaceColorSpace, &*space.property_list()?);
        Some(buffer)
    }
}

pub(super) fn paint(
    layer: &CAMetalLayer,
    bitmap: &mut Option<PanelBitmap>,
    atlas: &MetalAtlas,
    scene: &Scene,
) -> Option<()> {
    let size = layer.drawableSize();
    let w = size.width as usize;
    let h = size.height as usize;
    if w == 0
        || h == 0
        || w.checked_mul(h)? > MAX_PIXELS
        || !scene.shadows.is_empty()
        || !scene.paths.is_empty()
        || !scene.underlines.is_empty()
        || !scene.native_views.is_empty()
        || !scene.surfaces.is_empty()
    {
        return None;
    }
    // Never modify the visible surface or one still in use by WindowServer.
    let frame = bitmap
        .as_mut()
        .and_then(|b| b.spare.take())
        .filter(|f| f.width() == w && f.height() == h && !f.is_in_use())
        .or_else(|| surface(w, h))?;
    // SAFETY: No seed requested. Always finish CPU access before publishing,
    // including when the scene needs to fall back to Metal.
    let flags = IOSurfaceLockOptions::empty();
    if unsafe { frame.lock(flags, std::ptr::null_mut()) } != 0 {
        return None;
    }
    let result = draw(&frame, atlas, scene);
    if unsafe { frame.unlock(flags, std::ptr::null_mut()) } != 0 {
        return None;
    }
    result?;
    CATransaction::begin();
    CATransaction::setDisableActions(true);
    let front = bitmap.get_or_insert_with(|| {
        let overlay = CALayer::new();
        layer.addSublayer(&overlay);
        PanelBitmap {
            layer: overlay,
            current: None,
            spare: None,
        }
    });
    front.layer.setFrame(layer.bounds());
    front.layer.setContentsScale(layer.contentsScale());
    // SAFETY: CALayer accepts and retains an IOSurfaceRef as contents on macOS.
    unsafe {
        front.layer.setContents(Some(
            &*CFRetained::as_ptr(&frame).as_ptr().cast::<AnyObject>(),
        ));
    }
    front.spare = front.current.replace(frame);
    CATransaction::commit();
    Some(())
}

fn draw(frame: &IOSurfaceRef, atlas: &MetalAtlas, scene: &Scene) -> Option<()> {
    let w = frame.width();
    let h = frame.height();
    let stride = frame.bytes_per_row();
    // SAFETY: Core Graphics provides this constant on all supported macOS versions.
    let space = CGColorSpace::create_with_name(unsafe { kCGColorSpaceSRGB })?;
    let mut c = CGContext::create_bitmap_context(
        Some(frame.base_address().as_ptr()),
        w,
        h,
        8,
        stride,
        &space,
        kCGImageAlphaPremultipliedFirst | CGImageByteOrderInfo::CGImageByteOrder32Little as u32,
    );
    c.set_rgb_fill_color(1., 1., 1., 1.);
    c.fill_rect(CGRect::new(
        &CGPoint::new(0., 0.),
        &CGSize::new(w as f64, h as f64),
    ));
    let mut masks = HashMap::new();
    for batch in scene.batches() {
        match batch {
            PrimitiveBatch::Quads(range) => {
                for q in &scene.quads[range] {
                    quad(&c, q, h)?;
                }
            }
            PrimitiveBatch::MonochromeSprites { texture_id, range } => {
                // Each batch can contain hundreds of glyphs. Read an A8 page only
                // once per frame. No CPU-side atlas survives a content change.
                if let std::collections::hash_map::Entry::Vacant(entry) = masks.entry(texture_id) {
                    let tex = atlas.metal_texture(texture_id)?;
                    if tex.pixelFormat() != MTLPixelFormat::A8Unorm {
                        return None;
                    }
                    let bytes = read(&tex, 0, 0, tex.width(), tex.height())?;
                    entry.insert((bytes, tex.width()));
                }
                let (data, pitch) = &masks[&texture_id];
                let pixels = c.data();
                for s in &scene.monochrome_sprites[range] {
                    glyph(pixels, stride, s, data, *pitch)?;
                }
            }
            PrimitiveBatch::PolychromeSprites { range, .. } => {
                for s in &scene.polychrome_sprites[range] {
                    if s.grayscale.as_bool() {
                        return None;
                    }
                    let im = image(atlas, s.tile, &space)?;
                    let r = rect(s.bounds, h);
                    c.save();
                    c.clip_to_rect(rect(s.content_mask.bounds, h));
                    if s.corner_radii != Default::default() {
                        shape(&c, r, s.corner_radii);
                        c.clip();
                    }
                    c.set_alpha(s.opacity.into());
                    c.draw_image(r, &im);
                    c.restore();
                }
            }
            _ => return None,
        }
    }
    Some(())
}
