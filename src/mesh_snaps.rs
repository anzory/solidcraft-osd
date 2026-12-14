use crate::{
    osd::crease,
    snap::{Snap, cross, dot, norm, sub},
};
use std::mem::{size_of, size_of_val};

type Face = ([u32; 3], [f64; 3]);
type Edge = (u32, u32, usize);

const MEMORY_LIMIT: usize = 128 * 1024 * 1024;
const MEMORY_ERROR: &str = "Недостаточно памяти для привязок OSD";

struct Region {
    parent: usize,
    count: usize,
    largest: usize,
    has_boundary: bool,
}

pub fn from_mesh(
    positions: &[[f32; 3]],
    faces: &[Face],
    edges: &[Edge],
    angle: f64,
) -> Result<Vec<Snap>, String> {
    let mesh_bytes = size_of_val(positions)
        .saturating_add(size_of_val(faces))
        .saturating_add(size_of_val(edges));
    let working_bytes = mesh_bytes.saturating_add(faces.len().saturating_mul(size_of::<Region>()));
    check_memory(working_bytes)?;

    let mut regions = Vec::new();
    reserve(&mut regions, faces.len())?;
    for i in 0..faces.len() {
        regions.push(Region {
            parent: i,
            count: 1,
            largest: i,
            has_boundary: false,
        });
    }

    let mut line_count = 0usize;
    for edge in edge_groups(edges) {
        if is_feature(edge, faces, angle) {
            line_count += edge.len();
            for &(_, _, face) in edge {
                regions[face].has_boundary = true;
            }
        } else if let [(_, _, first), (_, _, second)] = *edge
            && coplanar(faces[first].1, faces[second].1)
        {
            join(&mut regions, first, second);
        }
    }

    for (i, face) in faces.iter().enumerate() {
        let root = find(&mut regions, i);
        let largest = regions[root].largest;
        if i != largest
            && area_squared(positions, face.0) > area_squared(positions, faces[largest].0)
        {
            regions[root].largest = i;
        }
        regions[root].has_boundary |= regions[i].has_boundary;
    }

    let point_count = regions
        .iter()
        .enumerate()
        .filter(|&(i, region)| region.parent == i && supports_point(region))
        .count();
    let snap_count = line_count.checked_add(point_count).ok_or(MEMORY_ERROR)?;
    check_memory(working_bytes.saturating_add(snap_count.saturating_mul(size_of::<Snap>())))?;
    let mut snaps = Vec::new();
    reserve(&mut snaps, snap_count)?;

    for (i, &(triangle, normal)) in faces.iter().enumerate() {
        let root = regions[i].parent;
        if regions[root].largest == i && supports_point(&regions[root]) {
            let [a, b, c] = triangle.map(|index| vertex(positions, index));
            let center = std::array::from_fn(|axis| (a[axis] + b[axis] + c[axis]) / 3.0);
            snaps.push(Snap::Point(center, normal));
        }
    }
    drop(regions);

    for edge in edge_groups(edges).filter(|edge| is_feature(edge, faces, angle)) {
        for &(u, v, face) in edge {
            let (triangle, normal) = faces[face];
            let (u, v) = if (0..3).any(|i| triangle[i] == u && triangle[(i + 1) % 3] == v) {
                (u, v)
            } else {
                (v, u)
            };
            let a = vertex(positions, u);
            let b = vertex(positions, v);
            let inward = cross(normal, sub(b, a));
            let length = norm(inward);
            snaps.push(Snap::Line(a, b, inward.map(|value| value / length)));
        }
    }
    Ok(snaps)
}

fn edge_groups(edges: &[Edge]) -> impl Iterator<Item = &[Edge]> {
    edges.chunk_by(|a, b| a.0 == b.0 && a.1 == b.1)
}

fn is_feature(edge: &[Edge], faces: &[Face], angle: f64) -> bool {
    // At a nonmanifold junction there is no unique neighboring face.
    edge.len() != 2 || crease(edge, faces, angle)
}

fn supports_point(region: &Region) -> bool {
    region.count > 1 || region.has_boundary
}

fn find(regions: &mut [Region], mut i: usize) -> usize {
    let start = i;
    while regions[i].parent != i {
        i = regions[i].parent;
    }
    let root = i;
    i = start;
    while regions[i].parent != root {
        let next = regions[i].parent;
        regions[i].parent = root;
        i = next;
    }
    root
}

fn join(regions: &mut [Region], first: usize, second: usize) {
    let mut first = find(regions, first);
    let mut second = find(regions, second);
    if first == second {
        return;
    }
    if regions[first].count < regions[second].count {
        std::mem::swap(&mut first, &mut second);
    }
    regions[second].parent = first;
    regions[first].count += regions[second].count;
    regions[first].largest = regions[first].largest.min(regions[second].largest);
}

fn vertex(positions: &[[f32; 3]], index: u32) -> [f64; 3] {
    positions[index as usize].map(f64::from)
}

fn coplanar(a: [f64; 3], b: [f64; 3]) -> bool {
    // Adjacent faces already share two vertices, so only their normals need comparing.
    const ANGLE_EPSILON: f64 = 1e-12;
    let perpendicular = cross(a, b);
    dot(a, b) > 0.0 && dot(perpendicular, perpendicular) <= ANGLE_EPSILON * ANGLE_EPSILON
}

fn area_squared(positions: &[[f32; 3]], triangle: [u32; 3]) -> f64 {
    let [a, b, c] = triangle.map(|index| vertex(positions, index));
    let area = cross(sub(b, a), sub(c, a));
    dot(area, area)
}

fn check_memory(bytes: usize) -> Result<(), String> {
    if bytes > MEMORY_LIMIT {
        return Err(MEMORY_ERROR.into());
    }
    Ok(())
}

fn reserve<T>(output: &mut Vec<T>, count: usize) -> Result<(), String> {
    output
        .try_reserve_exact(count)
        .map_err(|_| MEMORY_ERROR.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snaps(positions: &[[f32; 3]], triangles: &[[u32; 3]], angle: f64) -> Vec<Snap> {
        let mut edges = Vec::new();
        let mut faces = Vec::new();
        for (face, &[i, j, k]) in triangles.iter().enumerate() {
            let [a, b, c] = [i, j, k].map(|index| vertex(positions, index));
            let normal = cross(sub(b, a), sub(c, a));
            faces.push(([i, j, k], normal.map(|v| v / norm(normal))));
            for (u, v) in [(i, j), (j, k), (k, i)] {
                edges.push((u.min(v), u.max(v), face));
            }
        }
        edges.sort_unstable();
        from_mesh(positions, &faces, &edges, angle.to_radians()).unwrap()
    }

    #[test]
    fn plane_uses_largest_face_and_sorted_directed_boundary() {
        let positions = [[0., 0., 0.], [1., 0., 0.], [2., 2., 0.], [0., 2., 0.]];
        let result = snaps(&positions, &[[0, 1, 2], [0, 2, 3]], 30.);
        assert_eq!(result.len(), 5);
        let Snap::Point(center, normal) = result[0] else {
            panic!("expected planar point first");
        };
        assert_eq!(center, [2. / 3., 4. / 3., 0.]);
        assert_eq!(normal, [0., 0., 1.]);

        for (snap, (u, v)) in result[1..].iter().zip([(0, 1), (3, 0), (1, 2), (2, 3)]) {
            let Snap::Line(a, b, inward) = *snap else {
                panic!("expected a line for each free edge");
            };
            assert_eq!(a, vertex(&positions, u));
            assert_eq!(b, vertex(&positions, v));
            let tangent = sub(b, a);
            assert!((dot(inward, inward) - 1.).abs() < 1e-12);
            assert!(dot(inward, tangent).abs() < 1e-12);
            assert!(dot(cross(tangent, inward), normal) > 0.);
        }
    }

    #[test]
    fn cube_has_six_face_points_and_twenty_four_sides_without_diagonals() {
        let positions = [
            [0., 0., 0.],
            [1., 0., 0.],
            [1., 1., 0.],
            [0., 1., 0.],
            [0., 0., 1.],
            [1., 0., 1.],
            [1., 1., 1.],
            [0., 1., 1.],
        ];
        let result = snaps(
            &positions,
            &[
                [0, 2, 1],
                [0, 3, 2],
                [4, 5, 6],
                [4, 6, 7],
                [0, 1, 5],
                [0, 5, 4],
                [3, 7, 6],
                [3, 6, 2],
                [0, 4, 7],
                [0, 7, 3],
                [1, 2, 6],
                [1, 6, 5],
            ],
            30.,
        );
        assert_eq!(result.len(), 30);
        let outward = [
            [0., 0., -1.],
            [0., 0., 1.],
            [0., -1., 0.],
            [0., 1., 0.],
            [-1., 0., 0.],
            [1., 0., 0.],
        ];
        for (snap, expected) in result[..6].iter().zip(outward) {
            let Snap::Point(center, normal) = *snap else {
                panic!("expected a point for each cube face");
            };
            assert_eq!(normal, expected);
            assert_eq!(dot(sub(center, [0.5; 3]), normal), 0.5);
        }
        for snap in &result[6..] {
            let Snap::Line(a, b, inward) = *snap else {
                panic!("expected an oriented line for each side of a crease");
            };
            let tangent = sub(b, a);
            assert_eq!(dot(tangent, tangent), 1.);
            assert_eq!(dot(inward, inward), 1.);
            assert_eq!(dot(inward, tangent), 0.);
        }
    }

    #[test]
    fn mesh_without_flat_regions_or_feature_boundaries_has_no_snaps() {
        let positions = [[0., 0., 0.], [1., 0., 0.], [0., 1., 0.], [0., 0., 1.]];
        let triangles = [[0, 2, 1], [0, 1, 3], [0, 3, 2], [1, 2, 3]];
        assert!(snaps(&positions, &triangles, 180.).is_empty());
    }
}
