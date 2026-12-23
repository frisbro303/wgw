//! The surfaces' depth, rasterised on the CPU: what the GPU's depth test would compare curves and points against,
//! and which triangles show at all.

use glam::Vec2;

use super::Tri;

pub(crate) struct Depth {
    width: usize,
    height: usize,
    /// Buffer pixels per CSS pixel.
    scale: f32,
    depth: Vec<f32>,
    /// The nearest triangle at each pixel, by index; u32::MAX for none.
    ids: Vec<u32>,
    /// Each triangle's layer.
    layers: Vec<u32>,
}

impl Depth {
    /// The triangles' depth over a canvas of width by height CSS pixels, at `scale` buffer pixels to each.
    pub fn new(tris: &[Tri], width: f32, height: f32, scale: f32) -> Depth {
        let (w, h) = ((width * scale).ceil() as usize, (height * scale).ceil() as usize);
        let layers = tris.iter().map(|t| t.layer).collect();
        let mut d = Depth { width: w, height: h, scale, depth: vec![f32::INFINITY; w * h], ids: vec![u32::MAX; w * h], layers };
        for (i, t) in tris.iter().enumerate() {
            d.fill(t, i as u32);
        }
        d
    }

    fn fill(&mut self, t: &Tri, id: u32) {
        let p = t.p.map(|p| p * self.scale);
        let area = (p[1] - p[0]).perp_dot(p[2] - p[0]);
        if area.abs() < 1e-12 {
            return;
        }
        let lo = p[0].min(p[1]).min(p[2]);
        let hi = p[0].max(p[1]).max(p[2]);
        let (x0, x1) = ((lo.x.floor().max(0.0)) as usize, (hi.x.ceil().min(self.width as f32)) as usize);
        let (y0, y1) = ((lo.y.floor().max(0.0)) as usize, (hi.y.ceil().min(self.height as f32)) as usize);
        for y in y0..y1 {
            for x in x0..x1 {
                let c = Vec2::new(x as f32 + 0.5, y as f32 + 0.5);
                let w0 = (p[2] - p[1]).perp_dot(c - p[1]) / area;
                let w1 = (p[0] - p[2]).perp_dot(c - p[2]) / area;
                let w2 = 1.0 - w0 - w1;
                if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                    continue;
                }
                // Depth after the perspective divide is affine in screen space, so it interpolates linearly.
                let z = w0 * t.z[0] + w1 * t.z[1] + w2 * t.z[2];
                let k = y * self.width + x;
                if z < self.depth[k] {
                    self.depth[k] = z;
                    self.ids[k] = id;
                }
            }
        }
    }

    /// Whether something at `p` (CSS pixels) and depth z is in front of the surfaces there.
    pub fn shows(&self, p: Vec2, z: f32) -> bool {
        let q = p * self.scale;
        if q.x < 0.0 || q.y < 0.0 || q.x >= self.width as f32 || q.y >= self.height as f32 {
            return true;
        }
        z <= self.depth[q.y as usize * self.width + q.x as usize]
    }

    /// The parts of the segment from a to b (CSS pixels, and depth) that show, `offset` in front of the surfaces,
    /// as intervals of its parameter. It's sampled every half buffer pixel, along its middle and its two sides
    /// `half_width` out, and shows where any of them does, as the GPU draws a curve's ribbon wherever a pixel of it
    /// passes the depth test; a hidden gap of a single sample is bridged, as is a shown blip of one, so a curve
    /// lying on a surface doesn't flicker along it.
    pub fn visible(&self, a: (Vec2, f32), b: (Vec2, f32), offset: f32, half_width: f32) -> Vec<(f32, f32)> {
        let steps = ((a.0.distance(b.0) * self.scale * 2.0).ceil() as usize).max(1);
        let side = (b.0 - a.0).perp().normalize_or_zero() * half_width;
        let mut shown: Vec<bool> = (0..=steps)
            .map(|i| {
                let t = i as f32 / steps as f32;
                let (p, z) = (a.0.lerp(b.0, t), a.1 + (b.1 - a.1) * t - offset);
                self.shows(p, z) || self.shows(p + side, z) || self.shows(p - side, z)
            })
            .collect();
        for i in 1..steps {
            if shown[i - 1] && shown[i + 1] {
                shown[i] = true;
            }
        }
        for i in 1..steps {
            if !shown[i - 1] && !shown[i + 1] {
                shown[i] = false;
            }
        }
        let mut out = Vec::new();
        let mut start: Option<usize> = None;
        let at = |i: f32| (i / steps as f32).clamp(0.0, 1.0);
        for (i, &here) in shown.iter().enumerate() {
            match (here, start) {
                (true, None) => start = Some(i),
                (false, Some(s)) => {
                    out.push((if s == 0 { 0.0 } else { at(s as f32 - 0.5) }, at(i as f32 - 0.5)));
                    start = None;
                }
                _ => {}
            }
        }
        if let Some(s) = start {
            out.push((if s == 0 { 0.0 } else { at(s as f32 - 0.5) }, 1.0));
        }
        out
    }

    /// The boundary of where a layer shows, as closed polylines in CSS pixels (each ending where it starts),
    /// smoothed by a Gaussian `sigma` CSS pixels wide. Traced by marching squares between pixel centers: each
    /// crossing lies halfway between a pixel of the layer and one that isn't.
    pub fn outlines(&self, layer: u32, sigma: f32) -> Vec<Vec<Vec2>> {
        let (w, h) = (self.width as i64, self.height as i64);
        let inside = |x: i64, y: i64| {
            x >= 0 && y >= 0 && x < w && y < h && {
                let id = self.ids[(y * w + x) as usize];
                id != u32::MAX && self.layers[id as usize] == layer
            }
        };
        // Points are kept doubled, as integers: an edge's midpoint between pixel centers (x, y) and (x + 1, y)
        // is (2x + 1, 2y).
        let mut next: std::collections::HashMap<(i64, i64), Vec<(i64, i64)>> = std::collections::HashMap::new();
        let mut link = |a: (i64, i64), b: (i64, i64)| {
            next.entry(a).or_default().push(b);
            next.entry(b).or_default().push(a);
        };
        for y in -1..h {
            for x in -1..w {
                let (a, b, c, d) = (inside(x, y), inside(x + 1, y), inside(x + 1, y + 1), inside(x, y + 1));
                let top = (2 * x + 1, 2 * y);
                let right = (2 * x + 2, 2 * y + 1);
                let bottom = (2 * x + 1, 2 * y + 2);
                let left = (2 * x, 2 * y + 1);
                let crossed: Vec<(i64, i64)> =
                    [(a != b, top), (b != c, right), (c != d, bottom), (d != a, left)].iter().filter(|e| e.0).map(|e| e.1).collect();
                match crossed.len() {
                    2 => link(crossed[0], crossed[1]),
                    4 if a => {
                        link(top, left); // a and c inside, apart: cut off each corner
                        link(bottom, right);
                    }
                    4 => {
                        link(top, right);
                        link(bottom, left);
                    }
                    _ => {}
                }
            }
        }
        // Every point joins two segments, so the segments make closed loops.
        let mut used = std::collections::HashSet::new();
        let mut loops = Vec::new();
        let mut starts: Vec<(i64, i64)> = next.keys().copied().collect();
        starts.sort_unstable();
        for start in starts {
            if used.contains(&start) {
                continue;
            }
            let mut ring = vec![start];
            used.insert(start);
            let mut here = start;
            while let Some(&step) = next[&here].iter().find(|p| !used.contains(*p)) {
                used.insert(step);
                ring.push(step);
                here = step;
            }
            let mut points: Vec<Vec2> =
                ring.iter().map(|&(x, y)| Vec2::new(x as f32 / 2.0 + 0.5, y as f32 / 2.0 + 0.5) / self.scale).collect();
            smooth_ring(&mut points, sigma * self.scale);
            points.push(points[0]);
            loops.push(points);
        }
        loops
    }

    /// The triangles worth drawing, far to near: those that show somewhere, and those around them (sharing a
    /// corner), so a triangle too thin to cover a pixel center doesn't leave a crack.
    pub fn needed(&self, tris: Vec<Tri>) -> Vec<Tri> {
        let mut seen = vec![false; tris.len()];
        for &id in &self.ids {
            if id != u32::MAX {
                seen[id as usize] = true;
            }
        }
        let mut corners = std::collections::HashSet::new();
        for (t, &s) in tris.iter().zip(&seen) {
            if s {
                corners.extend(t.corners);
            }
        }
        let mut kept: Vec<Tri> = tris.into_iter().filter(|t| t.corners.iter().any(|c| corners.contains(c))).collect();
        kept.sort_by(|a, b| (b.z[0] + b.z[1] + b.z[2]).total_cmp(&(a.z[0] + a.z[1] + a.z[2])));
        kept
    }
}

/// Smooth a closed ring of points (about a buffer pixel apart) by a Gaussian `sigma` points wide, wrapping round.
fn smooth_ring(p: &mut [Vec2], sigma: f32) {
    let n = p.len();
    if sigma <= 0.0 || n < 3 {
        return;
    }
    let radius = ((3.0 * sigma).ceil() as usize).min(n / 2);
    let kernel: Vec<f32> = (0..=radius).map(|i| (-(i as f32).powi(2) / (2.0 * sigma * sigma)).exp()).collect();
    let total: f32 = kernel[0] + 2.0 * kernel[1..].iter().sum::<f32>();
    let old = p.to_vec();
    for (i, q) in p.iter_mut().enumerate() {
        let mut sum = old[i] * kernel[0];
        for (k, &weight) in kernel.iter().enumerate().skip(1) {
            sum += (old[(i + k) % n] + old[(i + n - k % n) % n]) * weight;
        }
        *q = sum / total;
    }
}
