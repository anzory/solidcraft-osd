//! MachineMaker selection geometry. Record vectors are in OSD coordinates.
//! The MachineMaker reader changes their sign when constructing Snap*.Normal.
use serde::{Deserialize, Serialize};

pub type V = [f64; 3];
pub const SNAP_LIMIT: usize = 4096;

#[derive(Serialize, Deserialize)]
pub struct SavedSnaps {
    pub fingerprint: String,
    pub records: Vec<Snap>,
    #[serde(default)]
    pub chunk: bool,
}

impl SavedSnaps {
    pub fn matches(&self, positions: &[V], triangles: &[[u32; 3]]) -> bool {
        (self.chunk || !self.records.is_empty())
            && self.records.len() <= SNAP_LIMIT
            && self.records.iter().all(|s| s.valid())
            && triangles
                .iter()
                .flatten()
                .all(|&i| (i as usize) < positions.len())
            && self.fingerprint
                == fingerprint(triangles.iter().map(|t| t.map(|i| positions[i as usize])))
    }
}

// SolidCraft can renumber vertices and fix the winding of individual faces.
// Keep triangle order and connectivity, ignoring corner permutations.
pub fn fingerprint(triangles: impl Iterator<Item = [V; 3]>) -> String {
    let mut hash = 0xcbf29ce484222325u64;
    for triangle in triangles {
        let mut keys = triangle.map(|p| p.map(|x| if x == 0. { 0 } else { (x as f32).to_bits() }));
        keys.sort_unstable();
        for value in keys.into_iter().flatten() {
            hash ^= u64::from(value);
            hash = hash.wrapping_mul(0x100000001b3);
        }
    }
    format!("{hash:016x}")
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Snap {
    Point(V, V),
    Line(V, V, V),
    Arc(V, V, f64, V, V),
}

pub fn sub(a: V, b: V) -> V {
    std::array::from_fn(|i| a[i] - b[i])
}

pub fn dot(a: V, b: V) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

pub fn cross(a: V, b: V) -> V {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

pub fn norm(v: V) -> f64 {
    dot(v, v).sqrt()
}

pub fn unit(v: V) -> Option<V> {
    let n = norm(v);
    (n.is_finite() && n > 0.).then(|| v.map(|x| x / n))
}

impl Snap {
    pub fn valid(self) -> bool {
        let finite = |v: V| v.into_iter().all(f64::is_finite);
        let direction = |v: V| (norm(v) - 1.).abs() <= 1e-6;
        match self {
            Self::Point(p, n) => finite(p) && direction(n),
            Self::Line(a, b, n) => finite(a) && finite(b) && a != b && direction(n),
            Self::Arc(c, n, r, a, b) => {
                finite(c)
                    && direction(n)
                    && r.is_finite()
                    && r > 0.
                    && [a, b].into_iter().all(|p| {
                        let v = sub(p, c);
                        (norm(v) - r).abs() <= 1e-6 * r && dot(n, v).abs() <= 1e-6 * r
                    })
            }
        }
    }

    pub fn map(self, point: impl Fn(V) -> V, vector: impl Fn(V) -> V) -> Self {
        match self {
            Self::Point(p, n) => Self::Point(point(p), vector(n)),
            Self::Line(a, b, n) => Self::Line(point(a), point(b), vector(n)),
            Self::Arc(c, n, r, a, b) => Self::Arc(point(c), vector(n), r, point(a), point(b)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_records_only_match_unchanged_triangles() {
        let mut p = [[0.; 3], [1., 0., 0.], [0., 1., 0.]];
        let mut saved = SavedSnaps {
            chunk: false,
            fingerprint: fingerprint([p].into_iter()),
            records: vec![Snap::Point(p[0], [0., 0., 1.])],
        };
        assert!(saved.matches(&p, &[[0, 1, 2]]));
        assert!(!saved.matches(&p, &[[0, 1, 3]]));
        assert!(saved.matches(&p, &[[0, 2, 1]]));
        assert!(!saved.matches(&p, &[[0, 1, 1]]));
        assert!(!saved.matches(&p, &[[0, 1, 2], [0, 2, 1]]));
        p[0][1] = 0.125;
        assert!(!saved.matches(&p, &[[0, 1, 2]]));
        p[0][1] = 0.;
        saved.records[0] = Snap::Point(p[0], [0.; 3]);
        assert!(!saved.matches(&p, &[[0, 1, 2]]));
    }
}
