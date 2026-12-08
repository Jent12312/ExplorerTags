use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;

use explorer_tags_core::desktop_ini::decode_ini_bytes;

pub const CODE_LINES_PER_PAGE: usize = 500;
pub const CSV_ROWS_PER_PAGE: usize = 200;
const MAX_SCAN_BYTES: u64 = 32 * 1024 * 1024;
const MAX_SCAN_LINES: usize = 500_000;

#[derive(Clone, Debug)]
pub struct TextPageResult {
    pub text_slice: String,
    pub start_line: usize,
    pub total_lines: usize,
    pub page_index: usize,
    pub page_count: usize,
    pub encoding_label: &'static str,
    pub truncated_at_cap: bool,
}

#[derive(Clone, Debug)]
pub struct CsvPageResult {
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub start_row: usize,
    pub total_rows: usize,
    pub column_count: usize,
    pub page_index: usize,
    pub page_count: usize,
    pub delimiter_label: &'static str,
    pub truncated_at_cap: bool,
}

fn detect_encoding(sample: &[u8]) -> (&'static str, bool) {
    if sample.len() >= 2 && sample[0] == 0xFF && sample[1] == 0xFE {
        ("UTF-16 LE", true)
    } else if sample.len() >= 2 && sample[0] == 0xFE && sample[1] == 0xFF {
        ("UTF-16 BE", true)
    } else if std::str::from_utf8(sample).is_ok() {
        ("UTF-8", false)
    } else {
        ("ANSI", false)
    }
}

/// Читает только нужную страницу `[page_index * lines_per_page ..]` из файла без загрузки гигантских файлов целиком.
pub fn read_text_page(
    path: &Path,
    page_index: usize,
    lines_per_page: usize,
) -> Option<TextPageResult> {
    let lines_per_page = lines_per_page.max(1);
    let mut probe_file = File::open(path).ok()?;
    let mut sample = vec![0u8; 4096];
    let n = probe_file.read(&mut sample).ok()?;
    sample.truncate(n);

    let (encoding_label, is_utf16) = detect_encoding(&sample);
    let check_len = n.min(1024);
    if !is_utf16 && sample[..check_len].contains(&0) {
        return None;
    }

    if is_utf16 {
        let mut all_bytes = Vec::new();
        File::open(path)
            .ok()?
            .take(MAX_SCAN_BYTES)
            .read_to_end(&mut all_bytes)
            .ok()?;
        let decoded = decode_ini_bytes(&all_bytes);
        let all_lines: Vec<&str> = decoded.lines().collect();
        let total_lines = all_lines.len().max(1);
        let page_count = total_lines.div_ceil(lines_per_page).max(1);
        let clamped_page = page_index.min(page_count - 1);
        let start = clamped_page * lines_per_page;
        let end = (start + lines_per_page).min(all_lines.len());
        let text_slice = all_lines[start..end].join("\n");
        let truncated_at_cap = all_bytes.len() as u64 >= MAX_SCAN_BYTES;

        return Some(TextPageResult {
            text_slice,
            start_line: start + 1,
            total_lines,
            page_index: clamped_page,
            page_count,
            encoding_label,
            truncated_at_cap,
        });
    }

    // Потоковое сканирование UTF-8 / ANSI по строкам с жёстким лимитом памяти
    let file = File::open(path).ok()?;
    let meta_len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let mut reader = BufReader::with_capacity(64 * 1024, file.take(MAX_SCAN_BYTES));

    let target_start = page_index.saturating_mul(lines_per_page);
    let target_end = target_start.saturating_add(lines_per_page);

    let mut total_lines = 0usize;
    let mut collected: Vec<String> = Vec::with_capacity(lines_per_page);
    let mut raw_line = Vec::with_capacity(256);
    let mut truncated_at_cap = meta_len > MAX_SCAN_BYTES;

    loop {
        raw_line.clear();
        let read_bytes = reader.read_until(b'\n', &mut raw_line).ok()?;
        if read_bytes == 0 {
            break;
        }
        if total_lines >= MAX_SCAN_LINES {
            truncated_at_cap = true;
            break;
        }

        if total_lines >= target_start && total_lines < target_end {
            while raw_line.last().is_some_and(|&b| b == b'\n' || b == b'\r') {
                raw_line.pop();
            }
            if total_lines == 0 && raw_line.starts_with(&[0xEF, 0xBB, 0xBF]) {
                raw_line.drain(..3);
            }
            collected.push(decode_ini_bytes(&raw_line));
        }

        total_lines += 1;
    }

    let total_lines_norm = total_lines.max(1);
    let page_count = total_lines_norm.div_ceil(lines_per_page).max(1);
    let clamped_page = page_index.min(page_count - 1);

    // Если запрошенная страница оказалась за границей (например, после редактирования файла) — перечитываем последнюю
    if clamped_page != page_index {
        return read_text_page(path, clamped_page, lines_per_page);
    }

    Some(TextPageResult {
        text_slice: collected.join("\n"),
        start_line: target_start + 1,
        total_lines: total_lines_norm,
        page_index: clamped_page,
        page_count,
        encoding_label,
        truncated_at_cap,
    })
}

pub fn detect_csv_delimiter(sample: &[u8]) -> (u8, &'static str) {
    let text = String::from_utf8_lossy(sample);
    let first_lines: Vec<&str> = text.lines().take(5).collect();
    let candidates = [
        (b',', "CSV (,)"),
        (b';', "CSV (;)"),
        (b'\t', "TSV (Tab)"),
        (b'|', "DSV (|)"),
    ];

    let mut best = (b',', "CSV (,)", 0usize);
    for (delim, label) in candidates {
        let ch = delim as char;
        let count: usize = first_lines.iter().map(|l| l.matches(ch).count()).sum();
        if count > best.2 {
            best = (delim, label, count);
        }
    }
    (best.0, best.1)
}

pub fn read_csv_page(
    path: &Path,
    page_index: usize,
    rows_per_page: usize,
) -> Option<CsvPageResult> {
    let rows_per_page = rows_per_page.max(1);
    let mut probe = File::open(path).ok()?;
    let mut sample = vec![0u8; 4096];
    let n = probe.read(&mut sample).ok()?;
    sample.truncate(n);
    if n == 0 {
        return None;
    }

    let (delim, delimiter_label) = detect_csv_delimiter(&sample);
    let file = File::open(path).ok()?;
    let meta_len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let truncated_at_cap = meta_len > MAX_SCAN_BYTES;

    let mut rdr = csv::ReaderBuilder::new()
        .delimiter(delim)
        .flexible(true)
        .has_headers(true)
        .from_reader(BufReader::with_capacity(64 * 1024, file.take(MAX_SCAN_BYTES)));

    let headers: Vec<String> = rdr
        .headers()
        .ok()?
        .iter()
        .map(|s| s.trim_start_matches('\u{feff}').to_string())
        .collect();
    let mut column_count = headers.len();

    let target_start = page_index.saturating_mul(rows_per_page);
    let target_end = target_start.saturating_add(rows_per_page);

    let mut total_rows = 0usize;
    let mut rows: Vec<Vec<String>> = Vec::with_capacity(rows_per_page);

    for rec in rdr.records() {
        let Ok(record) = rec else {
            continue;
        };
        if total_rows >= MAX_SCAN_LINES {
            break;
        }
        if record.len() > column_count {
            column_count = record.len();
        }
        if total_rows >= target_start && total_rows < target_end {
            rows.push(record.iter().map(|s| s.to_string()).collect());
        }
        total_rows += 1;
    }

    let page_count = total_rows.max(1).div_ceil(rows_per_page).max(1);
    let clamped_page = page_index.min(page_count - 1);
    if clamped_page != page_index {
        return read_csv_page(path, clamped_page, rows_per_page);
    }

    Some(CsvPageResult {
        headers,
        rows,
        start_row: if total_rows == 0 { 0 } else { target_start + 1 },
        total_rows,
        column_count,
        page_index: clamped_page,
        page_count,
        delimiter_label,
        truncated_at_cap,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_read_text_page_pagination() {
        let dir = std::env::temp_dir().join("explorertags_text_page_test");
        let _ = std::fs::create_dir_all(&dir);
        let file = dir.join("big.txt");

        let mut content = String::new();
        for i in 1..=1250 {
            content.push_str(&format!("line_{i}\n"));
        }
        std::fs::write(&file, content).unwrap();

        let p0 = read_text_page(&file, 0, 500).unwrap();
        assert_eq!(p0.total_lines, 1250);
        assert_eq!(p0.page_count, 3);
        assert_eq!(p0.page_index, 0);
        assert_eq!(p0.start_line, 1);
        assert!(p0.text_slice.starts_with("line_1\n"));
        assert!(p0.text_slice.ends_with("line_500"));

        let p2 = read_text_page(&file, 2, 500).unwrap();
        assert_eq!(p2.page_index, 2);
        assert_eq!(p2.start_line, 1001);
        assert!(p2.text_slice.starts_with("line_1001\n"));
        assert!(p2.text_slice.ends_with("line_1250"));

        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn test_read_csv_page_delimiters_and_pagination() {
        let dir = std::env::temp_dir().join("explorertags_csv_page_test");
        let _ = std::fs::create_dir_all(&dir);
        let file = dir.join("sample.csv");

        let mut content = String::from("id;name;score\n");
        for i in 1..=550 {
            content.push_str(&format!("{i};user_{i};{:.1}\n", i as f32 * 0.5));
        }
        std::fs::write(&file, content).unwrap();

        let p0 = read_csv_page(&file, 0, 200).unwrap();
        assert_eq!(p0.delimiter_label, "CSV (;)");
        assert_eq!(p0.headers, vec!["id", "name", "score"]);
        assert_eq!(p0.total_rows, 550);
        assert_eq!(p0.page_count, 3);
        assert_eq!(p0.rows.len(), 200);
        assert_eq!(p0.rows[0], vec!["1", "user_1", "0.5"]);

        let p2 = read_csv_page(&file, 2, 200).unwrap();
        assert_eq!(p2.page_index, 2);
        assert_eq!(p2.rows.len(), 150);
        assert_eq!(p2.rows[149][0], "550");

        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_dir(&dir);
    }
}
