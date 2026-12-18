use capt_core::{PrintPageData, PrintProfile, RasterProcessor};
use std::sync::Arc;

pub fn decode_pwg_pages(data: &[u8], profile: &PrintProfile) -> Result<Vec<PrintPageData>, String> {
    if data.len() < 4 || &data[0..4] != b"RaS2" {
        return Err("Invalid PWG Raster stream (missing RaS2).".to_string());
    }
    let mut pos = 4usize;
    let dst_w = profile.paper.printable_width_px() as usize;
    let dst_h = profile.paper.printable_height_px() as usize;
    let dst_line_bytes = profile.paper.printable_width_bytes();
    let mut pages = Vec::new();

    while pos + 1796 <= data.len() {
        let hdr = &data[pos..pos + 1796];
        pos += 1796;

        let width = read_be_u32(hdr, 376) as usize;
        let height = read_be_u32(hdr, 380) as usize;
        let bpp = read_be_u32(hdr, 388) as usize;
        let bpl = read_be_u32(hdr, 392) as usize;
        let color_space = read_be_u32(hdr, 400);

        if width == 0 || height == 0 || bpl == 0 {
            break;
        }

        let mut gray = vec![255u8; dst_w * dst_h];
        let mut line_buf = vec![0u8; bpl];
        let scale = (dst_w as f64 / width as f64).min(dst_h as f64 / height as f64);
        let scaled_w = ((width as f64 * scale).round() as usize).clamp(1, dst_w);
        let scaled_h = ((height as f64 * scale).round() as usize).clamp(1, dst_h);
        let off_x = (dst_w - scaled_w) / 2;
        let off_y = (dst_h - scaled_h) / 2;

        let mut src_line = 0usize;
        while src_line < height && pos < data.len() {
            let line_rep = (data[pos] as usize) + 1;
            pos += 1;
            let mut x = 0usize;
            while x < bpl && pos < data.len() {
                let pack = data[pos] as i8;
                pos += 1;
                if pack >= 0 {
                    let rep = (pack as usize) + 1;
                    let pixel_bytes = (bpp / 8).max(1);
                    if pos + pixel_bytes > data.len() {
                        break;
                    }
                    let px = &data[pos..pos + pixel_bytes];
                    pos += pixel_bytes;
                    for _ in 0..rep {
                        if x + pixel_bytes <= bpl {
                            line_buf[x..x + pixel_bytes].copy_from_slice(px);
                            x += pixel_bytes;
                        }
                    }
                } else {
                    let count = ((-pack as isize) + 1) as usize;
                    let to_copy = count.min(bpl.saturating_sub(x)).min(data.len().saturating_sub(pos));
                    line_buf[x..x + to_copy].copy_from_slice(&data[pos..pos + to_copy]);
                    pos += to_copy;
                    x += to_copy;
                }
            }

            let y_start = (src_line * scaled_h) / height;
            let y_end = (((src_line + line_rep) * scaled_h) / height).min(scaled_h);
            for dy in y_start..y_end {
                let dst_y = dy + off_y;
                if dst_y >= dst_h {
                    continue;
                }
                let row_off = dst_y * dst_w + off_x;
                for dx in 0..scaled_w {
                    let sx = (dx * width) / scaled_w;
                    let g = match bpp {
                        1 => {
                            let idx = sx >> 3;
                            if idx < bpl && ((line_buf[idx] >> (7 - (sx & 7))) & 1) != 0 {
                                0u8
                            } else {
                                255u8
                            }
                        }
                        8 if color_space == 6 || color_space == 20 => 255u8.saturating_sub(line_buf[sx]),
                        8 => line_buf[sx],
                        24 | 32 => {
                            let stride = bpp / 8;
                            let idx = sx * stride;
                            if idx + 2 < bpl {
                                ((line_buf[idx] as u32 * 77
                                    + line_buf[idx + 1] as u32 * 150
                                    + line_buf[idx + 2] as u32 * 29)
                                    >> 8) as u8
                            } else {
                                255u8
                            }
                        }
                        _ => 255u8,
                    };
                    gray[row_off + dx] = g;
                }
            }
            src_line += line_rep;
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
        pages.push(PrintPageData {
            mono_1bpp: Arc::new(mono),
            line_size_bytes: dst_line_bytes,
            line_count: dst_h as i32,
        });
    }

    Ok(pages)
}

#[inline]
fn read_be_u32(buf: &[u8], off: usize) -> u32 {
    u32::from_be_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}
