use capt_core::{DitheringMode, PrintPageData, PrintProfile, RasterProcessor};
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::Arc;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, RECT};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateFontW, CreatePen, DeleteDC, DeleteObject,
    DrawTextW, FillRect, GetStockObject, LineTo, MoveToEx, SelectObject, SetBkMode, SetTextColor,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET,
    DEFAULT_PITCH, DIB_RGB_COLORS, DRAW_TEXT_FORMAT, DT_CALCRECT, DT_CENTER, DT_LEFT, DT_NOPREFIX,
    DT_RIGHT, DT_WORDBREAK, FF_DONTCARE, FW_BOLD, FW_NORMAL, HBITMAP, HBRUSH, HDC, HFONT, HGDIOBJ,
    HPEN, OUT_DEFAULT_PRECIS, PS_SOLID, TRANSPARENT, WHITE_BRUSH,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextAlign {
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone)]
pub enum DocElement {
    Paragraph {
        text: String,
        bold: bool,
        font_px: i32,
        align: TextAlign,
        bullet: bool,
        space_after: i32,
    },
    Table {
        rows: Vec<Vec<String>>,
        first_row_header: bool,
        font_px: i32,
    },
}

struct GdiPageCanvas {
    hdc: HDC,
    hbmp: HBITMAP,
    old_obj: HGDIOBJ,
    bits: *const u8,
    width: i32,
    height: i32,
}

impl GdiPageCanvas {
    fn new(width: i32, height: i32) -> Result<Self, String> {
        unsafe {
            let hdc = CreateCompatibleDC(HDC::default());
            if hdc.is_invalid() {
                return Err("CreateCompatibleDC failed".to_string());
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    biHeight: -height, // top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    biSizeImage: 0,
                    biXPelsPerMeter: 23622,
                    biYPelsPerMeter: 23622,
                    biClrUsed: 0,
                    biClrImportant: 0,
                },
                bmiColors: [Default::default()],
            };
            let mut bits: *mut c_void = null_mut();
            let hbmp = CreateDIBSection(hdc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
                .map_err(|e| format!("CreateDIBSection failed: {e}"))?;
            if hbmp.is_invalid() || bits.is_null() {
                let _ = DeleteDC(hdc);
                return Err("CreateDIBSection returned null".to_string());
            }
            let old_obj = SelectObject(hdc, hbmp);
            let mut canvas = Self {
                hdc,
                hbmp,
                old_obj,
                bits: bits as *const u8,
                width,
                height,
            };
            canvas.clear_white();
            let _ = SetBkMode(hdc, TRANSPARENT);
            let _ = SetTextColor(hdc, COLORREF(0));
            Ok(canvas)
        }
    }

    fn clear_white(&mut self) {
        unsafe {
            let rc = RECT {
                left: 0,
                top: 0,
                right: self.width,
                bottom: self.height,
            };
            let brush = HBRUSH(GetStockObject(WHITE_BRUSH).0);
            let _ = FillRect(self.hdc, &rc, brush);
        }
    }

    fn measure_text(&self, text: &str, font: HFONT, max_width: i32, align: TextAlign) -> i32 {
        unsafe {
            let old = SelectObject(self.hdc, font);
            let mut wide = to_utf16(text);
            if wide.is_empty() {
                SelectObject(self.hdc, old);
                return 0;
            }
            let mut rc = RECT {
                left: 0,
                top: 0,
                right: max_width.max(40),
                bottom: 0,
            };
            let flags = draw_flags(align) | DT_CALCRECT;
            DrawTextW(self.hdc, &mut wide, &mut rc, flags);
            SelectObject(self.hdc, old);
            rc.bottom.max(1)
        }
    }

    fn draw_text_rect(
        &self,
        text: &str,
        font: HFONT,
        left: i32,
        top: i32,
        width: i32,
        height: i32,
        align: TextAlign,
    ) {
        unsafe {
            let old = SelectObject(self.hdc, font);
            let mut wide = to_utf16(text);
            if !wide.is_empty() {
                let mut rc = RECT {
                    left,
                    top,
                    right: left + width.max(20),
                    bottom: top + height.max(20),
                };
                DrawTextW(self.hdc, &mut wide, &mut rc, draw_flags(align));
            }
            SelectObject(self.hdc, old);
        }
    }

    fn draw_rect_border(&self, pen: HPEN, left: i32, top: i32, right: i32, bottom: i32) {
        unsafe {
            let old = SelectObject(self.hdc, pen);
            let _ = MoveToEx(self.hdc, left, top, None);
            let _ = LineTo(self.hdc, right, top);
            let _ = LineTo(self.hdc, right, bottom);
            let _ = LineTo(self.hdc, left, bottom);
            let _ = LineTo(self.hdc, left, top);
            SelectObject(self.hdc, old);
        }
    }

    fn flush_to_page(&self, profile: &PrintProfile) -> PrintPageData {
        let len = (self.width as usize) * (self.height as usize) * 4;
        let bgra = unsafe { std::slice::from_raw_parts(self.bits, len) };
        let mono = if profile.dithering == DitheringMode::Threshold {
            RasterProcessor::bgra32_to_mono1bpp_threshold(
                bgra,
                self.width as usize,
                self.height as usize,
                self.width as usize,
                self.height as usize,
                profile.threshold,
                profile.toner_save,
            )
        } else {
            let mut gray = vec![255u8; (self.width as usize) * (self.height as usize)];
            for (i, px) in bgra.chunks_exact(4).enumerate() {
                gray[i] = (((px[2] as u32) * 77 + (px[1] as u32) * 150 + (px[0] as u32) * 29) >> 8) as u8;
            }
            RasterProcessor::gray8_to_mono1bpp(
                &gray,
                self.width as usize,
                self.height as usize,
                self.width as usize,
                self.height as usize,
                profile.dithering,
                profile.threshold,
                profile.toner_save,
            )
        };
        PrintPageData {
            mono_1bpp: Arc::new(mono),
            line_size_bytes: profile.paper.printable_width_bytes(),
            line_count: self.height,
        }
    }
}

impl Drop for GdiPageCanvas {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.hdc, self.old_obj);
            let _ = DeleteObject(self.hbmp);
            let _ = DeleteDC(self.hdc);
        }
    }
}

fn create_font(face: &str, px: i32, bold: bool) -> HFONT {
    let mut wide = to_utf16(face);
    wide.push(0);
    unsafe {
        CreateFontW(
            -px,
            0,
            0,
            0,
            if bold { FW_BOLD.0 as i32 } else { FW_NORMAL.0 as i32 },
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            OUT_DEFAULT_PRECIS.0 as u32,
            CLIP_DEFAULT_PRECIS.0 as u32,
            CLEARTYPE_QUALITY.0 as u32,
            DEFAULT_PITCH.0 as u32 | FF_DONTCARE.0 as u32,
            PCWSTR(wide.as_ptr()),
        )
    }
}

fn to_utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn draw_flags(align: TextAlign) -> DRAW_TEXT_FORMAT {
    let a = match align {
        TextAlign::Left => DT_LEFT,
        TextAlign::Center => DT_CENTER,
        TextAlign::Right => DT_RIGHT,
    };
    a | DT_WORDBREAK | DT_NOPREFIX
}

pub fn render_plain_text(text: &str, profile: &PrintProfile) -> Result<Vec<PrintPageData>, String> {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let elements: Vec<DocElement> = normalized
        .split('\n')
        .map(|l| DocElement::Paragraph {
            text: l.to_string(),
            bold: false,
            font_px: 46,
            align: TextAlign::Left,
            bullet: false,
            space_after: 8,
        })
        .collect();
    render_elements_with_font(&elements, profile, "Consolas")
}

pub fn render_elements(elements: &[DocElement], profile: &PrintProfile) -> Result<Vec<PrintPageData>, String> {
    render_elements_with_font(elements, profile, "Segoe UI")
}

fn render_elements_with_font(
    elements: &[DocElement],
    profile: &PrintProfile,
    default_face: &str,
) -> Result<Vec<PrintPageData>, String> {
    let w = profile.paper.printable_width_px();
    let h = profile.paper.printable_height_px();
    let margin_x = 160i32;
    let margin_y = 160i32;
    let content_w = (w - margin_x * 2).max(300);

    let mut canvas = GdiPageCanvas::new(w, h)?;
    let pen = unsafe { CreatePen(PS_SOLID, 3, COLORREF(0)) };
    let mut pages = Vec::new();
    let mut y = margin_y;
    let mut drew_anything = false;

    let mut fonts: Vec<(i32, bool, HFONT)> = Vec::new();
    let mut get_font = |px: i32, bold: bool| -> HFONT {
        if let Some(&(_, _, f)) = fonts.iter().find(|&&(p, b, _)| p == px && b == bold) {
            return f;
        }
        let f = create_font(default_face, px, bold);
        fonts.push((px, bold, f));
        f
    };

    for el in elements {
        match el {
            DocElement::Paragraph {
                text,
                bold,
                font_px,
                align,
                bullet,
                space_after,
            } => {
                if text.trim().is_empty() {
                    y += (*font_px).max(36);
                    if y > h - margin_y {
                        pages.push(canvas.flush_to_page(profile));
                        canvas.clear_white();
                        y = margin_y;
                        drew_anything = false;
                    }
                    continue;
                }
                let display = if *bullet {
                    format!("• {text}")
                } else {
                    text.clone()
                };
                let indent = if *bullet { 60 } else { 0 };
                let avail_w = (content_w - indent).max(200);
                let font = get_font(*font_px, *bold);
                let text_h = canvas.measure_text(&display, font, avail_w, *align).max(*font_px + 8);
                if y + text_h > h - margin_y && y > margin_y {
                    pages.push(canvas.flush_to_page(profile));
                    canvas.clear_white();
                    y = margin_y;
                }
                canvas.draw_text_rect(&display, font, margin_x + indent, y, avail_w, text_h + 12, *align);
                drew_anything = true;
                y += text_h + *space_after;
            }
            DocElement::Table {
                rows,
                first_row_header,
                font_px,
            } => {
                if rows.is_empty() {
                    continue;
                }
                let cols = rows.iter().map(|r| r.len()).max().unwrap_or(1).max(1);
                let col_w = (content_w / cols as i32).max(60);
                let pad = 16i32;

                for (r_idx, row) in rows.iter().enumerate() {
                    let bold = *first_row_header && r_idx == 0;
                    let font = get_font(*font_px, bold);
                    let mut row_h = *font_px + pad * 2;
                    for c_idx in 0..cols {
                        let cell = row.get(c_idx).map(String::as_str).unwrap_or("");
                        if !cell.is_empty() {
                            let mh = canvas.measure_text(cell, font, (col_w - pad * 2).max(30), TextAlign::Left);
                            row_h = row_h.max(mh + pad * 2);
                        }
                    }
                    if y + row_h > h - margin_y && y > margin_y {
                        pages.push(canvas.flush_to_page(profile));
                        canvas.clear_white();
                        y = margin_y;
                    }
                    for c_idx in 0..cols {
                        let x0 = margin_x + (c_idx as i32) * col_w;
                        let x1 = if c_idx + 1 == cols { margin_x + content_w } else { x0 + col_w };
                        canvas.draw_rect_border(pen, x0, y, x1, y + row_h);
                        let cell = row.get(c_idx).map(String::as_str).unwrap_or("");
                        if !cell.is_empty() {
                            canvas.draw_text_rect(
                                cell,
                                font,
                                x0 + pad,
                                y + pad,
                                (x1 - x0 - pad * 2).max(20),
                                row_h - pad,
                                TextAlign::Left,
                            );
                        }
                    }
                    drew_anything = true;
                    y += row_h;
                }
                y += 28;
            }
        }
    }

    if drew_anything || pages.is_empty() {
        pages.push(canvas.flush_to_page(profile));
    }

    unsafe {
        let _ = DeleteObject(pen);
        for (_, _, f) in fonts {
            let _ = DeleteObject(f);
        }
    }

    Ok(pages)
}
