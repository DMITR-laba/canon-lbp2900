use capt_core::{PaperFormat, PrintPageData, PrintProfile, RasterProcessor};
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use std::io::{Read, Write};
use std::sync::Arc;

pub fn is_cm1g_signature(data: &[u8]) -> bool {
    data.len() >= 8 && &data[0..4] == b"CM1G"
}

pub fn is_cg8_signature(data: &[u8]) -> bool {
    data.len() >= 8 && &data[0..4] == b"CG8\x01"
}

pub fn encode_cm1g_pages(pages: &[PrintPageData]) -> Result<Vec<u8>, String> {
    if pages.is_empty() {
        return Err("Нет страниц для кодирования CM1G.".to_string());
    }
    let mut out = Vec::with_capacity(8 + pages.len() * 64_000);
    out.extend_from_slice(b"CM1G");
    out.extend_from_slice(&(pages.len() as i32).to_le_bytes());

    for (idx, page) in pages.iter().enumerate() {
        if page.line_size_bytes <= 0 || page.line_count <= 0 {
            return Err(format!("Некорректные размеры страницы #{} для CM1G.", idx + 1));
        }
        let expected_len = (page.line_size_bytes as usize)
            .checked_mul(page.line_count as usize)
            .ok_or_else(|| "Переполнение размера буфера CM1G.".to_string())?;
        if page.mono_1bpp.len() < expected_len {
            return Err(format!("Некорректный буфер страницы #{} для CM1G.", idx + 1));
        }
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        encoder
            .write_all(&page.mono_1bpp[..expected_len])
            .map_err(|e| format!("Ошибка gzip при кодировании CM1G: {e}"))?;
        let compressed = encoder
            .finish()
            .map_err(|e| format!("Ошибка завершения gzip для CM1G: {e}"))?;

        out.extend_from_slice(&page.line_size_bytes.to_le_bytes());
        out.extend_from_slice(&page.line_count.to_le_bytes());
        out.extend_from_slice(&(compressed.len() as i32).to_le_bytes());
        out.extend_from_slice(&compressed);
    }
    Ok(out)
}

pub fn decode_cm1g_pages(data: &[u8]) -> Result<Vec<PrintPageData>, String> {
    if !is_cm1g_signature(data) {
        return Err("Отсутствует сигнатура CM1G.".to_string());
    }
    let page_count = i32::from_le_bytes([data[4], data[5], data[6], data[7]]);
    if page_count <= 0 || page_count > 2000 {
        return Err(format!("Некорректное число страниц в CM1G: {page_count}"));
    }
    let mut pages = Vec::with_capacity(page_count as usize);
    let mut pos = 8usize;

    for _ in 0..page_count {
        if pos + 12 > data.len() {
            return Err("Повреждённый контейнер CM1G (заголовок страницы).".to_string());
        }
        let line_bytes = i32::from_le_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]);
        let line_count = i32::from_le_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]]);
        let comp_len = i32::from_le_bytes([data[pos + 8], data[pos + 9], data[pos + 10], data[pos + 11]]);
        pos += 12;

        if line_bytes <= 0
            || line_bytes > 16384
            || line_count <= 0
            || line_count > 32768
            || comp_len <= 0
            || pos + (comp_len as usize) > data.len()
        {
            return Err("Повреждённый контейнер CM1G (параметры или длина данных).".to_string());
        }

        let expected_len = (line_bytes as usize) * (line_count as usize);
        let mut mono = vec![0u8; expected_len];
        let slice = &data[pos..pos + (comp_len as usize)];
        let mut gz = GzDecoder::new(slice);
        gz.read_exact(&mut mono)
            .map_err(|e| format!("Ошибка распаковки CM1G: {e}"))?;
        pos += comp_len as usize;

        pages.push(PrintPageData {
            mono_1bpp: Arc::new(mono),
            line_size_bytes: line_bytes,
            line_count,
        });
    }
    Ok(pages)
}

pub fn build_cg8_container(width: i32, height: i32, gray8: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(16 + gray8.len());
    out.extend_from_slice(b"CG8\x01");
    out.extend_from_slice(&1i32.to_le_bytes());
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.extend_from_slice(gray8);
    out
}

pub fn decode_cg8_pages(data: &[u8], profile: &PrintProfile) -> Result<Vec<PrintPageData>, String> {
    if !is_cg8_signature(data) {
        return Err("Отсутствует сигнатура CG8.".to_string());
    }
    let page_count = i32::from_le_bytes([data[4], data[5], data[6], data[7]]);
    if page_count <= 0 || page_count > 2000 {
        return Err(format!("Некорректное число страниц в CG8: {page_count}"));
    }
    let dst_w = profile.paper.printable_width_px() as usize;
    let dst_h = profile.paper.printable_height_px() as usize;
    let line_bytes = profile.paper.printable_width_bytes();
    let mut pages = Vec::with_capacity(page_count as usize);
    let mut pos = 8usize;

    for _ in 0..page_count {
        if pos + 8 > data.len() {
            return Err("Повреждённый контейнер CG8 (заголовок страницы).".to_string());
        }
        let w = i32::from_le_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]);
        let h = i32::from_le_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]]);
        pos += 8;
        if w <= 0 || h <= 0 {
            return Err("Некорректные размеры страницы в CG8.".to_string());
        }
        let pixel_len = (w as usize)
            .checked_mul(h as usize)
            .ok_or_else(|| "Переполнение размера CG8.".to_string())?;
        if pos + pixel_len > data.len() {
            return Err("Повреждённый контейнер CG8 (данные страницы).".to_string());
        }
        let mono = RasterProcessor::gray8_to_mono1bpp(
            &data[pos..pos + pixel_len],
            w as usize,
            h as usize,
            dst_w,
            dst_h,
            profile.dithering,
            profile.threshold,
            profile.toner_save,
        );
        pos += pixel_len;
        pages.push(PrintPageData {
            mono_1bpp: Arc::new(mono),
            line_size_bytes: line_bytes,
            line_count: dst_h as i32,
        });
    }
    Ok(pages)
}

pub fn mono_1bpp_to_gray8(mono: &[u8], line_bytes: usize, width: usize, height: usize) -> Vec<u8> {
    let mut gray = vec![255u8; width * height];
    for y in 0..height {
        let row_src = y * line_bytes;
        let row_dst = y * width;
        for x in 0..width {
            let idx = row_src + (x >> 3);
            if idx < mono.len() && ((mono[idx] >> (7 - (x & 7))) & 1) != 0 {
                gray[row_dst + x] = 0;
            }
        }
    }
    gray
}

pub fn render_test_page_cg8(paper: &PaperFormat, profile: &PrintProfile) -> Vec<u8> {
    let mono = RasterProcessor::generate_test_page_mono(paper, profile);
    let w = paper.printable_width_px() as usize;
    let h = paper.printable_height_px() as usize;
    let lb = paper.printable_width_bytes() as usize;
    let gray = mono_1bpp_to_gray8(&mono, lb, w, h);
    build_cg8_container(w as i32, h as i32, &gray)
}
