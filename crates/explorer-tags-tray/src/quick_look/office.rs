use std::fs;
use std::io::Read;
use std::path::Path;

use super::{DocBlockData, DocBlockKind};

const MAX_OFFICE_XML_BYTES: u64 = 4 * 1024 * 1024;
const MAX_DOC_BLOCKS: usize = 450;

#[derive(Clone, Debug)]
pub struct OfficeFallbackDoc {
    pub blocks: Vec<DocBlockData>,
    pub pages_or_slides: Option<usize>,
    pub subtitle: String,
}

pub fn load_office_fallback(path: &Path, ext: &str) -> Option<OfficeFallbackDoc> {
    match ext {
        "doc" => extract_legacy_doc_blocks(path),
        "rtf" => extract_rtf_blocks(path),
        "docx" | "odt" | "pptx" | "xlsx" | "ods" => extract_zip_office_blocks(path, ext),
        _ => None,
    }
}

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
    if !input.contains('&') {
        return input.to_string();
    }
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
                    let code = if let Some(hex) =
                        num_str.strip_prefix('x').or_else(|| num_str.strip_prefix('X'))
                    {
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

fn extract_inline_xml_text(xml: &str) -> String {
    let mut out = String::new();
    let mut pos = 0usize;
    while pos < xml.len() {
        if let Some(lt_rel) = xml[pos..].find('<') {
            let chunk = &xml[pos..pos + lt_rel];
            if !chunk.is_empty() {
                out.push_str(&decode_xml_entities(chunk));
            }
            let tag_start = pos + lt_rel + 1;
            let Some(gt_rel) = xml[tag_start..].find('>') else {
                break;
            };
            let tag_body = xml[tag_start..tag_start + gt_rel].trim();
            let tag_name = tag_body
                .split(|c: char| c.is_whitespace() || c == '/')
                .next()
                .unwrap_or("");
            if matches!(tag_name, "w:tab" | "text:tab") {
                out.push('\t');
            } else if matches!(tag_name, "w:br" | "w:cr" | "a:br" | "text:line-break") {
                out.push('\n');
            }
            pos = tag_start + gt_rel + 1;
        } else {
            out.push_str(&decode_xml_entities(&xml[pos..]));
            break;
        }
    }
    out
}

fn extract_app_xml_number(app_xml: &str, tag: &str) -> Option<usize> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = app_xml.find(&open)?;
    let sub = &app_xml[start + open.len()..];
    let end = sub.find(&close)?;
    sub[..end].trim().parse::<usize>().ok()
}

fn extract_zip_office_blocks(path: &Path, ext: &str) -> Option<OfficeFallbackDoc> {
    let file = fs::File::open(path).ok()?;
    let mut archive = zip::ZipArchive::new(file).ok()?;

    let app_xml = read_zip_entry_text(&mut archive, "docProps/app.xml");
    let pages_or_slides = match ext {
        "docx" => app_xml.as_deref().and_then(|x| extract_app_xml_number(x, "Pages")),
        "pptx" => app_xml.as_deref().and_then(|x| extract_app_xml_number(x, "Slides")),
        _ => None,
    };

    let blocks = match ext {
        "docx" => {
            let xml = read_zip_entry_text(&mut archive, "word/document.xml")?;
            parse_docx_document_xml(&xml)
        }
        "odt" => {
            let xml = read_zip_entry_text(&mut archive, "content.xml")?;
            parse_odt_content_xml(&xml)
        }
        "ods" => {
            let xml = read_zip_entry_text(&mut archive, "content.xml")?;
            parse_odt_content_xml(&xml)
        }
        "pptx" => parse_pptx_slides(&mut archive),
        "xlsx" => parse_xlsx_sheets(&mut archive),
        _ => return None,
    };

    if blocks.is_empty() {
        return None;
    }

    let subtitle = match ext {
        "docx" => "Word XML",
        "odt" => "OpenDocument",
        "pptx" => "PowerPoint XML",
        "xlsx" => "Excel XML",
        "ods" => "ODS Таблица",
        _ => "Документ",
    }
    .to_string();

    Some(OfficeFallbackDoc {
        blocks,
        pages_or_slides,
        subtitle,
    })
}

fn parse_docx_document_xml(xml: &str) -> Vec<DocBlockData> {
    let mut blocks = Vec::new();
    let mut rest = xml;

    while blocks.len() < MAX_DOC_BLOCKS {
        let next_tr = rest.find("<w:tr");
        let next_p = rest.find("<w:p");

        match (next_tr, next_p) {
            (Some(tr_idx), Some(p_idx)) if tr_idx < p_idx => {
                let after = &rest[tr_idx..];
                if let Some(gt) = after.find('>') {
                    let body = &after[gt + 1..];
                    if let Some(end) = body.find("</w:tr>") {
                        let row_xml = &body[..end];
                        rest = &body[end + 7..];
                        if let Some(row_text) = parse_docx_table_row(row_xml) {
                            blocks.push(DocBlockData {
                                kind: DocBlockKind::TableRow,
                                text: row_text,
                                prefix: String::new(),
                                indent_level: 0,
                            });
                        }
                        continue;
                    }
                }
                break;
            }
            (_, Some(p_idx)) => {
                let after = &rest[p_idx..];
                let Some(gt) = after.find('>') else {
                    break;
                };
                if after[..gt].ends_with('/') {
                    rest = &after[gt + 1..];
                    continue;
                }
                let body = &after[gt + 1..];
                let Some(end) = body.find("</w:p>") else {
                    break;
                };
                let p_xml = &body[..end];
                rest = &body[end + 6..];

                let text = extract_inline_xml_text(p_xml).trim().to_string();
                if text.is_empty() {
                    continue;
                }

                let (kind, prefix) = detect_docx_paragraph_style(p_xml);
                blocks.push(DocBlockData {
                    kind,
                    text,
                    prefix,
                    indent_level: 0,
                });
            }
            (Some(tr_idx), None) => {
                let after = &rest[tr_idx..];
                if let Some(gt) = after.find('>') {
                    let body = &after[gt + 1..];
                    if let Some(end) = body.find("</w:tr>") {
                        let row_xml = &body[..end];
                        rest = &body[end + 7..];
                        if let Some(row_text) = parse_docx_table_row(row_xml) {
                            blocks.push(DocBlockData {
                                kind: DocBlockKind::TableRow,
                                text: row_text,
                                prefix: String::new(),
                                indent_level: 0,
                            });
                        }
                        continue;
                    }
                }
                break;
            }
            (None, None) => break,
        }
    }

    blocks
}

fn detect_docx_paragraph_style(p_xml: &str) -> (DocBlockKind, String) {
    if let Some(pos) = p_xml.find("<w:pStyle") {
        let sub = &p_xml[pos..];
        if let Some(gt) = sub.find('>') {
            let tag = &sub[..gt];
            let lower = tag.to_lowercase();
            if lower.contains("heading1") || lower.contains("title") || lower.contains("\"1\"") {
                return (DocBlockKind::Heading1, String::new());
            }
            if lower.contains("heading2") || lower.contains("subtitle") || lower.contains("\"2\"") {
                return (DocBlockKind::Heading2, String::new());
            }
            if lower.contains("heading3") || lower.contains("heading4") || lower.contains("\"3\"") {
                return (DocBlockKind::Heading3, String::new());
            }
            if lower.contains("list") {
                return (DocBlockKind::ListItem, "–".to_string());
            }
            if lower.contains("quote") {
                return (DocBlockKind::Quote, String::new());
            }
        }
    }
    if p_xml.contains("<w:numPr>") {
        return (DocBlockKind::ListItem, "–".to_string());
    }
    (DocBlockKind::Paragraph, String::new())
}

fn parse_docx_table_row(row_xml: &str) -> Option<String> {
    let mut cells = Vec::new();
    let mut rest = row_xml;
    while let Some(tc_idx) = rest.find("<w:tc") {
        let after = &rest[tc_idx..];
        let Some(gt) = after.find('>') else {
            break;
        };
        let body = &after[gt + 1..];
        let Some(end) = body.find("</w:tc>") else {
            break;
        };
        let cell_text = extract_inline_xml_text(&body[..end])
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if !cell_text.is_empty() {
            cells.push(cell_text);
        }
        rest = &body[end + 7..];
    }
    if cells.is_empty() {
        None
    } else {
        Some(cells.join(" | "))
    }
}

fn parse_odt_content_xml(xml: &str) -> Vec<DocBlockData> {
    let mut blocks = Vec::new();
    let mut rest = xml;
    while blocks.len() < MAX_DOC_BLOCKS {
        let next_h = rest.find("<text:h");
        let next_p = rest.find("<text:p");
        let (is_heading, idx) = match (next_h, next_p) {
            (Some(h), Some(p)) => {
                if h < p {
                    (true, h)
                } else {
                    (false, p)
                }
            }
            (Some(h), None) => (true, h),
            (None, Some(p)) => (false, p),
            (None, None) => break,
        };
        let after = &rest[idx..];
        let Some(gt) = after.find('>') else {
            break;
        };
        let close_tag = if is_heading { "</text:h>" } else { "</text:p>" };
        let body = &after[gt + 1..];
        let Some(end) = body.find(close_tag) else {
            break;
        };
        let text = extract_inline_xml_text(&body[..end]).trim().to_string();
        rest = &body[end + close_tag.len()..];
        if !text.is_empty() {
            blocks.push(DocBlockData {
                kind: if is_heading {
                    DocBlockKind::Heading2
                } else {
                    DocBlockKind::Paragraph
                },
                text,
                prefix: String::new(),
                indent_level: 0,
            });
        }
    }
    blocks
}

fn parse_pptx_slides<R: Read + std::io::Seek>(archive: &mut zip::ZipArchive<R>) -> Vec<DocBlockData> {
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

    let mut blocks = Vec::new();
    for (num, name) in slide_names.into_iter().take(50) {
        if blocks.len() >= MAX_DOC_BLOCKS {
            break;
        }
        if let Some(xml) = read_zip_entry_text(archive, &name) {
            let mut slide_paragraphs = Vec::new();
            let mut rest = xml.as_str();
            while let Some(p_idx) = rest.find("<a:p") {
                let after = &rest[p_idx..];
                let Some(gt) = after.find('>') else {
                    break;
                };
                if after[..gt].ends_with('/') {
                    rest = &after[gt + 1..];
                    continue;
                }
                let body = &after[gt + 1..];
                let Some(end) = body.find("</a:p>") else {
                    break;
                };
                let text = extract_inline_xml_text(&body[..end]).trim().to_string();
                rest = &body[end + 6..];
                if !text.is_empty() {
                    slide_paragraphs.push(text);
                }
            }

            if !slide_paragraphs.is_empty() {
                if !blocks.is_empty() {
                    blocks.push(DocBlockData {
                        kind: DocBlockKind::Divider,
                        text: String::new(),
                        prefix: String::new(),
                        indent_level: 0,
                    });
                }
                blocks.push(DocBlockData {
                    kind: DocBlockKind::Heading2,
                    text: format!("Слайд {num}"),
                    prefix: String::new(),
                    indent_level: 0,
                });
                for p in slide_paragraphs {
                    if blocks.len() >= MAX_DOC_BLOCKS {
                        break;
                    }
                    blocks.push(DocBlockData {
                        kind: DocBlockKind::Paragraph,
                        text: p,
                        prefix: String::new(),
                        indent_level: 0,
                    });
                }
            }
        }
    }
    blocks
}

fn parse_xlsx_sheets<R: Read + std::io::Seek>(archive: &mut zip::ZipArchive<R>) -> Vec<DocBlockData> {
    let shared = read_zip_entry_text(archive, "xl/sharedStrings.xml")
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

    let mut blocks = Vec::new();
    for (num, name) in sheets.into_iter().take(5) {
        if let Some(xml) = read_zip_entry_text(archive, &name) {
            let rows = extract_xlsx_sheet_rows(&xml, &shared, 100);
            if !rows.is_empty() {
                blocks.push(DocBlockData {
                    kind: DocBlockKind::Heading2,
                    text: format!("Лист {num}"),
                    prefix: String::new(),
                    indent_level: 0,
                });
                for row in rows {
                    if blocks.len() >= MAX_DOC_BLOCKS {
                        break;
                    }
                    blocks.push(DocBlockData {
                        kind: DocBlockKind::TableRow,
                        text: row,
                        prefix: String::new(),
                        indent_level: 0,
                    });
                }
            }
        }
    }
    blocks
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
        let item_text = extract_inline_xml_text(&body[..si_end]).replace('\n', " ");
        strings.push(item_text);
        rest = &body[si_end + 5..];
    }
    strings
}

fn extract_xlsx_sheet_rows(xml: &str, shared: &[String], max_rows: usize) -> Vec<String> {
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
                extract_inline_xml_text(cell_inner)
            };

            if !val.trim().is_empty() {
                cells.push(val.trim().to_string());
            }
        }

        if !cells.is_empty() {
            rows_out.push(cells.join(" | "));
        }
    }

    rows_out
}

fn parse_cell_col_index(open_tag: &str) -> Option<usize> {
    let r_pos = open_tag.find("r=\"").or_else(|| open_tag.find("r='"))?;
    let after = &open_tag[r_pos + 3..];
    let mut col = 0usize;
    let mut has_letter = false;
    for ch in after.chars() {
        if ch.is_ascii_alphabetic() {
            has_letter = true;
            let upper = ch.to_ascii_uppercase() as usize;
            col = col.saturating_mul(26).saturating_add(upper - ('A' as usize) + 1);
        } else {
            break;
        }
    }
    if has_letter && col > 0 {
        Some((col - 1).min(255))
    } else {
        None
    }
}

/// Извлекает первую таблицу `.xlsx` как пагинированный `CsvPageResult` для мгновенного табличного предпросмотра.
pub fn extract_xlsx_table_page(
    path: &Path,
    page_index: usize,
    rows_per_page: usize,
) -> Option<super::pagination::CsvPageResult> {
    let rows_per_page = rows_per_page.max(1);
    let file = fs::File::open(path).ok()?;
    let mut archive = zip::ZipArchive::new(file).ok()?;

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
    let (_, sheet_name) = sheets.into_iter().next()?;
    let xml = read_zip_entry_text(&mut archive, &sheet_name)?;

    let mut parsed_rows: Vec<Vec<String>> = Vec::new();
    let mut max_cols = 0usize;
    let mut rest = xml.as_str();

    while parsed_rows.len() < 10_000 {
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

        let mut row_cells: Vec<String> = Vec::new();
        let mut cell_rest = row_xml;
        let mut fallback_col = 0usize;

        while let Some(c_start) = cell_rest.find("<c") {
            let after_c = &cell_rest[c_start..];
            let Some(c_gt) = after_c.find('>') else {
                break;
            };
            let open_tag = &after_c[..c_gt];
            let col_idx = parse_cell_col_index(open_tag).unwrap_or(fallback_col);
            fallback_col = col_idx + 1;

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
                extract_inline_xml_text(cell_inner)
            };

            let trimmed = val.trim().to_string();
            if !trimmed.is_empty() {
                if row_cells.len() <= col_idx {
                    row_cells.resize(col_idx + 1, String::new());
                }
                row_cells[col_idx] = trimmed;
            }
        }

        if row_cells.iter().any(|c| !c.is_empty()) {
            max_cols = max_cols.max(row_cells.len());
            parsed_rows.push(row_cells);
        }
    }

    if parsed_rows.is_empty() || max_cols == 0 {
        return None;
    }

    let mut headers = parsed_rows.remove(0);
    if headers.len() < max_cols {
        for idx in headers.len()..max_cols {
            headers.push(format!("Колонка {}", idx + 1));
        }
    }

    let total_rows = parsed_rows.len();
    let page_count = total_rows.max(1).div_ceil(rows_per_page).max(1);
    let clamped_page = page_index.min(page_count - 1);
    let start = clamped_page * rows_per_page;
    let end = (start + rows_per_page).min(total_rows);
    let rows = if start < end {
        parsed_rows[start..end].to_vec()
    } else {
        Vec::new()
    };

    Some(super::pagination::CsvPageResult {
        headers,
        rows,
        start_row: if total_rows == 0 { 0 } else { start + 1 },
        total_rows,
        column_count: max_cols,
        page_index: clamped_page,
        page_count,
        delimiter_label: "Excel (.xlsx)",
        truncated_at_cap: false,
    })
}

// -------------------------------------------------------------
// Бинарный OLE2 .doc парсер (fallback без Microsoft Word)
// -------------------------------------------------------------
fn extract_legacy_doc_blocks(path: &Path) -> Option<OfficeFallbackDoc> {
    // Иногда .doc на самом деле является RTF-файлом
    if let Ok(head) = fs::read(path) {
        if head.starts_with(b"{\\rtf") {
            return extract_rtf_bytes(&head);
        }
    }

    let mut comp = cfb::open(path).ok()?;
    let mut word_doc = Vec::new();
    comp.open_stream("WordDocument")
        .ok()?
        .take(8 * 1024 * 1024)
        .read_to_end(&mut word_doc)
        .ok()?;

    if word_doc.len() < 0x0200 {
        return None;
    }

    let w_ident = u16::from_le_bytes([word_doc[0], word_doc[1]]);
    let mut text = String::new();

    if w_ident == 0xA5EC {
        let flags = u16::from_le_bytes([word_doc[0x000A], word_doc[0x000B]]);
        let table_name = if (flags & 0x0200) != 0 {
            "1Table"
        } else {
            "0Table"
        };

        if let Ok(table_stream) = comp.open_stream(table_name) {
            let mut table_bytes = Vec::new();
            if table_stream
                .take(8 * 1024 * 1024)
                .read_to_end(&mut table_bytes)
                .is_ok()
            {
                // FIB fcClx / lcbClx (смещение 0x01A2 для Word 97-2003)
                let fc_clx = u32::from_le_bytes([
                    word_doc[0x01A2],
                    word_doc[0x01A3],
                    word_doc[0x01A4],
                    word_doc[0x01A5],
                ]) as usize;
                let lcb_clx = u32::from_le_bytes([
                    word_doc[0x01A6],
                    word_doc[0x01A7],
                    word_doc[0x01A8],
                    word_doc[0x01A9],
                ]) as usize;

                if lcb_clx > 5 && fc_clx.saturating_add(lcb_clx) <= table_bytes.len() {
                    text = parse_doc_clx_pieces(&word_doc, &table_bytes[fc_clx..fc_clx + lcb_clx]);
                }
            }
        }
    }

    if text.trim().is_empty() {
        text = extract_readable_runs_fallback(&word_doc);
    }

    let blocks = text_to_doc_blocks(&text);
    if blocks.is_empty() {
        return None;
    }

    Some(OfficeFallbackDoc {
        blocks,
        pages_or_slides: None,
        subtitle: "Word Binary (.doc)".to_string(),
    })
}

fn parse_doc_clx_pieces(word_doc: &[u8], clx: &[u8]) -> String {
    let mut pos = 0usize;
    while pos < clx.len() {
        let clxt = clx[pos];
        if clxt == 1 {
            if pos + 3 > clx.len() {
                return String::new();
            }
            let cb_grpprl = u16::from_le_bytes([clx[pos + 1], clx[pos + 2]]) as usize;
            pos += 3 + cb_grpprl;
        } else if clxt == 2 {
            if pos + 5 > clx.len() {
                return String::new();
            }
            let lcb = u32::from_le_bytes([clx[pos + 1], clx[pos + 2], clx[pos + 3], clx[pos + 4]])
                as usize;
            let pcdt = &clx[pos + 5..clx.len().min(pos + 5 + lcb)];
            if pcdt.len() < 12 {
                return String::new();
            }
            // Pcd: (n + 1) * 4 байт CP + n * 8 байт Pcd -> len = 4*(n+1) + 8*n = 12*n + 4
            let n = (pcdt.len() - 4) / 12;
            let mut out = String::new();
            let pcd_offset = (n + 1) * 4;

            for i in 0..n {
                let cp_start = u32::from_le_bytes([
                    pcdt[i * 4],
                    pcdt[i * 4 + 1],
                    pcdt[i * 4 + 2],
                    pcdt[i * 4 + 3],
                ]);
                let cp_end = u32::from_le_bytes([
                    pcdt[(i + 1) * 4],
                    pcdt[(i + 1) * 4 + 1],
                    pcdt[(i + 1) * 4 + 2],
                    pcdt[(i + 1) * 4 + 3],
                ]);
                let char_count = cp_end.saturating_sub(cp_start) as usize;
                let pcd_base = pcd_offset + i * 8;
                if pcd_base + 8 > pcdt.len() || char_count == 0 {
                    continue;
                }
                let fc_raw = u32::from_le_bytes([
                    pcdt[pcd_base + 2],
                    pcdt[pcd_base + 3],
                    pcdt[pcd_base + 4],
                    pcdt[pcd_base + 5],
                ]);
                let is_compressed = (fc_raw & 0x4000_0000) != 0;
                let fc = (fc_raw & 0x3FFF_FFFF) as usize;

                if is_compressed {
                    let offset = fc / 2;
                    let end = (offset + char_count).min(word_doc.len());
                    if offset < end {
                        for &b in &word_doc[offset..end] {
                            out.push(b as char);
                        }
                    }
                } else {
                    let byte_len = char_count.saturating_mul(2);
                    let end = (fc + byte_len).min(word_doc.len());
                    if fc < end {
                        let units: Vec<u16> = word_doc[fc..end]
                            .chunks_exact(2)
                            .map(|c| u16::from_le_bytes([c[0], c[1]]))
                            .collect();
                        out.push_str(&String::from_utf16_lossy(&units));
                    }
                }
                if out.len() > 64 * 1024 {
                    break;
                }
            }
            return out;
        } else {
            break;
        }
    }
    String::new()
}

fn extract_readable_runs_fallback(bytes: &[u8]) -> String {
    let mut out = String::new();
    let mut cur = String::new();
    for chunk in bytes.chunks_exact(2) {
        let code = u16::from_le_bytes([chunk[0], chunk[1]]);
        if let Some(ch) = char::from_u32(code as u32) {
            if ch == '\r' || ch == '\n' || ch == '\t' || (!ch.is_control() && (ch.is_alphanumeric() || ch.is_ascii_punctuation() || ch == ' ')) {
                cur.push(ch);
                continue;
            }
        }
        if cur.chars().filter(|c| c.is_alphabetic()).count() >= 6 {
            out.push_str(&cur);
            out.push('\n');
        }
        cur.clear();
        if out.len() > 32 * 1024 {
            break;
        }
    }
    out
}

fn extract_rtf_blocks(path: &Path) -> Option<OfficeFallbackDoc> {
    let bytes = fs::read(path).ok()?;
    extract_rtf_bytes(&bytes)
}

fn extract_rtf_bytes(bytes: &[u8]) -> Option<OfficeFallbackDoc> {
    let src = String::from_utf8_lossy(bytes);
    let mut out = String::new();
    let mut chars = src.chars().peekable();
    let mut skip_group_depth: Option<usize> = None;
    let mut depth = 0usize;

    while let Some(ch) = chars.next() {
        match ch {
            '{' => {
                depth += 1;
            }
            '}' => {
                if skip_group_depth == Some(depth) {
                    skip_group_depth = None;
                }
                depth = depth.saturating_sub(1);
            }
            '\\' => {
                if let Some(&next) = chars.peek() {
                    if matches!(next, '\\' | '{' | '}') {
                        chars.next();
                        if skip_group_depth.is_none() {
                            out.push(next);
                        }
                        continue;
                    }
                    if next == '*' {
                        chars.next();
                        skip_group_depth = Some(depth);
                        continue;
                    }
                    let mut word = String::new();
                    while let Some(&c) = chars.peek() {
                        if c.is_ascii_alphabetic() {
                            word.push(c);
                            chars.next();
                        } else {
                            break;
                        }
                    }
                    while let Some(&c) = chars.peek() {
                        if c.is_ascii_digit() || c == '-' {
                            chars.next();
                        } else {
                            break;
                        }
                    }
                    if chars.peek() == Some(&' ') {
                        chars.next();
                    }
                    if skip_group_depth.is_none() && (word == "par" || word == "line") {
                        out.push('\n');
                    } else if skip_group_depth.is_none() && word == "tab" {
                        out.push('\t');
                    } else if matches!(
                        word.as_str(),
                        "fonttbl" | "colortbl" | "stylesheet" | "info" | "pict" | "object"
                    ) {
                        skip_group_depth = Some(depth);
                    }
                }
            }
            '\r' | '\n' => {}
            _ => {
                if skip_group_depth.is_none() {
                    out.push(ch);
                }
            }
        }
    }

    let blocks = text_to_doc_blocks(&out);
    if blocks.is_empty() {
        None
    } else {
        Some(OfficeFallbackDoc {
            blocks,
            pages_or_slides: None,
            subtitle: "RTF Документ".to_string(),
        })
    }
}

fn text_to_doc_blocks(raw: &str) -> Vec<DocBlockData> {
    let mut blocks = Vec::new();
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");

    for line in normalized.lines() {
        if blocks.len() >= MAX_DOC_BLOCKS {
            break;
        }
        // 0x07 — маркер ячейки таблицы в .doc; 0x01..0x1F — управляющие символы Word
        let has_cells = line.contains('\x07');
        let cleaned: String = line
            .chars()
            .map(|c| {
                if c == '\x07' {
                    ' '
                } else if c == '\t' {
                    ' '
                } else if c.is_control() {
                    ' '
                } else {
                    c
                }
            })
            .collect();
        let trimmed = cleaned.trim();
        if trimmed.is_empty() {
            continue;
        }
        blocks.push(DocBlockData {
            kind: if has_cells {
                DocBlockKind::TableRow
            } else {
                DocBlockKind::Paragraph
            },
            text: trimmed.to_string(),
            prefix: String::new(),
            indent_level: 0,
        });
    }
    blocks
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn test_docx_headings_tables_and_large_xml() {
        let tmp = std::env::temp_dir().join(format!("et_office_{}.docx", std::process::id()));
        {
            let file = fs::File::create(&tmp).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let opts: zip::write::FileOptions<()> = zip::write::FileOptions::default();

            zip.start_file("docProps/app.xml", opts).unwrap();
            zip.write_all(b"<Properties><Pages>4</Pages></Properties>").unwrap();

            zip.start_file("word/document.xml", opts).unwrap();
            let pad = " ".repeat(600 * 1024); // > 512 КБ старого лимита
            let xml = format!(
                r#"<?xml version="1.0" encoding="UTF-8"?><w:document><w:body>{pad}<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Заголовок</w:t></w:r></w:p><w:tr><w:tc><w:p><w:r><w:t>A</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>B</w:t></w:r></w:p></w:tc></w:tr></w:body></w:document>"#
            );
            zip.write_all(xml.as_bytes()).unwrap();
            zip.finish().unwrap();
        }

        let doc = load_office_fallback(&tmp, "docx").expect("large docx should parse");
        let _ = fs::remove_file(&tmp);

        assert_eq!(doc.pages_or_slides, Some(4));
        assert!(doc.blocks.iter().any(|b| b.kind == DocBlockKind::Heading1 && b.text == "Заголовок"));
        assert!(doc.blocks.iter().any(|b| b.kind == DocBlockKind::TableRow && b.text == "A | B"));
    }

    #[test]
    fn test_pptx_slides_fallback() {
        let tmp = std::env::temp_dir().join(format!("et_office_{}.pptx", std::process::id()));
        {
            let file = fs::File::create(&tmp).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let opts: zip::write::FileOptions<()> = zip::write::FileOptions::default();
            zip.start_file("ppt/slides/slide1.xml", opts).unwrap();
            zip.write_all(b"<p:sld><a:p><a:t>Hello Slide</a:t></a:p></p:sld>").unwrap();
            zip.finish().unwrap();
        }
        let doc = load_office_fallback(&tmp, "pptx").expect("pptx should parse");
        let _ = fs::remove_file(&tmp);
        assert!(doc.blocks.iter().any(|b| b.kind == DocBlockKind::Heading2 && b.text == "Слайд 1"));
        assert!(doc.blocks.iter().any(|b| b.text == "Hello Slide"));
    }

    #[test]
    fn test_rtf_as_doc_fallback() {
        let tmp = std::env::temp_dir().join(format!("et_office_{}.doc", std::process::id()));
        fs::write(&tmp, br"{\rtf1\ansi{\fonttbl\f0 Arial;}Hello RTF\par Second line}").unwrap();
        let doc = load_office_fallback(&tmp, "doc").expect("rtf-in-doc should parse");
        let _ = fs::remove_file(&tmp);
        assert!(doc.blocks.iter().any(|b| b.text == "Hello RTF"));
        assert!(doc.blocks.iter().any(|b| b.text == "Second line"));
    }

    #[test]
    fn test_corrupt_doc_returns_none() {
        let tmp = std::env::temp_dir().join(format!("et_bad_{}.doc", std::process::id()));
        fs::write(&tmp, b"not a valid ole2 or rtf").unwrap();
        assert!(load_office_fallback(&tmp, "doc").is_none());
        let _ = fs::remove_file(&tmp);
    }
}
