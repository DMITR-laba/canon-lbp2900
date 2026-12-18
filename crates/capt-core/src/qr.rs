use qrcode::{Color, QrCode};

pub fn render_qr_svg(text: &str) -> Result<String, String> {
    let code = QrCode::new(text.as_bytes()).map_err(|e| e.to_string())?;
    let w = code.width();
    let quiet = 2usize;
    let total = w + quiet * 2;
    let mut svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {total} {total}" shape-rendering="crispEdges"><rect width="{total}" height="{total}" fill="#ffffff"/>"##
    );
    for y in 0..w {
        for x in 0..w {
            if code[(x, y)] == Color::Dark {
                let px = x + quiet;
                let py = y + quiet;
                svg.push_str(&format!(r##"<rect x="{px}" y="{py}" width="1" height="1" fill="#000000"/>"##));
            }
        }
    }
    svg.push_str("</svg>");
    Ok(svg)
}
