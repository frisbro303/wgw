//! The camera of a pane, in one of two spaces: orbiting a 3D scene fitted (centered and scaled) into the unit
//! sphere, or looking straight down at the xy plane, which it fits by its bounding box and pans.

use glam::{Mat4, Vec2, Vec3};

use crate::layer::LayerData;

pub const FOV: f32 = 30.0 * std::f32::consts::PI / 180.0;
const PITCH_LIMIT: f32 = 89.0 * std::f32::consts::PI / 180.0;
const TURN_SPEED: f32 = 0.008;
const GLIDE: f32 = 280.0;
const PAN_LIMIT: f32 = 4.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Space {
    #[default]
    D3,
    D2,
}

/// The axis that points up. The camera orbits a z-up world; other up axes are a cyclic relabeling of x, y, z,
/// which is a rotation, so handedness is kept.
#[derive(Clone, Copy)]
pub enum Up {
    X,
    Y,
    Z,
}

impl Up {
    pub fn parse(s: &str) -> Up {
        match s {
            "x" => Up::X,
            "y" => Up::Y,
            _ => Up::Z,
        }
    }

    pub fn map(self, v: Vec3) -> Vec3 {
        match self {
            Up::Z => v,
            Up::Y => Vec3::new(v.y, v.z, v.x),
            Up::X => Vec3::new(v.z, v.x, v.y),
        }
    }
}

/// Where the scene sits: its bounding sphere, which the model matrix maps onto the unit sphere, and half its
/// bounding box, which a 2D pane fits.
#[derive(Clone, Copy)]
pub struct Fit {
    pub center: Vec3,
    pub radius: f32,
    pub half: Vec3,
}

impl Fit {
    pub fn model(&self) -> Mat4 {
        Mat4::from_scale(Vec3::splat(1.0 / self.radius)) * Mat4::from_translation(-self.center)
    }
}

#[derive(Clone)]
pub struct Camera {
    pub space: Space,
    pub yaw: f32,
    pub pitch: f32,
    pub pan: Vec2,
    pub zoom: f32,
    pub home: (f32, f32),
    /// The starting zoom: the camera's distance, as a multiple of the fitted one.
    pub home_zoom: f32,
    pub up: Up,
    /// The drag still to come after letting go, in CSS pixels per millisecond.
    pub velocity: Vec2,
}

impl Camera {
    pub fn new() -> Self {
        let home = ((-60f32).to_radians(), 20f32.to_radians());
        Camera {
            space: Space::D3,
            yaw: home.0,
            pitch: home.1,
            pan: Vec2::ZERO,
            zoom: 1.0,
            home,
            home_zoom: 1.0,
            up: Up::Z,
            velocity: Vec2::ZERO,
        }
    }

    pub fn in_space(mut self, space: Space) -> Self {
        self.space = space;
        self.reset();
        self
    }

    pub fn reset(&mut self) {
        self.yaw = self.home.0;
        self.pitch = self.home.1;
        self.pan = Vec2::ZERO;
        self.zoom = self.home_zoom;
        self.velocity = Vec2::ZERO;
    }

    pub fn turn(&mut self, dyaw: f32, dpitch: f32) {
        if self.space == Space::D3 {
            self.yaw += dyaw;
            self.pitch = (self.pitch + dpitch).clamp(-PITCH_LIMIT, PITCH_LIMIT);
        }
    }

    pub fn drag(&mut self, d: Vec2, pane: Vec2, fit: &Fit) {
        match self.space {
            Space::D3 => self.turn(-d.x * TURN_SPEED, d.y * TURN_SPEED),
            Space::D2 => {
                let units = 2.0 * self.extent(pane.x / pane.y.max(1.0), fit).x / pane.x.max(1.0);
                self.pan_by(Vec2::new(-d.x, d.y) * units);
            }
        }
    }

    pub fn nudge(&mut self, dyaw: f32, dpitch: f32, aspect: f32, fit: &Fit) {
        self.velocity = Vec2::ZERO;
        match self.space {
            Space::D3 => self.turn(dyaw, dpitch),
            Space::D2 => {
                let e = self.extent(aspect, fit);
                self.pan_by(Vec2::new(-dyaw * e.x, -dpitch * e.y) * 0.5);
            }
        }
    }

    pub fn glide(&mut self, dt: f32, pane: Vec2, fit: &Fit) -> bool {
        if self.velocity.length() < 2.5e-3 {
            self.velocity = Vec2::ZERO;
            return false;
        }
        self.drag(self.velocity * dt, pane, fit);
        self.velocity *= (-dt / GLIDE).exp();
        true
    }

    pub fn zoom_by(&mut self, factor: f32) {
        self.zoom = (self.zoom * factor).clamp(0.2, 4.0);
    }

    fn pan_by(&mut self, d: Vec2) {
        self.pan = (self.pan + d).clamp(Vec2::splat(-PAN_LIMIT), Vec2::splat(PAN_LIMIT));
    }

    pub fn extent(&self, aspect: f32, fit: &Fit) -> Vec2 {
        let b = (fit.half.truncate() / fit.radius).max(Vec2::splat(1e-3));
        let e = if b.x / b.y > aspect { Vec2::new(b.x, b.x / aspect) } else { Vec2::new(b.y * aspect, b.y) };
        e * 1.06 * self.zoom
    }

    /// View and projection matrices. In 3D the unit sphere fits the narrower side of the viewport; in 2D the
    /// bounding box fills as much of it as it can, seen from above without perspective, x to the right and y up.
    pub fn matrices(&self, aspect: f32, fit: &Fit) -> (Mat4, Mat4) {
        match self.space {
            Space::D2 => {
                let e = self.extent(aspect, fit);
                let view = Mat4::look_at_rh(self.pan.extend(2.0), self.pan.extend(0.0), Vec3::Y);
                (view, Mat4::orthographic_rh_gl(-e.x, e.x, -e.y, e.y, 0.5, 3.5))
            }
            Space::D3 => {
                let half = (FOV / 2.0).min(((FOV / 2.0).tan() * aspect).atan());
                let distance = 1.04 / half.sin() * self.zoom;
                let cp = self.pitch.cos();
                let eye = self.up.map(Vec3::new(cp * self.yaw.cos(), cp * self.yaw.sin(), self.pitch.sin()) * distance);
                let view = Mat4::look_at_rh(eye, Vec3::ZERO, self.up.map(Vec3::Z));
                let proj = Mat4::perspective_rh_gl(FOV, aspect, (distance - 1.5).max(distance * 0.02), distance + 1.5);
                (view, proj)
            }
        }
    }
}

impl Default for Camera {
    fn default() -> Self {
        Camera::new()
    }
}

/// Fit layers into view: their bounding sphere over every frame, centered on their bounding box. Given the fit
/// they had, it's kept unless they've grown out of it; a fit never shrinks, so a shape that changes size reads as
/// changing size. None while they have nothing in them.
pub fn fit<'a>(layers: impl Iterator<Item = &'a LayerData> + Clone, previous: Option<Fit>) -> Option<Fit> {
    let each = |f: &mut dyn FnMut(Vec3)| {
        for l in layers.clone() {
            for k in 0..l.frames() {
                l.for_each_point(k, |p| if p.is_finite() { f(p) });
            }
        }
    };
    let (mut lo, mut hi, mut any) = (Vec3::INFINITY, Vec3::NEG_INFINITY, false);
    each(&mut |p| {
        lo = lo.min(p);
        hi = hi.max(p);
        any = true;
    });
    if !any {
        return previous;
    }
    if let Some(fit) = previous {
        let mut outside = false;
        each(&mut |p| outside |= p.distance(fit.center) > fit.radius * 1.0001);
        if !outside {
            return previous;
        }
    }
    let center = (lo + hi) / 2.0;
    let mut radius = 0f32;
    each(&mut |p| radius = radius.max(p.distance(center)));
    let radius = if radius > 0.0 { radius } else { 1.0 };
    Some(Fit { center, radius, half: (hi - lo) / 2.0 })
}
