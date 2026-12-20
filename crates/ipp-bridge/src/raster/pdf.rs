use capt_core::{PageRangeHelper, PrintPageData, PrintProfile, RasterProcessor};
use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::Pdf;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::{render, PixmapSettings, RenderCache, RenderSettings};
use std::sync::Arc;

pub async fn render_pdf_async(
    pdf_bytes: Vec<u8>,
    profile: PrintProfile,
    page_ranges: Vec<(i32, i32)>,
) -> Result<Vec<PrintPageData>, String> {
    tokio::task::spawn_blocking(move || render_pdf_sync(&pdf_bytes, &profile, &page_ranges))
        .await
        .map_err(|e| format!("PDF task panicked: {e}"))?
}

pub fn count_pdf_pages(pdf_bytes: &[u8]) -> Option<u32> {
    let pdf = Pdf::new(pdf_bytes.to_vec()).ok()?;
    let n = pdf.pages().len();
    if n == 0 {
        None
    } else {
        Some(n as u32)
    }
}

pub fn render_pdf_sync(
    pdf_bytes: &[u8],
    profile: &PrintProfile,
    page_ranges: &[(i32, i32)],
) -> Result<Vec<PrintPageData>, String> {
    let pdf = Pdf::new(pdf_bytes.to_vec())
        .map_err(|e| format!("Не удалось открыть PDF: {e:?}"))?;
    let all_pages = pdf.pages();
    let indices = PageRangeHelper::resolve_zero_based_indices(page_ranges, all_pages.len());

    let dst_w = profile.paper.printable_width_px() as usize;
    let dst_h = profile.paper.printable_height_px() as usize;
    let dst_line_bytes = profile.paper.printable_width_bytes();

    let cache = RenderCache::new();
    let interp_settings = InterpreterSettings::default();
    let render_settings = RenderSettings::default();

    let mut out = Vec::with_capacity(indices.len());
    let mut gray_scratch = vec![255u8; dst_w * dst_h];

    for idx in indices {
        let Some(page) = all_pages.get(idx) else {
            continue;
        };
        let (pw, ph) = page.render_dimensions();
        let pw = pw.max(1.0);
        let ph = ph.max(1.0);
        let scale = (dst_w as f32 / pw).min(dst_h as f32 / ph);
        let pixmap_settings = PixmapSettings {
            x_scale: scale,
            y_scale: scale,
            bg_color: WHITE,
        };
        let pixmap = render(page, &cache, &interp_settings, &render_settings, &pixmap_settings);
        let src_w = pixmap.width() as usize;
        let src_h = pixmap.height() as usize;
        let rgba = pixmap.data_as_u8_slice();

        gray_scratch.fill(255u8);
        let off_x = dst_w.saturating_sub(src_w) / 2;
        let off_y = dst_h.saturating_sub(src_h) / 2;
        let copy_w = src_w.min(dst_w.saturating_sub(off_x));
        let copy_h = src_h.min(dst_h.saturating_sub(off_y));

        for y in 0..copy_h {
            let src_row = y * src_w * 4;
            let dst_row = (y + off_y) * dst_w + off_x;
            for x in 0..copy_w {
                let s = src_row + x * 4;
                if s + 3 < rgba.len() {
                    let a = rgba[s + 3] as u32;
                    let inv = 255 - a;
                    let r = ((rgba[s] as u32 * a) / 255) + inv;
                    let g = ((rgba[s + 1] as u32 * a) / 255) + inv;
                    let b = ((rgba[s + 2] as u32 * a) / 255) + inv;
                    gray_scratch[dst_row + x] =
                        (((r * 77 + g * 150 + b * 29) >> 8).min(255)) as u8;
                }
            }
        }

        let mono = RasterProcessor::gray8_to_mono1bpp(
            &gray_scratch,
            dst_w,
            dst_h,
            dst_w,
            dst_h,
            profile.dithering,
            profile.threshold,
            profile.toner_save,
        );
        out.push(PrintPageData {
            mono_1bpp: Arc::new(mono),
            line_size_bytes: dst_line_bytes,
            line_count: dst_h as i32,
        });
    }

    Ok(out)
}
