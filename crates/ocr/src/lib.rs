#![cfg(all(windows, feature = "native"))]
use std::ffi::{CStr, c_char, c_void};
use std::io;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
};
use winfinder_preview::PdfSession;

const ENGLISH: &[u8] = include_bytes!(concat!(env!("WINFINDER_OCR_MODELS"), "/eng.traineddata"));
const KOREAN: &[u8] = include_bytes!(concat!(env!("WINFINDER_OCR_MODELS"), "/kor.traineddata"));
const CHECK_INTERVAL: Duration = Duration::from_millis(100);

struct Job {
    pdf: Vec<u8>,
    pages: Vec<usize>,
    canceled: Arc<AtomicBool>,
    result: Sender<io::Result<String>>,
}

pub fn start(paused: Arc<AtomicBool>) -> winfinder_search::Ocr {
    let (tx, jobs) = mpsc::channel();
    std::thread::spawn(move || worker(jobs, &paused));
    Some(Arc::new(move |pdf, pages, running| {
        if !running() {
            return Err(canceled());
        }
        let (result, rx) = mpsc::channel();
        let flag = Arc::new(AtomicBool::new(false));
        tx.send(Job {
            pdf: pdf.to_vec(),
            pages: pages.to_vec(),
            canceled: flag.clone(),
            result,
        })
        .map_err(|_| io::Error::other("OCR 작업자를 시작할 수 없습니다"))?;
        loop {
            if !running() {
                flag.store(true, Ordering::Relaxed);
                return Err(canceled());
            }
            match rx.recv_timeout(CHECK_INTERVAL) {
                Ok(result) => return result,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(io::Error::other("OCR 작업자가 종료되었습니다"));
                }
            }
        }
    }))
}

fn worker(rx: Receiver<Job>, paused: &AtomicBool) {
    // The handle returned by GetCurrentThread is the calling thread's pseudo-handle.
    let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
    let mut engine = None;
    while let Ok(job) = rx.recv() {
        let result = (|| {
            wait_if_paused(paused, &job.canceled)?;
            if engine.is_none() {
                engine = Some(Engine::new()?);
            }
            let engine = engine.as_mut().unwrap();
            let document = PdfSession::from_bytes(job.pdf).map_err(io::Error::other)?;
            let mut output = String::new();
            for page in job.pages {
                wait_if_paused(paused, &job.canceled)?;
                let image = document.render_ocr_page(page).map_err(io::Error::other)?;
                let text = engine.read(&image)?;
                output.push_str(&text);
                output.push('\n');
            }
            Ok(output)
        })();
        let _ = job.result.send(result);
    }
}

fn wait_if_paused(paused: &AtomicBool, flag: &AtomicBool) -> io::Result<()> {
    while !flag.load(Ordering::Relaxed) {
        if !paused.load(Ordering::Relaxed) {
            return Ok(());
        }
        std::thread::sleep(CHECK_INTERVAL);
    }
    Err(canceled())
}

fn canceled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "OCR 작업 취소")
}

struct Engine(NonNull<c_void>);

impl Engine {
    fn new() -> io::Result<Self> {
        // Both model slices are embedded, immutable, and live for the duration of Init.
        let api = unsafe {
            winfinder_ocr_open(
                ENGLISH.as_ptr(),
                ENGLISH.len(),
                KOREAN.as_ptr(),
                KOREAN.len(),
            )
        };
        NonNull::new(api)
            .map(Self)
            .ok_or_else(|| io::Error::other("한·영 OCR 모델 초기화 실패"))
    }

    fn read(&mut self, image: &image::GrayImage) -> io::Result<String> {
        let width = i32::try_from(image.width()).map_err(io::Error::other)?;
        let height = i32::try_from(image.height()).map_err(io::Error::other)?;
        // GrayImage guarantees a tightly packed byte per pixel. The bridge copies the pixels
        // into Tesseract and returns an owned, NUL-terminated string or a null pointer.
        let output =
            unsafe { winfinder_ocr_read(self.0.as_ptr(), image.as_raw().as_ptr(), width, height) };
        let output = NonNull::new(output).ok_or_else(|| io::Error::other("PDF 페이지 OCR 실패"))?;
        let text = unsafe { CStr::from_ptr(output.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        unsafe { winfinder_ocr_free(output.as_ptr()) };
        Ok(text)
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        unsafe { winfinder_ocr_close(self.0.as_ptr()) };
    }
}

unsafe extern "C" {
    fn winfinder_ocr_open(
        english: *const u8,
        english_size: usize,
        korean: *const u8,
        korean_size: usize,
    ) -> *mut c_void;
    fn winfinder_ocr_read(
        api: *mut c_void,
        pixels: *const u8,
        width: i32,
        height: i32,
    ) -> *mut c_char;
    fn winfinder_ocr_free(text: *mut c_char);
    fn winfinder_ocr_close(api: *mut c_void);
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::{
        Document, Object, Stream,
        content::{Content, Operation},
        dictionary,
    };

    #[test]
    fn ocr_native_reads_hangul_and_english_from_image_only_pdf() {
        let pdf = image_pdf();
        let paused = Arc::new(AtomicBool::new(false));
        let recognize = start(paused).unwrap();
        let text = recognize(&pdf, &[0], &|| true).unwrap();
        let joined: String = text.chars().filter(|ch| !ch.is_whitespace()).collect();
        assert!(joined.contains("대한민국"), "recognized text: {text}");
        assert!(joined.contains("AMPLIFIER"), "recognized text: {text}");
    }

    fn image_pdf() -> Vec<u8> {
        const WIDTH: usize = 1400;
        const HEIGHT: usize = 480;
        let font = fontdue::Font::from_bytes(
            include_bytes!("../../../assets/fonts/Pretendard-Regular.otf") as &[u8],
            fontdue::FontSettings::default(),
        )
        .unwrap();
        let mut pixels = vec![255; WIDTH * HEIGHT];
        for (text, baseline) in [("HYUNDAI AMPLIFIER", 165), ("대한민국 서울", 330)] {
            let mut x = 95.0;
            for ch in text.chars() {
                let (metrics, glyph) = font.rasterize(ch, 86.0);
                let left = x as i32 + metrics.xmin;
                let top = baseline - metrics.height as i32 - metrics.ymin;
                for (row, alphas) in glyph.chunks(metrics.width.max(1)).enumerate() {
                    for (col, &alpha) in alphas.iter().enumerate() {
                        pixels[(top as usize + row) * WIDTH + left as usize + col] = 255 - alpha;
                    }
                }
                x += metrics.advance_width;
            }
        }
        let mut pdf = Document::with_version("1.7");
        let pages = pdf.new_object_id();
        let image = pdf.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject", "Subtype" => "Image", "Width" => WIDTH as i64,
                "Height" => HEIGHT as i64, "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8,
            },
            pixels,
        ));
        let draw = Content {
            operations: vec![
                Operation::new("q", vec![]),
                Operation::new(
                    "cm",
                    vec![
                        700.into(),
                        0.into(),
                        0.into(),
                        240.into(),
                        0.into(),
                        0.into(),
                    ],
                ),
                Operation::new("Do", vec![Object::Name(b"Im0".to_vec())]),
                Operation::new("Q", vec![]),
            ],
        };
        let stream = pdf.add_object(Stream::new(dictionary! {}, draw.encode().unwrap()));
        let page = pdf.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages, "Contents" => stream,
            "Resources" => dictionary! { "XObject" => dictionary! { "Im0" => image } },
        });
        pdf.objects.insert(
            pages,
            Object::Dictionary(dictionary! {
                "Type" => "Pages", "Kids" => vec![Object::Reference(page)], "Count" => 1,
                "MediaBox" => vec![0.into(), 0.into(), 700.into(), 240.into()],
            }),
        );
        let catalog = pdf.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
        pdf.trailer.set("Root", catalog);
        let mut bytes = Vec::new();
        pdf.save_to(&mut bytes).unwrap();
        bytes
    }
}
