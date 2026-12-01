pub mod keyboard_hook;
pub mod mouse_hook;
pub mod selection;

use std::fs;
use std::io::Read;
use std::os::windows::fs::MetadataExt;
use std::path::Path;
use slint::SharedPixelBuffer;
use explorer_tags_core::{
    calculate_folder_size, desktop_ini::decode_ini_bytes, format_size_human, FolderRegistry,
    FolderSizeOptions,
};
use windows::core::HSTRING;
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Shell::{
    SHCreateItemFromParsingName, IShellItemImageFactory, SIIGBF_THUMBNAILONLY,
};

use crate::folder_size_service::FolderSizeService;

const FILE_ATTRIBUTE_OFFLINE: u32 = 0x0000_1000;
const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x0004_0000;
const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
const MAX_TEXT_PREVIEW_BYTES: u64 = 256 * 1024;

fn is_cloud_placeholder(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    let attrs = meta.file_attributes();
    (attrs & (FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS)) != 0
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ViewMode {
    Generic = 0,
    Image = 1,
    Code = 2,
    Zip = 3,
    Folder = 4,
    Pdf = 5,
    Media = 6,
}

pub struct ZipEntryData {
    pub name: String,
    pub size_formatted: String,
    pub is_dir: bool,
}

#[derive(Clone, Debug)]
pub struct HighlightSpanData {
    pub text: String,
    pub color_rgb: [u8; 3],
}

#[derive(Clone, Debug)]
pub struct HighlightLineData {
    pub line_number: usize,
    pub spans: Vec<HighlightSpanData>,
}

pub struct FilePreviewData {
    pub file_name: String,
    pub file_path: String,
    pub file_size: String,
    pub metadata_badge: String,
    pub file_icon: String,
    pub view_mode: ViewMode,

    // Image / PDF / Office
    pub image: Option<slint::Image>,
    pub image_width: u32,
    pub image_height: u32,
    pub has_transparency: bool,

    // Code / Text
    pub code_lines: Vec<HighlightLineData>,
    pub code_language: String,
    pub code_stats: String,
    pub raw_text: String,
    pub code_ext: String,

    // Zip / Folder
    pub zip_entries: Vec<ZipEntryData>,
    pub zip_summary: String,

    // Folder
    pub folder_items_count: usize,
    pub folder_total_size: String,
    pub folder_tag: String,
    pub folder_details: String,

    // Media
    pub media_title: String,
    pub media_info: String,

    // Action button
    pub action_button_text: String,
}

fn make_generic_preview(
    file_name: String,
    file_path: String,
    file_size: String,
    metadata_badge: String,
    file_icon: String,
    folder_details: String,
    action_button_text: String,
) -> FilePreviewData {
    FilePreviewData {
        file_name,
        file_path,
        file_size,
        metadata_badge,
        file_icon,
        view_mode: ViewMode::Generic,
        image: None,
        image_width: 0,
        image_height: 0,
        has_transparency: false,
        code_lines: Vec::new(),
        code_language: String::new(),
        code_stats: String::new(),
        raw_text: String::new(),
        code_ext: String::new(),
        zip_entries: Vec::new(),
        zip_summary: String::new(),
        folder_items_count: 0,
        folder_total_size: String::new(),
        folder_tag: String::new(),
        folder_details,
        media_title: String::new(),
        media_info: String::new(),
        action_button_text,
    }
}

pub fn load_file_preview(path: &Path) -> FilePreviewData {
    load_file_preview_with_service(path, None)
}

pub fn load_file_preview_with_service(
    path: &Path,
    size_service: Option<&FolderSizeService>,
) -> FilePreviewData {
    let file_name = path
        .file_name()
        .and_then(|f| f.to_str())
        .unwrap_or("Файл")
        .to_string();

    let file_path = path.to_string_lossy().to_string();

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();

    // 1. Проверяем, является ли путь папкой (отображаем содержимое и реальный размер)
    if path.is_dir() {
        return load_folder_preview(path, file_name, file_path, size_service);
    }

    let metadata = fs::symlink_metadata(path).ok();
    let file_size_bytes = metadata.as_ref().map(|m| m.len()).unwrap_or(0);
    let file_size = format_file_size(file_size_bytes);

    // Защита от облачных placeholder-файлов (OneDrive / iCloud), чтобы предпросмотр не вызывал загрузку
    if is_cloud_placeholder(path) {
        return make_generic_preview(
            file_name,
            file_path,
            file_size.clone(),
            format!("Облачный файл / {file_size}"),
            "☁️".to_string(),
            "Файл хранится только в облаке и не загружен локально".to_string(),
            "Открыть файл".to_string(),
        );
    }

    // 2. ZIP архивы
    if ext == "zip" {
        if let Some(zip_preview) = load_zip_preview(path, &file_name, &file_path, &file_size) {
            return zip_preview;
        }
    }

    // 3. Изображения (с качественным сглаживанием Lanczos3 для устранения резкости и шума)
    let is_img = matches!(
        ext.as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "bmp" | "ico" | "gif" | "tiff" | "tif"
    );

    if is_img {
        if let Ok(dyn_img) = image::open(path) {
            let (orig_w, orig_h) = (dyn_img.width(), dyn_img.height());
            let has_alpha = dyn_img.color().has_alpha();

            // Чтобы не было алиасинга и "перешарпленности" от point-sampling в tiny-skia,
            // ресайзим картинку с высококачественным Lanczos3 фильтром под размер экрана!
            let screen_w = unsafe { windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(windows::Win32::UI::WindowsAndMessaging::SM_CXSCREEN) } as u32;
            let screen_h = unsafe { windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(windows::Win32::UI::WindowsAndMessaging::SM_CYSCREEN) } as u32;

            let max_vw = (screen_w * 75 / 100).clamp(600, 1600);
            let max_vh = (screen_h * 80 / 100).clamp(400, 960);

            let (w, h, resized_rgba) = if orig_w > max_vw || orig_h > max_vh {
                let aspect = orig_w as f32 / orig_h.max(1) as f32;
                let (target_w, target_h) = if (max_vw as f32 / aspect) <= max_vh as f32 {
                    (max_vw, ((max_vw as f32 / aspect).round() as u32).max(1))
                } else {
                    (((max_vh as f32 * aspect).round() as u32).max(1), max_vh)
                };

                let res = image::imageops::resize(
                    &dyn_img.to_rgba8(),
                    target_w,
                    target_h,
                    image::imageops::FilterType::Lanczos3,
                );
                (target_w, target_h, res)
            } else {
                (orig_w, orig_h, dyn_img.into_rgba8())
            };

            let buffer = SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
                resized_rgba.as_raw(),
                w,
                h,
            );
            let img = slint::Image::from_rgba8(buffer);
            let metadata_badge = format!("{} / {} × {} px / {}", ext.to_uppercase(), orig_w, orig_h, file_size);

            return FilePreviewData {
                file_name,
                file_path,
                file_size,
                metadata_badge,
                file_icon: "🖼️".to_string(),
                view_mode: ViewMode::Image,
                image: Some(img),
                image_width: orig_w,
                image_height: orig_h,
                has_transparency: has_alpha,
                code_lines: Vec::new(),
                code_language: String::new(),
                code_stats: String::new(),
                raw_text: String::new(),
                code_ext: String::new(),
                zip_entries: Vec::new(),
                zip_summary: String::new(),
                folder_items_count: 0,
                folder_total_size: String::new(),
                folder_tag: String::new(),
                folder_details: String::new(),
                media_title: String::new(),
                media_info: String::new(),
                action_button_text: "Открыть".to_string(),
            };
        }
    }

    // 4. Текстовые файлы, конфиги, код и dotfiles (с лимитом 256 КБ, UTF-16 LE/BE, UTF-8, CP_ACP)
    let file_stem_or_name = path
        .file_name()
        .and_then(|f| f.to_str())
        .unwrap_or("");

    let is_known_binary = matches!(
        ext.as_str(),
        "pdf" | "zip" | "rar" | "7z" | "tar" | "gz" | "docx" | "doc" | "pptx" | "ppt"
            | "xlsx" | "xls" | "odt" | "ods" | "odp" | "mp3" | "wav" | "flac" | "aac"
            | "m4a" | "ogg" | "wma" | "mp4" | "mkv" | "avi" | "mov" | "webm" | "wmv"
            | "flv" | "exe" | "dll" | "bin" | "pdb" | "iso" | "msi"
    );

    if !is_img && !is_known_binary {
        if let Ok(file) = fs::File::open(path) {
            let mut bytes = Vec::new();
            if file.take(MAX_TEXT_PREVIEW_BYTES).read_to_end(&mut bytes).is_ok() {
                let has_utf16_bom = (bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xFE)
                    || (bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF);
                let check_len = bytes.len().min(1024);
                let is_binary = !has_utf16_bom && bytes[..check_len].contains(&0);

                if !is_binary {
                    let encoding_label = if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xFE {
                        "UTF-16 LE"
                    } else if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
                        "UTF-16 BE"
                    } else if std::str::from_utf8(&bytes).is_ok() {
                        "UTF-8"
                    } else {
                        "ANSI"
                    };

                    let text_content = decode_ini_bytes(&bytes);
                    let total_lines = text_content.lines().count().max(1);
                    let lang = detect_language(&ext, file_stem_or_name);
                    let truncated_note = if file_size_bytes > MAX_TEXT_PREVIEW_BYTES {
                        " (первые 256 КБ)"
                    } else {
                        ""
                    };
                    let code_stats = format!("{total_lines} строк / {file_size} / {encoding_label}{truncated_note}");
                    let metadata_badge = format!("{lang} / {code_stats}");
                    let code_lines = highlight_code_text(&text_content, &ext, file_stem_or_name, 300);

                    return FilePreviewData {
                        file_name,
                        file_path,
                        file_size,
                        metadata_badge,
                        file_icon: get_code_icon(&ext, file_stem_or_name),
                        view_mode: ViewMode::Code,
                        image: None,
                        image_width: 0,
                        image_height: 0,
                        has_transparency: false,
                        code_lines,
                        code_language: lang.to_string(),
                        code_stats,
                        raw_text: text_content,
                        code_ext: ext,
                        zip_entries: Vec::new(),
                        zip_summary: String::new(),
                        folder_items_count: 0,
                        folder_total_size: String::new(),
                        folder_tag: String::new(),
                        folder_details: String::new(),
                        media_title: String::new(),
                        media_info: String::new(),
                        action_button_text: "Открыть".to_string(),
                    };
                }
            }
        }
    }

    // 5. PDF Документы
    if ext == "pdf" {
        let pages_count = detect_pdf_page_count(path);
        let pages_str = if let Some(p) = pages_count {
            format!(" / {} стр.", p)
        } else {
            String::new()
        };
        let metadata_badge = format!("PDF{} / {}", pages_str, file_size);

        if let Some((pdf_img, w, h)) = render_pdf_first_page(path) {
            return make_visual_preview(
                file_name,
                file_path,
                file_size,
                metadata_badge,
                "📑",
                ViewMode::Pdf,
                pdf_img,
                w,
                h,
                "Открыть PDF",
            );
        }

        if let Some((pdf_img, w, h)) = extract_shell_thumbnail(path, 1200) {
            return make_visual_preview(
                file_name,
                file_path,
                file_size,
                metadata_badge,
                "📑",
                ViewMode::Pdf,
                pdf_img,
                w,
                h,
                "Открыть PDF",
            );
        }

        return make_generic_preview(
            file_name,
            file_path,
            file_size.clone(),
            metadata_badge,
            "📑".to_string(),
            format!("Документ PDF{} / {}", pages_str, file_size),
            "Открыть PDF".to_string(),
        );
    }

    // 6. PowerPoint Презентации (.pptx, .ppt)
    if ext == "pptx" || ext == "ppt" {
        let slides = get_pptx_slide_count(path);
        let slides_str = if let Some(s) = slides {
            format!(" / {} слайдов", s)
        } else {
            String::new()
        };
        let metadata_badge = format!("PowerPoint{} / {}", slides_str, file_size);

        if let Some((ppt_img, w, h)) = extract_zip_thumbnail(path).or_else(|| extract_shell_thumbnail(path, 1200)) {
            return make_visual_preview(
                file_name,
                file_path,
                file_size,
                metadata_badge,
                "📙",
                ViewMode::Image,
                ppt_img,
                w,
                h,
                "Открыть в PowerPoint",
            );
        }

        if ext == "pptx" {
            if let Some(doc_text) = extract_office_preview_text(path, "pptx") {
                return make_extracted_text_preview(
                    file_name,
                    file_path,
                    file_size,
                    "PowerPoint XML",
                    metadata_badge,
                    "📙",
                    doc_text,
                    "Открыть в PowerPoint",
                );
            }
        }

        return make_generic_preview(
            file_name,
            file_path,
            file_size.clone(),
            metadata_badge,
            "📙".to_string(),
            format!("Презентация PowerPoint{} / {}", slides_str, file_size),
            "Открыть в PowerPoint".to_string(),
        );
    }

    // 7. Word и ODF Документы (.docx, .doc, .odt)
    if matches!(ext.as_str(), "docx" | "doc" | "odt") {
        let pages = if ext == "docx" { get_docx_page_count(path) } else { None };
        let pages_str = if let Some(p) = pages {
            format!(" / {} стр.", p)
        } else {
            String::new()
        };
        let doc_label = if ext == "odt" { "ODT Документ" } else { "Word" };
        let metadata_badge = format!("{}{} / {}", doc_label, pages_str, file_size);
        let open_label = if ext == "odt" { "Открыть документ" } else { "Открыть в Word" };

        if let Some((word_img, w, h)) = extract_zip_thumbnail(path).or_else(|| extract_shell_thumbnail(path, 1200)) {
            return make_visual_preview(
                file_name,
                file_path,
                file_size,
                metadata_badge,
                "📘",
                ViewMode::Pdf,
                word_img,
                w,
                h,
                open_label,
            );
        }

        if ext == "docx" || ext == "odt" {
            if let Some(doc_text) = extract_office_preview_text(path, &ext) {
                return make_extracted_text_preview(
                    file_name,
                    file_path,
                    file_size,
                    if ext == "odt" { "OpenDocument XML" } else { "Word XML" },
                    metadata_badge,
                    "📘",
                    doc_text,
                    open_label,
                );
            }
        }

        return make_generic_preview(
            file_name,
            file_path,
            file_size.clone(),
            metadata_badge,
            "📘".to_string(),
            format!("Документ {}{} / {}", doc_label, pages_str, file_size),
            open_label.to_string(),
        );
    }

    // 8. Excel / Таблицы (.xlsx, .xls, .ods)
    if matches!(ext.as_str(), "xlsx" | "xls" | "ods") {
        let sheet_label = if ext == "ods" { "ODS Таблица" } else { "Excel" };
        let metadata_badge = format!("{} / {}", sheet_label, file_size);
        let open_label = if ext == "ods" { "Открыть таблицу" } else { "Открыть в Excel" };

        if let Some((xls_img, w, h)) = extract_zip_thumbnail(path).or_else(|| extract_shell_thumbnail(path, 1200)) {
            return make_visual_preview(
                file_name,
                file_path,
                file_size,
                metadata_badge,
                "📗",
                ViewMode::Pdf,
                xls_img,
                w,
                h,
                open_label,
            );
        }

        if ext == "xlsx" || ext == "ods" {
            if let Some(sheet_text) = extract_office_preview_text(path, &ext) {
                return make_extracted_text_preview(
                    file_name,
                    file_path,
                    file_size,
                    if ext == "ods" { "ODS Таблица" } else { "Excel XML" },
                    metadata_badge,
                    "📗",
                    sheet_text,
                    open_label,
                );
            }
        }

        return make_generic_preview(
            file_name,
            file_path,
            file_size.clone(),
            metadata_badge,
            "📗".to_string(),
            format!("Таблица {} / {}", sheet_label, file_size),
            open_label.to_string(),
        );
    }

    // 9. Аудио и Видео
    let is_audio = matches!(ext.as_str(), "mp3" | "wav" | "flac" | "aac" | "m4a" | "ogg" | "wma");
    let is_video = matches!(ext.as_str(), "mp4" | "mkv" | "avi" | "mov" | "webm" | "wmv" | "flv");

    if is_audio || is_video {
        let (thumb, w, h) = extract_shell_thumbnail(path, 800)
            .map(|(img, w, h)| (Some(img), w, h))
            .unwrap_or((None, 0, 0));

        let metadata_badge = format!("{} / {}", ext.to_uppercase(), file_size);
        let media_info = format!("Формат .{} / Размер {}", ext.to_uppercase(), file_size);

        return FilePreviewData {
            file_name: file_name.clone(),
            file_path,
            file_size,
            metadata_badge,
            file_icon: if is_audio { "🎵".to_string() } else { "🎬".to_string() },
            view_mode: if thumb.is_some() && is_video { ViewMode::Image } else { ViewMode::Media },
            image: thumb,
            image_width: w,
            image_height: h,
            has_transparency: false,
            code_lines: Vec::new(),
            code_language: String::new(),
            code_stats: String::new(),
            raw_text: String::new(),
            code_ext: String::new(),
            zip_entries: Vec::new(),
            zip_summary: String::new(),
            folder_items_count: 0,
            folder_total_size: String::new(),
            folder_tag: String::new(),
            folder_details: String::new(),
            media_title: file_name,
            media_info,
            action_button_text: "Воспроизвести".to_string(),
        };
    }

    // 10. Настоящий Thumbnail для других типов файлов (только если настоящий, никогда не иконка!)
    if let Some((thumb, w, h)) = extract_shell_thumbnail(path, 800) {
        let metadata_badge = format!("{} / {}", ext.to_uppercase(), file_size);
        return make_visual_preview(
            file_name,
            file_path,
            file_size,
            metadata_badge,
            "📄",
            ViewMode::Image,
            thumb,
            w,
            h,
            "Открыть",
        );
    }

    // 11. Общий fallback: Чистая информационная карточка (без растянутых иконок)
    let ext_label = if ext.is_empty() {
        "Файл".to_string()
    } else {
        ext.to_uppercase()
    };
    let metadata_badge = format!("{ext_label} / {file_size}");
    make_generic_preview(
        file_name,
        file_path,
        file_size.clone(),
        metadata_badge,
        "📄".to_string(),
        format!(
            "Файл {} / {}",
            if ext.is_empty() { "без расширения".to_string() } else { ext.to_uppercase() },
            file_size
        ),
        "Открыть файл".to_string(),
    )
}

fn make_visual_preview(
    file_name: String,
    file_path: String,
    file_size: String,
    metadata_badge: String,
    file_icon: &str,
    view_mode: ViewMode,
    image: slint::Image,
    image_width: u32,
    image_height: u32,
    action_button_text: &str,
) -> FilePreviewData {
    FilePreviewData {
        file_name,
        file_path,
        file_size,
        metadata_badge,
        file_icon: file_icon.to_string(),
        view_mode,
        image: Some(image),
        image_width,
        image_height,
        has_transparency: false,
        code_lines: Vec::new(),
        code_language: String::new(),
        code_stats: String::new(),
        raw_text: String::new(),
        code_ext: String::new(),
        zip_entries: Vec::new(),
        zip_summary: String::new(),
        folder_items_count: 0,
        folder_total_size: String::new(),
        folder_tag: String::new(),
        folder_details: String::new(),
        media_title: String::new(),
        media_info: String::new(),
        action_button_text: action_button_text.to_string(),
    }
}

fn make_extracted_text_preview(
    file_name: String,
    file_path: String,
    file_size: String,
    language_label: &str,
    metadata_badge: String,
    file_icon: &str,
    text: String,
    action_button_text: &str,
) -> FilePreviewData {
    let total_lines = text.lines().count().max(1);
    let code_lines = highlight_code_text(&text, "txt", &file_name, 300);
    let code_stats = format!("{total_lines} строк текста / {file_size}");
    FilePreviewData {
        file_name,
        file_path,
        file_size,
        metadata_badge,
        file_icon: file_icon.to_string(),
        view_mode: ViewMode::Code,
        image: None,
        image_width: 0,
        image_height: 0,
        has_transparency: false,
        code_lines,
        code_language: language_label.to_string(),
        code_stats,
        raw_text: text,
        code_ext: "txt".to_string(),
        zip_entries: Vec::new(),
        zip_summary: String::new(),
        folder_items_count: 0,
        folder_total_size: String::new(),
        folder_tag: String::new(),
        folder_details: String::new(),
        media_title: String::new(),
        media_info: String::new(),
        action_button_text: action_button_text.to_string(),
    }
}

// -------------------------------------------------------------
// Подсветка синтаксиса кода и поиск внутри текста (Ctrl+F)
// -------------------------------------------------------------
pub fn highlight_code_text(text: &str, ext: &str, file_name: &str, max_lines: usize) -> Vec<HighlightLineData> {
    let mut lines = Vec::new();
    let keywords = get_keywords_for_ext(ext, file_name);

    for (idx, line) in text.lines().take(max_lines).enumerate() {
        let line_num = idx + 1;
        let spans = tokenize_line(line, ext, file_name, keywords);
        lines.push(HighlightLineData {
            line_number: line_num,
            spans,
        });
    }

    lines
}

pub fn filter_code_lines(
    raw_text: &str,
    ext: &str,
    file_name: &str,
    query: &str,
    max_lines: usize,
) -> Vec<HighlightLineData> {
    let q = query.trim();
    if q.is_empty() {
        return highlight_code_text(raw_text, ext, file_name, max_lines);
    }

    let q_lower = q.to_lowercase();
    let mut lines = Vec::new();
    for (idx, line) in raw_text.lines().enumerate() {
        if lines.len() >= max_lines {
            break;
        }
        let line_lower = line.to_lowercase();
        if !line_lower.contains(&q_lower) {
            continue;
        }

        let spans = highlight_search_matches(line, &q_lower);
        lines.push(HighlightLineData {
            line_number: idx + 1,
            spans,
        });
    }
    lines
}

fn highlight_search_matches(line: &str, q_lower: &str) -> Vec<HighlightSpanData> {
    let line_lower = line.to_lowercase();
    let mut spans = Vec::new();
    let mut cursor = 0usize;

    for (rel_idx, _) in line_lower.match_indices(q_lower) {
        if rel_idx > cursor && line.is_char_boundary(cursor) && line.is_char_boundary(rel_idx) {
            spans.push(HighlightSpanData {
                text: line[cursor..rel_idx].to_string(),
                color_rgb: [212, 212, 216],
            });
        }
        let end_idx = (rel_idx + q_lower.len()).min(line.len());
        if line.is_char_boundary(rel_idx) && line.is_char_boundary(end_idx) {
            spans.push(HighlightSpanData {
                text: line[rel_idx..end_idx].to_string(),
                color_rgb: [251, 191, 36], // Bright amber highlight
            });
            cursor = end_idx;
        }
    }

    if cursor < line.len() && line.is_char_boundary(cursor) {
        spans.push(HighlightSpanData {
            text: line[cursor..].to_string(),
            color_rgb: [212, 212, 216],
        });
    }

    if spans.is_empty() {
        spans.push(HighlightSpanData {
            text: line.to_string(),
            color_rgb: [212, 212, 216],
        });
    }
    spans
}

fn get_keywords_for_ext(ext: &str, file_name: &str) -> &'static [&'static str] {
    if file_name == "Dockerfile" {
        return &[
            "FROM", "RUN", "CMD", "LABEL", "EXPOSE", "ENV", "ADD", "COPY",
            "ENTRYPOINT", "VOLUME", "USER", "WORKDIR", "ARG", "ONBUILD", "STOPSIGNAL",
            "HEALTHCHECK", "SHELL", "AS",
        ];
    }
    match ext {
        "py" | "pyw" => &[
            "import", "from", "def", "class", "return", "if", "else", "elif", "for", "while",
            "try", "except", "finally", "with", "as", "in", "is", "not", "and", "or", "lambda",
            "yield", "pass", "break", "continue", "raise", "assert", "global", "nonlocal", "async",
            "await", "True", "False", "None", "self",
        ],
        "rs" => &[
            "fn", "let", "mut", "pub", "struct", "enum", "impl", "use", "mod", "match", "if",
            "else", "return", "for", "in", "while", "loop", "as", "crate", "self", "Self",
            "super", "where", "async", "await", "trait", "type", "const", "static", "move",
            "ref", "true", "false", "unsafe", "dyn",
        ],
        "js" | "mjs" | "cjs" | "ts" | "mts" | "cts" | "jsx" | "tsx" => &[
            "import", "export", "from", "default", "function", "const", "let", "var", "return",
            "if", "else", "for", "while", "class", "interface", "type", "async", "await", "try",
            "catch", "finally", "new", "this", "typeof", "instanceof", "true", "false", "null",
            "undefined", "yield", "switch", "case", "break", "continue", "throw",
        ],
        "c" | "cpp" | "h" | "hpp" | "cc" | "cxx" => &[
            "int", "char", "void", "bool", "float", "double", "auto", "const", "static", "struct",
            "class", "enum", "union", "namespace", "using", "include", "template", "typename",
            "if", "else", "for", "while", "do", "switch", "case", "break", "continue", "return",
            "new", "delete", "nullptr", "true", "false", "public", "private", "protected",
        ],
        "sh" | "bash" | "zsh" | "ps1" => &[
            "if", "then", "else", "elif", "fi", "for", "in", "do", "done", "case", "esac", "while",
            "return", "exit", "function", "local", "echo", "param", "process",
        ],
        _ => &[],
    }
}

fn tokenize_line(line: &str, ext: &str, file_name: &str, keywords: &[&str]) -> Vec<HighlightSpanData> {
    if line.is_empty() {
        return vec![HighlightSpanData {
            text: " ".to_string(),
            color_rgb: [228, 228, 231],
        }];
    }

    let trimmed = line.trim_start();
    // 1. Строчные комментарии (# для Python, Shell, YAML, TOML, .env, .gitignore, Dockerfile)
    if (ext == "py" || ext == "sh" || ext == "bash" || ext == "yaml" || ext == "yml" || ext == "toml" || ext == "env" || file_name.starts_with(".env") || file_name.starts_with(".git") || file_name == "Dockerfile")
        && trimmed.starts_with('#')
    {
        return vec![HighlightSpanData {
            text: line.to_string(),
            color_rgb: [113, 113, 122],
        }];
    }
    if (ext == "rs" || ext == "js" || ext == "ts" || ext == "jsx" || ext == "tsx" || ext == "c" || ext == "cpp")
        && trimmed.starts_with("//")
    {
        return vec![HighlightSpanData {
            text: line.to_string(),
            color_rgb: [113, 113, 122],
        }];
    }

    // 2. Специальный парсинг для конфигураций .env (KEY=VALUE)
    if (file_name.starts_with(".env") || ext == "env") && line.contains('=') {
        if let Some((k, v)) = line.split_once('=') {
            return vec![
                HighlightSpanData {
                    text: k.to_string(),
                    color_rgb: [192, 132, 252], // фиолетовый для ключа переменной
                },
                HighlightSpanData {
                    text: "=".to_string(),
                    color_rgb: [228, 228, 231],
                },
                HighlightSpanData {
                    text: v.to_string(),
                    color_rgb: [134, 239, 172], // мягкий зеленый для значения
                },
            ];
        }
    }

    let mut spans = Vec::new();
    let chars: Vec<char> = line.chars().collect();
    let len = chars.len();
    let mut i = 0;

    while i < len {
        let ch = chars[i];

        // Пробельные символы
        if ch.is_whitespace() {
            let start = i;
            while i < len && chars[i].is_whitespace() {
                i += 1;
            }
            let s: String = chars[start..i].iter().collect();
            spans.push(HighlightSpanData {
                text: s,
                color_rgb: [228, 228, 231],
            });
            continue;
        }

        // Комментарии посреди строки
        if (ext == "py" || ext == "sh" || ext == "yaml" || ext == "toml") && ch == '#' {
            let s: String = chars[i..].iter().collect();
            spans.push(HighlightSpanData {
                text: s,
                color_rgb: [113, 113, 122],
            });
            break;
        }
        if (ext == "rs" || ext == "js" || ext == "ts" || ext == "c" || ext == "cpp")
            && ch == '/'
            && i + 1 < len
            && chars[i + 1] == '/'
        {
            let s: String = chars[i..].iter().collect();
            spans.push(HighlightSpanData {
                text: s,
                color_rgb: [113, 113, 122],
            });
            break;
        }

        // Строковые литералы: "..." или '...'
        if ch == '"' || ch == '\'' || ch == '`' {
            let quote = ch;
            let start = i;
            i += 1;
            while i < len {
                if chars[i] == '\\' && i + 1 < len {
                    i += 2;
                } else if chars[i] == quote {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            let s: String = chars[start..i].iter().collect();
            spans.push(HighlightSpanData {
                text: s,
                color_rgb: [74, 222, 128], // зеленый для строк
            });
            continue;
        }

        // Числа
        if ch.is_ascii_digit() {
            let start = i;
            while i < len && (chars[i].is_ascii_alphanumeric() || chars[i] == '.' || chars[i] == '_') {
                i += 1;
            }
            let s: String = chars[start..i].iter().collect();
            spans.push(HighlightSpanData {
                text: s,
                color_rgb: [251, 146, 60], // оранжевый для чисел
            });
            continue;
        }

        // Идентификаторы и ключевые слова
        if ch.is_alphabetic() || ch == '_' {
            let start = i;
            while i < len && (chars[i].is_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();

            let mut next_is_paren = false;
            let mut j = i;
            while j < len && chars[j].is_whitespace() {
                j += 1;
            }
            if j < len && chars[j] == '(' {
                next_is_paren = true;
            }

            if keywords.contains(&word.as_str()) {
                spans.push(HighlightSpanData {
                    text: word,
                    color_rgb: [192, 132, 252], // фиолетовый для ключевых слов
                });
            } else if next_is_paren {
                spans.push(HighlightSpanData {
                    text: word,
                    color_rgb: [96, 165, 250], // синий для вызова функций
                });
            } else if word.chars().next().map(|c| c.is_uppercase()).unwrap_or(false) {
                spans.push(HighlightSpanData {
                    text: word,
                    color_rgb: [56, 189, 248], // бирюзовый для классов/типов
                });
            } else {
                spans.push(HighlightSpanData {
                    text: word,
                    color_rgb: [228, 228, 231],
                });
            }
            continue;
        }

        // Прочие знаки препинания и операторы
        spans.push(HighlightSpanData {
            text: ch.to_string(),
            color_rgb: [228, 228, 231],
        });
        i += 1;
    }

    spans
}

// -------------------------------------------------------------
// Превью папок (реальный размер + содержимое + теги)
// -------------------------------------------------------------
fn load_folder_preview(
    path: &Path,
    file_name: String,
    file_path: String,
    size_service: Option<&FolderSizeService>,
) -> FilePreviewData {
    let mut entries = Vec::new();
    let mut items_count = 0usize;
    let mut direct_bytes = 0u64;

    if let Ok(dir_entries) = fs::read_dir(path) {
        let mut raw_items: Vec<(bool, String, u64)> = Vec::new();
        for entry in dir_entries.flatten() {
            items_count += 1;
            let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
            let name = entry.file_name().to_string_lossy().to_string();
            let size = if is_dir { 0 } else { entry.metadata().map(|m| m.len()).unwrap_or(0) };
            if !is_dir {
                direct_bytes += size;
            }
            raw_items.push((is_dir, name, size));
        }

        // Сортировка: сначала папки, затем файлы
        raw_items.sort_by(|a, b| {
            if a.0 != b.0 {
                b.0.cmp(&a.0)
            } else {
                a.1.to_lowercase().cmp(&b.1.to_lowercase())
            }
        });

        for (is_dir, name, size) in raw_items.into_iter().take(100) {
            entries.push(ZipEntryData {
                name,
                size_formatted: if is_dir { "Папка".to_string() } else { format_file_size(size) },
                is_dir,
            });
        }
    }

    let calc_res = match size_service {
        Some(svc) => svc.get_or_compute(path),
        None => calculate_folder_size(path, &FolderSizeOptions::default()),
    };
    let total_bytes = calc_res.bytes.max(direct_bytes);
    let total_size = if calc_res.bytes >= direct_bytes {
        format_size_human(total_bytes)
    } else {
        format_file_size(total_bytes)
    };

    let tag = FolderRegistry::load()
        .find_by_path(path)
        .map(|r| r.display_tags())
        .unwrap_or_default();

    let tag_badge = if !tag.is_empty() {
        format!(" / Тег: {}", tag)
    } else {
        String::new()
    };
    let metadata_badge = format!("Папка / {} элементов / {}{}", items_count, total_size, tag_badge);
    let zip_summary = format!("Содержимое папки / {} элементов / Общий размер: {}", items_count, total_size);

    FilePreviewData {
        file_name,
        file_path,
        file_size: total_size.clone(),
        metadata_badge,
        file_icon: "📁".to_string(),
        view_mode: ViewMode::Folder,
        image: None,
        image_width: 0,
        image_height: 0,
        has_transparency: false,
        code_lines: Vec::new(),
        code_language: String::new(),
        code_stats: String::new(),
        raw_text: String::new(),
        code_ext: String::new(),
        zip_entries: entries,
        zip_summary,
        folder_items_count: items_count,
        folder_total_size: total_size,
        folder_tag: tag,
        folder_details: String::new(),
        media_title: String::new(),
        media_info: String::new(),
        action_button_text: "Открыть".to_string(),
    }
}

// -------------------------------------------------------------
// Превью ZIP-архивов
// -------------------------------------------------------------
fn load_zip_preview(
    path: &Path,
    file_name: &str,
    file_path: &str,
    file_size: &str,
) -> Option<FilePreviewData> {
    let file = fs::File::open(path).ok()?;
    let mut archive = zip::ZipArchive::new(file).ok()?;
    let total_len = archive.len();
    let mut entries = Vec::new();
    let mut total_uncompressed_bytes = 0u64;

    for i in 0..total_len {
        if let Ok(item) = archive.by_index(i) {
            let is_dir = item.is_dir();
            let size = item.size();
            total_uncompressed_bytes += size;

            if entries.len() < 50 {
                entries.push(ZipEntryData {
                    name: item.name().to_string(),
                    size_formatted: if is_dir { String::new() } else { format_file_size(size) },
                    is_dir,
                });
            }
        }
    }

    let uncompressed_size = format_file_size(total_uncompressed_bytes);
    let metadata_badge = format!("ZIP / {} файлов / {}", total_len, file_size);
    let zip_summary = format!("Всего файлов: {} / Размер без сжатия: {}", total_len, uncompressed_size);

    Some(FilePreviewData {
        file_name: file_name.to_string(),
        file_path: file_path.to_string(),
        file_size: file_size.to_string(),
        metadata_badge,
        file_icon: "📦".to_string(),
        view_mode: ViewMode::Zip,
        image: None,
        image_width: 0,
        image_height: 0,
        has_transparency: false,
        code_lines: Vec::new(),
        code_language: String::new(),
        code_stats: String::new(),
        raw_text: String::new(),
        code_ext: String::new(),
        zip_entries: entries,
        zip_summary,
        folder_items_count: 0,
        folder_total_size: String::new(),
        folder_tag: String::new(),
        folder_details: String::new(),
        media_title: String::new(),
        media_info: String::new(),
        action_button_text: "Открыть".to_string(),
    })
}

// -------------------------------------------------------------
// Извлечение текста Office / ODF XML при отсутствии эскиза
// -------------------------------------------------------------
const MAX_OFFICE_XML_BYTES: u64 = 512 * 1024;
const MAX_OFFICE_PREVIEW_CHARS: usize = 32 * 1024;

fn read_zip_entry_text<R: Read + std::io::Seek>(
    archive: &mut zip::ZipArchive<R>,
    entry_name: &str,
) -> Option<String> {
    let entry = archive.by_name(entry_name).ok()?;
    let mut buf = Vec::new();
    entry.take(MAX_OFFICE_XML_BYTES).read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn decode_xml_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp..];
        if let Some(semi) = after.find(';') {
            let entity = &after[1..semi];
            let decoded = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ if entity.starts_with('#') => {
                    let num_str = &entity[1..];
                    let code = if let Some(hex) = num_str.strip_prefix('x').or_else(|| num_str.strip_prefix('X')) {
                        u32::from_str_radix(hex, 16).ok()
                    } else {
                        num_str.parse::<u32>().ok()
                    };
                    code.and_then(char::from_u32)
                }
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push(ch);
                rest = &after[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = &after[1..];
    }
    out.push_str(rest);
    out
}

fn extract_xml_paragraphs(xml: &str, break_tags: &[&str], max_chars: usize) -> String {
    let mut out = String::new();
    let mut pos = 0usize;
    let bytes = xml.as_bytes();

    while pos < bytes.len() && out.len() < max_chars {
        if let Some(lt_rel) = xml[pos..].find('<') {
            let text_chunk = &xml[pos..pos + lt_rel];
            if !text_chunk.is_empty() {
                out.push_str(&decode_xml_entities(text_chunk));
            }
            let tag_start = pos + lt_rel + 1;
            if let Some(gt_rel) = xml[tag_start..].find('>') {
                let tag_body = xml[tag_start..tag_start + gt_rel].trim();
                let tag_name = tag_body
                    .split(|c: char| c.is_whitespace() || c == '>')
                    .next()
                    .unwrap_or("");
                if break_tags.iter().any(|b| tag_name.eq_ignore_ascii_case(b)) {
                    if !out.ends_with('\n') && !out.is_empty() {
                        out.push('\n');
                    }
                } else if tag_name == "w:tab" && !out.ends_with('\t') {
                    out.push('\t');
                }
                pos = tag_start + gt_rel + 1;
            } else {
                break;
            }
        } else {
            out.push_str(&decode_xml_entities(&xml[pos..]));
            break;
        }
    }

    out.lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn extract_xlsx_shared_strings(xml: &str) -> Vec<String> {
    let mut strings = Vec::new();
    let mut rest = xml;
    while let Some(si_start) = rest.find("<si") {
        let after_si = &rest[si_start..];
        let Some(gt) = after_si.find('>') else {
            break;
        };
        let body = &after_si[gt + 1..];
        let Some(si_end) = body.find("</si>") else {
            break;
        };
        let item_text = extract_xml_paragraphs(&body[..si_end], &[], 4096)
            .replace('\n', " ");
        strings.push(item_text);
        rest = &body[si_end + 5..];
    }
    strings
}

fn extract_xlsx_sheet_rows(xml: &str, shared: &[String], max_rows: usize) -> String {
    let mut rows_out = Vec::new();
    let mut rest = xml;

    while rows_out.len() < max_rows {
        let Some(r_start) = rest.find("<row") else {
            break;
        };
        let after_r = &rest[r_start..];
        let Some(r_gt) = after_r.find('>') else {
            break;
        };
        let body = &after_r[r_gt + 1..];
        let Some(r_end) = body.find("</row>") else {
            break;
        };
        let row_xml = &body[..r_end];
        rest = &body[r_end + 6..];

        let mut cells = Vec::new();
        let mut cell_rest = row_xml;
        while let Some(c_start) = cell_rest.find("<c") {
            let after_c = &cell_rest[c_start..];
            let Some(c_gt) = after_c.find('>') else {
                break;
            };
            let open_tag = &after_c[..c_gt];
            if open_tag.ends_with('/') {
                cell_rest = &after_c[c_gt + 1..];
                continue;
            }
            let c_body = &after_c[c_gt + 1..];
            let Some(c_end) = c_body.find("</c>") else {
                break;
            };
            let cell_inner = &c_body[..c_end];
            cell_rest = &c_body[c_end + 4..];

            let is_shared = open_tag.contains("t=\"s\"") || open_tag.contains("t='s'");
            let val = if let Some(v_start) = cell_inner.find("<v>") {
                let sub = &cell_inner[v_start + 3..];
                let raw = sub.find("</v>").map(|e| &sub[..e]).unwrap_or("");
                if is_shared {
                    raw.trim()
                        .parse::<usize>()
                        .ok()
                        .and_then(|idx| shared.get(idx).cloned())
                        .unwrap_or_else(|| raw.to_string())
                } else {
                    decode_xml_entities(raw)
                }
            } else {
                extract_xml_paragraphs(cell_inner, &[], 512)
            };

            if !val.trim().is_empty() {
                cells.push(val.trim().to_string());
            }
        }

        if !cells.is_empty() {
            rows_out.push(cells.join(" | "));
        }
    }

    rows_out.join("\n")
}

pub fn extract_office_preview_text(path: &Path, ext: &str) -> Option<String> {
    let file = fs::File::open(path).ok()?;
    let mut archive = zip::ZipArchive::new(file).ok()?;

    let result = match ext {
        "docx" => {
            let xml = read_zip_entry_text(&mut archive, "word/document.xml")?;
            extract_xml_paragraphs(&xml, &["/w:p", "/w:tr", "w:br", "w:cr"], MAX_OFFICE_PREVIEW_CHARS)
        }
        "odt" => {
            let xml = read_zip_entry_text(&mut archive, "content.xml")?;
            extract_xml_paragraphs(&xml, &["/text:p", "/text:h", "/table:table-row", "text:line-break"], MAX_OFFICE_PREVIEW_CHARS)
        }
        "ods" => {
            let xml = read_zip_entry_text(&mut archive, "content.xml")?;
            extract_xml_paragraphs(&xml, &["/table:table-row", "/text:p"], MAX_OFFICE_PREVIEW_CHARS)
        }
        "pptx" => {
            let mut slide_names: Vec<(usize, String)> = Vec::new();
            for i in 0..archive.len() {
                if let Ok(item) = archive.by_index(i) {
                    let name = item.name().to_string();
                    if let Some(rest) = name.strip_prefix("ppt/slides/slide") {
                        if let Some(num_str) = rest.strip_suffix(".xml") {
                            if let Ok(num) = num_str.parse::<usize>() {
                                slide_names.push((num, name));
                            }
                        }
                    }
                }
            }
            slide_names.sort_by_key(|(n, _)| *n);
            let mut slides_text = Vec::new();
            for (num, name) in slide_names.into_iter().take(25) {
                if let Some(xml) = read_zip_entry_text(&mut archive, &name) {
                    let body = extract_xml_paragraphs(&xml, &["/a:p", "a:br"], 4096);
                    if !body.is_empty() {
                        slides_text.push(format!("--- Слайд {num} ---\n{body}"));
                    }
                }
            }
            slides_text.join("\n\n")
        }
        "xlsx" => {
            let shared = read_zip_entry_text(&mut archive, "xl/sharedStrings.xml")
                .map(|x| extract_xlsx_shared_strings(&x))
                .unwrap_or_default();
            let mut sheets: Vec<(usize, String)> = Vec::new();
            for i in 0..archive.len() {
                if let Ok(item) = archive.by_index(i) {
                    let name = item.name().to_string();
                    if let Some(rest) = name.strip_prefix("xl/worksheets/sheet") {
                        if let Some(num_str) = rest.strip_suffix(".xml") {
                            if let Ok(num) = num_str.parse::<usize>() {
                                sheets.push((num, name));
                            }
                        }
                    }
                }
            }
            sheets.sort_by_key(|(n, _)| *n);
            let mut sheets_text = Vec::new();
            for (num, name) in sheets.into_iter().take(5) {
                if let Some(xml) = read_zip_entry_text(&mut archive, &name) {
                    let body = extract_xlsx_sheet_rows(&xml, &shared, 120);
                    if !body.is_empty() {
                        sheets_text.push(format!("--- Лист {num} ---\n{body}"));
                    }
                }
            }
            sheets_text.join("\n\n")
        }
        _ => return None,
    };

    if result.trim().is_empty() {
        None
    } else {
        Some(result)
    }
}

// -------------------------------------------------------------
// Вспомогательные функции
// -------------------------------------------------------------
fn detect_pdf_page_count(path: &Path) -> Option<usize> {
    let bytes = fs::read(path).ok()?;
    let content = String::from_utf8_lossy(&bytes);
    for part in content.split("/Count") {
        let trimmed = part.trim_start();
        let num_str: String = trimmed.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(n) = num_str.parse::<usize>() {
            if n > 0 && n < 10000 {
                return Some(n);
            }
        }
    }
    None
}


fn get_docx_page_count(path: &Path) -> Option<usize> {
    let file = fs::File::open(path).ok()?;
    let mut archive = zip::ZipArchive::new(file).ok()?;
    let mut app_xml = archive.by_name("docProps/app.xml").ok()?;
    use std::io::Read;
    let mut content = String::new();
    app_xml.read_to_string(&mut content).ok()?;

    if let Some(start) = content.find("<Pages>") {
        let sub = &content[start + 7..];
        if let Some(end) = sub.find("</Pages>") {
            return sub[..end].trim().parse::<usize>().ok();
        }
    }
    None
}

fn get_pptx_slide_count(path: &Path) -> Option<usize> {
    let file = fs::File::open(path).ok()?;
    let mut archive = zip::ZipArchive::new(file).ok()?;
    let mut app_xml = archive.by_name("docProps/app.xml").ok()?;
    use std::io::Read;
    let mut content = String::new();
    app_xml.read_to_string(&mut content).ok()?;

    if let Some(start) = content.find("<Slides>") {
        let sub = &content[start + 8..];
        if let Some(end) = sub.find("</Slides>") {
            return sub[..end].trim().parse::<usize>().ok();
        }
    }
    None
}

fn detect_language(ext: &str, file_name: &str) -> &'static str {
    if file_name.starts_with(".env") || ext == "env" {
        return "Environment Config";
    }
    if file_name.starts_with(".git") || ext == "gitignore" {
        return "Git Config";
    }
    if file_name == "Dockerfile" {
        return "Dockerfile";
    }
    if file_name == "Makefile" {
        return "Makefile";
    }
    if file_name.starts_with("LICENSE") {
        return "License";
    }
    match ext {
        "rs" => "Rust",
        "py" | "pyw" => "Python",
        "js" | "mjs" | "cjs" => "JavaScript",
        "ts" | "mts" | "cts" => "TypeScript",
        "jsx" => "React JSX",
        "tsx" => "React TSX",
        "json" => "JSON",
        "toml" => "TOML",
        "yaml" | "yml" => "YAML",
        "xml" | "svg" => "XML",
        "html" | "htm" => "HTML",
        "css" | "scss" | "less" => "CSS",
        "c" | "h" => "C",
        "cpp" | "hpp" | "cc" | "cxx" => "C++",
        "cs" => "C#",
        "go" => "Go",
        "java" => "Java",
        "kt" => "Kotlin",
        "swift" => "Swift",
        "sql" => "SQL",
        "sh" | "bash" | "zsh" => "Shell Script",
        "ps1" | "psm1" => "PowerShell",
        "bat" | "cmd" => "Batch",
        "md" | "markdown" => "Markdown",
        "ini" | "cfg" | "conf" => "Config",
        "iss" => "Inno Setup",
        "log" => "Log",
        _ => "Текст",
    }
}

fn get_code_icon(ext: &str, file_name: &str) -> String {
    if file_name.starts_with(".env") || ext == "env" {
        return "🔒".to_string();
    }
    if file_name.starts_with(".git") || ext == "gitignore" {
        return "🐙".to_string();
    }
    if file_name == "Dockerfile" {
        return "🐳".to_string();
    }
    if file_name == "Makefile" {
        return "🛠️".to_string();
    }
    if file_name.starts_with("LICENSE") {
        return "⚖️".to_string();
    }
    match ext {
        "rs" => "🦀".to_string(),
        "py" | "pyw" => "🐍".to_string(),
        "js" | "mjs" | "ts" | "tsx" | "jsx" => "⚡".to_string(),
        "json" | "toml" | "yaml" | "yml" => "⚙️".to_string(),
        "md" | "markdown" => "📝".to_string(),
        "html" | "css" => "🌐".to_string(),
        _ => "📄".to_string(),
    }
}

pub fn extract_zip_thumbnail(path: &Path) -> Option<(slint::Image, u32, u32)> {
    let file = fs::File::open(path).ok()?;
    let mut archive = zip::ZipArchive::new(file).ok()?;

    let candidate_names = [
        "docProps/thumbnail.jpeg",
        "docProps/thumbnail.jpg",
        "docProps/thumbnail.png",
    ];

    let mut bytes = Vec::new();
    let mut found = false;
    for name in candidate_names {
        if let Ok(mut thumb_file) = archive.by_name(name) {
            use std::io::Read;
            if thumb_file.read_to_end(&mut bytes).is_ok() {
                found = true;
                break;
            }
        }
    }
    if !found || bytes.is_empty() {
        return None;
    }

    let dyn_img = image::load_from_memory(&bytes).ok()?;
    let (orig_w, orig_h) = (dyn_img.width(), dyn_img.height());
    let rgba = dyn_img.into_rgba8();
    let buffer = SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
        rgba.as_raw(),
        orig_w,
        orig_h,
    );
    Some((slint::Image::from_rgba8(buffer), orig_w, orig_h))
}

pub fn format_file_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{} Б", bytes)
    } else if bytes < 1024 * 1024 {
        format!("{:.1} КБ", bytes as f64 / 1024.0)
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.1} МБ", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.2} ГБ", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}

pub fn extract_shell_thumbnail(path: &Path, max_dim: i32) -> Option<(slint::Image, u32, u32)> {
    unsafe {
        let path_str = path.to_str()?;
        let path_hstring = HSTRING::from(path_str);
        let factory: IShellItemImageFactory = match SHCreateItemFromParsingName(&path_hstring, None) {
            Ok(f) => f,
            Err(_) => return None,
        };

        let size = SIZE { cx: max_dim, cy: max_dim };
        let hbitmap = match factory.GetImage(size, SIIGBF_THUMBNAILONLY) {
            Ok(h) => h,
            Err(_) => return None,
        };
        if hbitmap.0.is_null() {
            return None;
        }

        let res = hbitmap_to_slint_image(hbitmap);
        let _ = DeleteObject(hbitmap);
        res
    }
}

pub fn render_pdf_first_page(path: &Path) -> Option<(slint::Image, u32, u32)> {
    let abs = std::fs::canonicalize(path).ok()?;
    let path_str = abs.to_str()?;
    let clean = path_str.strip_prefix(r"\\?\").unwrap_or(path_str);
    let hpath = HSTRING::from(clean);

    let file = windows::Storage::StorageFile::GetFileFromPathAsync(&hpath).ok()?.get().ok()?;
    let doc = windows::Data::Pdf::PdfDocument::LoadFromFileAsync(&file).ok()?.get().ok()?;
    if doc.PageCount().ok()? == 0 {
        return None;
    }
    let page = doc.GetPage(0).ok()?;
    let stream = windows::Storage::Streams::InMemoryRandomAccessStream::new().ok()?;
    page.RenderToStreamAsync(&stream).ok()?.get().ok()?;

    let size = stream.Size().ok()? as usize;
    let reader = windows::Storage::Streams::DataReader::CreateDataReader(&stream).ok()?;
    reader.LoadAsync(size as u32).ok()?.get().ok()?;
    let mut bytes = vec![0u8; size];
    reader.ReadBytes(&mut bytes).ok()?;

    let dyn_img = image::load_from_memory(&bytes).ok()?;
    let (orig_w, orig_h) = (dyn_img.width(), dyn_img.height());
    let rgba = dyn_img.into_rgba8();
    let buffer = SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
        rgba.as_raw(),
        orig_w,
        orig_h,
    );
    Some((slint::Image::from_rgba8(buffer), orig_w, orig_h))
}

unsafe fn hbitmap_to_slint_image(hbitmap: HBITMAP) -> Option<(slint::Image, u32, u32)> {
    let mut bm = BITMAP::default();
    if GetObjectW(
        hbitmap,
        std::mem::size_of::<BITMAP>() as i32,
        Some(&mut bm as *mut _ as *mut _),
    ) == 0
    {
        return None;
    }

    let width = bm.bmWidth.abs() as u32;
    let height = bm.bmHeight.abs() as u32;
    if width == 0 || height == 0 {
        return None;
    }

    let hdc = CreateCompatibleDC(None);
    if hdc.0.is_null() {
        return None;
    }

    let mut bi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            biHeight: -(height as i32), // top-down DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bgra_bytes = vec![0u8; (width * height * 4) as usize];

    let lines_read = GetDIBits(
        hdc,
        hbitmap,
        0,
        height,
        Some(bgra_bytes.as_mut_ptr() as *mut _),
        &mut bi,
        DIB_RGB_COLORS,
    );

    let _ = DeleteDC(hdc);

    if lines_read == 0 {
        return None;
    }

    // Конвертируем BGRA в RGBA
    for chunk in bgra_bytes.chunks_exact_mut(4) {
        chunk.swap(0, 2);
    }

    let buffer = SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
        &bgra_bytes,
        width,
        height,
    );
    Some((slint::Image::from_rgba8(buffer), width, height))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn test_format_file_size() {
        assert_eq!(format_file_size(500), "500 Б");
        assert_eq!(format_file_size(1024), "1.0 КБ");
        assert_eq!(format_file_size(1536), "1.5 КБ");
        assert_eq!(format_file_size(1024 * 1024 * 5), "5.0 МБ");
        assert_eq!(format_file_size(1024 * 1024 * 1024 * 2), "2.00 ГБ");
    }

    #[test]
    fn test_detect_language() {
        assert_eq!(detect_language("rs", "main.rs"), "Rust");
        assert_eq!(detect_language("py", "app.py"), "Python");
        assert_eq!(detect_language("ts", "index.ts"), "TypeScript");
        assert_eq!(detect_language("json", "package.json"), "JSON");
        assert_eq!(detect_language("toml", "Cargo.toml"), "TOML");
        assert_eq!(detect_language("md", "README.md"), "Markdown");
        assert_eq!(detect_language("", ".env"), "Environment Config");
        assert_eq!(detect_language("", ".gitignore"), "Git Config");
        assert_eq!(detect_language("unknown", "other.xyz"), "Текст");
    }

    #[test]
    fn test_code_icon() {
        assert_eq!(get_code_icon("rs", "main.rs"), "🦀");
        assert_eq!(get_code_icon("py", "app.py"), "🐍");
        assert_eq!(get_code_icon("ts", "index.ts"), "⚡");
        assert_eq!(get_code_icon("json", "package.json"), "⚙️");
        assert_eq!(get_code_icon("md", "README.md"), "📝");
        assert_eq!(get_code_icon("", ".env"), "🔒");
        assert_eq!(get_code_icon("other", "unknown.xyz"), "📄");
    }

    #[test]
    fn test_load_code_preview() {
        let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let preview = load_file_preview(&manifest);
        assert_eq!(preview.view_mode, ViewMode::Code);
        assert_eq!(preview.code_language, "TOML");
        assert!(!preview.code_lines.is_empty());
    }

    #[test]
    fn test_load_folder_preview() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let preview = load_file_preview(&dir);
        assert_eq!(preview.view_mode, ViewMode::Folder);
        assert!(!preview.zip_entries.is_empty());
        assert!(!preview.folder_total_size.is_empty());
        assert_ne!(preview.folder_total_size, "0 Б");
    }

    #[test]
    fn test_utf16_le_text_preview() {
        let tmp = std::env::temp_dir().join(format!("et_ql_u16_{}.txt", std::process::id()));
        let mut bytes = vec![0xFFu8, 0xFE];
        for unit in "Привет\nLine 2".encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        std::fs::write(&tmp, &bytes).unwrap();
        let preview = load_file_preview(&tmp);
        let _ = std::fs::remove_file(&tmp);

        assert_eq!(preview.view_mode, ViewMode::Code);
        assert!(preview.raw_text.contains("Привет"));
        assert!(preview.metadata_badge.contains("UTF-16 LE"));
    }

    #[test]
    fn test_office_docx_text_extraction() {
        use std::io::Write;
        let tmp = std::env::temp_dir().join(format!("et_ql_doc_{}.docx", std::process::id()));
        {
            let file = std::fs::File::create(&tmp).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let options: zip::write::FileOptions<()> = zip::write::FileOptions::default();
            zip.start_file("word/document.xml", options).unwrap();
            zip.write_all(
                br#"<?xml version="1.0" encoding="UTF-8"?><w:document><w:body><w:p><w:r><w:t>Hello &amp; World</w:t></w:r></w:p><w:p><w:r><w:t>Second line</w:t></w:r></w:p></w:body></w:document>"#,
            )
            .unwrap();
            zip.finish().unwrap();
        }
        let preview = load_file_preview(&tmp);
        let _ = std::fs::remove_file(&tmp);

        assert_eq!(preview.view_mode, ViewMode::Code);
        assert!(preview.raw_text.contains("Hello & World"));
        assert!(preview.raw_text.contains("Second line"));
    }

    #[test]
    fn test_filter_code_lines_search() {
        let src = "fn alpha() {}\nlet beta = 42;\nfn BetaTwo() {}";
        let filtered = filter_code_lines(src, "rs", "main.rs", "BETA", 100);
        assert_eq!(filtered.len(), 2);
        assert_eq!(filtered[0].line_number, 2);
        assert_eq!(filtered[1].line_number, 3);
        assert!(filtered[0].spans.iter().any(|s| s.color_rgb == [251, 191, 36]));
    }

    #[test]
    fn test_is_cloud_placeholder_false_for_local() {
        let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        assert!(!is_cloud_placeholder(&manifest));
    }
}
