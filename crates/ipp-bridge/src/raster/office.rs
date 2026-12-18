use super::gdi_text::{render_elements, render_plain_text, DocElement, TextAlign};
use capt_core::{PrintPageData, PrintProfile};
use quick_xml::events::Event;
use quick_xml::Reader;
use std::collections::HashMap;
use std::io::{Cursor, Read};
use zip::ZipArchive;

pub fn contains_zip_entry(zip_bytes: &[u8], entry_name: &str) -> bool {
    let Ok(mut archive) = ZipArchive::new(Cursor::new(zip_bytes)) else {
        return false;
    };
    let found = (0..archive.len()).any(|i| {
        archive
            .by_index(i)
            .map(|f| f.name().eq_ignore_ascii_case(entry_name))
            .unwrap_or(false)
    });
    found
}

fn read_zip_entry_utf8(archive: &mut ZipArchive<Cursor<&[u8]>>, name: &str) -> Option<String> {
    let idx = (0..archive.len()).find(|&i| {
        archive
            .by_index(i)
            .map(|f| f.name().eq_ignore_ascii_case(name))
            .unwrap_or(false)
    })?;
    let mut file = archive.by_index(idx).ok()?;
    let mut s = String::new();
    file.read_to_string(&mut s).ok()?;
    Some(s)
}

pub fn render_docx(zip_bytes: &[u8], profile: &PrintProfile) -> Result<Vec<PrintPageData>, String> {
    let mut archive = ZipArchive::new(Cursor::new(zip_bytes))
        .map_err(|e| format!("Invalid DOCX zip: {e}"))?;
    let xml = read_zip_entry_utf8(&mut archive, "word/document.xml")
        .ok_or_else(|| "Invalid DOCX: missing word/document.xml".to_string())?;

    let elements = parse_docx_xml(&xml);
    if elements.is_empty() {
        return render_plain_text("", profile);
    }
    render_elements(&elements, profile)
}

fn parse_docx_xml(xml: &str) -> Vec<DocElement> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut buf = Vec::new();
    let mut elements = Vec::new();

    let mut in_table = false;
    let mut table_rows: Vec<Vec<String>> = Vec::new();
    let mut current_row: Vec<String> = Vec::new();
    let mut in_cell = false;
    let mut cell_text = String::new();

    let mut in_p = false;
    let mut p_text = String::new();
    let mut p_bold = false;
    let mut p_style = String::new();
    let mut p_align = TextAlign::Left;
    let mut p_bullet = false;
    let mut in_rpr = false;
    let mut in_t = false;

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                match name.as_str() {
                    "tbl" => {
                        in_table = true;
                        table_rows.clear();
                    }
                    "tr" if in_table => current_row.clear(),
                    "tc" if in_table => {
                        in_cell = true;
                        cell_text.clear();
                    }
                    "p" if !in_table => {
                        in_p = true;
                        p_text.clear();
                        p_bold = false;
                        p_style.clear();
                        p_align = TextAlign::Left;
                        p_bullet = false;
                    }
                    "rPr" => in_rpr = true,
                    "t" => in_t = true,
                    "numPr" if in_p => p_bullet = true,
                    _ => {}
                }
            }
            Ok(Event::Empty(ref e)) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                match name.as_str() {
                    "b" if in_rpr && in_p => p_bold = true,
                    "pStyle" if in_p => {
                        for a in e.attributes().flatten() {
                            if a.key.local_name().as_ref() == b"val" {
                                p_style = String::from_utf8_lossy(&a.value).into_owned();
                            }
                        }
                    }
                    "jc" if in_p => {
                        for a in e.attributes().flatten() {
                            if a.key.local_name().as_ref() == b"val" {
                                let v = String::from_utf8_lossy(&a.value).to_ascii_lowercase();
                                p_align = match v.as_str() {
                                    "center" => TextAlign::Center,
                                    "right" | "end" => TextAlign::Right,
                                    _ => TextAlign::Left,
                                };
                            }
                        }
                    }
                    "numPr" if in_p => p_bullet = true,
                    "tab" => {
                        if in_cell {
                            cell_text.push('\t');
                        } else if in_p {
                            p_text.push('\t');
                        }
                    }
                    "br" => {
                        if in_cell {
                            cell_text.push('\n');
                        } else if in_p {
                            p_text.push('\n');
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Text(ref e)) if in_t => {
                if let Ok(t) = e.unescape() {
                    if in_cell {
                        cell_text.push_str(&t);
                    } else if in_p {
                        p_text.push_str(&t);
                    }
                }
            }
            Ok(Event::End(ref e)) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                match name.as_str() {
                    "t" => in_t = false,
                    "rPr" => in_rpr = false,
                    "p" if in_cell => {
                        if !cell_text.is_empty() && !cell_text.ends_with('\n') {
                            cell_text.push('\n');
                        }
                    }
                    "p" if in_p => {
                        in_p = false;
                        let st = p_style.to_ascii_lowercase();
                        let (font_px, bold, space_after) = if st.contains("heading1") || st.contains("title") || st == "1" {
                            (76, true, 26)
                        } else if st.contains("heading") || st == "2" || st == "3" {
                            (62, true, 20)
                        } else {
                            (48, p_bold, 16)
                        };
                        elements.push(DocElement::Paragraph {
                            text: p_text.trim_end().to_string(),
                            bold,
                            font_px,
                            align: p_align,
                            bullet: p_bullet,
                            space_after,
                        });
                    }
                    "tc" if in_table => {
                        in_cell = false;
                        current_row.push(cell_text.trim().to_string());
                    }
                    "tr" if in_table => {
                        if !current_row.is_empty() {
                            table_rows.push(std::mem::take(&mut current_row));
                        }
                    }
                    "tbl" => {
                        in_table = false;
                        if !table_rows.is_empty() {
                            elements.push(DocElement::Table {
                                rows: std::mem::take(&mut table_rows),
                                first_row_header: true,
                                font_px: 42,
                            });
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Eof) => break,
            Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    elements
}

pub fn render_odt(zip_bytes: &[u8], profile: &PrintProfile) -> Result<Vec<PrintPageData>, String> {
    let mut archive = ZipArchive::new(Cursor::new(zip_bytes))
        .map_err(|e| format!("Invalid ODT zip: {e}"))?;
    let xml = read_zip_entry_utf8(&mut archive, "content.xml")
        .ok_or_else(|| "Invalid ODT: missing content.xml".to_string())?;

    let mut reader = Reader::from_str(&xml);
    let mut buf = Vec::new();
    let mut out = String::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Text(e)) => {
                if let Ok(t) = e.unescape() {
                    out.push_str(&t);
                }
            }
            Ok(Event::End(e)) => {
                let n = e.local_name();
                if n.as_ref() == b"p" || n.as_ref() == b"h" {
                    out.push('\n');
                }
            }
            Ok(Event::Eof) => break,
            Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    render_plain_text(&out, profile)
}

pub fn render_xlsx(zip_bytes: &[u8], profile: &PrintProfile) -> Result<Vec<PrintPageData>, String> {
    let mut archive = ZipArchive::new(Cursor::new(zip_bytes))
        .map_err(|e| format!("Invalid XLSX zip: {e}"))?;
    let shared_strings = if let Some(ss_xml) = read_zip_entry_utf8(&mut archive, "xl/sharedStrings.xml") {
        parse_shared_strings(&ss_xml)
    } else {
        Vec::new()
    };

    let mut sheet_names: Vec<String> = (0..archive.len())
        .filter_map(|i| {
            let f = archive.by_index(i).ok()?;
            let n = f.name().to_string();
            if n.to_ascii_lowercase().starts_with("xl/worksheets/sheet")
                && n.to_ascii_lowercase().ends_with(".xml")
            {
                Some(n)
            } else {
                None
            }
        })
        .collect();
    sheet_names.sort();

    let mut elements = Vec::new();
    for (idx, path) in sheet_names.iter().enumerate() {
        if let Some(sheet_xml) = read_zip_entry_utf8(&mut archive, path) {
            let rows = parse_xlsx_sheet(&sheet_xml, &shared_strings);
            if !rows.is_empty() {
                if sheet_names.len() > 1 {
                    elements.push(DocElement::Paragraph {
                        text: format!("Лист {}", idx + 1),
                        bold: true,
                        font_px: 56,
                        align: TextAlign::Left,
                        bullet: false,
                        space_after: 18,
                    });
                }
                elements.push(DocElement::Table {
                    rows,
                    first_row_header: true,
                    font_px: 38,
                });
            }
        }
    }
    if elements.is_empty() {
        return render_plain_text("Пустая таблица Excel.", profile);
    }
    render_elements(&elements, profile)
}

fn parse_shared_strings(xml: &str) -> Vec<String> {
    let mut reader = Reader::from_str(xml);
    let mut buf = Vec::new();
    let mut list = Vec::new();
    let mut cur = String::new();
    let mut in_si = false;
    let mut in_t = false;
    let mut in_rph = false;
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => match e.local_name().as_ref() {
                b"si" => {
                    in_si = true;
                    cur.clear();
                }
                b"rPh" => in_rph = true,
                b"t" if in_si && !in_rph => in_t = true,
                _ => {}
            },
            Ok(Event::Text(e)) if in_t => {
                if let Ok(t) = e.unescape() {
                    cur.push_str(&t);
                }
            }
            Ok(Event::End(e)) => match e.local_name().as_ref() {
                b"t" => in_t = false,
                b"rPh" => in_rph = false,
                b"si" => {
                    in_si = false;
                    list.push(cur.clone());
                }
                _ => {}
            },
            Ok(Event::Eof) => break,
            Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    list
}

fn parse_xlsx_sheet(xml: &str, shared: &[String]) -> Vec<Vec<String>> {
    let mut reader = Reader::from_str(xml);
    let mut buf = Vec::new();
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut current_row: HashMap<usize, String> = HashMap::new();
    let mut max_col = 0usize;

    let mut cell_col = 0usize;
    let mut cell_type = String::new();
    let mut val = String::new();
    let mut in_v = false;
    let mut in_t = false;

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => match e.local_name().as_ref() {
                b"row" => {
                    current_row.clear();
                    max_col = 0;
                }
                b"c" => {
                    cell_type.clear();
                    val.clear();
                    cell_col = current_row.len();
                    for a in e.attributes().flatten() {
                        match a.key.local_name().as_ref() {
                            b"r" => {
                                let r = String::from_utf8_lossy(&a.value);
                                if let Some(col) = parse_col_index(&r) {
                                    cell_col = col;
                                }
                            }
                            b"t" => cell_type = String::from_utf8_lossy(&a.value).into_owned(),
                            _ => {}
                        }
                    }
                }
                b"v" => {
                    in_v = true;
                    val.clear();
                }
                b"t" => {
                    in_t = true;
                    val.clear();
                }
                _ => {}
            },
            Ok(Event::Text(e)) if in_v || in_t => {
                if let Ok(t) = e.unescape() {
                    val.push_str(&t);
                }
            }
            Ok(Event::End(e)) => match e.local_name().as_ref() {
                b"v" => in_v = false,
                b"t" => in_t = false,
                b"c" => {
                    let resolved = if cell_type == "s" {
                        val.trim()
                            .parse::<usize>()
                            .ok()
                            .and_then(|idx| shared.get(idx).cloned())
                            .unwrap_or_default()
                    } else if cell_type == "b" {
                        if val.trim() == "1" {
                            "TRUE".to_string()
                        } else {
                            "FALSE".to_string()
                        }
                    } else {
                        val.clone()
                    };
                    if !resolved.is_empty() {
                        max_col = max_col.max(cell_col + 1);
                        current_row.insert(cell_col, resolved);
                    }
                }
                b"row" => {
                    if max_col > 0 {
                        let mut r = vec![String::new(); max_col];
                        for (c, v) in current_row.drain() {
                            if c < r.len() {
                                r[c] = v;
                            }
                        }
                        rows.push(r);
                    }
                }
                _ => {}
            },
            Ok(Event::Eof) => break,
            Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    rows
}

fn parse_col_index(cell_ref: &str) -> Option<usize> {
    let mut col = 0usize;
    let mut any = false;
    for b in cell_ref.bytes() {
        if b.is_ascii_alphabetic() {
            any = true;
            col = col * 26 + ((b.to_ascii_uppercase() - b'A') as usize + 1);
        } else {
            break;
        }
    }
    if any && col > 0 {
        Some(col - 1)
    } else {
        None
    }
}

pub fn render_csv(csv_text: &str, profile: &PrintProfile) -> Result<Vec<PrintPageData>, String> {
    let delim = if csv_text.lines().take(5).filter(|l| l.contains(';')).count()
        >= csv_text.lines().take(5).filter(|l| l.contains(',')).count()
        && csv_text.contains(';')
    {
        ';'
    } else if csv_text.contains('\t') && !csv_text.contains(',') {
        '\t'
    } else {
        ','
    };
    let rows: Vec<Vec<String>> = csv_text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| split_csv_line(l, delim))
        .collect();
    if rows.is_empty() {
        return render_plain_text("", profile);
    }
    let elements = vec![DocElement::Table {
        rows,
        first_row_header: true,
        font_px: 38,
    }];
    render_elements(&elements, profile)
}

fn split_csv_line(line: &str, delim: char) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '"' {
            if in_quotes && chars.peek() == Some(&'"') {
                chars.next();
                cur.push('"');
            } else {
                in_quotes = !in_quotes;
            }
        } else if c == delim && !in_quotes {
            out.push(cur.trim().to_string());
            cur.clear();
        } else {
            cur.push(c);
        }
    }
    out.push(cur.trim().to_string());
    out
}
