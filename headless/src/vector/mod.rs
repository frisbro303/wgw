//! Vector figures (the "vector" feature): `.pdf` and `.svg` stills of a figure, as `save` makes PNGs.
//!
//! Experimental and self-contained: everything is in this folder, and the rest of wgw only reaches it through the
//! feature, the `mod vector` line and one arm of `save` in lib.rs (each marked "vector"), so it can be taken out by
//! deleting those and this folder.
//!
//! The scene is rebuilt from the same inputs as a PNG (mesh file, widget setup and patch) with wgw-scene's types,
//! framed by the same camera and fit, and shaded with a port of shaders/common.wgsl's `shade`, per vertex. Then:
//!
//! - Surfaces (meshes and vector arrows) are rasterised into a depth buffer of triangle ids (raster.rs). In a PDF
//!   they are drawn as vector: the triangles that show, and those around them, as one smooth-shaded triangle mesh
//!   (shading type 4) painted far to near, so there are no seams between triangles. An SVG can't shade triangles
//!   smoothly, so it embeds the surfaces as an image, drawn by the page's renderer (as a PNG would be).
//! - Curves, meshes' triangle grids, meshes' outlines and points are vector in both: each is tested against that
//!   depth buffer, as the GPU's depth test would, and only what shows is drawn.
//! - A mesh's `outline` (a width in CSS pixels, or true for 1) draws the boundary of where it shows: its silhouette,
//!   where something passes in front of it, and its open edges. It's traced in the depth buffer, so it's what shows
//!   by construction, then smoothed (`outline_smooth`, CSS pixels, 0.5 by default), in `outline_color` (black by
//!   default). With a segmentation drawn as one mesh layer per segment, that outlines every segment. Only vector
//!   output draws it so far.

mod pdf;
mod raster;
mod svg;

use std::collections::HashMap;

use glam::{Mat3, Mat4, Vec2, Vec3, Vec4};
use serde_json::Value;
use wgw_scene::array::{Data, NdArray};
use wgw_scene::camera::{self, Camera, Space, Up};
use wgw_scene::framing::Framing;
use wgw_scene::geometry::{segments, vertex_normals};
use wgw_scene::layer::{Kind, LayerData, Style};
use wgw_scene::{mesh_file, patch, Rgba};

use super::{css, page_style, Figure};

/// CSS pixels to PDF points.
const PT: f32 = 0.75;
/// The depth buffer's pixels per device pixel, each way.
const SUPERSAMPLE: f32 = 2.0;
/// How far curves are drawn in front of the surfaces they lie on, in normalized depth (as in shaders/lines.wgsl).
const LINE_OFFSET: f32 = 0.0015;

/// A triangle of a surface, on screen: corners in CSS pixels from the top left, their depth (-1 near to 1 far),
/// their shaded colors, and ids for the corners shared between triangles of one surface.
pub(crate) struct Tri {
    pub p: [Vec2; 3],
    pub z: [f32; 3],
    pub rgb: [[f32; 3]; 3],
    pub corners: [u32; 3],
    /// The layer it belongs to, by index.
    pub layer: u32,
}

/// A visible piece of a curve: CSS pixels from the top left, its color and width in CSS pixels.
pub(crate) struct Stroke {
    pub points: Vec<Vec2>,
    pub rgba: Rgba,
    pub width: f32,
}

/// A visible point: its center and radius in CSS pixels, and color.
pub(crate) struct Dot {
    pub center: Vec2,
    pub radius: f32,
    pub rgb: [f32; 3],
}

/// What a vector figure draws, far to near: the background, the surfaces, then curves and points.
pub(crate) struct Drawing {
    pub width: f32,
    pub height: f32,
    /// Where the canvas's top left is on the page (CSS pixels): negative when the page is cropped.
    pub origin: Vec2,
    pub canvas: Vec2,
    pub background: Option<Rgba>,
    pub tris: Vec<Tri>,
    pub strokes: Vec<Stroke>,
    pub dots: Vec<Dot>,
}

/// The figure as a .pdf or .svg file.
pub fn file(ext: &str, figure: &Figure, mesh: &[u8], setup: &[u8], scene: &[u8]) -> Result<Vec<u8>, String> {
    let vars = css::variables(&figure.css);
    let framing = super::framing(figure, &super::setup_json(setup)?);
    let style = page_style(&vars, framing.grid);
    let layers = layers(figure, mesh, scene, &vars)?;
    let background = figure.background.as_deref().and_then(|c| css::color(&css::substitute(c, &vars), &vars));
    let mut drawing = draw(figure, &framing, &layers, &style, ext == "pdf")?;
    drawing.background = background;
    if let Some(margin) = figure.crop {
        drawing.crop(margin);
    }
    match ext {
        "pdf" => pdf::write(&drawing),
        _ => {
            // The surfaces as an image under the vector curves and points, drawn by the page's renderer.
            let mut stage = super::stage(figure, mesh, setup, scene)?;
            stage.background = None;
            stage.shoot(0.0)?; // frames the scene with every layer, as the vector parts are
            for (name, data) in &layers {
                match data.kind {
                    Kind::Lines | Kind::Points => stage.renderer.set_number(name, "visible", 0.0),
                    Kind::Mesh => stage.renderer.set_number(name, "edges", 0.0),
                    Kind::Vectors => {}
                }
            }
            let image = stage.shoot(0.0)?;
            let png = super::encode_png(image.width, image.height, &image.rgba)?;
            Ok(svg::write(&drawing, &png))
        }
    }
}

/// The scene's layers, as a still's renderer would have them (lib.rs's `stage` and `apply`).
fn layers(figure: &Figure, mesh: &[u8], scene: &[u8], vars: &HashMap<String, String>) -> Result<Vec<(String, LayerData)>, String> {
    let mut layers: Vec<(String, LayerData)> = Vec::new();
    if !mesh.is_empty() {
        let format = if mesh.starts_with(b"WGW1") { "wgw" } else { "obj" };
        let file = mesh_file::parse(mesh, format)?;
        let (v, vs) = file.vertices()?;
        let (f, fs) = file.faces()?;
        let mut data = LayerData::new(Kind::Mesh);
        data.set_array("vertices", NdArray::new(Data::F32(v), vs)?);
        data.set_array("faces", NdArray::new(Data::U32(f), fs)?);
        if figure.flat {
            data.numbers.insert("flat".into(), 1.0);
        }
        layers.push(("mesh".into(), data));
    }
    if scene.is_empty() {
        return Ok(layers);
    }
    for (name, layer) in patch::decode(scene)?.layers {
        let Some(l) = layer else {
            layers.retain(|(n, _)| *n != name);
            continue;
        };
        let at = match layers.iter().position(|(n, _)| *n == name) {
            Some(i) => i,
            None => {
                layers.push((name.clone(), LayerData::new(Kind::parse(&l.kind).unwrap_or(Kind::Points))));
                layers.len() - 1
            }
        };
        let data = &mut layers[at].1;
        if let Some(kind) = Kind::parse(&l.kind) {
            data.kind = kind;
        }
        data.numbers.clear();
        data.colors.clear();
        if name == "mesh" && figure.flat {
            data.numbers.insert("flat".into(), 1.0);
        }
        for key in &l.remove {
            data.arrays.remove(key);
        }
        for (key, a) in l.arrays {
            data.set_array(&key, a);
        }
        for (key, value) in &l.params {
            match value {
                Value::Number(x) => {
                    data.numbers.insert(key.clone(), x.as_f64().unwrap_or(0.0));
                }
                Value::Bool(b) => {
                    data.numbers.insert(key.clone(), if *b { 1.0 } else { 0.0 });
                }
                Value::String(_) | Value::Array(_) => {
                    let list: Vec<&str> = match value {
                        Value::String(s) => vec![s.as_str()],
                        _ => value.as_array().unwrap().iter().filter_map(Value::as_str).collect(),
                    };
                    let colors: Vec<Rgba> = list.iter().filter_map(|c| css::color(c, vars)).collect();
                    if colors.len() == list.len() && !colors.is_empty() {
                        data.colors.insert(key.clone(), colors);
                    }
                }
                _ => {}
            }
        }
    }
    Ok(layers)
}

/// A pane's camera, as the renderer's `view`: model-view and projection, and where the pane is on the canvas.
#[derive(Clone)]
struct PaneView {
    model_view: Mat4,
    proj: Mat4,
    /// The pane's left and top edges and its size, in device pixels.
    x0: f32,
    top: f32,
    width: f32,
    height: f32,
    dpr: f32,
    radius: f32,
    space: Space,
    /// In 2D, the depth every point of the layer being drawn is given, so layers stack in their order.
    depth: Option<f32>,
}

impl PaneView {
    fn for_layer(&self, index: usize, count: usize) -> PaneView {
        let depth = (self.space == Space::D2).then(|| 0.9 - 1.8 * (index + 1) as f32 / (count + 1) as f32);
        PaneView { depth, ..self.clone() }
    }

    fn lit(&self, data: &LayerData) -> bool {
        data.flag("lit", self.space == Space::D3)
    }

    fn shade(&self, data: &LayerData, base: [f32; 3], normal: Vec3, pos: Vec3) -> [f32; 3] {
        if self.lit(data) { shade(base, normal, pos) } else { base }
    }

    /// A point in the layers' units on screen: CSS pixels from the canvas's top left, and its depth (-1 to 1);
    /// None behind the camera.
    fn project(&self, p: Vec3) -> Option<(Vec2, f32)> {
        self.project_view(self.model_view.transform_point3(p))
    }

    fn project_view(&self, v: Vec3) -> Option<(Vec2, f32)> {
        let clip = self.proj * Vec4::new(v.x, v.y, v.z, 1.0);
        if clip.w <= 1e-6 {
            return None;
        }
        let ndc = clip.truncate() / clip.w;
        let x = self.x0 + (ndc.x + 1.0) * 0.5 * self.width;
        let y = self.top + (1.0 - ndc.y) * 0.5 * self.height;
        Some((Vec2::new(x, y) / self.dpr, self.depth.unwrap_or(ndc.z)))
    }

    fn normal_matrix(&self) -> Mat3 {
        Mat3::from_mat4(self.model_view)
    }
}

/// The frame a still shows: the last (lib.rs's stills don't play the animation).
fn frame_of(data: &LayerData, frames: usize) -> usize {
    (frames - 1).min(data.frames() - 1)
}

fn draw(figure: &Figure, framing: &Framing, layers: &[(String, LayerData)], style: &Style, surfaces_as_vector: bool) -> Result<Drawing, String> {
    let dpr = figure.scale.unwrap_or(2.0);
    let (w, h) = ((figure.width * dpr).round().max(1.0), (figure.height * dpr).round().max(1.0));
    let frames = layers.iter().map(|(_, l)| l.frames()).max().unwrap_or(1);

    // The camera and fit, as Renderer::set_options, refit and view make them.
    let view = figure.view.clone().unwrap_or_default();
    let at = |i: usize, d: f32| view.get(i).copied().unwrap_or(d);
    let mut cam = Camera::new();
    cam.up = Up::parse(figure.up.as_deref().unwrap_or("z"));
    cam.home = (at(0, -60.0).to_radians(), at(1, 20.0).to_radians());
    cam.home_zoom = (1.0 / at(2, 1.0).max(0.25)).clamp(0.2, 4.0);
    cam.reset();
    let pane_of = |l: &LayerData| l.pane();
    let panes = layers.iter().map(|(_, l)| pane_of(l)).max().map_or(1, |p| p + 1);
    let size = (w as u32, h as u32);

    let mut views: Vec<Option<PaneView>> = Vec::new();
    for pane in 0..panes {
        let fit = camera::fit(layers.iter().map(|(_, l)| l).filter(|l| pane_of(l) == pane), None);
        let (x0, y0, pw, ph) = framing.rect(pane, panes, size);
        let cam = cam.clone().in_space(framing.space(pane));
        views.push(fit.filter(|_| pw > 0 && ph > 0).map(|fit| {
            let (pw, ph) = (pw as f32, ph as f32);
            let (v, proj) = cam.matrices(pw / ph, &fit);
            let top = h - (y0 as f32 + ph);
            PaneView { model_view: v * fit.model(), proj, x0: x0 as f32, top, width: pw, height: ph, dpr, radius: fit.radius, space: cam.space, depth: None }
        }));
    }
    let count = layers.len();

    let mut tris = Vec::new();
    let mut corner_base = 0u32;
    for (index, (_, data)) in layers.iter().enumerate() {
        let Some(view) = views[pane_of(data)].as_ref().map(|v| v.for_layer(index, count)) else { continue };
        let view = &view;
        if !data.flag("visible", true) {
            continue;
        }
        let k = frame_of(data, frames);
        let mut made = match data.kind {
            Kind::Mesh => mesh_tris(data, k, style, view, &mut corner_base)?,
            Kind::Vectors => arrow_tris(data, k, style, view, &mut corner_base)?,
            _ => continue,
        };
        made.iter_mut().for_each(|t| t.layer = index as u32);
        tris.extend(made);
    }

    let depth = raster::Depth::new(&tris, w / dpr, h / dpr, dpr * SUPERSAMPLE);
    let mut strokes = Vec::new();
    let mut dots = Vec::new();
    for (index, (_, data)) in layers.iter().enumerate() {
        let Some(view) = views[pane_of(data)].as_ref().map(|v| v.for_layer(index, count)) else { continue };
        let view = &view;
        if !data.flag("visible", true) {
            continue;
        }
        let k = frame_of(data, frames);
        match data.kind {
            Kind::Lines => strokes.extend(line_strokes(data, k, style, view, &depth)?),
            Kind::Points => dots.extend(point_dots(data, k, style, view, &depth)?),
            Kind::Mesh => {
                strokes.extend(mesh_strokes(data, k, style, view, &depth)?);
                strokes.extend(outline_strokes(data, index as u32, &depth));
            }
            Kind::Vectors => {}
        }
    }

    let tris = if surfaces_as_vector { depth.needed(tris) } else { Vec::new() };
    let canvas = Vec2::new(figure.width, figure.height);
    Ok(Drawing { width: figure.width, height: figure.height, origin: Vec2::ZERO, canvas, background: None, tris, strokes, dots })
}

impl Drawing {
    /// Shrink the page to what's drawn, with `margin` CSS pixels round it.
    fn crop(&mut self, margin: f32) {
        let mut lo = Vec2::splat(f32::INFINITY);
        let mut hi = Vec2::splat(f32::NEG_INFINITY);
        let mut grow = |p: Vec2, r: f32| {
            lo = lo.min(p - r);
            hi = hi.max(p + r);
        };
        self.tris.iter().flat_map(|t| t.p).for_each(|p| grow(p, 0.0));
        self.strokes.iter().for_each(|s| s.points.iter().for_each(|&p| grow(p, s.width / 2.0)));
        self.dots.iter().for_each(|d| grow(d.center, d.radius));
        if !lo.x.is_finite() {
            return;
        }
        let (lo, hi) = (lo - margin, hi + margin);
        let shift = |p: &mut Vec2| *p -= lo;
        self.tris.iter_mut().for_each(|t| t.p.iter_mut().for_each(shift));
        self.strokes.iter_mut().for_each(|s| s.points.iter_mut().for_each(shift));
        self.dots.iter_mut().for_each(|d| shift(&mut d.center));
        self.origin -= lo;
        (self.width, self.height) = (hi.x - lo.x, hi.y - lo.y);
    }
}

// ---- color and light, as shaders/common.wgsl

/// A value's color: the layer's stops, spread evenly over [min, max] (as gl::colormap's texture, unquantized).
fn colormap(stops: &[Rgba], value: f32, range: Vec2) -> [f32; 3] {
    let t = ((value - range.x) / (range.y - range.x)).clamp(0.0, 1.0);
    if !t.is_finite() || stops.len() == 1 {
        let s = stops[0];
        return [s[0], s[1], s[2]];
    }
    let x = t * (stops.len() - 1) as f32;
    let k = (x.floor() as usize).min(stops.len() - 2);
    let f = x - k as f32;
    let (a, b) = (stops[k], stops[k + 1]);
    [a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f, a[2] + (b[2] - a[2]) * f]
}

/// A key light from the upper left, a weak fill from the lower right and a sky/ground ambient, both sides lit.
fn shade(base: [f32; 3], normal: Vec3, pos: Vec3) -> [f32; 3] {
    let v = (-pos).normalize_or_zero();
    let mut n = normal.normalize_or_zero();
    if n.dot(v) < 0.0 {
        n = -n;
    }
    let key = Vec3::new(-0.35, 0.55, 0.75).normalize();
    let fill = Vec3::new(0.6, -0.3, 0.5).normalize();
    let light = 0.16 + 0.2 * (0.5 + 0.5 * n.y) + 0.75 * n.dot(key).max(0.0) + 0.15 * n.dot(fill).max(0.0);
    let spec = n.dot((key + v).normalize()).max(0.0).powf(40.0);
    base.map(|c| (c.max(0.0).powf(2.2) * light + 0.1 * spec).powf(1.0 / 2.2).clamp(0.0, 1.0))
}

fn values(data: &LayerData, k: usize, n: usize) -> Result<Option<&[f32]>, String> {
    data.rows("values", 1, k, Some(n))
}

// ---- surfaces

fn mesh_tris(data: &LayerData, k: usize, style: &Style, view: &PaneView, base: &mut u32) -> Result<Vec<Tri>, String> {
    let positions = data.rows("vertices", 3, k, None)?.ok_or("a mesh needs vertices")?;
    let n = positions.len() / 3;
    let faces = data.arrays.get("faces").and_then(|a| a.u32s()).ok_or("a mesh needs faces (m, 3) of vertex indices")?;
    if faces.len() % 3 != 0 || faces.iter().any(|&i| i as usize >= n) {
        return Err(format!("faces must be (m, 3) indices below {n}"));
    }
    let values = values(data, k, n)?;
    let (stops, range) = (data.stops(style), data.range());
    let flat = data.flag("flat", false);
    let at = |i: usize| Vec3::new(positions[3 * i], positions[3 * i + 1], positions[3 * i + 2]);
    let eye: Vec<Vec3> = (0..n).map(|i| view.model_view.transform_point3(at(i))).collect();
    let screen: Vec<Option<(Vec2, f32)>> = eye.iter().map(|&v| view.project_view(v)).collect();
    let base_color: Vec<[f32; 3]> = (0..n).map(|i| colormap(&stops, values.map_or(0.0, |v| v[i]), range)).collect();
    let smooth: Vec<[f32; 3]> = if flat {
        Vec::new()
    } else {
        let normals = vertex_normals(positions, faces);
        let m = view.normal_matrix();
        (0..n).map(|i| view.shade(data, base_color[i], m * Vec3::from_slice(&normals[3 * i..3 * i + 3]), eye[i])).collect()
    };
    let mut tris = Vec::with_capacity(faces.len() / 3);
    for f in faces.chunks_exact(3) {
        let [a, b, c] = [f[0] as usize, f[1] as usize, f[2] as usize];
        let (Some(pa), Some(pb), Some(pc)) = (screen[a], screen[b], screen[c]) else { continue };
        let rgb = if flat {
            let normal = (eye[b] - eye[a]).cross(eye[c] - eye[a]);
            let center = (eye[a] + eye[b] + eye[c]) / 3.0;
            [a, b, c].map(|i| view.shade(data, base_color[i], normal, center))
        } else {
            [smooth[a], smooth[b], smooth[c]]
        };
        tris.push(Tri { p: [pa.0, pb.0, pc.0], z: [pa.1, pb.1, pc.1], rgb, corners: [f[0], f[1], f[2]].map(|i| *base + i), layer: 0 });
    }
    *base += n as u32;
    Ok(tris)
}

/// Each vector's arrow (shaft, cone, cone's back), as shaders/vectors.wgsl builds it.
fn arrow_tris(data: &LayerData, k: usize, style: &Style, view: &PaneView, base: &mut u32) -> Result<Vec<Tri>, String> {
    const SIDES: usize = 12;
    let origins = data.rows("vertices", 3, k, None)?.ok_or("vectors need vertices, where the arrows start")?;
    let n = origins.len() / 3;
    let vectors = data.rows("vectors", 3, k, Some(n))?.ok_or("vectors need vectors (n, 3)")?;
    let values = values(data, k, n)?;
    let (stops, range) = (data.stops(style), data.range());
    let scale = data.number("scale", 1.0) as f32;
    let r = data.number("width", 0.006) as f32 * view.radius;
    let m = view.normal_matrix();
    let mut tris = Vec::new();
    for i in 0..n {
        let origin = Vec3::from_slice(&origins[3 * i..3 * i + 3]);
        let v = Vec3::from_slice(&vectors[3 * i..3 * i + 3]) * scale;
        let len = v.length();
        let z = if len > 1e-12 { v / len } else { Vec3::Z };
        let x = (if z.z.abs() < 0.9 { z.cross(Vec3::Z) } else { z.cross(Vec3::X) }).normalize();
        let y = z.cross(x);
        let (big, head) = (2.5 * r, (0.4 * len).min(6.0 * r));
        let color = colormap(&stops, values.map_or(0.0, |v| v[i]), range);
        // A corner: its ring part (see the shader), its angle; returns its position and normal.
        let corner = |part: usize, j: usize| -> (Vec3, Vec3) {
            let a = (j % SIDES) as f32 / SIDES as f32 * std::f32::consts::TAU;
            let cs = Vec2::new(a.cos(), a.sin());
            let cone = Vec3::new(cs.x * head, cs.y * head, big).normalize();
            let (local, normal) = match part {
                0 => (Vec3::new(cs.x * r, cs.y * r, 0.0), Vec3::new(cs.x, cs.y, 0.0)),
                1 => (Vec3::new(cs.x * r, cs.y * r, len - head), Vec3::new(cs.x, cs.y, 0.0)),
                2 => (Vec3::new(cs.x * big, cs.y * big, len - head), cone),
                3 => (Vec3::new(0.0, 0.0, len), cone),
                4 => (Vec3::new(cs.x * big, cs.y * big, len - head), -Vec3::Z),
                _ => (Vec3::new(0.0, 0.0, len - head), -Vec3::Z),
            };
            (origin + x * local.x + y * local.y + z * local.z, x * normal.x + y * normal.y + z * normal.z)
        };
        let mut quad = |ids: [(usize, usize); 3]| {
            let mut p = [Vec2::ZERO; 3];
            let mut zs = [0.0; 3];
            let mut rgb = [[0.0; 3]; 3];
            for (c, &(part, j)) in ids.iter().enumerate() {
                let (pos, normal) = corner(part, j);
                let eye = view.model_view.transform_point3(pos);
                let Some((s, d)) = view.project_view(eye) else { return };
                p[c] = s;
                zs[c] = d;
                rgb[c] = view.shade(data, color, m * normal, eye);
            }
            let corners = ids.map(|(part, j)| *base + (part * SIDES + j % SIDES) as u32);
            tris.push(Tri { p, z: zs, rgb, corners, layer: 0 });
        };
        for j in 0..SIDES {
            for (lo, hi) in [(0, 1), (2, 3)] {
                quad([(lo, j), (lo, j + 1), (hi, j + 1)]);
                quad([(lo, j), (hi, j + 1), (hi, j)]);
            }
            quad([(4, j), (5, j), (4, j + 1)]);
        }
        *base += (6 * SIDES) as u32;
    }
    Ok(tris)
}

// ---- curves and points, tested against the surfaces' depth

/// The visible pieces of polylines (each a run of vertices in order), as strokes of one color each.
struct Polylines<'a> {
    view: &'a PaneView,
    depth: &'a raster::Depth,
    offset: f32,
    width: f32,
    out: Vec<Stroke>,
}

impl Polylines<'_> {
    /// One polyline through `points` (the layers' units), in a color.
    fn add(&mut self, points: &[Vec3], rgba: Rgba) {
        let mut current: Vec<Vec2> = Vec::new();
        let flush = |current: &mut Vec<Vec2>, out: &mut Vec<Stroke>, width: f32| {
            if current.len() >= 2 {
                out.push(Stroke { points: std::mem::take(current), rgba, width });
            }
            current.clear();
        };
        for pair in points.windows(2) {
            let (Some(a), Some(b)) = (self.view.project(pair[0]), self.view.project(pair[1])) else {
                flush(&mut current, &mut self.out, self.width);
                continue;
            };
            for (from, to) in self.depth.visible(a, b, self.offset, self.width / 2.0) {
                let (p, q) = (a.0.lerp(b.0, from), a.0.lerp(b.0, to));
                if current.last().is_some_and(|l| l.distance(p) < 1e-3) {
                    current.push(q);
                } else {
                    flush(&mut current, &mut self.out, self.width);
                    current.extend([p, q]);
                }
            }
            // A hidden end breaks the polyline there.
            if current.last().is_some_and(|l| l.distance(b.0) > 1e-3) {
                flush(&mut current, &mut self.out, self.width);
            }
        }
        flush(&mut current, &mut self.out, self.width);
    }
}

fn line_strokes(data: &LayerData, k: usize, style: &Style, view: &PaneView, depth: &raster::Depth) -> Result<Vec<Stroke>, String> {
    let positions = data.rows("vertices", 3, k, None)?.ok_or("lines need vertices")?;
    let n = positions.len() / 3;
    let values = values(data, k, n)?;
    let (stops, range) = (data.stops(style), data.range());
    let at = |i: u32| Vec3::from_slice(&positions[3 * i as usize..3 * i as usize + 3]);
    let color = |i: u32| {
        let c = colormap(&stops, values.map_or(0.0, |v| v[i as usize]), range);
        [c[0], c[1], c[2], 1.0]
    };
    let mut lines = Polylines { view, depth, offset: LINE_OFFSET, width: data.number("width", 2.0) as f32, out: Vec::new() };
    // Runs of segments that follow on from each other, of one color; a curve with values changes color segment by
    // segment (each in its middle's color).
    let segs = segments(data, n)?;
    let mut run: Vec<Vec3> = Vec::new();
    let mut run_color: Option<Rgba> = None;
    let mut last: Option<u32> = None;
    for [a, b] in segs {
        let c = if values.is_some() {
            let (ca, cb) = (color(a), color(b));
            [0.5 * (ca[0] + cb[0]), 0.5 * (ca[1] + cb[1]), 0.5 * (ca[2] + cb[2]), 1.0]
        } else {
            color(a)
        };
        if last != Some(a) || run_color != Some(c) {
            if let Some(rc) = run_color {
                lines.add(&run, rc);
            }
            run = vec![at(a)];
            run_color = Some(c);
        }
        run.push(at(b));
        last = Some(b);
    }
    if let Some(rc) = run_color {
        lines.add(&run, rc);
    }
    Ok(lines.out)
}

/// A mesh's triangle grid (its `edges`, or the figure's grid).
fn mesh_strokes(data: &LayerData, k: usize, style: &Style, view: &PaneView, depth: &raster::Depth) -> Result<Vec<Stroke>, String> {
    let grid = data.flag("edges", style.grid);
    if !grid {
        return Ok(Vec::new());
    }
    let positions = data.rows("vertices", 3, k, None)?.ok_or("a mesh needs vertices")?;
    let faces = data.arrays.get("faces").and_then(|a| a.u32s()).ok_or("a mesh needs faces")?;
    let at = |i: u32| Vec3::from_slice(&positions[3 * i as usize..3 * i as usize + 3]);
    let edge_color = data.colors.get("edge_color").map(|c| c[0]).unwrap_or(style.edge);
    let mut lines = Polylines { view, depth, offset: 2.0 * LINE_OFFSET, width: 1.0 / view.dpr, out: Vec::new() };
    for e in wgw_scene::geometry::unique_edges(faces).chunks_exact(2) {
        lines.add(&[at(e[0]), at(e[1])], edge_color);
    }
    Ok(lines.out)
}

/// A mesh's `outline`: the boundary of where it shows, traced in the depth buffer (raster.rs), smoothed by a
/// Gaussian `outline_smooth` CSS pixels wide (0.5 by default, which only irons out the pixels' steps). Outlines
/// shorter than a few widths, round specks of the mesh, are left out.
fn outline_strokes(data: &LayerData, layer: u32, depth: &raster::Depth) -> Vec<Stroke> {
    let width = data.number("outline", 0.0) as f32;
    if width <= 0.0 {
        return Vec::new();
    }
    let rgba = data.colors.get("outline_color").map(|c| c[0]).unwrap_or([0.0, 0.0, 0.0, 1.0]);
    let sigma = data.number("outline_smooth", 0.5).max(0.0) as f32;
    depth
        .outlines(layer, sigma)
        .into_iter()
        .filter(|l| l.windows(2).map(|w| w[0].distance(w[1])).sum::<f32>() > (4.0 * width).max(3.0))
        .map(|points| Stroke { points, rgba, width })
        .collect()
}

fn point_dots(data: &LayerData, k: usize, style: &Style, view: &PaneView, depth: &raster::Depth) -> Result<Vec<Dot>, String> {
    let positions = data.rows("vertices", 3, k, None)?.ok_or("points need vertices")?;
    let n = positions.len() / 3;
    let values = values(data, k, n)?;
    let (stops, range) = (data.stops(style), data.range());
    let size = data.number("size", 6.0) as f32;
    let lift = data.number("lift", if view.space == Space::D3 { 0.02 } else { 0.0 }) as f32;
    let mut dots = Vec::new();
    for i in 0..n {
        let eye = view.model_view.transform_point3(Vec3::from_slice(&positions[3 * i..3 * i + 3]));
        let lifted = eye + (-eye).normalize_or_zero() * lift;
        let Some((center, z)) = view.project_view(lifted) else { continue };
        if !depth.shows(center, z) {
            continue;
        }
        let base = colormap(&stops, values.map_or(0.0, |v| v[i]), range);
        let rgb = view.shade(data, base, Vec3::Z, Vec3::new(0.0, 0.0, -1.0)); // the front of the little sphere
        dots.push(Dot { center, radius: size / 2.0, rgb });
    }
    Ok(dots)
}
