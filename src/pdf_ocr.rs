//! Hybrid PDF-to-Markdown pipeline combining `pdf-inspector` native extraction
//! with hardware-adaptive `PP-OCRv6` (`oar-ocr` + ONNX Runtime + SIMD).
//!
//! Features:
//! - Fast native text/table/heading extraction for digital PDF pages via `pdf-inspector`.
//! - Selective page-level OCR routing: only pages that actually require OCR (e.g. page 1 of 217)
//!   are rasterized and passed through PP-OCRv6.
//! - Multi-backend PDF page rasterizer:
//!   1. `PdfiumRenderer` (when `libpdfium` is available)
//!   2. macOS native `CoreGraphics` (`CGPDFDocument` + `CGBitmapContext` + NEON SIMD RGBA->RGB)
//!   3. Pure-Rust `lopdf` embedded image XObject extractor (`/DCTDecode`, `/FlateDecode`)
//! - Hardware-tuned PP-OCRv6 ONNX Runtime engine (CoreML / CUDA / OpenVINO / Level-3 SIMD CPU).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use anyhow::{Context, Result, anyhow, bail};
use clap::ValueEnum;
use image::RgbImage;
use oar_ocr::core::config::onnx::OrtSessionConfig;
use oar_ocr::domain::tasks::TextDetectionConfig;
use oar_ocr::oarocr::{EdgeProcessor, TextCroppingProcessor};
use oar_ocr::predictors::{TextDetectionPredictor, TextRecognitionPredictor};
use oar_ocr::processors::{BoundingBox, LimitType};
use pdf_inspector::vision::{
     FusedPageMarkdown, HttpModelDownloader, ImagePoint, ImageQuad, ModelArtifactKind,
    ModelDownloadPolicy, ModelIdentity, ModelPaths, ModelStore, OcrEngine, OcrFusionOptions,
    OcrMode, OcrOptions, OcrPage, OcrSpan, PageContentSource, PageRenderer, PageTransform,
    PdfiumRenderer, RenderOptions, RenderPixelFormat, RenderedPage, fuse_ocr_pages,
    route_ocr_pages, run_ocr_pages, PP_OCR_V6_SMALL,
};
use pdf_inspector::{MarkdownOptions, PageMarkdown};

use crate::hardware::{
    HardwareOptimizationPlan, has_meaningful_foreground_ink_simd, rgba_to_rgb_simd,
};

/// CLI-selectable OCR mode for PDF files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Default)]
pub enum CliOcrMode {
    /// Automatically run PP-OCRv6 on scanned/image PDF pages that need OCR
    #[default]
    Auto,
    /// Force PP-OCRv6 across all pages of PDF files
    Force,
    /// Disable OCR (extract available native text pages; skip image-only pages)
    Off,
}

impl From<CliOcrMode> for OcrMode {
    fn from(mode: CliOcrMode) -> Self {
        match mode {
            CliOcrMode::Auto => OcrMode::Auto,
            CliOcrMode::Force => OcrMode::Force,
            CliOcrMode::Off => OcrMode::Off,
        }
    }
}

/// Statistics and provenance returned by the hybrid PDF conversion pipeline.
#[derive(Debug, Clone)]
pub struct PdfConversionReport {
    pub markdown: String,
    pub page_count: u32,
    pub pages_needing_ocr: Vec<u32>,
    pub pages_routed_to_ocr: Vec<u32>,
    pub renderer_backend: String,
    pub ocr_execution_provider: String,
    pub total_time_ms: u64,
    pub render_time_ms: u64,
    pub ocr_time_ms: u64,
}

// ============================================================================
// 1. Multi-Backend Page Renderer (PDFium -> macOS CoreGraphics -> Pure-Rust lopdf)
// ============================================================================

pub struct AdaptivePdfRenderer {
    pdfium: Option<PdfiumRenderer>,
}

impl AdaptivePdfRenderer {
    pub fn new() -> Self {
        let pdfium = PdfiumRenderer::load().ok();
        Self { pdfium }
    }

    pub fn backend_name(&self) -> &'static str {
        if self.pdfium.is_some() {
            "PDFium (Native C-Library)"
        } else if cfg!(target_os = "macos") {
            "Apple CoreGraphics / Quartz2D + NEON SIMD"
        } else {
            "Pure-Rust lopdf XObject-Extractor"
        }
    }
}

#[derive(Debug)]
pub struct AdaptiveRenderError(String);

impl std::fmt::Display for AdaptiveRenderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PDF-Renderer Fehler: {}", self.0)
    }
}

impl std::error::Error for AdaptiveRenderError {}

impl PageRenderer for AdaptivePdfRenderer {
    type Error = AdaptiveRenderError;

    fn render_pages(
        &self,
        pdf_bytes: &[u8],
        pages: &[u32],
        password: Option<&str>,
        options: &RenderOptions,
    ) -> std::result::Result<Vec<RenderedPage>, Self::Error> {
        // 1. Use PDFium if loaded
        if let Some(pdfium) = &self.pdfium {
            if let Ok(rendered) = pdfium.render_pages(pdf_bytes, pages, password, options) {
                return Ok(rendered);
            }
        }

        // 2. On macOS, use built-in CoreGraphics (Quartz2D) + SIMD RGBA->RGB conversion
        #[cfg(target_os = "macos")]
        {
            if let Ok(rendered) =
                macos_coregraphics::render_pages_coregraphics(pdf_bytes, pages, options.dpi)
            {
                return Ok(rendered);
            }
        }

        // 3. Cross-platform Pure-Rust fallback: extract embedded images per page via lopdf
        render_pages_via_lopdf_images(pdf_bytes, pages, options.dpi)
            .map_err(|e| AdaptiveRenderError(e.to_string()))
    }
}

/// macOS native PDF page rasterizer using `/System/Library/Frameworks/CoreGraphics.framework`
/// and SIMD RGBA8 -> RGB8 conversion (`rgba_to_rgb_simd`).
#[cfg(target_os = "macos")]
mod macos_coregraphics {
    use super::*;
    use std::ffi::c_void;
    use std::ptr;

    #[repr(C)]
    #[derive(Copy, Clone, Debug)]
    struct CGPoint {
        x: f64,
        y: f64,
    }

    #[repr(C)]
    #[derive(Copy, Clone, Debug)]
    struct CGSize {
        width: f64,
        height: f64,
    }

    #[repr(C)]
    #[derive(Copy, Clone, Debug)]
    struct CGRect {
        origin: CGPoint,
        size: CGSize,
    }

    type CGDataProviderRef = *mut c_void;
    type CGPDFDocumentRef = *mut c_void;
    type CGPDFPageRef = *mut c_void;
    type CGColorSpaceRef = *mut c_void;
    type CGContextRef = *mut c_void;

    const K_CG_PDF_MEDIA_BOX: i32 = 0;
    // kCGImageAlphaPremultipliedLast | kCGBitmapByteOrder32Big (RGBA8)
    const K_CG_IMAGE_ALPHA_PREMULTIPLIED_LAST: u32 = 1;
    const K_CG_BITMAP_BYTE_ORDER_32_BIG: u32 = 4 << 12;

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGDataProviderCreateWithData(
            info: *mut c_void,
            data: *const c_void,
            size: usize,
            release_data: Option<unsafe extern "C" fn(*mut c_void, *const c_void, usize)>,
        ) -> CGDataProviderRef;
        fn CGDataProviderRelease(provider: CGDataProviderRef);

        fn CGPDFDocumentCreateWithProvider(provider: CGDataProviderRef) -> CGPDFDocumentRef;
        fn CGPDFDocumentRelease(doc: CGPDFDocumentRef);
        fn CGPDFDocumentGetNumberOfPages(doc: CGPDFDocumentRef) -> usize;
        fn CGPDFDocumentGetPage(doc: CGPDFDocumentRef, page_number: usize) -> CGPDFPageRef;

        fn CGPDFPageGetBoxRect(page: CGPDFPageRef, box_type: i32) -> CGRect;

        fn CGColorSpaceCreateDeviceRGB() -> CGColorSpaceRef;
        fn CGColorSpaceRelease(cs: CGColorSpaceRef);

        fn CGBitmapContextCreate(
            data: *mut c_void,
            width: usize,
            height: usize,
            bits_per_component: usize,
            bytes_per_row: usize,
            space: CGColorSpaceRef,
            bitmap_info: u32,
        ) -> CGContextRef;
        fn CGContextRelease(c: CGContextRef);

        fn CGContextSetRGBFillColor(c: CGContextRef, r: f64, g: f64, b: f64, a: f64);
        fn CGContextFillRect(c: CGContextRef, rect: CGRect);
        fn CGContextSaveGState(c: CGContextRef);
        fn CGContextRestoreGState(c: CGContextRef);
        fn CGContextScaleCTM(c: CGContextRef, sx: f64, sy: f64);
        fn CGContextTranslateCTM(c: CGContextRef, tx: f64, ty: f64);
        fn CGContextDrawPDFPage(c: CGContextRef, page: CGPDFPageRef);
    }

    pub fn render_pages_coregraphics(
        pdf_bytes: &[u8],
        pages: &[u32],
        dpi: f32,
    ) -> Result<Vec<RenderedPage>> {
        let scale = (dpi.max(72.0) as f64) / 72.0;

        // SAFETY: `pdf_bytes` outlives `provider` and `doc` within this function scope.
        unsafe {
            let provider = CGDataProviderCreateWithData(
                ptr::null_mut(),
                pdf_bytes.as_ptr() as *const c_void,
                pdf_bytes.len(),
                None,
            );
            if provider.is_null() {
                bail!("CGDataProviderCreateWithData failed");
            }

            let doc = CGPDFDocumentCreateWithProvider(provider);
            CGDataProviderRelease(provider);
            if doc.is_null() {
                bail!("CGPDFDocumentCreateWithProvider failed");
            }

            let total_pages = CGPDFDocumentGetNumberOfPages(doc);
            let color_space = CGColorSpaceCreateDeviceRGB();
            if color_space.is_null() {
                CGPDFDocumentRelease(doc);
                bail!("CGColorSpaceCreateDeviceRGB failed");
            }

            let mut out = Vec::with_capacity(pages.len());

            for &page_num in pages {
                if page_num == 0 || (page_num as usize) > total_pages {
                    CGColorSpaceRelease(color_space);
                    CGPDFDocumentRelease(doc);
                    bail!("Page {page_num} out of bounds (total {total_pages})");
                }

                let page = CGPDFDocumentGetPage(doc, page_num as usize);
                if page.is_null() {
                    CGColorSpaceRelease(color_space);
                    CGPDFDocumentRelease(doc);
                    bail!("CGPDFDocumentGetPage({page_num}) returned null");
                }

                let media_box = CGPDFPageGetBoxRect(page, K_CG_PDF_MEDIA_BOX);
                let page_w_pt = media_box.size.width.max(1.0);
                let page_h_pt = media_box.size.height.max(1.0);

                let width_px = ((page_w_pt * scale).round() as u32).max(1);
                let height_px = ((page_h_pt * scale).round() as u32).max(1);
                let stride_rgba = (width_px as usize) * 4;
                let mut rgba_buf = vec![255u8; stride_rgba * (height_px as usize)];

                let ctx = CGBitmapContextCreate(
                    rgba_buf.as_mut_ptr() as *mut c_void,
                    width_px as usize,
                    height_px as usize,
                    8,
                    stride_rgba,
                    color_space,
                    K_CG_IMAGE_ALPHA_PREMULTIPLIED_LAST | K_CG_BITMAP_BYTE_ORDER_32_BIG,
                );
                if ctx.is_null() {
                    CGColorSpaceRelease(color_space);
                    CGPDFDocumentRelease(doc);
                    bail!("CGBitmapContextCreate failed for page {page_num}");
                }

                // Fill white background
                CGContextSetRGBFillColor(ctx, 1.0, 1.0, 1.0, 1.0);
                CGContextFillRect(
                    ctx,
                    CGRect {
                        origin: CGPoint { x: 0.0, y: 0.0 },
                        size: CGSize {
                            width: width_px as f64,
                            height: height_px as f64,
                        },
                    },
                );

                // Scale from PDF points to target DPI pixels
                CGContextSaveGState(ctx);
                CGContextScaleCTM(ctx, scale, scale);
                CGContextTranslateCTM(ctx, -media_box.origin.x, -media_box.origin.y);
                CGContextDrawPDFPage(ctx, page);
                CGContextRestoreGState(ctx);
                CGContextRelease(ctx);

                // Convert RGBA8 -> RGB8 using our hardware SIMD kernel (NEON / SSSE3)
                let rgb_pixels = rgba_to_rgb_simd(&rgba_buf, width_px, height_px, stride_rgba);
                let rgb_stride = (width_px as usize) * 3;

                let transform = PageTransform::from_corners(
                    width_px,
                    height_px,
                    (media_box.origin.x, media_box.origin.y + page_h_pt),
                    (
                        media_box.origin.x + page_w_pt,
                        media_box.origin.y + page_h_pt,
                    ),
                    (media_box.origin.x, media_box.origin.y),
                )
                .ok_or_else(|| anyhow!("Invalid PageTransform for page {page_num}"))?;

                let rendered = RenderedPage::new(
                    page_num,
                    page_w_pt as f32,
                    page_h_pt as f32,
                    width_px,
                    height_px,
                    rgb_stride,
                    RenderPixelFormat::Rgb8,
                    rgb_pixels,
                    transform,
                )?;
                out.push(rendered);
            }

            CGColorSpaceRelease(color_space);
            CGPDFDocumentRelease(doc);
            Ok(out)
        }
    }
}

/// Pure-Rust fallback page renderer that extracts embedded `/Subtype /Image` XObjects
/// from a PDF page via `lopdf` + `image`.
fn render_pages_via_lopdf_images(
    pdf_bytes: &[u8],
    pages: &[u32],
    _dpi: f32,
) -> Result<Vec<RenderedPage>> {
    let doc = lopdf::Document::load_mem(pdf_bytes)
        .context("Konnte PDF nicht mit lopdf für Bild-Extraktion laden")?;
    let page_map = doc.get_pages();
    let mut rendered_pages = Vec::with_capacity(pages.len());

    for &page_num in pages {
        let Some(&page_id) = page_map.get(&page_num) else {
            bail!("Seite {page_num} existiert nicht im PDF");
        };

        let mut best_rgb: Option<RgbImage> = None;

        // Inspect page XObjects for the largest embedded raster image
        if let Ok((Some(resources), _)) = doc.get_page_resources(page_id)
            && let Ok(xobjects) = resources.get(b"XObject")
        {
            let xobj_dict = match xobjects {
                lopdf::Object::Reference(id) => doc.get_dictionary(*id).ok(),
                lopdf::Object::Dictionary(d) => Some(d),
                _ => None,
            };

            if let Some(dict) = xobj_dict {
                for (_name, obj) in dict.iter() {
                    let Some(id) = obj.as_reference().ok() else {
                        continue;
                    };
                    let Ok(lopdf::Object::Stream(stream)) = doc.get_object(id) else {
                        continue;
                    };
                    let is_image = stream
                        .dict
                        .get(b"Subtype")
                        .ok()
                        .and_then(|o| o.as_name().ok())
                        .is_some_and(|n| n == b"Image");
                    if !is_image {
                        continue;
                    }

                    // Try decoding as JPEG/PNG directly from raw or decompressed stream
                    let decoded_img = image::load_from_memory(&stream.content)
                        .ok()
                        .or_else(|| {
                            stream
                                .decompressed_content()
                                .ok()
                                .and_then(|raw| image::load_from_memory(&raw).ok())
                        })
                        .map(|dyn_img| dyn_img.to_rgb8())
                        .or_else(|| {
                            // Raw uncompressed RGB/Gray pixel stream
                            let w = stream.dict.get(b"Width").ok()?.as_i64().ok()? as u32;
                            let h = stream.dict.get(b"Height").ok()?.as_i64().ok()? as u32;
                            let raw = stream.decompressed_content().ok()?;
                            if raw.len() == (w * h * 3) as usize {
                                RgbImage::from_raw(w, h, raw)
                            } else if raw.len() == (w * h) as usize {
                                let mut rgb = Vec::with_capacity(raw.len() * 3);
                                for &g in &raw {
                                    rgb.extend_from_slice(&[g, g, g]);
                                }
                                RgbImage::from_raw(w, h, rgb)
                            } else {
                                None
                            }
                        });

                    if let Some(rgb_img) = decoded_img {
                        let area = (rgb_img.width() as u64) * (rgb_img.height() as u64);
                        let current_area = best_rgb
                            .as_ref()
                            .map(|img| (img.width() as u64) * (img.height() as u64))
                            .unwrap_or(0);
                        if area > current_area {
                            best_rgb = Some(rgb_img);
                        }
                    }
                }
            }
        }

        let rgb_img = best_rgb.unwrap_or_else(|| RgbImage::from_pixel(612, 792, image::Rgb([255, 255, 255])));
        let w = rgb_img.width().max(1);
        let h = rgb_img.height().max(1);
        let stride = (w as usize) * 3;
        let page_w_pt = 612.0;
        let page_h_pt = 792.0;
        let transform = PageTransform::from_corners(
            w,
            h,
            (0.0, page_h_pt as f64),
            (page_w_pt as f64, page_h_pt as f64),
            (0.0, 0.0),
        )
        .ok_or_else(|| anyhow!("Invalid PageTransform"))?;

        let rendered = RenderedPage::new(
            page_num,
            page_w_pt,
            page_h_pt,
            w,
            h,
            stride,
            RenderPixelFormat::Rgb8,
            rgb_img.into_raw(),
            transform,
        )?;
        rendered_pages.push(rendered);
    }

    Ok(rendered_pages)
}

// ============================================================================
// 2. ONNX Runtime Discovery & Hardware-Optimized PP-OCRv6 Engine
// ============================================================================

static ORT_INIT_ONCE: OnceLock<Result<PathBuf, String>> = OnceLock::new();

/// Automatically discovers `libonnxruntime.dylib` / `libonnxruntime.so` on macOS and Linux
/// (including Homebrew `/opt/homebrew/lib`, `/usr/local/lib`, and Linux multiarch dirs)
/// and initializes the `ort` dynamic loader.
pub fn ensure_onnx_runtime_loaded() -> Result<PathBuf> {
    let res = ORT_INIT_ONCE.get_or_init(|| {
        let candidates = candidate_onnx_runtime_paths();
        let mut last_err = String::from("Keine libonnxruntime gefunden");

        for path in candidates {
            if path.is_file() || path.components().count() == 1 {
                match ort::init_from(&path) {
                    Ok(builder) => {
                        let _ = builder.commit();
                        // Also set ORT_DYLIB_PATH so any downstream call sees the same library
                        if std::env::var_os("ORT_DYLIB_PATH").is_none() {
                            // SAFETY: protected by OnceLock initialization
                            unsafe {
                                std::env::set_var("ORT_DYLIB_PATH", &path);
                            }
                        }
                        return Ok(path);
                    }
                    Err(err) => {
                        last_err = format!("{}: {err}", path.display());
                    }
                }
            }
        }
        Err(last_err)
    });

    res.clone().map_err(|e| {
        anyhow!(
            "ONNX Runtime konnte nicht geladen werden ({e}).\n\
             Tipp: Auf macOS via `brew install onnxruntime` installieren oder `ORT_DYLIB_PATH` setzen."
        )
    })
}

fn candidate_onnx_runtime_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(env_path) = std::env::var_os("ORT_DYLIB_PATH")
        && !env_path.is_empty()
    {
        paths.push(PathBuf::from(env_path));
    }

    #[cfg(target_os = "macos")]
    {
        paths.push(PathBuf::from("/opt/homebrew/lib/libonnxruntime.dylib"));
        paths.push(PathBuf::from(
            "/opt/homebrew/opt/onnxruntime/lib/libonnxruntime.dylib",
        ));
        paths.push(PathBuf::from("/usr/local/lib/libonnxruntime.dylib"));
        paths.push(PathBuf::from(
            "/usr/local/opt/onnxruntime/lib/libonnxruntime.dylib",
        ));
        paths.push(PathBuf::from("libonnxruntime.dylib"));
    }

    #[cfg(target_os = "linux")]
    {
        paths.push(PathBuf::from(
            "/usr/lib/x86_64-linux-gnu/libonnxruntime.so",
        ));
        paths.push(PathBuf::from(
            "/usr/lib/aarch64-linux-gnu/libonnxruntime.so",
        ));
        paths.push(PathBuf::from("/usr/local/lib/libonnxruntime.so"));
        paths.push(PathBuf::from("/usr/lib64/libonnxruntime.so"));
        paths.push(PathBuf::from("/usr/lib/libonnxruntime.so"));
        paths.push(PathBuf::from("libonnxruntime.so"));
    }

    paths
}

struct HardwareOcrWorker {
    detector: TextDetectionPredictor,
    recognizer: TextRecognitionPredictor,
    escalated: OnceLock<Option<TextDetectionPredictor>>,
}

/// Hardware-adaptive PP-OCRv6 Small engine implementing `pdf_inspector::vision::OcrEngine`.
pub struct HardwareAwareOcrEngine {
    workers: Vec<HardwareOcrWorker>,
    detection_path: PathBuf,
    ort_config: OrtSessionConfig,
    detection_limit_standard: u32,
    detection_limit_escalated: u32,
    pool: Option<rayon::ThreadPool>,
    model: ModelIdentity,
    active_provider_label: String,
}

impl HardwareAwareOcrEngine {
    /// Builds a hardware-optimized PP-OCRv6 engine from resolved models and the hardware plan.
    ///
    /// Automatically attempts the hardware accelerator Execution Provider first (CoreML / CUDA / OpenVINO)
    /// and transparently falls back to Level-3 SIMD CPU if the local ONNX Runtime library
    /// does not support the accelerator provider.
    pub fn build(models: &ModelPaths, plan: &HardwareOptimizationPlan) -> Result<Self> {
        ensure_onnx_runtime_loaded()?;

        let detection = models
            .get(ModelArtifactKind::TextDetection)
            .context("PP-OCRv6 TextDetection Modell fehlt")?;
        let recognition = models
            .get(ModelArtifactKind::TextRecognition)
            .context("PP-OCRv6 TextRecognition Modell fehlt")?;
        let dictionary = models
            .get(ModelArtifactKind::CharacterDictionary)
            .context("PP-OCRv6 CharacterDictionary fehlt")?;

        let accel_config = plan.build_ort_session_config(true, None);
        let cpu_config = plan.build_ort_session_config(false, None);

        let (workers, chosen_config, active_provider_label) = match Self::try_build_workers(
            detection,
            recognition,
            dictionary,
            plan,
            &accel_config,
        ) {
            Ok(w) => (w, accel_config, plan.capabilities.accelerator.to_string()),
            Err(_err) => {
                let w = Self::try_build_workers(
                    detection,
                    recognition,
                    dictionary,
                    plan,
                    &cpu_config,
                )
                .context("Konnte PP-OCRv6 ONNX-Sessions nicht initialisieren")?;
                (
                    w,
                    cpu_config,
                    format!("ONNX Runtime Level-3 + {}", plan.capabilities.simd),
                )
            }
        };

        let pool = if workers.len() > 1 {
            rayon::ThreadPoolBuilder::new()
                .num_threads(workers.len())
                .build()
                .ok()
        } else {
            None
        };

        Ok(Self {
            workers,
            detection_path: detection.to_path_buf(),
            ort_config: chosen_config,
            detection_limit_standard: plan.detection_limit_standard,
            detection_limit_escalated: plan.detection_limit_escalated,
            pool,
            model: ModelIdentity::new(models.manifest_id(), models.revision()),
            active_provider_label,
        })
    }

    pub fn active_provider_label(&self) -> &str {
        &self.active_provider_label
    }

    fn try_build_workers(
        detection: &Path,
        recognition: &Path,
        dictionary: &Path,
        plan: &HardwareOptimizationPlan,
        ort_cfg: &OrtSessionConfig,
    ) -> Result<Vec<HardwareOcrWorker>> {
        let count = plan.ocr_workers.max(1);
        let mut workers = Vec::with_capacity(count);

        for idx in 0..count {
            let detector = build_ppocr_detector(
                detection,
                plan.detection_limit_standard,
                ort_cfg.clone(),
            )?;
            let recognizer = TextRecognitionPredictor::builder()
                .dict_path(dictionary)
                .with_ort_config(ort_cfg.clone())
                .build(recognition)?;

            let escalated = OnceLock::new();
            // Eagerly preload the escalated 2560px detector on the primary worker when RAM >= 32 GB
            if idx == 0 && plan.preload_escalated_detector {
                if let Ok(esc) = build_ppocr_detector(
                    detection,
                    plan.detection_limit_escalated,
                    ort_cfg.clone(),
                ) {
                    let _ = escalated.set(Some(esc));
                }
            }

            workers.push(HardwareOcrWorker {
                detector,
                recognizer,
                escalated,
            });
        }
        Ok(workers)
    }

    fn escalated_detector<'w>(
        &self,
        worker: &'w HardwareOcrWorker,
    ) -> Option<&'w TextDetectionPredictor> {
        worker
            .escalated
            .get_or_init(|| {
                build_ppocr_detector(
                    &self.detection_path,
                    self.detection_limit_escalated,
                    self.ort_config.clone(),
                )
                .ok()
            })
            .as_ref()
    }

    fn recognize_single_page(
        &self,
        page: &RenderedPage,
        options: &OcrOptions,
        worker_idx: usize,
    ) -> Result<OcrPage, AdaptiveRenderError> {
        let started = Instant::now();
        let worker = &self.workers[worker_idx % self.workers.len()];

        // Fast SIMD pre-check: if the rendered page has virtually no foreground ink (< 32 dark pixels),
        // return an empty OCR page immediately without running PP-OCRv6 neural network inference!
        if page.format() == RenderPixelFormat::Rgb8
            && !has_meaningful_foreground_ink_simd(page.pixels(), 32)
        {
            return Ok(OcrPage {
                page_number: page.page(),
                spans: Vec::new(),
                mean_confidence: None,
                model: self.model.clone(),
                processing_time_ms: 0,
                warnings: vec!["Leere Seite via SIMD-Ink-Check übersprungen".to_string()],
            });
        }

        let rgb_image = Arc::new(
            rendered_page_to_rgb_image(page)
                .map_err(|e| AdaptiveRenderError(e.to_string()))?,
        );

        let longest_side = page.width().max(page.height()) as f32;
        let boxes = if longest_side > (self.detection_limit_standard * 2) as f32 {
            if let Some(esc) = self.escalated_detector(worker) {
                detect_regions(esc, &rgb_image).unwrap_or_else(|_| {
                    detect_regions(&worker.detector, &rgb_image).unwrap_or_default()
                })
            } else {
                detect_regions(&worker.detector, &rgb_image)
                    .map_err(|e| AdaptiveRenderError(e.to_string()))?
            }
        } else {
            detect_regions(&worker.detector, &rgb_image)
                .map_err(|e| AdaptiveRenderError(e.to_string()))?
        };

        let boxes = oar_ocr::processors::sort_quad_boxes(&boxes);
        let crops = TextCroppingProcessor::new(true)
            .process((Arc::clone(&rgb_image), boxes.clone()))
            .map_err(|e| AdaptiveRenderError(e.to_string()))?;
        drop(rgb_image);

        let mut spans = Vec::with_capacity(boxes.len());
        for (bbox, crop_opt) in boxes.iter().zip(crops) {
            let Some(crop) = crop_opt else {
                continue;
            };
            let crop_img = Arc::try_unwrap(crop).unwrap_or_else(|shared| (*shared).clone());
            let recognized = worker
                .recognizer
                .predict(vec![crop_img])
                .map_err(|e| AdaptiveRenderError(e.to_string()))?;

            let (Some(text), Some(score)) = (
                recognized.texts.into_iter().next(),
                recognized.scores.into_iter().next(),
            ) else {
                continue;
            };

            if text.trim().is_empty() || !score.is_finite() {
                continue;
            }
            let confidence = score.clamp(0.0, 1.0);
            if confidence < options.minimum_confidence {
                continue;
            }
            if let Some(quad) = bbox_to_image_quad(bbox, page.width(), page.height()) {
                spans.push(OcrSpan {
                    text,
                    polygon: quad,
                    confidence,
                    orientation_degrees: None,
                });
            }
        }

        let mean_confidence = if spans.is_empty() {
            None
        } else {
            Some(spans.iter().map(|s| s.confidence).sum::<f32>() / (spans.len() as f32))
        };

        Ok(OcrPage {
            page_number: page.page(),
            spans,
            mean_confidence,
            model: self.model.clone(),
            processing_time_ms: started.elapsed().as_millis() as u64,
            warnings: Vec::new(),
        })
    }
}

impl OcrEngine for HardwareAwareOcrEngine {
    type Error = AdaptiveRenderError;

    fn model(&self) -> &ModelIdentity {
        &self.model
    }

    fn recognize(
        &self,
        pages: &[RenderedPage],
        options: &OcrOptions,
    ) -> std::result::Result<Vec<OcrPage>, Self::Error> {
        let Some(pool) = self.pool.as_ref().filter(|_| pages.len() > 1) else {
            return pages
                .iter()
                .map(|p| self.recognize_single_page(p, options, 0))
                .collect();
        };

        pool.install(|| {
            use rayon::prelude::*;
            pages
                .par_iter()
                .map(|page| {
                    let worker_idx = rayon::current_thread_index().unwrap_or(0);
                    self.recognize_single_page(page, options, worker_idx)
                })
                .collect()
        })
    }

    fn preferred_page_concurrency(&self) -> usize {
        if self.pool.is_some() {
            self.workers.len()
        } else {
            1
        }
    }
}

fn build_ppocr_detector(
    model_path: &Path,
    limit_side_len: u32,
    ort_config: OrtSessionConfig,
) -> Result<TextDetectionPredictor> {
    let det_cfg = TextDetectionConfig {
        limit_side_len: Some(limit_side_len),
        limit_type: Some(LimitType::Max),
        max_side_len: Some(4000),
        unclip_ratio: 2.0,
        ..Default::default()
    };
    Ok(TextDetectionPredictor::builder()
        .with_config(det_cfg)
        .with_ort_config(ort_config)
        .build(model_path)?)
}

fn detect_regions(
    detector: &TextDetectionPredictor,
    image: &Arc<RgbImage>,
) -> Result<Vec<BoundingBox>> {
    let mut res = detector.predict(vec![(**image).clone()])?;
    if res.detections.is_empty() {
        return Ok(Vec::new());
    }
    Ok(res
        .detections
        .swap_remove(0)
        .into_iter()
        .map(|d| d.bbox)
        .collect())
}

fn rendered_page_to_rgb_image(page: &RenderedPage) -> Result<RgbImage> {
    let w = page.width();
    let h = page.height();
    let stride = page.stride();
    let pixels = page.pixels();

    match page.format() {
        RenderPixelFormat::Rgb8 => {
            let row_bytes = (w as usize) * 3;
            if stride == row_bytes {
                RgbImage::from_raw(w, h, pixels.to_vec())
                    .ok_or_else(|| anyhow!("Invalid RGB8 buffer"))
            } else {
                let mut out = vec![0u8; row_bytes * (h as usize)];
                for y in 0..(h as usize) {
                    out[y * row_bytes..(y + 1) * row_bytes]
                        .copy_from_slice(&pixels[y * stride..y * stride + row_bytes]);
                }
                RgbImage::from_raw(w, h, out).ok_or_else(|| anyhow!("Invalid strided RGB8 buffer"))
            }
        }
        RenderPixelFormat::Rgba8 => {
            let rgb = rgba_to_rgb_simd(pixels, w, h, stride);
            RgbImage::from_raw(w, h, rgb).ok_or_else(|| anyhow!("Invalid RGBA8 buffer"))
        }
        RenderPixelFormat::Gray8 => {
            let mut rgb = vec![0u8; (w as usize) * (h as usize) * 3];
            for y in 0..(h as usize) {
                let src = &pixels[y * stride..y * stride + (w as usize)];
                let dst = &mut rgb[y * (w as usize) * 3..(y + 1) * (w as usize) * 3];
                for (&g, px) in src.iter().zip(dst.as_chunks_mut::<3>().0) {
                    px.fill(g);
                }
            }
            RgbImage::from_raw(w, h, rgb).ok_or_else(|| anyhow!("Invalid Gray8 buffer"))
        }
        _ => bail!("Nicht unterstütztes Pixelformat"),
    }
}

fn bbox_to_image_quad(bbox: &BoundingBox, width: u32, height: u32) -> Option<ImageQuad> {
    let pts: Vec<ImagePoint> = bbox
        .points
        .iter()
        .filter(|p| p.x.is_finite() && p.y.is_finite())
        .map(|p| ImagePoint::new(p.x.clamp(0.0, width as f32), p.y.clamp(0.0, height as f32)))
        .collect();
    if pts.len() < 3 {
        return None;
    }
    let min_x = pts.iter().map(|p| p.x).fold(f32::INFINITY, f32::min);
    let max_x = pts.iter().map(|p| p.x).fold(f32::NEG_INFINITY, f32::max);
    let min_y = pts.iter().map(|p| p.y).fold(f32::INFINITY, f32::min);
    let max_y = pts.iter().map(|p| p.y).fold(f32::NEG_INFINITY, f32::max);
    if max_x <= min_x || max_y <= min_y {
        return None;
    }
    Some(ImageQuad::new([
        ImagePoint::new(min_x, min_y),
        ImagePoint::new(max_x, min_y),
        ImagePoint::new(max_x, max_y),
        ImagePoint::new(min_x, max_y),
    ]))
}

// ============================================================================
// 3. Cached Engine & High-Level Hybrid PDF-to-Markdown Entry Point
// ============================================================================

static CACHED_OCR_ENGINE: OnceLock<Mutex<Option<Arc<HardwareAwareOcrEngine>>>> = OnceLock::new();

fn get_or_init_ocr_engine(
    ocr_options: &OcrOptions,
    plan: &HardwareOptimizationPlan,
    verbose: bool,
) -> Result<Arc<HardwareAwareOcrEngine>> {
    let cache = CACHED_OCR_ENGINE.get_or_init(|| Mutex::new(None));
    {
        let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(engine) = guard.as_ref() {
            return Ok(Arc::clone(engine));
        }
    }

    let store = ModelStore::from_options(ocr_options)
        .context("Konnte ModelStore für PP-OCRv6 nicht initialisieren")?;
    if verbose && store.resolve(&PP_OCR_V6_SMALL).is_err() {
        eprintln!(
            "Info: Lade PP-OCRv6 Small ONNX-Modelle (~31 MB) in lokalen Cache ({})...",
            store.cache_root().display()
        );
    }
    let model_paths = store
        .resolve_or_download(
            &PP_OCR_V6_SMALL,
            ocr_options.model_downloads,
            &HttpModelDownloader::default(),
        )
        .context("Konnte PP-OCRv6 ONNX-Modelle weder im Cache finden noch herunterladen")?;

    let engine = Arc::new(HardwareAwareOcrEngine::build(&model_paths, plan)?);
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    *guard = Some(Arc::clone(&engine));
    Ok(engine)
}

/// Converts a PDF file to GitHub-Flavored Markdown using `pdf-inspector` for native pages
/// and the hardware-optimized `PP-OCRv6` pipeline for pages requiring OCR.
pub fn convert_pdf_hybrid(
    pdf_path: &Path,
    plan: &HardwareOptimizationPlan,
    ocr_mode: CliOcrMode,
    custom_dpi: Option<f32>,
    offline_models: bool,
    verbose: bool,
) -> Result<PdfConversionReport> {
    let started = Instant::now();
    let bytes = std::fs::read(pdf_path)
        .with_context(|| format!("Konnte PDF-Datei {} nicht lesen", pdf_path.display()))?;

    // Fast path: if OCR is not forced, try native process_pdf_mem + extract_pages_markdown_mem
    let extraction = pdf_inspector::extract_pages_markdown_mem(&bytes, None)
        .with_context(|| format!("pdf-inspector Fehler bei {}", pdf_path.display()))?;
    let page_count = extraction.pages.len() as u32;
    let pages_needing_ocr = extraction.pages_needing_ocr.clone();

    if ocr_mode == CliOcrMode::Auto && pages_needing_ocr.is_empty() {
        let md = assemble_pages_markdown(&extraction.pages);
        return Ok(PdfConversionReport {
            markdown: md,
            page_count,
            pages_needing_ocr,
            pages_routed_to_ocr: Vec::new(),
            renderer_backend: "Nativ (kein Rendering nötig)".to_string(),
            ocr_execution_provider: "Nicht benötigt (100% nativer PDF-Text)".to_string(),
            total_time_ms: started.elapsed().as_millis() as u64,
            render_time_ms: 0,
            ocr_time_ms: 0,
        });
    }

    if ocr_mode == CliOcrMode::Off {
        // When OCR is explicitly turned off, assemble all native text pages and note skipped OCR pages
        if !pages_needing_ocr.is_empty() && verbose {
            eprintln!(
                "Hinweis: {} von {} Seiten in {} benötigen OCR ({:?}), --ocr off aktiv -> extrahiere verfügbaren nativen Text.",
                pages_needing_ocr.len(),
                page_count,
                pdf_path.display(),
                pages_needing_ocr
            );
        }
        let md = assemble_pages_markdown(&extraction.pages);
        if md.trim().is_empty() {
            bail!(
                "PDF {} enthält keinen extrahierbaren Text ({} Seiten benötigen OCR, aber --ocr off wurde gesetzt).",
                pdf_path.display(),
                pages_needing_ocr.len()
            );
        }
        return Ok(PdfConversionReport {
            markdown: md,
            page_count,
            pages_needing_ocr,
            pages_routed_to_ocr: Vec::new(),
            renderer_backend: "Deaktiviert (--ocr off)".to_string(),
            ocr_execution_provider: "Deaktiviert (--ocr off)".to_string(),
            total_time_ms: started.elapsed().as_millis() as u64,
            render_time_ms: 0,
            ocr_time_ms: 0,
        });
    }

    // Determine which 1-indexed pages are routed to PP-OCRv6
    let mode: OcrMode = ocr_mode.into();
    let routed_pages = route_ocr_pages(mode, page_count, &pages_needing_ocr, None)
        .context("Konnte OCR-Seiten-Routing nicht berechnen")?;

    let dpi = custom_dpi.unwrap_or(plan.default_render_dpi);
    let render_options = RenderOptions::new().dpi(dpi);
    let ocr_options = OcrOptions::new().mode(mode).model_downloads(if offline_models {
        ModelDownloadPolicy::Offline
    } else {
        ModelDownloadPolicy::IfMissing
    });

    if verbose && !routed_pages.is_empty() {
        eprintln!(
            "OCR-Routing für {}: {} von {} Seite(n) werden via PP-OCRv6 verarbeitet (Seiten: {:?}, {:.0} DPI, {} Worker)...",
            pdf_path.display(),
            routed_pages.len(),
            page_count,
            routed_pages,
            dpi,
            plan.ocr_workers
        );
    }

    let renderer = AdaptivePdfRenderer::new();
    let renderer_name = renderer.backend_name().to_string();

    // Try running hardware-optimized PP-OCRv6 on the routed pages
    match get_or_init_ocr_engine(&ocr_options, plan, verbose) {
        Ok(engine) => {
            let provider_label = engine.active_provider_label().to_string();
            let mut fused_by_page = std::collections::BTreeMap::new();
            let mut render_time_ms = 0u64;
            let mut ocr_time_ms = 0u64;
            let fusion_options = OcrFusionOptions::new()
                .markdown(MarkdownOptions::default())
                .render_dpi(dpi);

            for chunk in routed_pages.chunks(plan.page_chunk_size.max(1)) {
                let native_chunk: Vec<PageMarkdown> = chunk
                    .iter()
                    .filter_map(|&p1| {
                        extraction.pages.get((p1 - 1) as usize).map(|pm| PageMarkdown {
                            page: pm.page,
                            markdown: pm.markdown.clone(),
                            needs_ocr: pm.needs_ocr,
                            ocr_reason: pm.ocr_reason.clone(),
                        })
                    })
                    .collect();

                let run = run_ocr_pages(
                    &renderer,
                    engine.as_ref(),
                    &bytes,
                    chunk,
                    None,
                    &render_options,
                    &ocr_options,
                )
                .with_context(|| {
                    format!(
                        "Fehler bei PP-OCRv6 Ausführung auf Seiten {:?} von {}",
                        chunk,
                        pdf_path.display()
                    )
                })?;

                let fused = fuse_ocr_pages(&native_chunk, &run, page_count, &fusion_options)
                    .context("Fehler beim Zusammenführen (Fusion) der OCR-Ergebnisse")?;

                render_time_ms += fused.render_time_ms;
                ocr_time_ms += fused.ocr_time_ms;
                for page in fused.pages {
                    fused_by_page.insert(page.page_number, page);
                }
            }

            // Combine native pages and OCR-fused pages in document order
            let mut final_pages: Vec<FusedPageMarkdown> =
                Vec::with_capacity(extraction.pages.len());
            for native_page in &extraction.pages {
                let page_1idx = native_page.page + 1;
                if let Some(ocr_fused) = fused_by_page.remove(&page_1idx) {
                    final_pages.push(ocr_fused);
                } else {
                    final_pages.push(FusedPageMarkdown {
                        page_number: page_1idx,
                        markdown: native_page.markdown.clone(),
                        provenance: pdf_inspector::vision::PageProvenance {
                            page_number: page_1idx,
                            source: PageContentSource::Native,
                            ocr_model: None,
                            render_dpi: None,
                            ocr_confidence: None,
                            timings: Default::default(),
                            warnings: Vec::new(),
                            hosted_recommended: false,
                        },
                    });
                }
            }

            let markdown = assemble_fused_markdown(&final_pages);
            Ok(PdfConversionReport {
                markdown,
                page_count,
                pages_needing_ocr,
                pages_routed_to_ocr: routed_pages,
                renderer_backend: renderer_name,
                ocr_execution_provider: provider_label,
                total_time_ms: started.elapsed().as_millis() as u64,
                render_time_ms,
                ocr_time_ms,
            })
        }
        Err(ocr_err) => {
            // Graceful degradation if most of the document is native text (e.g. 216 of 217 pages are native text
            // and only page 1 cover needed OCR, but system is offline without cached ONNX models):
            let native_md = assemble_pages_markdown(&extraction.pages);
            let native_pages_count = (page_count as usize).saturating_sub(pages_needing_ocr.len());
            if !native_md.trim().is_empty() && native_pages_count > 0 {
                eprintln!(
                    "Warnung: PP-OCRv6 für {} Seite(n) ({:?}) nicht verfügbar ({ocr_err:#}).\n\
                     -> Extrahiere die {native_pages_count} nativen Textseiten von {}.",
                    pages_needing_ocr.len(),
                    pages_needing_ocr,
                    pdf_path.display()
                );
                Ok(PdfConversionReport {
                    markdown: native_md,
                    page_count,
                    pages_needing_ocr,
                    pages_routed_to_ocr: Vec::new(),
                    renderer_backend: "Nativ-Fallback (OCR übersprungen)".to_string(),
                    ocr_execution_provider: "Fallback auf nativen PDF-Text".to_string(),
                    total_time_ms: started.elapsed().as_millis() as u64,
                    render_time_ms: 0,
                    ocr_time_ms: 0,
                })
            } else {
                Err(ocr_err)
            }
        }
    }
}

fn assemble_pages_markdown(pages: &[PageMarkdown]) -> String {
    let mut blocks = Vec::new();
    for page in pages {
        let trimmed = page.markdown.trim();
        if !trimmed.is_empty() {
            blocks.push(trimmed);
        }
    }
    let mut out = blocks.join("\n\n");
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

fn assemble_fused_markdown(pages: &[FusedPageMarkdown]) -> String {
    let mut blocks = Vec::new();
    for page in pages {
        let trimmed = page.markdown.trim();
        if !trimmed.is_empty() {
            blocks.push(trimmed);
        }
    }
    let mut out = blocks.join("\n\n");
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out
}
