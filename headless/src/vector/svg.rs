//! A Drawing as SVG: SVG can't shade a triangle smoothly, so the surfaces are an embedded PNG (the page's renderer's
//! drawing), under the curves and points as vector paths and circles.

use std::fmt::Write;

use super::Drawing;

pub(crate) fn write(d: &Drawing, surfaces_png: &[u8]) -> Vec<u8> {
    let (w, h) = (d.width, d.height);
    let rgb = |c: &[f32]| format!("rgb({},{},{})", to_byte(c[0]), to_byte(c[1]), to_byte(c[2]));
    let mut s = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w}\" height=\"{h}\" viewBox=\"0 0 {w} {h}\">\n"
    );
    if let Some(bg) = d.background {
        writeln!(s, "<rect width=\"{w}\" height=\"{h}\" fill=\"{}\"/>", rgb(&bg)).unwrap();
    }
    writeln!(
        s,
        "<image x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" preserveAspectRatio=\"none\" href=\"data:image/png;base64,{}\"/>",
        d.origin.x,
        d.origin.y,
        d.canvas.x,
        d.canvas.y,
        base64(surfaces_png)
    )
    .unwrap();
    for stroke in &d.strokes {
        let mut path = String::new();
        for (i, p) in stroke.points.iter().enumerate() {
            write!(path, "{}{:.2} {:.2}", if i == 0 { "M" } else { " L" }, p.x, p.y).unwrap();
        }
        let opacity = if stroke.rgba[3] < 1.0 { format!(" stroke-opacity=\"{:.3}\"", stroke.rgba[3]) } else { String::new() };
        writeln!(
            s,
            "<path d=\"{path}\" fill=\"none\" stroke=\"{}\"{opacity} stroke-width=\"{:.3}\" stroke-linecap=\"round\" stroke-linejoin=\"round\"/>",
            rgb(&stroke.rgba),
            stroke.width
        )
        .unwrap();
    }
    for dot in &d.dots {
        writeln!(s, "<circle cx=\"{:.2}\" cy=\"{:.2}\" r=\"{:.2}\" fill=\"{}\"/>", dot.center.x, dot.center.y, dot.radius, rgb(&dot.rgb)).unwrap();
    }
    s.push_str("</svg>\n");
    s.into_bytes()
}

fn to_byte(c: f32) -> u8 {
    (c.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn base64(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(TABLE[(n >> (18 - 6 * i)) as usize & 63] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}
