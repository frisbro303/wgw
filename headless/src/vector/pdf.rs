//! A Drawing as a one-page PDF. The surfaces are one free-form triangle mesh shading (type 4): each corner with its
//! color, blended smoothly across each triangle, painted in order (far to near); as one object, a viewer draws it
//! without seams between the triangles. Curves are stroked paths, points filled circles.

use std::fmt::Write;

use super::{Drawing, PT};

pub(crate) fn write(d: &Drawing) -> Result<Vec<u8>, String> {
    let (w, h) = (d.width * PT, d.height * PT);
    let x = |v: f32| v * PT;
    let y = |v: f32| h - v * PT;

    let mut content = String::new();
    if let Some(bg) = d.background {
        writeln!(content, "{:.4} {:.4} {:.4} rg 0 0 {w:.3} {h:.3} re f", bg[0], bg[1], bg[2]).unwrap();
    }
    if !d.tris.is_empty() {
        content.push_str("/Sh0 sh\n");
    }
    // Stroke opacities, each an ExtGState.
    let mut alphas: Vec<f32> = Vec::new();
    for s in &d.strokes {
        content.push_str("q ");
        if s.rgba[3] < 1.0 {
            let k = alphas.iter().position(|a| (a - s.rgba[3]).abs() < 1e-4).unwrap_or_else(|| {
                alphas.push(s.rgba[3]);
                alphas.len() - 1
            });
            write!(content, "/A{k} gs ").unwrap();
        }
        write!(content, "{:.4} {:.4} {:.4} RG {:.3} w 1 J 1 j", s.rgba[0], s.rgba[1], s.rgba[2], s.width * PT).unwrap();
        for (i, p) in s.points.iter().enumerate() {
            write!(content, " {:.3} {:.3} {}", x(p.x), y(p.y), if i == 0 { "m" } else { "l" }).unwrap();
        }
        content.push_str(" S Q\n");
    }
    for dot in &d.dots {
        let (cx, cy, r) = (x(dot.center.x), y(dot.center.y), dot.radius * PT);
        let k = 0.552_284_8 * r;
        writeln!(
            content,
            "{:.4} {:.4} {:.4} rg {:.3} {:.3} m {:.3} {:.3} {:.3} {:.3} {:.3} {:.3} c {:.3} {:.3} {:.3} {:.3} {:.3} {:.3} c \
             {:.3} {:.3} {:.3} {:.3} {:.3} {:.3} c {:.3} {:.3} {:.3} {:.3} {:.3} {:.3} c f",
            dot.rgb[0], dot.rgb[1], dot.rgb[2],
            cx + r, cy,
            cx + r, cy + k, cx + k, cy + r, cx, cy + r,
            cx - k, cy + r, cx - r, cy + k, cx - r, cy,
            cx - r, cy - k, cx - k, cy - r, cx, cy - r,
            cx + k, cy - r, cx + r, cy - k, cx + r, cy,
        )
        .unwrap();
    }

    let mut objects: Vec<Vec<u8>> = Vec::new(); // object n + 1 is objects[n]
    objects.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    objects.push(b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec());
    let shading = 5;
    let first_alpha = if d.tris.is_empty() { 5 } else { 6 };
    let mut resources = String::from("<<");
    if !d.tris.is_empty() {
        write!(resources, " /Shading << /Sh0 {shading} 0 R >>").unwrap();
    }
    if !alphas.is_empty() {
        resources.push_str(" /ExtGState <<");
        for k in 0..alphas.len() {
            write!(resources, " /A{k} {} 0 R", first_alpha + k).unwrap();
        }
        resources.push_str(" >>");
    }
    resources.push_str(" >>");
    objects.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w:.3} {h:.3}] /Resources {resources} /Contents 4 0 R >>").into_bytes());
    objects.push(stream("", content.as_bytes()));
    if !d.tris.is_empty() {
        objects.push(mesh(d, h));
    }
    for a in &alphas {
        objects.push(format!("<< /Type /ExtGState /CA {a:.4} >>").into_bytes());
    }

    let mut out = b"%PDF-1.5\n%\xe2\xe3\xcf\xd3\n".to_vec();
    let mut offsets = Vec::new();
    for (i, o) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(o);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    let mut table = format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
    for o in offsets {
        writeln!(table, "{o:010} 00000 n ").unwrap();
    }
    write!(table, "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1).unwrap();
    out.extend_from_slice(table.as_bytes());
    Ok(out)
}

/// A compressed stream object, with extra dictionary entries.
fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let packed = miniz_oxide::deflate::compress_to_vec_zlib(data, 6);
    let mut o = format!("<< {dict} /Length {} /Filter /FlateDecode >>\nstream\n", packed.len()).into_bytes();
    o.extend_from_slice(&packed);
    o.extend_from_slice(b"\nendstream");
    o
}

/// The surfaces as a type 4 shading: per corner a flag (0: each triangle on its own), x and y as 32 bits across
/// the triangles' bounds, and RGB as 8 bits each.
fn mesh(d: &Drawing, h: f32) -> Vec<u8> {
    let corners = || d.tris.iter().flat_map(|t| t.p.iter().map(|p| (p.x * PT, h - p.y * PT)));
    let (mut x0, mut x1, mut y0, mut y1) = (f32::INFINITY, f32::NEG_INFINITY, f32::INFINITY, f32::NEG_INFINITY);
    for (x, y) in corners() {
        (x0, x1, y0, y1) = (x0.min(x), x1.max(x), y0.min(y), y1.max(y));
    }
    let (x1, y1) = (x1.max(x0 + 1e-3), y1.max(y0 + 1e-3));
    let q = |v: f32, lo: f32, hi: f32| (((v - lo) / (hi - lo)).clamp(0.0, 1.0) as f64 * u32::MAX as f64).round() as u32;
    let mut data = Vec::with_capacity(d.tris.len() * 3 * 12);
    for t in &d.tris {
        for (p, rgb) in t.p.iter().zip(&t.rgb) {
            data.push(0u8);
            data.extend_from_slice(&q(p.x * PT, x0, x1).to_be_bytes());
            data.extend_from_slice(&q(h - p.y * PT, y0, y1).to_be_bytes());
            data.extend(rgb.map(|c| (c.clamp(0.0, 1.0) * 255.0).round() as u8));
        }
    }
    let dict = format!(
        "/ShadingType 4 /ColorSpace /DeviceRGB /BitsPerCoordinate 32 /BitsPerComponent 8 /BitsPerFlag 8 \
         /Decode [{x0:.4} {x1:.4} {y0:.4} {y1:.4} 0 1 0 1 0 1]"
    );
    stream(&dict, &data)
}
