use crate::config::{DitheringMode, PaperFormat, PrintProfile};
use crate::protocol::PrintPageData;
use std::sync::Arc;

const BAYER4: [[i32; 4]; 4] = [
    [0, 8, 2, 10],
    [12, 4, 14, 6],
    [3, 11, 1, 9],
    [15, 7, 13, 5],
];

pub struct RasterProcessor;

impl RasterProcessor {
    pub fn gray8_to_mono1bpp(
        gray: &[u8],
        src_width: usize,
        src_height: usize,
        dst_width_px: usize,
        dst_height_px: usize,
        mode: DitheringMode,
        threshold: i32,
        toner_save: bool,
    ) -> Vec<u8> {
        let line_bytes = dst_width_px / 8;
        let mut out = vec![0u8; line_bytes * dst_height_px];
        let copy_w = src_width.min(dst_width_px);
        let copy_h = src_height.min(dst_height_px);
        if copy_w == 0 || copy_h == 0 || src_width == 0 {
            return out;
        }
        let max_rows = gray.len() / src_width;
        let copy_h = copy_h.min(max_rows.max(if gray.is_empty() { 0 } else { 1 }));

        match mode {
            DitheringMode::Threshold => {
                if threshold <= 0 {
                    return out;
                }
                let thr = threshold.min(256) as u8;
                let full_bytes = copy_w >> 3;
                let tail_start = full_bytes << 3;
                for y in 0..copy_h {
                    let row_start = y * src_width;
                    let avail = copy_w.min(gray.len().saturating_sub(row_start));
                    let row_gray = &gray[row_start..row_start + avail];
                    let row_full_bytes = full_bytes.min(avail >> 3);
                    let dst_row = y * line_bytes;
                    let toner_mask: u8 = if !toner_save {
                        0xFF
                    } else if (y & 1) == 0 {
                        0xAA
                    } else {
                        0x55
                    };
                    for bx in 0..row_full_bytes {
                        let sx = bx * 8;
                        let mut bits = 0u8;
                        if row_gray[sx] < thr { bits |= 0x80; }
                        if row_gray[sx + 1] < thr { bits |= 0x40; }
                        if row_gray[sx + 2] < thr { bits |= 0x20; }
                        if row_gray[sx + 3] < thr { bits |= 0x10; }
                        if row_gray[sx + 4] < thr { bits |= 0x08; }
                        if row_gray[sx + 5] < thr { bits |= 0x04; }
                        if row_gray[sx + 6] < thr { bits |= 0x02; }
                        if row_gray[sx + 7] < thr { bits |= 0x01; }
                        bits &= toner_mask;
                        if bits != 0 {
                            out[dst_row + bx] = bits;
                        }
                    }
                    let row_tail = row_full_bytes << 3;
                    for x in row_tail.max(tail_start.min(avail))..avail {
                        if row_gray[x] < thr && (!toner_save || ((x + y) & 1) == 0) {
                            out[dst_row + (x >> 3)] |= 128 >> (x & 7);
                        }
                    }
                }
                out
            }
            DitheringMode::Bayer4x4 => {
                for m in 0..copy_h {
                    let src_base = m * src_width;
                    let avail = copy_w.min(gray.len().saturating_sub(src_base));
                    let dst_base = m * line_bytes;
                    let rm = m & 3;
                    for n in 0..avail {
                        let bayer_t = BAYER4[rm][n & 3] * 16 + 8;
                        if (gray[src_base + n] as i32) < bayer_t
                            && (!toner_save || ((n + m) & 1) == 0)
                        {
                            out[dst_base + (n >> 3)] |= 128 >> (n & 7);
                        }
                    }
                }
                out
            }
            DitheringMode::FloydSteinberg | DitheringMode::Atkinson => {
                let mut ring = vec![0.0f32; copy_w * 3];
                let preload = copy_h.min(3);
                for r in 0..preload {
                    let src_base = r * src_width;
                    let dst_ring = r * copy_w;
                    for j in 0..copy_w {
                        if src_base + j < gray.len() {
                            ring[dst_ring + j] = gray[src_base + j] as f32;
                        }
                    }
                }
                let is_atkinson = mode == DitheringMode::Atkinson;
                let thr_f = threshold as f32;
                for k in 0..copy_h {
                    let cur = (k % 3) * copy_w;
                    let next1 = ((k + 1) % 3) * copy_w;
                    let next2 = ((k + 2) % 3) * copy_w;
                    let has_next1 = k + 1 < copy_h;
                    let has_next2 = k + 2 < copy_h;
                    let dst_row = k * line_bytes;
                    let mut out_byte = 0u8;
                    for l in 0..copy_w {
                        let old_val = ring[cur + l];
                        let is_black = old_val < thr_f;
                        let quantized = if is_black { 0.0f32 } else { 255.0f32 };
                        if is_black && (!toner_save || ((l + k) & 1) == 0) {
                            out_byte |= 128 >> (l & 7);
                        }
                        if (l & 7) == 7 {
                            if out_byte != 0 {
                                out[dst_row + (l >> 3)] = out_byte;
                                out_byte = 0;
                            }
                        }
                        let err = old_val - quantized;
                        if is_atkinson {
                            let d = err * 0.125;
                            if l + 1 < copy_w { ring[cur + l + 1] += d; }
                            if l + 2 < copy_w { ring[cur + l + 2] += d; }
                            if has_next1 {
                                if l > 0 { ring[next1 + l - 1] += d; }
                                ring[next1 + l] += d;
                                if l + 1 < copy_w { ring[next1 + l + 1] += d; }
                            }
                            if has_next2 {
                                ring[next2 + l] += d;
                            }
                        } else {
                            if l + 1 < copy_w { ring[cur + l + 1] += err * 0.4375; }
                            if has_next1 {
                                if l > 0 { ring[next1 + l - 1] += err * 0.1875; }
                                ring[next1 + l] += err * 0.3125;
                                if l + 1 < copy_w { ring[next1 + l + 1] += err * 0.0625; }
                            }
                        }
                    }
                    if (copy_w & 7) != 0 && out_byte != 0 {
                        out[dst_row + (copy_w >> 3)] = out_byte;
                    }
                    if k + 3 < copy_h {
                        let next_src = (k + 3) * src_width;
                        for j in 0..copy_w {
                            ring[cur + j] = if next_src + j < gray.len() {
                                gray[next_src + j] as f32
                            } else {
                                0.0
                            };
                        }
                    }
                }
                out
            }
        }
    }

    pub fn bgra32_to_mono1bpp_threshold(
        bgra: &[u8],
        src_width: usize,
        src_height: usize,
        dst_width_px: usize,
        dst_height_px: usize,
        threshold: i32,
        toner_save: bool,
    ) -> Vec<u8> {
        let line_bytes = dst_width_px / 8;
        let mut out = vec![0u8; line_bytes * dst_height_px];
        let copy_w = src_width.min(dst_width_px);
        let copy_h = src_height.min(dst_height_px);
        if copy_w == 0 || copy_h == 0 || threshold <= 0 || src_width == 0 {
            return out;
        }
        let thr = threshold;
        let full_bytes = copy_w >> 3;
        for y in 0..copy_h {
            let row_byte_base = y * src_width * 4;
            if row_byte_base >= bgra.len() {
                break;
            }
            let avail_px = copy_w.min((bgra.len() - row_byte_base) / 4);
            let row_full_bytes = full_bytes.min(avail_px >> 3);
            let dst_row = y * line_bytes;
            let toner_mask: u8 = if !toner_save {
                0xFF
            } else if (y & 1) == 0 {
                0xAA
            } else {
                0x55
            };
            #[inline(always)]
            fn luma(px: &[u8]) -> i32 {
                ((px[2] as i32) * 77 + (px[1] as i32) * 150 + (px[0] as i32) * 29) >> 8
            }
            for bx in 0..row_full_bytes {
                let s = row_byte_base + bx * 32;
                let mut bits = 0u8;
                if luma(&bgra[s..s + 4]) < thr { bits |= 0x80; }
                if luma(&bgra[s + 4..s + 8]) < thr { bits |= 0x40; }
                if luma(&bgra[s + 8..s + 12]) < thr { bits |= 0x20; }
                if luma(&bgra[s + 12..s + 16]) < thr { bits |= 0x10; }
                if luma(&bgra[s + 16..s + 20]) < thr { bits |= 0x08; }
                if luma(&bgra[s + 20..s + 24]) < thr { bits |= 0x04; }
                if luma(&bgra[s + 24..s + 28]) < thr { bits |= 0x02; }
                if luma(&bgra[s + 28..s + 32]) < thr { bits |= 0x01; }
                bits &= toner_mask;
                if bits != 0 {
                    out[dst_row + bx] = bits;
                }
            }
            let row_tail_start = row_full_bytes << 3;
            for x in row_tail_start..avail_px {
                let p = row_byte_base + x * 4;
                if luma(&bgra[p..p + 4]) < thr && (!toner_save || ((x + y) & 1) == 0) {
                    out[dst_row + (x >> 3)] |= 128 >> (x & 7);
                }
            }
        }
        out
    }

    pub fn calculate_toner_usage(mono1bpp: &[u8], total_pixels: i32) -> (i64, f64, f64) {
        if mono1bpp.is_empty() || total_pixels <= 0 {
            return (0, 0.0, 0.0);
        }
        let mut count: u64 = 0;
        let mut chunks = mono1bpp.chunks_exact(8);
        for chunk in &mut chunks {
            let word = u64::from_ne_bytes(chunk.try_into().unwrap());
            count += word.count_ones() as u64;
        }
        for &b in chunks.remainder() {
            count += b.count_ones() as u64;
        }
        let clamped = (count as i64).min(total_pixels as i64);
        let coverage = (clamped as f64) * 100.0 / (total_pixels as f64);
        let equiv = coverage / 5.0;
        (clamped, coverage, equiv)
    }

    pub fn generate_test_page_mono(paper: &PaperFormat, profile: &PrintProfile) -> Vec<u8> {
        let w = paper.printable_width_px() as usize;
        let h = paper.printable_height_px() as usize;
        let line_bytes = paper.printable_width_bytes() as usize;
        let mut mono = vec![0u8; line_bytes * h];
        let set_black = |buf: &mut [u8], x: usize, y: usize| {
            if x < w && y < h {
                buf[y * line_bytes + (x >> 3)] |= 128 >> (x & 7);
            }
        };
        // Border rectangle (thickness 8 px)
        for t in 0..8 {
            for x in 120..w.saturating_sub(120) {
                set_black(&mut mono, x, 120 + t);
                set_black(&mut mono, x, h.saturating_sub(128) + t);
            }
            for y in 120..h.saturating_sub(120) {
                set_black(&mut mono, 120 + t, y);
                set_black(&mut mono, w.saturating_sub(128) + t, y);
            }
        }
        // Calibration bars & pattern
        for k in 0..10usize {
            let y0 = 360 + k * 240;
            for dy in 0..80 {
                for x in 300..w.saturating_sub(300) {
                    if !profile.toner_save || ((x + y0 + dy) & 1) == 0 {
                        if k % 2 == 0 || (x / 16) % 2 == 0 {
                            set_black(&mut mono, x, y0 + dy);
                        }
                    }
                }
            }
        }
        mono
    }

    pub fn apply_n_up_layout(
        pages: Vec<PrintPageData>,
        n_up: i32,
        paper: &PaperFormat,
    ) -> Vec<PrintPageData> {
        if pages.is_empty() || (n_up != 2 && n_up != 4) {
            return pages;
        }
        let n_up = n_up as usize;
        let dst_w = paper.printable_width_px() as usize;
        let dst_h = paper.printable_height_px() as usize;
        let dst_line_bytes = paper.printable_width_bytes() as usize;
        let cols = if n_up == 4 { 2 } else { 1 };
        let rows = 2usize;
        let cell_w = dst_w / cols;
        let cell_h = dst_h / rows;
        let pad = 12usize.max(cell_w.min(cell_h) / 40);
        let landscape_cell = n_up == 2;
        let mut out = Vec::with_capacity((pages.len() + n_up - 1) / n_up);

        for chunk in pages.chunks(n_up) {
            let mut canvas = vec![0u8; dst_line_bytes * dst_h];
            for (j, src) in chunk.iter().enumerate() {
                let sw = (src.line_size_bytes as usize) * 8;
                let sh = src.line_count as usize;
                if sw == 0 || sh == 0 {
                    continue;
                }
                let col = j % cols;
                let row = j / cols;
                let cx = col * cell_w + pad;
                let cy = row * cell_h + pad;
                let avail_w = cell_w.saturating_sub(pad * 2).max(1);
                let avail_h = cell_h.saturating_sub(pad * 2).max(1);
                let rot_w = if landscape_cell { sh } else { sw };
                let rot_h = if landscape_cell { sw } else { sh };
                let scale = (avail_w as f64 / rot_w as f64).min(avail_h as f64 / rot_h as f64);
                let tw = ((rot_w as f64 * scale).round() as usize).max(1);
                let th = ((rot_h as f64 * scale).round() as usize).max(1);
                let ox = cx + avail_w.saturating_sub(tw) / 2;
                let oy = cy + avail_h.saturating_sub(th) / 2;
                let thin_boost = scale < 0.7;

                for dy in 0..th {
                    let ny = oy + dy;
                    if ny >= dst_h {
                        continue;
                    }
                    let sy_rot = (dy * rot_h) / th;
                    let dst_row_off = ny * dst_line_bytes;
                    for dx in 0..tw {
                        let nx = ox + dx;
                        if nx >= dst_w {
                            continue;
                        }
                        let sx_rot = (dx * rot_w) / tw;
                        let (sx, sy) = if landscape_cell {
                            (sw.saturating_sub(1 + sy_rot), sx_rot)
                        } else {
                            (sx_rot, sy_rot)
                        };
                        let mut black = is_black_safe(
                            &src.mono_1bpp,
                            src.line_size_bytes as usize,
                            sw,
                            sh,
                            sx,
                            sy,
                        );
                        if !black && thin_boost {
                            black = is_black_safe(
                                &src.mono_1bpp,
                                src.line_size_bytes as usize,
                                sw,
                                sh,
                                sx + 1,
                                sy,
                            ) || is_black_safe(
                                &src.mono_1bpp,
                                src.line_size_bytes as usize,
                                sw,
                                sh,
                                sx,
                                sy + 1,
                            );
                        }
                        if black {
                            canvas[dst_row_off + (nx >> 3)] |= 128 >> (nx & 7);
                        }
                    }
                }
            }
            out.push(PrintPageData {
                mono_1bpp: Arc::new(canvas),
                line_size_bytes: dst_line_bytes as i32,
                line_count: dst_h as i32,
            });
        }
        out
    }
}

#[inline]
fn is_black_safe(mono: &[u8], line_bytes: usize, w: usize, h: usize, x: usize, y: usize) -> bool {
    if x >= w || y >= h {
        return false;
    }
    let idx = y * line_bytes + (x >> 3);
    if idx < mono.len() {
        ((mono[idx] >> (7 - (x & 7))) & 1) != 0
    } else {
        false
    }
}
