use crate::{
    mesh_snaps,
    snap::{Snap, cross as cross_product, dot},
};

pub enum Selection {
    Derive,
    Ready(Vec<Snap>),
    // Only usable once a whole set of verified chunks is reassembled.
    Chunk(Vec<Snap>),
}

pub struct Mesh {
    pub positions: Vec<[f64; 3]>,
    pub triangles: Vec<[u32; 3]>,
    pub color: [f32; 3],
    pub snaps: Selection,
}

#[derive(Debug)]
pub struct Encoded {
    pub bytes: Vec<u8>,
    pub triangles: usize,
    pub edges: usize,
    pub skipped: usize,
    pub snaps: [usize; 3],
    pub min: [f64; 3],
    pub max: [f64; 3],
}

pub fn encode(
    meshes: &[Mesh],
    the_cam: bool,
    edge_angle_deg: f64,
    make_snaps: bool,
) -> Result<Encoded, String> {
    if !edge_angle_deg.is_finite() || !(0.0..=180.0).contains(&edge_angle_deg) {
        return Err("Угол выделения рёбер должен быть от 0 до 180°".into());
    }
    if meshes.is_empty() {
        return Err("Нет тел для экспорта".into());
    }

    let signature = if the_cam {
        b"+ The CAM: OpenGL stream file (version 2.00)"
    } else {
        b"+SprutCAM: OpenGL stream file (version 2.00)"
    };
    let mut bytes = signature.to_vec();
    bytes.resize(299, 0);
    bytes[101..105].copy_from_slice(&2_u32.to_le_bytes());
    bytes[105] = 6;
    bytes[170] = 7;
    for diagonal in [0, 5, 10, 15] {
        let start = 171 + diagonal * 8;
        bytes[start..start + 8].copy_from_slice(&1.0_f64.to_le_bytes());
    }

    let mut min = [f64::INFINITY; 3];
    let mut max = [f64::NEG_INFINITY; 3];
    let mut triangle_count = 0;
    let mut skipped = 0usize;
    let mut lines = Vec::new();
    let mut snap_ranges = Vec::new();
    let mut snaps = [0; 3];
    reserve(&mut snap_ranges, meshes.len())?;
    let angle = edge_angle_deg.to_radians();
    bytes.extend([5, 1]);

    for (body_index, mesh) in meshes.iter().enumerate() {
        let error = |message: &str| format!("Тело {}. {message}", body_index + 1);
        if mesh.color.iter().any(|v| !(0.0..=1.0).contains(v)) {
            return Err(error("Компоненты RGB должны быть от 0 до 1"));
        }

        let mut positions = Vec::new();
        reserve(&mut positions, mesh.positions.len())?;
        for vertex in &mesh.positions {
            let rounded = vertex.map(|v| v as f32);
            if rounded.iter().any(|v| !v.is_finite()) {
                return Err(error("Координата вершины выходит за диапазон f32"));
            }
            positions.push(rounded);
        }

        let index = |vertex: u32| vertex as usize;
        let mut faces = Vec::new();
        reserve(&mut faces, mesh.triangles.len())?;
        for &triangle in &mesh.triangles {
            if triangle.iter().any(|&v| index(v) >= positions.len()) {
                return Err(error("Индекс вершины выходит за границы сетки"));
            }

            let [a, b, c] = triangle.map(|v| positions[index(v)].map(f64::from));
            let ab = std::array::from_fn(|i| b[i] - a[i]);
            let ac = std::array::from_fn(|i| c[i] - a[i]);
            let cross = cross_product(ab, ac);
            let area = dot(cross, cross).sqrt();
            if area == 0.0 {
                skipped = skipped
                    .checked_add(1)
                    .ok_or("Слишком много треугольников")?;
                continue;
            }

            for v in [a, b, c] {
                for axis in 0..3 {
                    min[axis] = min[axis].min(v[axis]);
                    max[axis] = max[axis].max(v[axis]);
                }
            }

            faces.push((triangle, cross.map(|v| v / area)));
        }
        if faces.is_empty() {
            return Err(error("В сетке нет треугольников с ненулевой площадью"));
        }

        let mut edge_faces = Vec::new();
        let incidence_count = faces.len().checked_mul(3).ok_or("Слишком много рёбер")?;
        reserve(&mut edge_faces, incidence_count)?;
        for (face, &([a, b, c], _)) in faces.iter().enumerate() {
            for (u, v) in [(a, b), (b, c), (c, a)] {
                edge_faces.push((u.min(v), u.max(v), face));
            }
        }
        edge_faces.sort_unstable();
        for edge in edge_faces.chunk_by(|a, b| a.0 == b.0 && a.1 == b.1) {
            if edge.len() == 1 || crease(edge, &faces, angle) {
                let (u, v, _) = edge[0];
                reserve(&mut lines, 1)?;
                lines.push([positions[index(u)], positions[index(v)]]);
            }
        }
        let derived;
        let records = if !make_snaps {
            &[][..]
        } else if let Selection::Ready(records) = &mesh.snaps {
            records.as_slice()
        } else {
            derived = mesh_snaps::from_mesh(&positions, &faces, &edge_faces, angle)?;
            derived.as_slice()
        };
        // Release edge incidence before allocating the large output buffer.
        // Include pending line records to avoid doubling its capacity at the end.
        drop(edge_faces);
        let tail = lines
            .len()
            .checked_mul(32)
            .and_then(|n| n.checked_add(19 + 15))
            .ok_or("Файл OSD слишком велик")?;
        reserve_records(&mut bytes, tail, 78, faces.len())?;
        vector(&mut bytes, 4, mesh.color);
        begin(&mut bytes, 4);
        for &(triangle, normal) in &faces {
            for vertex in triangle {
                vector(&mut bytes, 2, normal.map(|v| v as f32));
                vector(&mut bytes, 3, positions[index(vertex)]);
            }
        }
        bytes.push(1);
        let start = bytes.len();
        for &record in records {
            if !record.valid() {
                return Err(error("Некорректная геометрия привязки MachineMaker"));
            }
            let code = write_snap(&mut bytes, record)?;
            snaps[usize::from(code - 8)] += 1;
        }
        snap_ranges.push(start..bytes.len());
        triangle_count += faces.len();
    }

    let edge_count = lines.len();
    reserve_records(&mut bytes, 15, 32, edge_count)?;
    bytes.extend([5, 0]);
    vector(&mut bytes, 4, [0.12, 0.12, 0.12]);
    for [a, b] in lines {
        begin(&mut bytes, 3);
        vector(&mut bytes, 3, a);
        vector(&mut bytes, 3, b);
        bytes.push(1);
    }
    // The two passes carry byte-identical picking data. Keep one triangle
    // primitive per body so importing a multi-body OSD preserves the split.
    reserve(&mut bytes, snap_ranges.iter().map(|r| r.len()).sum())?;
    for range in snap_ranges {
        bytes.extend_from_within(range);
    }
    for (i, v) in min.into_iter().chain(max).enumerate() {
        let start = 106 + i * 8;
        bytes[start..start + 8].copy_from_slice(&v.to_le_bytes());
    }

    Ok(Encoded {
        bytes,
        triangles: triangle_count,
        edges: edge_count,
        skipped,
        snaps,
        min,
        max,
    })
}

fn write_snap(bytes: &mut Vec<u8>, record: Snap) -> Result<u8, String> {
    let (tag, len) = match record {
        Snap::Point(..) => (8, 49),
        Snap::Line(..) => (9, 73),
        Snap::Arc(..) => (10, 105),
    };
    reserve(bytes, len)?;
    bytes.push(tag);
    let mut write = |v: &[f64]| {
        for x in v {
            bytes.extend(x.to_le_bytes());
        }
    };
    match record {
        Snap::Point(p, n) => {
            write(&p);
            write(&n);
        }
        Snap::Line(a, b, n) => {
            write(&a);
            write(&b);
            write(&n);
        }
        Snap::Arc(c, n, r, a, b) => {
            write(&c);
            write(&n);
            write(&[r]);
            write(&a);
            write(&b);
        }
    }
    Ok(tag)
}

fn reserve<T>(output: &mut Vec<T>, count: usize) -> Result<(), String> {
    output
        .try_reserve(count)
        .map_err(|_| "Недостаточно памяти для экспорта OSD".to_owned())
}

fn reserve_records(
    bytes: &mut Vec<u8>,
    fixed_bytes: usize,
    record_bytes: usize,
    count: usize,
) -> Result<(), String> {
    let extra = count
        .checked_mul(record_bytes)
        .and_then(|size| size.checked_add(fixed_bytes))
        .ok_or("Файл OSD слишком велик")?;
    reserve(bytes, extra)
}

fn begin(bytes: &mut Vec<u8>, mode: i32) {
    bytes.push(0);
    bytes.extend(mode.to_le_bytes());
}

fn vector(bytes: &mut Vec<u8>, opcode: u8, xyz: [f32; 3]) {
    bytes.push(opcode);
    for value in xyz {
        bytes.extend(value.to_le_bytes());
    }
}

pub(crate) fn crease(
    edge: &[(u32, u32, usize)],
    faces: &[([u32; 3], [f64; 3])],
    threshold: f64,
) -> bool {
    let normal = |i: usize| faces[edge[i].2].1;
    let first = normal(0);
    if edge.iter().all(|&(_, _, i)| faces[i].1 == first) {
        return false;
    }

    // Small tolerance keeps roundoff from classifying a planar seam as a crease.
    const ANGLE_EPSILON: f64 = 1e-12;
    for i in 0..edge.len() {
        let a = normal(i);
        for j in i + 1..edge.len() {
            let b = normal(j);
            let cross = cross_product(a, b);
            let angle = dot(cross, cross).sqrt().atan2(dot(a, b));
            if angle > ANGLE_EPSILON && angle + ANGLE_EPSILON >= threshold {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn triangle() -> Mesh {
        Mesh {
            snaps: Selection::Derive,
            positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            triangles: vec![[0, 1, 2]],
            color: [0.25, 0.5, 0.75],
        }
    }

    fn cube() -> Mesh {
        Mesh {
            snaps: Selection::Derive,
            positions: vec![
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [1.0, 1.0, 0.0],
                [0.0, 1.0, 0.0],
                [0.0, 0.0, 1.0],
                [1.0, 0.0, 1.0],
                [1.0, 1.0, 1.0],
                [0.0, 1.0, 1.0],
            ],
            triangles: vec![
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
            color: [0.25, 0.5, 0.75],
        }
    }

    #[test]
    fn cube_contains_only_feature_edges() {
        let body = cube();
        let osd = encode(std::slice::from_ref(&body), false, 90.0, true).unwrap();
        assert_eq!((osd.triangles, osd.edges, osd.skipped), (12, 12, 0));
        assert_eq!(osd.min, [0.0; 3]);
        assert_eq!(osd.max, [1.0; 3]);
        assert_eq!(
            osd.bytes,
            encode(&[cube()], false, 0.0, true).unwrap().bytes
        );
        assert_eq!(encode(&[cube()], false, 90.01, true).unwrap().edges, 0);
        assert_eq!(
            &osd.bytes[0..44],
            b"+SprutCAM: OpenGL stream file (version 2.00)"
        );
        assert_eq!(osd.snaps, [6, 24, 0]);
        assert_eq!(osd.bytes.len(), 1655 + 2 * (6 * 49 + 24 * 73));
    }

    #[test]
    fn stream_header_and_each_normal_match_the_format() {
        let osd = encode(&[triangle()], true, 30.0, false).unwrap();
        let bytes = &osd.bytes;
        assert_eq!(
            &bytes[..44],
            b"+ The CAM: OpenGL stream file (version 2.00)"
        );
        assert!(bytes[44..101].iter().all(|&v| v == 0));
        assert_eq!(&bytes[101..106], &[2, 0, 0, 0, 6]);
        for (index, expected) in [0.0, 0.0, 0.0, 1.0, 1.0, 0.0].into_iter().enumerate() {
            let start = 106 + index * 8;
            assert_eq!(
                f64::from_le_bytes(bytes[start..start + 8].try_into().unwrap()),
                expected
            );
        }
        assert!(bytes[154..170].iter().all(|&v| v == 0));
        assert_eq!(bytes[170], 7);
        for index in 0..16 {
            let start = 171 + index * 8;
            let expected = if index % 5 == 0 { 1.0 } else { 0.0 };
            assert_eq!(
                f64::from_le_bytes(bytes[start..start + 8].try_into().unwrap()),
                expected
            );
        }
        assert_eq!(&bytes[299..302], &[5, 1, 4]);
        assert_eq!(&bytes[314..319], &[0, 4, 0, 0, 0]);
        for index in 0..3 {
            let start = 319 + index * 26;
            assert_eq!(
                &bytes[start..start + 14],
                &[2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 128, 63, 3]
            );
        }
        assert_eq!(&bytes[397..401], &[1, 5, 0, 4]);
        assert_eq!(&bytes[413..419], &[0, 3, 0, 0, 0, 3]);
        assert_eq!(bytes.last(), Some(&1));
    }

    #[test]
    fn bounds_only_include_written_rounded_vertices() {
        let mut body = triangle();
        body.positions[1][0] = 1.000_000_01;
        body.positions
            .extend([[100.0; 3], [1.000_000_02, 0.0, 0.0]]);
        body.triangles.push([1, 4, 3]);
        let osd = encode(&[body], false, 30.0, true).unwrap();
        assert_eq!((osd.triangles, osd.edges, osd.skipped), (1, 3, 1));
        assert_eq!(osd.max, [1.0, 1.0, 0.0]);
    }

    #[test]
    fn invalid_inputs_return_errors() {
        assert!(encode(&[], false, 30.0, true).is_err());
        for angle in [f64::NAN, f64::INFINITY, -1.0, 181.0] {
            assert!(encode(&[triangle()], false, angle, true).is_err());
        }
        let mut body = triangle();
        body.triangles[0][0] = 3;
        assert!(encode(&[body], false, 30.0, true).is_err());
        let mut body = triangle();
        body.triangles[0][0] = 1;
        assert!(encode(&[triangle(), body], false, 30.0, true).is_err());
        for invalid in [f64::NAN, f64::INFINITY, f64::MAX] {
            let mut body = triangle();
            body.positions[0][0] = invalid;
            assert!(encode(&[body], false, 30.0, true).is_err());
        }
        let mut body = triangle();
        body.color[0] = f32::NAN;
        assert!(encode(&[body], false, 30.0, true).is_err());
    }
}
