use super::api::{Api, Kind, MAX_FILE, MAX_TEXT, Profile, digest};
use anyhow::{Context, Result, ensure};
use arboard::ImageData;
use clipneo_core::{BLOCK, MAX_ARCHIVE, MAX_SYNC_FILE, MIB};
use image::ImageEncoder;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{Cursor, Read, Seek, Write},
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

#[derive(Debug)]
pub struct TooLarge(u64, usize);
impl std::fmt::Display for TooLarge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "未同步 · 文件合计 {:.2} MiB，超过 {} MiB 上限",
            (self.0 as f64 * 100. / MIB as f64).ceil() / 100.,
            self.1 / MIB
        )
    }
}
impl std::error::Error for TooLarge {}

fn list_files(
    paths: &mut Vec<(String, PathBuf)>,
    total: &mut u64,
    path: &Path,
    prefix: &str,
) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        !meta.is_symlink() && paths.len() < 10000 && prefix.len() < 4096,
        "目录含有链接或项目过多"
    );
    let mut name = format!("{prefix}{}", filename(path)?);
    if meta.is_dir() {
        name.push('/');
    }
    paths.push((name.clone(), path.to_owned()));
    if meta.is_dir() {
        for file in fs::read_dir(path)? {
            list_files(paths, total, &file?.path(), &name)?;
        }
    } else {
        ensure!(meta.is_file(), "不是普通文件");
        *total = total.checked_add(meta.len()).context("文件过大")?;
    }
    Ok(())
}

// Hash uncompressed bytes as they are copied. Never allocate a whole archive entry.
fn copy_entry(
    mut input: impl Read,
    mut output: impl Write,
    limit: usize,
) -> Result<(usize, String)> {
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    let mut size = 0;
    loop {
        let n = input.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        size += n;
        ensure!(size <= limit, "文件内容超出限制");
        output.write_all(&buffer[..n])?;
        hash.update(&buffer[..n]);
    }
    Ok((size, format!("{:X}", hash.finalize())))
}

fn write_files(
    paths: &[PathBuf],
    limit: usize,
    mut dest: impl Write + Read + Seek,
) -> Result<Profile> {
    ensure!(!paths.is_empty(), "没有文件");
    let mut files = Vec::new();
    let mut roots = std::collections::HashSet::new();
    let mut total = 0;
    let mut names = Vec::new();
    for path in paths {
        let name = filename(path)?;
        ensure!(roots.insert(name), "文件重名");
        names.push(name);
        list_files(&mut files, &mut total, path, "")?;
    }
    if total > limit as u64 {
        return Err(TooLarge(total, limit).into());
    }
    let text = names.join("\n");
    ensure!(text.len() <= 128 * 1024, "文件名总长度过长");
    let (kind, hash, transfer, data_name) = if paths.len() == 1 && paths[0].is_file() {
        let (size, transfer) = copy_entry(fs::File::open(&paths[0])?, &mut dest, limit)?;
        ensure!(size as u64 == total, "复制时文件大小发生变化");
        (
            Kind::File,
            file_hash(&text, &transfer),
            transfer,
            text.clone(),
        )
    } else {
        let mut zip = ZipWriter::new(&mut dest);
        let mut entries = BTreeMap::new();
        let mut size = 0;
        for (name, path) in files {
            let line = if name.ends_with('/') {
                zip.add_directory(&name, SimpleFileOptions::default())?;
                format!("D|{name}\0")
            } else {
                zip.start_file(&name, SimpleFileOptions::default())?;
                let (n, hash) = copy_entry(fs::File::open(path)?, &mut zip, limit - size)?;
                size += n;
                format!("F|{name}|{n}|{hash}\0")
            };
            entries.insert(name, line);
        }
        zip.finish()?;
        ensure!(size as u64 == total, "复制时文件大小发生变化");
        dest.rewind()?;
        let (_, transfer) = copy_entry(&mut dest, std::io::sink(), MAX_ARCHIVE)?;
        let data_name = format!("File_{transfer}.zip");
        (Kind::Group, group_hash(entries), transfer, data_name)
    };
    Ok(Profile {
        kind,
        hash,
        text,
        has_data: true,
        data_name: Some(data_name),
        size: Some(total),
        transfer_data_hash: Some(transfer),
        synced_at: None,
    })
}

pub(super) fn snapshot(
    paths: &[PathBuf],
    limit: usize,
    dir: &Path,
) -> Result<(Upload, Option<tempfile::NamedTempFile>)> {
    fs::create_dir_all(dir)?;
    let mut file = tempfile::Builder::new()
        .prefix("clipneo-")
        .tempfile_in(dir)?;
    let profile = write_files(paths, limit, file.as_file_mut())?;
    file.rewind()?;
    let mut upload = Upload {
        profile,
        bytes: None,
        rich: None,
    };
    if file.as_file().metadata()?.len() <= BLOCK as u64 {
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        upload.bytes = Some(bytes);
        return Ok((upload, None));
    }
    file.as_file().sync_all()?;
    Ok((upload, Some(file)))
}

impl Upload {
    pub fn new(content: Content) -> Result<Self> {
        let (text, bytes) = match content {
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
                (name, bytes)
            }
            Content::Files(paths) => {
                // Bounded legacy API used for multipart uploads.
                let mut dest = Cursor::new(Vec::new());
                let profile = write_files(&paths, MAX_FILE, &mut dest)?;
                return Ok(Self {
                    profile,
                    bytes: Some(dest.into_inner()),
                    rich: None,
                });
            }
        };
        let transfer = digest(&bytes);
        let (kind, hash, size, name) = (
            Kind::Image,
            file_hash(&text, &transfer),
            bytes.len(),
            text.clone(),
        );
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

fn extract(bytes: impl Read + Seek, root: &Path, hash: &str, limit: usize) -> Result<Vec<PathBuf>> {
    let mut zip = ZipArchive::new(bytes)?;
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
            fs::create_dir_all(dest.parent().context("文件路径不完整")?)?;
            let (n, sum) = copy_entry(file, fs::File::create_new(&dest)?, limit - size)?;
            size += n;
            format!("F|{name}|{n}|{sum}\0")
        };
        entries.insert(name, line);
    }
    ensure!(
        !top.is_empty() && group_hash(entries).eq_ignore_ascii_case(hash),
        "文件组内容不匹配"
    );
    Ok(top)
}

pub(super) fn restore_file(
    p: &Profile,
    mut source: fs::File,
    cache: &Path,
) -> Result<Vec<PathBuf>> {
    p.validate()?;
    let dir = tempfile::tempdir_in(cache)?;
    source.rewind()?;
    let paths = if p.kind == Kind::Group {
        extract(source, dir.path(), &p.hash, MAX_SYNC_FILE)?
    } else {
        ensure!(p.kind == Kind::File, "不是文件");
        safe_part(&p.text)?;
        let path = dir.path().join(&p.text);
        let (_, hash) = copy_entry(source, fs::File::create_new(&path)?, MAX_SYNC_FILE)?;
        ensure!(
            file_hash(&p.text, &hash).eq_ignore_ascii_case(&p.hash),
            "文件内容不匹配"
        );
        vec![path]
    };
    let _ = dir.keep();
    Ok(paths)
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
        extract(Cursor::new(bytes), dir.path(), &p.hash, MAX_SYNC_FILE)?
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
        let paths = [folder.clone(), file.clone()];
        assert!(matches!(
            snapshot(&paths, 9, dir.path())
                .err()
                .unwrap()
                .downcast::<TooLarge>()?,
            TooLarge(10, 9)
        ));
        let (group, _) = snapshot(&paths, 10, dir.path())?;
        assert_eq!(group.profile.size, Some(10));
        assert!(
            extract(
                Cursor::new(group.bytes.unwrap()),
                tempfile::tempdir()?.path(),
                &group.profile.hash,
                9
            )
            .is_err()
        );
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
            assert!(extract(Cursor::new(bytes), cache.path(), "", MAX_FILE).is_err());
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
