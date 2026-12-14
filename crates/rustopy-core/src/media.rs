//! Media classification: drives icons and progress-bar colours in the UI.

use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MediaKind {
    Image,
    Audio,
    Video,
    Document,
    Archive,
    Code,
    Folder,
    #[default]
    Other,
}

const IMAGE: &[&str] = &[
    "jpg", "jpeg", "png", "gif", "bmp", "webp", "tif", "tiff", "heic", "heif", "avif", "svg",
    "ico", "raw", "cr2", "nef", "arw", "dng", "psd",
];
const AUDIO: &[&str] = &[
    "mp3", "wav", "flac", "aac", "ogg", "opus", "m4a", "wma", "aiff", "mid", "midi",
];
const VIDEO: &[&str] = &[
    "mp4", "mkv", "avi", "mov", "wmv", "flv", "webm", "m4v", "mpg", "mpeg", "ts", "3gp",
];
const DOCUMENT: &[&str] = &[
    "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "txt", "md", "rtf", "odt", "ods", "odp",
    "csv", "epub", "mobi",
];
const ARCHIVE: &[&str] = &[
    "zip", "rar", "7z", "tar", "gz", "bz2", "xz", "zst", "iso", "img", "cab", "msi",
];
const CODE: &[&str] = &[
    "rs", "py", "js", "jsx", "tsx", "html", "css", "json", "toml", "yaml", "yml", "xml", "c",
    "h", "cpp", "hpp", "cs", "java", "kt", "go", "sh", "ps1", "bat", "sql", "swift", "php",
    "slint",
];

impl MediaKind {
    /// Classify by file extension (case-insensitive). Unknown → `Other`.
    pub fn from_path(path: &Path) -> Self {
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            return MediaKind::Other;
        };
        let ext = ext.to_ascii_lowercase();
        let ext = ext.as_str();
        if IMAGE.contains(&ext) {
            MediaKind::Image
        } else if AUDIO.contains(&ext) {
            MediaKind::Audio
        } else if VIDEO.contains(&ext) {
            MediaKind::Video
        } else if DOCUMENT.contains(&ext) {
            MediaKind::Document
        } else if ARCHIVE.contains(&ext) {
            MediaKind::Archive
        } else if CODE.contains(&ext) {
            MediaKind::Code
        } else {
            MediaKind::Other
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            MediaKind::Image => "Image",
            MediaKind::Audio => "Audio",
            MediaKind::Video => "Video",
            MediaKind::Document => "Document",
            MediaKind::Archive => "Archive",
            MediaKind::Code => "Code",
            MediaKind::Folder => "Folder",
            MediaKind::Other => "File",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn classifies_common_extensions() {
        assert_eq!(MediaKind::from_path(Path::new("a/b/landscape_001.JPG")), MediaKind::Image);
        assert_eq!(MediaKind::from_path(Path::new("ambient-music.mp3")), MediaKind::Audio);
        assert_eq!(MediaKind::from_path(Path::new("clip.mkv")), MediaKind::Video);
        assert_eq!(MediaKind::from_path(Path::new("document.pdf")), MediaKind::Document);
        assert_eq!(MediaKind::from_path(Path::new("backup.7z")), MediaKind::Archive);
        assert_eq!(MediaKind::from_path(Path::new("main.rs")), MediaKind::Code);
    }

    #[test]
    fn unknown_or_missing_extension_is_other() {
        assert_eq!(MediaKind::from_path(Path::new("README")), MediaKind::Other);
        assert_eq!(MediaKind::from_path(Path::new("weird.xyz123")), MediaKind::Other);
    }
}
