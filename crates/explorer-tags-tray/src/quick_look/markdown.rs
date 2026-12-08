use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};

use super::{DocBlockData, DocBlockKind};

#[derive(Clone, Copy)]
enum ListKind {
    Unordered,
    Ordered(u64),
}

/// Разбирает Markdown (включая встроенный HTML GitHub README) в структурированные блоки для Slint.
pub fn parse_markdown_blocks(markdown: &str, max_blocks: usize) -> Vec<DocBlockData> {
    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_TABLES);
    opts.insert(Options::ENABLE_STRIKETHROUGH);
    opts.insert(Options::ENABLE_TASKLISTS);

    let parser = Parser::new_ext(markdown, opts);
    let mut blocks: Vec<DocBlockData> = Vec::new();

    let mut current_kind: Option<DocBlockKind> = None;
    let mut current_text = String::new();
    let mut current_prefix = String::new();
    let mut current_indent: u8 = 0;

    let mut list_stack: Vec<ListKind> = Vec::new();
    let mut in_blockquote = false;
    let mut in_code_block = false;
    let mut in_table_row = false;
    let mut table_cells: Vec<String> = Vec::new();
    let mut current_cell = String::new();

    let flush_current = |blocks: &mut Vec<DocBlockData>,
                         kind: &mut Option<DocBlockKind>,
                         text: &mut String,
                         prefix: &mut String,
                         indent: u8| {
        if let Some(k) = kind.take() {
            let cleaned = text.trim().to_string();
            if !cleaned.is_empty() || k == DocBlockKind::Divider {
                blocks.push(DocBlockData {
                    kind: k,
                    text: cleaned,
                    prefix: std::mem::take(prefix),
                    indent_level: indent,
                });
            }
        }
        text.clear();
        prefix.clear();
    };

    for event in parser {
        if blocks.len() >= max_blocks {
            break;
        }

        match event {
            Event::Start(tag) => match tag {
                Tag::Heading { level, .. } => {
                    flush_current(
                        &mut blocks,
                        &mut current_kind,
                        &mut current_text,
                        &mut current_prefix,
                        current_indent,
                    );
                    current_kind = Some(match level {
                        HeadingLevel::H1 => DocBlockKind::Heading1,
                        HeadingLevel::H2 => DocBlockKind::Heading2,
                        _ => DocBlockKind::Heading3,
                    });
                    current_indent = 0;
                }
                Tag::Paragraph => {
                    if current_kind.is_none() && !in_table_row {
                        current_kind = Some(if in_blockquote {
                            DocBlockKind::Quote
                        } else {
                            DocBlockKind::Paragraph
                        });
                        current_indent = 0;
                    }
                }
                Tag::BlockQuote(_) => {
                    flush_current(
                        &mut blocks,
                        &mut current_kind,
                        &mut current_text,
                        &mut current_prefix,
                        current_indent,
                    );
                    in_blockquote = true;
                }
                Tag::CodeBlock(_) => {
                    flush_current(
                        &mut blocks,
                        &mut current_kind,
                        &mut current_text,
                        &mut current_prefix,
                        current_indent,
                    );
                    in_code_block = true;
                    current_kind = Some(DocBlockKind::CodeBlock);
                    current_indent = 0;
                }
                Tag::List(start_num) => {
                    flush_current(
                        &mut blocks,
                        &mut current_kind,
                        &mut current_text,
                        &mut current_prefix,
                        current_indent,
                    );
                    list_stack.push(match start_num {
                        Some(n) => ListKind::Ordered(n),
                        None => ListKind::Unordered,
                    });
                }
                Tag::Item => {
                    flush_current(
                        &mut blocks,
                        &mut current_kind,
                        &mut current_text,
                        &mut current_prefix,
                        current_indent,
                    );
                    current_kind = Some(DocBlockKind::ListItem);
                    current_indent = list_stack.len().saturating_sub(1).min(4) as u8;
                    current_prefix = match list_stack.last_mut() {
                        Some(ListKind::Ordered(n)) => {
                            let label = format!("{n}.");
                            *n += 1;
                            label
                        }
                        _ => "–".to_string(),
                    };
                }
                Tag::TableRow | Tag::TableHead => {
                    flush_current(
                        &mut blocks,
                        &mut current_kind,
                        &mut current_text,
                        &mut current_prefix,
                        current_indent,
                    );
                    in_table_row = true;
                    table_cells.clear();
                }
                Tag::TableCell => {
                    current_cell.clear();
                }
                Tag::Link { .. } => {
                    if !in_table_row
                        && !current_text.is_empty()
                        && !current_text.ends_with(' ')
                        && !current_text.ends_with('\n')
                    {
                        current_text.push(' ');
                    }
                }
                _ => {}
            },
            Event::End(tag_end) => match tag_end {
                TagEnd::Heading(_) | TagEnd::Paragraph | TagEnd::Item => {
                    flush_current(
                        &mut blocks,
                        &mut current_kind,
                        &mut current_text,
                        &mut current_prefix,
                        current_indent,
                    );
                }
                TagEnd::BlockQuote(_) => {
                    flush_current(
                        &mut blocks,
                        &mut current_kind,
                        &mut current_text,
                        &mut current_prefix,
                        current_indent,
                    );
                    in_blockquote = false;
                }
                TagEnd::CodeBlock => {
                    flush_current(
                        &mut blocks,
                        &mut current_kind,
                        &mut current_text,
                        &mut current_prefix,
                        current_indent,
                    );
                    in_code_block = false;
                }
                TagEnd::List(_) => {
                    flush_current(
                        &mut blocks,
                        &mut current_kind,
                        &mut current_text,
                        &mut current_prefix,
                        current_indent,
                    );
                    list_stack.pop();
                }
                TagEnd::TableCell => {
                    if in_table_row {
                        table_cells.push(current_cell.trim().to_string());
                        current_cell.clear();
                    }
                }
                TagEnd::TableRow | TagEnd::TableHead => {
                    if in_table_row && !table_cells.is_empty() {
                        blocks.push(DocBlockData {
                            kind: DocBlockKind::TableRow,
                            text: table_cells.join(" | "),
                            prefix: String::new(),
                            indent_level: 0,
                        });
                    }
                    in_table_row = false;
                    table_cells.clear();
                }
                _ => {}
            },
            Event::Text(t) => {
                let decoded = decode_html_entities(&t);
                if in_table_row {
                    push_spaced(&mut current_cell, &decoded);
                } else {
                    if current_kind.is_none() {
                        current_kind = Some(if in_blockquote {
                            DocBlockKind::Quote
                        } else {
                            DocBlockKind::Paragraph
                        });
                    }
                    push_spaced(&mut current_text, &decoded);
                }
            }
            Event::Code(c) => {
                // Без лишних обратных кавычек в прозе для чистого читабельного вида
                if in_table_row {
                    push_spaced(&mut current_cell, &c);
                } else {
                    if current_kind.is_none() {
                        current_kind = Some(if in_blockquote {
                            DocBlockKind::Quote
                        } else {
                            DocBlockKind::Paragraph
                        });
                    }
                    push_spaced(&mut current_text, &c);
                }
            }
            Event::TaskListMarker(checked) => {
                let marker = if checked { "[x] " } else { "[ ] " };
                current_text.push_str(marker);
            }
            Event::SoftBreak => {
                if in_table_row {
                    current_cell.push(' ');
                } else if in_code_block {
                    current_text.push('\n');
                } else if !current_text.ends_with(' ') {
                    current_text.push(' ');
                }
            }
            Event::HardBreak => {
                if in_table_row {
                    current_cell.push(' ');
                } else {
                    current_text.push('\n');
                }
            }
            Event::Rule => {
                flush_current(
                    &mut blocks,
                    &mut current_kind,
                    &mut current_text,
                    &mut current_prefix,
                    current_indent,
                );
                blocks.push(DocBlockData {
                    kind: DocBlockKind::Divider,
                    text: String::new(),
                    prefix: String::new(),
                    indent_level: 0,
                });
            }
            Event::Html(raw) => {
                flush_current(
                    &mut blocks,
                    &mut current_kind,
                    &mut current_text,
                    &mut current_prefix,
                    current_indent,
                );
                parse_html_fragment(&raw, &mut blocks, max_blocks);
            }
            Event::InlineHtml(raw) => {
                handle_inline_html(
                    &raw,
                    &mut blocks,
                    &mut current_kind,
                    &mut current_text,
                    &mut current_prefix,
                    &mut current_indent,
                    in_table_row,
                    &mut current_cell,
                    in_blockquote,
                );
            }
            _ => {}
        }
    }

    if blocks.len() < max_blocks {
        flush_current(
            &mut blocks,
            &mut current_kind,
            &mut current_text,
            &mut current_prefix,
            current_indent,
        );
    }

    blocks
}

#[allow(clippy::too_many_arguments)]
fn handle_inline_html(
    raw: &str,
    blocks: &mut Vec<DocBlockData>,
    current_kind: &mut Option<DocBlockKind>,
    current_text: &mut String,
    current_prefix: &mut String,
    current_indent: &mut u8,
    in_table_row: bool,
    current_cell: &mut String,
    in_blockquote: bool,
) {
    let trimmed = raw.trim();
    if trimmed.starts_with("<!--") {
        return;
    }
    let tag_name = trimmed
        .trim_start_matches('<')
        .trim_start_matches('/')
        .split(|c: char| c.is_whitespace() || c == '>' || c == '/')
        .next()
        .unwrap_or("")
        .to_lowercase();
    let is_closing = trimmed.starts_with("</");

    match tag_name.as_str() {
        "br" => {
            if in_table_row {
                current_cell.push(' ');
            } else if !current_text.trim().is_empty() {
                if let Some(k) = current_kind.take() {
                    blocks.push(DocBlockData {
                        kind: k,
                        text: current_text.trim().to_string(),
                        prefix: std::mem::take(current_prefix),
                        indent_level: *current_indent,
                    });
                }
                current_text.clear();
            }
        }
        "hr" => {
            if !in_table_row && !current_text.trim().is_empty() {
                if let Some(k) = current_kind.take() {
                    blocks.push(DocBlockData {
                        kind: k,
                        text: current_text.trim().to_string(),
                        prefix: std::mem::take(current_prefix),
                        indent_level: *current_indent,
                    });
                }
                current_text.clear();
            }
            blocks.push(DocBlockData {
                kind: DocBlockKind::Divider,
                text: String::new(),
                prefix: String::new(),
                indent_level: 0,
            });
        }
        "p" | "div" | "h1" | "h2" | "h3" | "h4" | "tr" | "li" if is_closing => {
            if !in_table_row && !current_text.trim().is_empty() {
                if let Some(k) = current_kind.take() {
                    blocks.push(DocBlockData {
                        kind: k,
                        text: current_text.trim().to_string(),
                        prefix: std::mem::take(current_prefix),
                        indent_level: *current_indent,
                    });
                }
                current_text.clear();
            }
        }
        "img" => {
            if let Some(alt) = extract_html_attr(trimmed, "alt") {
                let alt_clean = decode_html_entities(&alt).trim().to_string();
                if !alt_clean.is_empty()
                    && !alt_clean.eq_ignore_ascii_case("banner")
                    && !alt_clean.eq_ignore_ascii_case("wave")
                    && !alt_clean.eq_ignore_ascii_case("dev")
                {
                    if in_table_row {
                        push_spaced(current_cell, &alt_clean);
                    } else {
                        if current_kind.is_none() {
                            *current_kind = Some(if in_blockquote {
                                DocBlockKind::Quote
                            } else {
                                DocBlockKind::Paragraph
                            });
                        }
                        push_spaced(current_text, &alt_clean);
                    }
                }
            }
        }
        // Inline-теги (<code>, <b>, <span>, <a>, <em> и т.д.) не разрывают строку!
        _ => {}
    }
}

fn push_spaced(dst: &mut String, part: &str) {
    if part.is_empty() {
        return;
    }
    if !dst.is_empty()
        && !dst.ends_with(' ')
        && !dst.ends_with('\n')
        && !part.starts_with(' ')
        && !part.starts_with(',')
        && !part.starts_with('.')
        && !part.starts_with(':')
        && !part.starts_with(';')
        && !part.starts_with(')')
    {
        dst.push(' ');
    }
    dst.push_str(part);
}

fn parse_html_fragment(html: &str, blocks: &mut Vec<DocBlockData>, max_blocks: usize) {
    let mut pos = 0usize;
    let mut current_kind: Option<DocBlockKind> = None;
    let mut current_text = String::new();
    let mut in_tr = false;
    let mut tr_cells: Vec<String> = Vec::new();
    let mut cell_text = String::new();
    let mut in_cell = false;
    let mut in_li = false;

    let flush_html_block =
        |blocks: &mut Vec<DocBlockData>, kind: &mut Option<DocBlockKind>, text: &mut String| {
            let trimmed = text.trim().to_string();
            let k = kind.take().unwrap_or(DocBlockKind::Paragraph);
            if !trimmed.is_empty() && blocks.len() < max_blocks {
                blocks.push(DocBlockData {
                    kind: k,
                    text: trimmed,
                    prefix: if k == DocBlockKind::ListItem {
                        "–".to_string()
                    } else {
                        String::new()
                    },
                    indent_level: 0,
                });
            }
            text.clear();
        };

    while pos < html.len() && blocks.len() < max_blocks {
        if let Some(lt_rel) = html[pos..].find('<') {
            let text_part = &html[pos..pos + lt_rel];
            let cleaned = normalize_html_whitespace(&decode_html_entities(text_part));
            if !cleaned.is_empty() {
                if in_cell {
                    push_spaced(&mut cell_text, &cleaned);
                } else {
                    if current_kind.is_none() {
                        current_kind = Some(if in_li {
                            DocBlockKind::ListItem
                        } else {
                            DocBlockKind::Paragraph
                        });
                    }
                    push_spaced(&mut current_text, &cleaned);
                }
            }

            let tag_start = pos + lt_rel + 1;
            let Some(gt_rel) = html[tag_start..].find('>') else {
                break;
            };
            let raw_tag = html[tag_start..tag_start + gt_rel].trim();
            pos = tag_start + gt_rel + 1;

            if raw_tag.starts_with("!--") {
                continue;
            }

            let is_closing = raw_tag.starts_with('/');
            let tag_name = raw_tag
                .trim_start_matches('/')
                .split(|c: char| c.is_whitespace() || c == '/')
                .next()
                .unwrap_or("")
                .to_lowercase();

            match tag_name.as_str() {
                "h1" if !is_closing => {
                    flush_html_block(blocks, &mut current_kind, &mut current_text);
                    current_kind = Some(DocBlockKind::Heading1);
                }
                "h2" if !is_closing => {
                    flush_html_block(blocks, &mut current_kind, &mut current_text);
                    current_kind = Some(DocBlockKind::Heading2);
                }
                "h3" | "h4" if !is_closing => {
                    flush_html_block(blocks, &mut current_kind, &mut current_text);
                    current_kind = Some(DocBlockKind::Heading3);
                }
                "h1" | "h2" | "h3" | "h4" if is_closing => {
                    flush_html_block(blocks, &mut current_kind, &mut current_text);
                }
                "hr" => {
                    flush_html_block(blocks, &mut current_kind, &mut current_text);
                    if blocks.len() < max_blocks {
                        blocks.push(DocBlockData {
                            kind: DocBlockKind::Divider,
                            text: String::new(),
                            prefix: String::new(),
                            indent_level: 0,
                        });
                    }
                }
                "blockquote" if !is_closing => {
                    flush_html_block(blocks, &mut current_kind, &mut current_text);
                    current_kind = Some(DocBlockKind::Quote);
                }
                "blockquote" if is_closing => {
                    flush_html_block(blocks, &mut current_kind, &mut current_text);
                }
                "li" if !is_closing => {
                    flush_html_block(blocks, &mut current_kind, &mut current_text);
                    in_li = true;
                    current_kind = Some(DocBlockKind::ListItem);
                }
                "li" if is_closing => {
                    flush_html_block(blocks, &mut current_kind, &mut current_text);
                    in_li = false;
                }
                "tr" if !is_closing => {
                    flush_html_block(blocks, &mut current_kind, &mut current_text);
                    in_tr = true;
                    tr_cells.clear();
                }
                "tr" if is_closing => {
                    if in_tr && !tr_cells.is_empty() && blocks.len() < max_blocks {
                        blocks.push(DocBlockData {
                            kind: DocBlockKind::TableRow,
                            text: tr_cells.join(" | "),
                            prefix: String::new(),
                            indent_level: 0,
                        });
                    }
                    in_tr = false;
                    in_cell = false;
                    tr_cells.clear();
                }
                "td" | "th" if !is_closing => {
                    if in_tr {
                        in_cell = true;
                        cell_text.clear();
                    }
                }
                "td" | "th" if is_closing => {
                    if in_tr && in_cell {
                        let t = cell_text.trim().to_string();
                        if !t.is_empty() {
                            tr_cells.push(t);
                        }
                        cell_text.clear();
                        in_cell = false;
                    }
                }
                "p" | "div" if is_closing => {
                    if !in_tr {
                        flush_html_block(blocks, &mut current_kind, &mut current_text);
                    }
                }
                "br" => {
                    if in_cell {
                        cell_text.push(' ');
                    } else {
                        flush_html_block(blocks, &mut current_kind, &mut current_text);
                    }
                }
                "img" => {
                    if let Some(alt) = extract_html_attr(raw_tag, "alt") {
                        let alt_clean = decode_html_entities(&alt).trim().to_string();
                        if !alt_clean.is_empty()
                            && !alt_clean.eq_ignore_ascii_case("banner")
                            && !alt_clean.eq_ignore_ascii_case("wave")
                        {
                            if in_cell {
                                push_spaced(&mut cell_text, &alt_clean);
                            } else {
                                if current_kind.is_none() {
                                    current_kind = Some(DocBlockKind::Paragraph);
                                }
                                push_spaced(&mut current_text, &alt_clean);
                            }
                        }
                    }
                }
                _ => {}
            }
        } else {
            let cleaned = normalize_html_whitespace(&decode_html_entities(&html[pos..]));
            if !cleaned.is_empty() {
                if in_cell {
                    push_spaced(&mut cell_text, &cleaned);
                } else {
                    if current_kind.is_none() {
                        current_kind = Some(DocBlockKind::Paragraph);
                    }
                    push_spaced(&mut current_text, &cleaned);
                }
            }
            break;
        }
    }

    flush_html_block(blocks, &mut current_kind, &mut current_text);
}

fn extract_html_attr(raw_tag: &str, attr_name: &str) -> Option<String> {
    let lower = raw_tag.to_lowercase();
    let needle = format!("{attr_name}=");
    let pos = lower.find(&needle)?;
    let rest = raw_tag[pos + needle.len()..].trim_start();
    let quote = rest.chars().next()?;
    if quote == '"' || quote == '\'' {
        let inner = &rest[1..];
        let end = inner.find(quote)?;
        Some(inner[..end].to_string())
    } else {
        None
    }
}

fn normalize_html_whitespace(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn decode_html_entities(input: &str) -> String {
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
                "nbsp" => Some(' '),
                "middot" => Some('·'),
                "mdash" => Some('—'),
                "ndash" => Some('–'),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_markdown_blocks_structure_and_no_bullets() {
        let md = "\
# Заголовок 1

Обычный абзац с `кодом`.

## Раздел 2

- Первый пункт
- Второй пункт

1. Шаг один
2. Шаг два

> Важная цитата

```rust
fn main() {}
```

---

| Колонка A | Колонка B |
| --- | --- |
| 1 | 2 |
";
        let blocks = parse_markdown_blocks(md, 200);
        assert!(blocks
            .iter()
            .any(|b| b.kind == DocBlockKind::Heading1 && b.text == "Заголовок 1"));
        assert!(blocks
            .iter()
            .any(|b| b.kind == DocBlockKind::Heading2 && b.text == "Раздел 2"));
        assert!(blocks
            .iter()
            .any(|b| b.kind == DocBlockKind::Paragraph && b.text == "Обычный абзац с кодом."));
        assert!(blocks
            .iter()
            .any(|b| b.kind == DocBlockKind::Quote && b.text == "Важная цитата"));
        assert!(blocks
            .iter()
            .any(|b| b.kind == DocBlockKind::CodeBlock && b.text.contains("fn main()")));
        assert!(blocks.iter().any(|b| b.kind == DocBlockKind::Divider));
        assert!(blocks
            .iter()
            .any(|b| b.kind == DocBlockKind::TableRow && b.text == "Колонка A | Колонка B"));

        for b in &blocks {
            assert!(!b.prefix.contains('•'));
            assert!(!b.text.contains('•'));
        }
    }

    #[test]
    fn test_parse_markdown_html_tables_and_entities() {
        let md = r#"
<div align="center">
  <h1>sqrt(A) &middot; sqrtALIL</h1>
  <hr />
</div>
<table>
  <tr><td>Desktop</td><td>C# &amp; Rust</td></tr>
</table>
"#;
        let blocks = parse_markdown_blocks(md, 200);
        assert!(blocks
            .iter()
            .any(|b| b.kind == DocBlockKind::Heading1 && b.text == "sqrt(A) · sqrtALIL"));
        assert!(blocks.iter().any(|b| b.kind == DocBlockKind::Divider));
        assert!(blocks
            .iter()
            .any(|b| b.kind == DocBlockKind::TableRow && b.text == "Desktop | C# & Rust"));
    }

    #[test]
    fn test_inline_html_code_tags_stay_on_one_line() {
        let md = r#"<code>C#</code> &middot; <code>.NET 8</code> &middot; <code>WPF</code>"#;
        let blocks = parse_markdown_blocks(md, 50);
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].kind, DocBlockKind::Paragraph);
        assert_eq!(blocks[0].text, "C# · .NET 8 · WPF");
    }
}
