pub mod cm1g;
pub mod gdi_text;
pub mod office;
pub mod pdf;
pub mod pwg;

use capt_core::{PageRangeHelper, PrintPageData, PrintProfile, RasterProcessor};
use image::imageops::FilterType;
use image::{DynamicImage, ImageReader};
use std::io::Cursor;
use std::path::Path;
use std::sync::Arc;

pub struct UniversalDocumentRenderer;

impl UniversalDocumentRenderer {
    pub async fn render_async(
        data: &[u8],
        profile: &PrintProfile,
        content_type_hint: Option<&str>,
        file_name: Option<&str>,
        page_ranges: &[(i32, i32)],
        copies: i32,
    ) -> Result<Vec<PrintPageData>, String> {
        if data.is_empty() {
            return Err("Пустой документ.".to_string());
        }
        let ext = file_name
            .and_then(|n| Path::new(n).extension())
            .and_then(|s| s.to_str())
            .map(|s| format!(".{}", s.to_ascii_lowercase()))
            .unwrap_or_default();

        let mut already_filtered = false;
        let mut already_prerendered = false;

        let mut pages = if cm1g::is_cm1g_signature(data) {
            already_filtered = true;
            already_prerendered = true;
            cm1g::decode_cm1g_pages(data)?
        } else if cm1g::is_cg8_signature(data) {
            cm1g::decode_cg8_pages(data, profile)?
        } else if let Some(off) = find_signature(data, b"RaS2", 256) {
            pwg::decode_pwg_pages(&data[off..], profile)?
        } else if let Some(off) = find_signature(data, b"%PDF-", 256) {
            already_filtered = true;
            pdf::render_pdf_async(data[off..].to_vec(), profile.clone(), page_ranges.to_vec()).await?
        } else if is_image_signature(data) || matches!(ext.as_str(), ".ico" | ".png" | ".jpg" | ".jpeg" | ".bmp" | ".gif" | ".tif" | ".tiff" | ".webp") {
            let owned = data.to_vec();
            let prof = profile.clone();
            tokio::task::spawn_blocking(move || render_image_bytes(&owned, &prof))
                .await
                .map_err(|e| format!("Image task panicked: {e}"))??
        } else if is_zip_signature(data) && (ext == ".docx" || office::contains_zip_entry(data, "word/document.xml")) {
            let owned = data.to_vec();
            let prof = profile.clone();
            tokio::task::spawn_blocking(move || office::render_docx(&owned, &prof))
                .await
                .map_err(|e| format!("DOCX task panicked: {e}"))??
        } else if is_zip_signature(data) && (ext == ".xlsx" || office::contains_zip_entry(data, "xl/workbook.xml") || office::contains_zip_entry(data, "xl/worksheets/sheet1.xml")) {
            let owned = data.to_vec();
            let prof = profile.clone();
            tokio::task::spawn_blocking(move || office::render_xlsx(&owned, &prof))
                .await
                .map_err(|e| format!("XLSX task panicked: {e}"))??
        } else if matches!(ext.as_str(), ".csv" | ".tsv")
            || content_type_hint.map(|c| c.eq_ignore_ascii_case("text/csv") || c.eq_ignore_ascii_case("text/comma-separated-values")).unwrap_or(false)
        {
            let text = decode_text_auto(data);
            let prof = profile.clone();
            tokio::task::spawn_blocking(move || office::render_csv(&text, &prof))
                .await
                .map_err(|e| format!("CSV task panicked: {e}"))??
        } else if is_zip_signature(data) && (ext == ".odt" || office::contains_zip_entry(data, "content.xml")) {
            let owned = data.to_vec();
            let prof = profile.clone();
            tokio::task::spawn_blocking(move || office::render_odt(&owned, &prof))
                .await
                .map_err(|e| format!("ODT task panicked: {e}"))??
        } else if matches!(ext.as_str(), ".html" | ".htm" | ".svg") || looks_like_html_or_svg(data) {
            if let Some(pdf_bytes) = try_convert_with_edge_to_pdf(data, if ext == ".svg" { ".svg" } else { ".html" }).await {
                already_filtered = true;
                pdf::render_pdf_async(pdf_bytes, profile.clone(), page_ranges.to_vec()).await?
            } else if looks_like_text(data) || content_type_hint.map(|c| c.to_ascii_lowercase().contains("text")).unwrap_or(false) {
                let text = decode_text_auto(data);
                let prof = profile.clone();
                tokio::task::spawn_blocking(move || gdi_text::render_plain_text(&text, &prof))
                    .await
                    .map_err(|e| format!("Text task panicked: {e}"))??
            } else {
                return Err(format!("Неподдерживаемый формат документа ({}).", file_name.or(content_type_hint).unwrap_or("unknown")));
            }
        } else if looks_like_text(data) || content_type_hint.map(|c| c.to_ascii_lowercase().contains("text")).unwrap_or(false) {
            let text = decode_text_auto(data);
            let prof = profile.clone();
            tokio::task::spawn_blocking(move || gdi_text::render_plain_text(&text, &prof))
                .await
                .map_err(|e| format!("Text task panicked: {e}"))??
        } else {
            return Err(format!("Неподдерживаемый формат документа ({}).", file_name.or(content_type_hint).unwrap_or("unknown")));
        };

        if !already_filtered && !page_ranges.is_empty() {
            pages = PageRangeHelper::filter_pages(pages, page_ranges);
        }
        if !already_prerendered && (profile.n_up == 2 || profile.n_up == 4) {
            pages = RasterProcessor::apply_n_up_layout(pages, profile.n_up, &profile.paper);
        }
        Ok(PageRangeHelper::expand_copies(pages, copies))
    }
}

fn render_image_bytes(bytes: &[u8], profile: &PrintProfile) -> Result<Vec<PrintPageData>, String> {
    let reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| format!("Ошибка чтения изображения: {e}"))?;
    let img = reader
        .decode()
        .map_err(|e| format!("Ошибка декодирования изображения: {e}"))?;
    Ok(vec![rasterize_dynamic_image(&img, profile)])
}

fn rasterize_dynamic_image(img: &DynamicImage, profile: &PrintProfile) -> PrintPageData {
    let dst_w = profile.paper.printable_width_px() as usize;
    let dst_h = profile.paper.printable_height_px() as usize;
    let dst_line_bytes = profile.paper.printable_width_bytes();

    let orig_w = img.width().max(1);
    let orig_h = img.height().max(1);
    let rotate90 = profile.orientation == 2 || (profile.orientation == 0 && orig_w > orig_h);
    let oriented = if rotate90 { img.rotate90() } else { img.clone() };
    let ow = oriented.width().max(1) as f64;
    let oh = oriented.height().max(1) as f64;

    let scale = if profile.fit_to_page {
        (dst_w as f64 / ow).min(dst_h as f64 / oh)
    } else {
        (dst_w as f64 / ow).max(dst_h as f64 / oh)
    };
    let tw = ((ow * scale).round() as u32).max(1);
    let th = ((oh * scale).round() as u32).max(1);

    let resized = oriented.resize_exact(tw, th, FilterType::Triangle).to_rgba8();
    let mut gray = vec![255u8; dst_w * dst_h];
    let ox = ((dst_w as isize) - (tw as isize)) / 2;
    let oy = ((dst_h as isize) - (th as isize)) / 2;

    for sy in 0..th as isize {
        let dy = sy + oy;
        if dy < 0 || dy >= dst_h as isize {
            continue;
        }
        let dst_row = (dy as usize) * dst_w;
        for sx in 0..tw as isize {
            let dx = sx + ox;
            if dx < 0 || dx >= dst_w as isize {
                continue;
            }
            let p = resized.get_pixel(sx as u32, sy as u32).0;
            let alpha = p[3] as u32;
            let inv = 255 - alpha;
            let r = ((p[0] as u32 * alpha) / 255) + inv;
            let g = ((p[1] as u32 * alpha) / 255) + inv;
            let b = ((p[2] as u32 * alpha) / 255) + inv;
            gray[dst_row + dx as usize] = (((r * 77 + g * 150 + b * 29) >> 8).min(255)) as u8;
        }
    }

    let mono = RasterProcessor::gray8_to_mono1bpp(
        &gray,
        dst_w,
        dst_h,
        dst_w,
        dst_h,
        profile.dithering,
        profile.threshold,
        profile.toner_save,
    );

    PrintPageData {
        mono_1bpp: Arc::new(mono),
        line_size_bytes: dst_line_bytes,
        line_count: dst_h as i32,
    }
}

async fn try_convert_with_edge_to_pdf(data: &[u8], ext: &str) -> Option<Vec<u8>> {
    let candidates = [
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
    ];
    let edge = candidates.into_iter().find(|p| Path::new(p).exists())?;
    let id = uuid::Uuid::new_v4().simple().to_string();
    let dir = std::env::temp_dir().join(format!("canon_lbp2900_edge_{id}"));
    tokio::fs::create_dir_all(&dir).await.ok()?;
    let src_path = dir.join(format!("input{ext}"));
    let out_path = dir.join("output.pdf");
    tokio::fs::write(&src_path, data).await.ok()?;

    let src_url = format!("file:///{}", src_path.to_string_lossy().replace('\\', "/"));
    let pdf_arg = format!("--print-to-pdf={}", out_path.to_string_lossy());
    let profile_arg = format!("--user-data-dir={}", dir.join("profile").to_string_lossy());

    let mut cmd = tokio::process::Command::new(edge);
    cmd.args([
        "--headless=new",
        "--disable-gpu",
        "--no-first-run",
        "--print-to-pdf-no-header",
        &pdf_arg,
        &profile_arg,
        &src_url,
    ]);
    let status = tokio::time::timeout(std::time::Duration::from_secs(20), cmd.status())
        .await
        .ok()?
        .ok()?;
    let res = if status.success() && out_path.exists() {
        tokio::fs::read(&out_path).await.ok()
    } else {
        None
    };
    let _ = tokio::fs::remove_dir_all(&dir).await;
    res
}

fn find_signature(data: &[u8], sig: &[u8], max_offset: usize) -> Option<usize> {
    if data.len() < sig.len() {
        return None;
    }
    let limit = (data.len() - sig.len()).min(max_offset);
    (0..=limit).find(|&i| &data[i..i + sig.len()] == sig)
}

fn is_zip_signature(d: &[u8]) -> bool {
    d.len() >= 4 && &d[0..4] == b"PK\x03\x04"
}

fn is_image_signature(d: &[u8]) -> bool {
    (d.len() >= 8 && &d[0..4] == b"\x89PNG")
        || (d.len() >= 3 && &d[0..3] == b"\xFF\xD8\xFF")
        || (d.len() >= 2 && &d[0..2] == b"BM")
        || (d.len() >= 4 && &d[0..4] == b"GIF8")
        || (d.len() >= 4 && (&d[0..4] == b"II*\x00" || &d[0..4] == b"MM\x00*"))
        || (d.len() >= 12 && &d[0..4] == b"RIFF" && &d[8..12] == b"WEBP")
        || (d.len() >= 4 && d[0] == 0 && d[1] == 0 && d[2] == 1 && d[3] == 0)
}

fn looks_like_html_or_svg(d: &[u8]) -> bool {
    let n = d.len().min(512);
    let head = String::from_utf8_lossy(&d[..n]).to_ascii_lowercase();
    head.contains("<html") || head.contains("<!doctype html") || head.contains("<svg")
}

fn looks_like_text(d: &[u8]) -> bool {
    let n = d.len().min(512);
    !d[..n].contains(&0)
}

pub fn decode_text_auto(data: &[u8]) -> String {
    if data.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(&data[3..]).into_owned();
    }
    if data.starts_with(&[0xFF, 0xFE]) && data.len() >= 2 {
        let u16s: Vec<u16> = data[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&u16s);
    }
    if data.starts_with(&[0xFE, 0xFF]) && data.len() >= 2 {
        let u16s: Vec<u16> = data[2..]
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&u16s);
    }
    match std::str::from_utf8(data) {
        Ok(s) => s.to_string(),
        Err(_) => decode_windows_1251(data),
    }
}

fn decode_windows_1251(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len());
    for &b in data {
        if b < 128 {
            out.push(b as char);
        } else if b >= 192 {
            out.push(char::from_u32(1040 + (b as u32 - 192)).unwrap_or('?'));
        } else {
            let c = match b {
                128 => 'Ђ', 129 => 'Ѓ', 130 => '‚', 131 => 'ѓ', 132 => '„', 133 => '…',
                134 => '†', 135 => '‡', 136 => '€', 137 => '‰', 138 => 'Љ', 139 => '‹',
                140 => 'Њ', 141 => 'Ќ', 142 => 'Ћ', 143 => 'Џ', 144 => 'ђ', 145 => '‘',
                146 => '’', 147 => '“', 148 => '”', 149 => '•', 150 => '–', 151 => '—',
                153 => '™', 154 => 'љ', 155 => '›', 156 => 'њ', 157 => 'ќ', 158 => 'ћ',
                159 => 'џ', 160 => '\u{00a0}', 161 => 'Ў', 162 => 'ў', 163 => 'Ј', 164 => '¤',
                165 => 'Ґ', 166 => '¦', 167 => '§', 168 => 'Ё', 169 => '©', 170 => 'Є',
                171 => '«', 172 => '¬', 173 => '\u{00ad}', 174 => '®', 175 => 'Ї', 176 => '°',
                177 => '±', 178 => 'І', 179 => 'і', 180 => 'ґ', 181 => 'µ', 182 => '¶',
                183 => '·', 184 => 'ё', 185 => '№', 186 => 'є', 187 => '»', 188 => 'ј',
                189 => 'Ѕ', 190 => 'ѕ', 191 => 'ї', _ => '?',
            };
            out.push(c);
        }
    }
    out
}
