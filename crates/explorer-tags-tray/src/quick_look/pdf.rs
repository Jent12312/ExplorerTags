use std::path::Path;

use windows::core::HSTRING;
use windows::Data::Pdf::{PdfDocument, PdfPageRenderOptions};
use windows::Storage::Streams::{DataReader, InMemoryRandomAccessStream};
use windows::Storage::StorageFile;
use windows::UI::Color;
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};

use super::RawImageData;

#[derive(Clone, Debug)]
pub struct PdfPageRender {
    pub image: RawImageData,
    pub width: u32,
    pub height: u32,
    pub page_count: u32,
    pub page_index: u32,
}

/// Рендерит страницу PDF с 2x-суперсэмплингом и мягким даунскейлом точно в физическое разрешение окна,
/// чтобы программный рендерер Slint отображал шрифты 1:1 без «съедания» тонких штрихов.
pub fn render_pdf_page(path: &Path, page_index: u32, _target_max_dim: u32) -> Option<PdfPageRender> {
    let abs = std::fs::canonicalize(path).ok()?;
    let path_str = abs.to_str()?;
    let clean = path_str.strip_prefix(r"\\?\").unwrap_or(path_str);
    let hpath = HSTRING::from(clean);

    let file = StorageFile::GetFileFromPathAsync(&hpath).ok()?.get().ok()?;
    let doc = PdfDocument::LoadFromFileAsync(&file).ok()?.get().ok()?;
    let page_count = doc.PageCount().ok()?;
    if page_count == 0 {
        return None;
    }

    let clamped_idx = page_index.min(page_count - 1);
    let page = doc.GetPage(clamped_idx).ok()?;
    let page_size = page.Size().ok()?;
    let base_w = page_size.Width.max(1.0);
    let base_h = page_size.Height.max(1.0);
    let aspect = base_w / base_h;

    // Вычисляем точный целевой размер в области контента окна (как в calculate_adaptive_window_size)
    // SAFETY: GetSystemMetrics безопасен без аргументов.
    let (screen_w, screen_h) = unsafe {
        (
            GetSystemMetrics(SM_CXSCREEN).max(640) as u32,
            GetSystemMetrics(SM_CYSCREEN).max(480) as u32,
        )
    };
    let max_fit_w = ((screen_w * 75) / 100).clamp(640, 1400) as f32;
    let max_fit_h = (((screen_h * 80) / 100).clamp(480, 1020) - 42) as f32;

    let (fit_w, fit_h) = if (max_fit_w / aspect) <= max_fit_h {
        (max_fit_w.round() as u32, (max_fit_w / aspect).round().max(1.0) as u32)
    } else {
        ((max_fit_h * aspect).round().max(1.0) as u32, max_fit_h.round() as u32)
    };

    // Суперсэмплинг 2x для идеального сглаживания тонких штрихов шрифтов
    let render_w = (fit_w * 2).clamp(400, 2400);
    let render_h = (fit_h * 2).clamp(400, 2400);

    let options = PdfPageRenderOptions::new().ok()?;
    let _ = options.SetDestinationWidth(render_w);
    let _ = options.SetDestinationHeight(render_h);
    let _ = options.SetBackgroundColor(Color {
        A: 255,
        R: 255,
        G: 255,
        B: 255,
    });
    let _ = options.SetIsIgnoringHighContrast(true);

    let stream = InMemoryRandomAccessStream::new().ok()?;
    page.RenderWithOptionsToStreamAsync(&stream, &options)
        .ok()?
        .get()
        .ok()?;

    let size = stream.Size().ok()? as usize;
    if size == 0 {
        return None;
    }
    let reader = DataReader::CreateDataReader(&stream).ok()?;
    reader.LoadAsync(size as u32).ok()?.get().ok()?;
    let mut bytes = vec![0u8; size];
    reader.ReadBytes(&mut bytes).ok()?;

    let dyn_img = image::load_from_memory(&bytes).ok()?;
    let rgba_2x = dyn_img.into_rgba8();

    // Плавный Triangle (bilinear/area) даунскейл 2x -> 1x физический размер окна:
    // Slint выводит пиксели 1:1 без алиасинга.
    let final_rgba = if rgba_2x.width() != fit_w || rgba_2x.height() != fit_h {
        image::imageops::resize(
            &rgba_2x,
            fit_w,
            fit_h,
            image::imageops::FilterType::Triangle,
        )
        .into_raw()
    } else {
        rgba_2x.into_raw()
    };

    Some(PdfPageRender {
        image: RawImageData {
            rgba: final_rgba,
            width: fit_w,
            height: fit_h,
            premultiplied: false,
        },
        width: fit_w,
        height: fit_h,
        page_count,
        page_index: clamped_idx,
    })
}
