use crate::snap::{SNAP_LIMIT, Snap, V, dot, norm, sub, unit};
use std::collections::HashMap;

pub const FILE_LIMIT: usize = 128 * 1024 * 1024;
const VERTEX_LIMIT: usize = 750_000;
const TRIANGLE_LIMIT: usize = 1_500_000;
const GROUP_LIMIT: usize = 500_000;
const COLOR_LIMIT: usize = 65_536;
const MEMORY_ERROR: &str = "Недостаточно памяти для импорта OSD";

#[derive(Debug, Default)]
pub struct Model {
    pub positions: Vec<[f64; 3]>,
    pub triangles: Vec<[u32; 3]>,
    pub color: Option<[u8; 3]>,
    pub colors: usize,
    pub skipped: usize,
    pub groups: Vec<usize>,
    pub snaps_read: usize,
    pub arcs_adjusted: usize,
    pub snaps: Vec<Snap>,
    pub snap_groups: Vec<usize>,
}

#[derive(Default)]
struct SnapPass {
    count: usize,
    adjusted: usize,
    records: Vec<Snap>,
    groups: Vec<usize>,
    exhausted: bool,
}

impl SnapPass {
    fn add(&mut self, snap: Snap, transform: &Transform, group: usize) {
        self.count += 1;
        if self.exhausted {
            return;
        }
        if self.count > SNAP_LIMIT {
            self.exhausted = true;
            self.records = Vec::new();
            self.groups = Vec::new();
            return;
        }
        if !transform.rigid {
            return;
        }
        let adjusted = !snap.valid();
        let snap = if adjusted {
            let Some(corrected) = correct_arc(snap) else {
                return;
            };
            corrected
        } else {
            snap
        };
        let snap = snap.map(
            |p| transform.point(p),
            |v| unit(transform.vector(v)).unwrap_or_default(),
        );
        if snap.valid() {
            if self.records.try_reserve(1).is_err() || self.groups.try_reserve(1).is_err() {
                self.exhausted = true;
                self.records = Vec::new();
                self.groups = Vec::new();
            } else {
                self.records.push(snap);
                self.groups.push(group);
                self.adjusted += usize::from(adjusted);
            }
        }
    }
}

// Some OSD writers round arc endpoints independently of their center and
// radius. Only project a small discrepancy, never move the actual mesh.
fn correct_arc(snap: Snap) -> Option<Snap> {
    let Snap::Arc(center, normal, radius, a, b) = snap else {
        return None;
    };
    if !radius.is_finite() || radius <= 0. || (norm(normal) - 1.).abs() > 1e-6 {
        return None;
    }
    let n = unit(normal)?;
    let mut limit = 0.003_f64.min(radius * 0.001);
    if a != b {
        limit = limit.min(norm(sub(a, b)) * 0.01);
    }
    let project = |p| {
        let v = sub(p, center);
        let height = dot(v, n);
        let radial = unit(sub(v, n.map(|x| x * height)))?;
        let projected = std::array::from_fn(|i| center[i] + radius * radial[i]);
        (norm(sub(projected, p)) <= limit).then_some(projected)
    };
    let corrected = Snap::Arc(center, n, radius, project(a)?, project(b)?);
    corrected.valid().then_some(corrected)
}

pub fn decode(data: &[u8]) -> Result<Model, String> {
    if data.len() > FILE_LIMIT {
        return Err("Размер файла OSD превышает 128 МиБ".into());
    }

    let mut reader = Reader { remaining: data };
    match &reader.take::<44>()? {
        b"+SprutCAM: OpenGL stream file (version 2.00)"
        | b"+ The CAM: OpenGL stream file (version 2.00)" => {}
        _ => return Err("Неизвестная сигнатура OSD версии 2".into()),
    }
    if reader.take::<57>()? != [0; 57]
        || u32::from_le_bytes(reader.take()?) != 2
        || reader.byte()? != 6
    {
        return Err("Некорректный заголовок OSD версии 2".into());
    }

    let min: [f64; 3] = reader.doubles()?;
    let max: [f64; 3] = reader.doubles()?;
    if min.into_iter().zip(max).any(|(min, max)| min > max) {
        return Err("Некорректные границы модели OSD".into());
    }
    reader.skip(16)?;
    if reader.byte()? != 7 {
        return Err("В OSD отсутствует начальная матрица преобразования".into());
    }
    let transform = Transform::read(&mut reader)?;

    let mut mesh = Mesh::default();
    let mut primitive: Option<Primitive> = None;
    let mut fill = true;
    let mut color = None;
    let mut filled_snaps = SnapPass::default();
    let mut outline_snaps = SnapPass::default();
    while !reader.remaining.is_empty() {
        match reader.byte()? {
            0 => {
                if primitive.is_some() {
                    return Err("Вложенный примитив OSD".into());
                }
                let mode = i32::from_le_bytes(reader.take()?);
                primitive = Some(Primitive::new(mode, mesh.model.triangles.len())?);
            }
            1 => {
                let active = primitive.take().ok_or("Примитив OSD не был открыт")?;
                active.finish(&mut mesh.model)?;
            }
            2 => {
                reader.vector()?;
            }
            3 => {
                let active = primitive.as_mut().ok_or("Вершина вне примитива OSD")?;
                let source = reader.vector()?;
                let position = transform.apply(source)?;
                let vertex = Vertex { source, position };
                if let Some(triangle) = active.add(vertex)
                    && fill
                {
                    mesh.add(triangle, color, transform.mirrored)?;
                }
            }
            4 => {
                let rgb = reader.vector()?;
                // OpenGL clamps the current color and uses the last vertex for flat shading.
                color = Some(rgb.map(|value| (value.clamp(0.0, 1.0) * 255.0).round() as u8));
            }
            5 => {
                if primitive.is_some() {
                    return Err("Смена режима заливки внутри примитива OSD".into());
                }
                fill = match reader.byte()? {
                    0 => false,
                    1 => true,
                    _ => return Err("Некорректный режим заливки OSD".into()),
                };
            }
            opcode @ 8..=10 => {
                let snap = reader.snap(opcode)?;
                if fill {
                    if filled_snaps.count == 0 {
                        outline_snaps = SnapPass::default();
                    }
                    filled_snaps.add(snap, &transform, mesh.model.groups.len());
                } else if filled_snaps.count == 0 {
                    outline_snaps.add(snap, &transform, 0);
                }
            }
            opcode => return Err(format!("Неизвестная команда OSD 0x{opcode:02X}")),
        }
    }
    if primitive.is_some() {
        return Err("Незавершённый примитив OSD".into());
    }
    if mesh.model.triangles.is_empty() {
        return Err("В OSD нет треугольников с ненулевой площадью".into());
    }
    let mut model = mesh.finish();
    let snaps = if filled_snaps.count > 0 {
        filled_snaps
    } else {
        outline_snaps
    };
    model.snaps_read = snaps.count;
    if !snaps.exhausted {
        model.arcs_adjusted = snaps.adjusted;
    }
    model.snaps = snaps.records;
    model.snap_groups = snaps.groups;
    Ok(model)
}

struct Reader<'a> {
    remaining: &'a [u8],
}

impl Reader<'_> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N], String> {
        let (bytes, remaining) = self
            .remaining
            .split_first_chunk()
            .ok_or("Файл OSD обрезан")?;
        self.remaining = remaining;
        Ok(*bytes)
    }

    fn byte(&mut self) -> Result<u8, String> {
        let [byte] = self.take()?;
        Ok(byte)
    }

    fn skip(&mut self, count: usize) -> Result<(), String> {
        self.remaining = self.remaining.get(count..).ok_or("Файл OSD обрезан")?;
        Ok(())
    }

    fn doubles<const N: usize>(&mut self) -> Result<[f64; N], String> {
        let values = self.raw_doubles()?;
        if values.iter().any(|value| !value.is_finite()) {
            return Err("Заголовок OSD содержит неконечное число".into());
        }
        Ok(values)
    }

    fn raw_doubles<const N: usize>(&mut self) -> Result<[f64; N], String> {
        let mut values = [0.0; N];
        for value in &mut values {
            *value = f64::from_le_bytes(self.take()?);
        }
        Ok(values)
    }

    fn snap(&mut self, opcode: u8) -> Result<Snap, String> {
        Ok(match opcode {
            8 => Snap::Point(self.raw_doubles()?, self.raw_doubles()?),
            9 => Snap::Line(
                self.raw_doubles()?,
                self.raw_doubles()?,
                self.raw_doubles()?,
            ),
            10 => Snap::Arc(
                self.raw_doubles()?,
                self.raw_doubles()?,
                self.raw_doubles::<1>()?[0],
                self.raw_doubles()?,
                self.raw_doubles()?,
            ),
            _ => unreachable!("snap opcode"),
        })
    }

    fn vector(&mut self) -> Result<[f32; 3], String> {
        let mut values = [0.0; 3];
        for value in &mut values {
            *value = f32::from_le_bytes(self.take()?);
            if !value.is_finite() {
                return Err("Вектор OSD содержит неконечное число".into());
            }
        }
        Ok(values)
    }
}

struct Transform {
    matrix: [f64; 16],
    mirrored: bool,
    rigid: bool,
}

impl Transform {
    fn read(reader: &mut Reader<'_>) -> Result<Self, String> {
        let matrix: [f64; 16] = reader.doubles()?;
        if [matrix[3], matrix[7], matrix[11], matrix[15]] != [0.0, 0.0, 0.0, 1.0] {
            return Err("Матрица преобразования OSD должна быть аффинной".into());
        }

        let [a, b, c] =
            std::array::from_fn(|row| normalize([matrix[row], matrix[row + 4], matrix[row + 8]]));
        let cross = cross_product(b, c);
        let determinant: f64 = a.into_iter().zip(cross).map(|(x, y)| x * y).sum();
        let [a, b, c]: [V; 3] =
            std::array::from_fn(|i| [matrix[4 * i], matrix[4 * i + 1], matrix[4 * i + 2]]);
        // Some OSD writers store a rotation rounded to single precision.
        const EPSILON: f64 = 1e-6;
        let rigid = [a, b, c]
            .into_iter()
            .all(|v| (dot(v, v) - 1.0).abs() <= EPSILON)
            && [
                dot(a, b),
                dot(a, c),
                dot(b, c),
                dot(cross_product(a, b), c) - 1.0,
            ]
            .into_iter()
            .all(|v| v.abs() <= EPSILON);
        Ok(Self {
            matrix,
            mirrored: determinant < 0.0,
            rigid,
        })
    }

    fn apply(&self, source: [f32; 3]) -> Result<[f64; 3], String> {
        let position = self.point(source.map(f64::from));
        if position.iter().all(|v| v.is_finite()) {
            Ok(position)
        } else {
            Err("Координата вершины OSD после преобразования выходит за допустимый диапазон".into())
        }
    }

    fn vector(&self, [x, y, z]: V) -> V {
        let m = &self.matrix;
        std::array::from_fn(|i| m[i] * x + m[i + 4] * y + m[i + 8] * z)
    }

    fn point(&self, point: V) -> V {
        let vector = self.vector(point);
        std::array::from_fn(|i| vector[i] + self.matrix[i + 12])
    }
}

#[derive(Clone, Copy, Default)]
struct Vertex {
    source: [f32; 3],
    position: [f64; 3],
}

enum Mode {
    Lines,
    Triangles,
    Strip,
    Fan,
}

struct Primitive {
    mode: Mode,
    count: usize,
    window: [Vertex; 3],
    first_triangle: usize,
}

impl Primitive {
    fn new(mode: i32, first_triangle: usize) -> Result<Self, String> {
        let mode = match mode {
            2 | 3 => Mode::Lines, // GL_LINE_LOOP or GL_LINE_STRIP
            4 => Mode::Triangles,
            5 => Mode::Strip,
            6 => Mode::Fan,
            _ => return Err(format!("Неподдерживаемый тип примитива OSD {mode}")),
        };
        Ok(Self {
            mode,
            count: 0,
            window: [Vertex::default(); 3],
            first_triangle,
        })
    }

    fn add(&mut self, vertex: Vertex) -> Option<[Vertex; 3]> {
        let index = self.count;
        self.count += 1;
        match self.mode {
            Mode::Lines => None,
            Mode::Triangles => {
                self.window[index % 3] = vertex;
                (index % 3 == 2).then_some(self.window)
            }
            Mode::Strip | Mode::Fan if index < 3 => {
                self.window[index] = vertex;
                (index == 2).then_some(self.window)
            }
            Mode::Strip => {
                let [_, b, c] = self.window;
                self.window = [b, c, vertex];
                if index.is_multiple_of(2) {
                    Some(self.window)
                } else {
                    Some([c, b, vertex])
                }
            }
            Mode::Fan => {
                self.window = [self.window[0], self.window[2], vertex];
                Some(self.window)
            }
        }
    }

    fn finish(self, model: &mut Model) -> Result<(), String> {
        if matches!(self.mode, Mode::Triangles) && !self.count.is_multiple_of(3) {
            return Err("Неполный треугольник в примитиве OSD".into());
        }
        if model.triangles.len() > self.first_triangle {
            push(&mut model.groups, model.triangles.len(), GROUP_LIMIT)?;
        }
        Ok(())
    }
}

#[derive(Default)]
struct Mesh {
    model: Model,
    vertices: HashMap<[u32; 3], u32>,
    color_counts: HashMap<[u8; 3], (usize, usize)>,
}

impl Mesh {
    fn add(
        &mut self,
        vertices: [Vertex; 3],
        color: Option<[u8; 3]>,
        mirrored: bool,
    ) -> Result<(), String> {
        if zero_area(vertices.map(|v| v.position)) {
            self.model.skipped += 1;
            return Ok(());
        }

        let mut triangle = [0; 3];
        for (index, vertex) in triangle.iter_mut().zip(vertices) {
            // Deduplicate source coordinates before applying floating-point transformation.
            let key = vertex
                .source
                .map(|v| if v == 0.0 { 0 } else { v.to_bits() });
            *index = match self.vertices.get(&key) {
                Some(&index) => index,
                None => {
                    let index = self.model.positions.len() as u32;
                    push(&mut self.model.positions, vertex.position, VERTEX_LIMIT)?;
                    self.vertices.try_reserve(1).map_err(|_| MEMORY_ERROR)?;
                    self.vertices.insert(key, index);
                    index
                }
            };
        }
        if mirrored {
            triangle.swap(1, 2);
        }
        let triangle_index = self.model.triangles.len();
        push(&mut self.model.triangles, triangle, TRIANGLE_LIMIT)?;
        if let Some(color) = color {
            if let Some((count, _)) = self.color_counts.get_mut(&color) {
                *count += 1;
            } else {
                if self.color_counts.len() == COLOR_LIMIT {
                    return Err("Слишком много цветов в OSD".into());
                }
                self.color_counts.try_reserve(1).map_err(|_| MEMORY_ERROR)?;
                self.color_counts.insert(color, (1, triangle_index));
            }
        }
        Ok(())
    }

    fn finish(mut self) -> Model {
        self.model.colors = self.color_counts.len();
        self.model.color = self
            .color_counts
            .into_iter()
            .max_by_key(|(_, (count, first))| (*count, std::cmp::Reverse(*first)))
            .map(|(color, _)| color);
        self.model
    }
}

fn push<T>(values: &mut Vec<T>, value: T, limit: usize) -> Result<(), String> {
    if values.len() == limit {
        return Err("Слишком сложная сетка OSD для импорта".into());
    }
    values.try_reserve(1).map_err(|_| MEMORY_ERROR)?;
    values.push(value);
    Ok(())
}

fn cross_product(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn magnitude(v: [f64; 3]) -> f64 {
    v.into_iter().map(f64::abs).fold(0.0, f64::max)
}

fn normalize(v: [f64; 3]) -> [f64; 3] {
    let scale = magnitude(v);
    if scale == 0.0 {
        v
    } else {
        v.map(|value| value / scale)
    }
}

fn edge(from: [f64; 3], to: [f64; 3]) -> [f64; 3] {
    let diff = std::array::from_fn(|i| to[i] - from[i]);
    if diff.iter().all(|v| v.is_finite()) {
        diff
    } else {
        std::array::from_fn(|i| to[i] * 0.5 - from[i] * 0.5)
    }
}

fn zero_area([a, b, c]: [[f64; 3]; 3]) -> bool {
    let ab = edge(a, b);
    let ac = edge(a, c);
    let product = magnitude(ab) * magnitude(ac);
    let cross = if (f64::MIN_POSITIVE..=f64::MAX).contains(&product) {
        cross_product(ab, ac)
    } else {
        cross_product(normalize(ab), normalize(ac))
    };
    cross == [0.0; 3]
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: [f32; 3] = [0.0, 0.0, 0.0];
    const B: [f32; 3] = [1.0, 0.0, 0.0];
    const C: [f32; 3] = [0.0, 1.0, 0.0];
    const D: [f32; 3] = [1.0, 1.0, 0.0];

    fn file() -> Vec<u8> {
        let mut data = b"+SprutCAM: OpenGL stream file (version 2.00)".to_vec();
        data.resize(299, 0);
        data[101..106].copy_from_slice(&[2, 0, 0, 0, 6]);
        data[154] = 31;
        data[170] = 7;
        for index in [0, 5, 10, 15] {
            set_matrix(&mut data, index, 1.0);
        }
        data.extend([5, 1]);
        data
    }

    fn set_matrix(data: &mut [u8], index: usize, value: f64) {
        let offset = 171 + index * 8;
        data[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    }

    fn vector(data: &mut Vec<u8>, opcode: u8, xyz: [f32; 3]) {
        data.push(opcode);
        for value in xyz {
            data.extend(value.to_le_bytes());
        }
    }

    fn primitive(data: &mut Vec<u8>, mode: i32, vertices: &[[f32; 3]]) {
        data.push(0);
        data.extend(mode.to_le_bytes());
        for &position in vertices {
            vector(data, 3, position);
        }
        data.push(1);
    }

    #[test]
    fn strip_parity_counts_degenerates_and_fan_keeps_center() {
        let mut data = file();
        let e = [1.0, 2.0, 0.0];
        primitive(&mut data, 5, &[A, B, C, C, D, e]);
        primitive(&mut data, 6, &[A, B, D, C]);
        let model = decode(&data).unwrap();
        assert_eq!(model.positions.len(), 5);
        assert_eq!(
            model.triangles,
            [[0, 1, 2], [3, 2, 4], [0, 1, 3], [0, 3, 2]]
        );
        assert_eq!(model.groups, [2, 4]);
        assert_eq!(model.skipped, 2);
        assert_eq!(model.color, None);
    }

    #[test]
    fn column_major_transform_preserves_outward_winding_under_reflection() {
        let mut data = file();
        data[..44].copy_from_slice(b"+ The CAM: OpenGL stream file (version 2.00)");
        set_matrix(&mut data, 0, -2.0);
        set_matrix(&mut data, 1, 3.0);
        set_matrix(&mut data, 5, 4.0);
        set_matrix(&mut data, 12, 10.0);
        set_matrix(&mut data, 13, 20.0);
        set_matrix(&mut data, 14, 30.0);
        primitive(&mut data, 4, &[A, B, C]);
        let model = decode(&data).unwrap();
        assert_eq!(
            model.positions,
            [[10., 20., 30.], [8., 23., 30.], [10., 24., 30.]]
        );
        assert_eq!(model.triangles, [[0, 2, 1]]);
    }

    #[test]
    fn exact_vertices_and_collinear_faces() {
        let mut data = file();
        let near_b = [1.0_f32.next_up(), -0.0, 0.0];
        primitive(&mut data, 4, &[A, B, [2.0, 0.0, 0.0]]);
        primitive(&mut data, 4, &[A, B, C, [-0.0; 3], near_b, C]);
        let model = decode(&data).unwrap();
        assert_eq!(model.positions.len(), 4);
        assert_eq!(model.triangles, [[0, 1, 2], [0, 3, 2]]);
        assert_eq!(model.groups, [2]);
        assert_eq!(model.skipped, 1);
    }

    #[test]
    fn most_frequent_triangle_color_excludes_line_and_analytic_records() {
        let mut data = file();
        vector(&mut data, 4, [1.0, 0.0, 0.0]);
        primitive(&mut data, 4, &[A, B, C]);
        vector(&mut data, 4, [0.0, 0.5, 1.0]);
        primitive(&mut data, 6, &[A, B, D, C]);
        data.extend([5, 0]);
        vector(&mut data, 4, [0.0; 3]);
        primitive(&mut data, 3, &[A, B, C, D]);
        primitive(&mut data, 2, &[A, B, D, C]);
        for (opcode, size) in [(8, 48), (9, 72), (10, 104)] {
            data.push(opcode);
            data.extend(std::iter::repeat_n(0xFF, size));
        }
        let model = decode(&data).unwrap();
        assert_eq!(model.colors, 2);
        assert_eq!(model.color, Some([0, 128, 255]));
        assert_eq!(model.groups, [1, 3]);
        assert_eq!(model.snaps_read, 3);
        assert!(model.snaps.is_empty());
    }

    fn analytic(data: &mut Vec<u8>, opcode: u8, fields: &[f64]) {
        data.push(opcode);
        for field in fields {
            data.extend(field.to_le_bytes());
        }
    }

    #[test]
    fn transforms_snaps_and_prefers_filled_records_without_outline_duplicates() {
        let mut data = file();
        for (index, value) in [(0, 0.), (1, 1.), (4, -1.), (5, 0.), (12, 10.)] {
            set_matrix(&mut data, index, value);
        }
        primitive(&mut data, 4, &[A, B, C]);
        let point = [1., 0., 0., 0., 1., 0.];
        let line = [1., 0., 0., 0., 1., 0., 0., 0., 1.];
        let arc = [0., 0., 0., 0., 0., 1., 1., 1., 0., 0., 0., 1., 0.];
        data.extend([5, 0]);
        analytic(&mut data, 8, &point);
        assert_eq!(decode(&data).unwrap().snaps_read, 1);
        assert_eq!(decode(&data).unwrap().snaps.len(), 1);
        data.extend([5, 1]);
        analytic(&mut data, 8, &point);
        analytic(&mut data, 9, &line);
        analytic(&mut data, 10, &arc);
        data.extend([5, 0]);
        analytic(&mut data, 8, &point);
        let model = decode(&data).unwrap();
        assert_eq!(model.snaps_read, 3);
        assert_eq!(
            model.snaps,
            [
                Snap::Point([10., 1., 0.], [-1., 0., 0.]),
                Snap::Line([10., 1., 0.], [9., 0., 0.], [0., 0., 1.]),
                Snap::Arc([10., 0., 0.], [0., 0., 1.], 1., [10., 1., 0.], [9., 0., 0.]),
            ]
        );
    }

    #[test]
    fn corrects_only_small_arc_rounding_errors() {
        let arc = |r: f64, z: f64| Snap::Arc([0.; 3], [0., 0., 1.], 5., [r, 0., z], [0., 5., 0.]);
        assert_eq!(correct_arc(arc(5.0001, 0.0002)), Some(arc(5., 0.)));
        assert_eq!(correct_arc(arc(5.1, 0.)), None);
        assert_eq!(correct_arc(arc(5., 0.01)), None);
        assert_eq!(correct_arc(arc(f64::NAN, 0.)), None);
        assert_eq!(correct_arc(arc(0., 0.)), None);
    }

    #[test]
    fn unsupported_transforms_and_record_limit_keep_geometry() {
        let mut data = file();
        primitive(&mut data, 4, &[A, B, C]);
        let point = [1., 0., 0., 0., 1., 0.];
        analytic(&mut data, 8, &point);
        for x in [-1., 2.] {
            let mut transformed = data.clone();
            set_matrix(&mut transformed, 0, x);
            let model = decode(&transformed).unwrap();
            assert_eq!(model.snaps_read, 1);
            assert!(model.snaps.is_empty());
            assert_eq!(model.triangles.len(), 1);
        }
        for _ in 0..SNAP_LIMIT {
            analytic(&mut data, 8, &point);
        }
        let model = decode(&data).unwrap();
        assert_eq!(model.snaps_read, SNAP_LIMIT + 1);
        assert!(model.snaps.is_empty());
        assert_eq!(model.triangles.len(), 1);
    }

    #[test]
    fn malformed_records_return_errors() {
        let mut valid = file();
        primitive(&mut valid, 4, &[A, B, C]);
        for end in 0..valid.len() {
            assert!(decode(&valid[..end]).is_err(), "prefix length {end}");
        }
        for (offset, value) in [(0, 0), (44, 1), (101, 3), (105, 0), (170, 6), (300, 2)] {
            let mut data = valid.clone();
            data[offset] = value;
            assert!(decode(&data).is_err(), "invalid byte at {offset}");
        }
        for suffix in [[1].as_slice(), &[0], &[3], &[7], &[8, 0]] {
            let mut data = valid.clone();
            data.extend(suffix);
            assert!(decode(&data).is_err(), "malformed suffix {suffix:?}");
        }
        let mut incomplete = file();
        primitive(&mut incomplete, 4, &[A, B, C, D]);
        assert!(decode(&incomplete).is_err());
        let mut bad = file();
        primitive(&mut bad, 4, &[A, B, [f32::NAN, 1.0, 0.0]]);
        assert!(decode(&bad).is_err());
        set_matrix(&mut valid, 0, f64::INFINITY);
        assert!(decode(&valid).is_err());
    }

    #[test]
    fn decodes_repository_examples() {
        for &sample in [
            include_bytes!("../../examples/Bracket.osd").as_slice(),
            include_bytes!("../../examples/Bracket-TheCAM.osd").as_slice(),
            include_bytes!("../../examples/MachineMaker/MiniMill/Images/0004_Head.osd").as_slice(),
        ]
        .iter()
        {
            let model = decode(sample).unwrap();
            assert_eq!(model.groups.last(), Some(&model.triangles.len()));
            assert!(model.color.is_some());
        }
    }
}
