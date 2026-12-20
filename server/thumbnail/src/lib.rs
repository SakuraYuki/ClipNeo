use image::{ImageFormat, ImageReader, Limits};
use std::io::Cursor;

pub fn thumbnail(data: &[u8], dest: &mut [u8]) -> image::ImageResult<usize> {
    let mut reader = ImageReader::new(Cursor::new(data)).with_guessed_format()?;
    let mut limits = Limits::default();
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let img = reader.decode()?;
    let small = img
        .thumbnail(288.min(img.width()), 160.min(img.height()))
        .into_rgba8();
    let mut out = Cursor::new(dest);
    small.write_to(&mut out, ImageFormat::Png)?;
    Ok(out.position() as usize)
}

/// # Safety
/// The controller pins distinct input and output arrays for the duration of the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn clipneo_thumbnail(
    data: *const u8,
    len: usize,
    dest: *mut u8,
    capacity: usize,
) -> usize {
    std::panic::catch_unwind(|| unsafe {
        thumbnail(
            std::slice::from_raw_parts(data, len),
            std::slice::from_raw_parts_mut(dest, capacity),
        )
        .unwrap_or(0)
    })
    .unwrap_or(0)
}
