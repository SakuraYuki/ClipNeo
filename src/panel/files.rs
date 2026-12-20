use gpui::{Image, ImageFormat};
use std::sync::{Arc, LazyLock};

macro_rules! icon {
    ($name:literal) => {{
        static IMAGE: LazyLock<Arc<Image>> = LazyLock::new(|| {
            Arc::new(Image::from_bytes(
                ImageFormat::Png,
                include_bytes!(concat!("files/", $name, ".png")).to_vec(),
            ))
        });
        IMAGE.clone()
    }};
}

// Classify copied files by extension, never text that looks like a path.
pub(super) fn file_icon(name: &str, group: bool) -> Arc<Image> {
    if group {
        return icon!("folder");
    }
    let suffix = name.trim().rsplit_once('.').map_or("", |(_, ext)| ext);
    match suffix.to_ascii_lowercase().as_str() {
        "png" | "jpg" | "jpeg" | "jpe" | "gif" | "webp" | "bmp" | "tif" | "tiff" | "svg"
        | "ico" | "avif" | "heic" | "heif" => icon!("image"),
        "mp3" | "wav" | "flac" | "m4a" | "aac" | "ogg" | "oga" | "wma" | "aiff" | "aif"
        | "opus" => icon!("audio"),
        "mp4" | "m4v" | "mov" | "avi" | "mkv" | "webm" | "wmv" | "flv" | "mpeg" | "mpg" | "3gp"
        | "ogv" => icon!("video"),
        "json" | "jsonc" | "xml" | "yaml" | "yml" | "toml" | "ini" | "conf" | "config" | "js"
        | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "py" | "cs" | "java" | "c" | "cc" | "cpp"
        | "cxx" | "h" | "hpp" | "go" | "rs" | "rb" | "php" | "swift" | "kt" | "kts" | "sh"
        | "bash" | "ps1" | "bat" | "cmd" | "sql" | "html" | "htm" | "css" | "scss" | "less"
        | "vue" | "svelte" | "ipynb" | "properties" | "env" | "gitignore" | "editorconfig"
        | "v" | "sv" | "vhd" | "vhdl" => icon!("code"),
        "bin" | "hex" | "gds" | "gdsii" | "oas" | "dwg" | "dxf" | "step" | "stp" | "iges"
        | "igs" | "stl" | "obj" | "fbx" | "gbr" | "gerber" | "pcb" | "sch" | "lef" | "def"
        | "sp" | "spi" | "cir" => icon!("engineering"),
        "xls" | "xlsx" | "xlsm" | "xlsb" | "xltm" | "xltx" | "csv" | "ods" => icon!("excel"),
        "doc" | "docx" | "docm" | "dot" | "dotx" | "odt" | "rtf" => icon!("word"),
        "ppt" | "pptx" | "pptm" | "pps" | "ppsx" | "odp" => icon!("powerpoint"),
        "pdf" => icon!("pdf"),
        "md" => icon!("md"),
        "txt" | "text" | "log" => icon!("txt"),
        "zip" | "7z" | "rar" | "tar" | "gz" | "bz2" | "xz" => icon!("zip"),
        _ => icon!("file"),
    }
}

#[test]
fn extensions_and_folder() {
    assert_eq!(
        file_icon("报告.XLSX", false).id,
        file_icon("a.csv", false).id
    );
    assert_ne!(
        file_icon("报告.XLSX", false).id,
        file_icon("a.pdf", false).id
    );
    assert_ne!(file_icon("a.pdf", true).id, file_icon("a.pdf", false).id);
    assert_eq!(
        file_icon("README", false).id,
        file_icon("a.unknown", false).id
    );
}
