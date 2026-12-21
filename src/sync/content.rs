use super::api::{Api, Kind, MAX_FILE, MAX_TEXT, Profile, digest};
use anyhow::{Context, Result, ensure};
use arboard::ImageData;
use image::ImageEncoder;
use std::{
    collections::BTreeMap,
    fs,
    io::{Cursor, Read, Write},
    path::{Path, PathBuf},
};
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

pub use clipneo_core::RichText;
pub enum Content {
    Rich(String, RichText),
    Text(String),
    Image(ImageData<'static>),
    Files(Vec<PathBuf>),
}

impl Content {
    pub fn write(self) -> bool {
        match self {
            Self::Rich(t, rich) => crate::platform::write_rich(&t, &rich),
            Self::Text(t) => crate::platform::write(&t),
            Self::Image(img) => arboard::Clipboard::new()
                .and_then(|mut c| c.set_image(img))
                .is_ok(),
            Self::Files(paths) => arboard::Clipboard::new()
                .and_then(|mut c| c.set().file_list(&paths))
                .is_ok(),
        }
    }
}

pub struct Upload {
    pub rich: Option<Vec<u8>>,
    pub profile: Profile,
    pub bytes: Option<Vec<u8>>,
}

fn filename(path: &Path) -> Result<&str> {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .context("文件名无效")?;
    safe_part(name)?;
    Ok(name)
}

fn safe_part(s: &str) -> Result<()> {
    ensure!(
        !s.is_empty()
            && !s.ends_with(['.', ' '])
            && !s.contains(['/', '\\', ':', '\0', '\r', '\n']),
        "文件名无效"
    );
    Ok(())
}

fn file_hash(name: &str, hash: &str) -> String {
    digest(format!("{name}|{hash}").as_bytes())
}
fn group_hash(entries: BTreeMap<String, String>) -> String {
    digest(entries.into_values().collect::<String>().as_bytes())
}

fn add_path(
    zip: &mut ZipWriter<Cursor<Vec<u8>>>,
    entries: &mut BTreeMap<String, String>,
    total: &mut usize,
    path: &Path,
    prefix: &str,
) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        !meta.is_symlink() && entries.len() < 10000 && prefix.len() < 4096,
        "目录含有链接或项目过多"
    );
    let name = format!("{prefix}{}", filename(path)?);
    ensure!(
        !entries.contains_key(&name) && !entries.contains_key(&format!("{name}/")),
        "文件重名"
    );
    if meta.is_dir() {
        let dir = format!("{name}/");
        zip.add_directory(&dir, SimpleFileOptions::default())?;
        entries.insert(dir.clone(), format!("D|{dir}\0"));
        for file in fs::read_dir(path)? {
            add_path(zip, entries, total, &file?.path(), &dir)?;
        }
    } else {
        let data = read_file(path, MAX_FILE - *total)?;
        *total += data.len();
        zip.start_file(&name, SimpleFileOptions::default())?;
        zip.write_all(&data)?;
        entries.insert(
            name.clone(),
            format!("F|{name}|{}|{}\0", data.len(), digest(&data)),
        );
    }
    Ok(())
}

fn read_file(path: &Path, limit: usize) -> Result<Vec<u8>> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.is_file() && meta.len() <= limit as u64,
        "文件超过 20 MiB 或不是普通文件"
    );
    let mut data = Vec::new();
    fs::File::open(path)?
        .take(limit as u64 + 1)
        .read_to_end(&mut data)?;
    ensure!(data.len() <= limit, "文件超出限制");
    Ok(data)
}

impl Upload {
    pub fn new(content: Content) -> Result<Self> {
        let (kind, text, bytes, group) = match content {
            Content::Rich(text, rich) => {
                let mut upload = Self::new(Content::Text(text))?;
                upload.rich = Some(rich.into_bytes());
                return Ok(upload);
            }
            Content::Text(text) => {
                ensure!(
                    !text.trim().is_empty() && text.len() <= MAX_TEXT,
                    "空文本或文本过大"
                );
                let profile = Profile::text(&text);
                return Ok(Self {
                    rich: None,
                    bytes: profile.has_data.then(|| text.into_bytes()),
                    profile,
                });
            }
            Content::Image(img) => {
                let mut bytes = Vec::new();
                image::codecs::png::PngEncoder::new(&mut bytes).write_image(
                    &img.bytes,
                    img.width as u32,
                    img.height as u32,
                    image::ExtendedColorType::Rgba8,
                )?;
                ensure!(bytes.len() <= MAX_FILE, "图片超过 20 MiB");
                let name = format!("Image_{}.png", &digest(&bytes)[..16]);
                (Kind::Image, name, bytes, None)
            }
            Content::Files(paths) if paths.len() == 1 && paths[0].is_file() => (
                Kind::File,
                filename(&paths[0])?.to_owned(),
                read_file(&paths[0], MAX_FILE)?,
                None,
            ),
            Content::Files(paths) => {
                ensure!(!paths.is_empty(), "没有文件");
                let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
                let mut entries = BTreeMap::new();
                let mut size = 0;
                let mut names = Vec::new();
                for path in paths {
                    names.push(filename(&path)?.to_owned());
                    add_path(&mut zip, &mut entries, &mut size, &path, "")?;
                }
                (
                    Kind::Group,
                    names.join("\n"),
                    zip.finish()?.into_inner(),
                    Some((group_hash(entries), size)),
                )
            }
        };
        let transfer = digest(&bytes);
        let (hash, size, name) = match group {
            Some((hash, size)) => (hash, size, format!("File_{transfer}.zip")),
            None => (file_hash(&text, &transfer), bytes.len(), text.clone()),
        };
        Ok(Self {
            profile: Profile {
                kind,
                text,
                hash,
                has_data: true,
                data_name: Some(name),
                size: Some(size as u64),
                transfer_data_hash: Some(transfer),
                synced_at: None,
            },
            rich: None,
            bytes: Some(bytes),
        })
    }
}

fn extract(bytes: Vec<u8>, root: &Path, hash: &str) -> Result<Vec<PathBuf>> {
    let mut zip = ZipArchive::new(Cursor::new(bytes))?;
    ensure!(zip.len() <= 10000, "压缩包条目过多");
    let mut entries = BTreeMap::new();
    let mut size = 0;
    let mut top = Vec::new();
    for i in 0..zip.len() {
        let file = zip.by_index(i)?;
        let name = file.name().to_owned();
        let relative = name.strip_suffix('/').unwrap_or(&name);
        for part in relative.split('/') {
            safe_part(part)?;
        }
        ensure!(
            !file.is_symlink() && !entries.contains_key(&name),
            "压缩包包含链接或重复路径"
        );
        let dest = root.join(relative);
        if !relative.contains('/') {
            top.push(dest.clone());
        }
        let line = if name.ends_with('/') {
            fs::create_dir_all(&dest)?;
            format!("D|{name}\0")
        } else {
            let mut data = Vec::new();
            file.take((MAX_FILE - size + 1) as u64)
                .read_to_end(&mut data)?;
            size += data.len();
            ensure!(size <= MAX_FILE, "解压后超过 20 MiB");
            fs::create_dir_all(dest.parent().context("文件路径不完整")?)?;
            fs::File::create_new(&dest)?.write_all(&data)?;
            format!("F|{name}|{}|{}\0", data.len(), digest(&data))
        };
        entries.insert(name, line);
    }
    ensure!(
        !top.is_empty() && group_hash(entries).eq_ignore_ascii_case(hash),
        "文件组内容不匹配"
    );
    Ok(top)
}

impl Api {
    pub async fn resolve(&self, p: &Profile, cache: &Path) -> Result<Content> {
        p.validate()?;
        if !p.has_data {
            return Ok(Content::Text(p.text.clone()));
        }
        let bytes = self.download(p).await?;
        decode(p, bytes, cache)
    }
}

fn verify_file(p: &Profile, bytes: &[u8]) -> Result<()> {
    safe_part(&p.text)?;
    ensure!(
        file_hash(&p.text, &digest(bytes)).eq_ignore_ascii_case(&p.hash),
        "文件内容不匹配"
    );
    Ok(())
}

pub(crate) fn decode_image(p: &Profile, bytes: Vec<u8>) -> Result<image::DynamicImage> {
    verify_file(p, &bytes)?;
    let mut reader = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    Ok(reader.decode()?)
}

pub fn decode(p: &Profile, bytes: Vec<u8>, cache: &Path) -> Result<Content> {
    if p.kind == Kind::Text {
        return Ok(Content::Text(String::from_utf8(bytes)?));
    }
    if p.kind == Kind::Image {
        let img = decode_image(p, bytes)?.into_rgba8();
        return Ok(Content::Image(ImageData {
            width: img.width() as usize,
            height: img.height() as usize,
            bytes: img.into_raw().into(),
        }));
    }
    Ok(Content::Files(save_attachment(p, bytes, cache)?))
}

pub(super) fn usable_paths(paths: &[PathBuf]) -> bool {
    let Some(first) = paths.first() else {
        return false;
    };
    paths.iter().all(|path| {
        path.is_absolute()
            && path.parent() == first.parent()
            && path
                .symlink_metadata()
                .is_ok_and(|meta| meta.is_dir() || meta.is_file())
    })
}

pub(super) fn save_attachment(p: &Profile, bytes: Vec<u8>, cache: &Path) -> Result<Vec<PathBuf>> {
    p.validate()?;
    ensure!(p.kind != Kind::Text, "不是附件");
    let dir = tempfile::tempdir_in(cache)?;
    let paths = if p.kind == Kind::Group {
        extract(bytes, dir.path(), &p.hash)?
    } else {
        verify_file(p, &bytes)?;
        let mut dest = dir.path().join(&p.text);
        if p.kind == Kind::Image {
            // Open the original bytes, but never launch an arbitrary file type as an image.
            let format = image::guess_format(&bytes)?;
            ensure!(format.reading_enabled(), "不支持的图片格式");
            if image::ImageFormat::from_path(&dest).ok() != Some(format) {
                dest.set_extension(format.extensions_str()[0]);
            }
        }
        fs::File::create_new(&dest)?.write_all(&bytes)?;
        vec![dest]
    };
    // Pasteboard file URLs must stay valid after the panel closes.
    let _ = dir.keep();
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opening_images_preserves_verified_original_bytes() -> Result<()> {
        let cache = tempfile::tempdir()?;
        let upload = Upload::new(Content::Image(ImageData {
            width: 2,
            height: 1,
            bytes: vec![127; 8].into(),
        }))?;
        let bytes = upload.bytes.unwrap();
        let mut p = upload.profile;
        assert!(save_attachment(&p, vec![0; 8], cache.path()).is_err());
        assert_eq!(fs::read_dir(cache.path())?.count(), 0);
        p.text = "image.exe".into();
        p.hash = file_hash(&p.text, &digest(&bytes));
        let paths = save_attachment(&p, bytes.clone(), cache.path())?;
        assert_eq!(paths[0].extension().unwrap(), "png");
        assert_eq!(fs::read(&paths[0])?, bytes);
        assert!(usable_paths(&paths));
        fs::remove_file(&paths[0])?;
        assert!(!usable_paths(&paths));
        Ok(())
    }

    #[test]
    fn folders_and_multiple_files_have_a_common_location() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let folder = dir.path().join("资料");
        fs::create_dir(&folder)?;
        fs::write(folder.join("内容.txt"), "test")?;
        let file = dir.path().join("另一个文件.txt");
        fs::write(&file, "second")?;
        for paths in [vec![folder.clone()], vec![folder.clone(), file]] {
            let upload = Upload::new(Content::Files(paths.clone()))?;
            let restored = save_attachment(&upload.profile, upload.bytes.unwrap(), dir.path())?;
            assert_eq!(paths.len(), restored.len());
            assert!(usable_paths(&restored));
            assert_eq!(fs::read(restored[0].join("内容.txt"))?, b"test");
            assert!(!usable_paths(&[folder.clone(), restored[0].clone()]));
        }
        Ok(())
    }

    #[test]
    fn rejects_unsafe_archive_paths_before_writing() {
        for name in [
            "../outside",
            "/absolute",
            "C:/test",
            "dir\\escape",
            "a/../bad",
        ] {
            let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
            zip.start_file(name, SimpleFileOptions::default()).unwrap();
            let bytes = zip.finish().unwrap().into_inner();
            let cache = tempfile::tempdir().unwrap();
            assert!(extract(bytes, cache.path(), "").is_err());
            assert_eq!(fs::read_dir(cache.path()).unwrap().count(), 0);
        }
    }
}

#[test]
fn format_limits_and_fallback() {
    assert!(RichText::decode(vec![255; 8]).is_err());
    assert!(RichText::decode(vec![0, 0, 0, 0, 255]).is_err());
    assert!(RichText::decode(vec![1, 0, 0, 0, 255]).is_err());
    assert!(RichText::new("", b"not RTF").is_none());
    let rich = RichText::new("<i>中文</i>", br"{\rtf1 hello}").unwrap();
    assert_eq!(RichText::decode(rich.bytes().to_vec()).unwrap(), rich);
    assert_eq!(rich.html(), "<i>中文</i>");
    let large = "a".repeat(MAX_TEXT + 1);
    assert!(RichText::new(&large, &[]).is_none());
    assert!(
        RichText::new(&large, br"{\rtf1 hello}")
            .unwrap()
            .html()
            .is_empty()
    );
}
