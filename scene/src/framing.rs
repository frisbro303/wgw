use serde_json::Value;

use crate::camera::Space;

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Planes {
    #[default]
    None,
    All,
    Panes(Vec<usize>),
}

impl Planes {
    pub fn parse(v: &Value) -> Planes {
        match v {
            Value::Bool(true) => Planes::All,
            Value::Array(a) => Planes::Panes(a.iter().filter_map(Value::as_u64).map(|p| p as usize).collect()),
            Value::Number(n) => n.as_u64().map_or(Planes::None, |p| Planes::Panes(vec![p as usize])),
            _ => Planes::None,
        }
    }

    pub fn space(&self, pane: usize) -> Space {
        match self {
            Planes::All => Space::D2,
            Planes::Panes(p) if p.contains(&pane) => Space::D2,
            _ => Space::D3,
        }
    }

    pub fn union(self, other: Planes) -> Planes {
        match (self, other) {
            (Planes::All, _) | (_, Planes::All) => Planes::All,
            (Planes::None, p) | (p, Planes::None) => p,
            (Planes::Panes(mut a), Planes::Panes(b)) => {
                a.extend(b.into_iter().filter(|p| !a.contains(p)).collect::<Vec<_>>());
                Planes::Panes(a)
            }
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Framing {
    pub widths: Vec<f32>,
    pub rects: Vec<[f32; 4]>,
    pub links: Vec<Vec<usize>>,
    pub planes: Planes,
    pub locked: Option<bool>,
    pub grid: bool,
}

impl Framing {
    pub fn from_setup(setup: &Value) -> Framing {
        let numbers = |v: &Value| -> Vec<f32> {
            v.as_array().map(|a| a.iter().filter_map(|x| x.as_f64().map(|x| x as f32)).collect()).unwrap_or_default()
        };
        let list = |v: &Value| -> Vec<Value> { v.as_array().cloned().unwrap_or_default() };
        Framing {
            widths: numbers(&setup["panes"]),
            rects: list(&setup["layout"]).iter().map(numbers).filter(|r| r.len() == 4).map(|r| [r[0], r[1], r[2], r[3]]).collect(),
            links: list(&setup["links"])
                .iter()
                .map(|g| numbers(g).into_iter().map(|p| p as usize).collect::<Vec<_>>())
                .filter(|g| g.len() > 1)
                .collect(),
            planes: Planes::parse(&setup["plane"]),
            locked: setup["locked"].as_bool(),
            grid: match &setup["grid"] {
                Value::Bool(b) => *b,
                Value::Object(o) => o.get("toggle").and_then(Value::as_bool).unwrap_or(false),
                _ => false,
            },
        }
    }

    pub fn space(&self, pane: usize) -> Space {
        self.planes.space(pane)
    }

    pub fn locked(&self, pane: usize) -> bool {
        self.locked.unwrap_or(self.space(pane) == Space::D2)
    }

    pub fn linked(&self, a: usize) -> impl Iterator<Item = usize> + '_ {
        self.links.iter().filter(move |g| g.contains(&a)).flatten().copied().filter(move |&j| j != a)
    }

    /// Pane i of n's rect in device pixels on a canvas `size` large, GL's way: (left, bottom, width, height). The
    /// layout's, or else the panes split the canvas side by side, by their widths.
    pub fn rect(&self, i: usize, n: usize, size: (u32, u32)) -> (i32, i32, i32, i32) {
        let (w, h) = (size.0 as f32, size.1 as f32);
        if !self.rects.is_empty() {
            let Some(&[x, y, pw, ph]) = self.rects.get(i) else { return (0, 0, 0, 0) };
            let (x0, x1) = ((x * w).round() as i32, ((x + pw) * w).round() as i32);
            let (top, bottom) = ((y * h).round() as i32, ((y + ph) * h).round() as i32);
            return (x0, size.1 as i32 - bottom, x1 - x0, bottom - top);
        }
        let n = n.max(1);
        let weight = |k: usize| self.widths.get(k).copied().filter(|w| *w > 0.0).unwrap_or(1.0);
        let total: f32 = (0..n).map(weight).sum();
        let edge = |k: usize| ((0..k).map(weight).sum::<f32>() / total * w).round() as i32;
        (edge(i), 0, edge(i + 1) - edge(i), size.1 as i32)
    }
}
