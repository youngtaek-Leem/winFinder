use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::OnceLock;

pub mod blf;
pub mod filter;
pub mod large_text;

pub const MAX_TEXT_BYTES: u64 = 4 * 1024 * 1024;
pub const LARGE_TEXT_THRESHOLD: u64 = MAX_TEXT_BYTES;
pub const MAX_IMAGE_DIMENSION: u32 = 1600;
pub const MAX_PDF_WIDTH: f32 = 1400.0;

#[derive(Clone, Debug)]
pub enum Preview {
    Text {
        text: String,
        truncated: bool,
        encoding: String,
    },
    LargeText {
        size: u64,
    },
    Markdown(String),
    CanLog {
        size: u64,
    },
    Image {
        rgba: Vec<u8>,
        width: u32,
        height: u32,
    },
    Pdf {
        rgba: Vec<u8>,
        width: u32,
        height: u32,
        pages: usize,
        page: usize,
    },
    Audio {
        info: String,
    },
    Video {
        info: String,
    },
    Info {
        kind: String,
        info: String,
    },
    Hex {
        text: String,
        truncated: bool,
    },
    LargeHex {
        size: u64,
    },
    Error(String),
}

pub fn load_as_text(path: &Path) -> Preview {
    if std::fs::metadata(path).is_ok_and(|metadata| metadata.len() > LARGE_TEXT_THRESHOLD) {
        return Preview::LargeText {
            size: std::fs::metadata(path).map_or(0, |metadata| metadata.len()),
        };
    }
    match load_text(path) {
        Ok((text, truncated, encoding)) => Preview::Text {
            text,
            truncated,
            encoding,
        },
        Err(err) => Preview::Error(err),
    }
}

pub fn load_as_hex(path: &Path) -> Preview {
    const MAX_HEX_BYTES: u64 = 64 * 1024;
    let result = (|| -> Result<Preview, String> {
        let metadata = std::fs::metadata(path).map_err(|err| err.to_string())?;
        if metadata.len() > MAX_HEX_BYTES {
            return Ok(Preview::LargeHex {
                size: metadata.len(),
            });
        }
        let mut bytes = Vec::new();
        File::open(path)
            .map_err(|err| err.to_string())?
            .take(MAX_HEX_BYTES)
            .read_to_end(&mut bytes)
            .map_err(|err| err.to_string())?;
        let mut text = format_hex_rows(0, &bytes).join("\n");
        if !bytes.is_empty() {
            text.push('\n');
        }
        Ok(Preview::Hex {
            text,
            truncated: false,
        })
    })();
    result.unwrap_or_else(Preview::Error)
}

pub fn format_hex_rows(first_offset: u64, bytes: &[u8]) -> Vec<String> {
    bytes
        .chunks(16)
        .enumerate()
        .map(|(row, chunk)| {
            use std::fmt::Write;
            let mut text = String::with_capacity(80);
            let _ = write!(text, "{:08X}  ", first_offset + row as u64 * 16);
            for index in 0..16 {
                if let Some(byte) = chunk.get(index) {
                    let _ = write!(text, "{byte:02X} ");
                } else {
                    text.push_str("   ");
                }
                if index == 7 {
                    text.push(' ');
                }
            }
            text.push_str(" | ");
            for byte in chunk {
                text.push(if (0x20..=0x7e).contains(byte) {
                    char::from(*byte)
                } else {
                    '.'
                });
            }
            text
        })
        .collect()
}

pub fn load_thumbnail(path: &Path, max: u32) -> Option<(Vec<u8>, u32, u32)> {
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_lowercase();
    if !matches!(
        extension.as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "tif" | "tiff" | "ico" | "avif"
    ) {
        return None;
    }
    let reader = image::ImageReader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()?;
    let image = reader.decode().ok()?.thumbnail(max, max);
    let rgba = image.to_rgba8();
    let (width, height) = rgba.dimensions();
    Some((rgba.into_raw(), width, height))
}

pub fn load(path: &Path) -> Preview {
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_lowercase();

    match extension.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "tif" | "tiff" | "ico" | "avif" => {
            load_image(path)
        }
        "md" | "markdown" | "mdx" if is_large_text(path) => Preview::LargeText {
            size: std::fs::metadata(path).map_or(0, |metadata| metadata.len()),
        },
        "md" | "markdown" | "mdx" => match load_text(path) {
            Ok((text, truncated, encoding)) => {
                if truncated {
                    Preview::Text {
                        text,
                        truncated,
                        encoding,
                    }
                } else {
                    Preview::Markdown(text)
                }
            }
            Err(err) => Preview::Error(err),
        },
        "bin" | "dll" | "exe" => load_as_hex(path),
        "blf" => match std::fs::metadata(path) {
            Ok(metadata) => Preview::CanLog {
                size: metadata.len(),
            },
            Err(err) => Preview::Error(format!("BLF 파일을 읽을 수 없습니다: {err}")),
        },
        "txt" | "log" | "json" | "toml" | "yaml" | "yml" | "xml" | "csv" | "tsv" | "rs" | "py"
        | "js" | "ts" | "tsx" | "jsx" | "c" | "h" | "cpp" | "hpp" | "cs" | "java" | "go" | "rb"
        | "php" | "sh" | "bat" | "ps1" | "ini" | "cfg" | "conf" | "sql" | "css" | "html"
        | "htm" | "asc" | "d" | "hex"
            if is_large_text(path) =>
        {
            Preview::LargeText {
                size: std::fs::metadata(path).map_or(0, |metadata| metadata.len()),
            }
        }
        "txt" | "log" | "json" | "toml" | "yaml" | "yml" | "xml" | "csv" | "tsv" | "rs" | "py"
        | "js" | "ts" | "tsx" | "jsx" | "c" | "h" | "cpp" | "hpp" | "cs" | "java" | "go" | "rb"
        | "php" | "sh" | "bat" | "ps1" | "ini" | "cfg" | "conf" | "sql" | "css" | "html"
        | "htm" | "asc" | "d" | "hex" => match load_text(path) {
            Ok((text, truncated, encoding)) => Preview::Text {
                text,
                truncated,
                encoding,
            },
            Err(err) => Preview::Error(err),
        },
        "pdf" => load_pdf_page(path, 0),
        "mp3" | "wav" | "flac" | "ogg" | "m4a" | "aac" | "opus" | "wma" => Preview::Audio {
            info: file_info(path),
        },
        "mp4" | "mkv" | "mov" | "avi" | "webm" | "wmv" | "m4v" | "mpg" | "mpeg" => Preview::Video {
            info: format!(
                "{}\n\nWindows Media Foundation 재생 지원 예정",
                file_info(path)
            ),
        },
        _ => Preview::Info {
            kind: if extension.is_empty() {
                "File".to_string()
            } else {
                extension.to_uppercase()
            },
            info: file_info(path),
        },
    }
}

fn is_large_text(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|metadata| metadata.len() > LARGE_TEXT_THRESHOLD)
}

fn load_text(path: &Path) -> Result<(String, bool, String), String> {
    let metadata = std::fs::metadata(path).map_err(|err| err.to_string())?;
    let truncated = metadata.len() > MAX_TEXT_BYTES;
    let mut file = File::open(path).map_err(|err| err.to_string())?;
    let mut bytes = Vec::with_capacity(metadata.len().min(MAX_TEXT_BYTES) as usize);
    file.by_ref()
        .take(MAX_TEXT_BYTES)
        .read_to_end(&mut bytes)
        .map_err(|err| err.to_string())?;

    if let Ok(text) = String::from_utf8(bytes.clone()) {
        return Ok((text, truncated, "UTF-8".to_string()));
    }

    let mut detector = chardetng::EncodingDetector::new(chardetng::Iso2022JpDetection::Deny);
    detector.feed(&bytes, true);
    let encoding = detector.guess(None, chardetng::Utf8Detection::Allow);
    let (text, _, _) = encoding.decode(&bytes);
    Ok((text.into_owned(), truncated, encoding.name().to_string()))
}

fn load_image(path: &Path) -> Preview {
    let reader = match image::ImageReader::open(path) {
        Ok(reader) => reader,
        Err(err) => return Preview::Error(err.to_string()),
    };
    let reader = match reader.with_guessed_format() {
        Ok(reader) => reader,
        Err(err) => return Preview::Error(err.to_string()),
    };
    let image = match reader.decode() {
        Ok(image) => image,
        Err(err) => return Preview::Error(err.to_string()),
    };
    let image = image.thumbnail(MAX_IMAGE_DIMENSION, MAX_IMAGE_DIMENSION);
    let rgba = image.to_rgba8();
    let (width, height) = rgba.dimensions();
    Preview::Image {
        rgba: rgba.into_raw(),
        width,
        height,
    }
}

pub struct PdfSession {
    document: pdfium_render::prelude::PdfDocument<'static>,
}

impl PdfSession {
    pub fn open(path: &Path) -> Result<Self, String> {
        let document = Self::pdfium()?
            .load_pdf_from_file(path, None)
            .map_err(|err| format!("PDF 열기 실패: {err}"))?;
        Self::from_document(document)
    }

    #[cfg(feature = "static-pdfium")]
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, String> {
        let document = Self::pdfium()?
            .load_pdf_from_byte_vec(bytes, None)
            .map_err(|err| format!("PDF 열기 실패: {err}"))?;
        Self::from_document(document)
    }

    fn pdfium() -> Result<&'static pdfium_render::prelude::Pdfium, String> {
        use pdfium_render::prelude::Pdfium;
        static PDFIUM: OnceLock<Result<pdfium_render::prelude::Pdfium, String>> = OnceLock::new();
        PDFIUM
            .get_or_init(|| {
                #[cfg(feature = "static-pdfium")]
                let bindings = Pdfium::bind_to_statically_linked_library();
                #[cfg(not(feature = "static-pdfium"))]
                let bindings = Self::bind_dynamic_pdfium();
                bindings
                    .map(Pdfium::new)
                    .map_err(|err| format!("pdfium 로드 실패: {err}"))
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    #[cfg(not(feature = "static-pdfium"))]
    fn bind_dynamic_pdfium() -> Result<
        Box<dyn pdfium_render::prelude::PdfiumLibraryBindings>,
        pdfium_render::prelude::PdfiumError,
    > {
        use pdfium_render::prelude::Pdfium;
        use std::path::PathBuf;

        let platform = || {
            let os = match std::env::consts::OS {
                "macos" => "mac",
                "windows" => "win",
                other => other,
            };
            let arch = match std::env::consts::ARCH {
                "aarch64" => "arm64",
                "x86_64" => "x64",
                other => other,
            };
            format!("{os}-{arch}")
        };
        let library = Pdfium::pdfium_platform_library_name();
        let mut candidates: Vec<PathBuf> = Vec::new();

        if let Some(value) = std::env::var_os("WINFINDER_PDFIUM") {
            let path = PathBuf::from(value);
            if path.is_dir() {
                candidates.push(path.join(&library));
            } else {
                candidates.push(path);
            }
        }

        if let Ok(exe) = std::env::current_exe()
            && let Some(dir) = exe.parent()
        {
            let assets = dir.join("assets").join("pdfium").join(platform());
            candidates.push(dir.join(&library));
            candidates.push(assets.join(&library));
            candidates.push(dir.join("..").join("Frameworks").join(&library));
            candidates.push(dir.join("..").join("Resources").join(&library));
        }

        candidates.push(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../assets/pdfium")
                .join(platform())
                .join(&library),
        );

        if let Ok(dir) = std::env::current_dir() {
            candidates.push(dir.join(&library));
            candidates.push(
                dir.join("assets")
                    .join("pdfium")
                    .join(platform())
                    .join(&library),
            );
        }

        let mut last_error = None;
        for candidate in &candidates {
            if candidate.is_file() {
                match Pdfium::bind_to_library(candidate) {
                    Ok(bindings) => return Ok(bindings),
                    Err(err) => last_error = Some(err),
                }
            }
        }
        match Pdfium::bind_to_system_library() {
            Ok(bindings) => Ok(bindings),
            Err(err) => Err(last_error.unwrap_or(err)),
        }
    }

    fn from_document(
        document: pdfium_render::prelude::PdfDocument<'static>,
    ) -> Result<Self, String> {
        if document.pages().is_empty() {
            return Err("빈 PDF 문서입니다".to_string());
        }
        Ok(Self { document })
    }

    pub fn page_count(&self) -> usize {
        self.document.pages().len() as usize
    }

    pub fn page_size(&self, index: usize) -> Result<(f32, f32), String> {
        if index >= self.page_count() {
            return Err("PDF 페이지 범위를 벗어났습니다".to_string());
        }
        let page = self
            .document
            .pages()
            .get(index as i32)
            .map_err(|err| err.to_string())?;
        let (width, height) = (page.width().value, page.height().value);
        if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
            return Err(format!("잘못된 PDF 페이지 크기: {}", index + 1));
        }
        Ok((width, height))
    }

    pub fn page_sizes(&self) -> Result<Vec<(f32, f32)>, String> {
        (0..self.page_count())
            .map(|index| self.page_size(index))
            .collect()
    }

    pub fn render_page(&self, page_index: usize) -> Result<Preview, String> {
        let pages = self.document.pages().len() as usize;
        if page_index >= pages {
            return Err(format!(
                "PDF 페이지 범위를 벗어났습니다: {} / {pages}",
                page_index + 1
            ));
        }
        let rgba = self
            .render_image(page_index, MAX_PDF_WIDTH as i32)?
            .to_rgba8();
        let (width, height) = rgba.dimensions();
        Ok(Preview::Pdf {
            rgba: rgba.into_raw(),
            width,
            height,
            pages,
            page: page_index,
        })
    }

    #[cfg(feature = "static-pdfium")]
    pub fn render_ocr_page(&self, page_index: usize) -> Result<image::GrayImage, String> {
        self.render_image(page_index, 2200)
            .map(|image| image.to_luma8())
    }

    fn render_image(
        &self,
        page_index: usize,
        target_width: i32,
    ) -> Result<image::DynamicImage, String> {
        let page = self
            .document
            .pages()
            .get(page_index as i32)
            .map_err(|err| err.to_string())?;
        let config = pdfium_render::prelude::PdfRenderConfig::new()
            .set_target_width(target_width)
            .set_maximum_height(2800);
        page.render_with_config(&config)
            .map_err(|err| err.to_string())?
            .as_image()
            .map_err(|err| err.to_string())
    }
}

pub fn load_pdf_page(path: &Path, page_index: usize) -> Preview {
    PdfSession::open(path)
        .and_then(|session| session.render_page(page_index))
        .unwrap_or_else(Preview::Error)
}

fn file_info(path: &Path) -> String {
    let metadata = std::fs::metadata(path);
    let size = metadata
        .as_ref()
        .map(|m| format_size(m.len()))
        .unwrap_or_else(|_| "-".to_string());
    format!("{}\n{}", path.display(), size)
}

pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_sizes() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(1024), "1.0 KB");
        assert_eq!(format_size(1024 * 1024), "1.0 MB");
    }

    #[test]
    fn large_text_files_use_the_indexed_preview_path() {
        let path = std::env::temp_dir().join(format!(
            "winfinder-large-preview-{}.txt",
            std::process::id()
        ));
        std::fs::write(&path, vec![b'x'; MAX_TEXT_BYTES as usize + 1]).unwrap();
        assert!(matches!(load(&path), Preview::LargeText { .. }));
        assert!(matches!(load_as_text(&path), Preview::LargeText { .. }));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn hex_rows_keep_offsets_and_ascii_column_for_partial_rows() {
        let rows = format_hex_rows(0x10, &[0x41, 0x20, 0xff]);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].starts_with("00000010  41 20 FF"));
        assert!(rows[0].ends_with("| A ."));
    }

    #[test]
    fn large_hex_files_use_the_offset_reader_path() {
        let path =
            std::env::temp_dir().join(format!("winfinder-large-hex-{}.bin", std::process::id()));
        std::fs::write(&path, vec![0x5a; 64 * 1024 + 1]).unwrap();
        assert!(matches!(load_as_hex(&path), Preview::LargeHex { .. }));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn automatic_preview_routes_requested_extensions() {
        let base =
            std::env::temp_dir().join(format!("winfinder-auto-preview-{}", std::process::id()));
        for extension in ["asc", "d", "hex"] {
            let path = base.with_extension(extension);
            std::fs::write(&path, b"text sample").unwrap();
            assert!(matches!(load(&path), Preview::Text { .. }), "{extension}");
            let _ = std::fs::remove_file(path);
        }
        for extension in ["bin", "dll", "exe"] {
            let path = base.with_extension(extension);
            std::fs::write(&path, [0x41, 0x42, 0x43]).unwrap();
            assert!(matches!(load(&path), Preview::Hex { .. }), "{extension}");
            let _ = std::fs::remove_file(path);
        }
    }

    #[test]
    fn pdf_preview_can_be_opened_repeatedly() {
        let Some(path) = std::env::var_os("WINFINDER_TEST_PDF") else {
            return;
        };
        for _ in 0..3 {
            let preview = load_pdf_page(Path::new(&path), 0);
            assert!(matches!(preview, Preview::Pdf { .. }), "{preview:?}");
        }
    }
    #[test]
    fn pdf_can_render_distinct_pages_and_reject_out_of_range() {
        let Some(path) = std::env::var_os("WINFINDER_TEST_MULTIPAGE_PDF") else {
            return;
        };
        let path = Path::new(&path);
        let session = PdfSession::open(path).expect("open multipage PDF");
        let sizes = session.page_sizes().expect("read page sizes");
        assert_eq!(sizes.len(), 2);
        let first = session.render_page(0).expect("render first page");
        let second = session.render_page(1).expect("render second page");
        match (first, second) {
            (
                Preview::Pdf {
                    page: 0,
                    pages: a,
                    rgba: first,
                    ..
                },
                Preview::Pdf {
                    page: 1,
                    pages: b,
                    rgba: second,
                    ..
                },
            ) => {
                assert_eq!((a, b), (2, 2));
                assert_ne!(first, second);
            }
            result => panic!("unexpected pages: {result:?}"),
        }
        assert!(matches!(load_pdf_page(path, 2), Preview::Error(_)));
    }
}
