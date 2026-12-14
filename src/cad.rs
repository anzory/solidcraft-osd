//! Selection geometry from the current CAD model, independent of tessellation.
use crate::{
    scene::{Matrix, place},
    snap::{Snap, V, cross, dot, norm, sub, unit},
};
use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Deserialize)]
pub struct Faces {
    pub faces: Vec<Face>,
}

#[derive(Deserialize)]
pub struct Face {
    name: Option<String>,
    exact: bool,
    point: Option<V>,
    plane_normal: Option<V>,
    cylinder: Option<Cylinder>,
}

#[derive(Deserialize)]
struct Cylinder {
    origin: V,
    axis: V,
    radius: f64,
}

#[derive(Deserialize)]
pub struct Edges {
    pub edges: Vec<Edge>,
}

#[derive(Deserialize)]
pub struct Edge {
    name: Option<String>,
    start: Option<V>,
    mid: V,
    end: Option<V>,
    length: f64,
}

fn translate(a: V, b: V, scale: f64) -> V {
    std::array::from_fn(|i| a[i] + scale * b[i])
}

fn rotate(m: &Matrix, v: V) -> V {
    std::array::from_fn(|r| (0..3).map(|k| m[k][r] * v[k]).sum())
}

pub fn placed(s: Snap, m: &Matrix) -> Snap {
    s.map(|p| place(m, p), |v| rotate(m, v))
}

fn local(s: Snap, world: &Matrix) -> Snap {
    let origin = place(world, [0.; 3]);
    // Occurrence transforms are rigid, so R^-1 = R^T.
    let inverse = |v: V| {
        std::array::from_fn(|i| world[i][0] * v[0] + world[i][1] * v[1] + world[i][2] * v[2])
    };
    s.map(|p| inverse(sub(p, origin)), inverse)
}

impl Faces {
    pub fn has_topology(&self) -> bool {
        self.faces.iter().any(|f| f.exact)
    }
}

// A plane normal alone cannot distinguish a convex from a concave edge.
// Use the winding of the incident triangle to orient the exact CAD segment.
struct Boundary {
    points: Vec<V>,
    outgoing: Vec<([i64; 3], u32, u32)>,
}

fn key(p: V) -> [i64; 3] {
    p.map(|x| (x * 1e6).round() as i64)
}

impl Boundary {
    fn new(world: &Matrix, positions: &[V], triangles: &[[u32; 3]]) -> Result<Self, String> {
        let points: Vec<_> = positions.iter().map(|&p| place(world, p)).collect();
        let mut outgoing = Vec::new();
        outgoing
            .try_reserve_exact(triangles.len() * 3)
            .map_err(|_| "Недостаточно памяти для привязок CAD")?;
        for &[a, b, c] in triangles {
            for (i, j, k) in [(a, b, c), (b, c, a), (c, a, b)] {
                let p = *points
                    .get(i as usize)
                    .ok_or("Некорректный индекс вершины CAD")?;
                outgoing.push((key(p), j, k));
            }
        }
        outgoing.sort_unstable();
        Ok(Self { points, outgoing })
    }

    fn follows(&self, a: V, tangent: V, normal: V) -> bool {
        let start = key(a);
        let first = self.outgoing.partition_point(|e| e.0 < start);
        self.outgoing[first..]
            .iter()
            .take_while(|e| e.0 == start)
            .any(|&(_, j, k)| {
                let e = sub(self.points[j as usize], a);
                unit(e).is_some_and(|t| dot(t, tangent) > 1. - 1e-10)
                    && unit(cross(e, sub(self.points[k as usize], a)))
                        .is_some_and(|n| dot(n, normal) > 1. - 1e-8)
            })
    }
}

// Use CAD endpoints, never the chords of a tessellated circular edge.
pub fn from_cad(
    faces: &Faces,
    edges: &Edges,
    world: &Matrix,
    positions: &[V],
    triangles: &[[u32; 3]],
) -> Result<Vec<Snap>, String> {
    let boundary = Boundary::new(world, positions, triangles)?;
    let mut result = Vec::new();
    result
        .try_reserve(faces.faces.len() + 2 * edges.edges.len())
        .map_err(|_| "Недостаточно памяти для привязок CAD")?;
    let mut names = BTreeMap::new();
    for face in faces.faces.iter().filter(|f| f.exact) {
        if let Some(name) = face.name.as_deref() {
            names.insert(name, face);
        }
        if let (Some(p), Some(n)) = (face.point, face.plane_normal.and_then(unit)) {
            result.push(local(Snap::Point(p, n), world));
        }
    }
    for edge in &edges.edges {
        let (Some(a), Some(b)) = (edge.start, edge.end) else {
            continue;
        };
        let name = edge.name.as_deref().unwrap_or_default();
        let adjacent = name
            .split('|')
            .filter_map(|s| names.get(s).copied())
            .collect::<Vec<_>>();
        let chord = sub(b, a);
        let length = norm(chord);
        if length > 0.
            && (length - edge.length).abs() <= length * 1e-8
            && norm(sub(edge.mid, translate(a, chord, 0.5))) <= length * 1e-7
        {
            let Some(tangent) = unit(chord) else { continue };
            for face in adjacent {
                let Some(n) = face.plane_normal.and_then(unit) else {
                    continue;
                };
                let Some(dir) = unit(cross(n, tangent)) else {
                    continue;
                };
                let forward = boundary.follows(a, tangent, n)
                    || (!boundary.follows(b, tangent.map(|x| -x), n)
                        && face.point.is_some_and(|p| dot(dir, sub(p, a)) >= 0.));
                let line = if forward {
                    Snap::Line(a, b, dir)
                } else {
                    Snap::Line(b, a, dir.map(|x| -x))
                };
                result.push(local(line, world));
            }
        } else if let Some(s) = circular_edge(edge, a, b, &adjacent) {
            result.push(local(s, world));
        }
    }
    Ok(result)
}

fn circular_edge(edge: &Edge, a: V, b: V, adjacent: &[&Face]) -> Option<Snap> {
    let plane = adjacent.iter().find_map(|f| f.plane_normal.and_then(unit));
    let cylinder = adjacent.iter().find_map(|f| f.cylinder.as_ref());
    let closed = norm(sub(b, a)) <= edge.length * 1e-7;
    let u = sub(edge.mid, a);
    let v = sub(b, a);
    let (center, axis, sweep) = if closed {
        // A coincident start and end gives no plane. Require an actual
        // neighbouring plane or cylindrical wall and a matching circumference.
        let axis = plane.or_else(|| cylinder.and_then(|c| unit(c.axis)))?;
        (translate(a, u, 0.5), axis, std::f64::consts::TAU)
    } else {
        // The middle pick selects the intended arc, including sweeps > 180°.
        let w = cross(u, v);
        let axis = unit(w)?;
        let d = 2. * dot(w, w);
        let center = translate(
            translate(a, cross(v, w), dot(u, u) / d),
            cross(w, u),
            dot(v, v) / d,
        );
        let radial = unit(sub(a, center))?;
        let half = unit(sub(edge.mid, center))?;
        let sweep = 2. * norm(cross(radial, half)).atan2(dot(radial, half));
        (center, axis, sweep)
    };
    let radius = norm(sub(a, center));
    if radius <= 0. || (radius * sweep - edge.length).abs() > edge.length * 1e-6 {
        return None;
    }
    // A circular match to three samples alone would also fit many splines.
    let on_cylinder = cylinder.is_some_and(|c| {
        (radius - c.radius).abs() <= radius * 1e-6
            && norm(cross(axis, c.axis)) <= 1e-6
            && norm(cross(sub(center, c.origin), axis)) <= radius * 1e-6
    });
    let on_plane = plane.is_some_and(|n| norm(cross(n, axis)) <= 1e-6);
    let snap = Snap::Arc(center, axis, radius, a, if closed { a } else { b });
    (snap.valid() && (on_cylinder || on_plane)).then_some(snap)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn plane() -> Face {
        Face {
            name: Some("top".into()),
            exact: true,
            point: Some([0., 0., 0.]),
            plane_normal: Some([0., 0., 1.]),
            cylinder: None,
        }
    }

    #[test]
    fn major_arc_and_circle_require_matching_geometry() {
        let face = plane();
        let adj = [&face];
        let a = [2., 0., 0.];
        let b = [0., -2., 0.];
        let h = std::f64::consts::SQRT_2;
        let mut edge = Edge {
            name: None,
            start: Some(a),
            end: Some(b),
            mid: [-h, h, 0.],
            length: 3. * std::f64::consts::PI,
        };
        let Snap::Arc(center, axis, r, _, _) = circular_edge(&edge, a, b, &adj).unwrap() else {
            panic!()
        };
        assert!(norm(center) < 1e-12 && (r - 2.).abs() < 1e-12 && axis[2] > 0.);
        edge.length *= 1.01;
        assert!(circular_edge(&edge, a, b, &adj).is_none());
        edge.mid = [-2., 0., 0.];
        edge.length = 4. * std::f64::consts::PI;
        assert!(circular_edge(&edge, a, a, &adj).is_some());
        assert!(circular_edge(&edge, a, a, &[]).is_none());
    }

    #[test]
    fn placement_rotates_directions_without_translating_them() {
        let world = [
            [0., 1., 0., 0.],
            [-1., 0., 0., 0.],
            [0., 0., 1., 0.],
            [9., 4., 0., 1.],
        ];
        let faces = Faces {
            faces: vec![plane()],
        };
        assert!(faces.has_topology());
        let points = from_cad(&faces, &Edges { edges: vec![] }, &world, &[], &[]).unwrap();
        assert_eq!(
            placed(points[0], &world),
            Snap::Point([0.; 3], [0., 0., 1.])
        );
        let line = Snap::Line([0.; 3], [0., 0., 1.], [1., 0., 0.]);
        assert_eq!(
            placed(line, &world),
            Snap::Line([9., 4., 0.], [9., 4., 1.], [0., 1., 0.])
        );
    }
}
